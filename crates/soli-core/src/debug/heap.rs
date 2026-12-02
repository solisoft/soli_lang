//! Per-thread heap meter for `soli test`: how much memory a spec file held at
//! most while it ran.
//!
//! The global allocator reports every allocation and every free here. Until
//! [`enable`] is called (only `soli test` does), each report is one relaxed
//! load of a process-wide flag and a never-taken branch, so a server pays
//! nothing more.
//!
//! The count is per thread: a worker runs its spec files one after the other,
//! and only what that worker allocated is charged to the file it runs. A block
//! allocated on one thread and freed on another moves the counts of both, so
//! the absolute level means little. What the meter reports is the rise above
//! the level a window started at ([`start_window`] → [`window_peak`]), which
//! is what a spec file adds while it runs: parsed app code, records, response
//! bodies.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

/// Is any thread metering? Turned on once, never off.
static METERING: AtomicBool = AtomicBool::new(false);

thread_local! {
    // `const` cells with no destructor: the allocator may touch them at any
    // point of a thread's life, including while its other thread-locals are
    // being torn down.
    /// Bytes this thread allocated minus the bytes it freed, since metering
    /// started. May go below zero (see the module docs).
    static LIVE: Cell<i64> = const { Cell::new(0) };
    /// The highest `LIVE` since the current window started.
    static PEAK: Cell<i64> = const { Cell::new(0) };
    /// `LIVE` when the current window started.
    static BASE: Cell<i64> = const { Cell::new(0) };
}

/// Start metering on every thread.
pub fn enable() {
    METERING.store(true, Ordering::Relaxed);
}

/// Called by the global allocator for every allocation of `size` bytes, and
/// for the growth of a growing reallocation.
#[inline(always)]
pub fn note_alloc(size: usize) {
    if METERING.load(Ordering::Relaxed) {
        grow(size as i64);
    }
}

/// Called by the global allocator for every free of `size` bytes, and for
/// the shrink of a shrinking reallocation.
#[inline(always)]
pub fn note_free(size: usize) {
    if METERING.load(Ordering::Relaxed) {
        grow(-(size as i64));
    }
}

#[inline(never)]
fn grow(by: i64) {
    let _ = LIVE.try_with(|live| {
        let now = live.get().wrapping_add(by);
        live.set(now);
        let _ = PEAK.try_with(|peak| {
            if now > peak.get() {
                peak.set(now);
            }
        });
    });
}

/// Start a new window on the calling thread: [`window_peak`] then reports the
/// highest rise above this point.
pub fn start_window() {
    let live = LIVE.with(Cell::get);
    BASE.with(|base| base.set(live));
    PEAK.with(|peak| peak.set(live));
}

/// The most the calling thread held above where its window started, in bytes
/// (0 when metering is off).
pub fn window_peak() -> u64 {
    let base = BASE.with(Cell::get);
    let peak = PEAK.with(Cell::get);
    peak.saturating_sub(base).max(0) as u64
}

/// A byte count for people: `812 KB`, `48.3 MB`, `1.2 GB` (powers of 1024).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{} B", bytes);
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{:.0} {}", value, UNITS[unit])
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_counts_read_in_the_nearest_unit() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(812 * 1024), "812 KB");
        assert_eq!(format_bytes(48 * 1024 * 1024 + 300 * 1024), "48.3 MB");
        assert_eq!(format_bytes(1_234_272_530), "1.1 GB");
    }

    // The test binary's allocator does not report here, so the tests drive
    // the hooks by hand, on a thread of their own.
    #[test]
    fn a_window_reports_its_highest_rise_and_ignores_what_came_before() {
        std::thread::spawn(|| {
            enable();
            note_alloc(1_000);
            start_window();
            note_alloc(300);
            note_alloc(200);
            note_free(450);
            note_alloc(100);
            assert_eq!(window_peak(), 500);

            start_window();
            assert_eq!(window_peak(), 0);
            note_free(5_000);
            assert_eq!(window_peak(), 0, "frees below the start are not a rise");
            note_alloc(5_100);
            assert_eq!(window_peak(), 100);
        })
        .join()
        .expect("meter thread");
    }
}
