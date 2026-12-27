//! What every request writes, kept apart by thread.
//!
//! Memory moves between cores by the cache line, and one that a core writes
//! has to come back from it before another reads or writes it: a counter that
//! each request adds to costs a few cycles on one thread, and a hundred times
//! as many on sixty-four. Here each thread writes to lines of its own, and the
//! one who reads the total goes round them.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// A value on cache lines that nothing else is on (two of them: processors
/// fetch the neighbour of a line with it).
#[derive(Debug, Default)]
#[repr(align(128))]
pub struct OwnLines<T>(pub T);

/// The number of this thread, drawn when it first asks: which part of a
/// structure split between threads is its own.
pub fn thread_number() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    thread_local! {
        static NUMBER: usize = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    NUMBER.with(|number| *number)
}

/// Threads past this many share a part, which costs them the odd wait for its
/// line and nothing else.
const PARTS: usize = 64;

/// A count that any thread adds to.
#[derive(Debug)]
pub struct Tally {
    parts: [OwnLines<AtomicU64>; PARTS],
}

impl Tally {
    pub const fn new() -> Self {
        Tally {
            parts: [const { OwnLines(AtomicU64::new(0)) }; PARTS],
        }
    }

    pub fn add(&self, count: u64) {
        self.parts[thread_number() % PARTS]
            .0
            .fetch_add(count, Ordering::Relaxed);
    }

    /// What was added so far, by every thread.
    pub fn total(&self) -> u64 {
        let parts = self.parts.iter();
        parts.map(|part| part.0.load(Ordering::Relaxed)).sum()
    }
}

impl Default for Tally {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tally_adds_up_what_each_thread_counted() {
        static TALLY: Tally = Tally::new();
        // More threads than parts: some share one.
        std::thread::scope(|threads| {
            for n in 0..2 * PARTS as u64 {
                threads.spawn(move || {
                    TALLY.add(n);
                    TALLY.add(1);
                });
            }
        });
        let threads = 2 * PARTS as u64;
        assert_eq!(TALLY.total(), threads * (threads - 1) / 2 + threads);
        // And not in the same place, which is all this is for. (Other tests
        // draw numbers meanwhile: some parts may be left out.)
        let written = |part: &&OwnLines<AtomicU64>| part.0.load(Ordering::Relaxed) > 0;
        assert!(TALLY.parts.iter().filter(written).count() > PARTS / 2);
    }

    #[test]
    fn a_thread_keeps_its_number_and_no_other_has_it() {
        let here = thread_number();
        assert_eq!(thread_number(), here);
        let there = std::thread::scope(|threads| threads.spawn(thread_number).join().ok());
        assert_ne!(there, Some(here));
    }
}
