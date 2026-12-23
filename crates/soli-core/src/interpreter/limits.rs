//! Ceilings on the sizes runtime operations may allocate.
//!
//! A handler is one thread out of a small pool, and it runs with request data
//! in hand. `range(0, params["n"])` and `"x" * params["n"]` both allocate
//! eagerly and neither checked its argument, so a single request could ask for
//! gigabytes: `range(0, 9223372036854775807)` reported
//! `memory allocation of 3221225472 bytes failed` and dumped core, and
//! `"abcdefgh" * 1000000000` asked for 8 GB. An allocation failure is an
//! **abort**, not a catchable panic — the whole process goes, taking every
//! worker and every tenant with it, so this is a denial of service rather than
//! a failed request. A negative count was worse in a quieter way: `-1 as usize`
//! became `usize::MAX` and panicked in `capacity overflow`.
//!
//! The caps below are deliberately generous — far past any legitimate use — and
//! configurable, because the point is to turn an abort into an ordinary
//! catchable error, not to police application design.
//!
//! Each ceiling is read from the environment once, on first use, and kept: they
//! are consulted on every range, string repetition and page, and `std::env::var`
//! takes the process environment lock and allocates. The environment does not
//! change after boot — `.env` is loaded before the first worker starts, and
//! `setenv` was removed from the language (SEC-033).

use std::sync::OnceLock;

/// Maximum number of elements a single `range(...)` / `a..b` may materialise.
///
/// 16 million `Value::Int`s is roughly 384 MB — already unreasonable, and still
/// an error rather than a dead process. `SOLI_MAX_RANGE_LEN` overrides it.
pub fn max_range_len() -> u64 {
    static LIMIT: OnceLock<u64> = OnceLock::new();
    *LIMIT.get_or_init(|| env_u64("SOLI_MAX_RANGE_LEN", 16_777_216))
}

/// Maximum length in bytes of a string built by `"x" * n`, or by a replacement
/// (`gsub`, `sub`, `replace`, ...: see [`super::replace`]).
/// `SOLI_MAX_STRING_ALLOC_BYTES` overrides it.
pub fn max_string_alloc_bytes() -> u64 {
    static LIMIT: OnceLock<u64> = OnceLock::new();
    *LIMIT.get_or_init(|| env_u64("SOLI_MAX_STRING_ALLOC_BYTES", 64 * 1024 * 1024))
}

fn env_u64(name: &str, default: u64) -> u64 {
    crate::platform::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(default)
}

/// Largest XML input `Xml.parse` / `Xml.parse_file` (and one streamed
/// subtree, and one `to_xml` output) may hold, in bytes.
/// `SOLI_MAX_XML_BYTES` overrides it; a per-call option may only lower it.
pub fn max_xml_bytes() -> u64 {
    soli_xml::limits::max_xml_bytes()
}

/// Deepest element nesting an XML parse accepts. A deeply nested document is
/// the classic XML denial of service. `SOLI_MAX_XML_DEPTH` overrides it (the
/// parser still clamps it to a hard ceiling it can recurse within).
pub fn max_xml_depth() -> u64 {
    soli_xml::limits::max_xml_depth()
}

/// Most nodes one XML tree may hold — parsed, built and removed (tombstoned)
/// nodes alike. `SOLI_MAX_XML_NODES` overrides it.
pub fn max_xml_nodes() -> u64 {
    soli_xml::limits::max_xml_nodes()
}

/// Most attributes one XML element may carry (namespace declarations are
/// capped separately, by quick-xml, at 256). `SOLI_MAX_XML_ATTRS` overrides it.
pub fn max_xml_attrs() -> u64 {
    soli_xml::limits::max_xml_attrs()
}

/// Most node visits one XPath evaluation may make before it is abandoned.
/// `SOLI_MAX_XPATH_VISITS` overrides it.
pub fn max_xpath_visits() -> u64 {
    soli_xml::limits::max_xpath_visits()
}

/// Largest page a `paginate({"per": n})` call may request.
///
/// `per` came straight from request params with no ceiling, so `?per=100000000`
/// on any paginated index pulled and hydrated the whole collection — one
/// request, one worker, the entire table in memory. 1000 rows is already more
/// than any page a person reads. `SOLI_MAX_PAGE_SIZE` overrides it.
pub fn max_page_size() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        crate::platform::env::var("SOLI_MAX_PAGE_SIZE")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(1000)
    })
}

/// Clamp a requested page size to [`max_page_size`].
pub fn clamp_page_size(requested: usize) -> usize {
    requested.min(max_page_size())
}

