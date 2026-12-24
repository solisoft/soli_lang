//! Reading the object graph of a PDF nobody vouches for.
//!
//! A PDF is a graph of numbered objects, and nothing stops a file from naming
//! an object its own child or its own parent. A walk that trusts `/Kids` or
//! `/Parent` then never ends: it overflows the stack (which aborts the whole
//! process), spins, or fills memory. Streams are the other trap: a few
//! kilobytes can inflate to gigabytes.
//!
//! Every pass that opens a document it did not write goes through here:
//! [`load`] to parse it, [`walk_kids`] to go down, [`inherited`] and
//! [`page_resources`] to go up, [`decoded`] and [`page_content`] to read
//! streams.

use std::cell::RefCell;
use std::collections::HashSet;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use lopdf::{Dictionary, Document, LoadOptions, Object, ObjectId, Stream};

use crate::content::object_cost;
use crate::error::{PdfError, Result};

/// Levels followed in a tree. Real page, field and name trees stay in single
/// digits; the limit is what lopdf itself allows for a page tree.
const MAX_DEPTH: usize = 256;

/// Default for [`max_inflated_bytes`]: 256 MiB.
const DEFAULT_MAX_INFLATED_BYTES: usize = 256 * 1024 * 1024;

/// Bytes of [`max_inflated_bytes`] for each object the object streams may hold.
/// Real ones take 3 or 4 bytes to begin an object, and hold a few hundred
/// thousand for a manual of 800 pages; 4 million fit in the default, for about
/// a gigabyte at the worst.
const BYTES_PER_OBJECT: usize = 64;

const MAX_INFLATED_ENV: &str = "SOLI_PDF_MAX_INFLATED_BYTES";

/// What one document's embedded files may inflate to, together, or its object
/// streams, or a letterhead page's content: `SOLI_PDF_MAX_INFLATED_BYTES`, default 256 MiB.
pub(crate) fn max_inflated_bytes() -> usize {
    std::env::var(MAX_INFLATED_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|&bytes| bytes > 0)
        .unwrap_or(DEFAULT_MAX_INFLATED_BYTES)
}

/// The error for a stream that went over [`max_inflated_bytes`].
pub(crate) fn too_big(pass: &str, what: &str) -> PdfError {
    PdfError::Backend(format!(
        "{pass}: {what} inflate to more than {} bytes ({MAX_INFLATED_ENV})",
        max_inflated_bytes()
    ))
}

/// Room for the objects read from one file.
///
/// Written one after the other, they are no larger together than the file. A
/// few kilobytes make gigabytes when they overlap: a thousand headers in one
/// comment, all followed by the same array, or streams each inside the last.
struct Room {
    left: AtomicUsize,
    exceeded: AtomicBool,
}

thread_local! {
    /// The room of the file this thread reads. lopdf's filter is a plain
    /// function, and runs on several threads.
    static ROOM: RefCell<Option<Arc<Room>>> = const { RefCell::new(None) };
}

impl Room {
    fn new(file: usize) -> Arc<Self> {
        Arc::new(Room {
            // An object may be read twice, and an update repeats some.
            left: AtomicUsize::new(file.saturating_mul(4).saturating_add(64 * 1024)),
            exceeded: AtomicBool::new(false),
        })
    }

    /// Whether `object` still fits.
    fn take(&self, object: &Object) -> bool {
        let len = written_len(object);
        let fits = self
            .left
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(len)
            })
            .is_ok();
        if !fits {
            self.exceeded.store(true, Ordering::Relaxed);
        }
        fits
    }

    /// Run `read` where lopdf's filter finds this room.
    fn during<T: Send>(
        self: &Arc<Self>,
        threads: usize,
        read: impl FnOnce() -> Result<T> + Send,
    ) -> Result<T> {
        let room = self.clone();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .start_handler(move |_| ROOM.set(Some(room.clone())))
            .build();
        match pool {
            Ok(pool) => pool.install(read),
            // No threads there: lopdf reads on this one.
            Err(_) if cfg!(target_arch = "wasm32") => {
                ROOM.set(Some(self.clone()));
                let result = read();
                ROOM.set(None);
                result
            }
            Err(e) => Err(PdfError::Backend(format!("could not start a thread: {e}"))),
        }
    }
}

