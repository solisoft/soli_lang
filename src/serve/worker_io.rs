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
//! The application's WebSockets stay on the lane that accepted them. When the
//! workers share the realtime events (`SOLI_WS_WORKERS=0`, or a small pool), the
//! worker runs those of its own sockets as it runs its requests: a message
//! changes threads no more than a request does. Otherwise they go to the
//! workers reserved for them.
//!
//! A worker that waits for its connections waits for nothing else, so the
//! LiveView events have workers of their own. Their sockets, and the
//! framework's own pages, which wait for the database on the thread that
//! answers them, are left to the server's common runtime
//! ([`answered_elsewhere`]).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::task::Poll;
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, TrySendError};
use futures_util::task::AtomicWaker;
use tokio::runtime::{Builder, Handle, Id, Runtime, RuntimeFlavor};
use tokio::sync::oneshot;

use super::websocket::Outbox;
use super::worker_pool::{QueuedRequest, WorkerSender, WsTurns};
use super::ws_mailbox::Turns;
use super::{lanes, pipeline, RequestData, WorkerResponse, WsMailbox};

/// How many requests, and how many sockets, wait for the worker that read them:
/// more than it has connections, as a rule. Those that come after go to the
/// shared queue, which has a bound of its own.
const CAPACITY: usize = 1024;
/// How long a worker runs actions before it looks at its connections again.
const BATCH_TIME: Duration = Duration::from_micros(500);
/// What waits longer than this for its worker is worth waking another one for.
const WORTH_WAKING: Duration = Duration::from_micros(50);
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
    /// The next request of the shared queue, when the worker has older ones.
    aside: Mutex<Option<RequestData>>,
    /// Its WebSockets that have events for it.
    sockets: Mutex<VecDeque<Arc<WsMailbox>>>,
    /// How long one of them takes it, in nanoseconds: an average that follows
    /// the last ones.
    socket_time: AtomicU64,
    /// Answers to hand over from within the runtime, where waking a connection
    /// of the lane is a push on a list and not a system call.
    answers: Mutex<Vec<Answer>>,
    /// Odd while the worker is away from its connections.
    turn: Turn,
    /// What any worker may take.
    shared: Receiver<QueuedRequest>,
    /// The WebSockets any worker may take. `None` when they have workers of
    /// their own.
    shared_sockets: Option<Receiver<Arc<WsMailbox>>>,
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
    /// The stand-in, once it has started.
    stand_in_thread: OnceLock<Thread>,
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
    /// There are some to run, see [`Batch::next`].
    Jobs,
    /// A suspended request can go on.
    Ready,
    /// Nothing came for as long as asked.
    Idle,
}

/// What a worker leaves for its connections.
enum Answer {
    Request(oneshot::Sender<WorkerResponse>, WorkerResponse),
    /// Messages wait in it.
    Socket(Outbox),
}

/// What a worker has to run.
#[allow(clippy::large_enum_variant)] // moved once, from the queue to its handler
pub(super) enum Job {
    Request(RequestData),
    /// A WebSocket that has events.
    Socket(Arc<WsMailbox>),
}

thread_local! {
    /// The lane of the worker this thread is.
    static LANE: RefCell<Option<Arc<Lane>>> = const { RefCell::new(None) };
}

impl Lane {
    fn new(
        shared: Receiver<QueuedRequest>,
        shared_sockets: Option<Receiver<Arc<WsMailbox>>>,
        count: usize,
    ) -> std::io::Result<Self> {
        Ok(Self {
            runtime: Builder::new_current_thread()
                .max_blocking_threads(lanes::blocking_threads(count))
                .thread_name("soli-net")
                .on_thread_park(|| on_own_lane(Lane::falls_asleep))
                .on_thread_unpark(|| on_own_lane(|l| l.asleep.store(false, Ordering::SeqCst)))
                .enable_all()
                .build()?,
            waiting: Mutex::default(),
            aside: Mutex::default(),
            sockets: Mutex::default(),
            socket_time: AtomicU64::new(0),
            answers: Mutex::default(),
            // Away: it has an application to load first.
            turn: Turn(AtomicU64::new(1)),
            shared,
            shared_sockets,
            worker: AtomicWaker::new(),
            asleep: AtomicBool::new(false),
            has_room: AtomicBool::new(true),
            held: AtomicU8::new(OWN),
            stand_in: AtomicWaker::new(),
            stand_in_thread: OnceLock::new(),
        })
    }

