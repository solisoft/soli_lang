//! The `public/` directory: which file a URL path resolves to, and how that
//! file's bytes reach the client.
//!
//! Lifted out of `handle_hyper_request`. It answers from the path, the method
//! and the request headers, before any routing — so it is a function, not a
//! stage of the request pipeline.
//!
//! There used to be three copies of the reply here, one per source: the
//! production asset cache, a production disk read with an mtime ETag, and the
//! dev-mode read that has no ETag at all. They differed only in where the
//! bytes came from and whether there was an ETag, and each carried its own
//! conditional-GET, `Range` and full-body arms — nine arms for three
//! behaviours. [`respond`] is the one copy; the three callers say only what
//! they have.

use std::path::{Path, PathBuf};

use bytes::Bytes;
use hyper::{HeaderMap, Response, StatusCode};

use super::asset_cache::AssetCache;
use super::{files, finish_response, full, server_constants, ResponseBody};

/// Where the bytes of the response come from.
enum Source<'a> {
    /// Already in memory: the startup asset cache.
    Memory(Bytes),
    /// Still on disk. A `Range` then opens, seeks and reads only the requested
    /// span (SEC-048) instead of slurping the whole file per request, and a
    /// body above `STREAM_THRESHOLD` is streamed rather than read whole.
    Disk { path: &'a Path, size: u64 },
}

impl Source<'_> {
    fn size(&self) -> u64 {
        match self {
            Source::Memory(bytes) => bytes.len() as u64,
            Source::Disk { size, .. } => *size,
        }
    }
}

/// A file under `public/`, or `None` to fall through to route matching.
pub(super) fn handle(
    path: &str,
    query: Option<&str>,
    method: &str,
    public_dir: &Path,
    asset_cache: &AssetCache,
    dev_mode: bool,
    headers: &HeaderMap,
) -> Option<Response<ResponseBody>> {
    // Skipped in file mode, where the whole served folder — not a `public/`
    // subdirectory — is the static root and `files::handle` owns the
    // resolution.
    if !matches!(method, "GET" | "HEAD") || files::files_root().is_some() {
        return None;
    }
    // `/` and anything ending in `/` name a directory, which is never served
    // from here: no filesystem call for the most common dynamic GETs.
    if path.is_empty() || path.ends_with('/') {
        return None;
    }
    // Canonicalised once per thread, not twice per request (`exists()` plus
    // the `canonicalize` inside the jail check). No `public/` at all: nothing
    // to serve.
    let canonical_public = canonical_public_dir(public_dir, false, dev_mode)?;
    let cache_control = cache_control_for(query);

    // Production fast path, before any filesystem call: the startup asset
    // cache is keyed by canonical path, and for a traversal-free URL path that
    // key is exactly `canonical_public.join(url_path)` (the cache skips
    // symlinks, so a cached key has no link in it to resolve). The bytes were
    // read from inside the jail at boot.
    if !dev_mode && !asset_cache.is_empty() {
        if let Some(relative) = sanitized_relative_path(path)
            .filter(|relative| super::asset_cache::may_be_cached(relative))
        {
            if let Some(asset) = asset_cache.get(&canonical_public.join(relative.as_ref())) {
                return Some(respond_for(
                    method == "HEAD",
                    Source::Memory(asset.bytes.clone()),
                    asset.content_type,
                    Some(&asset.etag),
                    cache_control,
                    headers,
                ));
            }
        }
    }

    // Production: a path that was not a file a moment ago is answered from a
    // per-thread memory, before any filesystem call. Every dynamic route —
    // `/json`, `/posts/7` — reaches this function first, and resolving it
    // costs a `realpath` (an lstat and a readlink per component) just to learn
    // it is not a file: 18% of a JSON endpoint's CPU. A file created under
    // `public/` at runtime is served at most STATIC_MISS_TTL later for a path
    // that was requested just before it existed.
    if !dev_mode && recently_missed(path) {
        return None;
    }

    let file_path = match resolve_static_file_in(path, public_dir, &canonical_public) {
        // The public directory may itself be (or sit under) a symlink that a
        // deploy re-pointed since the root was cached. Re-resolve the root
        // once and judge again against the fresh one — the jail is always
        // checked against the directory as it is now.
        Err(()) => match canonical_public_dir(public_dir, true, dev_mode)
            .map(|fresh| resolve_static_file_in(path, public_dir, &fresh))
        {
            Some(Ok(resolved)) => resolved,
            // The directory is gone: nothing to serve, let routing answer.
            None => return None,
            Some(Err(())) => {
                return Some(
                    Response::builder()
                        .status(StatusCode::FORBIDDEN)
                        .body(full(Bytes::from("Forbidden")))
                        .expect("static 403 is always valid"),
                )
            }
        },
        Ok(resolved) => resolved,
    };
    // Not a static file, fall through to route matching.
    let Some(file_path) = file_path else {
        if !dev_mode {
            remember_miss(path);
        }
        return None;
    };

    // `file_path` is already canonical (see `resolve_static_file`).
    let mime_type = server_constants::get_mime_type(&file_path);

    if !dev_mode {
        // A file the fast path above did not find under its URL spelling
        // (reached through a link inside `public/`, say) may still be cached.
        if let Some(asset) = asset_cache.get(&file_path) {
            return Some(respond_for(
                method == "HEAD",
                Source::Memory(asset.bytes.clone()),
                asset.content_type,
                Some(&asset.etag),
                cache_control,
                headers,
            ));
        }
    }

    Some(serve_static_disk(
        &file_path,
        mime_type,
        headers,
        method == "HEAD",
        dev_mode,
        cache_control,
    ))
}

