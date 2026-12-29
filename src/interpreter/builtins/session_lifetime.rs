//! Rules every server-side session store applies the same way.
//!
//! - **One writer per session id at a time.** A store that writes a session by
//!   loading it, changing it and saving it back (disk, SoliDB, SoliKV) raced
//!   `destroy` and `regenerate`: a write that loaded the session before the
//!   delete and saved it after brought the whole session back, `user_id`
//!   included, so a logout did not log out a client that kept writing. Each
//!   of those steps now holds the lock of its id ([`id_lock`]), and a write
//!   whose session is gone does nothing. The locks are per process: between
//!   processes, SoliDB and SoliKV write only over the session that was read
//!   ([`rewrite`]), and a disk store is one process's.
//! - **An absolute lifetime** ([`max_lifetime_secs`]): the TTL slides, so a
//!   session kept busy never expired, and neither did a stolen id kept busy.
//!   `SOLI_SESSION_MAX_LIFETIME` (seconds, default 30 days, `0` = none) caps
//!   it counted from creation; `session_regenerate()` starts a new session.
//!   The cookie driver already had it.
//! - **An expired session is not read, written nor carried over** by any
//!   store, whether or not the request asked `exists` first: a WebSocket
//!   frame holds its session's id to its format only, and a write there
//!   brought an expired session back for a whole TTL.
//! - **Reads keep a session alive too** ([`needs_refresh`]): the TTL moved
//!   only on writes, so a user who only read pages was signed out mid-visit.
//!   A read refreshes the stamp once a quarter of the TTL has passed, not on
//!   every request.
//! - **Expired sessions are swept from session creation** ([`cleanup_due`]):
//!   the sweep ran only from a path the server never takes, so expired
//!   sessions piled up for good, and any public page that writes the session
//!   let an anonymous client fill the disk or the collection.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use crate::solidb_http::ConditionalWrite;