/// The fewest bytes `object` takes in a file.
fn written_len(object: &Object) -> usize {
    let dictionary = |dict: &Dictionary| -> usize {
        4 + dict
            .iter()
            .map(|(key, value)| 1 + key.len() + written_len(value))
            .sum::<usize>()
    };
    match object {
        Object::Array(items) => 2 + items.iter().map(written_len).sum::<usize>(),
        Object::Dictionary(dict) => dictionary(dict),
        Object::Stream(stream) => dictionary(&stream.dict) + stream.content.len(),
        Object::String(bytes, _) => 2 + bytes.len(),
        Object::Name(name) => 1 + name.len(),
        _ => 1,
    }
}

/// What lopdf copies out of an encrypted file before it decrypts anything: each
/// object from its header to the next `endobj`, wherever that is.
fn copied_len(pdf: &[u8]) -> u64 {
    let (mut copied, mut headers, mut starts) = (0u64, 0u64, 0u64);
    for at in 0..pdf.len().saturating_sub(2) {
        if &pdf[at..at + 3] != b"obj" {
            continue;
        }
        if pdf[..at].ends_with(b"end") {
            copied = copied.saturating_add((headers * at as u64).saturating_sub(starts));
            (headers, starts) = (0, 0);
        } else if is_header(&pdf[..at]) {
            headers += 1;
            starts += at as u64;
        }
    }
    copied
}

/// Whether `before` ends with the two numbers of an object's header.
fn is_header(before: &[u8]) -> bool {
    let before = before.trim_ascii_end();
    let digits = before.iter().rev().take_while(|b| b.is_ascii_digit());
    let rest = &before[..before.len() - digits.count()];
    rest.len() < before.len()
        && rest.last().is_some_and(u8::is_ascii_whitespace)
        && rest.trim_ascii_end().last().is_some_and(u8::is_ascii_digit)
}

/// Take what lopdf reads in an object stream, whose decoded bytes are
/// `content`, from what is left. Its index may name one object many times, and
/// lopdf reads it as many. `None` when too little is left.
fn take_members(
    stream: &Stream,
    content: &[u8],
    bytes_left: &mut usize,
    objects_left: &mut usize,
) -> Option<()> {
    let first = stream.dict.get(b"First").and_then(Object::as_i64).ok();
    let Some(first) = first.and_then(|first| usize::try_from(first).ok()) else {
        return Some(());
    };
    // Read as lopdf does; it reads nothing from an index that is not text.
    let index = content
        .get(..first)
        .and_then(|i| std::str::from_utf8(i).ok());
    let mut numbers = index
        .unwrap_or_default()
        .split(['\r', '\n'])
        .flat_map(|line| {
            line.split('%')
                .next()
                .unwrap_or_default()
                .split_whitespace()
        })
        .map(|number| u32::from_str(number).ok());
    while let (Some(id), Some(offset)) = (numbers.next(), numbers.next()) {
        *objects_left = objects_left.checked_sub(1)?;
        let (Some(_), Some(offset)) = (id, offset) else {
            continue;
        };
        let member = first
            .checked_add(offset as usize)
            .and_then(|start| content.get(start..))
            .unwrap_or_default();
        let (bytes, objects) = object_cost(member, *bytes_left, *objects_left)?;
        *bytes_left -= bytes;
        *objects_left -= objects;
    }
    Some(())
}

