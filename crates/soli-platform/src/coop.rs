//! Cooperative I/O hooks for stackful request coroutines (`serve::coroutine`).
//!
//! When a production worker runs requests on stackful coroutines, `solilang`
//! installs hooks here so workspace crates (`soli-stdlib`, `soli-ai`,
//! `soli-db`, …) can yield the worker thread during `sleep()` or blocking
//! network I/O without depending on the server runtime. Outside a coroutine
//! (CLI scripts, tests, `--dev`, wasm), calls fall back directly to
//! `std::thread::sleep` / inline execution with zero allocation overhead.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Callbacks supplied by the host runtime (`solilang`).
#[derive(Clone, Copy)]
pub struct CoopHooks {
    /// Whether the current thread is inside a suspendable request coroutine.
    pub can_yield: fn() -> bool,
    /// Record that a direct-mode request hit a yieldable wait so its route
    /// promotes to coroutines on subsequent requests.
    pub note_blocking_wait: fn(),
    /// Sleep for `dur`, yielding the current coroutine.
    pub sleep: fn(Duration),
    /// Execute a blocking closure on the runtime's blocking pool while
    /// yielding the current coroutine.
    pub run_blocking: fn(Box<dyn FnOnce() + Send>),
}

static HOOKS: OnceLock<CoopHooks> = OnceLock::new();

/// Install host cooperative I/O hooks. First call wins.
pub fn set_hooks(hooks: CoopHooks) {
    let _ = HOOKS.set(hooks);
}

/// Sleep cooperatively when inside a request coroutine, or via
/// `std::thread::sleep` otherwise.
#[inline]
pub fn sleep(dur: Duration) {
    if let Some(h) = HOOKS.get() {
        if (h.can_yield)() {
            (h.sleep)(dur);
            return;
        }
        (h.note_blocking_wait)();
    }
    std::thread::sleep(dur);
}

/// Run a blocking I/O closure cooperatively when inside a request coroutine
/// (offloading to Tokio's blocking pool so the worker serves other requests),
/// or inline with zero allocation overhead otherwise.
pub fn run_blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let Some(h) = HOOKS.get() else {
        return f();
    };
    if !(h.can_yield)() {
        (h.note_blocking_wait)();
        return f();
    }
    let slot: Arc<Mutex<Option<std::thread::Result<T>>>> = Arc::new(Mutex::new(None));
    let slot_w = slot.clone();
    (h.run_blocking)(Box::new(move || {
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        *slot_w.lock().unwrap_or_else(|e| e.into_inner()) = Some(out);
    }));
    let outcome = slot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .expect("cooperative blocking I/O task did not complete");
    match outcome {
        Ok(val) => val,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}
