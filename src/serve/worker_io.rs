//! Workers that read their own connections (`SOLI_WORKER_IO=1`).
//!
//! A request crosses threads twice when a network thread reads it and a worker
//! answers it: the worker is woken for the request, the network thread for the
//! answer. On a short action that costs more than the action. Here a worker
//! owns a [`Lane`]: a single-thread runtime with connections of its own. It
//! polls them, runs the requests they bring, outside of the runtime, so that
//! an action may block as it always could, and goes back to polling, which
//! writes the answers.
//!
//! What keeps a slow action from holding up the other connections of its lane:
//! - a worker goes back to its connections after [`BATCH_TIME`];
//! - a lane whose worker has been away for a tick of the watchdog is lent to
//!   its stand-in, a thread asleep until then: it hands over the answers the
//!   worker had ready, sends what waits for it to the shared queue, then polls
//!   the connections, whose requests go to that queue too, until the worker is
//!   back;
//! - a request read while another one waits goes to a worker that sleeps, if
//!   there is one.
//!
//! A worker that waits for its connections waits for nothing else, so the
//! WebSocket and LiveView events have workers of their own. Their sockets, and
//! the framework's own pages, which wait for the database on the thread that
//! answers them, are left to the server's common runtime
//! ([`answered_elsewhere`]).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::Poll;
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use futures_util::task::AtomicWaker;
use tokio::runtime::{Builder, Handle, Runtime, RuntimeFlavor};
use tokio::sync::oneshot;

use super::worker_pool::{QueuedRequest, WorkerSender};
use super::{lanes, pipeline, RequestData, WorkerResponse};

/// How many requests wait for the worker that read them. Those that come after
/// go to the shared queue, which has a bound of its own.
const CAPACITY: usize = super::server_constants::CAPACITY_PER_WORKER;
/// How long a worker runs actions before it looks at its connections again.
const BATCH_TIME: Duration = Duration::from_micros(500);
/// A worker still away after one to two of these is stood in for.
const TICK: Duration = Duration::from_millis(1);
/// Idle ticks after which the watchdog sleeps until a worker wakes it.
const IDLE_TICKS: u32 = 50;

/// Asked for, on a server in production. It has been measured and tested on
/// Linux only.
pub(super) fn wanted(dev_mode: bool, embedded: bool) -> bool {
    let asked = crate::platform::env::var("SOLI_WORKER_IO")
        .is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"));
    if !asked || dev_mode || embedded {
        return false;
    }
    if !cfg!(target_os = "linux") {
        eprintln!("[serve] SOLI_WORKER_IO is for Linux: ignored");
    }
    cfg!(target_os = "linux")
}

/// On a line of its own: the worker writes to it on every turn.
#[repr(align(128))]
struct Turn(AtomicU64);

/// The connections of one worker.
pub(super) struct Lane {
    runtime: Runtime,
    /// Read by the worker's own thread, waiting for it.
    waiting: Mutex<VecDeque<RequestData>>,
    /// Answers to hand over from within the runtime, where waking a connection
    /// of the lane is a push on a list and not a system call.
    answers: Mutex<Vec<Answer>>,
    /// Odd while the worker is away from its connections.
    turn: Turn,
    /// What any worker may take.
    shared: Receiver<QueuedRequest>,
    /// Wakes the worker, in [`Lane::wait`].
    worker: AtomicWaker,
    /// The worker's thread sleeps; whoever clears it wakes it.
    asleep: AtomicBool,
    /// The worker takes new requests.
    has_room: AtomicBool,
    /// Who polls the connections: [`OWN`], [`LENT`] or [`WANTED_BACK`].
    held: AtomicU8,
    /// Wakes the stand-in's own future, for it to leave.
    stand_in: AtomicWaker,
}

/// The worker does.
const OWN: u8 = 0;
/// Its stand-in does, or is about to.
const LENT: u8 = 1;
/// The worker is back, which its stand-in has yet to see. The worker may be
/// busy again by then: that it polls is not enough of a sign.
const WANTED_BACK: u8 = 2;

/// What a worker is woken for.
pub(super) enum Work {
    /// There is some to run, see [`Batch::next`].
    Requests,
    /// A suspended request can go on.
    Ready,
    /// Nothing came for as long as asked.
    Idle,
}

type Answer = (oneshot::Sender<WorkerResponse>, WorkerResponse);