crate::request_local! {
    /// What the session store failed to do in this request, if anything.
    static FAILURE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The store could not `action` a session: say it in the log, and to the call
/// that asked ([`failure`]).
pub(crate) fn failed(action: &str, error: impl std::fmt::Display) {
    let message = format!("Failed to {action} a session: {error}");
    eprintln!("{message}");
    FAILURE.with(|f| {
        f.borrow_mut().get_or_insert(message);
    });
}

/// The failure recorded since the last [`clear_failure`]. A store that failed
/// once in a request is not asked again in it: a store that hangs would cost
/// its timeout at each call.
pub(crate) fn failure() -> Option<String> {
    FAILURE.with(|f| f.borrow().clone())
}

pub(crate) fn clear_failure() {
    FAILURE.with(|f| f.borrow_mut().take());
}

/// What a store read, or `None` when the store did not answer. The failure is
/// recorded: no session and no answer are not the same thing to the caller.
pub(crate) fn read_or_log<T>(outcome: Result<T, String>) -> Option<T> {
    outcome.inspect_err(|e| failed("read", e)).ok()
}

/// How many times a write starts over because another process wrote first.
/// One of the writers gets through each time, so this is a bound on a loop,
/// not a number of processes.
pub(crate) const MAX_TRIES: usize = 50;

/// Load a session, change it and save it over the one that was loaded. When
/// another process wrote it in between, start again from what it wrote: saving
/// without looking lost that write, and brought back a session the other
/// process had just destroyed (#1342). `None`: there is no such session, or
/// the store failed ([`failure`]).
pub(crate) fn rewrite<S, R>(
    load: impl Fn() -> Option<S>,
    change: impl Fn(&mut S) -> R,
    save: impl Fn(&S) -> Result<ConditionalWrite, String>,
) -> Option<(S, R)> {
    for _ in 0..MAX_TRIES {
        let mut session = load()?;
        let result = change(&mut session);
        match save(&session) {
            Ok(ConditionalWrite::Written) => return Some((session, result)),
            Ok(ConditionalWrite::Changed) => {}
            Ok(ConditionalWrite::Gone) => return None,
            Err(e) => {
                failed("save", e);
                return None;
            }
        }
    }
    failed("save", "other writes kept coming first");
    None
}

const LOCK_STRIPES: usize = 256;

static ID_LOCKS: LazyLock<Vec<Mutex<()>>> =
    LazyLock::new(|| (0..LOCK_STRIPES).map(|_| Mutex::new(())).collect());

/// A suspended writer cannot resume if another request on its worker
/// blocks on the same stripe. Keep DB waits synchronous until the mutex
/// is released. Fields drop in declaration order, including on unwind.
#[must_use]
pub(crate) struct SessionIdGuard {
    _lock: MutexGuard<'static, ()>,
    #[cfg(not(target_arch = "wasm32"))]
    _no_yield: crate::serve::coroutine::NoYield,
}

/// Serialize one load-change-save or delete. Two IDs may share a stripe.
pub(crate) fn id_lock(session_id: &str) -> SessionIdGuard {
    SessionIdGuard {
        // The lock itself guards no data and is usable after a panic.
        _lock: ID_LOCKS[stripe_of(session_id)]
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        #[cfg(not(target_arch = "wasm32"))]
        _no_yield: crate::serve::coroutine::NoYield::enter(),
    }
}

fn stripe_of(session_id: &str) -> usize {
    let hash = session_id
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |acc, byte| {
            (acc ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    (hash as usize) % LOCK_STRIPES
}

/// `SOLI_SESSION_MAX_LIFETIME` in seconds (`0` = no absolute lifetime), the
/// same setting and default as the cookie driver's.
pub(crate) fn max_lifetime_secs() -> u64 {
    static CACHED: LazyLock<u64> = LazyLock::new(|| {
        super::session_cookie::parse_max_lifetime(
            crate::platform::env::var("SOLI_SESSION_MAX_LIFETIME")
                .ok()
                .as_deref(),
        )
    });
    *CACHED
}

/// True when a session created at `created_secs` has outlived the absolute
/// lifetime at `now_secs`.
pub(crate) fn outlived(created_secs: u64, now_secs: u64, max_lifetime: u64) -> bool {
    max_lifetime > 0 && now_secs > created_secs.saturating_add(max_lifetime)
}

/// True when a session last used at `last_secs` has been idle past its TTL.
pub(crate) fn idle_out(last_secs: u64, now_secs: u64, ttl_secs: u64) -> bool {
    now_secs.saturating_sub(last_secs) > ttl_secs
}

/// True when a session last used at `last_ms` and created at `created_ms` can
/// still be used: not idle for `max_age`, and not past the absolute lifetime.
pub(crate) fn live(
    last_ms: i64,
    created_ms: i64,
    now_ms: i64,
    max_age: Duration,
    max_lifetime: u64,
) -> bool {
    let idle = Duration::from_millis(now_ms.saturating_sub(last_ms).max(0) as u64);
    idle < max_age && !outlived(secs(created_ms), secs(now_ms), max_lifetime)
}

/// Milliseconds of a stored stamp, in whole seconds.
pub(crate) fn secs(ms: i64) -> u64 {
    (ms.max(0) / 1000) as u64
}

/// A session last used before this one (in milliseconds) is idle for `max_age`.
pub(crate) fn used_since(now_ms: i64, max_age: Duration) -> i64 {
    now_ms - max_age.as_millis() as i64
}

/// A session created before this one (in milliseconds) is past the absolute
/// lifetime: `0` when there is none, which no session is older than.
pub(crate) fn born_since(now_ms: i64, max_lifetime: u64) -> i64 {
    if max_lifetime == 0 {
        return 0;
    }

    used_since(now_ms, Duration::from_secs(max_lifetime))
}

pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// True when a read should refresh the session's stamp: a quarter of the TTL
/// has passed since it was last refreshed.
pub(crate) fn needs_refresh(last_secs: u64, now_secs: u64, ttl_secs: u64) -> bool {
    now_secs.saturating_sub(last_secs) > (ttl_secs / 4).max(1)
}

/// The shortest time between two sweeps of expired sessions.
const CLEANUP_INTERVAL_SECS: u64 = 60;

/// True (and the stamp moved) when the store's last sweep, kept in `last`,
/// is older than [`CLEANUP_INTERVAL_SECS`]. One caller wins a given window.
pub(crate) fn cleanup_due(last: &AtomicU64, now_secs: u64) -> bool {
    let previous = last.load(Ordering::Relaxed);
    if now_secs.saturating_sub(previous) < CLEANUP_INTERVAL_SECS {
        return false;
    }
    last.compare_exchange(previous, now_secs, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
}

pub(crate) fn now_secs() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_absolute_lifetime_counts_from_creation_and_zero_turns_it_off() {
        assert!(!outlived(1_000, 1_000 + 3_600, 3_600));
        assert!(outlived(1_000, 1_000 + 3_601, 3_600));
        assert!(!outlived(0, u64::MAX, 0));
    }

    #[test]
    fn idle_for_its_ttl_is_still_live() {
        assert!(!idle_out(1_000, 1_100, 100));
        assert!(idle_out(1_000, 1_101, 100));
        // A clock that went back ends nothing.
        assert!(!idle_out(1_000, 900, 0));
    }

    /// FNV-1a: ids spread over the stripes.
    #[test]
    fn an_id_has_its_stripe() {
        assert_eq!(stripe_of(""), 0x25);
        assert_eq!(stripe_of("a"), 0x8c);
        assert_eq!(stripe_of("foobar"), 0xe8);
    }

    #[test]
    fn a_failure_is_kept_until_it_is_cleared() {
        clear_failure();
        assert_eq!(failure(), None);
        assert_eq!(read_or_log(Ok(5)), Some(5));
        assert_eq!(failure(), None);
        assert_eq!(read_or_log::<i32>(Err("it hung up".to_string())), None);
        let first = Some("Failed to read a session: it hung up".to_string());
        assert_eq!(failure(), first);
        failed("save", "again");
        assert_eq!(failure(), first, "the first one is the one told");
        clear_failure();
        assert_eq!(failure(), None);
    }

    /// Unset in a test run: the 30-day default.
    #[test]
    fn the_lifetime_and_the_clock_are_the_real_ones() {
        if std::env::var_os("SOLI_SESSION_MAX_LIFETIME").is_none() {
            assert_eq!(max_lifetime_secs(), 2_592_000);
        }
        assert!(now_secs() > 1_700_000_000);
    }

    #[test]
    fn a_read_refreshes_after_a_quarter_of_the_ttl() {
        assert!(!needs_refresh(1_000, 1_000 + 25, 100));
        assert!(needs_refresh(1_000, 1_000 + 26, 100));
        // A clock that went back never asks for a refresh.
        assert!(!needs_refresh(1_000, 900, 100));
    }

    #[test]
    fn a_session_lives_until_it_is_idle_or_too_old() {
        const NOW: i64 = 10_000_000;
        let max_age = Duration::from_secs(100);
        let used = |last| live(last, NOW, NOW, max_age, 0);
        assert!(used(NOW) && used(NOW - 99_999));
        assert!(!used(NOW - 100_000) && !used(NOW - 100_001));
        assert!(used(NOW + 5_000), "a clock that went back ends nothing");

        let born = |created, lifetime| live(NOW, created, NOW, max_age, lifetime);
        assert!(born(NOW - 3_600_000, 3_600));
        assert!(!born(NOW - 3_601_000, 3_600));
        assert!(born(0, 0), "no absolute lifetime");
        assert!(!live(NOW - 100_000, NOW - 3_601_000, NOW, max_age, 3_600));
    }

    #[test]
    fn stamps_are_compared_in_seconds() {
        assert_eq!(secs(12_999), 12);
        assert_eq!(secs(-1), 0);
        assert_eq!(used_since(10_000, Duration::from_secs(3)), 7_000);
        assert_eq!(born_since(10_000, 3), 7_000);
        assert_eq!(born_since(10_000, 0), 0);
        assert!(now_ms() > 1_700_000_000_000);
    }

    #[test]
    fn one_sweep_per_interval() {
        let last = AtomicU64::new(0);
        assert!(cleanup_due(&last, 10_000));
        assert!(!cleanup_due(&last, 10_000 + CLEANUP_INTERVAL_SECS - 1));
        assert!(cleanup_due(&last, 10_000 + CLEANUP_INTERVAL_SECS));
    }

    #[test]
    fn the_same_id_always_takes_the_same_stripe() {
        const ID: &str = "1f0e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let first = id_lock(ID);
        let (taken, waiting) = std::sync::mpsc::channel();
        let second = std::thread::spawn(move || {
            let _again = id_lock(ID);
            taken.send(()).is_ok()
        });
        assert!(
            waiting
                .recv_timeout(std::time::Duration::from_millis(100))
                .is_err(),
            "the same id was locked twice at once"
        );
        drop(first);
        assert!(matches!(second.join(), Ok(true)));
    }
}
