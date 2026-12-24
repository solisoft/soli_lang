//! The drawing operations of a content stream, a bounded number of objects in
//! memory at a time.
//!
//! lopdf reads one operation at a time (`Content::decode_iter`), but an
//! operation is as long as its author made it: `[()()()…] TJ` packs thirty
//! million objects, gigabytes once read, in a PDF of 60 KB. The stream is
//! handed to lopdf in pieces cut between two operations.
//!
//! [`object_cost`] measures an object of an object stream the same way.
//!
//! What bounds the memory is [`starts_object`], which looks at bytes and not at
//! the grammar: a stream written to mislead [`Scanner`] is cut in the wrong
//! place, never in a piece too large.

use lopdf::content::{Content, ContentOperations, Operation};

/// Objects one piece may hold, about 130 bytes each. A page under this, nearly
/// all of them, is one piece.
const MAX_OBJECTS: usize = 1_000_000;

/// One operation holds more than [`MAX_OBJECTS`] operands.
#[derive(Debug, PartialEq)]
pub(crate) struct TooManyOperands;

pub(crate) struct Operations<'a> {
    piece: Option<ContentOperations<'a>>,
    rest: &'a [u8],
    max_objects: usize,
}

impl<'a> Operations<'a> {
    pub(crate) fn new(content: &'a [u8]) -> Self {
        Self::in_pieces_of(content, MAX_OBJECTS)
    }

    fn in_pieces_of(content: &'a [u8], max_objects: usize) -> Self {
        Operations {
            piece: None,
            rest: content,
            max_objects,
        }
    }
}

impl Iterator for Operations<'_> {
    type Item = Result<Operation, TooManyOperands>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            // Content lopdf cannot read ends its piece.
            if let Some(Ok(operation)) = self.piece.as_mut().and_then(Iterator::next) {
                return Some(Ok(operation));
            }
            self.piece = None;
            if self.rest.is_empty() {
                return None;
            }
            let Some(len) = piece_len(self.rest, self.max_objects) else {
                self.rest = &[];
                return Some(Err(TooManyOperands));
            };
            let (piece, rest) = self.rest.split_at(len);
            self.piece = Some(Content::decode_iter(piece));
            self.rest = rest;
        }
    }
}

/// How much of `content`, whole operations, holds `max_objects` at most: all of
/// it, most often. `None` when its first operation holds more.
fn piece_len(content: &[u8], max_objects: usize) -> Option<usize> {
    let mut scanner = Scanner {
        rest: content,
        nesting: 0,
        images: true,
    };
    let mut objects = 0;
    let mut previous = b' ';
    let mut end = 0;
    while let Some((token, ends_operation)) = scanner.token() {
        for &byte in token {
            objects += usize::from(starts_object(previous, byte));
            previous = byte;
        }
        if objects > max_objects {
            return (end > 0).then_some(end);
        }
        if ends_operation {
            end = content.len() - scanner.rest.len();
        }
    }
    Some(content.len())
}

/// What lopdf reads for the object at the start of `content`: its bytes, and the
/// objects they hold at most. `None` past `max_bytes` or `max_objects`.
pub(crate) fn object_cost(
    content: &[u8],
    max_bytes: usize,
    max_objects: usize,
) -> Option<(usize, usize)> {
    let mut scanner = Scanner {
        rest: content,
        nesting: 0,
        images: false,
    };
    let (mut bytes, mut objects, mut previous) = (0, 0, b' ');
    while let Some((token, _)) = scanner.token() {
        bytes += token.len();
        for &byte in token {
            objects += usize::from(starts_object(previous, byte));
            previous = byte;
        }
        if bytes > max_bytes || objects > max_objects {
            return None;
        }
        if scanner.nesting == 0 && !is_space(token[0]) && token[0] != b'%' {
            break;
        }
    }
    Some((bytes, objects))
}

/// Whether an object can start at `byte`: a delimiter, a number, or the first
/// letter of `null`, `true` and `false`. Never too few, wherever `byte` is.
fn starts_object(previous: u8, byte: u8) -> bool {
    match byte {
        b'(' | b'<' | b'[' | b'/' | b'+' | b'-' | b'.' | b'n' | b't' | b'f' => true,
        b'0'..=b'9' => !previous.is_ascii_digit(),
        _ => false,
    }
}

/// Finds where operations end.
struct Scanner<'a> {
    rest: &'a [u8],
    /// Arrays and dictionaries open here.
    nesting: usize,
    /// Whether another inline image may follow. Once one has no end, looking
    /// for the next one's would read the rest of the stream for each `BI`.
    images: bool,
}

