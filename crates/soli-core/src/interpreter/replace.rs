//! String replacement held to [`max_string_alloc_bytes`].
//!
//! `text.gsub(pattern, replacement)` multiplies the size of the replacement by
//! the number of matches, and one `$0` copies a whole match: two request
//! parameters of a megabyte could ask for a terabyte, and a failed allocation
//! aborts the process. `gsub`, `replace_all`, `sub`, `replace`, `Regex.replace`
//! and `Regex.replace_all` all go through here.
//!
//! A result that is no longer than the input is never refused, whatever the
//! limit: the input is already in memory.
//!
//! Each check starts with an upper bound that costs no search. Ordinary calls
//! stop there and run the usual `str` or `regex` replacement.

use std::borrow::Cow;

use regex::Regex;

use super::limits::max_string_alloc_bytes;

/// Refuse a literal replacement whose result would pass the limit. At most
/// `count` matches of `from` are replaced (`usize::MAX` for all of them).
pub fn check_literal(
    text: &str,
    from: &str,
    to: &str,
    count: usize,
    what: &str,
) -> Result<(), String> {
    check_literal_within(text, from, to, count, what, max_string_alloc_bytes())
}

fn check_literal_within(
    text: &str,
    from: &str,
    to: &str,
    count: usize,
    what: &str,
    max: u64,
) -> Result<(), String> {
    if to.len() <= from.len() {
        return Ok(());
    }
    let grown = |matches: usize| {
        text.len() as u128 + matches as u128 * (to.len() as u128 - from.len() as u128)
    };
    // An empty `from` matches around every character.
    let at_most = text
        .len()
        .checked_div(from.len())
        .unwrap_or(text.len().saturating_add(1));
    if grown(at_most.min(count)) <= u128::from(max) {
        return Ok(());
    }
    check_len(
        grown(text.matches(from).take(count).count()),
        text,
        what,
        max,
    )
}

/// `to` put `count` times in front of `text`: what a literal replacement of the
/// empty string does when it is given a count.
pub fn prepend_repeated(text: &str, to: &str, count: usize, what: &str) -> Result<String, String> {
    prepend_repeated_within(text, to, count, what, max_string_alloc_bytes())
}

fn prepend_repeated_within(
    text: &str,
    to: &str,
    count: usize,
    what: &str,
    max: u64,
) -> Result<String, String> {
    check_len(
        text.len() as u128 + to.len() as u128 * count as u128,
        text,
        what,
        max,
    )?;
    let mut out = to.repeat(count);
    out.push_str(text);
    Ok(out)
}

/// `re.replacen(text, limit, to)`, refused when the result would pass the
/// limit. As in the `regex` crate, a `limit` of 0 replaces every match and `to`
/// may refer to groups (`$1`, `${name}`, `$$`).
pub fn replace_regex<'t>(
    re: &Regex,
    text: &'t str,
    limit: usize,
    to: &str,
    what: &str,
) -> Result<Cow<'t, str>, String> {
    replace_regex_within(re, text, limit, to, what, max_string_alloc_bytes())
}

fn replace_regex_within<'t>(
    re: &Regex,
    text: &'t str,
    limit: usize,
    to: &str,
    what: &str,
    max: u64,
) -> Result<Cow<'t, str>, String> {
    let count = if limit == 0 { usize::MAX } else { limit };
    // Matches do not overlap and a group lies inside its match, so over the
    // whole text each `$` of `to` copies at most the text once.
    let groups = to.bytes().filter(|b| *b == b'$').count();
    let matches = text.len().saturating_add(1).min(count);
    let at_most = text.len() as u128 * (groups as u128 + 1) + matches as u128 * to.len() as u128;
    if at_most <= u128::from(max) {
        return Ok(re.replacen(text, limit, to));
    }

    if groups == 0 {
        let total = re
            .find_iter(text)
            .take(count)
            .fold(text.len() as u128, |total, m| {
                total - m.len() as u128 + to.len() as u128
            });
        check_len(total, text, what, max)?;
        return Ok(re.replacen(text, limit, to));
    }

    // The size depends on what the groups hold: build the result one reference
    // at a time, and stop at the first one that passes the limit.
    let pieces = split_references(to);
    let mut out = String::new();
    let mut last = 0;
    for caps in re.captures_iter(text).take(count) {
        let found = caps.get_match();
        out.push_str(&text[last..found.start()]);
        for piece in &pieces {
            caps.expand(piece, &mut out);
            check_len(out.len() as u128, text, what, max)?;
        }
        last = found.end();
    }
    check_len((out.len() + text.len() - last) as u128, text, what, max)?;
    out.push_str(&text[last..]);
    Ok(Cow::Owned(out))
}

