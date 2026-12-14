//! Multipart form handling and file upload utilities

use std::fmt::Write;
use std::sync::OnceLock;

use base64::{display::Base64Display, engine::general_purpose};
use bytes::Bytes;

use crate::interpreter::value::{HashKey, HashPairs, SoliStr, Value};
use crate::serve::UploadedFile;
use std::cell::RefCell;
use std::rc::Rc;

/// SEC-031 / SEC-090: maximum number of files accepted per multipart request.
/// A single 8 MiB body packed with ~1-byte parts could otherwise spawn
/// hundreds of thousands of `UploadedFile` allocations (~200 bytes each
/// once the Soli `file_map` is built) and OOM the worker before the
/// handler ever runs. Operator override: `SOLI_MAX_UPLOAD_FILES`.
///
/// Pub so the Soli-level multipart helper in
/// `src/interpreter/builtins/uploads.rs::parse_multipart_data` reads the
/// same cap as the server-side parser. Without this the upload builtin
/// would allocate per-file values for an unbounded number of parts.
pub(crate) fn max_upload_files() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        crate::platform::env::var("SOLI_MAX_UPLOAD_FILES")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(32)
    })
}

/// Parse multipart form data into form fields and files.
///
/// Takes the body **by value**: `Bytes` is refcounted, so handing it to the
/// parser costs a pointer rather than a copy of the whole upload.
pub async fn parse_multipart_body(
    body: Bytes,
    content_type: &str,
) -> (Vec<(String, String)>, Vec<UploadedFile>) {
    // Ordered pairs: repeated bracket-array fields (tags[]) must survive
    // and keep submission order for Rack-style nesting.
    let mut form_fields = Vec::new();
    let mut files = Vec::new();

    // Extract boundary from content-type header
    let boundary = content_type.split(';').find_map(|part| {
        let part = part.trim();
        if part.starts_with("boundary=") {
            Some(
                part.trim_start_matches("boundary=")
                    .trim_matches('"')
                    .to_string(),
            )
        } else {
            None
        }
    });

    let boundary = match boundary {
        Some(b) => b,
        None => return (form_fields, files),
    };

    // Use multer to parse the multipart data. The body is *moved* into the
    // stream — `Bytes::copy_from_slice` here duplicated the entire upload
    // before a single part had been read.
    let stream = futures_util::stream::once(async move { Ok::<_, std::io::Error>(body) });

    let mut multipart = multer::Multipart::new(stream, boundary);

    let file_cap = max_upload_files();
    // The pair cap of a query string or urlencoded body. Plain fields had none
    // here: an 8 MiB body of empty parts became ~170,000 pairs, several times
    // the body's size in allocations, before the handler ran.
    let field_cap = crate::interpreter::builtins::server::max_param_pairs();
    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().map(|s| s.to_string()).unwrap_or_default();
        let filename = field.file_name().map(|s| s.to_string());
        if filename.is_none() && form_fields.len() >= field_cap {
            continue;
        }
        let content_type = field
            .content_type()
            .map(|m| m.to_string())
            .unwrap_or_default();

        if let Ok(data) = field.bytes().await {
            if let Some(fname) = filename {
                // SEC-031: refuse to accept additional files past the cap so
                // a body packed with thousands of tiny parts can't allocate
                // a per-file Soli hash for each one.
                if files.len() >= file_cap {
                    break;
                }
                files.push(UploadedFile {
                    name,
                    filename: fname,
                    content_type,
                    // `field.bytes()` already handed us `Bytes`; `to_vec()`
                    // copied every part a second time.
                    data,
                });
            } else {
                // This is a regular form field
                let value = String::from_utf8_lossy(&data).into_owned();
                form_fields.push((name, value));
            }
        }
    }

    (form_fields, files)
}

// Stream encoded chunks into the final VM string. Encoding into a String
// first would briefly keep two full Base64 buffers alongside the raw file.
fn encode_file(data: &[u8]) -> SoliStr {
    let len = base64::encoded_len(data.len(), true).expect("bounded upload size");
    let mut encoded = SoliStr::with_capacity(len);
    write!(
        encoded,
        "{}",
        Base64Display::new(data, &general_purpose::STANDARD)
    )
    .expect("writing to a SoliStr cannot fail");
    encoded
}