/// App and directory mode share validators, range handling and streaming.
pub(super) fn serve_static_disk(
    file_path: &Path,
    mime_type: &str,
    headers: &HeaderMap,
    head: bool,
    dev_mode: bool,
    cache_control: &str,
) -> Response<ResponseBody> {
    let metadata = match std::fs::metadata(file_path) {
        Ok(metadata) => metadata,
        Err(_) => return read_error(),
    };
    let etag = if dev_mode {
        None
    } else {
        metadata
            .modified()
            .ok()
            .map(|t| server_constants::generate_etag(t, metadata.len()))
    };
    respond_for(
        head,
        Source::Disk {
            path: file_path,
            size: metadata.len(),
        },
        mime_type,
        etag.as_deref(),
        cache_control,
        headers,
    )
}

/// Files above this size are streamed from disk in chunks rather than read
/// whole into memory on the async runtime.
const STREAM_THRESHOLD: u64 = 1024 * 1024;

/// Chunk size for a streamed file body.
const STREAM_CHUNK: usize = 64 * 1024;

/// `length` bytes of `path` from `start`, as a body read on the blocking pool
/// and sent a chunk at a time.
///
/// Reading a large file with `std::fs::read` blocked a runtime thread for the
/// whole read and held the whole file in memory per request, so a few
/// concurrent downloads of a big asset stalled every other connection on those
/// threads. The file is opened here, synchronously, so a failure is still a
/// clean 500 rather than a truncated 200.
fn stream_file(path: &Path, start: u64, length: u64) -> std::io::Result<ResponseBody> {
    use std::io::{Read, Seek, SeekFrom};
    use tokio_stream::StreamExt;

    // `spawn_blocking` needs a runtime; outside one (a unit test) the caller
    // falls back to an in-memory read.
    let runtime =
        tokio::runtime::Handle::try_current().map_err(|e| std::io::Error::other(e.to_string()))?;
    let mut file = std::fs::File::open(path)?;
    if start > 0 {
        file.seek(SeekFrom::Start(start))?;
    }
    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(4);
    runtime.spawn_blocking(move || {
        // Never more than was announced in `Content-Length`, even if the file
        // grew in the meantime.
        let mut reader = file.take(length);
        loop {
            let mut chunk = vec![0u8; STREAM_CHUNK];
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    chunk.truncate(n);
                    if tx.blocking_send(Ok(Bytes::from(chunk))).is_err() {
                        // The client went away.
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    break;
                }
            }
        }
    });
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx)
        .map(|chunk| chunk.map(hyper::body::Frame::data));
    Ok(http_body_util::BodyExt::boxed(
        http_body_util::StreamBody::new(stream),
    ))
}

/// A file outside `public/` (a stored mobile build), with `Range` support and
/// streaming above the threshold, but no ETag: it is never cached.
pub(super) fn serve_disk_file(
    path: &Path,
    size: u64,
    content_type: &str,
    headers: &HeaderMap,
) -> Response<ResponseBody> {
    respond(
        Source::Disk { path, size },
        content_type,
        None,
        server_constants::STATIC_CACHE_REVALIDATE,
        headers,
    )
}

/// Conditional GET, `Range`, or the whole thing.
///
/// `etag` is `Some` exactly when the bytes are versioned — the cache computes
/// one at startup, a disk read derives one from the mtime, and dev mode has
/// none. It gates both the 304 and the `Cache-Control`, which is why the
/// no-ETag path is also the uncached one. `cache_control` is what goes out
/// with the ETag — see [`cache_control_for`].
fn respond(
    source: Source<'_>,
    content_type: &str,
    etag: Option<&str>,
    cache_control: &str,
    headers: &HeaderMap,
) -> Response<ResponseBody> {
    respond_for(false, source, content_type, etag, cache_control, headers)
}

