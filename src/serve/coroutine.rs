//! Several requests on one worker: each runs on a coroutine of its own, and
//! hands the worker over while it waits on the network.
//!
//! A worker used to run a request from start to finish, so an action calling
//! a slow API held one of the (by default two) production workers for the
//! whole wait. With `SOLI_COROUTINES=1` the worker runs each request on a
//! stackful coroutine ([`corosensei`]); when the request's HTTP call would
//! block, [`drive`] polls the call's future from the coroutine, and while it
//! is pending suspends the coroutine — the worker serves other requests, and
//! the future's waker puts this one back on the worker's ready list. Soli code
//! does not change: no `await`, the call returns as before.
//!
//! What makes a request's state its own across a switch:
//! - its own VM and interpreter shell ([`Scheduler::start`]), sharing the
//!   worker's classes, functions and compiled code;
//! - the request-scoped thread-locals ([`crate::request_local`]), taken out
//!   when it suspends and put back when it resumes;
//! - `req`/`params`/`cookies` in the global environment and the view
//!   helpers' environment, saved and rewritten the same way.
//!
//! A request does not suspend — the call blocks as before — inside a
//! transaction, a `grouped` block, a render, a value's formatting, or a
//! [`NoYield`] section (a `stream` block). Off by default, and under `--dev`.

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::binary_heap::PeekMut;
use std::collections::{BinaryHeap, HashMap};
use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use corosensei::stack::DefaultStack;
use corosensei::{Coroutine, CoroutineResult, Yielder};
use crossbeam_channel as channel;

use crate::interpreter::environment::Environment;
use crate::interpreter::{Interpreter, Value};
use crate::request_local::RequestState;

/// Each coroutine's stack: the worker thread's own size (`SOLI_WORKER_STACK_MB`),
/// since the tree-walker recurses on it. Reserved, not committed: pages are
/// only touched as deep as a request goes.
fn stack_size() -> usize {
    super::server_constants::worker_stack_bytes()
}

/// Are coroutines on? On by default in production (opt out with
/// `SOLI_COROUTINES=0|false|off|no`), and off in `--dev`, where the hot reload
/// and the dev bar assume one request at a time.
pub(crate) fn enabled(dev_mode: bool) -> bool {
    !dev_mode
        && crate::platform::env::var("SOLI_COROUTINES")
            .map(|v| !matches!(v.trim(), "0" | "false" | "off" | "no"))
            .unwrap_or(true)
}

/// The most requests one worker runs at once, suspended ones included
/// (`SOLI_WORKER_CONCURRENCY`, default 32). See [`room`] for when it goes past
/// its share of [`BRISK`].
fn concurrency() -> usize {
    crate::platform::env::var("SOLI_WORKER_CONCURRENCY")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(32)
}

/// How many requests the workers together run at once while their waits are
/// short. A database next door answers in a fraction of a millisecond: more
/// requests in flight only queue there, and each holds a stack and a VM.
const BRISK: usize = 64;

/// A worker's share of [`BRISK`] is at least this, and an idle one keeps the
/// stacks and VMs of as many.
const FEW: usize = 4;

/// A wait that lasts longer is a slow one: the worker has time for others.
const SLOW_WAIT: Duration = Duration::from_millis(1);

/// A route is slow from this score, see [`learn`].
const SLOW_ROUTE: u8 = 8;

/// Finished requests between two looks at how many stacks and VMs are of use.
const WINDOW: u32 = 4096;

/// May a worker take another request?
#[derive(Debug, PartialEq)]
pub(crate) enum Room {
    Yes,
    /// Not now; when a wait turns slow, unless one ends before.
    In(Duration),
    /// Not before a request goes on or finishes.
    No,
}

/// Whether a worker with `running` suspended requests takes another. `brisk`
/// is how long each one on a route not known to be slow has waited so far.
///
/// Always below its `share`, never at `max`. In between, the slow ones do not
/// count: a worker whose requests wait for a slow API takes others up to `max`.
fn room(running: usize, share: usize, max: usize, brisk: impl Iterator<Item = Duration>) -> Room {
    if running >= max {
        return Room::No;
    }
    if running < share {
        return Room::Yes;
    }
    let (mut count, mut longest) = (0, Duration::ZERO);
    for waited in brisk.filter(|waited| *waited < SLOW_WAIT) {
        count += 1;
        longest = longest.max(waited);
    }
    if count < share {
        Room::Yes
    } else {
        Room::In(SLOW_WAIT - longest)
    }
}

