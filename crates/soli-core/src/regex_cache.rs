//! Global regex compilation cache.
//!
//! Compiling a regex is expensive. This module caches compiled regexes
//! in a global shared cache so repeated use of the same pattern avoids
//! recompilation across all threads.
//!
//! All public entry points apply ReDoS safety limits (`nest_limit` +
//! `size_limit`). User-facing string methods (`gsub`, `match`, `scan`, …),
//! the VM string path, and the `Regex` class share this policy — unbounded
//! `Regex::new` is never used for request-controlled patterns.

use lru::LruCache;
use std::cell::RefCell;
use std::num::NonZero;
use std::sync::{Arc, LazyLock, Mutex};

use regex::{Regex, RegexBuilder};

/// Maximum number of cached regexes before LRU eviction.
const MAX_CACHE_SIZE: NonZero<usize> = NonZero::new(128).unwrap();

/// Maximum regex complexity (nesting level) to prevent ReDoS.
const REGEX_NEST_LIMIT: u32 = 10;

/// Maximum size of the compiled regex in bytes. A Unicode `\w` alone takes
/// about 50 kB: 100 kB refused `(\w+)@(\w+)`.
const REGEX_SIZE_LIMIT: usize = 2_000_000;

/// Longest pattern, in bytes, kept with the ordinary ones. An entry holds its
/// pattern, and an application can build one from request data: 128 of them
/// would keep 128 request bodies in memory.
const LONG_PATTERN_BYTES: usize = 4096;

/// Maximum number of cached patterns over [`LONG_PATTERN_BYTES`].
const MAX_LONG_CACHE_SIZE: NonZero<usize> = NonZero::new(8).unwrap();

/// Compiled patterns, most recently used kept. Long ones have a small cache of
/// their own, so they neither pile up nor evict the ordinary ones.
struct PatternCache {
    ordinary: LruCache<String, Arc<Regex>>,
    long: LruCache<String, Arc<Regex>>,
}

impl PatternCache {
    fn new() -> Self {
        Self {
            ordinary: LruCache::new(MAX_CACHE_SIZE),
            long: LruCache::new(MAX_LONG_CACHE_SIZE),
        }
    }

    fn for_pattern(&mut self, pattern: &str) -> &mut LruCache<String, Arc<Regex>> {
        if is_long(pattern) {
            &mut self.long
        } else {
            &mut self.ordinary
        }
    }
}

fn is_long(pattern: &str) -> bool {
    pattern.len() > LONG_PATTERN_BYTES
}

/// Shared cache: `Arc` so cache hits only clone a refcount, not recompile.
static REGEX_CACHE: LazyLock<Mutex<PatternCache>> =
    LazyLock::new(|| Mutex::new(PatternCache::new()));

/// Entries in each thread's front cache.
const LOCAL_CACHE_SIZE: usize = 8;

thread_local! {
    /// Per-thread front cache of the most recently used patterns, most recent
    /// first. A hit here takes no lock: `LruCache::get` needs `&mut`, so every
    /// hit on the shared cache serializes all workers on its mutex.
    static LOCAL_CACHE: RefCell<Vec<(Box<str>, Arc<Regex>)>> =
        RefCell::new(Vec::with_capacity(LOCAL_CACHE_SIZE));
}

fn local_get(pattern: &str) -> Option<Arc<Regex>> {
    LOCAL_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let pos = cache.iter().position(|(p, _)| &**p == pattern)?;
        if pos != 0 {
            let entry = cache.remove(pos);
            cache.insert(0, entry);
        }
        Some(Arc::clone(&cache[0].1))
    })
}

fn local_put(pattern: &str, re: &Arc<Regex>) {
    // A long pattern stays out: every thread would hold its own copies.
    if is_long(pattern) {
        return;
    }
    LOCAL_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= LOCAL_CACHE_SIZE {
            cache.pop();
        }
        cache.insert(0, (Box::from(pattern), Arc::clone(re)));
    });
}

/// Compile with ReDoS limits and cache. `err_prefix` keeps the historical
/// error message shape for each public API.
///
/// Returns the shared `Arc<Regex>` rather than a clone of the `Regex`: a
/// cloned `Regex` starts with an empty matcher-cache pool, so every call paid
/// to rebuild its lazy-DFA scratch space. Sharing one instance keeps it warm.
fn get_cached(pattern: &str, err_prefix: &str) -> Result<Arc<Regex>, String> {
    get_cached_in(&REGEX_CACHE, pattern, err_prefix)
}

