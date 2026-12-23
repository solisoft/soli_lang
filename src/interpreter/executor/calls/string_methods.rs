//! Method call evaluation - String methods.

use crate::error::RuntimeError;
use crate::interpreter::executor::{Interpreter, RuntimeResult};
use crate::interpreter::replace::{check_literal, replace_regex};
use crate::interpreter::value::{SoliStr, Value};
use crate::span::Span;

use std::cell::RefCell;
use std::rc::Rc;

/// Convert `snake_case` / `kebab-case` input to camel case. With `upper=false`
/// the first emitted char is lowercased (`fooBar`); with `upper=true` it is
/// uppercased (`FooBar`). Leading and consecutive separators are collapsed,
/// internal capitals are preserved (so already-camelized input is idempotent).
pub(crate) fn camelize_string(s: &str, upper: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut emitted_first = false;
    let mut capitalize_next = false;
    for ch in s.chars() {
        if ch == '_' || ch == '-' {
            capitalize_next = true;
            continue;
        }
        if !emitted_first {
            if upper {
                for u in ch.to_uppercase() {
                    out.push(u);
                }
            } else {
                for l in ch.to_lowercase() {
                    out.push(l);
                }
            }
            emitted_first = true;
            capitalize_next = false;
        } else if capitalize_next {
            for u in ch.to_uppercase() {
                out.push(u);
            }
            capitalize_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Reuse the original [`SoliStr`] when `slice` is the whole string (same
/// pointer and length); otherwise allocate a new one from the subslice.
///
/// Used by `trim`/`chomp`/`delete_prefix` and friends so a no-op method does
/// not allocate. `EcoString` clones are refcount bumps for long strings.
#[inline]
pub fn reuse_or_slice(original: &SoliStr, slice: &str) -> Value {
    if slice.len() == original.len() && std::ptr::eq(slice.as_ptr(), original.as_ptr()) {
        Value::String(original.clone())
    } else {
        Value::String(slice.into())
    }
}

/// `to_s` / identity: clone the EcoString (cheap) rather than re-allocate.
#[inline]
pub fn identity_string(s: &SoliStr) -> Value {
    Value::String(s.clone())
}

/// True when no byte of `s` is an ASCII lowercase letter.
///
/// A fold with `|` instead of `all()`: `all` stops at the first hit, and that
/// early exit keeps the loop scalar, so a 10 KB string that is already upper
/// case took 3.4 us — six times what `to_uppercase` costs. The fold has no
/// branch in its body and vectorizes; it always reads every byte, which is
/// what the no-op case has to do anyway.
#[inline]
fn has_no_ascii_lowercase(s: &str) -> bool {
    !s.bytes().fold(false, |acc, b| acc | b.is_ascii_lowercase())
}

/// True when no byte of `s` is an ASCII uppercase letter. See
/// [`has_no_ascii_lowercase`].
#[inline]
fn has_no_ascii_uppercase(s: &str) -> bool {
    !s.bytes().fold(false, |acc, b| acc | b.is_ascii_uppercase())
}

/// Uppercase with an ASCII fast path and a no-op when already upper.
///
/// The ASCII path converts a copy of the `SoliStr` in place: one allocation
/// and one copy, where building a `String` first and converting it paid two.
pub fn upcase_string(s: &SoliStr) -> Value {
    if s.is_ascii() {
        if has_no_ascii_lowercase(s) {
            return identity_string(s);
        }
        return Value::String(s.to_ascii_uppercase());
    }
    Value::String(s.to_uppercase())
}

/// Lowercase with an ASCII fast path and a no-op when already lower.
pub fn downcase_string(s: &SoliStr) -> Value {
    if s.is_ascii() {
        if has_no_ascii_uppercase(s) {
            return identity_string(s);
        }
        return Value::String(s.to_ascii_lowercase());
    }
    Value::String(s.to_lowercase())
}

/// The character at `index` of `s` (negative counts from the end), or
/// `None` when it is out of range. Indexing is by character, never by byte.
///
/// `s[i]` used to collect the whole string into a `Vec<char>` to read one
/// character: an allocation of four bytes per character and a full decode on
/// every access, so a loop over a string's indexes was quadratic. Here:
///
/// * when every byte up to the wanted one is ASCII (or, for a negative
///   index, every byte of the wanted suffix), each of those bytes is one
///   character, so the answer is a byte read;
/// * otherwise the characters are walked with `chars().nth`, which stops at
///   the wanted one and allocates nothing.
///
/// Callers that need the length for an out-of-range error count it
/// themselves; the hit path never does.
pub(crate) fn string_char_at(s: &str, index: i64) -> Option<Value> {
    let bytes = s.as_bytes();
    if index >= 0 {
        let i = usize::try_from(index).ok()?;
        // A string never has more characters than bytes.
        if i >= bytes.len() {
            return None;
        }
        if bytes[..=i].is_ascii() {
            return Some(char_to_value(bytes[i] as char));
        }
        return s.chars().nth(i).map(char_to_value);
    }
    // Negative: the `back`-th character from the end (1-based).
    let back = usize::try_from(index.unsigned_abs()).ok()?;
    if back > bytes.len() {
        return None;
    }
    if bytes[bytes.len() - back..].is_ascii() {
        return Some(char_to_value(bytes[bytes.len() - back] as char));
    }
    s.chars().rev().nth(back - 1).map(char_to_value)
}

/// Reverse a string by character, with a byte-wise fast path for ASCII.
///
/// The general path decodes each `char` (scanning backwards over continuation
/// bytes) and re-encodes it. For ASCII — which nearly every string a web app
/// reverses actually is — the reversed bytes are exactly the reversed
/// characters, so a plain byte reverse gives the identical answer without
/// touching UTF-8 at all.
///
/// `is_ascii` and `from_utf8` are both vectorised scans, so the fast path is
/// three cheap linear passes against one decode-and-re-encode pass. Written
/// once here because six sites across the two engines had their own copy.
pub(crate) fn reverse_string(s: &str) -> String {
    if s.is_ascii() {
        let mut bytes = s.as_bytes().to_vec();
        bytes.reverse();
        // Reversing ASCII bytes can only produce ASCII, so this never fails;
        // going through the checked conversion keeps the function safe and
        // still beats decoding chars.
        debug_assert!(std::str::from_utf8(&bytes).is_ok());
        return String::from_utf8(bytes).unwrap_or_else(|_| s.chars().rev().collect());
    }
    s.chars().rev().collect()
}

/// One `Value::String` per character.
///
/// Builds each character's text in a stack buffer rather than via
/// `c.to_string()`. A one-character name fits inline in `SoliStr`, so the
/// intermediate `String` was a heap allocation, a copy and a free per
/// character — pure overhead on a 50-character string, 50 times over.
pub(crate) fn char_to_value(c: char) -> Value {
    let mut buf = [0u8; 4];
    Value::String(SoliStr::from(&*c.encode_utf8(&mut buf)))
}

/// `text` without its line ending, `\r\n` being one.
pub(crate) fn chomp(text: &str) -> &str {
    text.strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .or_else(|| text.strip_suffix('\r'))
        .unwrap_or(text)
}

/// `s.split(delim)` as one `Value::String` per piece.
///
/// Each piece goes straight into a `SoliStr`. `part.to_string().into()` built
/// a `String` and then copied it again, because `EcoString::from(String)`
/// cannot adopt the buffer: a malloc, a copy and a free per piece for
/// nothing. The old pre-scan that counted the matches to size the `Vec` read
/// the whole string a second time; letting the `Vec` grow is cheaper for the
/// handful of pieces a split usually yields.
pub(crate) fn split_to_values(s: &str, delim: &str) -> Vec<Value> {
    // `str::split("")` also answers an empty string at both ends.
    if delim.is_empty() {
        return chars_to_values(s);
    }
    s.split(delim)
        .map(|part| Value::String(SoliStr::from(part)))
        .collect()
}

pub(crate) fn chars_to_values(s: &str) -> Vec<Value> {
    let mut out = Vec::with_capacity(s.len());
    let mut buf = [0u8; 4];
    for c in s.chars() {
        out.push(Value::String(SoliStr::from(&*c.encode_utf8(&mut buf))));
    }
    out
}

/// Swap the case of every character, with a byte-wise fast path for ASCII.
///
/// The general path is Unicode-correct and must stay: case mapping can change
/// length (`ß` uppercases to `SS`), so it cannot be done in place. ASCII has no
/// such case, and there the swap is a single pass over the bytes.
pub(crate) fn swapcase_string(s: &str) -> String {
    if s.is_ascii() {
        let mut bytes = s.as_bytes().to_vec();
        for b in bytes.iter_mut() {
            if b.is_ascii_uppercase() {
                *b = b.to_ascii_lowercase();
            } else if b.is_ascii_lowercase() {
                *b = b.to_ascii_uppercase();
            }
        }
        debug_assert!(std::str::from_utf8(&bytes).is_ok());
        if let Ok(swapped) = String::from_utf8(bytes) {
            return swapped;
        }
    }
    let mut result = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_uppercase() {
            result.extend(c.to_lowercase());
        } else {
            result.extend(c.to_uppercase());
        }
    }
    result
}

/// `to_i(base)` — parse an integer, optionally in a given radix.
///
/// The base used to be accepted and then silently discarded: `"ff".to_i(16)`
/// returned 0 rather than 255, and `"10".to_i(2)` returned 10 rather than 2.
/// Ignoring an argument is worse than rejecting it, because the wrong answer
/// looks like a right one.
///
/// Base 10 keeps the long-standing lenient behaviour — trailing junk and a
/// float-looking string still yield a number (`"4.88".to_i()` is 4), and
/// anything unparseable is 0, as Ruby does, and a number past an Int is the
/// nearest one: it is what reads a request's parameters. Other bases raise for
/// a number past an Int: its 64th bit made `random_hex(8).to_i(16)` a 0 half
/// of the time.
pub(crate) fn parse_to_int(s: &str, base: Option<u32>) -> Result<i64, String> {
    let trimmed = s.trim();
    match base {
        None | Some(10) => Ok(trimmed
            .parse::<i64>()
            .or_else(|_| trimmed.replace(',', ".").parse::<f64>().map(|f| f as i64))
            // `inf` and `nan` parse as floats, and are words.
            .ok()
            .filter(|_| trimmed.bytes().any(|b| b.is_ascii_digit()))
            .unwrap_or(0)),
        Some(b) if (2..=36).contains(&b) => {
            let (negative, digits) = match trimmed.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
            };
            // Accept the conventional prefixes for the bases that have them.
            let digits = match b {
                16 => digits
                    .strip_prefix("0x")
                    .or_else(|| digits.strip_prefix("0X"))
                    .unwrap_or(digits),
                8 => digits
                    .strip_prefix("0o")
                    .or_else(|| digits.strip_prefix("0O"))
                    .unwrap_or(digits),
                2 => digits
                    .strip_prefix("0b")
                    .or_else(|| digits.strip_prefix("0B"))
                    .unwrap_or(digits),
                _ => digits,
            };
            if digits.starts_with(['-', '+']) {
                return Ok(0);
            }
            let sign = if negative { "-" } else { "" };
            use std::num::IntErrorKind::{NegOverflow, PosOverflow};
            match i64::from_str_radix(&format!("{sign}{digits}"), b) {
                Ok(n) => Ok(n),
                Err(e) if matches!(e.kind(), PosOverflow | NegOverflow) => Err(format!(
                    "integer overflow: '{trimmed}' in base {b} does not fit in an Int (64 bits)"
                )),
                // ignored: not a number, which `to_i` reads as 0
                Err(_) => Ok(0),
            }
        }
        Some(b) => Err(format!("to_i base must be between 2 and 36, got {b}")),
    }
}

/// Byte boundary after exactly `count` Unicode scalars. Only inspect the
/// requested prefix, including for a short ASCII prefix of a large string.
fn char_boundary(s: &str, count: usize) -> Option<usize> {
    if count > s.len() {
        return None;
    }
    if s.as_bytes()[..count].is_ascii() {
        return Some(count);
    }
    let mut chars = s.chars();
    chars.nth(count - 1)?;
    Some(s.len() - chars.as_str().len())
}

pub(crate) fn substring(s: &SoliStr, args: &[Value], span: Span) -> RuntimeResult<Value> {
    if !(1..=2).contains(&args.len()) {
        return Err(RuntimeError::wrong_arity(2, args.len(), span));
    }
    let Value::Int(start) = args[0] else {
        return Err(RuntimeError::type_error(
            "substring expects integer start",
            span,
        ));
    };
    // Only the single-argument form accepts an offset from the end.
    if args.len() == 1 && start < 0 {
        let back = start.unsigned_abs();
        let offset = if back >= s.len() as u64 {
            0
        } else {
            s.char_indices()
                .rev()
                .nth(back as usize - 1)
                .map_or(0, |(i, _)| i)
        };
        return Ok(reuse_or_slice(s, &s[offset..]));
    }
    let bound = |n: i64| n.clamp(0, s.len() as i64) as usize;
    let start = bound(start);
    let end = match args.get(1) {
        Some(Value::Int(n)) => bound(*n),
        None => s.len(),
        _ => {
            return Err(RuntimeError::type_error(
                "substring expects integer end",
                span,
            ))
        }
    };
    if end <= start {
        return Ok(Value::String(SoliStr::new()));
    }
    let offset = char_boundary(s, start).unwrap_or(s.len());
    let tail = &s[offset..];
    let len = if end == s.len() {
        tail.len()
    } else {
        char_boundary(tail, end - start).unwrap_or(tail.len())
    };
    Ok(reuse_or_slice(s, &tail[..len]))
}

pub(crate) fn insert_chars(s: &SoliStr, args: &[Value], span: Span) -> RuntimeResult<Value> {
    if args.len() != 2 {
        return Err(RuntimeError::wrong_arity(2, args.len(), span));
    }
    let index = match args[0] {
        Value::Int(i) if i >= 0 => i,
        _ => {
            return Err(RuntimeError::type_error(
                "insert expects a non-negative integer index",
                span,
            ))
        }
    };
    let Value::String(extra) = &args[1] else {
        return Err(RuntimeError::type_error(
            "insert string expects a string argument",
            span,
        ));
    };
    let offset = usize::try_from(index)
        .ok()
        .and_then(|i| char_boundary(s, i))
        .ok_or_else(|| RuntimeError::type_error("insert index out of bounds", span))?;
    if extra.is_empty() {
        return Ok(Value::String(s.clone()));
    }
    let mut result = SoliStr::with_capacity(s.len() + extra.len());
    result.push_str(&s[..offset]);
    result.push_str(extra);
    result.push_str(&s[offset..]);
    Ok(Value::String(result))
}

/// A string's length in characters (Unicode scalar values), what
/// `length`, `len`, `size` and the padding widths count: `"héllo".length` is
/// 5. `bytesize` keeps the UTF-8 byte count.
pub(crate) fn char_len(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.chars().count()
    }
}

/// Where `sub` first starts in `s`, in characters, or -1: the index
/// `s[i]` and `substring` take.
pub(crate) fn char_index_of(s: &str, sub: &str) -> i64 {
    match s.find(sub) {
        Some(byte) => char_len(&s[..byte]) as i64,
        None => -1,
    }
}

/// Scan only through the first character of the first omitted word. Defer
/// allocating and normalizing separators until we know the text needs a cut.
pub(crate) fn truncate_words(s: &SoliStr, args: &[Value], span: Span) -> RuntimeResult<Value> {
    let suffix = match args {
        [_] => "…",
        [_, Value::String(suffix)] => suffix.as_ref(),
        [_, _] => {
            return Err(RuntimeError::type_error(
                "truncate_words expects a string suffix",
                span,
            ))
        }
        _ => {
            return Err(RuntimeError::wrong_arity(
                if args.is_empty() { 1 } else { 2 },
                args.len(),
                span,
            ))
        }
    };
    let count = match args[0] {
        Value::Int(n) if n >= 0 => n as u64,
        _ => {
            return Err(RuntimeError::type_error(
                "truncate_words expects a nonnegative integer count",
                span,
            ))
        }
    };
    if count == 0 {
        return Ok(Value::String(SoliStr::new()));
    }
    let mut words = 0;
    let mut end = 0;
    let mut in_word = false;
    let mut regular = true;
    let mut excess_bytes = 0;
    for (pos, ch) in s.char_indices() {
        if ch.is_whitespace() {
            if in_word {
                end = pos;
                in_word = false;
            }
        } else if !in_word {
            if words == count {
                let prefix = &s[..end];
                let mut out = SoliStr::with_capacity(end - excess_bytes + suffix.len());
                if regular {
                    out.push_str(prefix);
                } else {
                    for word in prefix.split_whitespace() {
                        if !out.is_empty() {
                            out.push(' ');
                        }
                        out.push_str(word);
                    }
                }
                out.push_str(suffix);
                return Ok(Value::String(out));
            }
            excess_bytes += pos - end - usize::from(words > 0);
            regular &= if words == 0 {
                pos == 0
            } else {
                &s[end..pos] == " "
            };
            words += 1;
            in_word = true;
        }
    }
    Ok(identity_string(s))
}

/// `truncate(length, suffix)` — counted in **characters**, suffix included.
///
/// Returns `None` when the string already fits, so the caller can hand back the
/// receiver unchanged. Both engines used to slice at the byte index
/// `length - suffix.len()`, which panicked the process (a 500 under `soli
/// serve`) whenever the cut fell inside a multi-byte character —
/// `"ééééé".truncate(3, "")` — and measured accented text by its UTF-8 bytes, so
/// `"héllo world".truncate(8)` kept one character fewer than its ASCII twin.
pub(crate) fn truncate_chars(s: &str, length: usize, suffix: &str) -> Option<String> {
    // A string never has more characters than bytes: this answers short strings
    // and `truncate(9223372036854775807)` without walking anything.
    if s.len() <= length {
        return None;
    }
    let suffix = match suffix.char_indices().nth(length) {
        Some((end, _)) => &suffix[..end],
        None => suffix,
    };
    let keep = length - suffix.chars().count();
    let cut = if s.is_ascii() {
        // More bytes than `length` is more characters than `length`.
        keep
    } else {
        let mut offsets = s.char_indices().map(|(byte, _)| byte);
        // Byte offset of character `keep`: where the string is cut.
        let cut = offsets.nth(keep)?;
        // Character `length` must exist too, or the string already fits.
        if length > keep {
            offsets.nth(length - keep - 1)?;
        }
        cut
    };
    let mut out = String::with_capacity(cut + suffix.len());
    out.push_str(&s[..cut]);
    out.push_str(suffix);
    Some(out)
}

/// Largest width the padding helpers will build.
///
/// `"x".ljust(9223372036854775807)` asked the allocator for nine exabytes and
/// aborted the process — reachable from any request that passes a user-supplied
/// number through `to_i()`, so a single crafted parameter could take down a
/// worker. A million characters is already far past any real column alignment,
/// and refusing beyond it turns a crash into an ordinary error.
pub(crate) const MAX_PAD_WIDTH: i64 = 1 << 20;

/// Validate a padding width: positive (or non-negative for the `pad` variants)
/// and within [`MAX_PAD_WIDTH`].
pub(crate) fn check_pad_width(width: i64, method: &str) -> Result<usize, String> {
    if width > MAX_PAD_WIDTH {
        return Err(format!(
            "{method} width {width} exceeds the maximum of {MAX_PAD_WIDTH}"
        ));
    }
    Ok(width.max(0) as usize)
}

/// URL-safe slug: lowercase, ASCII-fold common Latin accents, collapse any
/// run of non-`[a-z0-9]` chars to a single `-`, trim leading/trailing `-`.
pub(crate) fn slugify_string(s: &str) -> String {
    let lower = s.to_lowercase();
    let mut folded = String::with_capacity(lower.len());
    for ch in lower.chars() {
        match ch {
            'a'..='z' | '0'..='9' => folded.push(ch),
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' | 'ā' | 'ą' => folded.push('a'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' => folded.push('e'),
            'ì' | 'í' | 'î' | 'ï' | 'ī' => folded.push('i'),
            'ò' | 'ó' | 'ô' | 'ö' | 'õ' | 'ø' | 'ō' => folded.push('o'),
            'ù' | 'ú' | 'û' | 'ü' | 'ū' => folded.push('u'),
            'ý' | 'ÿ' => folded.push('y'),
            'ç' | 'ć' | 'č' => folded.push('c'),
            'ñ' | 'ń' => folded.push('n'),
            'š' => folded.push('s'),
            'ž' | 'ź' | 'ż' => folded.push('z'),
            'ł' => folded.push('l'),
            'œ' => folded.push_str("oe"),
            'æ' => folded.push_str("ae"),
            'ß' => folded.push_str("ss"),
            _ => folded.push('-'),
        }
    }
    let mut out = String::with_capacity(folded.len());
    let mut prev_hyphen = true; // suppress leading hyphens
    for ch in folded.chars() {
        if ch == '-' {
            if !prev_hyphen {
                out.push('-');
                prev_hyphen = true;
            }
        } else {
            out.push(ch);
            prev_hyphen = false;
        }
    }
    if out.ends_with('-') {
        out.pop();
    }
    out
}

impl Interpreter {
    pub(crate) fn call_string_method_borrowed(
        &self,
        s: &SoliStr,
        method_name: &str,
        arguments: &[Value],
        span: Span,
    ) -> Option<RuntimeResult<Value>> {
        let text: &str = s.as_ref();
        match method_name {
            "substring" => Some(substring(s, arguments, span)),
            "insert" => Some(insert_chars(s, arguments, span)),
            "truncate_words" => Some(truncate_words(s, arguments, span)),
            "length" | "len" | "size" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                Some(Ok(Value::Int(char_len(text) as i64)))
            }
            "to_s" | "to_string" | "join" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                Some(Ok(identity_string(s)))
            }
            "upcase" | "uppercase" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                Some(Ok(upcase_string(s)))
            }
            "downcase" | "lowercase" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                Some(Ok(downcase_string(s)))
            }
            "trim" | "strip" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                Some(Ok(reuse_or_slice(s, text.trim())))
            }
            "lstrip" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                Some(Ok(reuse_or_slice(s, text.trim_start())))
            }
            "rstrip" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                Some(Ok(reuse_or_slice(s, text.trim_end())))
            }
            "reverse" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                Some(Ok(Value::String(reverse_string(text).into())))
            }
            "slugify" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                Some(Ok(Value::String(slugify_string(text).into())))
            }
            "camelize" => {
                if arguments.len() > 1 {
                    return Some(Err(RuntimeError::wrong_arity(1, arguments.len(), span)));
                }
                let upper = match arguments.first() {
                    None => false,
                    Some(Value::Bool(b)) => *b,
                    Some(_) => {
                        return Some(Err(RuntimeError::type_error(
                            "camelize expects a boolean argument (true for PascalCase)",
                            span,
                        )))
                    }
                };
                Some(Ok(Value::String(camelize_string(text, upper).into())))
            }
            "empty?" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                Some(Ok(Value::Bool(text.is_empty())))
            }
            "contains" | "contains?" | "includes?" | "include?" => {
                if arguments.len() != 1 {
                    return Some(Err(RuntimeError::wrong_arity(1, arguments.len(), span)));
                }
                match &arguments[0] {
                    Value::String(sub) => Some(Ok(Value::Bool(text.contains(&**(sub))))),
                    _ => Some(Err(RuntimeError::type_error(
                        format!("{} expects a string argument", method_name),
                        span,
                    ))),
                }
            }
            "starts_with" | "starts_with?" => {
                if arguments.len() != 1 {
                    return Some(Err(RuntimeError::wrong_arity(1, arguments.len(), span)));
                }
                match &arguments[0] {
                    Value::String(prefix) => Some(Ok(Value::Bool(text.starts_with(&**(prefix))))),
                    _ => Some(Err(RuntimeError::type_error(
                        "starts_with? expects a string argument",
                        span,
                    ))),
                }
            }
            "ends_with" | "ends_with?" => {
                if arguments.len() != 1 {
                    return Some(Err(RuntimeError::wrong_arity(1, arguments.len(), span)));
                }
                match &arguments[0] {
                    Value::String(suffix) => Some(Ok(Value::Bool(text.ends_with(&**(suffix))))),
                    _ => Some(Err(RuntimeError::type_error(
                        "ends_with? expects a string argument",
                        span,
                    ))),
                }
            }
            "split" => {
                if arguments.len() > 1 {
                    return Some(Err(RuntimeError::wrong_arity(1, arguments.len(), span)));
                }
                let delim = if arguments.is_empty() {
                    " "
                } else {
                    match &arguments[0] {
                        Value::String(delim) => delim.as_ref(),
                        _ => {
                            return Some(Err(RuntimeError::type_error(
                                "split expects a string delimiter",
                                span,
                            )))
                        }
                    }
                };
                Some(Ok(Value::Array(Rc::new(RefCell::new(split_to_values(
                    text, delim,
                ))))))
            }
            "replace" => {
                if arguments.len() != 2 {
                    return Some(Err(RuntimeError::wrong_arity(2, arguments.len(), span)));
                }
                let from = match &arguments[0] {
                    Value::String(from) => from,
                    _ => {
                        return Some(Err(RuntimeError::type_error(
                            "replace expects a string pattern",
                            span,
                        )))
                    }
                };
                let to = match &arguments[1] {
                    Value::String(to) => to,
                    _ => {
                        return Some(Err(RuntimeError::type_error(
                            "replace expects a string replacement",
                            span,
                        )))
                    }
                };
                Some(
                    check_literal(text, from, to, usize::MAX, "replace")
                        .map(|()| Value::String(text.replace(&**(from), to).into()))
                        .map_err(|message| RuntimeError::General { message, span }),
                )
            }
            _ => None,
        }
    }

    /// Handle string methods.
    pub(crate) fn call_string_method(
        &mut self,
        s: &SoliStr,
        method_name: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if let Some(result) = self.call_string_method_borrowed(s, method_name, &arguments, span) {
            return result;
        }
        let text: &str = s.as_ref();

        match method_name {
            "starts_with?" => self.string_starts_with(text, arguments, span),
            "ends_with?" => self.string_ends_with(text, arguments, span),
            "chomp" => {
                if !arguments.is_empty() {
                    return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                }
                Ok(reuse_or_slice(s, chomp(text)))
            }
            "lstrip" => {
                if !arguments.is_empty() {
                    return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                }
                Ok(reuse_or_slice(s, text.trim_start()))
            }
            "rstrip" => {
                if !arguments.is_empty() {
                    return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                }
                Ok(reuse_or_slice(s, text.trim_end()))
            }
            "squeeze" => self.string_squeeze(text, arguments, span),
            "count" => self.string_count(text, arguments, span),
            "gsub" | "replace_all" => self.string_gsub(text, method_name, arguments, span),
            "sub" => self.string_sub(text, arguments, span),
            "match" => self.string_match(text, arguments, span),
            "scan" => self.string_scan(text, arguments, span),
            "tr" => self.string_tr(text, arguments, span),
            "center" => self.string_center(text, arguments, span),
            "ljust" => self.string_ljust(text, arguments, span),
            "rjust" => self.string_rjust(text, arguments, span),
            "ord" => self.string_ord(text, arguments, span),
            "bytes" => self.string_bytes(text, arguments, span),
            "chars" => self.string_chars(text, arguments, span),
            "lines" => self.string_lines(text, arguments, span),
            "bytesize" => self.string_bytesize(text, arguments, span),
            "chr" => self.string_chr(text, arguments, span),
            "capitalize" => self.string_capitalize(text, arguments, span),
            "swapcase" => self.string_swapcase(text, arguments, span),
            "delete" => self.string_delete(text, arguments, span),
            "delete_prefix" => {
                if arguments.len() != 1 {
                    return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
                }
                let prefix = match &arguments[0] {
                    Value::String(p) => p.as_ref(),
                    _ => {
                        return Err(RuntimeError::type_error(
                            "delete_prefix expects a string",
                            span,
                        ))
                    }
                };
                Ok(reuse_or_slice(s, text.strip_prefix(prefix).unwrap_or(text)))
            }
            "delete_suffix" => {
                if arguments.len() != 1 {
                    return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
                }
                let suffix = match &arguments[0] {
                    Value::String(p) => p.as_ref(),
                    _ => {
                        return Err(RuntimeError::type_error(
                            "delete_suffix expects a string",
                            span,
                        ))
                    }
                };
                Ok(reuse_or_slice(s, text.strip_suffix(suffix).unwrap_or(text)))
            }
            "partition" => self.string_partition(text, arguments, span),
            "rpartition" => self.string_rpartition(text, arguments, span),
            "reverse" => self.string_reverse(text, arguments, span),
            "hex" => self.string_hex(text, arguments, span),
            "oct" => self.string_oct(text, arguments, span),
            "truncate" => self.string_truncate(text, arguments, span),
            "length" | "len" | "size" => self.string_length(text, arguments, span),
            "to_s" | "to_string" => Ok(identity_string(s)),
            "to_i" | "to_int" => {
                let base = match arguments.first() {
                    None => None,
                    Some(Value::Int(b)) => Some(*b as u32),
                    Some(_) => {
                        return Err(RuntimeError::type_error("to_i base must be an Int", span))
                    }
                };
                match parse_to_int(text, base) {
                    Ok(n) => Ok(Value::Int(n)),
                    Err(msg) => Err(RuntimeError::type_error(msg, span)),
                }
            }
            "to_f" | "to_float" => {
                let trimmed = text.trim();
                // Support comma as decimal separator (e.g. "4,88".to_f => 4.88)
                Ok(Value::Float(
                    trimmed
                        .parse::<f64>()
                        .or_else(|_| trimmed.replace(',', ".").parse::<f64>())
                        .unwrap_or(0.0),
                ))
            }
            "upcase" | "uppercase" => Ok(upcase_string(s)),
            "downcase" | "lowercase" => Ok(downcase_string(s)),
            "html_entities" => {
                if !arguments.is_empty() {
                    return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                }
                Ok(Value::String(
                    crate::interpreter::builtins::html::html_numeric_entities(text).into(),
                ))
            }
            "trim" | "strip" => Ok(reuse_or_slice(s, text.trim())),
            "contains" | "contains?" => self.string_contains(text, arguments, span),
            "starts_with" => self.string_starts_with(text, arguments, span),
            "ends_with" => self.string_ends_with(text, arguments, span),
            "split" => self.string_split(text, arguments, span),
            "index_of" => self.string_index_of(text, arguments, span),
            "replace" => self.string_replace(text, arguments, span),
            "lpad" => self.string_lpad(text, arguments, span),
            "rpad" => self.string_rpad(text, arguments, span),
            "join" => Ok(identity_string(s)),
            "empty?" => self.string_empty(text, arguments, span),
            "includes?" | "include?" => self.string_include(text, arguments, span),
            "to_sym" => Ok(Value::Symbol(s.clone())),
            "parse_json" => match crate::interpreter::value::parse_json(text) {
                Ok(value) => Ok(value),
                Err(_) => Ok(Value::Hash(Rc::new(RefCell::new(
                    crate::interpreter::value::HashPairs::default(),
                )))),
            },
            // Parse JSON and only return a Hash; null when the input isn't
            // valid JSON or parses to a non-object (array, scalar, ...).
            "to_h" => match crate::interpreter::value::parse_json(text) {
                Ok(Value::Hash(h)) => Ok(Value::Hash(h)),
                _ => Ok(Value::Null),
            },
            "is_a?" => {
                if arguments.len() != 1 {
                    return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
                }
                let class_name = match &arguments[0] {
                    Value::String(s) => s.as_ref(),
                    _ => {
                        return Err(RuntimeError::type_error(
                            "is_a? expects a string argument",
                            span,
                        ))
                    }
                };
                Ok(Value::Bool(
                    class_name == "string" || class_name == "object",
                ))
            }
            "casecmp" => {
                if arguments.len() != 1 {
                    return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
                }
                let other = match &arguments[0] {
                    Value::String(o) => o,
                    _ => return Err(RuntimeError::type_error("casecmp expects a string", span)),
                };
                use std::cmp::Ordering;
                Ok(Value::Int(
                    match text
                        .to_lowercase()
                        .as_str()
                        .cmp(other.to_lowercase().as_ref())
                    {
                        Ordering::Less => -1,
                        Ordering::Equal => 0,
                        Ordering::Greater => 1,
                    },
                ))
            }
            "casecmp?" => {
                if arguments.len() != 1 {
                    return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
                }
                let other = match &arguments[0] {
                    Value::String(o) => o,
                    _ => return Err(RuntimeError::type_error("casecmp? expects a string", span)),
                };
                Ok(Value::Bool(text.to_lowercase() == other.to_lowercase()))
            }
            "prepend" => {
                if arguments.len() != 1 {
                    return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
                }
                let other = match &arguments[0] {
                    Value::String(o) => o,
                    _ => {
                        return Err(RuntimeError::type_error(
                            "prepend expects a string argument",
                            span,
                        ))
                    }
                };
                let mut result = other.to_string();
                result.push_str(text);
                Ok(Value::String(result.into()))
            }
            "chop" => {
                if !arguments.is_empty() {
                    return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                }
                let mut chars: Vec<char> = text.chars().collect();
                chars.pop();
                Ok(Value::String(chars.into_iter().collect::<String>().into()))
            }
            "ascii_only?" => {
                if !arguments.is_empty() {
                    return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                }
                Ok(Value::Bool(text.is_ascii()))
            }
            "succ" | "next" => {
                if !arguments.is_empty() {
                    return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                }
                Ok(Value::String(string_succ(text).into()))
            }
            _ => Err(RuntimeError::no_such_property(
                "String".to_string(),
                method_name.to_string(),
                span,
            )),
        }
    }

    fn string_starts_with(
        &self,
        s: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let prefix = match &arguments[0] {
            Value::String(p) => p,
            _ => {
                return Err(RuntimeError::type_error(
                    "starts_with? expects a string argument",
                    span,
                ))
            }
        };
        Ok(Value::Bool(s.starts_with(&**(prefix))))
    }

    fn string_ends_with(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let suffix = match &arguments[0] {
            Value::String(suf) => suf,
            _ => {
                return Err(RuntimeError::type_error(
                    "ends_with? expects a string argument",
                    span,
                ))
            }
        };
        Ok(Value::Bool(s.ends_with(&**(suffix))))
    }

    fn string_squeeze(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() > 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let chars_to_squeeze: Option<Vec<char>> = arguments.first().map(|v| match v {
            Value::String(s) => s.chars().collect(),
            _ => vec![],
        });

        let mut result = String::new();
        let mut last_char: Option<char> = None;

        for c in s.chars() {
            let should_squeeze = chars_to_squeeze
                .as_ref()
                .map(|chars| chars.contains(&c))
                .unwrap_or(true);

            if should_squeeze {
                if last_char != Some(c) {
                    result.push(c);
                }
            } else {
                result.push(c);
            }
            last_char = Some(c);
        }
        Ok(Value::String(result.into()))
    }

    fn string_count(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let substr = match &arguments[0] {
            Value::String(sub) => sub,
            _ => {
                return Err(RuntimeError::type_error(
                    "count expects a string argument",
                    span,
                ))
            }
        };
        let count = s.matches(&**(substr)).count() as i64;
        Ok(Value::Int(count))
    }

    fn string_gsub(
        &self,
        s: &str,
        name: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        // Two required, an optional third limits the replacements. Report the
        // minimum: saying "expected 3" implies all three are required, and the
        // VM already reports 2.
        if arguments.len() < 2 || arguments.len() > 3 {
            return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
        }
        let pattern = match &arguments[0] {
            Value::String(p) => p,
            _ => {
                return Err(RuntimeError::type_error(
                    "gsub expects a string pattern",
                    span,
                ))
            }
        };
        let replacement = match &arguments[1] {
            Value::String(r) => r.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "gsub expects a string replacement",
                    span,
                ))
            }
        };

        let result = if arguments.len() == 3 {
            let limit = match &arguments[2] {
                Value::Int(n) if *n >= 0 => *n as usize,
                _ => {
                    return Err(RuntimeError::type_error(
                        "gsub limit must be a non-negative integer",
                        span,
                    ))
                }
            };
            let re = crate::regex_cache::get_regex(pattern)
                .map_err(|e| RuntimeError::type_error(e, span))?;
            replace_regex(&re, s, limit, &replacement, name)
        } else {
            let re = crate::regex_cache::get_regex(pattern)
                .map_err(|e| RuntimeError::type_error(e, span))?;
            replace_regex(&re, s, 0, &replacement, name)
        }
        .map_err(|message| RuntimeError::General { message, span })?;
        Ok(Value::String(result.into()))
    }

    fn string_sub(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() != 2 {
            return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
        }
        let pattern = match &arguments[0] {
            Value::String(p) => p,
            _ => {
                return Err(RuntimeError::type_error(
                    "sub expects a string pattern",
                    span,
                ))
            }
        };
        let replacement = match &arguments[1] {
            Value::String(r) => r.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "sub expects a string replacement",
                    span,
                ))
            }
        };

        let re = crate::regex_cache::get_regex(pattern)
            .map_err(|e| RuntimeError::type_error(e, span))?;
        let result = replace_regex(&re, s, 1, &replacement, "sub")
            .map_err(|message| RuntimeError::General { message, span })?;
        Ok(Value::String(result.into()))
    }

    fn string_match(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let pattern = match &arguments[0] {
            Value::String(p) => p,
            _ => {
                return Err(RuntimeError::type_error(
                    "match expects a string pattern",
                    span,
                ))
            }
        };

        let re = crate::regex_cache::get_regex(pattern)
            .map_err(|e| RuntimeError::type_error(e, span))?;
        if let Some(captures) = re.captures(s) {
            let mut result = Vec::new();
            for i in 0..captures.len() {
                if let Some(m) = captures.get(i) {
                    result.push(Value::String(m.as_str().to_string().into()));
                }
            }
            Ok(Value::Array(Rc::new(RefCell::new(result))))
        } else {
            Ok(Value::Null)
        }
    }

    fn string_scan(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let pattern = match &arguments[0] {
            Value::String(p) => p,
            _ => {
                return Err(RuntimeError::type_error(
                    "scan expects a string pattern",
                    span,
                ))
            }
        };

        let re = crate::regex_cache::get_regex(pattern)
            .map_err(|e| RuntimeError::type_error(e, span))?;
        let matches: Vec<Value> = re
            .find_iter(s)
            .map(|m| Value::String(m.as_str().to_string().into()))
            .collect();
        Ok(Value::Array(Rc::new(RefCell::new(matches))))
    }

    fn string_tr(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() != 2 {
            return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
        }
        let from_chars = match &arguments[0] {
            Value::String(f) => f,
            _ => {
                return Err(RuntimeError::type_error(
                    "tr expects a string from pattern",
                    span,
                ))
            }
        };
        let to_chars = match &arguments[1] {
            Value::String(t) => t,
            _ => {
                return Err(RuntimeError::type_error(
                    "tr expects a string to pattern",
                    span,
                ))
            }
        };

        let mut result = String::new();
        for c in s.chars() {
            if let Some(pos) = from_chars.find(c) {
                if let Some(replacement) = to_chars.chars().nth(pos) {
                    result.push(replacement);
                }
            } else {
                result.push(c);
            }
        }
        Ok(Value::String(result.into()))
    }

    fn string_center(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.is_empty() || arguments.len() > 2 {
            return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
        }
        let width = match &arguments[0] {
            Value::Int(w) if *w > 0 => {
                check_pad_width(*w, "center").map_err(|m| RuntimeError::type_error(m, span))?
            }
            _ => {
                return Err(RuntimeError::type_error(
                    "center expects a positive integer width",
                    span,
                ))
            }
        };
        let pad_char = arguments
            .get(1)
            .map(|v| match v {
                Value::String(s) => s.chars().next().unwrap_or(' '),
                _ => ' ',
            })
            .unwrap_or(' ');

        if char_len(s) >= width {
            Ok(Value::String(s.to_string().into()))
        } else {
            let total_pad = width - char_len(s);
            let left_pad = total_pad / 2;
            let right_pad = total_pad - left_pad;
            let result =
                pad_char.to_string().repeat(left_pad) + s + &pad_char.to_string().repeat(right_pad);
            Ok(Value::String(result.into()))
        }
    }

    fn string_ljust(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.is_empty() || arguments.len() > 2 {
            return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
        }
        let width = match &arguments[0] {
            Value::Int(w) if *w > 0 => {
                check_pad_width(*w, "ljust").map_err(|m| RuntimeError::type_error(m, span))?
            }
            _ => {
                return Err(RuntimeError::type_error(
                    "ljust expects a positive integer width",
                    span,
                ))
            }
        };
        let pad_char = arguments
            .get(1)
            .map(|v| match v {
                Value::String(s) => s.chars().next().unwrap_or(' '),
                _ => ' ',
            })
            .unwrap_or(' ');

        if char_len(s) >= width {
            Ok(Value::String(s.to_string().into()))
        } else {
            let result = s.to_string() + &pad_char.to_string().repeat(width - char_len(s));
            Ok(Value::String(result.into()))
        }
    }

    fn string_rjust(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.is_empty() || arguments.len() > 2 {
            return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
        }
        let width = match &arguments[0] {
            Value::Int(w) if *w > 0 => {
                check_pad_width(*w, "rjust").map_err(|m| RuntimeError::type_error(m, span))?
            }
            _ => {
                return Err(RuntimeError::type_error(
                    "rjust expects a positive integer width",
                    span,
                ))
            }
        };
        let pad_char = arguments
            .get(1)
            .map(|v| match v {
                Value::String(s) => s.chars().next().unwrap_or(' '),
                _ => ' ',
            })
            .unwrap_or(' ');

        if char_len(s) >= width {
            Ok(Value::String(s.to_string().into()))
        } else {
            let result = pad_char.to_string().repeat(width - char_len(s)) + s;
            Ok(Value::String(result.into()))
        }
    }

    fn string_ord(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        if let Some(c) = s.chars().next() {
            Ok(Value::Int(c as i64))
        } else {
            Err(RuntimeError::type_error("ord on empty string", span))
        }
    }

    fn string_bytes(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let bytes: Vec<Value> = s.bytes().map(|b| Value::Int(b as i64)).collect();
        Ok(Value::Array(Rc::new(RefCell::new(bytes))))
    }

    fn string_chars(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        Ok(Value::Array(Rc::new(RefCell::new(chars_to_values(s)))))
    }

    fn string_lines(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let mut lines = Vec::with_capacity(s.bytes().filter(|b| *b == b'\n').count() + 1);
        for line in s.lines() {
            lines.push(Value::String(line.to_string().into()));
        }
        Ok(Value::Array(Rc::new(RefCell::new(lines))))
    }

    fn string_bytesize(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        Ok(Value::Int(s.len() as i64))
    }

    /// `"abc".chr` -> `"a"`, `"".chr` -> `""` (Ruby's `String#chr`).
    ///
    /// The method registry, the type checker and the member whitelist all
    /// already claimed this existed — only the two dispatch arms were missing,
    /// so `soli check` accepted `"abc".chr()` and the runtime answered "Cannot
    /// access property 'chr' on String". Takes the first *character*, not the
    /// first byte, so it does not split a multi-byte one.
    fn string_chr(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let first: String = s.chars().next().map(String::from).unwrap_or_default();
        Ok(Value::String(first.into()))
    }

    fn string_capitalize(
        &self,
        s: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let mut chars = s.chars();
        let result: String = match chars.next() {
            None => String::new(),
            Some(first) => {
                first.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase()
            }
        };
        Ok(Value::String(result.into()))
    }

    fn string_swapcase(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        Ok(Value::String(swapcase_string(s).into()))
    }

    fn string_delete(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let to_delete = match &arguments[0] {
            Value::String(d) => d,
            _ => {
                return Err(RuntimeError::type_error(
                    "delete expects a string argument",
                    span,
                ))
            }
        };
        let result = s.replace(&**(to_delete), "");
        Ok(Value::String(result.into()))
    }

    fn string_partition(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let sep = match &arguments[0] {
            Value::String(s) => s,
            _ => {
                return Err(RuntimeError::type_error(
                    "partition expects a string separator",
                    span,
                ))
            }
        };

        if let Some(pos) = s.find(&**(sep)) {
            let before = &s[..pos];
            let after = &s[pos + sep.len()..];
            let result = vec![
                Value::String(before.to_string().into()),
                Value::String(sep.to_string().into()),
                Value::String(after.to_string().into()),
            ];
            Ok(Value::Array(Rc::new(RefCell::new(result))))
        } else {
            let result = vec![
                Value::String(s.to_string().into()),
                Value::String("".into()),
                Value::String("".into()),
            ];
            Ok(Value::Array(Rc::new(RefCell::new(result))))
        }
    }

    fn string_rpartition(
        &self,
        s: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let sep = match &arguments[0] {
            Value::String(s) => s,
            _ => {
                return Err(RuntimeError::type_error(
                    "rpartition expects a string separator",
                    span,
                ))
            }
        };

        if let Some(pos) = s.rfind(&**(sep)) {
            let before = &s[..pos];
            let after = &s[pos + sep.len()..];
            let result = vec![
                Value::String(before.to_string().into()),
                Value::String(sep.to_string().into()),
                Value::String(after.to_string().into()),
            ];
            Ok(Value::Array(Rc::new(RefCell::new(result))))
        } else {
            let result = vec![
                Value::String("".into()),
                Value::String("".into()),
                Value::String(s.to_string().into()),
            ];
            Ok(Value::Array(Rc::new(RefCell::new(result))))
        }
    }

    fn string_reverse(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let result: String = reverse_string(s);
        Ok(Value::String(result.into()))
    }

    fn string_hex(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let result = i64::from_str_radix(s, 16)
            .map_err(|e| RuntimeError::type_error(format!("invalid hex: {}", e), span))?;
        Ok(Value::Int(result))
    }

    fn string_oct(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let result = i64::from_str_radix(s, 8)
            .map_err(|e| RuntimeError::type_error(format!("invalid octal: {}", e), span))?;
        Ok(Value::Int(result))
    }

    fn string_truncate(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.is_empty() || arguments.len() > 2 {
            return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
        }
        let length = match &arguments[0] {
            Value::Int(l) if *l > 0 => *l as usize,
            _ => {
                return Err(RuntimeError::type_error(
                    "truncate expects a positive integer length",
                    span,
                ))
            }
        };
        let suffix = arguments
            .get(1)
            .map(|v| match v {
                Value::String(s) => s.as_ref(),
                _ => "...",
            })
            .unwrap_or("...");

        Ok(Value::String(
            truncate_chars(s, length, suffix)
                .unwrap_or_else(|| s.to_string())
                .into(),
        ))
    }

    fn string_length(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        Ok(Value::Int(char_len(s) as i64))
    }

    fn string_contains(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let substr = match &arguments[0] {
            Value::String(sub) => sub,
            _ => {
                return Err(RuntimeError::type_error(
                    "contains expects a string argument",
                    span,
                ))
            }
        };
        Ok(Value::Bool(s.contains(&**(substr))))
    }

    fn string_split(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() > 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let delim: &str = if arguments.is_empty() {
            " "
        } else {
            match &arguments[0] {
                Value::String(d) => d.as_ref(),
                _ => {
                    return Err(RuntimeError::type_error(
                        "split expects a string delimiter",
                        span,
                    ))
                }
            }
        };
        Ok(Value::Array(Rc::new(RefCell::new(split_to_values(
            s, delim,
        )))))
    }

    fn string_index_of(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let substr = match &arguments[0] {
            Value::String(sub) => sub,
            _ => {
                return Err(RuntimeError::type_error(
                    "index_of expects a string argument",
                    span,
                ))
            }
        };
        Ok(Value::Int(char_index_of(s, substr)))
    }

    fn string_replace(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() != 2 {
            return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
        }
        let from = match &arguments[0] {
            Value::String(f) => f,
            _ => {
                return Err(RuntimeError::type_error(
                    "replace expects string from",
                    span,
                ))
            }
        };
        let to = match &arguments[1] {
            Value::String(t) => t,
            _ => return Err(RuntimeError::type_error("replace expects string to", span)),
        };
        check_literal(s, from, to, usize::MAX, "replace")
            .map_err(|message| RuntimeError::General { message, span })?;
        Ok(Value::String(s.replace(&**(from), to).into()))
    }

    fn string_lpad(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.is_empty() || arguments.len() > 2 {
            return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
        }
        let width = match &arguments[0] {
            Value::Int(w) if *w >= 0 => {
                check_pad_width(*w, "lpad").map_err(|m| RuntimeError::type_error(m, span))?
            }
            _ => {
                return Err(RuntimeError::type_error(
                    "lpad expects non-negative integer width",
                    span,
                ))
            }
        };
        let pad_char = arguments
            .get(1)
            .map(|v| match v {
                Value::String(ps) => ps.chars().next().unwrap_or(' '),
                _ => ' ',
            })
            .unwrap_or(' ');
        if char_len(s) >= width {
            Ok(Value::String(s.to_string().into()))
        } else {
            let padding = width - char_len(s);
            Ok(Value::String(
                (pad_char.to_string().repeat(padding) + s).into(),
            ))
        }
    }

    fn string_rpad(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.is_empty() || arguments.len() > 2 {
            return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
        }
        let width = match &arguments[0] {
            Value::Int(w) if *w >= 0 => {
                check_pad_width(*w, "rpad").map_err(|m| RuntimeError::type_error(m, span))?
            }
            _ => {
                return Err(RuntimeError::type_error(
                    "rpad expects non-negative integer width",
                    span,
                ))
            }
        };
        let pad_char = arguments
            .get(1)
            .map(|v| match v {
                Value::String(ps) => ps.chars().next().unwrap_or(' '),
                _ => ' ',
            })
            .unwrap_or(' ');
        if char_len(s) >= width {
            Ok(Value::String(s.to_string().into()))
        } else {
            let padding = width - char_len(s);
            Ok(Value::String(
                (s.to_string() + &pad_char.to_string().repeat(padding)).into(),
            ))
        }
    }

    fn string_empty(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        Ok(Value::Bool(s.is_empty()))
    }

    fn string_include(&self, s: &str, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let substr = match &arguments[0] {
            Value::String(sub) => sub,
            _ => {
                return Err(RuntimeError::type_error(
                    "include? expects a string argument",
                    span,
                ))
            }
        };
        Ok(Value::Bool(s.contains(&**(substr))))
    }
}