thread_local! {
    /// The lane of the worker this thread is.
    static LANE: RefCell<Option<Arc<Lane>>> = const { RefCell::new(None) };
}

impl Lane {
    fn new(shared: Receiver<QueuedRequest>, count: usize) -> std::io::Result<Self> {
        Ok(Self {
            runtime: Builder::new_current_thread()
                .max_blocking_threads(lanes::blocking_threads(count))
                .thread_name("soli-net")
                .on_thread_park(|| on_own_lane(Lane::falls_asleep))
                .on_thread_unpark(|| on_own_lane(|l| l.asleep.store(false, Ordering::SeqCst)))
                .enable_all()
                .build()?,
            waiting: Mutex::default(),
            answers: Mutex::default(),
            // Away: it has an application to load first.
            turn: Turn(AtomicU64::new(1)),
            shared,
            worker: AtomicWaker::new(),
            asleep: AtomicBool::new(false),
            has_room: AtomicBool::new(true),
            held: AtomicU8::new(OWN),
            stand_in: AtomicWaker::new(),
        })
    }

    fn waiting(&self) -> MutexGuard<'_, VecDeque<RequestData>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The answers go to their connections. In the runtime only.
    fn hand_over(&self) {
        let answers = std::mem::take(&mut *self.answers.lock().unwrap_or_else(|e| e.into_inner()));
        for (to, answer) in answers {
            // ignored: the client is gone
            let _ = to.send(answer);
        }
    }

    fn worker_is_back(&self) -> bool {
        self.held.load(Ordering::SeqCst) == WANTED_BACK
            // It was back before the lane was lent.
            || self.turn.0.load(Ordering::SeqCst) & 1 == 0
    }

