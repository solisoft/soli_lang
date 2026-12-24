//! PDFs built to hurt whoever opens them: object graphs that loop, streams
//! that inflate without end. Each used to abort the process, spin forever or
//! fill memory in one of the passes that read an existing document.

use std::io::Write;

use soli_pdf::{PdfError, Result, SignMeta, StampOptions};

const PAGE: &str = "<</Type/Page/Parent 2 0 R/MediaBox[0 0 100 100]>>";
const PAGES: &str = "<</Type/Pages/Kids[3 0 R]/Count 1>>";

/// A PDF whose objects are `bodies`, numbered from 1; the first is the catalog.
fn pdf<B: AsRef<[u8]>>(bodies: &[B]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in bodies.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n", i + 1).bytes());
        out.extend(body.as_ref());
        out.extend(b"\nendobj\n");
    }
    let xref = out.len();
    let size = bodies.len() + 1;
    out.extend(format!("xref\n0 {size}\n0000000000 65535 f \n").bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    out.extend(
        format!("trailer\n<</Size {size}/Root 1 0 R/ID[<00><00>]>>\nstartxref\n{xref}\n%%EOF\n")
            .bytes(),
    );
    out
}

/// A stream object of `megabytes` of zeros, deflated, with `dict` entries.
fn bomb(dict: &str, megabytes: usize) -> std::io::Result<Vec<u8>> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    let block = vec![0u8; 1024 * 1024];
    for _ in 0..megabytes {
        encoder.write_all(&block)?;
    }
    let packed = encoder.finish()?;
    let mut body = format!(
        "<<{dict}/Filter/FlateDecode/Length {}>>stream\n",
        packed.len()
    )
    .into_bytes();
    body.extend(packed);
    body.extend(b"\nendstream");
    Ok(body)
}