/// Increment a string like Ruby's `String#succ`.
/// Finds the last alphanumeric run and increments it with carry.
pub(crate) fn string_succ(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return s.to_string();
    }

    let mut end = chars.len();
    while end > 0 {
        end -= 1;
        if chars[end].is_alphanumeric() {
            break;
        }
    }
    if !chars[end].is_alphanumeric() {
        return s.to_string();
    }

    let mut start = end;
    while start > 0 && chars[start - 1].is_alphanumeric() {
        start -= 1;
    }

    let mut result: Vec<char> = chars.clone();
    let mut carry = true;
    let mut j = end;
    loop {
        if !carry || j < start {
            break;
        }
        let c = result[j];
        if c.is_ascii_digit() {
            if c == '9' {
                result[j] = '0';
            } else {
                result[j] = (c as u8 + 1) as char;
                carry = false;
            }
        } else if c.is_ascii_lowercase() {
            if c == 'z' {
                result[j] = 'a';
            } else {
                result[j] = (c as u8 + 1) as char;
                carry = false;
            }
        } else if c.is_ascii_uppercase() {
            if c == 'Z' {
                result[j] = 'A';
            } else {
                result[j] = (c as u8 + 1) as char;
                carry = false;
            }
        }
        if j > start {
            j -= 1;
        } else {
            break;
        }
    }

    if carry {
        let first = chars[start];
        let new = if first.is_ascii_digit() {
            '1'
        } else if first.is_ascii_lowercase() {
            'a'
        } else {
            'A'
        };
        result.insert(start, new);
    }

    result.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::{
        camelize_string, downcase_string, parse_to_int, reverse_string, slugify_string,
        split_to_values, string_char_at, string_succ, truncate_chars, upcase_string,
    };
    use crate::interpreter::value::{SoliStr, Value};

    #[test]
    fn bounded_substring_and_insert_on_both_dispatchers() {
        use Value::{Int, String as Str};
        let interpreter = super::Interpreter::new();
        let vm = crate::vm::Vm::new();
        let span = super::Span::default();
        let text = SoliStr::from("aé日😄");
        for (method, args, expected) in [
            ("substring", vec![Int(1), Int(3)], Some("é日")),
            ("substring", vec![Int(-2)], Some("日😄")),
            ("substring", vec![Int(-2), Int(2)], Some("aé")),
            ("substring", vec![Int(i64::MIN)], Some("aé日😄")),
            ("substring", vec![Int(2), Int(i64::MAX)], Some("日😄")),
            ("substring", vec![Int(5)], Some("")),
            ("substring", vec![Int(1), Value::Null], None),
            ("insert", vec![Int(2), Str("!".into())], Some("aé!日😄")),
            ("insert", vec![Int(4), Str("!".into())], Some("aé日😄!")),
            ("insert", vec![Int(5), Str("".into())], None),
            ("insert", vec![Int(-1), Str("!".into())], None),
        ] {
            for result in [
                interpreter
                    .call_string_method_borrowed(&text, method, &args, span)
                    .expect("registered"),
                vm.vm_call_string_method(&text, method, &args, span),
            ] {
                assert_eq!(result.ok(), expected.map(|s| Str(s.into())));
            }
        }
    }

    /// Each replacement asks for 70 MB, over the 64 MiB default. The error is
    /// not a type error: the arguments are valid.
    #[test]
    fn oversized_replacements_are_refused_on_both_dispatchers() {
        use Value::{Int, String as Str};
        let mut interpreter = super::Interpreter::new();
        let vm = crate::vm::Vm::new();
        let span = super::Span::default();
        let text = SoliStr::from("a".repeat(1000));
        let long = || Str("b".repeat(70_000).into());
        let groups = || Str("$0".repeat(70_000).into());
        for (method, args) in [
            ("replace", vec![Str("a".into()), long()]),
            ("gsub", vec![Str("a".into()), long()]),
            ("gsub", vec![Str("a".into()), long(), Int(999)]),
            ("gsub", vec![Str("[a]".into()), long()]),
            ("gsub", vec![Str("[a]".into()), long(), Int(999)]),
            ("replace_all", vec![Str("[a]".into()), long()]),
            ("sub", vec![Str("a+".into()), groups()]),
        ] {
            for result in [
                interpreter.call_string_method(&text, method, args.clone(), span),
                vm.vm_call_string_method(&text, method, &args, span),
            ] {
                let Err(crate::error::RuntimeError::General { message, .. }) = result else {
                    panic!("{method} was not refused with a general error");
                };
                assert!(
                    message.starts_with(&format!("{method} would build a string over the ")),
                    "{message}"
                );
            }
        }
    }

    /// What the VM answered before the size check: a count of 0 replaces nothing
    /// for a plain pattern and everything for a regex, `$0` is plain text in the
    /// first case, and an empty pattern with a count inserts at the start.
    #[test]
    fn replacement_counts_keep_their_meaning_on_the_vm() {
        use Value::{Int, String as Str};
        let vm = crate::vm::Vm::new();
        let span = super::Span::default();
        for (pattern, to, limit, expected) in [
            ("a", "b", 0, "aaa"),
            ("[a]", "b", 0, "bbb"),
            ("[a]", "b", 2, "bba"),
            ("a", "<$0>", 1, "<$0>aa"),
            ("[a]", "<$0>", 1, "<a>aa"),
            ("", "-", 2, "--aaa"),
            ("", "", i64::MAX, "aaa"),
        ] {
            let args = [Str(pattern.into()), Str(to.into()), Int(limit)];
            let result = vm.vm_call_string_method(&SoliStr::from("aaa"), "gsub", &args, span);
            assert_eq!(
                result.ok(),
                Some(Str(expected.into())),
                "{pattern:?} {to:?} {limit}"
            );
        }
    }

    #[test]
    fn truncate_words_on_both_dispatchers() {
        let interpreter = super::Interpreter::new();
        let vm = crate::vm::Vm::new();
        let span = super::Span::default();
        let call = |s: &SoliStr, args: &[Value]| {
            [
                interpreter
                    .call_string_method_borrowed(s, "truncate_words", args, span)
                    .expect("registered"),
                vm.vm_call_string_method(s, "truncate_words", args, span),
            ]
        };
        use Value::{Int, String as Str};
        for (text, args, expected) in [
            ("", vec![Int(2)], ""),
            ("   ", vec![Int(1)], "   "),
            ("one two", vec![Int(0)], ""),
            (" one  two ", vec![Int(2)], " one  two "),
            ("one two three", vec![Int(2)], "one two…"),
            ("\tété\u{2003}東京\n 😀  end", vec![Int(3)], "été 東京 😀…"),
            ("a\tb c", vec![Int(2), Str("!".into())], "a b!"),
            ("a b", vec![Int(1), Str("".into())], "a"),
        ] {
            for result in call(&text.into(), &args) {
                assert_eq!(result.unwrap(), Str(expected.into()));
            }
        }
        let s: SoliStr = "  a longer string with   original spacing ".into();
        for result in call(&s, &[Int(i64::MAX)]) {
            let Str(value) = result.unwrap() else {
                panic!("expected a string")
            };
            assert_eq!(value.as_ptr(), s.as_ptr());
        }
        for args in [
            vec![],
            vec![Int(-1)],
            vec![Value::Float(1.0)],
            vec![Str("1".into())],
            vec![Int(0), Int(2)],
            vec![Int(1), Str("".into()), Int(3)],
        ] {
            let [tree, vm] = call(&s, &args);
            assert_eq!(tree.unwrap_err().to_string(), vm.unwrap_err().to_string());
        }
    }

    fn char_at(s: &str, i: i64) -> Option<String> {
        string_char_at(s, i).map(|v| match v {
            Value::String(c) => c.to_string(),
            other => panic!("not a string: {other:?}"),
        })
    }

    /// `s[i]` is by character on every path: the ASCII byte read, the
    /// `chars().nth` walk, and the negative forms of both must agree with
    /// indexing a `Vec<char>`, which is what the VM used to build.
    #[test]
    fn string_char_at_matches_char_vector_indexing() {
        let samples = [
            "",
            "a",
            "hello",
            "héllo wörld😀",
            "ab😀",
            "😀ab",
            "aé",
            "éa",
            "日本語テキスト",
        ];
        for s in samples {
            let chars: Vec<char> = s.chars().collect();
            let n = chars.len() as i64;
            for i in -(n + 3)..(n + 3) {
                let expected = if i < 0 {
                    usize::try_from(n + i).ok().and_then(|k| chars.get(k))
                } else {
                    chars.get(i as usize)
                }
                .map(|c| c.to_string());
                assert_eq!(char_at(s, i), expected, "{s:?}[{i}]");
            }
        }
        assert_eq!(char_at("abc", i64::MIN), None);
        assert_eq!(char_at("abc", i64::MAX), None);
        assert_eq!(char_at("héllo", i64::MIN), None);
    }

    /// An already-cased ASCII string comes back as the receiver itself
    /// (same buffer), and a string that needs work is converted correctly.
    #[test]
    fn upcase_and_downcase_share_a_no_op_and_convert_otherwise() {
        let upper = SoliStr::from("ALREADY UPPER CASE, LONG ENOUGH TO LIVE ON THE HEAP 123");
        let lower = SoliStr::from("already lower case, long enough to live on the heap 123");
        let shares = |v: Value, s: &SoliStr| match v {
            Value::String(out) => out.as_ptr() == s.as_ptr(),
            _ => false,
        };
        assert!(shares(upcase_string(&upper), &upper));
        assert!(shares(downcase_string(&lower), &lower));
        let text = |v: Value| match v {
            Value::String(out) => out.to_string(),
            other => panic!("not a string: {other:?}"),
        };
        assert_eq!(
            text(upcase_string(&lower)),
            lower.to_uppercase().to_string()
        );
        assert_eq!(
            text(downcase_string(&upper)),
            upper.to_lowercase().to_string()
        );
        assert_eq!(text(upcase_string(&SoliStr::from("mIxEd"))), "MIXED");
        assert_eq!(text(downcase_string(&SoliStr::from("mIxEd"))), "mixed");
        // Non-ASCII still takes the Unicode mapping.
        assert_eq!(text(upcase_string(&SoliStr::from("école"))), "ÉCOLE");
        assert_eq!(text(downcase_string(&SoliStr::from("ÉCOLE"))), "école");
        assert_eq!(text(upcase_string(&SoliStr::from(""))), "");
    }

    #[test]
    fn split_to_values_matches_str_split() {
        for (s, d) in [("a,b,,c", ","), ("", ","), ("x", ","), ("a::b", "::")] {
            let got: Vec<String> = split_to_values(s, d)
                .into_iter()
                .map(|v| match v {
                    Value::String(p) => p.to_string(),
                    other => panic!("not a string: {other:?}"),
                })
                .collect();
            let expected: Vec<String> = s.split(d).map(str::to_string).collect();
            assert_eq!(got, expected, "{s:?}.split({d:?})");
        }
        assert_eq!(split_to_values("abc", "").len(), 3);
        assert!(split_to_values("", "").is_empty());
    }

    #[test]
    fn camelize_snake_case_lower() {
        assert_eq!(camelize_string("foo_bar", false), "fooBar");
        assert_eq!(camelize_string("foo_bar_baz", false), "fooBarBaz");
    }

    #[test]
    fn camelize_snake_case_upper() {
        assert_eq!(camelize_string("foo_bar", true), "FooBar");
        assert_eq!(camelize_string("foo_bar_baz", true), "FooBarBaz");
    }

    #[test]
    fn camelize_kebab_case() {
        assert_eq!(camelize_string("foo-bar", false), "fooBar");
        assert_eq!(camelize_string("foo-bar", true), "FooBar");
        assert_eq!(camelize_string("a-b-c-d", false), "aBCD");
    }

    #[test]
    fn camelize_mixed_separators() {
        assert_eq!(camelize_string("foo_bar-baz", false), "fooBarBaz");
    }

    #[test]
    fn camelize_idempotent_on_camelcase() {
        assert_eq!(camelize_string("fooBar", false), "fooBar");
        assert_eq!(camelize_string("FooBar", true), "FooBar");
    }

    #[test]
    fn camelize_lowercases_first_char_in_lower_mode() {
        assert_eq!(camelize_string("FooBar", false), "fooBar");
    }

    #[test]
    fn camelize_uppercases_first_char_in_upper_mode() {
        assert_eq!(camelize_string("fooBar", true), "FooBar");
    }

    #[test]
    fn camelize_empty_and_single_word() {
        assert_eq!(camelize_string("", false), "");
        assert_eq!(camelize_string("", true), "");
        assert_eq!(camelize_string("foo", false), "foo");
        assert_eq!(camelize_string("foo", true), "Foo");
    }

    #[test]
    fn camelize_handles_leading_trailing_consecutive_separators() {
        assert_eq!(camelize_string("_foo_bar", false), "fooBar");
        assert_eq!(camelize_string("foo_bar_", false), "fooBar");
        assert_eq!(camelize_string("foo__bar", false), "fooBar");
        assert_eq!(camelize_string("--foo--bar--", true), "FooBar");
        assert_eq!(camelize_string("___", false), "");
    }

    #[test]
    fn to_i_honours_the_radix_and_matches_ruby() {
        use super::parse_to_int;
        // The base used to be accepted and discarded, so these all returned 0.
        assert_eq!(parse_to_int("ff", Some(16)), Ok(255));
        assert_eq!(parse_to_int("FF", Some(16)), Ok(255));
        assert_eq!(parse_to_int("0xff", Some(16)), Ok(255));
        assert_eq!(parse_to_int("10", Some(2)), Ok(2));
        assert_eq!(parse_to_int("0b10", Some(2)), Ok(2));
        assert_eq!(parse_to_int("777", Some(8)), Ok(511));
        assert_eq!(parse_to_int("z", Some(36)), Ok(35));
        assert_eq!(parse_to_int("-ff", Some(16)), Ok(-255));
        assert_eq!(parse_to_int("+ff", Some(16)), Ok(255));
    }

    #[test]
    fn to_i_base_ten_keeps_its_lenient_behaviour() {
        // Base 10 has a float form to fall back on, and unparseable input has
        // always been 0 rather than an error — matching Ruby.
        assert_eq!(parse_to_int("42", None), Ok(42));
        assert_eq!(parse_to_int("42", Some(10)), Ok(42));
        assert_eq!(parse_to_int("4.88", None), Ok(4));
        assert_eq!(parse_to_int("4,88", None), Ok(4));
        assert_eq!(parse_to_int("  7  ", None), Ok(7));
        assert_eq!(parse_to_int("abc", None), Ok(0));
        assert_eq!(parse_to_int("", None), Ok(0));
    }

    #[test]
    fn to_i_raises_past_an_int_in_another_base() {
        use super::parse_to_int;
        assert_eq!(parse_to_int("7fffffffffffffff", Some(16)), Ok(i64::MAX));
        assert_eq!(parse_to_int("-8000000000000000", Some(16)), Ok(i64::MIN));
        for (text, base) in [
            ("8000000000000000", 16),
            ("-8000000000000001", 16),
            ("0xffffffffffffffff", 16),
            ("1000000000000000000000", 8),
        ] {
            assert_eq!(
                parse_to_int(text, Some(base)),
                Err(format!(
                    "integer overflow: '{text}' in base {base} does not fit in an Int (64 bits)"
                ))
            );
        }
        for text in ["--5", "-+5", "+-5", "0x-5", "zz", "-", ""] {
            assert_eq!(parse_to_int(text, Some(16)), Ok(0), "{text}");
        }
    }

    #[test]
    fn to_i_reads_the_nearest_int_in_base_ten() {
        use super::parse_to_int;
        for (text, n) in [
            ("99999999999999999999", i64::MAX),
            ("-99999999999999999999", i64::MIN),
            ("1e30", i64::MAX),
            ("inf", 0),
            ("-Infinity", 0),
            ("NaN", 0),
        ] {
            assert_eq!(parse_to_int(text, None), Ok(n), "{text}");
        }
    }

    #[test]
    fn to_i_rejects_a_radix_outside_the_supported_range() {
        assert!(parse_to_int("1", Some(1)).is_err());
        assert!(parse_to_int("1", Some(37)).is_err());
        assert!(parse_to_int("1", Some(0)).is_err());
    }

    #[test]
    fn reverse_ascii_matches_the_char_by_char_result() {
        for input in ["", "a", "hello", "hello world", "12345", "a b c"] {
            assert_eq!(
                reverse_string(input),
                input.chars().rev().collect::<String>()
            );
        }
    }

    #[test]
    fn reverse_keeps_multibyte_characters_intact() {
        // The ASCII fast path must not touch these — reversing their bytes
        // would produce invalid UTF-8 rather than reversed text.
        assert_eq!(reverse_string("café"), "éfac");
        assert_eq!(reverse_string("日本語"), "語本日");
        assert_eq!(reverse_string("a→b"), "b→a");
        assert_eq!(reverse_string("héllo wörld"), "dlröw olléh");
    }

    #[test]
    fn reverse_agrees_with_the_general_path_on_mixed_input() {
        for input in ["ünïcode", "🙂ok", "ascii-then-é", "é-then-ascii"] {
            assert_eq!(
                reverse_string(input),
                input.chars().rev().collect::<String>()
            );
        }
    }

    #[test]
    fn slugify_basic() {
        assert_eq!(slugify_string("Hello World"), "hello-world");
    }

    #[test]
    fn slugify_strips_french_accents() {
        assert_eq!(slugify_string("Café & Croissant"), "cafe-croissant");
        assert_eq!(slugify_string("Crème brûlée"), "creme-brulee");
        assert_eq!(slugify_string("Œuf au plat"), "oeuf-au-plat");
    }

    #[test]
    fn slugify_collapses_and_trims_hyphens() {
        assert_eq!(slugify_string("  ---hello---  "), "hello");
        assert_eq!(slugify_string("a___b   c"), "a-b-c");
    }

    #[test]
    fn slugify_empty_and_punctuation_only() {
        assert_eq!(slugify_string(""), "");
        assert_eq!(slugify_string("!!!"), "");
    }

    #[test]
    fn slugify_keeps_digits() {
        assert_eq!(slugify_string("Pizza 4 You"), "pizza-4-you");
    }

    #[test]
    fn succ_basic_lowercase() {
        assert_eq!(string_succ("a"), "b");
        assert_eq!(string_succ("z"), "aa");
        assert_eq!(string_succ("aa"), "ab");
        assert_eq!(string_succ("az"), "ba");
        assert_eq!(string_succ("zz"), "aaa");
    }

    #[test]
    fn succ_basic_uppercase() {
        assert_eq!(string_succ("A"), "B");
        assert_eq!(string_succ("Z"), "AA");
        assert_eq!(string_succ("ZZ"), "AAA");
    }

    #[test]
    fn succ_basic_digits() {
        assert_eq!(string_succ("0"), "1");
        assert_eq!(string_succ("9"), "10");
        assert_eq!(string_succ("99"), "100");
    }

    #[test]
    fn succ_mixed() {
        assert_eq!(string_succ("a9"), "b0");
    }

    #[test]
    fn succ_no_alnum() {
        assert_eq!(string_succ("!!!"), "!!!");
        assert_eq!(string_succ(""), "");
    }

    #[test]
    fn truncate_cuts_multibyte_text_at_a_character_boundary() {
        // Used to panic: byte 3 is inside the second 'é'.
        assert_eq!(truncate_chars("ééééé", 3, "").as_deref(), Some("ééé"));
        assert_eq!(truncate_chars("ééééé", 4, "...").as_deref(), Some("é..."));
        assert_eq!(
            truncate_chars("日本語テキスト", 4, "…").as_deref(),
            Some("日本語…")
        );
        assert_eq!(truncate_chars("😀😀😀", 2, "").as_deref(), Some("😀😀"));
    }

    #[test]
    fn truncate_counts_characters_not_bytes() {
        // Five characters, ten bytes: it fits.
        assert_eq!(truncate_chars("ééééé", 5, "..."), None);
        assert_eq!(truncate_chars("ééééé", 9, "..."), None);
        assert_eq!(
            truncate_chars("héllo world", 8, "...").as_deref(),
            Some("héllo...")
        );
        // Each 'é' boundary around `length` and `keep`.
        assert_eq!(truncate_chars("abcé", 3, "").as_deref(), Some("abc"));
        assert_eq!(truncate_chars("abcé", 4, ""), None);
        assert_eq!(truncate_chars("éabc", 3, "").as_deref(), Some("éab"));
    }

    #[test]
    fn truncate_keeps_the_ascii_behaviour() {
        assert_eq!(
            truncate_chars("hello world", 8, "...").as_deref(),
            Some("hello...")
        );
        assert_eq!(truncate_chars("hello!", 5, "...").as_deref(), Some("he..."));
        assert_eq!(truncate_chars("hello", 5, "..."), None);
        assert_eq!(
            truncate_chars("hello world", 8, "~").as_deref(),
            Some("hello w~")
        );
        // The suffix itself must fit the limit.
        assert_eq!(
            truncate_chars("hello world", 2, "...").as_deref(),
            Some("..")
        );
        assert_eq!(
            truncate_chars("héllo wörld", 2, "...").as_deref(),
            Some("..")
        );
        assert_eq!(truncate_chars("abc", usize::MAX, "..."), None);
    }
}