    /// Goes from one holder to the next, if `from` has it.
    fn pass(&self, from: u8, to: u8) -> bool {
        self.held
            .compare_exchange(from, to, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// The runtime is about to wait for the network. It looks once more at
    /// what this wakes before it does.
    fn falls_asleep(&self) {
        if !self.has_room.load(Ordering::Relaxed) {
            return;
        }
        self.asleep.store(true, Ordering::SeqCst);
        // Either this sees the request, or who sent it sees the flag.
        fence(Ordering::SeqCst);
        if !self.shared.is_empty() {
            self.asleep.store(false, Ordering::SeqCst);
            self.worker.wake();
        }
    }

    /// Wakes the worker if it sleeps. True when this call is what woke it.
    fn wake_sleeper(&self) -> bool {
        let slept = self.asleep.load(Ordering::SeqCst) && self.asleep.swap(false, Ordering::SeqCst);
        if slept {
            self.worker.wake();
        }
        slept
    }

    /// Wakes the worker, whatever it does.
    pub(super) fn ring(&self) {
        self.worker.wake();
    }

    /// The worker's side: poll the connections until there is something to
    /// run, or for as long as `idle`. `has_room` when it takes new requests.
    pub(super) fn wait(
        &self,
        has_room: bool,
        ready: Option<&Receiver<super::coroutine::Woken>>,
        idle: Option<Duration>,
    ) -> Work {
        self.has_room.store(has_room, Ordering::Relaxed);
        self.turn.0.fetch_add(1, Ordering::SeqCst);
        if self.pass(LENT, WANTED_BACK) {
            self.stand_in.wake();
        }
        let mut first = true;
        let mut idle = idle.map(|time| {
            let _in_runtime = self.runtime.enter();
            Box::pin(tokio::time::sleep(time))
        });
        let work = self.runtime.block_on(std::future::poll_fn(|cx| {
            self.hand_over();
            self.worker.register(cx.waker());
            if std::mem::take(&mut first) {
                // The connections go first: the answers above are to write.
                // Polled again when they have had their turn.
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if ready.is_some_and(|r| !r.is_empty()) {
                return Poll::Ready(Work::Ready);
            }
            if has_room && !(self.waiting().is_empty() && self.shared.is_empty()) {
                return Poll::Ready(Work::Requests);
            }
            match &mut idle {
                Some(sleep) => sleep.as_mut().poll(cx).map(|()| Work::Idle),
                None => Poll::Pending,
            }
        }));
        self.turn.0.fetch_add(1, Ordering::SeqCst);
        wake_watchdog();
        work
    }
}

/// The runtime that answers `req`, read by a worker, in the worker's place.
pub(super) fn answered_elsewhere<B>(req: &hyper::Request<B>) -> Option<Handle> {
    let own = Handle::current().runtime_flavor() == RuntimeFlavor::CurrentThread;
    let rare =
        own && (req.uri().path().starts_with("/_") || hyper_tungstenite::is_upgrade_request(req));
    // Always there: a server that reads a request has started.
    rare.then(super::websocket::try_runtime_handle)
        .flatten()
        .cloned()
}

/// `f` on the lane of the worker this thread is; nothing on a stand-in.
fn on_own_lane(f: impl FnOnce(&Lane)) {
    LANE.with(|l| {
        if let Some(lane) = l.borrow().as_deref() {
            f(lane);
        }
    });
}

/// What a worker runs before it looks at its connections again.
pub(super) struct Batch<'a> {
    lane: &'a Lane,
    started: Instant,
    /// Whether the last one came from the shared queue.
    shared: bool,
}

impl<'a> Batch<'a> {
    pub(super) fn of(lane: &'a Lane) -> Self {
        Self {
            lane,
            started: Instant::now(),
            shared: true,
        }
    }

    /// One request of the lane, then one of the shared queue: neither waits
    /// for the other to be empty. They are taken one at a time, because those
    /// that are left go elsewhere when this one takes long.
    pub(super) fn next(&mut self) -> Option<RequestData> {
        if self.started.elapsed() >= BATCH_TIME {
            return None;
        }
        self.shared = !self.shared;
        let (first, second) = if self.shared {
            (self.shared_one(), Self::own_one as fn(&Self) -> _)
        } else {
            (self.own_one(), Self::shared_one as fn(&Self) -> _)
        };
        first.or_else(|| second(self))
    }

    fn own_one(&self) -> Option<RequestData> {
        let data = self.lane.waiting().pop_front()?;
        pipeline::record_wait(&data);
        Some(data)
    }

    fn shared_one(&self) -> Option<RequestData> {
        // Those whose client has given up are passed over.
        std::iter::from_fn(|| self.lane.shared.try_recv().ok()).find_map(pipeline::claim)
    }
}

/// This thread is the worker of `lane`.
pub(super) fn bind(lane: Option<Arc<Lane>>) {
    LANE.with(|l| *l.borrow_mut() = lane);
}

/// The lane of this worker, for what must wake it from elsewhere.
pub(super) fn current() -> Option<Arc<Lane>> {
    LANE.with(|l| l.borrow().clone())
}

/// Hands an answer to the connection that waits for it: at once, or when the
/// worker is done with its batch. If that takes long, its stand-in does it.
pub(super) fn answer(to: oneshot::Sender<WorkerResponse>, answer: WorkerResponse) {
    LANE.with(|l| {
        let Some(lane) = &*l.borrow() else {
            // ignored: the client is gone
            let _ = to.send(answer);
            return;
        };
        let mut answers = lane.answers.lock().unwrap_or_else(|e| e.into_inner());
        answers.push((to, answer));
        drop(answers);
        if lane.held.load(Ordering::SeqCst) != OWN {
            lane.stand_in.wake();
        }
    });
}

/// The lanes of a server, for who has a request to give to one that sleeps.
#[derive(Clone, Default)]
pub(super) struct Lanes(Arc<Vec<Arc<Lane>>>);

impl Lanes {
    pub(super) fn start(count: usize, shared: &Receiver<QueuedRequest>) -> Self {
        let lanes: std::io::Result<Vec<_>> = (0..count)
            .map(|_| Lane::new(shared.clone(), count).map(Arc::new))
            .collect();
        match lanes {
            Ok(lanes) => Self(Arc::new(lanes)),
            Err(e) => {
                eprintln!("[serve] workers do not read their own connections: {e}");
                Self::default()
            }
        }
    }

    pub(super) fn get(&self, worker: usize) -> Option<Arc<Lane>> {
        self.0.get(worker).cloned()
    }

    pub(super) fn handles(&self) -> Vec<Handle> {
        self.0.iter().map(|l| l.runtime.handle().clone()).collect()
    }

    /// How many requests wait for the worker that read them, and how many may.
    pub(super) fn queue_stats(&self) -> (usize, usize) {
        let waiting = self.0.iter().map(|l| l.waiting().len()).sum();
        (waiting, self.0.len() * CAPACITY)
    }

    /// Keeps `data` for the worker this thread is; back when it is not one,
    /// when it has enough to do, or when another worker has nothing to do.
    pub(super) fn keep(&self, data: RequestData) -> Option<RequestData> {
        if self.0.is_empty() {
            return Some(data);
        }
        LANE.with(|l| {
            let lane = l.borrow();
            let Some(lane) = lane.as_ref() else {
                return Some(data);
            };
            let mut waiting = lane.waiting();
            let another_sleeps = || self.0.iter().any(|l| l.asleep.load(Ordering::Relaxed));
            if waiting.len() >= CAPACITY || (!waiting.is_empty() && another_sleeps()) {
                return Some(data);
            }
            waiting.push_back(data);
            drop(waiting);
            lane.ring();
            None
        })
    }

    /// A request is in the shared queue: wake one worker that sleeps.
    pub(super) fn wake_one(&self) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let count = self.0.len();
        if count == 0 {
            return;
        }
        fence(Ordering::SeqCst);
        let from = NEXT.fetch_add(1, Ordering::Relaxed);
        for i in 0..count {
            if self.0[(from + i) % count].wake_sleeper() {
                return;
            }
        }
    }

    /// The threads that stand in for a worker that is away too long.
    pub(super) fn watch(&self, shared: &WorkerSender) -> std::io::Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        let mut stand_ins = Vec::new();
        for lane in self.0.iter() {
            let (lane, shared) = (lane.clone(), shared.clone());
            let stand_in = thread::Builder::new()
                .name("soli-stand-in".into())
                .spawn(move || stand_in(&lane, &shared))?;
            stand_ins.push(stand_in.thread().clone());
        }
        let lanes = self.0.clone();
        thread::Builder::new()
            .name("soli-watchdog".into())
            .spawn(move || watchdog(&lanes, &stand_ins))?;
        Ok(())
    }
}