/// Cut a replacement so that each piece holds at most one reference to a group.
/// Expanding the pieces in turn gives what expanding the whole gives.
fn split_references(to: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = to;
    while !rest.is_empty() {
        // The reference at the start of `rest`, if there is one: `$$`, or
        // `${...}` up to its brace, whatever is between them.
        let reference = if rest.starts_with("$$") {
            2
        } else if rest.starts_with("${") {
            rest.find('}').map_or(1, |end| end + 1)
        } else {
            usize::from(rest.starts_with('$'))
        };
        let end = rest[reference..]
            .find('$')
            .map_or(rest.len(), |next| reference + next);
        let (piece, tail) = rest.split_at(end);
        pieces.push(piece);
        rest = tail;
    }
    pieces
}

/// The text, pattern and replacement stay out of the message: they can come
/// from a request.
fn check_len(total: u128, text: &str, what: &str, max: u64) -> Result<(), String> {
    if total <= u128::from(max) || total <= text.len() as u128 {
        return Ok(());
    }
    Err(format!(
        "{what} would build a string over the {max}-byte limit. \
         Raise SOLI_MAX_STRING_ALLOC_BYTES if you really need it."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn literal(text: &str, from: &str, to: &str, count: usize, max: u64) -> Result<(), String> {
        check_literal_within(text, from, to, count, "gsub", max)
    }

    fn regex(
        pattern: &str,
        text: &str,
        limit: usize,
        to: &str,
        max: u64,
    ) -> Result<String, String> {
        let re = Regex::new(pattern).map_err(|e| e.to_string())?;
        replace_regex_within(&re, text, limit, to, "gsub", max).map(Cow::into_owned)
    }

    #[test]
    fn a_literal_result_may_reach_the_limit_and_not_pass_it() {
        assert!(literal("aaaaa", "a", "bb", usize::MAX, 10).is_ok());
        assert!(literal("aaaaaa", "a", "bb", usize::MAX, 10).is_err());
        // Only the matches that are replaced count.
        assert!(literal("aaaaaa", "a", "bb", 4, 10).is_ok());
        assert!(literal("aaaaaa", "a", "bb", 5, 10).is_err());
        // "é" is two bytes.
        assert!(literal("aaaaa", "a", "é", usize::MAX, 10).is_ok());
        assert!(literal("aaaaa", "a", "é", usize::MAX, 9).is_err());
    }

    #[test]
    fn an_empty_literal_matches_around_every_character() {
        assert_eq!("éa".replace("", "--").len(), 9);
        assert!(literal("éa", "", "--", usize::MAX, 9).is_ok());
        assert!(literal("éa", "", "--", usize::MAX, 8).is_err());
    }

    #[test]
    fn prepending_is_bounded_and_ends_at_once_for_an_empty_string() {
        let run = |to, count, max| prepend_repeated_within("abc", to, count, "gsub", max);
        assert_eq!(run("xy", 2, 7).as_deref(), Ok("xyxyabc"));
        assert!(run("xy", 2, 6).is_err());
        assert!(run("xy", usize::MAX, 1000).is_err());
        assert_eq!(run("", usize::MAX, 1000).as_deref(), Ok("abc"));
    }

    #[test]
    fn a_regex_result_may_reach_the_limit_and_not_pass_it() {
        assert_eq!(
            regex("[a]", "aaaaa", 0, "bb", 10).as_deref(),
            Ok("bbbbbbbbbb")
        );
        assert!(regex("[a]", "aaaaaa", 0, "bb", 10).is_err());
        assert_eq!(
            regex("[a]", "aaaaaa", 4, "bb", 10).as_deref(),
            Ok("bbbbbbbbaa")
        );
        assert!(regex("[a]", "aaaaaa", 5, "bb", 10).is_err());
    }

    /// One match is enough to pass the limit when the replacement repeats it.
    #[test]
    fn what_the_groups_hold_counts() {
        assert_eq!(regex("a+", "aaaa", 0, "$0$0", 8).as_deref(), Ok("aaaaaaaa"));
        assert!(regex("a+", "aaaa", 0, "$0$0", 7).is_err());
        assert!(regex("a+", "aaaa", 0, "$0$0$0", 10).is_err());
        assert!(regex("(?P<all>a+)", "aaaa", 1, "${all}${all}", 7).is_err());
        // The text after the last match counts too.
        assert!(regex("a+", "aabbbb", 0, "$0$0", 8).is_ok());
        assert!(regex("a+", "aabbbb", 0, "$0$0", 7).is_err());
    }

    /// A refusal must come before the memory is asked for: this one is 2 PB.
    #[test]
    fn a_huge_expansion_is_refused_without_being_built() {
        let text = "a".repeat(1 << 20);
        let to = "$0".repeat(1 << 20);
        assert!(regex("a+", &text, 0, &to, 1 << 21).is_err());
    }

    #[test]
    fn a_result_no_longer_than_the_input_is_never_refused() {
        let text = "a".repeat(100);
        assert!(literal(&text, "x", "yy", usize::MAX, 10).is_ok());
        assert!(literal(&text, "a", "b", usize::MAX, 10).is_ok());
        assert_eq!(regex("[x]", &text, 0, "yy", 10).as_ref(), Ok(&text));
        assert_eq!(regex("[x]", &text, 0, "$0$0", 10).as_ref(), Ok(&text));
        assert_eq!(regex("(a)", &text, 0, "$1", 10).as_ref(), Ok(&text));
        assert!(regex("(a)", &text, 1, "$1$1", 10).is_err());
    }

    /// The bounded construction must answer what the `regex` crate answers. The
    /// limit is the exact size of the result: the upper bound is above it, so
    /// the call takes the bounded path, and one byte less is refused.
    #[test]
    fn the_bounded_path_agrees_with_the_regex_crate() -> TestResult {
        let patterns = [
            r"(?P<w>\w+) (?P<n>\d+)?",
            "x*",
            "^",
            "$",
            "(a)|(b)",
            "é",
            "nothing here",
        ];
        let texts = ["", "abc", "ab 12 cd ", "élé été", "xxaxx"];
        let replacements = [
            "", "-", "$0", "$1", "$2$1", "${w}", "$w", "$wx", "${w}x", "$$", "$$1", "$$$1", "$",
            "a$", "${", "${w", "${w$1", "${w$1}", "${}", "$-", "$9", "é$0é", "<$0|$0>",
        ];
        let mut refused = 0;
        for pattern in patterns {
            let re = Regex::new(pattern)?;
            for text in texts {
                for to in replacements {
                    for limit in [0, 1, 2] {
                        let expected = re.replacen(text, limit, to);
                        let size = expected.len() as u64;
                        let run = |max| replace_regex_within(&re, text, limit, to, "gsub", max);
                        let case = format!("{pattern:?} {text:?} {to:?} {limit}");
                        assert_eq!(run(size)?, expected, "{case}");
                        if expected.len() > text.len() {
                            assert!(run(size - 1).is_err(), "{case}");
                            refused += 1;
                        }
                    }
                }
            }
        }
        assert!(refused > 100, "only {refused} cases grew their text");
        Ok(())
    }

    #[test]
    fn the_message_names_the_method_and_no_input() -> TestResult {
        let Err(message) = regex("[s]ecret", "secret", 0, "$0-secret", 8) else {
            return Err("the replacement was not refused".into());
        };
        assert_eq!(
            message,
            "gsub would build a string over the 8-byte limit. \
             Raise SOLI_MAX_STRING_ALLOC_BYTES if you really need it."
        );
        Ok(())
    }
}