/// Parse `pdf`, refusing one whose object streams inflate past the limit or
/// whose objects overlap. `pass` names the caller in the error.
///
/// lopdf bounds each stream it inflates while it loads (the cross-reference
/// and the object streams), not all of them together, nor the objects it makes
/// of them. So a file that has object streams is first opened with them left
/// alone, measured, and only then loaded for real. An encrypted one is
/// decrypted before it is measured.
pub(crate) fn load(pdf: &[u8], pass: &str) -> Result<Document> {
    /// Drop an object there is no [`Room`] for, and hide an object stream from
    /// lopdf, which expands them by their `/Type`.
    fn set_aside(id: ObjectId, object: &mut Object) -> Option<(ObjectId, Object)> {
        if !ROOM.with_borrow(|room| room.as_ref().is_some_and(|room| room.take(object))) {
            return None;
        }
        if let Object::Stream(stream) = object {
            if stream.dict.has_type(b"ObjStm") {
                stream.dict.set("Type", Object::Name(SET_ASIDE.to_vec()));
            }
        }
        // The caller keeps `object` for a top-level one and this copy for the
        // content of an object stream, of which there is none here.
        Some((id, Object::Null))
    }
    const SET_ASIDE: &[u8] = b"SoliObjStm";

    let parse = |filter| {
        let options = LoadOptions {
            filter,
            max_decompressed_size: Some(max_inflated_bytes()),
            ..Default::default()
        };
        Document::load_mem_with_options(pdf, options).map_err(|e| match e {
            lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded { .. }) => {
                too_big(pass, "one of its streams")
            }
            e => PdfError::Backend(format!("{pass}: could not parse the PDF: {e}")),
        })
    };
    let overlap = || {
        PdfError::Backend(format!(
            "{pass}: the objects of the file overlap, and are larger together than it is"
        ))
    };
    let limit = max_inflated_bytes();
    if copied_len(pdf) > pdf.len().saturating_mul(4).max(limit) as u64 {
        return Err(overlap());
    }
    let room = Room::new(pdf.len());
    // A small file is read faster than threads start.
    let threads = match pdf.len() {
        0..=0x4_0000 => 1,
        _ => std::thread::available_parallelism().map_or(1, |n| n.get().min(4)),
    };
    let doc = room.during(threads, || parse(Some(set_aside)));
    if room.exceeded.load(Ordering::Relaxed) {
        return Err(overlap());
    }
    let doc = doc?;

    let mut budget = limit;
    let mut bytes_left = limit;
    let mut objects_left = limit / BYTES_PER_OBJECT;
    let mut any = false;
    for object in doc.objects.values() {
        let Object::Stream(stream) = object else {
            continue;
        };
        if !stream.dict.has_type(SET_ASIDE) {
            continue;
        }
        any = true;
        match decoded(stream, budget) {
            Ok(content) => {
                budget -= content.len();
                take_members(stream, &content, &mut bytes_left, &mut objects_left).ok_or_else(
                    || {
                        PdfError::Backend(format!(
                            "{pass}: its object streams hold more than {limit} bytes of objects, \
                             or {} objects ({MAX_INFLATED_ENV})",
                            limit / BYTES_PER_OBJECT
                        ))
                    },
                )?;
            }
            Err(Unreadable::TooBig) => return Err(too_big(pass, "its object streams")),
            // lopdf reads what it can of a damaged one; so be it.
            Err(Unreadable::Damaged) => {}
        }
    }
    if !any {
        return Ok(doc);
    }
    parse(None)
}

/// Why [`decoded`] gave nothing.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unreadable {
    /// More than the limit once inflated.
    TooBig,
    /// Corrupt, or packed with a filter lopdf does not read.
    Damaged,
}

/// A stream's content with its filters undone, `limit` bytes at most, and no
/// more than that in memory for any one filter.
///
/// lopdf counts, so what is measured here is what it inflates when it loads:
/// a list of the filters kept on this side missed their short names (`/Fl`)
/// and three of the others, and a stream packed with one went unmeasured.
pub(crate) fn decoded(stream: &Stream, limit: usize) -> std::result::Result<Vec<u8>, Unreadable> {
    stream
        .decompressed_content_with_limit(limit)
        .map_err(|e| match e {
            lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded { .. }) => {
                Unreadable::TooBig
            }
            _ => Unreadable::Damaged,
        })
}