fn stand_in(lane: &Lane, shared: &WorkerSender) {
    loop {
        while lane.held.load(Ordering::SeqCst) == OWN {
            thread::park();
        }
        let left = std::mem::take(&mut *lane.waiting());
        for data in left {
            let shared = shared.clone();
            // Tasks, since the queue may have no room for a while.
            lane.runtime.spawn(async move {
                let queued = QueuedRequest {
                    data,
                    admission: None,
                };
                // ignored: no room for long, dropping the request answers it
                let _ = pipeline::send_to_queue(&shared, queued).await;
            });
        }
        lane.runtime.block_on(std::future::poll_fn(|cx| {
            lane.stand_in.register(cx.waker());
            lane.hand_over();
            if lane.worker_is_back() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }));
        lane.held.store(OWN, Ordering::SeqCst);
    }
}

static WATCHDOG: Mutex<Option<Thread>> = Mutex::new(None);
static WATCHDOG_SLEEPS: AtomicBool = AtomicBool::new(false);

fn wake_watchdog() {
    if WATCHDOG_SLEEPS.load(Ordering::SeqCst) && WATCHDOG_SLEEPS.swap(false, Ordering::SeqCst) {
        if let Some(thread) = &*WATCHDOG.lock().unwrap_or_else(|e| e.into_inner()) {
            thread.unpark();
        }
    }
}

fn watchdog(lanes: &[Arc<Lane>], stand_ins: &[Thread]) {
    *WATCHDOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(thread::current());
    let mut seen = vec![0; lanes.len()];
    let mut idle = 0;
    loop {
        thread::sleep(TICK);
        idle += 1;
        for (i, lane) in lanes.iter().enumerate() {
            let turn = lane.turn.0.load(Ordering::SeqCst);
            if std::mem::replace(&mut seen[i], turn) != turn {
                idle = 0;
            } else if turn & 1 == 1 && lane.pass(OWN, LENT) {
                stand_ins[i].unpark();
            }
        }
        if idle < IDLE_TICKS {
            continue;
        }
        // Nothing moved for a while. A worker that leaves its connections from
        // here on sees the flag, or its new turn is seen below.
        WATCHDOG_SLEEPS.store(true, Ordering::SeqCst);
        let moved = |(lane, seen): (&Arc<Lane>, &u64)| lane.turn.0.load(Ordering::SeqCst) != *seen;
        if lanes.iter().zip(&seen).any(moved) {
            WATCHDOG_SLEEPS.store(false, Ordering::SeqCst);
        }
        while WATCHDOG_SLEEPS.load(Ordering::SeqCst) {
            thread::park();
        }
        idle = 0;
    }
}
