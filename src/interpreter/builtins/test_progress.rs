//! Live counters for the test runner's progress display.
//!
//! The authoritative per-file assertion count lives in a thread-local
//! (`assertions::ASSERTION_COUNT`), read once when a file finishes. That is the
//! right home for it — it is what the summary and the per-file report need —
//! but it makes the numbers on screen stand still: the thread painting the
//! progress bar cannot see another thread's thread-local, so a spec file that
//! runs for twenty seconds contributes nothing to the display until it ends.
//!
//! These are process-global instead, so the painter can read them mid-file.
//! They accumulate across the whole suite and are never reset per file; the
//! runner resets them once before it starts.
//!
//! `Relaxed` throughout: these are counters nothing else is ordered against,
//! and a display that is a few assertions behind for a few microseconds is
//! indistinguishable from one that is not.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::Mutex;

static ASSERTIONS: AtomicI64 = AtomicI64::new(0);
static TESTS_PASSED: AtomicUsize = AtomicUsize::new(0);
static TESTS_FAILED: AtomicUsize = AtomicUsize::new(0);
static TESTS_PENDING: AtomicUsize = AtomicUsize::new(0);
static TESTS_EMPTY: AtomicUsize = AtomicUsize::new(0);
static REQUIRE_ASSERTIONS: AtomicBool = AtomicBool::new(false);
static STRICT: AtomicBool = AtomicBool::new(false);
/// How many tests each `pending()` / `skip()` reason stopped.
static NOT_RUN_REASONS: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());
static FAIL_FAST: AtomicBool = AtomicBool::new(false);
static FAIL_FAST_TRIPPED: AtomicBool = AtomicBool::new(false);
static NAME_FILTER: Mutex<Option<String>> = Mutex::new(None);

/// `soli test --filter <text>`: only tests whose full description (enclosing
/// `describe` names then the test name, space-joined) contains `text`,
/// case-insensitively, run.
pub fn set_name_filter(filter: Option<String>) {
    *NAME_FILTER.lock().unwrap() = filter.map(|f| f.to_lowercase());
}

/// True when no filter is set or `description` matches it.
pub fn matches_name_filter(description: &str) -> bool {
    match NAME_FILTER.lock().unwrap().as_deref() {
        Some(filter) => description.to_lowercase().contains(filter),
        None => true,
    }
}

/// `soli test --fail-fast`: stop scheduling tests after the first failure.
pub fn set_fail_fast(enabled: bool) {
    FAIL_FAST.store(enabled, Ordering::Relaxed);
    FAIL_FAST_TRIPPED.store(false, Ordering::Relaxed);
}

/// True once `--fail-fast` is on and a test has failed.
pub fn fail_fast_tripped() -> bool {
    FAIL_FAST_TRIPPED.load(Ordering::Relaxed)
}

/// `soli test --require-assertions`: a test that passes without making a
/// single assertion fails instead.
pub fn set_require_assertions(enabled: bool) {
    REQUIRE_ASSERTIONS.store(enabled, Ordering::Relaxed);
}

pub fn require_assertions() -> bool {
    REQUIRE_ASSERTIONS.load(Ordering::Relaxed)
}

/// `soli test --strict` (or `[test] strict = true` in `soli.toml`): whatever
/// lets a run pass without having checked anything fails it instead. Implies
/// [`require_assertions`]; the rest is read here by the code that judges it —
/// `expect` without a matcher, `assert_raises` without a message over a
/// programming error, a request the application failed to answer, a spec file
/// that declares no test.
pub fn set_strict(enabled: bool) {
    STRICT.store(enabled, Ordering::Relaxed);
    if enabled {
        set_require_assertions(true);
    }
}

pub fn strict() -> bool {
    STRICT.load(Ordering::Relaxed)
}

/// Count one test that finished without a failure and without asserting
/// anything. Such a test proves only that its body did not raise.
pub fn record_empty_test() {
    TESTS_EMPTY.fetch_add(1, Ordering::Relaxed);
}