fn respond_for(
    head: bool,
    source: Source<'_>,
    content_type: &str,
    etag: Option<&str>,
    cache_control: &str,
    headers: &HeaderMap,
) -> Response<ResponseBody> {
    let total_size = source.size();

    let matched = headers
        .get_all("if-none-match")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|list| {
            list.trim() == "*"
                || etag.is_some_and(|tag| super::blob_stream::if_none_match_hits(list, tag))
        });
    if matched {
        return finish_response(
            with_validators(
                Response::builder().status(StatusCode::NOT_MODIFIED),
                etag,
                cache_control,
            ),
            Bytes::new(),
        );
    }

    // Only a matching strong validator allows resuming a partial download.
    let range_allowed = !head
        && headers.get("if-range").is_none_or(|v| {
            etag.is_some_and(|tag| {
                !tag.starts_with("W/") && v.to_str().is_ok_and(|s| s.trim() == tag)
            })
        });
    if let Some(range_str) = headers
        .get("range")
        .filter(|_| range_allowed)
        .and_then(|v| v.to_str().ok())
    {
        let Some((start, end)) = server_constants::parse_range_header(range_str, total_size) else {
            return finish_response(
                Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header("Content-Range", format!("bytes */{}", total_size)),
                Bytes::new(),
            );
        };
        let length = end - start + 1;
        let builder = with_validators(
            Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header("Content-Type", content_type)
                // The type above is the answer: a browser must not guess
                // another one from the bytes (an upload served from
                // `public/` that sniffs as HTML runs as the site's own page).
                .header("X-Content-Type-Options", "nosniff")
                .header(
                    "Content-Range",
                    format!("bytes {}-{}/{}", start, end, total_size),
                )
                .header("Content-Length", length.to_string())
                .header("Accept-Ranges", "bytes"),
            etag,
            cache_control,
        );
        let slice = match &source {
            // `parse_range_header` only ever returns an in-bounds span.
            Source::Memory(bytes) => bytes.slice(start as usize..=(end as usize)),
            Source::Disk { path, .. } => {
                if length > STREAM_THRESHOLD {
                    if let Ok(body) = stream_file(path, start, length) {
                        return finish_streamed(builder, body);
                    }
                }
                match server_constants::read_file_range(path, start, length) {
                    Ok(buf) => Bytes::from(buf),
                    Err(_) => return read_error(),
                }
            }
        };
        return finish_response(builder, slice);
    }

    let builder = |length: u64| {
        with_validators(
            Response::builder()
                .status(StatusCode::OK)
                .header("Content-Type", content_type)
                // The type above is the answer: a browser must not guess
                // another one from the bytes (an upload served from
                // `public/` that sniffs as HTML runs as the site's own page).
                .header("X-Content-Type-Options", "nosniff")
                .header("Content-Length", length.to_string())
                .header("Accept-Ranges", "bytes"),
            etag,
            cache_control,
        )
    };
    if head {
        return finish_response(builder(total_size), Bytes::new());
    }
    let body = match source {
        Source::Memory(bytes) => bytes,
        Source::Disk { path, size } => {
            if size > STREAM_THRESHOLD {
                if let Ok(body) = stream_file(path, 0, size) {
                    return finish_streamed(builder(size), body);
                }
            }
            match std::fs::read(path) {
                Ok(content) => Bytes::from(content),
                Err(_) => return read_error(),
            }
        }
    };
    finish_response(builder(body.len() as u64), body)
}

/// [`finish_response`] for a body that is already a stream.
fn finish_streamed(
    builder: hyper::http::response::Builder,
    body: ResponseBody,
) -> Response<ResponseBody> {
    builder.body(body).unwrap_or_else(|_| read_error())
}

/// `ETag` and `Cache-Control` travel together: bytes we cannot name are bytes
/// a cache must not keep.
fn with_validators(
    builder: hyper::http::response::Builder,
    etag: Option<&str>,
    cache_control: &str,
) -> hyper::http::response::Builder {
    match etag {
        Some(etag) => builder
            .header("ETag", etag)
            .header("Cache-Control", cache_control),
        None => builder,
    }
}

/// A year and `immutable` only for a URL that names one version of the file:
/// `public_path()` stamps `?v=<mtime>` (or `&v=`), so the next deploy's bytes
/// arrive under another URL. A bare `/sw.js` or `/icon-512.png` is the same
/// URL before and after a deploy; held for a year, a browser or a CDN in front
/// keeps serving the old file and no reload can reach the new one.
fn cache_control_for(query: Option<&str>) -> &'static str {
    let versioned = query.is_some_and(|query| {
        query.split('&').any(|pair| {
            pair.strip_prefix("v=")
                .is_some_and(|value| !value.is_empty())
        })
    });
    if versioned {
        server_constants::STATIC_CACHE_MAX_AGE
    } else {
        server_constants::STATIC_CACHE_REVALIDATE
    }
}

fn read_error() -> Response<ResponseBody> {
    Response::builder()
        .status(StatusCode::INTERNAL_SERVER_ERROR)
        .body(full(Bytes::from("Error reading file")))
        .expect("static 500 is always valid")
}