fn as_dict<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Dictionary> {
    doc.dereference(object).ok()?.1.as_dict().ok()
}

/// Visit every dictionary of a tree linked by `/Kids`, parents before their
/// children and in document order, each numbered object once.
///
/// `visit` gets the object's id (`None` for one written inline) and its
/// dictionary. An entry that is not a dictionary is skipped.
pub(crate) fn walk_kids<'a>(
    doc: &'a Document,
    roots: &'a [Object],
    mut visit: impl FnMut(Option<ObjectId>, &'a Dictionary),
) {
    let mut seen = HashSet::new();
    let mut stack: Vec<(&Object, usize)> = roots.iter().rev().map(|o| (o, 0)).collect();
    while let Some((object, depth)) = stack.pop() {
        let Ok((id, target)) = doc.dereference(object) else {
            continue;
        };
        if id.is_some_and(|id| !seen.insert(id)) {
            continue;
        }
        let Ok(node) = target.as_dict() else {
            continue;
        };
        visit(id, node);
        if depth < MAX_DEPTH {
            if let Ok(kids) = node.get(b"Kids").and_then(Object::as_array) {
                stack.extend(kids.iter().rev().map(|kid| (kid, depth + 1)));
            }
        }
    }
}

/// `node`'s value for `key`, or the nearest ancestor's up the `/Parent` chain.
pub(crate) fn inherited<'a>(
    doc: &'a Document,
    node: &'a Dictionary,
    key: &[u8],
) -> Option<&'a Object> {
    let mut node = node;
    // A chain that loops ends here with the ones that are merely too long.
    for _ in 0..=MAX_DEPTH {
        if let Ok(value) = node.get(key) {
            return Some(value);
        }
        node = as_dict(doc, node.get(b"Parent").ok()?)?;
    }
    None
}

/// The resource dictionaries a page sees, nearest first: its own when written
/// inline, then every one that it or an ancestor refers to.
pub(crate) fn page_resources(doc: &Document, page_id: ObjectId) -> Vec<&Dictionary> {
    let mut out = Vec::new();
    let mut node = doc.get_dictionary(page_id).ok();
    if let Some(Ok(own)) = node.map(|page| page.get(b"Resources").and_then(Object::as_dict)) {
        out.push(own);
    }
    // As in `inherited`. lopdf's own walk recurses once per ancestor.
    for _ in 0..=MAX_DEPTH {
        let Some(current) = node else { break };
        if let Ok(id) = current.get(b"Resources").and_then(Object::as_reference) {
            out.extend(doc.get_dictionary(id));
        }
        node = current.get(b"Parent").ok().and_then(|p| as_dict(doc, p));
    }
    out
}

/// A page's content streams, one after the other, taken off `budget`. One that
/// cannot be decoded is given as stored. The only error is
/// [`Unreadable::TooBig`]: more content than `budget`.
pub(crate) fn page_content(
    doc: &Document,
    page_id: ObjectId,
    budget: &mut usize,
) -> std::result::Result<Vec<u8>, Unreadable> {
    let mut content = Vec::new();
    for id in doc.get_page_contents(page_id) {
        let Ok(stream) = doc.get_object(id).and_then(Object::as_stream) else {
            continue;
        };
        let start = content.len();
        match decoded(stream, *budget) {
            Ok(bytes) => content.extend(bytes),
            Err(Unreadable::Damaged) if stream.content.len() <= *budget => {
                content.extend_from_slice(&stream.content)
            }
            Err(_) => return Err(Unreadable::TooBig),
        }
        *budget -= content.len() - start;
        content.push(b'\n');
    }
    Ok(content)
}