/// Validate a range from `start` up to `end`, left out, before it is materialised.
///
/// An empty range (`end <= start`) is fine and yields nothing — that is how
/// `for i in 0...items.length` behaves on an empty list.
pub fn check_range(start: i64, end: i64, what: &str) -> Result<(), String> {
    if end <= start {
        return Ok(());
    }
    let len = (end as i128) - (start as i128);
    let max = max_range_len() as i128;
    if len > max {
        return Err(format!(
            "{what} would build {len} elements, over the {max} limit. \
             Iterate lazily or raise SOLI_MAX_RANGE_LEN if you really need it."
        ));
    }
    Ok(())
}

/// Validate the result of a comprehension over a range once it holds `len`
/// elements.
///
/// `[f(i) for i in 0...n]` counts through its range instead of building it
/// (so a filter that keeps nothing, as in `[i for i in 0...n if i < 0]`, has
/// nothing to refuse), but it builds its result, one element per kept item:
/// a request-supplied `n` could grow it until the allocator fails, which
/// aborts the process. Up to 2.29.3 the range itself was built and refused by
/// [`check_range`] past [`max_range_len`]; the result is held to the same
/// limit. Both engines call this after each element they add, list and hash
/// comprehensions alike.
#[inline]
pub fn check_comprehension_len(len: usize) -> Result<(), String> {
    let max = max_range_len();
    if len as u64 > max {
        return Err(comprehension_too_long(max));
    }
    Ok(())
}

#[cold]
fn comprehension_too_long(max: u64) -> String {
    format!(
        "a comprehension over a range (..) would build more than {max} elements, over the \
         {max} limit. Iterate lazily or raise SOLI_MAX_RANGE_LEN if you really need it."
    )
}

/// Validate a `string * count` repetition before it is materialised.
pub fn check_string_repeat(len: usize, count: i64, what: &str) -> Result<(), String> {
    if count < 0 {
        return Err(format!(
            "{what} needs a non-negative count, got {count}. \
             A negative count used to wrap to a huge allocation."
        ));
    }
    let total = (len as u128) * (count as u128);
    let max = max_string_alloc_bytes() as u128;
    if total > max {
        return Err(format!(
            "{what} would build a {total}-byte string, over the {max} limit. \
             Raise SOLI_MAX_STRING_ALLOC_BYTES if you really need it."
        ));
    }
    Ok(())
}

/// `string * count`: checked against the allocation limit, then built.
///
/// An empty string or a zero count is answered at once. `EcoString::repeat`
/// appends the string once per count, so `"" * 100_000_000_000` passed the
/// size check above (0 bytes) and then spun through 10^11 empty appends,
/// holding the worker for minutes (found by the `template_parse_render`
/// fuzz target). `str::repeat` doubles its buffer instead of looping, and the
/// check bounds the count for a non-empty string.
pub fn repeat_string(text: &str, count: i64, what: &str) -> Result<String, String> {
    check_string_repeat(text.len(), count, what)?;
    if text.is_empty() || count == 0 {
        return Ok(String::new());
    }
    Ok(text.repeat(count as usize))
}