/// A route's score after a wait: up for a slow one, down for a short one. It
/// takes a run of either to change side, so that a hiccup of the database does
/// not.
fn learn(score: u8, waited: Duration) -> u8 {
    if waited >= SLOW_WAIT {
        (score + 1).min(2 * SLOW_ROUTE - 1)
    } else {
        score.saturating_sub(1)
    }
}

/// A suspended request can go on.
pub(crate) struct Woken {
    id: u64,
    at: Instant,
}

type CoYielder = Yielder<(), ()>;

/// The coroutine running on this thread, if any.
#[derive(Clone, Copy)]
struct Current {
    yielder: *const CoYielder,
    id: u64,
}

thread_local! {
    /// Set while a coroutine runs, cleared while it is suspended.
    static CURRENT: Cell<Option<Current>> = const { Cell::new(None) };
    /// Where a waker sends the id of the coroutine to resume.
    static READY_TX: RefCell<Option<channel::Sender<Woken>>> = const { RefCell::new(None) };
    /// The worker's global environment, for the request globals.
    static GLOBAL_ENV: RefCell<Option<Rc<RefCell<Environment>>>> = const { RefCell::new(None) };
    /// Open [`NoYield`] sections.
    static NO_YIELD: Cell<usize> = const { Cell::new(0) };
    /// Set while the scheduler runs a request directly, on the worker.
    static DIRECT: Cell<bool> = const { Cell::new(false) };
    /// That direct request reached a wait it could have suspended at.
    static WOULD_WAIT: Cell<bool> = const { Cell::new(false) };
    /// When the requests that sleep on this worker go on, the first on top.
    static ALARMS: RefCell<BinaryHeap<Reverse<(Instant, u64)>>> =
        const { RefCell::new(BinaryHeap::new()) };
}

/// How long until the next request that sleeps goes on; zero when it could
/// already. `None` when none sleeps, which costs no look at the clock.
fn next_alarm() -> Option<Duration> {
    let due = ALARMS.with(|a| a.borrow().peek().map(|Reverse((due, _))| *due))?;
    Some(due.saturating_duration_since(Instant::now()))
}

/// While alive, the current request does not suspend: its I/O blocks.
pub(crate) struct NoYield(());

impl NoYield {
    pub(crate) fn enter() -> Self {
        NO_YIELD.with(|n| n.set(n.get() + 1));
        NoYield(())
    }
}

impl Drop for NoYield {
    fn drop(&mut self) {
        let _ = NO_YIELD.try_with(|n| n.set(n.get().saturating_sub(1)));
    }
}

/// May the current code suspend its request here?
pub(crate) fn can_yield() -> bool {
    CURRENT.with(|c| c.get().is_some()) && suspendable_here()
}

/// Nothing in progress that a suspension would break.
fn suspendable_here() -> bool {
    NO_YIELD.with(|n| n.get() == 0)
        && !crate::interpreter::builtins::model::crud::has_active_tx()
        && !crate::interpreter::builtins::model::batch::in_block()
        && !crate::interpreter::value::formatting_in_progress()
}

/// Called where a wait blocks because it could not suspend. A request the
/// scheduler ran directly (its route never waited before) that reaches a
/// wait it could have suspended at marks its route: the next ones run on a
/// coroutine. One read of a thread-local when nothing runs directly.
pub(crate) fn note_blocking_wait() {
    if DIRECT.with(|d| d.get()) && suspendable_here() {
        WOULD_WAIT.with(|w| w.set(true));
    }
}

/// The route a request is grouped under, for [`Scheduler`]'s choice:
/// the method and the path, with segments that look like ids (a digit, or
/// more than 24 bytes) counted as one. A wrong grouping only costs speed —
/// a request on a coroutine it did not need, or one wait that blocks.
fn route_key(method: &str, path: &str) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    static SEED: std::sync::OnceLock<ahash::RandomState> = std::sync::OnceLock::new();
    let mut hasher = SEED.get_or_init(ahash::RandomState::new).build_hasher();
    hasher.write(method.as_bytes());
    let path = path.split('?').next().unwrap_or(path);
    for segment in path.split('/') {
        hasher.write_u8(b'/');
        if segment.len() > 24 || segment.bytes().any(|b| b.is_ascii_digit()) {
            hasher.write_u8(0);
        } else {
            hasher.write(segment.as_bytes());
        }
    }
    hasher.finish()
}

/// How many routes a worker remembers as waiting; past it, it forgets them
/// all and learns again.
const MAX_WAITING_ROUTES: usize = 4096;

/// Wakes a suspended coroutine: sends its id to its worker, once per wait.
struct WakeFlag {
    id: u64,
    woken: AtomicBool,
    tx: channel::Sender<Woken>,
    /// Where the worker sleeps when it reads its own connections.
    lane: Option<Arc<super::worker_io::Lane>>,
}