/// Cut the `/Parent` chains above `pages` that loop, by dropping the link that
/// closes the loop. lopdf's `delete_pages` follows them to the end.
pub(crate) fn cut_parent_loops(doc: &mut Document, pages: &[ObjectId]) {
    let parent_of = |doc: &Document, id: ObjectId| {
        doc.get_dictionary(id)
            .and_then(|d| d.get(b"Parent"))
            .and_then(Object::as_reference)
            .ok()
    };
    // Nodes whose chain is known to end.
    let mut sound: HashSet<ObjectId> = HashSet::new();
    for &page in pages {
        let mut path = HashSet::from([page]);
        let mut at = page;
        while let Some(parent) = parent_of(doc, at) {
            if sound.contains(&parent) {
                break;
            }
            if !path.insert(parent) {
                if let Ok(node) = doc.get_dictionary_mut(at) {
                    node.remove(b"Parent");
                }
                break;
            }
            at = parent;
        }
        sound.extend(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;
    use std::io::Write;

    fn deflated(plain: &[u8]) -> std::io::Result<Vec<u8>> {
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(plain)?;
        encoder.finish()
    }

    #[test]
    fn a_stream_is_decoded_up_to_the_limit() -> std::io::Result<()> {
        let plain = vec![7u8; 10_000];
        let flate = Stream::new(dictionary! { "Filter" => "FlateDecode" }, deflated(&plain)?);
        assert_eq!(decoded(&flate, 10_000), Ok(plain.clone()));
        assert_eq!(decoded(&flate, 9_999), Err(Unreadable::TooBig));

        // Two layers: the inner one is what grows.
        let twice = Stream::new(
            dictionary! { "Filter" => vec!["FlateDecode".into(), "FlateDecode".into()] },
            deflated(&deflated(&plain)?)?,
        );
        assert_eq!(decoded(&twice, 10_000), Ok(plain.clone()));
        assert_eq!(decoded(&twice, 9_999), Err(Unreadable::TooBig));

        let lzw = weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
            .encode(&plain)
            .map_err(std::io::Error::other)?;
        let lzw = Stream::new(dictionary! { "Filter" => "LZWDecode" }, lzw);
        assert_eq!(decoded(&lzw, 10_000), Ok(plain.clone()));
        assert_eq!(decoded(&lzw, 9_999), Err(Unreadable::TooBig));

        let a85 = Stream::new(
            dictionary! { "Filter" => "ASCII85Decode" },
            b"zzzz~>".to_vec(),
        );
        assert_eq!(decoded(&a85, 100), Ok(vec![0; 16]));
        assert_eq!(decoded(&a85, 15), Err(Unreadable::TooBig));

        // The short names, and the filters an object stream rarely uses.
        for (filter, packed, plain) in [
            ("Fl", deflated(&plain)?, plain.clone()),
            ("A85", b"zzzz~>".to_vec(), vec![0; 16]),
            ("AHx", b"414243>".to_vec(), b"ABC".to_vec()),
            ("ASCIIHexDecode", b"414243>".to_vec(), b"ABC".to_vec()),
            ("RL", vec![129, 9, 128], vec![9; 128]),
            ("RunLengthDecode", vec![129, 9, 128], vec![9; 128]),
        ] {
            let stream = Stream::new(dictionary! { "Filter" => filter }, packed);
            let size = plain.len();
            assert_eq!(decoded(&stream, size), Ok(plain), "{filter}");
            assert_eq!(
                decoded(&stream, size - 1),
                Err(Unreadable::TooBig),
                "{filter}"
            );
        }

        let stored = Stream::new(Dictionary::new(), plain.clone());
        assert_eq!(decoded(&stored, 10_000), Ok(plain));
        assert_eq!(decoded(&stored, 9_999), Err(Unreadable::TooBig));
        Ok(())
    }

    #[test]
    fn a_predictor_row_larger_than_the_data_is_refused() -> std::io::Result<()> {
        let with_columns = |columns: i64, plain: &[u8]| -> std::io::Result<Stream> {
            Ok(Stream::new(
                dictionary! {
                    "Filter" => "FlateDecode",
                    "DecodeParms" => dictionary! { "Predictor" => 12, "Columns" => columns },
                },
                deflated(plain)?,
            ))
        };
        // One row of three, filter type 0.
        let good = with_columns(3, &[0, 1, 2, 3])?;
        assert_eq!(decoded(&good, 100), Ok(vec![1, 2, 3]));
        for (columns, why) in [
            (4, Unreadable::Damaged),
            (100_000_000_000, Unreadable::TooBig),
            (i64::MAX, Unreadable::Damaged),
        ] {
            let bad = with_columns(columns, &[0, 1, 2, 3])?;
            assert_eq!(decoded(&bad, 100), Err(why), "{columns}");
        }
        Ok(())
    }

    #[test]
    fn a_copy_goes_from_a_header_to_the_next_endobj() {
        assert_eq!(copied_len(b"1 0 obj 2 endobj 3 0 obj 4 endobj"), 18);
        // Two headers share the second one; words and an unfinished object do not count.
        assert_eq!(copied_len(b"1 0 obj 2 0 obj endobj"), 15 + 7);
        assert_eq!(copied_len(b"an object, 3 objects, endobj 1 0 obj"), 0);
    }

    #[test]
    fn a_document_with_object_streams_still_loads_whole() -> std::io::Result<()> {
        let mut doc = Document::with_version("1.5");
        let pages = doc.add_object(dictionary! {
            "Type" => "Pages", "Kids" => Vec::<Object>::new(), "Count" => 0,
        });
        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => Object::Reference(pages), "Marker" => 42,
        });
        doc.trailer.set("Root", Object::Reference(catalog));
        let mut out = Vec::new();
        doc.save_modern(&mut out)?;
        assert!(
            out.windows(6).any(|w| w == b"ObjStm"),
            "the fixture has an object stream"
        );
        let marker = load(&out, "test").ok().and_then(|doc| {
            let marker = doc.catalog().ok()?.get(b"Marker").ok()?;
            marker.as_i64().ok()
        });
        assert_eq!(marker, Some(42));
        Ok(())
    }

    #[test]
    fn walking_visits_a_cyclic_tree_once_in_order() {
        let mut doc = Document::with_version("1.5");
        let (a, b, c) = (
            doc.new_object_id(),
            doc.new_object_id(),
            doc.new_object_id(),
        );
        doc.set_object(
            a,
            dictionary! { "Kids" => vec![Object::Reference(b), Object::Reference(c)] },
        );
        doc.set_object(b, dictionary! { "Kids" => vec![Object::Reference(a)] });
        doc.set_object(c, dictionary! { "Kids" => vec![Object::Reference(c)] });
        let roots = [Object::Reference(a)];
        let mut order = Vec::new();
        walk_kids(&doc, &roots, |id, _| order.extend(id));
        assert_eq!(order, [a, b, c]);
    }

    #[test]
    fn parent_loops_are_cut_and_sound_chains_kept() {
        let mut doc = Document::with_version("1.5");
        let (root, page, looping, stray) = (
            doc.new_object_id(),
            doc.new_object_id(),
            doc.new_object_id(),
            doc.new_object_id(),
        );
        doc.set_object(root, dictionary! { "Marker" => 1 });
        doc.set_object(page, dictionary! { "Parent" => Object::Reference(root) });
        doc.set_object(
            looping,
            dictionary! { "Parent" => Object::Reference(looping) },
        );
        doc.set_object(
            stray,
            dictionary! { "Parent" => Object::Reference(looping) },
        );

        let marker = |doc: &Document, id| {
            let node = doc.get_dictionary(id).ok()?;
            inherited(doc, node, b"Marker")?.as_i64().ok()
        };
        assert_eq!(marker(&doc, page), Some(1));
        assert_eq!(marker(&doc, stray), None);

        cut_parent_loops(&mut doc, &[page, stray]);
        let has_parent = |id| {
            doc.get_dictionary(id)
                .is_ok_and(|d| d.get(b"Parent").is_ok())
        };
        assert!(has_parent(page) && has_parent(stray));
        assert!(!has_parent(looping));
    }
}