/// Tests counted by [`record_empty_test`] so far.
pub fn empty_tests() -> usize {
    TESTS_EMPTY.load(Ordering::Relaxed)
}

/// What the progress bar draws, read in one go so the three numbers on screen
/// belong to roughly the same instant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LiveCounts {
    pub assertions: i64,
    pub tests_passed: usize,
    pub tests_failed: usize,
    /// Tests that called `pending()` or `skip()`: neither passed nor failed.
    pub tests_pending: usize,
}

impl LiveCounts {
    /// Tests finished so far, passed and failed together.
    pub fn tests_run(&self) -> usize {
        self.tests_passed + self.tests_failed
    }
}

/// Count one assertion. Called alongside the thread-local bump, never instead
/// of it — the per-file count is still what the report prints.
pub fn record_assertion() {
    ASSERTIONS.fetch_add(1, Ordering::Relaxed);
}

/// Count one finished `test(...)` block. Nothing else counts them: before this
/// existed the runner knew only how many *files* had run.
pub fn record_test(passed: bool) {
    if passed {
        TESTS_PASSED.fetch_add(1, Ordering::Relaxed);
    } else {
        TESTS_FAILED.fetch_add(1, Ordering::Relaxed);
        if FAIL_FAST.load(Ordering::Relaxed) {
            FAIL_FAST_TRIPPED.store(true, Ordering::Relaxed);
        }
    }
}

/// Count `count` tests that `pending()` or `skip()` stopped, for `reason`.
pub fn record_not_run(reason: &str, count: usize) {
    TESTS_PENDING.fetch_add(count, Ordering::Relaxed);
    if let Ok(mut reasons) = NOT_RUN_REASONS.lock() {
        *reasons.entry(reason.to_string()).or_default() += count;
    }
}

/// Why tests did not run, the commonest reason first.
pub fn not_run_reasons() -> Vec<(String, usize)> {
    let mut reasons: Vec<(String, usize)> = NOT_RUN_REASONS
        .lock()
        .map(|reasons| reasons.iter().map(|(r, n)| (r.clone(), *n)).collect())
        .unwrap_or_default();
    reasons.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    reasons
}

pub fn snapshot() -> LiveCounts {
    LiveCounts {
        assertions: ASSERTIONS.load(Ordering::Relaxed),
        tests_passed: TESTS_PASSED.load(Ordering::Relaxed),
        tests_failed: TESTS_FAILED.load(Ordering::Relaxed),
        tests_pending: TESTS_PENDING.load(Ordering::Relaxed),
    }
}

/// Zero the counters. The runner calls this once before the first worker
/// starts; a suite is one accumulation.
pub fn reset() {
    ASSERTIONS.store(0, Ordering::Relaxed);
    TESTS_PASSED.store(0, Ordering::Relaxed);
    TESTS_FAILED.store(0, Ordering::Relaxed);
    TESTS_PENDING.store(0, Ordering::Relaxed);
    TESTS_EMPTY.store(0, Ordering::Relaxed);
    if let Ok(mut reasons) = NOT_RUN_REASONS.lock() {
        reasons.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The counters are global, so this is the one test in the module: two of
    /// them running at once would read each other's writes.
    #[test]
    fn counts_accumulate_and_reset() {
        reset();
        assert_eq!(snapshot(), LiveCounts::default());

        record_assertion();
        record_assertion();
        record_test(true);
        record_test(true);
        record_test(false);

        let counts = snapshot();
        assert_eq!(counts.assertions, 2);
        assert_eq!(counts.tests_passed, 2);
        assert_eq!(counts.tests_failed, 1);
        assert_eq!(counts.tests_run(), 3);

        record_not_run("skipped: no KV", 1);
        record_not_run("pending", 2);
        assert_eq!(snapshot().tests_pending, 3);
        assert_eq!(
            not_run_reasons(),
            vec![
                ("pending".to_string(), 2),
                ("skipped: no KV".to_string(), 1)
            ]
        );

        reset();
        assert_eq!(snapshot(), LiveCounts::default());
        assert!(not_run_reasons().is_empty());
    }
}