    fn waiting(&self) -> MutexGuard<'_, VecDeque<RequestData>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn aside(&self) -> MutexGuard<'_, Option<RequestData>> {
        self.aside.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Some request waits that this worker may take.
    fn has_requests(&self) -> bool {
        !self.waiting().is_empty() || !self.shared.is_empty() || self.aside().is_some()
    }

    /// The request that came first, of its own and of those any worker may
    /// take. One of these stays aside while the older ones of the lane run.
    fn first_request(&self) -> Option<RequestData> {
        let (mut waiting, mut aside) = (self.waiting(), self.aside());
        if aside.is_none() {
            // Those whose client has given up are passed over.
            let shared = std::iter::from_fn(|| self.shared.try_recv().ok());
            *aside = shared.filter_map(pipeline::take_over).next();
        }
        let shared_first = match (waiting.front(), &*aside) {
            (Some(own), Some(shared)) => shared.enqueued_at < own.enqueued_at,
            (own, _) => own.is_none(),
        };
        let data = if shared_first {
            aside.take()
        } else {
            waiting.pop_front()
        }?;
        pipeline::record_wait(&data);
        Some(data)
    }

    /// Those that wait for this worker, for others to take.
    fn give_up_requests(&self) -> Vec<RequestData> {
        let mut left = Vec::from_iter(self.aside().take());
        left.extend(std::mem::take(&mut *self.waiting()));
        left
    }

    fn sockets(&self) -> MutexGuard<'_, VecDeque<Arc<WsMailbox>>> {
        self.sockets.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Only the worker writes it.
    fn socket_took(&self, time: Duration) {
        let last = u64::try_from(time.as_nanos()).unwrap_or(u64::MAX);
        let average = self.socket_time.load(Ordering::Relaxed);
        let average = average - average / 4 + last / 4;
        self.socket_time.store(average, Ordering::Relaxed);
    }

    /// How long a socket behind `others` waits for this worker.
    fn wait_behind(&self, others: usize) -> Duration {
        let one = self.socket_time.load(Ordering::Relaxed);
        Duration::from_nanos(one.saturating_mul(others as u64))
    }

    /// Some socket waits that this worker may take.
    fn has_sockets(&self) -> bool {
        self.shared_sockets
            .as_ref()
            .is_some_and(|shared| !shared.is_empty() || !self.sockets().is_empty())
    }

    /// The answers go to their connections. In the runtime only.
    fn hand_over(&self) {
        let answers = std::mem::take(&mut *self.answers.lock().unwrap_or_else(|e| e.into_inner()));
        for answer in answers {
            match answer {
                Answer::Request(to, answer) => {
                    // ignored: the client is gone
                    let _ = to.send(answer);
                }
                Answer::Socket(outbox) => outbox.flush(),
            }
        }
    }

    /// Leaves `answer` for when the connections are polled again. If that takes
    /// long, the stand-in does it.
    fn leave(&self, answer: Answer) {
        let mut answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        answers.push(answer);
        drop(answers);
        if self.held.load(Ordering::SeqCst) != OWN {
            self.stand_in.wake();
        }
    }

    /// The stand-in polls the connections from here on, until the worker is
    /// back.
    fn lend(&self) {
        if let Some(stand_in) = self.stand_in_thread.get() {
            if self.pass(OWN, LENT) {
                stand_in.unpark();
            }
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
        if !self.shared.is_empty() || self.has_sockets() {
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
            if has_room && self.has_requests() || self.has_sockets() {
                return Poll::Ready(Work::Jobs);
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

/// The runtime a connection was accepted on, for a request answered elsewhere:
/// the network wakes that one, whichever runtime the connection's tasks are on.
#[derive(Clone)]
pub(super) struct Home(Handle);

impl Home {
    /// The runtime for the tasks of the socket that `req` becomes.
    pub(super) fn of<B>(req: &hyper::Request<B>) -> Handle {
        match req.extensions().get::<Self>() {
            Some(home) => home.0.clone(),
            None => Handle::current(),
        }
    }
}

/// The runtime that answers `req`, read by a worker, in the worker's place.
pub(super) fn answered_elsewhere<B>(req: &mut hyper::Request<B>) -> Option<Handle> {
    let here = Handle::current();
    let own = here.runtime_flavor() == RuntimeFlavor::CurrentThread;
    let upgrades = own && hyper_tungstenite::is_upgrade_request(&*req);
    let rare = own && (upgrades || req.uri().path().starts_with("/_"));
    if upgrades {
        req.extensions_mut().insert(Home(here));
    }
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
    /// Where the next job is looked for first.
    source: usize,
    /// When the job it runs started, if that is a socket.
    socket_since: Option<Duration>,
}

impl<'a> Batch<'a> {
    pub(super) fn of(lane: &'a Lane) -> Self {
        Self {
            lane,
            started: Instant::now(),
            source: 0,
            socket_since: None,
        }
    }

    /// A request, a socket of the lane, a request, a socket any worker may
    /// take: none waits for the others to be empty. They are taken one at a
    /// time, because those that are left go elsewhere when this one takes long.
    /// No request without `has_room`.
    pub(super) fn next(&mut self, has_room: bool) -> Option<Job> {
        let now = self.started.elapsed();
        if let Some(since) = self.socket_since.take() {
            self.lane.socket_took(now.saturating_sub(since));
        }
        if now >= BATCH_TIME {
            return None;
        }
        let job = (0..4).find_map(|_| {
            let source = self.source;
            self.source = (source + 1) % 4;
            match source {
                0 | 2 if has_room => self.lane.first_request().map(Job::Request),
                1 => self.own_socket().map(Job::Socket),
                3 => self.shared_socket().map(Job::Socket),
                _ => None,
            }
        });
        if let Some(Job::Socket(_)) = job {
            self.socket_since = Some(now);
        }
        job
    }

    fn own_socket(&self) -> Option<Arc<WsMailbox>> {
        self.lane.sockets().pop_front()
    }

    fn shared_socket(&self) -> Option<Arc<WsMailbox>> {
        self.lane.shared_sockets.as_ref()?.try_recv().ok()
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
    LANE.with(|l| match &*l.borrow() {
        Some(lane) => lane.leave(Answer::Request(to, answer)),
        None => {
            // ignored: the client is gone
            let _ = to.send(answer);
        }
    });
}

/// The runtime the tasks of a socket live on, to know whether the worker that
/// sends to it is the one that polls it.
#[derive(Clone, Copy)]
pub(super) struct HomeId(Option<Id>);

impl HomeId {
    pub(super) fn here() -> Self {
        Self(Handle::try_current().ok().map(|h| h.id()))
    }

    /// `f` on the socket's lane, when this thread is its worker and runs a job.
    fn on_lane(self, f: impl FnOnce(&Lane)) -> bool {
        LANE.with(|l| {
            let lane = l.borrow();
            let own = lane.as_deref().filter(|lane| {
                Some(lane.runtime.handle().id()) == self.0
                    // Away from its connections.
                    && lane.turn.0.load(Ordering::Relaxed) & 1 == 1
            });
            own.map(f).is_some()
        })
    }

    /// True when `outbox` will be flushed by the lane it lives on: waking its
    /// task from there costs no system call.
    pub(super) fn flushes(self, outbox: &Outbox) -> bool {
        self.on_lane(|lane| lane.leave(Answer::Socket(outbox.clone())))
    }

    /// Much waits for the worker of this lane to be done with its job, which
    /// this thread runs: the stand-in need not wait to see that it is long.
    pub(super) fn flush_soon(self) {
        self.on_lane(Lane::lend);
    }
}

/// The lanes of a server, for who has a request to give to one that sleeps.
#[derive(Clone, Default)]
pub(super) struct Lanes(Arc<Vec<Arc<Lane>>>);

impl Lanes {
    pub(super) fn start(
        count: usize,
        shared: &Receiver<QueuedRequest>,
        sockets: Option<&Receiver<Arc<WsMailbox>>>,
    ) -> Self {
        let lanes: std::io::Result<Vec<_>> = (0..count)
            .map(|_| Lane::new(shared.clone(), sockets.cloned(), count).map(Arc::new))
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

    /// The workers read their own connections.
    pub(super) fn are_used(&self) -> bool {
        !self.0.is_empty()
    }

    pub(super) fn handles(&self) -> Vec<Handle> {
        self.0.iter().map(|l| l.runtime.handle().clone()).collect()
    }

    /// How many requests wait for the worker that read them, and how many may.
    pub(super) fn queue_stats(&self) -> (usize, usize) {
        let waiting = |l: &Arc<Lane>| l.waiting().len() + usize::from(l.aside().is_some());
        let waiting = self.0.iter().map(waiting).sum();
        (waiting, self.0.len() * CAPACITY)
    }

    /// Keeps `data` for the worker this thread is; back when it is not one,
    /// when it has enough to do, or when another worker has nothing to do.
    pub(super) fn keep(&self, data: RequestData) -> Option<RequestData> {
        self.keep_in(Lane::waiting, data, |_, others| others > 0)
    }

    /// [`Lanes::keep`] for a WebSocket that has events. Many take less time
    /// than a worker takes to wake up: they stay, whoever sleeps.
    pub(super) fn keep_socket(&self, socket: Arc<WsMailbox>) -> Option<Arc<WsMailbox>> {
        if self.take_sockets() {
            self.keep_in(Lane::sockets, socket, |lane, others| {
                lane.wait_behind(others) >= WORTH_WAKING
            })
        } else {
            Some(socket)
        }
    }

    fn keep_in<T>(
        &self,
        queue: impl Fn(&Lane) -> MutexGuard<'_, VecDeque<T>>,
        job: T,
        waits_long: impl Fn(&Lane, usize) -> bool,
    ) -> Option<T> {
        if self.0.is_empty() {
            return Some(job);
        }
        LANE.with(|l| {
            let lane = l.borrow();
            let Some(lane) = lane.as_ref() else {
                return Some(job);
            };
            let mut waiting = queue(lane);
            let another_sleeps = || self.0.iter().any(|l| l.asleep.load(Ordering::Relaxed));
            if waiting.len() >= CAPACITY || (waits_long(lane, waiting.len()) && another_sleeps()) {
                return Some(job);
            }
            waiting.push_back(job);
            drop(waiting);
            lane.ring();
            None
        })
    }

    /// The workers run the events of the WebSockets.
    fn take_sockets(&self) -> bool {
        self.0.first().is_some_and(|l| l.shared_sockets.is_some())
    }

    /// [`Lanes::wake_one`] for a WebSocket in the queue all workers share.
    pub(super) fn wake_one_for_sockets(&self) {
        if self.take_sockets() {
            self.wake_one();
        }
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
    pub(super) fn watch(&self, shared: &WorkerSender, turns: &WsTurns) -> std::io::Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        for lane in self.0.iter() {
            let (own, shared, turns) = (lane.clone(), shared.clone(), turns.clone());
            let stand_in = thread::Builder::new()
                .name("soli-stand-in".into())
                .spawn(move || stand_in(&own, &shared, &turns))?;
            lane.stand_in_thread
                .get_or_init(|| stand_in.thread().clone());
        }
        let lanes = self.0.clone();
        thread::Builder::new()
            .name("soli-watchdog".into())
            .spawn(move || watchdog(&lanes))?;
        Ok(())
    }
}

/// Puts a socket back in line. It is in no other queue: given up, it would
/// never be heard again.
async fn send_on(turns: WsTurns, mut socket: Arc<WsMailbox>) {
    while let Err(TrySendError::Full(back)) = turns.try_send(socket) {
        socket = back;
        tokio::time::sleep(TICK).await;
    }
}

fn stand_in(lane: &Lane, shared: &WorkerSender, turns: &WsTurns) {
    loop {
        while lane.held.load(Ordering::SeqCst) == OWN {
            thread::park();
        }
        for data in lane.give_up_requests() {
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
        let left = std::mem::take(&mut *lane.sockets());
        for socket in left {
            lane.runtime.spawn(send_on(turns.clone(), socket));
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

fn watchdog(lanes: &[Arc<Lane>]) {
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
            } else if turn & 1 == 1 {
                lane.lend();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve::pipeline::enqueue_tests::request_data;

    /// A lane where the requests that came `own`th wait, and the others in the
    /// queue all workers share.
    fn lane(own: &[u64], shared: &[u64]) -> std::io::Result<Lane> {
        let start = Instant::now();
        let came = |n: &u64| RequestData {
            path: n.to_string().into(),
            enqueued_at: Some(start + Duration::from_micros(*n)),
            ..request_data()
        };
        let (sender, receiver) = crossbeam_channel::unbounded();
        let lane = Lane::new(receiver, None, 1)?;
        lane.waiting().extend(own.iter().map(came));
        for data in shared.iter().map(came) {
            let admission = None;
            // ignored: the lane holds the other end
            let _ = sender.send(QueuedRequest { data, admission });
        }
        Ok(lane)
    }

    fn paths(requests: impl IntoIterator<Item = RequestData>) -> Vec<String> {
        requests.into_iter().map(|r| r.path.to_string()).collect()
    }

    /// The two queues were served in turn: a request in the longer one waited
    /// for as many of the other that had come after it.
    #[test]
    fn requests_run_in_the_order_they_came() -> std::io::Result<()> {
        let lane = lane(&[2, 3, 4, 7], &[1, 5, 6, 8, 9])?;
        let run = std::iter::from_fn(|| lane.first_request());
        assert_eq!(paths(run), ["1", "2", "3", "4", "5", "6", "7", "8", "9"]);
        assert!(!lane.has_requests());
        Ok(())
    }

    /// The worker holds the 3 while it runs the 1. If that takes long, others
    /// must find it.
    #[test]
    fn a_request_set_aside_is_not_lost() -> std::io::Result<()> {
        let lane = Arc::new(lane(&[1, 2], &[3])?);
        assert_eq!(paths(lane.first_request()), ["1"]);
        assert_eq!(Lanes(Arc::new(vec![lane.clone()])).queue_stats().0, 2);
        assert_eq!(paths(lane.give_up_requests()), ["3", "2"]);
        assert!(!lane.has_requests());
        Ok(())
    }
}