impl<'a> Scanner<'a> {
    /// The next token, and whether it ends an operation.
    fn token(&mut self) -> Option<(&'a [u8], bool)> {
        let content = self.rest;
        let first = *content.first()?;
        let mut ends_operation = false;
        let len = match first {
            b'(' => literal_len(content),
            b'<' if content.get(1) == Some(&b'<') => {
                self.nesting += 1;
                2
            }
            b'>' if content.get(1) == Some(&b'>') => {
                self.nesting = self.nesting.saturating_sub(1);
                2
            }
            b'<' => through(content, |b| b == b'>'),
            b'[' => {
                self.nesting += 1;
                1
            }
            b']' => {
                self.nesting = self.nesting.saturating_sub(1);
                1
            }
            b'%' => through(content, |b| matches!(b, b'\n' | b'\r')),
            b'/' => {
                1 + while_true(&content[1..], |b| {
                    !is_space(b) && !b"()<>[]{}/%".contains(&b)
                })
            }
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                while_true(content, |b| b.is_ascii_digit() || b"+-.".contains(&b))
            }
            _ if is_operator(first) => {
                let len = while_true(content, |b| b.is_ascii_digit() || is_operator(b));
                let word = &content[..len];
                ends_operation = self.nesting == 0 && !matches!(word, b"null" | b"true" | b"false");
                match word == b"BI" && ends_operation && self.images {
                    true => len + self.image_len(&content[len..]),
                    false => len,
                }
            }
            _ => 1,
        };
        let (token, rest) = content.split_at(len);
        self.rest = rest;
        Some((token, ends_operation))
    }

    /// Through the `EI` of the inline image whose `BI` was just read. Its data
    /// is any bytes at all.
    fn image_len(&mut self, content: &[u8]) -> usize {
        let word = |from: usize, word: &[u8; 2]| {
            (from..content.len().saturating_sub(1)).find(|&i| {
                &content[i..i + 2] == word
                    && (i == 0 || is_space(content[i - 1]))
                    && content.get(i + 2).is_none_or(|&b| is_space(b))
            })
        };
        let end = word(0, b"ID").and_then(|data| word(data + 2, b"EI"));
        self.images = end.is_some();
        end.map_or(0, |end| end + 2)
    }
}

/// The length of the `(…)` that starts `content`, all of it when unclosed.
fn literal_len(content: &[u8]) -> usize {
    let mut depth = 0usize;
    let mut escaped = false;
    through(content, |b| {
        match b {
            _ if escaped => {
                escaped = false;
                return false;
            }
            b'\\' => escaped = true,
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        depth == 0
    })
}

fn through(content: &[u8], mut last: impl FnMut(u8) -> bool) -> usize {
    content
        .iter()
        .position(|&b| last(b))
        .map_or(content.len(), |i| i + 1)
}

fn while_true(content: &[u8], kept: impl Fn(u8) -> bool) -> usize {
    content
        .iter()
        .position(|&b| !kept(b))
        .unwrap_or(content.len())
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\0' | b'\x0C')
}

fn is_operator(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || b"*'\"".contains(&byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Done = Result<(), Box<dyn std::error::Error>>;

    /// What a page may hold that an operator could be mistaken for.
    const PAGE: &[u8] = b"% a comment (with BT\nq 1 0 0 1 72 -72.5 cm BT /F1 12 Tf\n\
        [(A\\)B) -120 (n(est)ed ET) <4142>] TJ (Tj) Tj T* (a) ' 1 2 (b) \" ET Q\n\
        /P <</MCID 0 /Alt (EMC) /K [true null]>> BDC 0 0 m 10 10 l S f* EMC\n\
        BI /W 4 /H 1 /BPC 8 /CS /G ID (( [ EI 500 0 d0 1 0 0 rg (last) Tj";

    fn read(content: &[u8], max_objects: usize) -> Result<Vec<String>, TooManyOperands> {
        Operations::in_pieces_of(content, max_objects)
            .map(|operation| operation.map(|o| format!("{o:?}")))
            .collect()
    }

    #[test]
    fn pieces_hold_the_operations_of_the_whole() -> Done {
        let whole: Vec<String> = Content::decode(PAGE)?
            .operations
            .iter()
            .map(|o| format!("{o:?}"))
            .collect();
        assert_eq!(whole.len(), 21, "{whole:#?}");
        // Twenty-one: what the longest operation counts for, letters included.
        for max_objects in [21, 22, 25, 30, 50, 100, MAX_OBJECTS] {
            assert_eq!(read(PAGE, max_objects), Ok(whole.clone()), "{max_objects}");
        }
        Ok(())
    }

    #[test]
    fn a_piece_never_holds_more_than_it_may() {
        for content in [
            PAGE.repeat(20),
            b"1 0 0 rg ".repeat(500),
            b"+1".repeat(500),
            b"nulltrue".repeat(500),
            b"BI ID ( EI 1 1 1 ".repeat(100),
            b"BI ( [ << < % /".repeat(100),
        ] {
            let mut rest = content.as_slice();
            while let Some(len) = piece_len(rest, 40).filter(|len| *len > 0) {
                let read = Content::decode_iter(&rest[..len]).flatten();
                assert!(read.map(|o| o.operands.len()).sum::<usize>() <= 40);
                rest = &rest[len..];
            }
        }
    }

    #[test]
    fn an_object_costs_what_is_read_of_it() {
        for (content, cost) in [
            (&b"[1 2 3] 4 5"[..], (7, 4)),
            (b" % (\n <</A (b) /B (c)>> /D", (23, 7)),
            (b"(a\\) b) (c)", (7, 1)),
            (b"/Name /Other", (5, 1)),
            (b"[[1 2", (5, 4)),
        ] {
            assert_eq!(object_cost(content, 100, 100), Some(cost), "{content:?}");
        }
        assert_eq!(object_cost(b"[1 2 3]", 6, 100), None);
        assert_eq!(object_cost(b"[1 2 3]", 100, 3), None);
    }

    #[test]
    fn an_operation_with_too_many_operands_is_refused() {
        let mut content = b"q ".to_vec();
        content.extend(b"1 ".repeat(41));
        content.extend(b"n Q");
        assert_eq!(read(&content, 40), Err(TooManyOperands));
        let mut operations = Operations::in_pieces_of(&content, 40);
        assert!(matches!(operations.next(), Some(Ok(q)) if q.operator == "q"));
        assert!(matches!(operations.next(), Some(Err(TooManyOperands))));
        assert!(operations.next().is_none());
    }
}