/// Validate a stepped `range(start, end, step)` before it is materialised.
///
/// `step` must already be non-zero (the callers reject zero with their own
/// message).
pub fn check_range_with_step(start: i64, end: i64, step: i64, what: &str) -> Result<(), String> {
    let span = if step > 0 {
        if end <= start {
            return Ok(());
        }
        (end as i128) - (start as i128)
    } else {
        if end >= start {
            return Ok(());
        }
        (start as i128) - (end as i128)
    };
    let stride = (step as i128).unsigned_abs() as i128;
    // Ceiling division: the last element is included.
    let len = (span + stride - 1) / stride;
    let max = max_range_len() as i128;
    if len > max {
        return Err(format!(
            "{what} would build {len} elements, over the {max} limit. \
             Iterate lazily or raise SOLI_MAX_RANGE_LEN if you really need it."
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ordinary_range_is_allowed() {
        assert!(check_range(0, 1000, "range()").is_ok());
        assert!(check_range(-5, 5, "range()").is_ok());
    }

    /// An empty or reversed range yields nothing and must not be an error —
    /// `for i in 0...list.length` on an empty list is normal code.
    #[test]
    fn an_empty_range_is_not_an_error() {
        assert!(check_range(0, 0, "range()").is_ok());
        assert!(check_range(10, 3, "range()").is_ok());
    }

    /// The reported abort: `range(0, i64::MAX)` asked the allocator for
    /// gigabytes and killed the process.
    #[test]
    fn an_enormous_range_is_refused_before_allocating() {
        let err = check_range(0, i64::MAX, "range()").unwrap_err();
        assert!(err.contains("over the"), "{err}");
        assert!(err.contains("SOLI_MAX_RANGE_LEN"), "{err}");
    }

    /// The span must be computed in wider arithmetic: `end - start` on
    /// `i64::MIN..i64::MAX` overflows i64.
    #[test]
    fn a_full_width_range_does_not_overflow_the_check_itself() {
        let err = check_range(i64::MIN, i64::MAX, "range()").unwrap_err();
        assert!(err.contains("over the"), "{err}");
    }

    #[test]
    fn a_stepped_range_counts_its_real_length() {
        // 0..1_000_000 by 1000 is a thousand elements, not a million.
        assert!(check_range_with_step(0, 1_000_000, 1000, "range()").is_ok());
        // Counting down is the same size.
        assert!(check_range_with_step(1_000_000, 0, -1000, "range()").is_ok());
        // A step of 1 over a huge span is still refused.
        assert!(check_range_with_step(0, i64::MAX, 1, "range()").is_err());
        // As is a huge span with a small step.
        assert!(check_range_with_step(0, i64::MAX, 2, "range()").is_err());
    }

    #[test]
    fn a_stepped_range_going_the_wrong_way_is_empty() {
        assert!(check_range_with_step(0, i64::MAX, -1, "range()").is_ok());
        assert!(check_range_with_step(i64::MAX, 0, 1, "range()").is_ok());
    }

    #[test]
    fn ordinary_repetition_is_allowed() {
        assert!(check_string_repeat(8, 100, "string * count").is_ok());
        assert!(check_string_repeat(0, i64::MAX, "string * count").is_ok());
        // ...and building it returns at once instead of looping i64::MAX times.
        assert_eq!(
            repeat_string("", i64::MAX, "string * count").as_deref(),
            Ok("")
        );
        assert_eq!(repeat_string("ab", 0, "string * count").as_deref(), Ok(""));
        assert_eq!(
            repeat_string("ab", 3, "string * count").as_deref(),
            Ok("ababab")
        );
    }

    /// The ceilings sit on every range and repetition, so they are read from
    /// the environment once and kept: a later change to the variable is not
    /// seen. The value set here is larger than the default, so a child process
    /// that inherits it while the test runs is not constrained by it.
    #[test]
    fn the_ceilings_are_read_from_the_environment_once() {
        let range = max_range_len();
        let bytes = max_string_alloc_bytes();
        let page = max_page_size();
        let previous: Vec<_> = [
            "SOLI_MAX_RANGE_LEN",
            "SOLI_MAX_STRING_ALLOC_BYTES",
            "SOLI_MAX_PAGE_SIZE",
        ]
        .iter()
        .map(|name| (*name, std::env::var_os(name)))
        .collect();
        for (name, _) in &previous {
            std::env::set_var(name, "4294967296");
        }
        let seen = (max_range_len(), max_string_alloc_bytes(), max_page_size());
        for (name, value) in previous {
            match value {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
        assert_eq!(seen, (range, bytes, page));
    }

    #[test]
    fn a_negative_count_is_refused_rather_than_wrapping() {
        let err = check_string_repeat(8, -1, "string * count").unwrap_err();
        assert!(err.contains("non-negative"), "{err}");
    }

    #[test]
    fn an_enormous_repetition_is_refused_before_allocating() {
        let err = check_string_repeat(8, 1_000_000_000, "string * count").unwrap_err();
        assert!(err.contains("over the"), "{err}");
        assert!(err.contains("SOLI_MAX_STRING_ALLOC_BYTES"), "{err}");
    }
}

#[cfg(test)]
mod page_size_tests {
    use super::*;

    /// `?per=100000000` on a paginated index used to pull and hydrate the whole
    /// collection for one request.
    #[test]
    fn an_enormous_page_is_clamped() {
        assert_eq!(clamp_page_size(100_000_000), max_page_size());
    }

    /// Ordinary page sizes are untouched, so nothing in an app changes.
    #[test]
    fn ordinary_pages_pass_through() {
        assert_eq!(clamp_page_size(25), 25);
        assert_eq!(clamp_page_size(100), 100);
        assert_eq!(clamp_page_size(max_page_size()), max_page_size());
    }
}

#[cfg(test)]
mod xml_limit_tests {
    use super::*;

    /// The documented defaults hold when no `SOLI_MAX_XML_*` variable is set
    /// (the test environment sets none). A variable may raise or lower them.
    #[test]
    fn xml_limits_have_their_documented_defaults() {
        if crate::platform::env::var("SOLI_MAX_XML_BYTES").is_err() {
            assert_eq!(max_xml_bytes(), 64 * 1024 * 1024);
        }
        if crate::platform::env::var("SOLI_MAX_XML_DEPTH").is_err() {
            assert_eq!(max_xml_depth(), 256);
        }
        if crate::platform::env::var("SOLI_MAX_XML_NODES").is_err() {
            assert_eq!(max_xml_nodes(), 1_000_000);
        }
        if crate::platform::env::var("SOLI_MAX_XML_ATTRS").is_err() {
            assert_eq!(max_xml_attrs(), 1024);
        }
        if crate::platform::env::var("SOLI_MAX_XPATH_VISITS").is_err() {
            assert_eq!(max_xpath_visits(), 10_000_000);
        }
    }
}