fn get_cached_in(
    shared: &Mutex<PatternCache>,
    pattern: &str,
    err_prefix: &str,
) -> Result<Arc<Regex>, String> {
    if let Some(re) = local_get(pattern) {
        return Ok(re);
    }

    // Shared cache hit — clone is refcount only, and the lock ends with it.
    let hit = {
        let mut cache = shared.lock().unwrap_or_else(|e| e.into_inner());
        cache.for_pattern(pattern).get(pattern).cloned()
    };
    if let Some(re) = hit {
        local_put(pattern, &re);
        return Ok(re);
    }

    let re = RegexBuilder::new(pattern)
        .nest_limit(REGEX_NEST_LIMIT)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map_err(|e| format!("{}{}", err_prefix, e))?;
    let arc = Arc::new(re);

    let arc = {
        let mut cache = shared.lock().unwrap_or_else(|e| e.into_inner());
        let cache = cache.for_pattern(pattern);
        // Another thread may have inserted while we compiled; prefer the
        // cached entry so we don't thrash the LRU with duplicates.
        if let Some(existing) = cache.get(pattern) {
            Arc::clone(existing)
        } else {
            cache.put(pattern.to_string(), Arc::clone(&arc));
            arc
        }
    };
    local_put(pattern, &arc);
    Ok(arc)
}

/// Get a cached regex with ReDoS safety limits.
///
/// Used by string methods, VM string ops, validation, and assertions.
/// Prefer this (or [`get_safe_regex`]) over any unbounded compile.
#[inline]
pub fn get_regex(pattern: &str) -> Result<Arc<Regex>, String> {
    get_cached(pattern, "invalid regex: ")
}