fn message<T>(result: Result<T>) -> String {
    match result {
        Ok(_) => String::from("no error"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_cyclic_name_tree_ends() -> Result<()> {
    let catalog = "<</Type/Catalog/Pages 2 0 R/Names<</EmbeddedFiles 4 0 R>>>>";
    let itself = pdf(&[catalog, PAGES, PAGE, "<</Kids[4 0 R 4 0 R]>>"]);
    assert!(soli_pdf::extract_attachments(&itself)?.is_empty());
    assert!(soli_pdf::extract_facturx(&itself)?.is_none());

    // Through another node, with a file on the way that is still found once.
    let pair = pdf(&[
        catalog,
        PAGES,
        PAGE,
        "<</Kids[5 0 R]>>",
        "<</Kids[4 0 R 5 0 R]/Names[(a.txt) 6 0 R]>>",
        "<</F(a.txt)/EF<</F 7 0 R>>>>",
        "<</Length 5>>stream\nhello\nendstream",
    ]);
    let files = soli_pdf::extract_attachments(&pair)?;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].bytes, b"hello");
    Ok(())
}

#[test]
fn a_deep_name_tree_does_not_overflow_the_stack() -> Result<()> {
    let mut bodies = vec![
        "<</Type/Catalog/Pages 2 0 R/Names<</EmbeddedFiles 4 0 R>>>>".to_string(),
        PAGES.to_string(),
        PAGE.to_string(),
    ];
    for id in 4..50_000 {
        bodies.push(format!("<</Kids[{} 0 R]>>", id + 1));
    }
    bodies.push("<</Names[]>>".to_string());
    assert!(soli_pdf::extract_attachments(&pdf(&bodies))?.is_empty());
    Ok(())
}

#[test]
fn page_parent_cycles_end() -> Result<()> {
    // The page has no /MediaBox, so it is looked for up the chain.
    let looping = pdf(&[
        "<</Type/Catalog/Pages 2 0 R>>",
        "<</Type/Pages/Kids[3 0 R 4 0 R]/Count 2/Parent 2 0 R>>",
        "<</Type/Page/Parent 2 0 R>>",
        "<</Type/Page/Parent 4 0 R>>",
    ]);
    let merged = soli_pdf::merge(&[looping.clone(), looping.clone()])?;
    assert_eq!(soli_pdf::extract_text(&merged, None)?.len(), 4);
    for keep in [1, 2] {
        let one = soli_pdf::select_pages(&looping, &[keep])?;
        assert_eq!(soli_pdf::extract_text(&one, None)?.len(), 1);
    }
    let options = StampOptions {
        text: "DRAFT".into(),
        ..Default::default()
    };
    let stamped = soli_pdf::stamp(&looping, &options)?;
    assert_eq!(soli_pdf::extract_text(&stamped, None)?.len(), 2);
    Ok(())
}

#[test]
fn a_page_still_inherits_its_size_when_merged() -> Result<()> {
    let inherits = pdf(&[
        "<</Type/Catalog/Pages 2 0 R>>",
        "<</Type/Pages/Kids[3 0 R]/Count 1/MediaBox[0 0 321 123]>>",
        "<</Type/Pages/Kids[4 0 R]/Count 1/Parent 2 0 R>>",
        "<</Type/Page/Parent 3 0 R>>",
    ]);
    let merged = soli_pdf::merge(&[inherits])?;
    let doc = lopdf::Document::load_mem(&merged)?;
    let page = doc
        .page_iter()
        .next()
        .ok_or(lopdf::Error::PageNumberNotFound(1))?;
    let size = doc.get_dictionary(page)?.get(b"MediaBox")?.as_array()?;
    assert_eq!(size[2].as_i64()?, 321);
    Ok(())
}

#[test]
fn form_field_cycles_end() -> Result<()> {
    let catalog = "<</Type/Catalog/Pages 2 0 R/AcroForm<</Fields[4 0 R]>>>>";
    let values = [("a".to_string(), "x".to_string())];
    for field in [
        // No /FT, so its type is looked for up the chain.
        "<</T(a)/Parent 4 0 R>>",
        "<</T(a)/Kids[4 0 R 4 0 R]>>",
    ] {
        let form = pdf(&[catalog, PAGES, PAGE, field]);
        for flatten in [false, true] {
            soli_pdf::fill_form(&form, &values, flatten)?;
        }
        soli_pdf::prepare_signature(&form, &SignMeta::default(), 4096)?;
        assert!(soli_pdf::extract_signatures(&form)?.is_empty());
    }
    Ok(())
}

#[test]
fn a_field_still_inherits_its_type() -> Result<()> {
    let form = pdf(&[
        "<</Type/Catalog/Pages 2 0 R/AcroForm<</Fields[4 0 R]>>>>",
        PAGES,
        PAGE,
        "<</T(group)/FT/Tx/Kids[5 0 R]>>",
        "<</T(a)/Parent 4 0 R/Rect[0 0 50 20]>>",
    ]);
    let filled = soli_pdf::fill_form(&form, &[("a".to_string(), "seen".to_string())], false)?;
    let doc = lopdf::Document::load_mem(&filled)?;
    let filled = doc.objects.values().any(|object| {
        object
            .as_dict()
            .and_then(|d| d.get(b"V"))
            .and_then(|v| v.as_str())
            .is_ok_and(|v| v == b"seen")
    });
    assert!(filled, "the child of a /Tx field is filled");
    Ok(())
}

#[test]
fn an_embedded_file_that_inflates_past_the_limit_is_refused() -> Result<()> {
    // 300 MB of zeros in some 300 KB, over the default 256 MiB.
    let doc = pdf(&[
        b"<</Type/Catalog/Pages 2 0 R/Names<</EmbeddedFiles<</Names[(a) 4 0 R]>>>>>>".to_vec(),
        PAGES.as_bytes().to_vec(),
        PAGE.as_bytes().to_vec(),
        b"<</F(a)/EF<</F 5 0 R>>>>".to_vec(),
        bomb("/Type/EmbeddedFile", 300)?,
    ]);
    let error = message(soli_pdf::extract_attachments(&doc));
    assert!(error.contains("SOLI_PDF_MAX_INFLATED_BYTES"), "{error}");
    Ok(())
}

#[test]
fn many_names_for_one_large_file_count_every_time() -> Result<()> {
    let mut names = String::new();
    let mut bodies = vec![Vec::new(), PAGES.into(), PAGE.into(), bomb("", 40)?];
    for id in 5..15 {
        names.push_str(&format!("(f{id}) {id} 0 R "));
        bodies.push(format!("<</F(f{id})/EF<</F 4 0 R>>>>").into_bytes());
    }
    bodies[0] = format!("<</Type/Catalog/Pages 2 0 R/Names<</EmbeddedFiles<</Names[{names}]>>>>>>")
        .into_bytes();
    let error = message(soli_pdf::extract_attachments(&pdf(&bodies)));
    assert!(error.contains("SOLI_PDF_MAX_INFLATED_BYTES"), "{error}");
    Ok(())
}

#[test]
fn page_content_that_inflates_without_end_is_refused() -> Result<()> {
    let doc = pdf(&[
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        PAGES.as_bytes().to_vec(),
        b"<</Type/Page/Parent 2 0 R/Contents 4 0 R>>".to_vec(),
        bomb("", 100)?,
    ]);
    let error = message(soli_pdf::extract_text(&doc, None));
    assert!(error.contains("page 1 has more than 64 MB"), "{error}");
    Ok(())
}

#[test]
fn a_letterhead_with_a_long_reference_chain_is_imported() -> Result<()> {
    let mut bodies = vec![
        "<</Type/Catalog/Pages 2 0 R>>".to_string(),
        PAGES.to_string(),
        "<</Type/Page/Parent 2 0 R/MediaBox[0 0 100 100]/Resources<</X 4 0 R>>>>".to_string(),
    ];
    for id in 4..50_000 {
        bodies.push(format!("<</Next {} 0 R>>", id + 1));
    }
    bodies.push("<</Next 4 0 R/Marker/LastOfTheChain>>".to_string());
    let page = pdf(&["<</Type/Catalog/Pages 2 0 R>>", PAGES, PAGE]);
    let out = soli_pdf::stationery::apply_stationery(&page, &pdf(&bodies))?;
    let end = b"LastOfTheChain";
    if !out.windows(end.len()).any(|w| w == end) {
        return Err(PdfError::Backend("the chain was not copied whole".into()));
    }
    Ok(())
}

/// lopdf inflates object streams while it loads a file, before any pass runs.
#[test]
fn object_streams_that_inflate_past_the_limit_together_are_refused() -> Result<()> {
    let with_streams = |count: usize| -> std::io::Result<Vec<u8>> {
        let mut bodies = vec![
            b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
            PAGES.as_bytes().to_vec(),
            PAGE.as_bytes().to_vec(),
        ];
        for _ in 0..count {
            bodies.push(bomb("/Type/ObjStm/N 0/First 0", 150)?);
        }
        Ok(pdf(&bodies))
    };
    assert_eq!(soli_pdf::extract_text(&with_streams(1)?, None)?.len(), 1);
    let error = message(soli_pdf::extract_text(&with_streams(2)?, None));
    assert!(error.contains("SOLI_PDF_MAX_INFLATED_BYTES"), "{error}");

    // Under the filter's short name, which lopdf reads as well, the streams
    // were not counted.
    let mut short = with_streams(2)?;
    let long_name = b"/FlateDecode";
    while let Some(at) = short.windows(long_name.len()).position(|w| w == long_name) {
        // Same length: the offsets of the cross-reference table hold.
        short[at..at + long_name.len()].copy_from_slice(b"/Fl         ");
    }
    let error = message(soli_pdf::extract_text(&short, None));
    assert!(error.contains("SOLI_PDF_MAX_INFLATED_BYTES"), "{error}");
    Ok(())
}

/// `body` as object 4, and the file's only cross-reference section.
fn with_xref_stream(body: &[u8]) -> Vec<u8> {
    let mut out = pdf(&["<</Type/Catalog/Pages 2 0 R>>", PAGES, PAGE]);
    let table = out.windows(5).position(|w| w == b"xref\n");
    out.truncate(table.unwrap_or(out.len()));
    let start = out.len();
    out.extend(b"4 0 obj\n");
    out.extend(body);
    out.extend(format!("\nendobj\nstartxref\n{start}\n%%EOF\n").bytes());
    out
}

/// lopdf reads the file without its cross-reference stream then, by looking
/// for the objects: what matters is that the stream was not inflated.
#[test]
fn a_cross_reference_stream_that_inflates_without_end_is_left_alone() -> Result<()> {
    let doc = with_xref_stream(&bomb("/Type/XRef/Size 5/W[1 2 1]/Root 1 0 R", 2_000)?);
    // Read by looking for its objects, or refused: either will do.
    if let Ok(pages) = soli_pdf::extract_text(&doc, None) {
        assert_eq!(pages.len(), 1);
    }
    // The other tests of this process, side by side, stay well under this.
    if let Some(peak) = peak_memory_mb() {
        assert!(peak < 1_900, "{peak} MB");
    }
    Ok(())
}

/// The most memory this process ever used, where the system says.
fn peak_memory_mb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

/// Each field of an entry was read into a buffer as wide as `/W` said, and an
/// allocation that fails ends the process.
#[test]
fn a_cross_reference_stream_with_endless_columns_is_not_believed() -> Result<()> {
    for width in ["4000000000000", "9223372036854775807"] {
        let dict = format!("/Type/XRef/Size 5/W[1 {width} 1]/Root 1 0 R");
        let doc = with_xref_stream(&bomb(&dict, 1)?);
        // Read by looking for its objects, or refused: either will do.
        if let Ok(pages) = soli_pdf::extract_text(&doc, None) {
            assert_eq!(pages.len(), 1);
        }
    }
    Ok(())
}

/// An encrypted file's object streams can be measured only once decrypted.
#[test]
fn the_object_streams_of_an_encrypted_file_count_together_too() -> Result<()> {
    let encrypted = |count: usize| -> Result<Vec<u8>> {
        let mut bodies = vec![
            b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
            PAGES.as_bytes().to_vec(),
            PAGE.as_bytes().to_vec(),
        ];
        for _ in 0..count {
            bodies.push(bomb("/Type/ObjSt0/N 0/First 0", 150)?);
        }
        let options = soli_pdf::EncryptOptions::default();
        let mut out = soli_pdf::encrypt::apply_encryption(&pdf(&bodies), &options)?;
        // Named only now, for the encryption to write them as they are.
        let mut named = 0;
        while let Some(at) = out.windows(6).position(|w| w == b"ObjSt0") {
            out[at..at + 6].copy_from_slice(b"ObjStm");
            named += 1;
        }
        assert_eq!(named, count);
        Ok(out)
    };
    assert_eq!(soli_pdf::extract_text(&encrypted(1)?, None)?.len(), 1);
    let error = message(soli_pdf::extract_text(&encrypted(2)?, None));
    assert!(error.contains("SOLI_PDF_MAX_INFLATED_BYTES"), "{error}");
    Ok(())
}

/// A stream object of `plain`, deflated, with `dict` entries.
fn packed(dict: &str, plain: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(plain)?;
    let packed = encoder.finish()?;
    let mut body = format!(
        "<<{dict}/Filter/FlateDecode/Length {}>>stream\n",
        packed.len()
    )
    .into_bytes();
    body.extend(packed);
    body.extend(b"\nendstream");
    Ok(body)
}

/// A page drawn by `content`, packed, with a font `/F1` whose character map is
/// `map`.
fn drawn(content: &[u8], fonts: &str, map: &[u8]) -> Result<Vec<u8>> {
    let page = format!(
        "<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 4 0 R\
         /Resources<</Font<<{fonts}>>>>>>"
    );
    Ok(pdf(&[
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        PAGES.as_bytes().to_vec(),
        page.into_bytes(),
        packed("", content)?,
        packed("", map)?,
    ]))
}

/// `lines` lines mapping `A` to `text`, in UTF-16 written in hexadecimal.
fn character_map(text: &str, lines: usize) -> Vec<u8> {
    let mut map = b"/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
        /CMapName /Map def\n/CMapType 2 def\n1 begincodespacerange\n<00> <FF>\n\
        endcodespacerange\n1 beginbfchar\n"
        .to_vec();
    map.extend(format!("<41> <{text}>\n").repeat(lines).into_bytes());
    map.extend(b"endbfchar\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    map
}

const FONT: &str = "/F1<</Type/Font/Subtype/Type1/BaseFont/Helvetica/ToUnicode 5 0 R>>";

/// Each is a file of a few KB. Read whole, their pages took gigabytes: an
/// object of two bytes takes 130 once read, a string or a font more.
#[test]
fn a_page_costs_a_bounded_amount_of_memory() -> Result<()> {
    let plain_map = character_map("0042", 1);
    let show = |strings: &[u8], times: usize| {
        let mut content = b"BT /F1 9 Tf [".to_vec();
        content.extend(strings.repeat(times));
        content.extend(b"] TJ ET");
        content
    };
    let mut operands = b"1 ".repeat(1_100_000);
    operands.extend(b"n");
    // Two million strings of one character, a few hundred thousand at a time.
    let strings = show(b"(A)", 300_000).repeat(7);
    let two_fonts = "/F1<</Type/Font/Subtype/Type1/BaseFont/A/ToUnicode 5 0 R>>\
         /F2<</Type/Font/Subtype/Type1/BaseFont/B/ToUnicode 5 0 R>>";

    for (content, fonts, map, reason) in [
        (operands, FONT, plain_map.clone(), "too many operands"),
        (
            show(b"()", 1_100_000),
            FONT,
            plain_map.clone(),
            "too many operands",
        ),
        (strings, FONT, plain_map, "drawing operations"),
        (
            show(&b"(AAAAAAAAAA)".repeat(10), 3_000),
            FONT,
            character_map(&"0042".repeat(250), 1),
            "64 MB of text",
        ),
        (
            b"BT /F1 9 Tf (A) Tj /F2 9 Tf (A) Tj ET".to_vec(),
            two_fonts,
            character_map("0042", 1_500_000),
            "32 MB of character maps",
        ),
    ] {
        let error = message(soli_pdf::extract_text(&drawn(&content, fonts, &map)?, None));
        assert!(error.contains(reason), "{reason}: {error}");
    }
    Ok(())
}

#[test]
fn a_heavy_page_is_still_read_to_its_end() -> Result<()> {
    let mut content = b"BT /F1 9 Tf 10 100 Td (A) Tj ET\n".to_vec();
    content.extend(b"0 0 m 1 (]) 1 l S\n".repeat(400_000));
    content.extend(b"BT /F1 9 Tf 10 50 Td (AA) Tj ET");
    let page = drawn(&content, FONT, &character_map("0042", 1))?;
    assert_eq!(soli_pdf::extract_text(&page, None)?, ["B\n\nBB"]);
    Ok(())
}

/// A PDF with an object stream of `body`, whose index gives `offsets`.
fn with_members(offsets: &[usize], body: &[u8]) -> Result<Vec<u8>> {
    let mut members: Vec<u8> = offsets
        .iter()
        .enumerate()
        .flat_map(|(i, offset)| format!("{} {offset} ", 100 + i).into_bytes())
        .collect();
    let dict = format!("/Type/ObjStm/N {}/First {}", offsets.len(), members.len());
    members.extend(body);
    Ok(pdf(&[
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        PAGES.as_bytes().to_vec(),
        PAGE.as_bytes().to_vec(),
        packed(&dict, &members)?,
    ]))
}

/// An object stream is inflated, then read: numbers of two bytes take 130 each,
/// and an index of a few KB can name the same array hundreds of times.
#[test]
fn an_object_stream_makes_a_bounded_number_of_objects() -> Result<()> {
    let array = |numbers: usize| [b"[".to_vec(), b"1 ".repeat(numbers), b"]".to_vec()].concat();
    let text = [b"(".to_vec(), vec![b'a'; 1 << 20], b")".to_vec()].concat();
    for file in [
        with_members(&[0], &array(4_300_000))?,
        with_members(&[0; 300], &array(100_000))?,
        with_members(&[0; 300], &text)?,
    ] {
        let error = message(soli_pdf::extract_text(&file, None));
        assert!(error.contains("SOLI_PDF_MAX_INFLATED_BYTES"), "{error}");
        // Whatever the file is opened for.
        let error = message(soli_pdf::extract_attachments(&file));
        assert!(error.contains("SOLI_PDF_MAX_INFLATED_BYTES"), "{error}");
    }

    let ordinary = with_members(&[0, 10, 20], &b"<</A 1>>  ".repeat(3))?;
    assert_eq!(soli_pdf::extract_text(&ordinary, None)?.len(), 1);
    Ok(())
}

/// A PDF where the objects from 4 on are `count` headers written by `header`,
/// from the object's number and the headers that follow, then one `body`.
fn overlapping(count: usize, header: impl Fn(usize, usize) -> String, body: &[u8]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in ["<</Type/Catalog/Pages 2 0 R>>", PAGES, PAGE]
        .iter()
        .enumerate()
    {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
    }
    for i in 0..count {
        offsets.push(out.len());
        out.extend(header(4 + i, count - 1 - i).bytes());
    }
    out.extend(body);
    out.extend(b"\nendobj\n");
    let (xref, size) = (out.len(), offsets.len() + 1);
    out.extend(format!("xref\n0 {size}\n0000000000 65535 f \n").bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer\n<</Size {size}/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF\n").bytes());
    out
}

#[test]
fn objects_that_overlap_are_refused() -> Result<()> {
    let array = [b"\n[".to_vec(), b"1 ".repeat(20_000), b"]".to_vec()].concat();
    let text = [vec![b'a'; 300_000], b"\nendstream".to_vec()].concat();
    // Headers in one comment, all followed by the array; streams, each inside
    // the last. A search for `endobj` finds one at once.
    let comment = |number: usize, _: usize| format!("{number} 0 obj%endobj ");
    let nested = |number: usize, after: usize| {
        let header =
            |length: usize| format!("{number:04} 0 obj<</A(endobj)/Length {length:08}>>stream\n");
        header(300_000 + after * header(0).len())
    };
    for file in [
        overlapping(1_500, comment, &array),
        overlapping(1_000, nested, &text),
        // Without that `endobj`, the copies of an encrypted file are at stake.
        overlapping(10_000, |number, _| format!("{number} 0 obj%"), &array),
    ] {
        let error = message(soli_pdf::extract_text(&file, None));
        assert!(error.contains("overlap"), "{} bytes: {error}", file.len());
    }

    let twice = overlapping(2, comment, &array);
    assert_eq!(soli_pdf::extract_text(&twice, None)?.len(), 1);
    Ok(())
}
