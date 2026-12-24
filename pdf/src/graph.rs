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

use std::collections::HashSet;

use lopdf::{Dictionary, Document, LoadOptions, Object, ObjectId, Stream};

use crate::error::{PdfError, Result};

/// Levels followed in a tree. Real page, field and name trees stay in single
/// digits; the limit is what lopdf itself allows for a page tree.
const MAX_DEPTH: usize = 256;

/// Default for [`max_inflated_bytes`]: 256 MiB.
const DEFAULT_MAX_INFLATED_BYTES: usize = 256 * 1024 * 1024;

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

/// Parse `pdf`, refusing one whose object streams inflate past the limit.
/// `pass` names the caller in the error.
///
/// lopdf bounds each stream it inflates while it loads (the cross-reference
/// and the object streams), not all of them together. So a file that has object
/// streams is first opened with them left alone, measured, and only then
/// loaded for real. An encrypted one is decrypted before it is measured.
pub(crate) fn load(pdf: &[u8], pass: &str) -> Result<Document> {
    /// Hide an object stream from lopdf, which expands them by their `/Type`.
    fn set_aside(id: ObjectId, object: &mut Object) -> Option<(ObjectId, Object)> {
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
    let doc = parse(Some(set_aside))?;

    let mut budget = max_inflated_bytes();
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
            Ok(bytes) => budget -= bytes.len(),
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