/// Convert uploaded files to Soli Value array.
///
/// SEC-031: `data` is exposed as a base64-encoded `Value::String` rather
/// than `Value::Array(Vec<Value::Int>)`. Each `Value::Int` is a 16-byte
/// tagged enum, so the old shape inflated an 8 MiB upload into ~130 MiB
/// per worker — concurrent uploads would OOM the worker pool. The
/// base64 string is ~1.33× the raw bytes (UTF-8 safe, 4-bytes-per-3-bytes)
/// and is the form `Image.from_buffer` and `solidb_store_blob` already
/// expect, so most callers don't need to re-encode.
pub fn uploaded_files_to_value(files: Vec<UploadedFile>) -> Value {
    let file_values: Vec<Value> = files
        .into_iter()
        .map(|f| {
            let mut file_map = HashPairs::with_capacity(5);
            file_map.insert(HashKey::String("name".into()), Value::String(f.name.into()));
            file_map.insert(
                HashKey::String("filename".into()),
                Value::String(f.filename.into()),
            );
            file_map.insert(
                HashKey::String("content_type".into()),
                Value::String(f.content_type.into()),
            );
            file_map.insert(
                HashKey::String("size".into()),
                Value::Int(f.data.len() as i64),
            );
            file_map.insert(
                HashKey::String("data".into()),
                Value::String(encode_file(&f.data)),
            );
            Value::Hash(Rc::new(RefCell::new(file_map)))
        })
        .collect();
    Value::Array(Rc::new(RefCell::new(file_values)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    #[test]
    fn streamed_base64_matches_standard_across_chunks_and_padding() {
        let data: Vec<u8> = (0..=255).cycle().take(65538).collect();
        for len in [0, 1, 2, 3, 767, 768, 769, 65536, 65537, 65538] {
            assert_eq!(
                encode_file(&data[..len]).as_str(),
                general_purpose::STANDARD.encode(&data[..len])
            );
        }
    }

    fn file(data: &[u8]) -> UploadedFile {
        UploadedFile {
            name: "f".to_string(),
            filename: "x.bin".to_string(),
            content_type: "application/octet-stream".to_string(),
            data: bytes::Bytes::copy_from_slice(data),
        }
    }

    /// SEC-031: `data` is base64-encoded so an 8 MiB upload no longer
    /// inflates into ~130 MiB of `Value::Int`-tagged enum boxes.
    #[test]
    fn uploaded_data_is_base64_string() {
        // Use bytes that aren't valid UTF-8 to also confirm the result
        // is a String (only possible because we base64 the bytes first).
        let v = uploaded_files_to_value(vec![file(&[0xff, 0xfe, 0x00, 0x42, 0x00])]);
        let arr = match v {
            Value::Array(a) => a,
            other => panic!("expected array, got {other:?}"),
        };
        let arr_borrow = arr.borrow();
        assert_eq!(arr_borrow.len(), 1);
        let file_hash = match &arr_borrow[0] {
            Value::Hash(h) => h.clone(),
            other => panic!("expected hash, got {other:?}"),
        };
        let file_borrow = file_hash.borrow();

        // Size reflects raw byte count, not base64 length.
        assert!(matches!(
            file_borrow.get(&HashKey::String("size".into())),
            Some(Value::Int(5))
        ));

        // Data is a base64-encoded string and round-trips back to the
        // original bytes.
        let data = match file_borrow.get(&HashKey::String("data".into())) {
            Some(Value::String(s)) => s.clone(),
            other => panic!("expected string data, got {other:?}"),
        };
        let decoded = general_purpose::STANDARD.decode(&*data).unwrap();
        assert_eq!(decoded, vec![0xff, 0xfe, 0x00, 0x42, 0x00]);
    }

    /// Plain fields stop at the query-string pair cap; files past them still
    /// arrive.
    #[test]
    fn plain_fields_are_capped_like_a_query_string() {
        let cap = crate::interpreter::builtins::server::max_param_pairs();
        let mut body = String::new();
        for _ in 0..cap + 500 {
            body.push_str("--B\r\nContent-Disposition: form-data; name=\"x[]\"\r\n\r\n1\r\n");
        }
        body.push_str(
            "--B\r\nContent-Disposition: form-data; name=\"f\"; filename=\"a.txt\"\r\n\r\nhi\r\n--B--\r\n",
        );
        let (fields, files) = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(parse_multipart_body(
                Bytes::from(body),
                "multipart/form-data; boundary=B",
            ));
        assert_eq!(fields.len(), cap);
        assert_eq!(files.len(), 1);
    }
}