/// Get a cached regex with ReDoS safety limits (user-facing `Regex` class).
///
/// Same limits and cache as [`get_regex`]; distinct error prefix for API
/// compatibility.
#[inline]
pub fn get_safe_regex(pattern: &str) -> Result<Arc<Regex>, String> {
    get_cached(pattern, "Invalid regex pattern: ")
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---------- get_regex ----------

    #[test]
    fn get_regex_compiles_valid_pattern() {
        // Use a unique pattern per test to avoid relying on prior cache state.
        let re = get_regex(r"^test_\d+$").expect("valid pattern compiles");
        assert!(re.is_match("test_42"));
        assert!(!re.is_match("nope"));
    }

    #[test]
    fn get_regex_returns_invalid_pattern_error_with_prefix() {
        // Unbalanced bracket — definitely invalid.
        let err = get_regex("[unterminated").unwrap_err();
        assert!(err.starts_with("invalid regex:"), "got: {err}");
    }

    #[test]
    fn get_regex_repeated_call_returns_working_regex() {
        // Two consecutive calls for the same pattern should both yield
        // working regexes (the second is the cache-hit path). Pattern is
        // unique to this test so we don't see eviction effects from
        // unrelated parallel tests.
        let p = r"^repeat_test_\w+$";
        let r1 = get_regex(p).unwrap();
        let r2 = get_regex(p).unwrap();
        assert!(r1.is_match("repeat_test_abc"));
        assert!(r2.is_match("repeat_test_abc"));
    }

    #[test]
    fn get_regex_caches_independent_patterns() {
        let a = get_regex(r"^cache_a_\d+$").unwrap();
        let b = get_regex(r"^cache_b_\d+$").unwrap();
        assert!(a.is_match("cache_a_1"));
        assert!(!a.is_match("cache_b_1"));
        assert!(b.is_match("cache_b_1"));
        assert!(!b.is_match("cache_a_1"));
    }

    #[test]
    fn get_regex_rejects_pathological_nesting() {
        // Deeply nested groups exceed nest_limit and must fail closed.
        let nested = "(".repeat(20) + "a" + &")".repeat(20);
        let err = get_regex(&nested).unwrap_err();
        assert!(
            err.starts_with("invalid regex:"),
            "expected nest-limit error, got: {err}"
        );
    }

    // ---------- long patterns ----------

    /// A pattern of exactly `len` bytes that starts with `tag`.
    fn pattern_of(tag: &str, len: usize) -> String {
        format!("{tag}{}", "a".repeat(len - tag.len()))
    }

    fn sizes(shared: &Mutex<PatternCache>) -> Result<(usize, usize), String> {
        let cache = shared.lock().map_err(|e| e.to_string())?;
        Ok((cache.ordinary.len(), cache.long.len()))
    }

    #[test]
    fn a_pattern_over_4096_bytes_goes_to_the_long_cache() -> Result<(), String> {
        let shared = Mutex::new(PatternCache::new());
        get_cached_in(&shared, &pattern_of("edge", 4096), "")?;
        assert_eq!(sizes(&shared)?, (1, 0));
        get_cached_in(&shared, &pattern_of("edge", 4097), "")?;
        assert_eq!(sizes(&shared)?, (1, 1));
        // Bytes, not characters: 2049 "é" are 4098 bytes.
        get_cached_in(&shared, &"é".repeat(2049), "")?;
        assert_eq!(sizes(&shared)?, (1, 2));
        Ok(())
    }

    #[test]
    fn long_patterns_evict_each_other_and_no_ordinary_one() -> Result<(), String> {
        let shared = Mutex::new(PatternCache::new());
        get_cached_in(&shared, "long_cache_neighbour", "")?;
        let long = |i: usize| pattern_of(&format!("long_{i}_"), 5000);
        for i in 0..=MAX_LONG_CACHE_SIZE.get() {
            get_cached_in(&shared, &long(i), "")?;
        }
        assert_eq!(sizes(&shared)?, (1, MAX_LONG_CACHE_SIZE.get()));
        let cache = shared.lock().map_err(|e| e.to_string())?;
        assert!(cache.ordinary.contains("long_cache_neighbour"));
        assert!(!cache.long.contains(&long(0)));
        assert!(cache.long.contains(&long(1)));
        Ok(())
    }

    /// The second call must find the first one's regex, and not in the
    /// thread's own cache.
    #[test]
    fn a_long_pattern_is_compiled_once_and_kept_out_of_the_thread_cache() -> Result<(), String> {
        let shared = Mutex::new(PatternCache::new());
        let long = pattern_of("thread_", 5000);
        let first = get_cached_in(&shared, &long, "")?;
        assert!(local_get(&long).is_none());
        let second = get_cached_in(&shared, &long, "")?;
        assert!(Arc::ptr_eq(&first, &second));
        assert!(local_get(&long).is_none());

        let ordinary = get_cached_in(&shared, "thread_ordinary", "")?;
        assert!(local_get("thread_ordinary").is_some_and(|re| Arc::ptr_eq(&re, &ordinary)));
        Ok(())
    }

    #[test]
    fn an_invalid_long_pattern_keeps_its_prefix_and_is_not_cached() -> Result<(), String> {
        let shared = Mutex::new(PatternCache::new());
        let invalid = pattern_of("[", 5000);
        let refused = get_cached_in(&shared, &invalid, "invalid regex: ");
        assert!(refused.is_err_and(|e| e.starts_with("invalid regex: ")));
        assert_eq!(sizes(&shared)?, (0, 0));
        Ok(())
    }

    // ---------- get_safe_regex ----------

    #[test]
    fn get_safe_regex_compiles_valid_pattern() {
        let re = get_safe_regex(r"^safe_\w+$").expect("valid pattern compiles");
        assert!(re.is_match("safe_token"));
        assert!(!re.is_match("nope!"));
    }

    #[test]
    fn get_safe_regex_returns_error_with_safe_prefix() {
        let err = get_safe_regex("(unbalanced").unwrap_err();
        assert!(err.starts_with("Invalid regex pattern:"), "got: {err}");
    }

    #[test]
    fn get_safe_regex_repeated_call_returns_working_regex() {
        let p = r"^safe_repeat_\d+$";
        let r1 = get_safe_regex(p).unwrap();
        let r2 = get_safe_regex(p).unwrap();
        assert!(r1.is_match("safe_repeat_99"));
        assert!(r2.is_match("safe_repeat_99"));
    }

    #[test]
    fn get_regex_and_get_safe_regex_share_cache() {
        // Both APIs share one limited cache; a hit via either path works.
        let p = r"^shared_cache_\d+$";
        let via_get = get_regex(p).unwrap();
        let via_safe = get_safe_regex(p).unwrap();
        assert!(via_get.is_match("shared_cache_1"));
        assert!(via_safe.is_match("shared_cache_1"));
    }
}