/// Resolve a request path to a static file in the public directory (test
/// entry point; the server passes its cached root to `resolve_static_file_in`).
/// Returns:
///   Ok(Some(path)) - file found and safe to serve (**already canonical**)
///   Ok(None) - not a static file, fall through to route matching
///   Err(()) - path traversal attempt, should return 403
///
/// Returns the *canonical* path, not the pre-join candidate. Serving the
/// non-canonical path after a canonicalize jail check leaves a TOCTOU window
/// where a symlink planted under `public/` between check and open could
/// escape the public root.
#[cfg(test)]
fn resolve_static_file(path: &str, public_dir: &Path) -> Result<Option<PathBuf>, ()> {
    match std::fs::canonicalize(public_dir) {
        Ok(canonical_public) => resolve_static_file_in(path, public_dir, &canonical_public),
        Err(_) => Ok(None),
    }
}

/// The URL path as a path relative to `public/`: percent-decoded, and `None`
/// for anything that tries to leave it (`..`, or absolute once decoded).
fn sanitized_relative_path(path: &str) -> Option<std::borrow::Cow<'_, str>> {
    let relative_path = path.trim_start_matches('/');
    let decoded_path = match urlencoding::decode(relative_path) {
        Ok(decoded) => decoded,
        Err(_) => std::borrow::Cow::Borrowed(relative_path),
    };
    // Do not allow directory traversal or absolute paths in URL
    if decoded_path.contains("..") || decoded_path.starts_with('/') {
        return None;
    }
    // No dotfile: a `.env`, a `.git/config` or an editor's swap file left in
    // `public/` is not something to serve. `.well-known/` is the exception
    // the web itself makes.
    if decoded_path
        .split('/')
        .any(|segment| segment.starts_with('.') && segment != ".well-known")
    {
        return None;
    }
    Some(decoded_path)
}

/// How long a path that resolved to no static file is taken on trust.
const STATIC_MISS_TTL: std::time::Duration = std::time::Duration::from_secs(1);
/// Paths remembered per worker thread; the oldest is dropped past this.
const STATIC_MISS_CAPACITY: usize = 1024;

thread_local! {
    static STATIC_MISSES: std::cell::RefCell<lru::LruCache<String, web_time::Instant>> =
        std::cell::RefCell::new(lru::LruCache::new(
            std::num::NonZeroUsize::new(STATIC_MISS_CAPACITY).expect("capacity is non-zero"),
        ));
}

/// Whether `path` resolved to no static file less than STATIC_MISS_TTL ago.
fn recently_missed(path: &str) -> bool {
    STATIC_MISSES.with(|misses| {
        let mut misses = misses.borrow_mut();
        match misses.get(path) {
            Some(at) if at.elapsed() < STATIC_MISS_TTL => true,
            Some(_) => {
                misses.pop(path);
                false
            }
            None => false,
        }
    })
}

fn remember_miss(path: &str) {
    STATIC_MISSES.with(|misses| {
        misses
            .borrow_mut()
            .put(path.to_string(), web_time::Instant::now());
    });
}