impl Wake for WakeFlag {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        if !self.woken.swap(true, Ordering::AcqRel) {
            // The wait ends here: a busy worker resumes the request later.
            let at = Instant::now();
            // ignored: the worker is gone
            let _ = self.tx.send(Woken { id: self.id, at });
            if let Some(lane) = &self.lane {
                lane.ring();
            }
        }
    }
}

/// The request globals as they are now, to write back on resume.
struct Globals(Vec<(Rc<RefCell<Environment>>, &'static str, Value)>);

impl Globals {
    fn save() -> Self {
        let mut saved = Vec::new();
        let mut keep = |env: Rc<RefCell<Environment>>, names: &[&'static str]| {
            for name in names {
                if let Some(value) = env.borrow().get(name) {
                    saved.push((env.clone(), *name, value));
                }
            }
        };
        if let Some(env) = GLOBAL_ENV.with(|g| g.borrow().clone()) {
            keep(env, &super::request_scope::GLOBAL_NAMES);
        }
        if let Some(env) = crate::interpreter::builtins::template::helper_env() {
            keep(
                env,
                &crate::interpreter::builtins::template::HELPER_REQUEST_NAMES,
            );
        }
        Globals(saved)
    }

    fn restore(self) {
        for (env, name, value) in self.0 {
            env.borrow_mut().define_or_update(name, value);
        }
    }
}

/// Runs `future` to completion from the current coroutine, suspending it
/// while the future is pending. Its I/O is driven by `handle`'s runtime; the
/// future itself is polled here, on the worker thread, with this request's
/// state in place — so it may hold `Value`s and write the dev logs.
///
/// Call only when [`can_yield`] said yes.
pub(crate) fn drive<F: Future>(handle: &tokio::runtime::Handle, future: F) -> F::Output {
    let current = CURRENT
        .with(|c| c.get())
        .expect("coroutine::drive outside a coroutine");
    let tx = READY_TX
        .with(|t| t.borrow().clone())
        .expect("coroutine::drive on a thread without a scheduler");
    let flag = Arc::new(WakeFlag {
        id: current.id,
        woken: AtomicBool::new(false),
        tx,
        lane: super::worker_io::current(),
    });
    let waker = Waker::from(flag.clone());
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        let polled = {
            let _runtime = handle.enter();
            future.as_mut().poll(&mut cx)
        };
        if let Poll::Ready(value) = polled {
            return value;
        }
        // Woken while it was being polled: poll again rather than sleep.
        if flag.woken.swap(false, Ordering::AcqRel) {
            continue;
        }
        suspend(current);
        flag.woken.store(false, Ordering::Release);
    }
}

/// Lets the worker run others until the scheduler resumes `current`, the
/// request that runs, which finds its state as it left it.
fn suspend(current: Current) {
    let state = RequestState::capture();
    let globals = Globals::save();
    CURRENT.with(|c| c.set(None));
    // SAFETY: the yielder belongs to the coroutine running this code; it
    // lives as long as that coroutine, which is suspended right here.
    unsafe { (*current.yielder).suspend(()) };
    CURRENT.with(|c| c.set(Some(current)));
    globals.restore();
    state.restore();
}

/// Sleep for `dur`: the request alone when it runs on a coroutine, or else its
/// thread.
///
/// The worker keeps the time itself. With the timers of the server's runtime,
/// all workers took the same lock to set one, and a single thread rang for
/// every request that slept on any of them.
pub(crate) fn sleep(dur: Duration) {
    if dur.is_zero() {
        return;
    }
    let current = CURRENT.with(Cell::get).filter(|_| can_yield());
    let due = Instant::now().checked_add(dur);
    let (Some(current), Some(due)) = (current, due) else {
        note_blocking_wait();
        std::thread::sleep(dur);
        return;
    };
    ALARMS.with(|a| a.borrow_mut().push(Reverse((due, current.id))));
    // Something it waited for earlier may still wake it.
    while Instant::now() < due {
        suspend(current);
    }
}

/// Run a blocking I/O closure on Tokio's blocking pool while yielding the
/// current coroutine, or inline if not yielding / no Tokio handle is bound.
pub(crate) fn run_blocking_boxed(task: Box<dyn FnOnce() + Send>) {
    if can_yield() {
        if let Some(handle) = super::get_tokio_handle() {
            let join = handle.spawn_blocking(task);
            // ignored: coop::run_blocking handles cancellation via BlockingSlot::Pending
            let _ = drive(&handle, join);
            return;
        }
    }
    note_blocking_wait();
    task();
}

/// What a finished request hands back to the worker.
struct Done {
    vm: Option<crate::vm::Vm>,
}

type Task = Coroutine<(), (), Done, DefaultStack>;

/// `body`, which the build refuses if `corosensei` would refuse it when a
/// request starts: it panics on more than 1 KiB, and that is every request of
/// a route that waits.
fn transferable<F>(body: F) -> F {
    const { assert!(size_of::<F>() <= 1024) };
    body
}

/// The coroutines of one worker.
/// A request started and not finished: between two calls of the scheduler, one
/// that waits.
struct Running {
    task: Task,
    route: u64,
    /// When the wait began.
    since: Instant,
}

pub(crate) struct Scheduler {
    max: usize,
    /// This worker's part of [`BRISK`].
    share: usize,
    /// Routes ([`route_key`]) seen waiting on the network, with their score
    /// ([`learn`]): their requests run on a coroutine. Every other request runs
    /// directly on the worker, as without coroutines, and costs nothing more.
    waiting_routes: ahash::AHashMap<u64, u8>,
    ready_rx: channel::Receiver<Woken>,
    tasks: HashMap<u64, Running>,
    next_id: u64,
    stacks: Vec<DefaultStack>,
    vms: Vec<crate::vm::Vm>,
    /// The most requests at once in this [`WINDOW`], and how many finished.
    peak: usize,
    finished: u32,
}

impl Scheduler {
    /// A scheduler for this worker thread, one of `workers` that share
    /// [`BRISK`]; `global_env` is its interpreter's.
    pub(crate) fn new(global_env: Rc<RefCell<Environment>>, workers: usize) -> Self {
        let (ready_tx, ready_rx) = channel::unbounded();
        READY_TX.with(|t| *t.borrow_mut() = Some(ready_tx));
        // Queries of a suspended request must progress while the worker
        // serves others: this worker's DB I/O goes to the shared runtime.
        crate::interpreter::builtins::http_class::use_shared_db_reactor_on_this_thread();
        GLOBAL_ENV.with(|g| *g.borrow_mut() = Some(global_env));
        Self {
            max: concurrency(),
            share: (BRISK / workers.max(1)).max(FEW),
            waiting_routes: ahash::AHashMap::new(),
            ready_rx,
            tasks: HashMap::new(),
            next_id: 1,
            stacks: Vec::new(),
            vms: Vec::new(),
            peak: 0,
            finished: 0,
        }
    }

    /// Room for another request?
    pub(crate) fn room(&self) -> Room {
        let running = self.tasks.len();
        // Past its share, a request that can go on goes first. It also means
        // that those left are still waiting, whatever ran meanwhile.
        if running >= self.share
            && (!self.ready_rx.is_empty() || next_alarm() == Some(Duration::ZERO))
        {
            return Room::No;
        }
        let brisk = self.tasks.values().filter(|r| !self.is_slow(r.route));
        room(
            running,
            self.share,
            self.max,
            brisk.map(|r| r.since.elapsed()),
        )
    }

    fn is_slow(&self, route: u64) -> bool {
        self.waiting_routes
            .get(&route)
            .is_some_and(|score| *score >= SLOW_ROUTE)
    }

    /// Requests started and not finished.
    pub(crate) fn running(&self) -> usize {
        self.tasks.len()
    }

    fn spares(&self) -> usize {
        self.stacks.len().max(self.vms.len())
    }

    /// Does an idle worker hold more stacks and VMs than it needs?
    pub(crate) fn has_spares(&self) -> bool {
        self.spares() > FEW
    }

    /// Frees the stacks and VMs past what `requests` at once need.
    pub(crate) fn trim(&mut self, requests: usize) {
        let spares = requests.max(FEW).saturating_sub(self.tasks.len());
        self.stacks.truncate(spares);
        self.vms.truncate(spares);
    }

    /// Where the wakers send ids: a channel the worker selects on.
    pub(crate) fn ready(&self) -> &channel::Receiver<Woken> {
        &self.ready_rx
    }

    /// Starts `data` on a coroutine of its own and runs it until it finishes
    /// or first suspends.
    pub(crate) fn start(
        &mut self,
        interpreter: &mut Interpreter,
        worker_vm: &mut Option<crate::vm::Vm>,
        data: super::RequestData,
        dev_mode: bool,
    ) {
        let key = route_key(&data.method, &data.path);
        if !self.waiting_routes.contains_key(&key) {
            // A route that has not waited yet runs on the worker itself: a
            // coroutine costs ~100 ns a request, which a route that never
            // waits would pay for nothing. If it does wait, that wait blocks
            // once and the route moves to coroutines.
            DIRECT.with(|d| d.set(true));
            WOULD_WAIT.with(|w| w.set(false));
            super::dispatch_http_request(interpreter, worker_vm, data, dev_mode);
            DIRECT.with(|d| d.set(false));
            if WOULD_WAIT.with(|w| w.replace(false)) {
                if self.waiting_routes.len() >= MAX_WAITING_ROUTES {
                    self.waiting_routes.clear();
                }
                self.waiting_routes.insert(key, 0);
            }
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut shell = interpreter.coroutine_shell();
        let mut vm = worker_vm.as_ref().map(|worker| match self.vms.pop() {
            // A VM back from an earlier request already holds the worker's
            // globals; the request names (`req`, `params`, `cookies`) are
            // written by the handler call. Copying the globals again is most
            // of what a request on a coroutine costs.
            Some(vm) => vm,
            None => {
                let mut vm = crate::vm::Vm::new();
                vm.globals.clone_from(&worker.globals);
                vm.check_return_types = worker.check_return_types;
                vm
            }
        });
        let stack = match self.stacks.pop() {
            Some(stack) => stack,
            None => match DefaultStack::new(stack_size()) {
                Ok(stack) => stack,
                Err(e) => {
                    // No stack to be had: serve it the old way.
                    eprintln!("[soli] coroutine stack: {e}; serving the request directly");
                    let mut direct = worker_vm.take();
                    super::dispatch_http_request(&mut shell, &mut direct, data, dev_mode);
                    *worker_vm = direct;
                    return;
                }
            },
        };
        let data = Box::new(data);
        let body = move |yielder: &CoYielder, ()| {
            CURRENT.with(|c| {
                c.set(Some(Current {
                    yielder: yielder as *const CoYielder,
                    id,
                }))
            });
            // The request state is what a suspended request's capture left
            // (the initial values) or what the last finished one left, as
            // between two requests without coroutines: the request path
            // resets what it reads.
            super::dispatch_http_request(&mut shell, &mut vm, *data, dev_mode);
            CURRENT.with(|c| c.set(None));
            Done { vm: vm.take() }
        };
        let task = Coroutine::with_stack(stack, transferable(body));
        let since = Instant::now();
        let route = key;
        self.tasks.insert(id, Running { task, route, since });
        self.peak = self.peak.max(self.tasks.len());
        self.run(id);
    }

    /// Resumes a woken coroutine, if it is still waiting. A stale or repeated
    /// wake finds it gone or polls a future still pending: harmless.
    pub(crate) fn resume(&mut self, woken: Woken) {
        let Some(running) = self.tasks.get(&woken.id) else {
            return;
        };
        // A stale wake is older than the wait: it says nothing of it.
        if let Some(waited) = woken.at.checked_duration_since(running.since) {
            if let Some(score) = self.waiting_routes.get_mut(&running.route) {
                *score = learn(*score, waited);
            }
        }
        self.run(woken.id);
    }

    /// Runs coroutine `id` until it finishes or waits.
    fn run(&mut self, id: u64) {
        let Some(running) = self.tasks.get_mut(&id) else {
            return;
        };
        match running.task.resume(()) {
            CoroutineResult::Yield(()) => running.since = Instant::now(),
            CoroutineResult::Return(done) => {
                let running = self.tasks.remove(&id).expect("task present");
                self.stacks.push(running.task.into_stack());
                if let Some(mut vm) = done.vm {
                    vm.reset();
                    self.vms.push(vm);
                }
                self.finished += 1;
                if self.finished == WINDOW {
                    // One less each time: bursts that come back find theirs.
                    let held = self.tasks.len() + self.spares();
                    self.trim(self.peak.max(held.saturating_sub(1)));
                    self.peak = self.tasks.len();
                    self.finished = 0;
                }
            }
        }
    }

    /// Resumes every coroutine whose wait is over.
    pub(crate) fn resume_ready(&mut self) {
        self.resume_rested();
        while let Ok(woken) = self.ready_rx.try_recv() {
            self.resume(woken);
        }
    }

    /// Resumes those that have slept long enough.
    pub(crate) fn resume_rested(&mut self) {
        if ALARMS.with(|a| a.borrow().is_empty()) {
            return;
        }
        // Read once: one that sleeps again waits for the next call.
        let now = Instant::now();
        let next = || {
            ALARMS.with(|a| {
                let mut alarms = a.borrow_mut();
                let first = alarms.peek_mut().filter(|first| first.0 .0 <= now)?;
                let Reverse((at, id)) = PeekMut::pop(first);
                Some(Woken { id, at })
            })
        };
        while let Some(woken) = next() {
            self.resume(woken);
        }
    }

    /// How long until one has, for the worker not to wait longer.
    pub(crate) fn next_alarm(&self) -> Option<Duration> {
        next_alarm()
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        // A suspended coroutine is dropped by unwinding its stack with a
        // panic that the request's own `catch_unwind` would swallow, which
        // aborts the process. The worker is going away: let them go unrun.
        for (_, running) in self.tasks.drain() {
            std::mem::forget(running.task);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::request_local! {
        static WHO: RefCell<Option<&'static str>> = const { RefCell::new(None) };
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap()
    }

    /// A coroutine that sets its request state, waits `wait`, and reports
    /// what it sees afterwards.
    fn request(
        id: u64,
        name: &'static str,
        wait: Duration,
        handle: tokio::runtime::Handle,
    ) -> Coroutine<(), (), Option<&'static str>, DefaultStack> {
        Coroutine::with_stack(
            DefaultStack::new(256 * 1024).unwrap(),
            move |yielder: &CoYielder, ()| {
                CURRENT.with(|c| {
                    c.set(Some(Current {
                        yielder: yielder as *const CoYielder,
                        id,
                    }))
                });
                WHO.set(Some(name));
                assert!(can_yield());
                drive(&handle, async move { tokio::time::sleep(wait).await });
                let seen = WHO.with(|w| *w.borrow());
                CURRENT.with(|c| c.set(None));
                seen
            },
        )
    }

    const SHORT: Duration = Duration::from_micros(200);

    #[test]
    fn past_its_share_a_worker_waits_for_a_slow_one() {
        let waits = |waited: &[Duration]| room(waited.len(), 4, 32, waited.iter().copied());
        assert_eq!(waits(&[SHORT; 3]), Room::Yes);
        assert_eq!(waits(&[SHORT; 4]), Room::In(SLOW_WAIT - SHORT));
        // The first to turn slow is the one that has waited the longest.
        let older = Duration::from_micros(900);
        assert_eq!(
            waits(&[SHORT, older, SHORT, SHORT]),
            Room::In(SLOW_WAIT - older)
        );
        // It is slow from then on: its place goes to another.
        assert_eq!(waits(&[SHORT, SLOW_WAIT, SHORT, SHORT]), Room::Yes);
        assert_eq!(waits(&[SHORT, SLOW_WAIT, SHORT, SHORT, SHORT]), {
            Room::In(SLOW_WAIT - SHORT)
        });
    }

    #[test]
    fn requests_that_wait_for_long_fill_a_worker_up_to_its_limit() {
        // None of them is on a route known to be brisk.
        assert_eq!(room(31, 4, 32, std::iter::empty()), Room::Yes);
        assert_eq!(room(32, 4, 32, std::iter::empty()), Room::No);
        // A limit below the share is a limit.
        assert_eq!(room(1, 4, 2, [SHORT].into_iter()), Room::Yes);
        assert_eq!(room(2, 4, 2, [SHORT; 2].into_iter()), Room::No);
    }

    #[test]
    fn the_workers_share_what_a_fast_database_can_take() {
        for (workers, share) in [(1, 64), (2, 32), (4, 16), (16, 4), (64, 4)] {
            with_scheduler_of(workers, move |s| assert_eq!(s.share, share, "{workers}"));
        }
    }

    #[test]
    fn a_route_changes_side_after_a_run_of_waits_not_after_one() {
        let after = |score, waits: &[Duration]| waits.iter().fold(score, |s, w| learn(s, *w));
        assert_eq!(after(0, &[SHORT; 3]), 0);
        assert!(after(0, &[SLOW_WAIT; 7]) < SLOW_ROUTE);
        assert!(after(0, &[SLOW_WAIT; 8]) >= SLOW_ROUTE);
        // However long it has been slow, as many short waits bring it back.
        let slow = after(0, &[SLOW_WAIT; 1000]);
        assert!(after(slow, &[SHORT; 7]) >= SLOW_ROUTE);
        assert!(after(slow, &[SHORT; 8]) < SLOW_ROUTE);
    }

    /// `check` on a scheduler, on a thread of its own.
    fn with_scheduler(check: impl FnOnce(Scheduler) + Send + 'static) {
        with_scheduler_of(16, check);
    }

    fn with_scheduler_of(workers: usize, check: impl FnOnce(Scheduler) + Send + 'static) {
        std::thread::spawn(move || {
            let env = Rc::new(RefCell::new(Environment::new()));
            check(Scheduler::new(env, workers));
        })
        .join()
        .unwrap();
    }

    /// As many finished requests at once leave these.
    fn leave_spares(scheduler: &mut Scheduler, requests: usize) {
        for _ in 0..requests {
            scheduler
                .stacks
                .push(DefaultStack::new(256 * 1024).unwrap());
            scheduler.vms.push(crate::vm::Vm::new());
        }
    }

    #[test]
    fn an_idle_worker_frees_what_a_burst_left() {
        with_scheduler(|mut scheduler| {
            leave_spares(&mut scheduler, FEW);
            assert!(!scheduler.has_spares(), "what every load needs is kept");
            leave_spares(&mut scheduler, 28);
            assert!(scheduler.has_spares());
            scheduler.trim(0);
            assert_eq!((scheduler.stacks.len(), scheduler.vms.len()), (4, 4));
            assert!(!scheduler.has_spares());
        });
    }

    #[test]
    fn a_worker_that_never_rests_frees_them_too() {
        with_scheduler(|mut scheduler| {
            leave_spares(&mut scheduler, 32);
            scheduler.peak = 32;
            let finish = |scheduler: &mut Scheduler, count: u32| {
                for id in 0..u64::from(count) {
                    let stack = scheduler.stacks.pop().unwrap();
                    let vm = scheduler.vms.pop();
                    let task = Coroutine::with_stack(stack, move |_: &CoYielder, ()| Done { vm });
                    let since = Instant::now();
                    let route = 0;
                    scheduler.tasks.insert(id, Running { task, route, since });
                    scheduler.peak = scheduler.peak.max(scheduler.tasks.len());
                    scheduler.run(id);
                }
            };
            finish(&mut scheduler, WINDOW - 1);
            assert_eq!(scheduler.stacks.len(), 32);
            // The window that saw the burst ends: 32 at once were of use.
            finish(&mut scheduler, 1);
            assert_eq!(scheduler.stacks.len(), 32);
            // From the next on, one at a time was: they go one by one.
            finish(&mut scheduler, WINDOW);
            assert_eq!((scheduler.stacks.len(), scheduler.vms.len()), (31, 31));
            finish(&mut scheduler, 40 * WINDOW);
            assert_eq!((scheduler.stacks.len(), scheduler.vms.len()), (4, 4));
        });
    }

    /// Starts a request that sleeps for `millis`, then tells its `id`.
    fn start_sleeper(scheduler: &mut Scheduler, id: u64, millis: u64, tell: &channel::Sender<u64>) {
        let tell = tell.clone();
        let stack = DefaultStack::new(256 * 1024).unwrap();
        let task = Coroutine::with_stack(stack, move |yielder: &CoYielder, ()| {
            CURRENT.with(|c| c.set(Some(Current { yielder, id })));
            sleep(Duration::from_millis(millis));
            CURRENT.with(|c| c.set(None));
            tell.send(id).unwrap();
            Done { vm: None }
        });
        let since = Instant::now();
        let route = 0;
        scheduler.tasks.insert(id, Running { task, route, since });
        scheduler.run(id);
    }

    /// With no runtime on the thread: the worker's own waits are enough.
    #[test]
    fn requests_that_sleep_go_on_when_their_time_has_come() {
        with_scheduler(|mut scheduler| {
            assert_eq!(scheduler.next_alarm(), None);
            let (tell, told) = channel::unbounded();
            let started = Instant::now();
            for (id, millis) in [(1, 60), (2, 20), (3, 40), (4, 0)] {
                start_sleeper(&mut scheduler, id, millis, &tell);
            }
            assert_eq!(told.try_recv(), Ok(4), "it has nothing to wait for");
            scheduler.resume_rested();
            assert_eq!(scheduler.running(), 3, "none has slept enough");
            while let Some(wait) = scheduler.next_alarm() {
                assert!(wait <= Duration::from_millis(60));
                std::thread::sleep(wait);
                scheduler.resume_rested();
            }
            assert!(started.elapsed() >= Duration::from_millis(60));
            assert_eq!(told.try_iter().collect::<Vec<_>>(), [2, 3, 1]);
            assert_eq!(scheduler.running(), 0);
        });
    }

    /// An API that answers late wakes a request that has given up on it.
    #[test]
    fn a_request_that_sleeps_is_not_woken_by_something_else() {
        with_scheduler(|mut scheduler| {
            let (tell, told) = channel::unbounded();
            start_sleeper(&mut scheduler, 1, 50, &tell);
            let at = Instant::now();
            scheduler.resume(Woken { id: 1, at });
            assert_eq!(scheduler.running(), 1);
            std::thread::sleep(Duration::from_millis(50));
            scheduler.resume_rested();
            assert_eq!(told.try_recv(), Ok(1));
            assert_eq!(scheduler.next_alarm(), None);
        });
    }

    #[test]
    fn a_suspended_request_gets_its_own_state_back() {
        std::thread::spawn(|| {
            let rt = runtime();
            let (tx, rx) = channel::unbounded();
            READY_TX.with(|t| *t.borrow_mut() = Some(tx));

            let mut a = request(1, "a", Duration::from_millis(80), rt.handle().clone());
            let mut b = request(2, "b", Duration::from_millis(10), rt.handle().clone());
            assert!(
                matches!(a.resume(()), CoroutineResult::Yield(())),
                "A waits"
            );
            assert_eq!(WHO.with(|w| *w.borrow()), None, "A's state is put away");
            assert!(
                matches!(b.resume(()), CoroutineResult::Yield(())),
                "B waits"
            );

            // B's wait ends first: it finishes with its own state.
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap().id, 2);
            assert!(matches!(b.resume(()), CoroutineResult::Return(Some("b"))));
            // Then A, which must see "a", not what B left behind.
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap().id, 1);
            assert!(matches!(a.resume(()), CoroutineResult::Return(Some("a"))));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn routes_group_their_ids_and_keep_their_names_apart() {
        assert_eq!(
            route_key("GET", "/orders/123/pay"),
            route_key("GET", "/orders/987/pay")
        );
        assert_eq!(
            route_key("GET", "/u/01a189d6-c9bf-70a5-af36-4ef5a15607aa"),
            route_key("GET", "/u/01a18c08-1009-7b27-b365-8afd1afc150e")
        );
        assert_eq!(route_key("GET", "/io?id=1"), route_key("GET", "/io?id=2"));
        assert_ne!(
            route_key("GET", "/orders/1/pay"),
            route_key("GET", "/orders/1/refund")
        );
        assert_ne!(route_key("GET", "/io"), route_key("POST", "/io"));
    }

    #[test]
    fn a_direct_request_that_blocks_on_a_wait_is_noted_once_allowed() {
        std::thread::spawn(|| {
            note_blocking_wait();
            assert!(!WOULD_WAIT.with(|w| w.get()), "nothing runs directly");
            DIRECT.with(|d| d.set(true));
            {
                let _guard = NoYield::enter();
                note_blocking_wait();
                assert!(!WOULD_WAIT.with(|w| w.get()), "a render could not suspend");
            }
            note_blocking_wait();
            assert!(WOULD_WAIT.with(|w| w.get()));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn session_writer_finishes_a_pending_db_wait_before_yielding() {
        use crate::interpreter::builtins::{http_class::block_on_db, session_lifetime::id_lock};
        std::thread::spawn(|| {
            let rt = runtime();
            crate::serve::set_tokio_handle(rt.handle().clone());
            let mut co: Coroutine<(), (), (), DefaultStack> = Coroutine::with_stack(
                DefaultStack::new(512 * 1024).unwrap(),
                |yielder: &CoYielder, ()| {
                    CURRENT.with(|c| {
                        c.set(Some(Current {
                            yielder: yielder as *const CoYielder,
                            id: 1,
                        }))
                    });
                    assert!(can_yield());
                    {
                        let _session = id_lock("shared-session");
                        // A second coroutine taking this lock on the same
                        // worker would prevent this one from ever resuming.
                        assert!(!can_yield());
                        block_on_db(async { tokio::time::sleep(Duration::from_millis(1)).await });
                    }
                    assert!(can_yield());
                    let outer = NoYield::enter();
                    drop(id_lock("shared-session"));
                    assert!(!can_yield());
                    drop(outer);
                    assert!(can_yield());
                    CURRENT.with(|c| c.set(None));
                },
            );
            assert!(matches!(co.resume(()), CoroutineResult::Return(())));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn nothing_yields_outside_a_coroutine_or_inside_a_no_yield_section() {
        std::thread::spawn(|| {
            assert!(!can_yield());
            let rt = runtime();
            let (tx, _rx) = channel::unbounded();
            READY_TX.with(|t| *t.borrow_mut() = Some(tx));
            let mut co: Coroutine<(), (), bool, DefaultStack> = Coroutine::with_stack(
                DefaultStack::new(256 * 1024).unwrap(),
                |yielder: &CoYielder, ()| {
                    CURRENT.with(|c| {
                        c.set(Some(Current {
                            yielder: yielder as *const CoYielder,
                            id: 9,
                        }))
                    });
                    let _guard = NoYield::enter();
                    let blocked = !can_yield();
                    CURRENT.with(|c| c.set(None));
                    blocked
                },
            );
            assert!(matches!(co.resume(()), CoroutineResult::Return(true)));
            drop(rt);
        })
        .join()
        .unwrap();
    }
}