/// `public_dir`, canonicalised — cached per thread and per directory, since it
/// is the same answer for every request. `refresh` re-resolves it (a deploy
/// may have re-pointed a symlink on the way). `None` when the directory does
/// not exist. In dev that answer is never cached; in production it is kept for
/// STATIC_MISS_TTL, so a `public/` created later is picked up within that —
/// an app with no `public/` otherwise paid a failing `realpath` (a readlink per
/// path component) on every request, 18% of a JSON endpoint's CPU.
fn canonical_public_dir(public_dir: &Path, refresh: bool, dev_mode: bool) -> Option<PathBuf> {
    thread_local! {
        static CANONICAL: std::cell::RefCell<Vec<(PathBuf, PathBuf)>> =
            const { std::cell::RefCell::new(Vec::new()) };
        static MISSING: std::cell::RefCell<Vec<(PathBuf, web_time::Instant)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    if !dev_mode && !refresh {
        let missing = MISSING.with(|m| {
            m.borrow()
                .iter()
                .any(|(dir, at)| dir == public_dir && at.elapsed() < STATIC_MISS_TTL)
        });
        if missing {
            return None;
        }
    }
    CANONICAL.with(|cache| {
        let mut cache = cache.borrow_mut();
        if !refresh {
            if let Some((_, canonical)) = cache.iter().find(|(dir, _)| dir == public_dir) {
                return Some(canonical.clone());
            }
        }
        cache.retain(|(dir, _)| dir != public_dir);
        let Ok(canonical) = std::fs::canonicalize(public_dir) else {
            if !dev_mode {
                MISSING.with(|m| {
                    let mut m = m.borrow_mut();
                    m.retain(|(dir, _)| dir != public_dir);
                    m.push((public_dir.to_path_buf(), web_time::Instant::now()));
                });
            }
            return None;
        };
        MISSING.with(|m| m.borrow_mut().retain(|(dir, _)| dir != public_dir));
        cache.push((public_dir.to_path_buf(), canonical.clone()));
        Some(canonical)
    })
}

/// Resolve a request path against an already-canonical public root: same
/// contract as `resolve_static_file` — `Ok(Some(canonical))` to serve,
/// `Ok(None)` to fall through, `Err(())` for an escape from the jail.
fn resolve_static_file_in(
    path: &str,
    public_dir: &Path,
    canonical_public: &Path,
) -> Result<Option<PathBuf>, ()> {
    let Some(decoded_path) = sanitized_relative_path(path) else {
        return Ok(None);
    };
    let file_path = public_dir.join(decoded_path.as_ref());

    // Canonicalize to resolve symlinks and prevent traversal
    let canonical_file = match std::fs::canonicalize(&file_path) {
        Ok(f) => f,
        Err(_) => return Ok(None), // file doesn't exist, fall through
    };

    // Ensure the canonical file path is within public directory.
    // Use `Path::starts_with` (segment-aware), NOT `str::starts_with`: the
    // string form would let `…/public-evil/x` pass the check against
    // `…/public` because the directory name is a byte-level prefix.
    if !canonical_file.starts_with(canonical_public) {
        return Err(()); // traversal attempt
    }

    if !canonical_file.is_file() {
        return Ok(None); // directory or special file, fall through
    }

    Ok(Some(canonical_file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use std::fs;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(
                hyper::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        headers
    }

    fn header_of(response: &Response<ResponseBody>, name: &str) -> Option<String> {
        response
            .headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
    }

    async fn body_of(response: Response<ResponseBody>) -> Vec<u8> {
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec()
    }

    // ---------- the consolidated responder ----------

    /// A conditional GET is answered before anything is read, and the weak
    /// form of the same ETag counts as a match — a proxy in front is allowed
    /// to have weakened it.
    #[test]
    fn matching_etag_answers_304_strong_and_weak() {
        for client_etag in ["\"abc\"", "W/\"abc\"", "*", "\"v0\", W/\"abc\""] {
            let response = respond(
                Source::Memory(Bytes::from_static(b"body{}")),
                "text/css",
                Some("\"abc\""),
                server_constants::STATIC_CACHE_MAX_AGE,
                &headers(&[("if-none-match", client_etag)]),
            );
            assert_eq!(response.status(), StatusCode::NOT_MODIFIED, "{client_etag}");
            assert_eq!(header_of(&response, "etag").as_deref(), Some("\"abc\""));
            assert_eq!(
                header_of(&response, "cache-control").as_deref(),
                Some(server_constants::STATIC_CACHE_MAX_AGE)
            );
        }
    }

    #[tokio::test]
    async fn stale_if_range_sends_whole_file_and_head_sends_only_headers() {
        for (head, tag, status, body) in [
            (false, "\"old\"", 200, "abc"),
            (false, "W/\"v1\"", 200, "abc"),
            (false, "\"v1\"", 206, "bc"),
            (true, "\"v1\"", 200, ""),
        ] {
            let response = respond_for(
                head,
                Source::Memory(Bytes::from_static(b"abc")),
                "text/plain",
                Some("\"v1\""),
                "no-cache",
                &headers(&[("if-range", tag), ("range", "bytes=1-")]),
            );
            assert_eq!(response.status(), status);
            assert_eq!(
                header_of(&response, "content-length").as_deref(),
                Some(if status == 206 { "2" } else { "3" })
            );
            assert_eq!(body_of(response).await, body.as_bytes());
        }
    }

    #[test]
    fn different_etag_serves_the_body() {
        let response = respond(
            Source::Memory(Bytes::from_static(b"body{}")),
            "text/css",
            Some("\"abc\""),
            server_constants::STATIC_CACHE_MAX_AGE,
            &headers(&[("if-none-match", "\"stale\"")]),
        );
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(header_of(&response, "content-length").as_deref(), Some("6"));
    }

    #[tokio::test]
    async fn range_slices_in_memory_bytes() {
        let response = respond(
            Source::Memory(Bytes::from_static(b"0123456789")),
            "text/plain",
            Some("\"v1\""),
            server_constants::STATIC_CACHE_MAX_AGE,
            &headers(&[("range", "bytes=2-5")]),
        );
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            header_of(&response, "content-range").as_deref(),
            Some("bytes 2-5/10")
        );
        assert_eq!(header_of(&response, "content-length").as_deref(), Some("4"));
        assert_eq!(header_of(&response, "etag").as_deref(), Some("\"v1\""));
        assert_eq!(body_of(response).await, b"2345");
    }

    /// SEC-048: the disk source must read only the requested span, and the
    /// span it returns has to be the same one the in-memory source would.
    #[tokio::test]
    async fn range_reads_only_the_requested_span_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("asset.txt");
        fs::write(&path, b"0123456789").unwrap();

        let response = respond(
            Source::Disk {
                path: &path,
                size: 10,
            },
            "text/plain",
            Some("\"v1\""),
            server_constants::STATIC_CACHE_MAX_AGE,
            &headers(&[("range", "bytes=-3")]),
        );
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            header_of(&response, "content-range").as_deref(),
            Some("bytes 7-9/10")
        );
        assert_eq!(body_of(response).await, b"789");
    }

    /// An open-ended range runs to the last byte, and the last byte is
    /// included — an off-by-one here silently truncates every download.
    #[tokio::test]
    async fn open_ended_range_runs_to_the_final_byte() {
        let response = respond(
            Source::Memory(Bytes::from_static(b"0123456789")),
            "text/plain",
            None,
            server_constants::STATIC_CACHE_MAX_AGE,
            &headers(&[("range", "bytes=8-")]),
        );
        assert_eq!(
            header_of(&response, "content-range").as_deref(),
            Some("bytes 8-9/10")
        );
        assert_eq!(body_of(response).await, b"89");
    }

    #[test]
    fn unsatisfiable_range_is_416_with_the_real_size() {
        let response = respond(
            Source::Memory(Bytes::from_static(b"0123456789")),
            "text/plain",
            Some("\"v1\""),
            server_constants::STATIC_CACHE_MAX_AGE,
            &headers(&[("range", "bytes=99-200")]),
        );
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            header_of(&response, "content-range").as_deref(),
            Some("bytes */10")
        );
    }

    /// Dev mode has no ETag, and that is also why it must not be cached: the
    /// two headers travel together, so a reader with no way to revalidate is
    /// never told to hold the bytes for a year.
    #[test]
    fn without_an_etag_nothing_is_cacheable() {
        for range in [None, Some("bytes=0-1")] {
            let request_headers = match range {
                Some(range) => headers(&[("range", range)]),
                None => HeaderMap::new(),
            };
            let response = respond(
                Source::Memory(Bytes::from_static(b"0123456789")),
                "text/plain",
                None,
                server_constants::STATIC_CACHE_MAX_AGE,
                &request_headers,
            );
            assert!(header_of(&response, "etag").is_none(), "{range:?}");
            assert!(header_of(&response, "cache-control").is_none(), "{range:?}");
        }
    }

    /// With no ETag there is nothing to compare against, so `If-None-Match`
    /// cannot short-circuit — a dev-mode edit must always be seen.
    #[test]
    fn without_an_etag_a_conditional_get_still_serves_the_body() {
        let response = respond(
            Source::Memory(Bytes::from_static(b"0123456789")),
            "text/plain",
            None,
            server_constants::STATIC_CACHE_MAX_AGE,
            &headers(&[("if-none-match", "\"anything\"")]),
        );
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[test]
    fn a_missing_file_behind_a_disk_source_is_a_500() {
        let dir = tempfile::tempdir().unwrap();
        let response = respond(
            Source::Disk {
                path: &dir.path().join("gone.txt"),
                size: 10,
            },
            "text/plain",
            Some("\"v1\""),
            server_constants::STATIC_CACHE_MAX_AGE,
            &HeaderMap::new(),
        );
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    /// A file above the streaming threshold is sent in chunks from the
    /// blocking pool — the bytes and the length must still be the file's.
    #[tokio::test]
    async fn a_large_file_is_streamed_whole_and_in_range() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.bin");
        let size = STREAM_THRESHOLD as usize * 2 + 123;
        let content: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        fs::write(&path, &content).unwrap();

        let response = respond(
            Source::Disk {
                path: &path,
                size: size as u64,
            },
            "application/octet-stream",
            Some("\"v1\""),
            server_constants::STATIC_CACHE_MAX_AGE,
            &HeaderMap::new(),
        );
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            header_of(&response, "content-length"),
            Some(size.to_string())
        );
        assert_eq!(body_of(response).await, content);

        let start = 1000usize;
        let end = start + STREAM_THRESHOLD as usize + 10;
        let range = format!("bytes={start}-{end}");
        let response = respond(
            Source::Disk {
                path: &path,
                size: size as u64,
            },
            "application/octet-stream",
            Some("\"v1\""),
            server_constants::STATIC_CACHE_MAX_AGE,
            &headers(&[("range", range.as_str())]),
        );
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(body_of(response).await, &content[start..=end]);
    }

    /// The production asset cache answers by URL path before any filesystem
    /// call — and a traversal spelling never reaches it.
    #[test]
    fn the_asset_cache_answers_by_url_path() {
        if files::files_root().is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path().join("public");
        fs::create_dir_all(public.join("css")).unwrap();
        fs::write(public.join("css/app.css"), "on disk").unwrap();
        let canonical = fs::canonicalize(&public).unwrap();
        let mut map = std::collections::HashMap::new();
        map.insert(
            canonical.join("css/app.css"),
            super::super::asset_cache::CachedAsset {
                bytes: Bytes::from_static(b"cached at boot"),
                etag: "\"e1\"".to_string(),
                content_type: "text/css",
            },
        );
        let cache: AssetCache = std::sync::Arc::new(map);

        let response = handle(
            "/css/app.css",
            None,
            "GET",
            &public,
            &cache,
            false,
            &HeaderMap::new(),
        )
        .expect("served");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(header_of(&response, "etag").as_deref(), Some("\"e1\""));
        assert_eq!(
            header_of(&response, "content-length").as_deref(),
            Some("14")
        );

        assert!(handle(
            "/css/../css/app.css",
            None,
            "GET",
            &public,
            &cache,
            false,
            &HeaderMap::new()
        )
        .is_none());
        // Directories and `/` never touch the disk and fall through.
        assert!(handle("/", None, "GET", &public, &cache, false, &HeaderMap::new()).is_none());
        assert!(handle(
            "/css/",
            None,
            "GET",
            &public,
            &cache,
            false,
            &HeaderMap::new()
        )
        .is_none());
    }

    /// Only a URL `public_path()` versioned is held for a year: a bare one is
    /// the same URL after the next deploy, and a year of `immutable` on it
    /// kept a service worker pinned in a CDN for months.
    #[test]
    fn only_a_versioned_url_is_immutable() {
        for query in [
            Some("v=1730000000"),
            Some("theme=dark&v=17"),
            Some("lang=fr&v=3"),
        ] {
            assert_eq!(
                cache_control_for(query),
                server_constants::STATIC_CACHE_MAX_AGE,
                "{query:?}"
            );
        }
        for query in [
            None,
            Some(""),
            Some("v="),
            Some("version=2"),
            Some("x=v=2"),
            Some("theme=dark"),
        ] {
            assert_eq!(
                cache_control_for(query),
                server_constants::STATIC_CACHE_REVALIDATE,
                "{query:?}"
            );
        }
    }

    /// The same file answers with the short lifetime under its bare URL and the
    /// year under a versioned one — on the full body and on a 304 alike.
    #[test]
    fn a_served_file_carries_the_lifetime_of_its_url() {
        if files::files_root().is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path().join("public");
        fs::create_dir_all(&public).unwrap();
        fs::write(
            public.join("sw.js"),
            "self.addEventListener('fetch', () => {})",
        )
        .unwrap();
        let cache: AssetCache = std::sync::Arc::new(std::collections::HashMap::new());

        let bare = handle(
            "/sw.js",
            None,
            "GET",
            &public,
            &cache,
            false,
            &HeaderMap::new(),
        )
        .expect("served");
        assert_eq!(bare.status(), StatusCode::OK);
        assert_eq!(
            header_of(&bare, "cache-control").as_deref(),
            Some(server_constants::STATIC_CACHE_REVALIDATE)
        );
        let etag = header_of(&bare, "etag").expect("an ETag to revalidate on");

        let revalidated = handle(
            "/sw.js",
            None,
            "GET",
            &public,
            &cache,
            false,
            &headers(&[("if-none-match", etag.as_str())]),
        )
        .expect("served");
        assert_eq!(revalidated.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            header_of(&revalidated, "cache-control").as_deref(),
            Some(server_constants::STATIC_CACHE_REVALIDATE)
        );

        let versioned = handle(
            "/sw.js",
            Some("v=4"),
            "GET",
            &public,
            &cache,
            false,
            &HeaderMap::new(),
        )
        .expect("served");
        assert_eq!(
            header_of(&versioned, "cache-control").as_deref(),
            Some(server_constants::STATIC_CACHE_MAX_AGE)
        );
    }

    #[test]
    fn the_canonical_public_root_is_cached_and_refreshable() {
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path().join("public");
        // Dev: a missing directory is never cached as missing.
        assert!(
            canonical_public_dir(&public, false, true).is_none(),
            "missing dir"
        );
        fs::create_dir(&public).unwrap();
        let first = canonical_public_dir(&public, false, true).expect("now exists");
        assert_eq!(first, fs::canonicalize(&public).unwrap());
        assert_eq!(
            canonical_public_dir(&public, false, true),
            Some(first.clone())
        );
        assert_eq!(canonical_public_dir(&public, true, true), Some(first));
    }

    #[test]
    fn production_trusts_a_missing_public_dir_for_the_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path().join("public");
        assert!(canonical_public_dir(&public, false, false).is_none());
        fs::create_dir(&public).unwrap();
        // Created a moment ago: still answered from the negative cache...
        assert!(canonical_public_dir(&public, false, false).is_none());
        // ...but a refresh (or the TTL running out) re-resolves it.
        let fresh = canonical_public_dir(&public, true, false).expect("refresh sees it");
        assert_eq!(fresh, fs::canonicalize(&public).unwrap());
        assert_eq!(canonical_public_dir(&public, false, false), Some(fresh));
    }

    // ---------- path resolution ----------

    #[test]
    fn a_miss_is_trusted_for_the_ttl_and_then_rechecked() {
        let path = "/__static_miss_test/json";
        assert!(!recently_missed(path));
        remember_miss(path);
        assert!(recently_missed(path));
        STATIC_MISSES.with(|m| {
            m.borrow_mut()
                .put(path.to_string(), web_time::Instant::now() - STATIC_MISS_TTL);
        });
        assert!(!recently_missed(path), "an expired miss is re-resolved");
        assert!(!recently_missed(path), "and forgotten");
    }

    #[test]
    fn test_resolve_static_file_serves_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path().join("public");
        fs::create_dir(&public).unwrap();
        fs::write(public.join("style.css"), "body{}").unwrap();

        let result = resolve_static_file("/style.css", &public);
        assert!(result.is_ok());
        assert!(result.unwrap().is_some());
    }

    #[test]
    fn test_resolve_static_file_root_path_falls_through() {
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path().join("public");
        fs::create_dir(&public).unwrap();

        // "/" should NOT return 404 — it should fall through (None) so route matching handles it
        let result = resolve_static_file("/", &public);
        assert_eq!(result, Ok(None));
    }

    #[test]
    fn test_resolve_static_file_directory_falls_through() {
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path().join("public");
        let subdir = public.join("css");
        fs::create_dir_all(&subdir).unwrap();

        // "/css" is a directory, should fall through
        let result = resolve_static_file("/css", &public);
        assert_eq!(result, Ok(None));
    }

    #[test]
    fn test_resolve_static_file_nonexistent_falls_through() {
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path().join("public");
        fs::create_dir(&public).unwrap();

        let result = resolve_static_file("/nope.js", &public);
        assert_eq!(result, Ok(None));
    }

    #[test]
    fn test_resolve_static_file_blocks_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path().join("public");
        fs::create_dir(&public).unwrap();

        let result = resolve_static_file("/../etc/passwd", &public);
        assert_eq!(result, Ok(None));
    }

    #[test]
    fn test_resolve_static_file_blocks_encoded_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path().join("public");
        fs::create_dir(&public).unwrap();

        let result = resolve_static_file("/%2e%2e/etc/passwd", &public);
        assert_eq!(result, Ok(None));
    }

    /// Regression: the containment check must compare path components, not
    /// stringified bytes. `…/public-evil/x` is a byte-level prefix match
    /// against `…/public`, so the previous `&str::starts_with` check would
    /// pass it through. The fix uses `Path::starts_with`, which is segment
    /// aware. Exercised here via a symlink inside `public/` that resolves
    /// out to a sibling whose name starts with `public`.
    #[cfg(unix)]
    #[test]
    fn test_resolve_static_file_blocks_sibling_prefix_via_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path().join("public");
        let evil = dir.path().join("public-evil");
        fs::create_dir(&public).unwrap();
        fs::create_dir(&evil).unwrap();
        fs::write(evil.join("secret.txt"), "leaked").unwrap();

        // `public/escape` -> `../public-evil`
        std::os::unix::fs::symlink(&evil, public.join("escape")).unwrap();

        // `escape/secret.txt` has no `..` in the URL, so the early-out
        // doesn't catch it; the canonical path lives in `public-evil`,
        // which used to satisfy `starts_with("…/public")` byte-wise.
        let result = resolve_static_file("/escape/secret.txt", &public);
        assert_eq!(result, Err(()));
    }

    /// Regression: the same containment-check bug, without symlinks — a
    /// canonicalized path under a sibling directory whose name is a byte
    /// prefix of `public_dir` must not pass the check. This is harder to
    /// trigger from a clean URL (the early `..` reject covers the obvious
    /// vector), but we still want explicit coverage that the segment-aware
    /// check is what's running.
    #[test]
    fn test_resolve_static_file_path_starts_with_is_segment_aware() {
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path().join("public");
        let evil = dir.path().join("public-evil");
        fs::create_dir(&public).unwrap();
        fs::create_dir(&evil).unwrap();
        let secret = evil.join("secret.txt");
        fs::write(&secret, "leaked").unwrap();

        // Sanity: with the old byte-level check, `…/public-evil/secret.txt`
        // would test as a prefix-match against `…/public`. With Path-aware
        // semantics it does not.
        let canon_secret = fs::canonicalize(&secret).unwrap();
        let canon_public = fs::canonicalize(&public).unwrap();
        assert!(!canon_secret.starts_with(&canon_public));
        assert!(canon_secret
            .to_string_lossy()
            .starts_with(&*canon_public.to_string_lossy()));
    }

    #[test]
    fn a_dotfile_is_not_a_static_file() {
        for path in [
            "/.env",
            "/.git/config",
            "/css/.app.css.swp",
            "/%2eenv",
            "/a/.hidden/b.txt",
        ] {
            assert!(sanitized_relative_path(path).is_none(), "{path}");
        }
        for path in ["/.well-known/security.txt", "/css/app.css", "/a.b/c.d.js"] {
            assert!(sanitized_relative_path(path).is_some(), "{path}");
        }
    }
}
