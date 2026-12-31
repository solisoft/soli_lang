//! From the request to a worker and back.
//!
//! The other half of `handle_hyper_request`: what happens once the dispatch
//! cascade has decided that this request is the application's to answer.
//! Reading the body, handing the work to an interpreter thread, waiting for
//! its reply, and turning that reply into an HTTP response.
//!
//! Four stages, and the seam between each pair is a value rather than a set
//! of live locals — which is what kept them in one function: [`intake`]
//! produces ten of them, and three of those ([`Intake::if_none_match`],
//! [`Intake::is_prefetch`], [`Intake::accepts_gzip`]) exist only because the
//! headers they come from are moved to the worker before the reply is built.

use std::borrow::Cow;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::task::Poll;
use web_time::{Duration, Instant};

use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::{Request, Response, StatusCode};
use soli_ctx::own_lines::{thread_number, OwnLines};
use tokio::sync::oneshot;

use crate::interpreter::builtins::body_limit::BodyReservation;
use crate::interpreter::value::SoliStr;

use super::compression;
use super::file_upload::parse_multipart_body;
use super::worker_pool::QueuedRequest;
use super::{
    add_header_checked, append_header_checked, apply_form_method_override, finish_response, full,
    header_str, live_reload, parse_query_pairs, server_constants, RequestData, ResponseBody,
    UploadedFile, WorkerResponse, WorkerSender, NO_INJECT_HEADER,
};

/// The response to send instead of carrying on: a stage that cannot produce
/// its output produces one of these — 413, 408 or 503 from [`intake`], 503
/// from [`enqueue`], 504 or 500 from [`await_worker`].
///
/// Boxed because a `Response<ResponseBody>` is 128 bytes and clippy refuses
/// to see one inside a `Result`. The box costs an allocation only on the path
/// that is already failing; `upgrade::admit_websocket` boxes its refusal for
/// the same reason.
type EarlyResponse = Box<Response<ResponseBody>>;

/// Everything the worker needs from the wire, plus the two things the *reply*
/// will still need once the headers have gone with it.
///
/// Returned as one struct and destructured at the call site, the way
/// `TenantRuntime` is: these are nine locals the tail of the request handler
/// reads by name, and threading them back as a tuple would have renamed them
/// all at the seam.
pub(super) struct Intake {
    /// The verb the application sees. Not always the one on the wire: a form
    /// may have asked for another (see `apply_form_method_override`).
    pub method: Cow<'static, str>,
    pub query: Vec<(SoliStr, SoliStr)>,
    pub headers: hyper::header::HeaderMap,
    pub body: SoliStr,
    /// See `RequestData::raw_body`.
    pub raw_body: Option<Bytes>,
    pub body_reservation: Option<BodyReservation>,
    pub multipart_form: Option<Vec<(String, String)>>,
    pub multipart_files: Option<Vec<UploadedFile>>,
    /// The conditional-GET validator, kept because [`assemble`] needs it after
    /// `headers` has been moved into the `RequestData`.
    pub if_none_match: Option<String>,
    /// Likewise: whether this was a browser speculative prefetch.
    pub is_prefetch: bool,
    /// Likewise: whether the reply may be gzipped (`SOLI_COMPRESS` is on and
    /// the client's `Accept-Encoding` takes gzip). Never for a `HEAD`.
    pub accepts_gzip: bool,
}

/// Read the request into the shape a worker takes, or the response to send
/// instead — 413 for an oversize body, 503 when the in-flight body budget (or
/// this client's share of it) is exhausted, 408 for one that never finishes
/// arriving. `peer_ip` is the TCP peer; see [`forwarded_client_ip`] for how it
/// becomes the client the budget is charged to.
pub(super) async fn intake(
    mut req: Box<Request<Incoming>>,
    method: Cow<'static, str>,
    raw_query: Option<&str>,
    peer_ip: std::net::IpAddr,
) -> Result<Intake, EarlyResponse> {
    // Parse query string into ordered pairs (order matters for bracket
    // arrays like tags[]=a&tags[]=b — the worker nests them Rack-style).
    let query = parse_query_pairs(raw_query.unwrap_or(""));

    // Take ownership of the wire headers (moved into RequestData as-is —
    // `HeaderMap` is Send). No per-header String copies happen here; the
    // worker converts the map to Soli HashPairs exactly once when it builds
    // `req["headers"]`.
    let headers = std::mem::take(req.headers_mut());

    // Keep the conditional-GET validator around so `assemble` can
    // short-circuit to 304 when the controller's rendered ETag matches the
    // browser's cached copy. Read here because `headers` is about to become
    // the worker's.
    let if_none_match = if matches!(method.as_ref(), "GET" | "HEAD") {
        super::if_none_match_list(&headers).map(Cow::into_owned)
    } else {
        None
    };

    // Is this a browser speculative prefetch (hover-preload)? If so `assemble`
    // relaxes the HTML `Cache-Control` so the eventual click reuses the
    // prefetched bytes without a revalidation round-trip — see
    // `prefetch::prefetch_cache_control`. Read here for the same reason.
    let is_prefetch = crate::serve::prefetch::is_prefetch_request(&headers);

    // Whether `assemble` may gzip the reply. See `compression`.
    let accepts_gzip = method != "HEAD"
        && super::compression::settings().is_some()
        && super::client_accepts_gzip(&headers);

    // Content headers used by the body-reading block below.
    let declared_content_length =
        header_str(&headers, header::CONTENT_LENGTH).and_then(|v| v.parse::<usize>().ok());
    let req_content_type = header_str(&headers, header::CONTENT_TYPE).map(|v| v.to_owned());

    // Read body - skip for GET/HEAD requests (usually empty). Cap the
    // read so a hostile client can't exhaust worker memory by streaming
    // an unbounded body. Content-Length lets us short-circuit before any
    // bytes are buffered; chunked uploads (no Content-Length) are caught
    // mid-stream by `read_body`.
    let max_body = crate::interpreter::builtins::body_limit::get_max_body_size();
    let mut body_reservation = None;
    if method != "GET" && method != "HEAD" {
        if let Some(declared) = declared_content_length {
            if declared > max_body {
                return Err(Box::new(
                    Response::builder()
                        .status(StatusCode::PAYLOAD_TOO_LARGE)
                        .header("Content-Type", "text/plain; charset=utf-8")
                        .body(full(Bytes::from("Request body too large")))
                        .unwrap(),
                ));
            }
        }
        // Claim the memory *before* buffering, not after: the point is to stop
        // many connections each collecting their own body. Only a first slice
        // is claimed here — see `first_slice` — and `read_body` grows the claim
        // as bytes actually arrive. Reserving the whole cap for every chunked
        // upload (which declares no length) let sixteen idle connections
        // exhaust the default budget and 503 every other POST; a
        // declared-but-never-sent `Content-Length` did the same.
        let want = first_slice(declared_content_length, max_body);
        // Charged to this client's share as well as to the whole, so one client
        // cannot hold the entire budget and 503 everyone else.
        let client = forwarded_client_ip(peer_ip, &headers);
        match BodyReservation::try_acquire_for(want, Some(client)) {
            Some(reservation) => body_reservation = Some(reservation),
            None => return Err(Box::new(server_busy_response())),
        }
    }
    let (body, raw_body, multipart_form, multipart_files) = if method == "GET" || method == "HEAD" {
        (SoliStr::new(), None, None, None)
    } else {
        // Bounded in time as well as size: a cap on how much can arrive says
        // nothing about how long it may take, so a trickled body held a
        // connection and its buffer indefinitely. Two clocks: the whole body
        // within `body_read_timeout_secs`, and no gap between frames longer
        // than `body_idle_timeout_secs`.
        let reservation = body_reservation
            .as_mut()
            .expect("a reservation is taken for every body-bearing method");
        let body_bytes = match read_body(
            req.body_mut(),
            max_body,
            reservation,
            Duration::from_secs(server_constants::body_idle_timeout_secs()),
            Duration::from_secs(server_constants::body_read_timeout_secs()),
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(BodyReadError::TooLarge) => {
                return Err(Box::new(
                    Response::builder()
                        .status(StatusCode::PAYLOAD_TOO_LARGE)
                        .header("Content-Type", "text/plain; charset=utf-8")
                        .body(full(Bytes::from("Request body too large")))
                        .unwrap(),
                ));
            }
            Err(BodyReadError::Busy) => return Err(Box::new(server_busy_response())),
            Err(BodyReadError::TimedOut) => {
                return Err(Box::new(
                    Response::builder()
                        .status(StatusCode::REQUEST_TIMEOUT)
                        .header("Content-Type", "text/plain; charset=utf-8")
                        .body(full(Bytes::from("Request body read timed out")))
                        .unwrap(),
                ));
            }
            Err(BodyReadError::Transport) => {
                // The connection failed mid-body (reset, or fewer bytes than
                // the declared `Content-Length`). Never proceed with a
                // partial body.
                return Err(Box::new(
                    Response::builder()
                        .status(StatusCode::BAD_REQUEST)
                        .header("Content-Type", "text/plain; charset=utf-8")
                        .body(full(Bytes::from("Request body could not be read")))
                        .unwrap(),
                ));
            }
        };

        // `Content-Encoding: gzip` on a request: decode before anything reads
        // the body, under its own cap (`get_max_inflated_body_size`). Without
        // this the bytes reached `body` through a lossy UTF-8 conversion, and
        // a compressed upload arrived destroyed.
        let body_bytes = if header_str(&headers, header::CONTENT_ENCODING)
            .is_some_and(is_gzip_coding)
        {
            // Decoding is CPU work, up to a second of it for the largest body:
            // off the async runtime, whose threads every connection shares.
            // The reservation goes with it, so the bytes stay charged even
            // when the client leaves and this future is dropped.
            let reservation = body_reservation.take();
            let limit = crate::interpreter::builtins::body_limit::get_max_inflated_body_size();
            let inflated =
                tokio::task::spawn_blocking(move || inflate_gzip(body_bytes, limit, reservation))
                    .await
                    // The decoder panicked: the bytes are at fault.
                    .unwrap_or(Err(InflateError::Invalid));
            match inflated {
                Ok((inflated, reservation)) => {
                    body_reservation = reservation;
                    inflated
                }
                Err(InflateError::Busy) => return Err(Box::new(server_busy_response())),
                Err(InflateError::TooLarge) => {
                    return Err(Box::new(
                        Response::builder()
                            .status(StatusCode::PAYLOAD_TOO_LARGE)
                            .header("Content-Type", "text/plain; charset=utf-8")
                            .body(full(Bytes::from(
                                "Request body too large once decompressed",
                            )))
                            .unwrap(),
                    ));
                }
                Err(InflateError::Invalid) => {
                    return Err(Box::new(
                        Response::builder()
                            .status(StatusCode::BAD_REQUEST)
                            .header("Content-Type", "text/plain; charset=utf-8")
                            .body(full(Bytes::from("Request body is not valid gzip")))
                            .unwrap(),
                    ));
                }
            }
        } else {
            body_bytes
        };

        // Check if this is a multipart form
        let content_type = req_content_type.as_deref();
        if let Some(ct) = content_type {
            if crate::serve::csrf::has_media_type(ct, "multipart/form-data") {
                // Structured view only: form fields + files. Do not also
                // allocate a lossy UTF-8 `String` of the raw multipart
                // bytes (binary boundary noise) — that triple-buffered
                // an 8 MiB body as bytes + string + parsed parts.
                // CSRF / `_method` read `multipart_form`.
                //
                // The raw body is moved into the parser and not retained.
                // It used to ride along in `RequestData.body_bytes`, which
                // nothing in the tree ever read (the field was
                // `#[allow(dead_code)]`), so every upload carried a second
                // full copy of itself across the worker queue.
                let parsed = Box::pin(parse_multipart_body(body_bytes, ct));
                let (form_fields, files) = parsed.await;
                (SoliStr::new(), None, Some(form_fields), Some(files))
            } else if ct.split(';').next().is_some_and(|t| {
                t.trim()
                    .eq_ignore_ascii_case("application/offset+octet-stream")
            }) {
                // A tus `PATCH` chunk is raw bytes. `body` is UTF-8 text
                // and would mangle them, so the bytes ride as one file part,
                // which is how binary bodies already travel.
                let chunk = crate::serve::UploadedFile {
                    name: "chunk".to_string(),
                    filename: "chunk".to_string(),
                    content_type: ct.to_string(),
                    data: body_bytes,
                };
                (SoliStr::new(), None, None, Some(vec![chunk]))
            } else {
                let (body, raw_body) = decode_body(body_bytes);
                (body, raw_body, None, None)
            }
        } else {
            let (body, raw_body) = decode_body(body_bytes);
            (body, raw_body, None, None)
        }
    };

    // HTML forms can only express GET and POST. Rails-style method override:
    // a POST whose form body carries `_method=PUT|PATCH|DELETE` (the hidden
    // input `form_with` / `button_to` and the scaffold emit) is routed and
    // dispatched to the app as that verb. Applied after the CSRF origin gate
    // in `handle_hyper_request` — the overridden verbs are state-changing
    // either way.
    let method = apply_form_method_override(
        method,
        &body,
        req_content_type.as_deref(),
        multipart_form.as_deref(),
    );

    Ok(Intake {
        method,
        query,
        headers,
        body,
        raw_body,
        body_reservation,
        multipart_form,
        multipart_files,
        if_none_match,
        is_prefetch,
        accepts_gzip,
    })
}

/// The most a request that declares its length claims of the in-flight body
/// budget before any of its body has arrived. Anything larger grows its claim
/// as bytes arrive, so a connection that sends nothing holds almost nothing.
const INITIAL_BODY_RESERVATION: usize = 64 * 1024;

/// The same for a chunked body, whose length nobody knows yet. Small: at 64 KiB
/// each, 512 clients that had sent two bytes — or none — held a client's whole
/// share, and behind a proxy without trust proxy that share is everyone's.
const CHUNKED_BODY_RESERVATION: usize = 1024;

/// What a request claims of the body budget before its body is read.
fn first_slice(declared: Option<usize>, max_body: usize) -> usize {
    declared
        .map_or(CHUNKED_BODY_RESERVATION, |declared| {
            declared.min(INITIAL_BODY_RESERVATION)
        })
        .min(max_body)
}

/// The client a request comes from, for the per-client shares: the body
/// budget and the WebSocket admission cap.
///
/// The TCP peer, unless the application trusts its proxy — then the
/// address in `SOLI_CLIENT_IP_HEADER` when it names one, else the right-most
/// `X-Forwarded-For` entry, the address the trusted hop recorded, exactly as
/// the rate limiter (`rate_limit::extract_client_ip`) derives it.
/// Without that, every client behind a reverse proxy would share the proxy's
/// one share: one runaway client used to fill the per-IP WebSocket cap for
/// every user of the application. An unparsable or absent header falls back to the
/// peer.
///
/// `is_trust_proxy_enabled` narrows to `SOLI_TRUSTED_PROXIES` by the peer
/// recorded in a thread-local that only worker threads set; it is set here for
/// the one call and cleared again, so a direct client cannot pass for a
/// trusted hop by sending the header itself.
pub(super) fn forwarded_client_ip(
    peer_ip: std::net::IpAddr,
    headers: &hyper::header::HeaderMap,
) -> std::net::IpAddr {
    use crate::interpreter::builtins::trust_proxy;
    trust_proxy::set_current_peer_ip(Some(peer_ip));
    let trusted = trust_proxy::is_trust_proxy_enabled();
    trust_proxy::set_current_peer_ip(None);
    if !trusted {
        return peer_ip;
    }
    // `SOLI_CLIENT_IP_HEADER` (CF-Connecting-IP, X-Real-IP) first, as the
    // rate limiter reads it.
    let named = crate::platform::env::var("SOLI_CLIENT_IP_HEADER")
        .ok()
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .and_then(|name| header_str(headers, &name).map(|v| v.trim().to_string()))
        .and_then(|ip| ip.parse().ok());
    if let Some(ip) = named {
        return ip;
    }
    // Every line of the header, last one first: a proxy may append its entry
    // as a line of its own, and the first line is then the client's to write.
    headers
        .get_all("x-forwarded-for")
        .iter()
        .rev()
        .filter_map(|line| line.to_str().ok())
        .flat_map(|line| line.rsplit(','))
        .map(str::trim)
        .find(|entry| !entry.is_empty())
        .and_then(|ip| ip.parse().ok())
        .unwrap_or(peer_ip)
}

fn server_busy_response() -> Response<ResponseBody> {
    Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .header("Content-Type", "text/plain; charset=utf-8")
        .header("Retry-After", "1")
        .body(full(Bytes::from("Server busy: too many uploads in flight")))
        .unwrap()
}

/// Why [`read_body`] gave up.
#[derive(Debug, PartialEq, Eq)]
enum BodyReadError {
    /// More than `max_body` bytes arrived.
    TooLarge,
    /// The in-flight budget could not cover the bytes that arrived.
    Busy,
    /// The body stalled past the idle timeout, or overran the total one.
    TimedOut,
    /// The transport failed mid-body.
    Transport,
}

#[derive(Debug, PartialEq)]
enum InflateError {
    TooLarge,
    /// The in-flight budget could not cover the bytes that came out.
    Busy,
    Invalid,
}

/// `gzip` or `x-gzip`, alone. A stacked coding (`gzip, br`) is left as is.
fn is_gzip_coding(value: &str) -> bool {
    let coding = value.trim();
    coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip")
}

/// The output buffer grows by its own size, within these bounds: a small body
/// takes a small buffer, a large one is never charged much more than it is.
const INFLATE_STEP: std::ops::RangeInclusive<usize> = 64 * 1024..=1024 * 1024;

/// Decode a gzip body (several members allowed), refusing more than `limit`
/// decoded bytes.
///
/// The buffer is charged to `reservation`, next to the compressed bytes it
/// already covers, *before* it grows: 80 KB on the wire inflate to 80 MB, and
/// charging the wire bytes alone let a dozen small requests take gigabytes
/// under a 128 MiB budget. On success the reservation covers the decoded body
/// alone. A budget too small for this body on an idle server is `TooLarge`,
/// not `Busy`: sending it again would not help.
fn inflate_gzip(
    compressed: Bytes,
    limit: usize,
    mut reservation: Option<BodyReservation>,
) -> Result<(Bytes, Option<BodyReservation>), InflateError> {
    use std::io::Read;
    // One byte past the limit tells a body at it from one over it.
    let ceiling = limit.saturating_add(1);
    let mut decoder = flate2::read::MultiGzDecoder::new(&compressed[..]);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let filled = out.len();
        let size = filled
            .saturating_add(filled.clamp(*INFLATE_STEP.start(), *INFLATE_STEP.end()))
            .min(ceiling);
        if let Some(reservation) = reservation.as_mut() {
            let wanted = compressed.len().saturating_add(size);
            if !reservation.try_grow_to(wanted) {
                return Err(if BodyReservation::could_ever_hold(wanted) {
                    InflateError::Busy
                } else {
                    InflateError::TooLarge
                });
            }
        }
        out.reserve_exact(size - filled);
        let read = (&mut decoder)
            .take((size - filled) as u64)
            .read_to_end(&mut out)
            .map_err(|_| InflateError::Invalid)?;
        if out.len() > limit {
            return Err(InflateError::TooLarge);
        }
        if read < size - filled {
            break;
        }
    }
    drop(compressed);
    if let Some(reservation) = reservation.as_mut() {
        reservation.shrink_to(out.capacity());
    }
    Ok((Bytes::from(out), reservation))
}

/// Decode straight into the string shared with the VM. Keep the fast UTF-8
/// validator on the common path and only repair invalid input: the bytes then
/// come back too, for `raw_body()`.
pub(super) fn decode_body(body: Bytes) -> (SoliStr, Option<Bytes>) {
    let repaired = match std::str::from_utf8(&body) {
        Ok(text) => return (text.into(), None),
        // ignored: what is not UTF-8 is replaced here, and kept beside.
        Err(_) => String::from_utf8_lossy(&body).into(),
    };
    (repaired, Some(body))
}

/// Buffer a request body, charging the in-flight budget for the bytes as they
/// arrive rather than for the most they could be.
///
/// The wait on a timer is in a box, as the others of this file: few requests
/// come to one, and it would be the largest part of the future of them all, with
/// an alignment no other part needs.
///
/// The reservation grows by doubling (capped at `max_body`), so a large upload
/// takes a handful of budget updates, not one per frame. Every frame must
/// arrive within `idle` of the previous one and the whole body within `total`,
/// counted from the first time there is one to wait for: most bodies are there
/// with the headers, and need neither a timer nor the time.
async fn read_body<B>(
    mut body: B,
    max_body: usize,
    reservation: &mut BodyReservation,
    idle: Duration,
    total: Duration,
) -> Result<Bytes, BodyReadError>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
{
    let mut deadline = None;
    // A body that arrives as one frame (most JSON and form posts) is kept as
    // that frame's `Bytes`, with no copy; only a second frame starts a buffer.
    let mut first: Option<Bytes> = None;
    let mut buffer: Option<bytes::BytesMut> = None;
    let mut received: usize = 0;
    loop {
        let mut next = body.frame();
        let next = match futures_util::poll!(&mut next) {
            Poll::Ready(frame) => frame,
            Poll::Pending => {
                let now = tokio::time::Instant::now();
                let whole = *deadline.get_or_insert(now + total);
                match Box::pin(tokio::time::timeout_at(whole.min(now + idle), next)).await {
                    Ok(frame) => frame,
                    Err(_) => return Err(BodyReadError::TimedOut),
                }
            }
        };
        let frame = match next {
            None => break,
            Some(Err(_)) => return Err(BodyReadError::Transport),
            Some(Ok(frame)) => frame,
        };
        // Trailers carry no body bytes.
        let Ok(data) = frame.into_data() else {
            continue;
        };
        if data.is_empty() {
            continue;
        }
        received = received.saturating_add(data.len());
        if received > max_body {
            return Err(BodyReadError::TooLarge);
        }
        if received > reservation.bytes() {
            let grown = reservation
                .bytes()
                .saturating_mul(2)
                .max(received)
                .min(max_body);
            if !reservation.try_grow_to(grown) {
                return Err(BodyReadError::Busy);
            }
        }
        if let Some(buf) = buffer.as_mut() {
            buf.extend_from_slice(&data);
        } else if let Some(previous) = first.take() {
            let mut buf = bytes::BytesMut::with_capacity(received);
            buf.extend_from_slice(&previous);
            buf.extend_from_slice(&data);
            buffer = Some(buf);
        } else {
            first = Some(data);
        }
    }
    // The claim was a guess (the first slice of a chunked body, the last
    // doubling): from here to the response, the body is charged for its size.
    reservation.shrink_to(received);
    Ok(match (buffer, first) {
        (Some(buf), _) => buf.freeze(),
        (None, Some(only)) => only,
        (None, None) => Bytes::new(),
    })
}

/// Signalled once per request a worker takes off the queue, so an [`enqueue`]
/// that found the queue full wakes when there is room instead of polling.
///
/// Per application: each tenant has its own worker pool and its own queue, and
/// a wakeup for one tenant's free slot handed to a request waiting on another
/// tenant's full queue would be a wakeup lost for the first. The async side
/// reads it from inside the request's tenant scope; workers are bound to their
/// tenant for life (`tenant::bind_current`).
static QUEUE_SPACE: super::tenant::TenantValue<std::sync::Arc<tokio::sync::Notify>> =
    super::tenant::TenantValue::new(new_queue_space_signal);

fn new_queue_space_signal() -> std::sync::Arc<tokio::sync::Notify> {
    std::sync::Arc::new(tokio::sync::Notify::new())
}

/// How many [`enqueue`] calls, across every tenant, are waiting for a slot.
///
/// Lets a worker skip the notify — and the tenant lookup in front of it — on
/// every dequeue while nobody is waiting, which is all the time the queue is
/// not full.
static QUEUE_WAITERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Holds one count in [`QUEUE_WAITERS`] for as long as an [`enqueue`] waits,
/// however that wait ends (success, timeout, or the request future dropped).
struct QueueWaiter;

impl QueueWaiter {
    fn register() -> Self {
        QUEUE_WAITERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        QueueWaiter
    }
}

impl Drop for QueueWaiter {
    fn drop(&mut self) {
        QUEUE_WAITERS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Called by a worker thread each time it takes a request off the queue: a
/// slot is free, so wake one [`enqueue`] waiting for it.
///
/// Callable from a plain thread — `Notify::notify_one` needs no runtime. The
/// fence pairs with the one in [`enqueue`] (a Dekker handshake): either this
/// load sees the waiter's registration, or the waiter's retry sees the slot
/// this dequeue freed. Never neither, so a wakeup cannot be lost between the
/// waiter's failed `try_send` and its wait.
pub(super) fn queue_slot_freed() {
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    if QUEUE_WAITERS.load(std::sync::atomic::Ordering::Relaxed) > 0 {
        QUEUE_SPACE.read(|space| space.notify_one());
    }
}

fn queue_busy_response() -> EarlyResponse {
    crate::metrics::Metrics::global()
        .http_queue_rejections_total
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Box::new(
        Response::builder()
            .status(StatusCode::SERVICE_UNAVAILABLE)
            .header("Retry-After", "1")
            .header("Cache-Control", "no-store")
            .body(full(Bytes::from("Server busy")))
            .unwrap(),
    )
}

/// Hand a request to the worker pool, or the 503 to send instead.
///
/// Shared with the dev bar's request replay, which used to carry its own copy
/// of this loop under a comment saying it mirrored this one.
pub(super) async fn enqueue(
    request_tx: &WorkerSender,
    data: RequestData,
) -> Result<(), EarlyResponse> {
    match offer(request_tx, data) {
        Some(turn) => turn.await,
        None => Ok(()),
    }
}

/// The wait of a request for its turn, which ends with the 503 to send when it
/// has none.
type Turn<'a> = Pin<Box<dyn Future<Output = Result<(), EarlyResponse>> + Send + 'a>>;

/// Hand a request to the worker pool: done when there is room, as there nearly
/// always is, and else what is left to wait for. No `async fn`: a request it
/// passed through would be a part of the future of every request.
pub(super) fn offer(request_tx: &WorkerSender, mut data: RequestData) -> Option<Turn<'_>> {
    let measured = crate::metrics::metrics_enabled() && data.path != "/up";
    if measured || request_tx.lanes.are_used() {
        data.enqueued_at.get_or_insert_with(Instant::now);
    }
    if let Some(timeout) = request_tx.timeout {
        return Some(Box::pin(enqueue_within(request_tx, data, timeout)));
    }
    let queued = QueuedRequest {
        data: request_tx.lanes.keep(data)?,
        admission: None,
    };
    match request_tx.try_send(queued) {
        Ok(()) => None,
        Err(refused) => Some(Box::pin(wait_for_room(request_tx, refused))),
    }
}

/// With `SOLI_HTTP_QUEUE_TIMEOUT_MS`: a slot and a worker, within `timeout`.
async fn enqueue_within(
    request_tx: &WorkerSender,
    data: RequestData,
    timeout: Duration,
) -> Result<(), EarlyResponse> {
    let deadline = tokio::time::Instant::now() + timeout;
    let (ack, mut accepted) = oneshot::channel();
    send_to_queue(
        request_tx,
        QueuedRequest {
            data,
            admission: Some((deadline, ack)),
        },
    )
    .await?;
    match Box::pin(tokio::time::timeout_at(deadline, &mut accepted)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(queue_busy_response()),
        Err(_) => {
            // Close before checking: an acknowledgement racing the timer
            // either wins here or fails on the worker, which skips dispatch.
            accepted.close();
            // ignored: not accepted in time, which the 503 says
            accepted.try_recv().map_err(|_| queue_busy_response())
        }
    }
}

/// Both the batch drain and the parked worker must release the slot even
/// when the client timed out or disconnected before admission.
pub(super) fn claim(queued: QueuedRequest) -> Option<RequestData> {
    let data = take_over(queued)?;
    record_wait(&data);
    Some(data)
}

/// [`claim`] for a worker that may run others first: its wait is not over.
pub(super) fn take_over(queued: QueuedRequest) -> Option<RequestData> {
    queue_slot_freed();
    if let Some((deadline, ack)) = queued.admission {
        if tokio::time::Instant::now() >= deadline || ack.send(()).is_err() {
            return None;
        }
    }
    Some(queued.data)
}

/// How long the request waited for a worker, for whoever reads the metrics.
pub(super) fn record_wait(data: &RequestData) {
    if let Some(start) = data.enqueued_at {
        if crate::metrics::metrics_enabled() && data.path != "/up" {
            crate::metrics::Metrics::global().record_http_queue(start.elapsed());
        }
    }
}

pub(super) async fn send_to_queue(
    request_tx: &WorkerSender,
    data: QueuedRequest,
) -> Result<(), EarlyResponse> {
    match request_tx.try_send(data) {
        Ok(()) => Ok(()),
        Err(refused) => Box::pin(wait_for_room(request_tx, refused)).await,
    }
}

/// Send again what the queue `refused`, once a worker has taken another off it.
async fn wait_for_room(
    request_tx: &WorkerSender,
    refused: crossbeam_channel::TrySendError<QueuedRequest>,
) -> Result<(), EarlyResponse> {
    // Non-blocking send: try_send, and await room when the queue is full.
    // Blocking send() here would deadlock under high concurrency because:
    // - Full queues block tokio worker threads on send()
    // - Workers' Handle::block_on() futures need the tokio I/O driver to complete
    // - Blocked tokio threads can't drive the I/O driver → permanent deadlock
    //
    // The wait used to be a 1 ms sleep-and-retry loop: under sustained
    // overload every queued request woke a thousand times a second to find the
    // queue still full. It now parks on `QUEUE_SPACE`, which a worker signals
    // per dequeue (`queue_slot_freed`).
    let mut data = match refused {
        crossbeam_channel::TrySendError::Full(returned) => returned,
        crossbeam_channel::TrySendError::Disconnected(_) => return Err(queue_busy_response()),
    };

    let deadline = data
        .admission
        .as_ref()
        .map(|(deadline, _)| *deadline)
        .unwrap_or_else(|| {
            tokio::time::Instant::now()
                + Duration::from_secs(server_constants::REQUEST_TIMEOUT_SECS)
        });
    let space = QUEUE_SPACE.read(|space| space.clone());
    let _waiting = QueueWaiter::register();
    loop {
        // Register interest *before* the retry: a slot freed between a failed
        // `try_send` and the wait then still reaches this waiter (or leaves a
        // permit that completes the wait at once). The fence is this side of
        // the handshake described on `queue_slot_freed`.
        let notified = space.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);

        match request_tx.try_send(data) {
            Ok(()) => return Ok(()),
            Err(crossbeam_channel::TrySendError::Full(returned)) => data = returned,
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                return Err(queue_busy_response())
            }
        }

        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(queue_busy_response());
        }
        // The signal is the wakeup; the recheck interval is only a floor on
        // how stale a missed one could leave this wait. A woken waiter whose
        // slot was taken by a newer arrival simply waits again. Dropping a
        // `Notified` that was signalled but not yet polled passes the wakeup
        // on to the next waiter (tokio forwards `notify_one`), so a timeout
        // racing a signal loses nothing either.
        let wake_by = std::cmp::min(
            deadline,
            now + Duration::from_millis(server_constants::QUEUE_SPACE_RECHECK_MS),
        );
        let _ = Box::pin(tokio::time::timeout_at(wake_by, notified)).await;
    }
}

/// A clock that ticks once a second, for a wait every request makes and next to
/// none reaches the end of.
///
/// A timer of its own would have each request take the lock of tokio's timers
/// (~5% CPU in `perf` on `/json` at 400k+ req/s) and read the time twice. Here
/// the cores share one number, written once a second, and a waiter registers on
/// the bell of its thread: no memory that another core writes meanwhile.
struct TickClock {
    seconds: OwnLines<AtomicU64>,
    bells: [OwnLines<tokio::sync::Notify>; BELLS],
}

/// Threads beyond this many share a bell, which only costs them the odd wait
/// for its lock.
const BELLS: usize = 256;

impl TickClock {
    const fn new() -> Self {
        TickClock {
            seconds: OwnLines(AtomicU64::new(0)),
            bells: [const { OwnLines(tokio::sync::Notify::const_new()) }; BELLS],
        }
    }

    /// The clock of the process, or `None` when its thread did not start.
    fn running() -> Option<&'static TickClock> {
        static CLOCK: TickClock = TickClock::new();
        static STARTED: OnceLock<bool> = OnceLock::new();
        let started = *STARTED.get_or_init(|| {
            std::thread::Builder::new()
                .name("soli-seconds".to_string())
                .spawn(|| loop {
                    std::thread::sleep(Duration::from_secs(1));
                    CLOCK.tick();
                })
                .is_ok()
        });
        started.then_some(&CLOCK)
    }

    fn tick(&self) {
        self.seconds.0.fetch_add(1, Ordering::Release);
        for bell in &self.bells {
            bell.0.notify_waiters();
        }
    }

    /// Done once `seconds` have passed, and up to one more.
    async fn after(&self, seconds: u64) {
        let now = || self.seconds.0.load(Ordering::Acquire);
        // The second under way is not a whole one.
        let due = now() + seconds + 1;
        let bell = &self.bells[thread_number() % BELLS].0;
        loop {
            // Made before the clock is read, so a tick in between still rings.
            let rung = bell.notified();
            if now() >= due {
                return;
            }
            rung.await;
        }
    }
}

async fn wait_worker_deadline(seconds: u64) {
    match TickClock::running() {
        Some(clock) => clock.after(seconds).await,
        None => Box::pin(tokio::time::sleep(Duration::from_secs(seconds))).await,
    }
}

/// Wait for the worker's reply, or the response to send instead.
///
/// Bounded by `RESPONSE_WAIT_TIMEOUT_SECS`. The worker
/// reply is otherwise awaited with no timeout: a worker parked in a
/// blocking DB/HTTP call or a lock would hang this request forever
/// ("pending" in the browser, system idle). On timeout we free the
/// connection with a 504 and log which route stalled. Dropping
/// `response_rx` here is safe — the worker's reply send is a discarded
/// `let _ = ...send(...)`, so it won't panic on a closed receiver.
pub(super) async fn await_worker(
    response_rx: oneshot::Receiver<WorkerResponse>,
    method: &str,
    path: &str,
) -> Result<WorkerResponse, EarlyResponse> {
    let waited = tokio::select! {
        biased;
        res = response_rx => Ok(res),
        () = wait_worker_deadline(server_constants::RESPONSE_WAIT_TIMEOUT_SECS) => Err(()),
    };
    match waited {
        Ok(Ok(worker_response)) => Ok(worker_response),
        Err(_) => {
            crate::metrics::Metrics::global()
                .http_worker_timeouts_total
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            eprintln!(
                "[WARN] layer=lang_serve method={} path={} timeout_secs={} \
                 worker response timed out; returning 504",
                method,
                path,
                server_constants::RESPONSE_WAIT_TIMEOUT_SECS,
            );
            Err(Box::new(
                Response::builder()
                    .status(StatusCode::GATEWAY_TIMEOUT)
                    .header("Server", "soliMVC")
                    .body(full(Bytes::from("Gateway Timeout")))
                    .unwrap(),
            ))
        }
        Ok(Err(_)) => Err(Box::new(
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .body(full(Bytes::from("Internal Server Error")))
                .unwrap(),
        )),
    }
}

pub(super) fn internal_error() -> Response<ResponseBody> {
    finish_response(
        Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header("Server", "soliMVC"),
        Bytes::from_static(b"Internal Server Error"),
    )
}

/// Whether [`assemble`] has a long body to compress on a thread that reads
/// connections and cannot be stood in for meanwhile.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn takes_long(worker_response: &WorkerResponse) -> bool {
    let WorkerResponse::Buffered(data) = worker_response else {
        return false;
    };
    compression::holds_its_runtime(&data.body)
        && compression::settings().is_some_and(|settings| {
            compression::compressible(data.status, &data.headers, data.body.len(), settings)
        })
}

/// [`assemble`] with gzip, away from the thread that reads the other
/// connections.
#[cfg(not(target_arch = "wasm32"))]
pub(super) async fn assemble_apart(
    worker_response: WorkerResponse,
    if_none_match: Option<String>,
    is_prefetch: bool,
    dev_mode: bool,
    live_reload: bool,
) -> Response<ResponseBody> {
    tokio::task::spawn_blocking(move || {
        assemble(
            worker_response,
            if_none_match.as_deref(),
            is_prefetch,
            dev_mode,
            live_reload,
            true,
        )
    })
    .await
    .unwrap_or_else(|e| {
        eprintln!("[serve] an answer could not be compressed: {e}");
        internal_error()
    })
}

/// Turn the worker's reply into the HTTP response.
///
/// `if_none_match`, `is_prefetch` and `accepts_gzip` come from [`Intake`]: the
/// request headers they were read from are the worker's by now. `live_reload`
/// is whether the server has a reload channel at all — the dev-only script
/// injection below is gated on it. With `SOLI_COMPRESS` on, a compressible
/// reply is gzipped when `accepts_gzip`, and carries `Vary: Accept-Encoding`
/// either way (see [`super::compression`]).
pub(super) fn assemble(
    worker_response: WorkerResponse,
    if_none_match: Option<&str>,
    is_prefetch: bool,
    dev_mode: bool,
    live_reload: bool,
    accepts_gzip: bool,
) -> Response<ResponseBody> {
    // Streaming responses (SSE / chunked) bypass the buffered path
    // entirely: build a chunked body fed by the worker's channel.
    let resp_data = match worker_response {
        WorkerResponse::Stream {
            status,
            headers,
            rx,
        } => {
            let stream = tokio_stream::wrappers::ReceiverStream::new(rx)
                .map(|chunk| Ok::<_, std::io::Error>(hyper::body::Frame::data(Bytes::from(chunk))));
            let body = BodyExt::boxed(StreamBody::new(stream));
            let mut builder = Response::builder()
                .status(StatusCode::from_u16(status).unwrap_or(StatusCode::OK))
                .header("Server", "soliMVC");
            for (key, value) in &headers {
                builder = builder.header(key, value);
            }
            return builder
                .body(body)
                .unwrap_or_else(|_| Response::new(full(Bytes::from("stream init error"))));
        }
        WorkerResponse::Buffered(rd) => rd,
        // Relayed by the async caller before it gets here (it needs an
        // `.await`); reaching this arm is a wiring bug, not a client error.
        WorkerResponse::Blob { .. } => {
            eprintln!("[soli] blob stream response reached assemble(); replying 500");
            return internal_error();
        }
    };
    // Conditional-GET short-circuit: if the controller produced an
    // ETag matching the browser's If-None-Match, return 304 with
    // just the validator headers. Enables the hover-prefetch feature
    // to deliver "instant navigation" — the body is already in the
    // prefetched-resources cache; revalidation costs one tiny round
    // trip instead of re-sending tens of KB of HTML.
    //
    // Skipped in --dev: the dev bar is injected after the ETag is
    // computed, so a 304 would replay an HTML snapshot with stale
    // bar contents (old timings, old query log, old req counter).
    if !dev_mode && resp_data.status == 200 {
        if let Some(client_etag) = if_none_match {
            if let Some(server_etag) = resp_data.headers.iter().find_map(|(k, v)| {
                if k.eq_ignore_ascii_case("etag") {
                    Some(v.as_str())
                } else {
                    None
                }
            }) {
                if super::blob_stream::if_none_match_hits(client_etag, server_etag) {
                    let mut b304 = Response::builder()
                        .status(StatusCode::NOT_MODIFIED)
                        .header("Server", "soliMVC");
                    // The `Vary` the 200 would have carried (see below).
                    let compressible = compression::settings().is_some_and(|s| {
                        compression::compressible(
                            resp_data.status,
                            &resp_data.headers,
                            resp_data.body.len(),
                            s,
                        )
                    });
                    // RFC 7232 §4.1: 304 MUST include the ETag it validated
                    // against and SHOULD include Cache-Control so the
                    // browser knows the freshness semantics for the next
                    // reuse. `Set-Cookie` too: it is not about the
                    // representation, and an action that wrote to the session
                    // (the whole of it, under the cookie driver) did so
                    // whether or not the page changed.
                    for (key, value) in &resp_data.headers {
                        if compressible
                            && accepts_gzip
                            && key.eq_ignore_ascii_case("etag")
                            && !value.starts_with("W/")
                        {
                            b304 = add_header_checked(b304, key, &format!("W/{value}"));
                        } else if key.eq_ignore_ascii_case("etag")
                            || key.eq_ignore_ascii_case("set-cookie")
                            || key.eq_ignore_ascii_case("cache-control")
                            || key.eq_ignore_ascii_case("vary")
                        {
                            b304 = add_header_checked(b304, key.as_str(), value.as_str());
                        }
                    }
                    let varies = resp_data.headers.iter().any(|(k, v)| {
                        k.eq_ignore_ascii_case("vary") && compression::varies_on_encoding(v)
                    });
                    if compressible && !varies {
                        b304 = b304.header("Vary", "Accept-Encoding");
                    }
                    return finish_response(b304, Bytes::new());
                }
            }
        }
    }

    // For a speculative prefetch of an HTML page, swap the page's
    // `private, no-cache` for a short `private, max-age=N` so the click
    // serves the prefetched bytes straight from the browser cache — no
    // conditional GET, so a CDN that won't relay a 304 (Cloudflare et
    // al.) can't break instant navigation. The ETag still rides along
    // for revalidation once the window lapses.
    // An application that said `no-store` meant it: a prefetched copy of a
    // sensitive page must not sit in the browser cache, readable after
    // sign-out on a shared machine.
    let app_forbids_storing = resp_data.headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("cache-control") && v.to_ascii_lowercase().contains("no-store")
    });
    let prefetch_cache_control = if is_prefetch
        && !app_forbids_storing
        && resp_data
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.contains("text/html"))
    {
        Some(crate::serve::prefetch::prefetch_cache_control())
    } else {
        None
    };

    let no_inject = resp_data
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case(NO_INJECT_HEADER));

    // Inject live reload script for HTML responses (only in dev mode).
    // HTML is UTF-8, so we can safely view the body as &str for injection.
    // Binary responses (images/files) skip this path via the content-type guard.
    let body: Bytes = if live_reload && !no_inject {
        let is_html = resp_data
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.contains("text/html"));
        if is_html {
            match std::str::from_utf8(&resp_data.body) {
                Ok(html) => live_reload::inject_live_reload_script(html).into(),
                Err(_) => resp_data.body,
            }
        } else {
            resp_data.body
        }
    } else {
        resp_data.body
    };

    // Compression, last: it encodes the body the client will get. A failure
    // to compress sends the body as it is.
    let compression = compression::settings()
        .filter(|s| compression::compressible(resp_data.status, &resp_data.headers, body.len(), s));
    let (body, gzipped) = match compression {
        Some(settings) if accepts_gzip => match compression::gzip(&body, settings) {
            Ok(gz) => (gz, true),
            Err(e) => {
                eprintln!("[soli] gzip failed, sending the body uncompressed: {e}");
                (body, false)
            }
        },
        _ => (body, false),
    };

    let mut response = Response::new(full(body));
    *response.status_mut() = StatusCode::from_u16(resp_data.status).unwrap_or(StatusCode::OK);
    let headers = response.headers_mut();
    // `Server` first, and the two that compression may add.
    let shared = resp_data.shared.as_deref().unwrap_or_default();
    headers.reserve(resp_data.headers.len().min(64) + shared.len() + 3);
    headers.insert(header::SERVER, HeaderValue::from_static("soliMVC"));
    let mut varies = compression.is_none();
    for (key, mut value) in resp_data.headers {
        if key.eq_ignore_ascii_case(NO_INJECT_HEADER) {
            continue;
        }
        if let Some(ref cache_control) = prefetch_cache_control {
            if key.eq_ignore_ascii_case("cache-control") {
                value = cache_control.clone();
            }
        }
        if compression.is_some() && !varies && key.eq_ignore_ascii_case("vary") {
            varies = true;
            if !compression::varies_on_encoding(&value) {
                value.push_str(", Accept-Encoding");
            }
        }
        if gzipped {
            // The length is the compressed body's, which hyper sets.
            if key.eq_ignore_ascii_case("content-length") {
                continue;
            }
            // Another representation: a strong validator becomes weak.
            if key.eq_ignore_ascii_case("etag") && !value.starts_with("W/") {
                value.insert_str(0, "W/");
            }
        }
        append_header_checked(headers, &key, value);
    }
    // ignored: past thirty-two thousand headers, the rest are not sent
    let mut add = |name, value| drop(headers.try_append(name, value));
    for (name, value) in shared {
        add(name.clone(), value.clone());
    }
    if !varies {
        add(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if gzipped {
        add(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    response
}

#[cfg(test)]
mod read_body_tests {
    use super::*;
    use crate::interpreter::builtins::body_limit::BUDGET_LOCK;
    use futures_util::stream;
    use hyper::body::Frame;

    type FrameResult = Result<Frame<Bytes>, std::convert::Infallible>;

    fn frames(chunks: &[&'static str]) -> Vec<FrameResult> {
        chunks
            .iter()
            .map(|c| Ok(Frame::data(Bytes::from_static(c.as_bytes()))))
            .collect()
    }

    /// Run `read_body` on a private runtime while holding the budget lock:
    /// the in-flight counter is process-global, and the lock must not be held
    /// across an `.await`.
    fn read<B>(body: B, max_body: usize, idle: Duration) -> (Result<Bytes, BodyReadError>, usize)
    where
        B: hyper::body::Body<Data = Bytes> + Unpin,
    {
        let _serial = BUDGET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("test runtime");
        let mut reservation = BodyReservation::try_acquire(4).expect("tiny first slice");
        let outcome = runtime.block_on(read_body(
            body,
            max_body,
            &mut reservation,
            idle,
            Duration::from_secs(30),
        ));
        (outcome, reservation.bytes())
    }

    /// A chunked body is reassembled in order, and the budget it holds tracks
    /// what actually arrived rather than the per-request cap.
    #[test]
    fn a_chunked_body_is_charged_for_what_arrives() {
        let body = StreamBody::new(stream::iter(frames(&["hello ", "chunked ", "world"])));
        let (outcome, reserved) = read(body, 1024, Duration::from_secs(5));
        let bytes = outcome.expect("body reads");
        assert_eq!(&bytes[..], b"hello chunked world");
        assert_eq!(reserved, bytes.len());
    }

    /// What is held once the body is in is its size, not the slice claimed
    /// before it came; an empty body holds nothing.
    #[test]
    fn a_small_body_gives_back_what_it_did_not_use() {
        for (chunks, size) in [(&["ok"][..], 2), (&[][..], 0)] {
            let body = StreamBody::new(stream::iter(frames(chunks)));
            let (outcome, reserved) = read(body, 1024, Duration::from_secs(5));
            assert_eq!(outcome.expect("body reads").len(), size);
            assert_eq!(reserved, size);
        }
    }

    #[test]
    fn a_body_of_unknown_length_claims_little_before_it_comes() {
        assert_eq!(first_slice(None, 8 << 20), CHUNKED_BODY_RESERVATION);
        assert_eq!(first_slice(Some(2), 8 << 20), 2);
        assert_eq!(
            first_slice(Some(5 << 20), 8 << 20),
            INITIAL_BODY_RESERVATION
        );
        assert_eq!(first_slice(None, 10), 10);
    }

    fn gzipped(bytes: &[u8]) -> std::io::Result<Bytes> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(bytes)?;
        Ok(Bytes::from(encoder.finish()?))
    }

    /// Many small bodies inflating at once hold no more than the budget, the
    /// others are told to come back, and everything is returned (#1368).
    #[test]
    fn concurrent_gzip_bodies_stay_within_the_budget() -> std::io::Result<()> {
        use crate::interpreter::builtins::body_limit::{
            inflight_body_bytes, max_body_budget_per_ip,
        };
        let _serial = BUDGET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let before = inflight_body_bytes();
        let client: std::net::IpAddr = std::net::Ipv4Addr::new(198, 51, 100, 68).into();
        let share = max_body_budget_per_ip();
        // Four of them fill the client's share; sixteen are sent.
        let size = share / 5;
        let wire = gzipped(&vec![0u8; size])?;
        assert!(wire.len() * 100 < size, "a bomb is small on the wire");
        let start = std::sync::Barrier::new(16);
        let outcomes: Vec<_> = std::thread::scope(|scope| {
            let running: Vec<_> = (0..16)
                .map(|_| {
                    let (wire, start) = (wire.clone(), &start);
                    scope.spawn(move || {
                        let held = BodyReservation::try_acquire_for(wire.len(), Some(client));
                        start.wait();
                        // Kept until every other is done, as a queued request is.
                        let outcome = inflate_gzip(wire, size, held);
                        let held = inflight_body_bytes() - before;
                        start.wait();
                        (outcome.map(|(body, _)| body.len()), held)
                    })
                })
                .collect();
            running.into_iter().map(|thread| thread.join()).collect()
        });
        let mut accepted = 0;
        for outcome in outcomes {
            let (outcome, held) =
                outcome.map_err(|_| std::io::Error::other("a thread panicked"))?;
            assert!(held <= share, "{held} bytes held under a share of {share}");
            match outcome {
                Ok(len) => {
                    assert_eq!(len, size);
                    accepted += 1;
                }
                Err(e) => assert_eq!(e, InflateError::Busy),
            }
        }
        assert!(accepted <= 5, "{accepted} accepted at once");
        assert_eq!(inflight_body_bytes(), before);
        Ok(())
    }

    #[test]
    fn a_gzip_body_is_charged_for_its_decoded_size_alone() -> std::io::Result<()> {
        let _serial = BUDGET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let text = vec![b'x'; 300_000];
        let wire = gzipped(&text)?;
        let held = || BodyReservation::try_acquire(wire.len());
        // At the limit it passes, one byte under it is refused.
        let outcome = inflate_gzip(wire.clone(), text.len(), held());
        let Ok((body, Some(reservation))) = outcome else {
            return Err(std::io::Error::other("refused at the limit"));
        };
        assert_eq!(body, text);
        assert!((text.len()..=text.len() * 2).contains(&reservation.bytes()));
        let over = inflate_gzip(wire.clone(), text.len() - 1, held());
        assert_eq!(over.err(), Some(InflateError::TooLarge));
        let garbage = inflate_gzip(Bytes::from_static(b"not gzip"), 100, held());
        assert_eq!(garbage.err(), Some(InflateError::Invalid));
        // An empty body, and several members one after the other.
        assert_eq!(
            inflate_gzip(gzipped(b"")?, 10, None).ok().map(|o| o.0),
            Some(Bytes::new())
        );
        let two = [gzipped(b"one ")?, gzipped(b"two")?].concat();
        assert_eq!(
            inflate_gzip(two.into(), 10, None).ok().map(|o| o.0),
            Some(Bytes::from_static(b"one two"))
        );
        Ok(())
    }

    /// More than one client may ever hold is 413, not an endless 503.
    #[test]
    fn a_gzip_body_no_idle_server_could_hold_is_too_large() -> std::io::Result<()> {
        use crate::interpreter::builtins::body_limit::max_body_budget_per_ip;
        let _serial = BUDGET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let share = max_body_budget_per_ip();
        let client: std::net::IpAddr = std::net::Ipv4Addr::new(198, 51, 100, 69).into();
        let wire = gzipped(&vec![0u8; share + 1])?;
        let held = BodyReservation::try_acquire_for(wire.len(), Some(client));
        assert_eq!(
            inflate_gzip(wire, usize::MAX, held).err(),
            Some(InflateError::TooLarge)
        );
        Ok(())
    }

    #[test]
    fn a_body_over_the_cap_is_refused_mid_stream() {
        let body = StreamBody::new(stream::iter(frames(&["0123456789", "0123456789"])));
        let (outcome, _) = read(body, 15, Duration::from_secs(5));
        assert_eq!(outcome.unwrap_err(), BodyReadError::TooLarge);
    }

    /// A body that stops sending is dropped after the idle timeout, well
    /// before the total one.
    #[test]
    fn a_stalled_body_times_out_on_the_idle_clock() {
        let body = StreamBody::new(
            stream::iter(frames(&["partial"])).chain(stream::pending::<FrameResult>()),
        );
        let started = web_time::Instant::now();
        let (outcome, _) = read(body, 1024, Duration::from_millis(50));
        assert_eq!(outcome.unwrap_err(), BodyReadError::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}

#[cfg(test)]
pub(super) mod enqueue_tests {
    use super::*;
    use crate::serve::worker_pool::WorkerQueues;

    pub(in crate::serve) fn request_data() -> RequestData {
        let (response_tx, _rx) = oneshot::channel();
        RequestData {
            method: Cow::Borrowed("POST"),
            path: "/queued".into(),
            query: Vec::new(),
            headers: hyper::HeaderMap::new(),
            body: SoliStr::new(),
            raw_body: None,
            raw_query: None,
            body_reservation: None,
            multipart_form: None,
            multipart_files: None,
            peer: crate::serve::Peer::named("127.0.0.1"),
            over_tls: false,
            enqueued_at: None,
            replay: false,
            file_template: None,
            response_tx,
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("test runtime")
    }

    #[test]
    fn http_queue_timeout_covers_both_queued_and_waiting_for_space() {
        let queues = WorkerQueues::new(1, 1);
        let sender = queues.get_sender(Some(Duration::from_millis(10)));
        let receiver = queues.get_receiver(0);
        runtime().block_on(async {
            for _ in 0..2 {
                let response = enqueue(&sender, request_data())
                    .await
                    .expect_err("worker busy");
                assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(response.headers()["retry-after"], "1");
                assert_eq!(response.headers()["cache-control"], "no-store");
                assert_eq!(sender.queue_stats(), (1, 1));
            }
            assert!(claim(receiver.try_recv().unwrap()).is_none());
            assert!(receiver.is_empty());
        });
    }

    #[test]
    fn http_queue_claim_requires_a_live_waiter_and_unexpired_deadline() {
        for (expired, cancelled) in [(true, false), (false, true), (false, false)] {
            let (ack, mut accepted) = oneshot::channel();
            if cancelled {
                accepted.close();
            }
            let deadline =
                tokio::time::Instant::now() + Duration::from_secs(if expired { 0 } else { 10 });
            let request = claim(QueuedRequest {
                data: request_data(),
                admission: Some((deadline, ack)),
            });
            assert_eq!(request.is_some(), !expired && !cancelled);
            accepted.close();
            assert_eq!(accepted.try_recv().is_ok(), request.is_some());
        }
    }

    /// A request that finds the queue full is woken by the worker's dequeue
    /// signal, not by the recheck floor: on a single-threaded runtime the
    /// waiter completes as soon as it is scheduled after the signal, well
    /// inside the recheck interval.
    #[test]
    fn a_full_queue_wakes_the_waiter_when_a_worker_dequeues() {
        let queues = WorkerQueues::new(1, 1);
        let sender = queues.get_sender(None);
        let receiver = queues.get_receiver(0);
        runtime().block_on(async move {
            assert!(
                enqueue(&sender, request_data()).await.is_ok(),
                "fills the queue"
            );
            let waiting = {
                let sender = sender.clone();
                tokio::spawn(async move { enqueue(&sender, request_data()).await.is_ok() })
            };
            // Let the waiter find the queue full and park on the signal.
            for _ in 0..4 {
                tokio::task::yield_now().await;
            }
            assert!(!waiting.is_finished(), "the queue is still full");

            // What a worker does: take one off the queue, then signal.
            let _taken = receiver.try_recv().expect("the queued request");
            queue_slot_freed();

            let woke = tokio::time::timeout(
                Duration::from_millis(server_constants::QUEUE_SPACE_RECHECK_MS / 2),
                waiting,
            )
            .await
            .expect("woken by the signal, not the recheck")
            .expect("task ran");
            assert!(woke, "the waiter's request went into the freed slot");
            assert!(receiver.try_recv().is_ok());
        });
    }

    /// A queue nobody drains any more answers 503 at once rather than waiting
    /// out the timeout.
    #[test]
    fn a_disconnected_queue_is_refused_immediately() {
        let queues = WorkerQueues::new(1, 1);
        let sender = queues.get_sender(None);
        drop(queues); // the last receiver
        let refused = runtime().block_on(enqueue(&sender, request_data()));
        let response = refused.expect_err("nobody is draining");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}

#[cfg(test)]
mod forwarded_client_ip_tests {
    use super::*;
    use crate::interpreter::builtins::trust_proxy::TRUST_PROXY_ENABLED;
    use crate::serve::tenant;

    fn forwarded(value: &str) -> hyper::header::HeaderMap {
        let mut headers = hyper::header::HeaderMap::new();
        headers.insert("x-forwarded-for", value.parse().unwrap());
        headers
    }

    /// Run in a tenant of its own, so flipping trust-proxy here cannot race
    /// another test reading the primary tenant's flag.
    fn with_trust_proxy<R>(on: bool, f: impl FnOnce() -> R) -> R {
        let id = tenant::register(std::env::temp_dir());
        tenant::scoped(id, || {
            TRUST_PROXY_ENABLED.write(|enabled| *enabled = on);
            f()
        })
    }

    #[test]
    fn without_trust_proxy_the_peer_is_the_client() {
        let peer: std::net::IpAddr = "192.0.2.1".parse().unwrap();
        let client = with_trust_proxy(false, || {
            forwarded_client_ip(peer, &forwarded("203.0.113.9"))
        });
        assert_eq!(client, peer, "a spoofed header must not pick the bucket");
    }

    #[test]
    fn behind_a_trusted_proxy_the_rightmost_forwarded_entry_is_the_client() {
        let peer: std::net::IpAddr = "10.0.0.2".parse().unwrap();
        let (client, garbage, absent) = with_trust_proxy(true, || {
            (
                forwarded_client_ip(peer, &forwarded("1.1.1.1, 203.0.113.9 ")),
                forwarded_client_ip(peer, &forwarded("not-an-ip")),
                forwarded_client_ip(peer, &hyper::header::HeaderMap::new()),
            )
        });
        assert_eq!(client, "203.0.113.9".parse::<std::net::IpAddr>().unwrap());
        assert_eq!(garbage, peer);
        assert_eq!(absent, peer);

        // The proxy appended a line of its own: the first is the client's.
        let mut two_lines = forwarded("1.1.1.1");
        two_lines.append(
            "x-forwarded-for",
            hyper::header::HeaderValue::from_static("203.0.113.9"),
        );
        let client = with_trust_proxy(true, || forwarded_client_ip(peer, &two_lines));
        assert_eq!(client, std::net::Ipv4Addr::new(203, 0, 113, 9));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tick_clock_ends_a_wait_after_that_many_whole_seconds() {
        static CLOCK: TickClock = TickClock::new();
        let mut wait = Box::pin(CLOCK.after(2));
        // The first tick ends the second that was under way.
        for _ in 0..3 {
            assert!((&mut wait).now_or_never().is_none());
            CLOCK.tick();
        }
        assert!(wait.now_or_never().is_some());
    }

    #[test]
    fn a_tick_rings_the_bell_of_every_thread() {
        static CLOCK: TickClock = TickClock::new();
        let waits: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    let mut wait = Box::pin(CLOCK.after(0));
                    assert!((&mut wait).now_or_never().is_none());
                    wait
                })
                .join()
            })
            .collect();
        CLOCK.tick();
        for wait in waits {
            assert!(wait.is_ok_and(|wait| wait.now_or_never().is_some()));
        }
    }

    #[tokio::test]
    async fn the_clock_of_the_process_ticks() {
        assert!(TickClock::running().is_some());
        let asked = Instant::now();
        wait_worker_deadline(0).await;
        assert!(asked.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn a_reply_keeps_its_headers_in_order_and_drops_what_is_not_one() {
        let sent = [
            ("Set-Cookie", "a=1"),
            ("X-Of-The-App", "one"),
            ("not a name", "x"),
            ("X-Split", "one\r\ntwo: 2"),
            ("set-cookie", "b=2"),
            ("Server", "of the app"),
        ];
        let response = assemble(
            buffered(299, &sent, "body"),
            None,
            false,
            false,
            false,
            false,
        );
        assert_eq!(response.status(), 299);
        let headers: Vec<_> = response
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_bytes()))
            .collect();
        assert_eq!(
            headers,
            [
                ("server", &b"soliMVC"[..]),
                ("server", b"of the app"),
                ("set-cookie", b"a=1"),
                ("set-cookie", b"b=2"),
                ("x-of-the-app", b"one"),
            ]
        );
    }

    /// What the application sets itself goes first, as when the security
    /// headers were appended to its own; the encoding's two go last.
    #[test]
    fn the_shared_headers_follow_the_applications_own() {
        compression_on();
        let mut reply = buffered(
            200,
            &[
                ("Content-Type", "text/html"),
                ("X-Frame-Options", "SAMEORIGIN"),
            ],
            &"<p>campfire</p>".repeat(40),
        );
        if let WorkerResponse::Buffered(data) = &mut reply {
            let value = HeaderValue::from_static;
            data.shared = Some(
                [
                    (header::X_FRAME_OPTIONS, value("DENY")),
                    (header::REFERRER_POLICY, value("no-referrer")),
                ]
                .into(),
            );
        }
        let response = assemble(reply, None, false, false, false, true);
        let headers: Vec<_> = response
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_bytes()))
            .collect();
        assert_eq!(
            headers,
            [
                ("server", &b"soliMVC"[..]),
                ("content-type", b"text/html"),
                ("x-frame-options", b"SAMEORIGIN"),
                ("x-frame-options", b"DENY"),
                ("referrer-policy", b"no-referrer"),
                ("vary", b"Accept-Encoding"),
                ("content-encoding", b"gzip"),
            ]
        );
    }

    #[test]
    fn text_body_preserves_utf8_and_replaces_invalid_sequences() {
        let (text, raw) = decode_body(Bytes::from_static("é!".as_bytes()));
        assert_eq!((text.as_str(), raw), ("é!", None));
        let sent = Bytes::from_static(b"\xc3\xa9\xff!");
        let (text, raw) = decode_body(sent.clone());
        assert_eq!((text.as_str(), raw), ("é�!", Some(sent)));
    }
    use futures_util::FutureExt;
    use http_body_util::BodyExt;

    fn buffered(status: u16, headers: &[(&str, &str)], body: &str) -> WorkerResponse {
        WorkerResponse::Buffered(super::super::ResponseData {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: Bytes::copy_from_slice(body.as_bytes()),
            shared: None,
        })
    }

    fn header_of(response: &Response<ResponseBody>, name: &str) -> Option<String> {
        response
            .headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
    }

    fn compression_on() {
        compression::set_for_test(Some(compression::Settings {
            level: 6,
            min_bytes: 64,
            cache_bytes: 1 << 20,
        }));
    }

    async fn gunzipped(response: Response<ResponseBody>) -> String {
        use std::io::Read;
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let mut out = String::new();
        flate2::read::GzDecoder::new(&bytes[..])
            .read_to_string(&mut out)
            .unwrap();
        out
    }

    /// `SOLI_COMPRESS=gzip`: a page is gzipped for a client that takes it, its
    /// strong ETag turns weak, and its own Content-Length gives way.
    #[tokio::test]
    async fn a_compressible_reply_is_gzipped_when_the_client_accepts_it() {
        compression_on();
        let page = "<p>campfire</p>".repeat(40);
        let response = assemble(
            buffered(
                200,
                &[
                    ("Content-Type", "text/html; charset=utf-8"),
                    ("ETag", "\"p1\""),
                    ("Content-Length", "600"),
                ],
                &page,
            ),
            None,
            false,
            false,
            false,
            true,
        );
        assert_eq!(
            header_of(&response, "content-encoding").as_deref(),
            Some("gzip")
        );
        assert_eq!(
            header_of(&response, "vary").as_deref(),
            Some("Accept-Encoding")
        );
        assert_eq!(header_of(&response, "etag").as_deref(), Some("W/\"p1\""));
        assert_ne!(
            header_of(&response, "content-length").as_deref(),
            Some("600")
        );
        assert_eq!(gunzipped(response).await, page);
    }

    /// A client that does not take gzip gets the body as it is, still marked
    /// as varying on Accept-Encoding, with an existing Vary extended.
    #[tokio::test]
    async fn an_identity_reply_still_varies_on_accept_encoding() {
        compression_on();
        let page = "<p>campfire</p>".repeat(40);
        let response = assemble(
            buffered(
                200,
                &[
                    ("Content-Type", "text/html"),
                    ("Vary", "Origin"),
                    ("ETag", "\"p1\""),
                ],
                &page,
            ),
            None,
            false,
            false,
            false,
            false,
        );
        assert_eq!(header_of(&response, "content-encoding"), None);
        assert_eq!(
            header_of(&response, "vary").as_deref(),
            Some("Origin, Accept-Encoding")
        );
        assert_eq!(header_of(&response, "etag").as_deref(), Some("\"p1\""));
        assert_eq!(body_of(response).await, page);
    }

    /// Small bodies, binary types and already-encoded bodies are left alone.
    #[tokio::test]
    async fn small_binary_or_encoded_replies_are_not_compressed() {
        compression_on();
        let big = "x".repeat(500);
        for (headers, body) in [
            (vec![("Content-Type", "text/html")], "tiny"),
            (vec![("Content-Type", "image/png")], big.as_str()),
            (
                vec![("Content-Type", "text/html"), ("Content-Encoding", "br")],
                big.as_str(),
            ),
        ] {
            let response = assemble(
                buffered(200, &headers, body),
                None,
                false,
                false,
                false,
                true,
            );
            assert_eq!(
                header_of(&response, "content-encoding").as_deref(),
                headers
                    .iter()
                    .find(|(k, _)| *k == "Content-Encoding")
                    .map(|(_, v)| *v)
            );
            assert_eq!(header_of(&response, "vary"), None);
        }
    }

    #[test]
    fn revalidation_uses_the_selected_representations_etag() {
        compression_on();
        let body = "page".repeat(100);
        for (gzip, stored, expected) in [
            (true, "\"v1\"", "W/\"v1\""),
            (false, "\"v1\"", "\"v1\""),
            (true, "W/\"v1\"", "W/\"v1\""),
        ] {
            let response = assemble(
                buffered(
                    200,
                    &[("Content-Type", "text/html"), ("ETag", stored)],
                    &body,
                ),
                Some("W/\"v1\""),
                false,
                false,
                false,
                gzip,
            );
            assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
            assert_eq!(header_of(&response, "etag").as_deref(), Some(expected));
        }
    }

    /// The 304 for a compressible page carries the Vary its 200 would have.
    #[tokio::test]
    async fn a_304_keeps_the_vary_of_a_compressible_page() {
        compression_on();
        let page = "<p>campfire</p>".repeat(40);
        let response = assemble(
            buffered(
                200,
                &[("Content-Type", "text/html"), ("ETag", "\"p1\"")],
                &page,
            ),
            Some("W/\"p1\""),
            false,
            false,
            false,
            true,
        );
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            header_of(&response, "vary").as_deref(),
            Some("Accept-Encoding")
        );
    }

    /// Off (the default), nothing changes.
    #[tokio::test]
    async fn without_soli_compress_nothing_is_encoded() {
        compression::set_for_test(None);
        let page = "<p>campfire</p>".repeat(40);
        let response = assemble(
            buffered(200, &[("Content-Type", "text/html")], &page),
            None,
            false,
            false,
            false,
            true,
        );
        assert_eq!(header_of(&response, "content-encoding"), None);
        assert_eq!(header_of(&response, "vary"), None);
        assert_eq!(body_of(response).await, page);
    }

    async fn body_of(response: Response<ResponseBody>) -> String {
        String::from_utf8(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_buffered_reply_keeps_its_status_headers_and_body() {
        let response = assemble(
            buffered(
                201,
                &[("Content-Type", "text/plain"), ("X-Own", "1")],
                "made",
            ),
            None,
            false,
            false,
            false,
            false,
        );
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(header_of(&response, "server").as_deref(), Some("soliMVC"));
        assert_eq!(header_of(&response, "x-own").as_deref(), Some("1"));
        assert_eq!(body_of(response).await, "made");
    }

    /// RFC 7232 §4.1: the 304 carries the validators and the cookies the action
    /// set, and nothing else — no body, no other header of the 200.
    #[tokio::test]
    async fn a_matching_etag_is_answered_304_with_only_the_validators() {
        let response = assemble(
            buffered(
                200,
                &[
                    ("ETag", "\"v1\""),
                    ("Cache-Control", "private, no-cache"),
                    ("Vary", "Accept-Encoding"),
                    ("Set-Cookie", "session=2"),
                    ("Set-Cookie", "seen=1"),
                    ("Content-Type", "text/html"),
                ],
                "<html><body>big</body></html>",
            ),
            Some("\"v1\""),
            false,
            false,
            false,
            false,
        );
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(header_of(&response, "etag").as_deref(), Some("\"v1\""));
        assert_eq!(
            header_of(&response, "cache-control").as_deref(),
            Some("private, no-cache")
        );
        assert_eq!(
            header_of(&response, "vary").as_deref(),
            Some("Accept-Encoding")
        );
        assert!(header_of(&response, "content-type").is_none());
        let cookies: Vec<_> = response.headers().get_all("set-cookie").iter().collect();
        assert_eq!(cookies, ["session=2", "seen=1"]);
        assert_eq!(body_of(response).await, "");
    }

    #[test]
    fn gzip_negotiation_reads_all_encoding_fields() {
        for (first, second, allowed) in [("*", "gzip;q=0", false), ("br", "gzip", true)] {
            let mut headers = hyper::HeaderMap::new();
            headers.append("accept-encoding", first.parse().unwrap());
            headers.append("accept-encoding", second.parse().unwrap());
            assert_eq!(crate::serve::client_accepts_gzip(&headers), allowed);
        }
    }

    #[test]
    fn revalidation_checks_all_validator_lines_and_quoted_commas() {
        let mut headers = hyper::HeaderMap::new();
        headers.append("if-none-match", "\"stale\"".parse().unwrap());
        headers.append("if-none-match", "W/\"a,b\"".parse().unwrap());
        let validators = crate::serve::if_none_match_list(&headers);
        for client in [validators.as_deref(), Some("*")] {
            let response = assemble(
                buffered(200, &[("ETag", "\"a,b\"")], "body"),
                client,
                false,
                false,
                false,
                false,
            );
            assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        }
    }

    #[test]
    fn matching_etags_do_not_hide_non_ok_statuses() {
        for status in [201, 302, 404, 500] {
            let response = assemble(
                buffered(status, &[("ETag", "\"v1\"")], "body"),
                Some("\"v1\""),
                false,
                false,
                false,
                false,
            );
            assert_eq!(response.status().as_u16(), status);
        }
    }

    /// A proxy in front may weaken either side's validator, so the comparison
    /// strips `W/` from both before comparing.
    #[test]
    fn the_weak_form_of_an_etag_still_validates() {
        for (client, server) in [
            ("W/\"v1\"", "\"v1\""),
            ("\"v1\"", "W/\"v1\""),
            ("W/\"v1\"", "W/\"v1\""),
        ] {
            let response = assemble(
                buffered(200, &[("ETag", server)], "body"),
                Some(client),
                false,
                false,
                false,
                false,
            );
            assert_eq!(
                response.status(),
                StatusCode::NOT_MODIFIED,
                "{client} against {server}"
            );
        }
        let response = assemble(
            buffered(200, &[("ETag", "\"v2\"")], "body"),
            Some("\"v1\""),
            false,
            false,
            false,
            false,
        );
        assert_eq!(response.status(), StatusCode::OK);
    }

    /// Under `--dev` the dev bar is spliced in after the ETag is computed, so
    /// a 304 would send the browser back to an HTML snapshot whose bar shows
    /// the timings of some earlier request.
    #[test]
    fn dev_mode_never_short_circuits_to_304() {
        let response = assemble(
            buffered(200, &[("ETag", "\"v1\"")], "body"),
            Some("\"v1\""),
            false,
            true,
            false,
            false,
        );
        assert_eq!(response.status(), StatusCode::OK);
    }

    /// A speculative prefetch of an HTML page gets a short `max-age` in place
    /// of the page's `no-cache`, so the click is served from the browser
    /// cache without a conditional GET a CDN might not relay.
    #[test]
    fn a_prefetched_html_page_gets_a_cacheable_window() {
        let response = assemble(
            buffered(
                200,
                &[
                    ("Content-Type", "text/html; charset=utf-8"),
                    ("Cache-Control", "private, no-cache"),
                ],
                "<html></html>",
            ),
            None,
            true,
            false,
            false,
            false,
        );
        let cache_control = header_of(&response, "cache-control").unwrap();
        assert_ne!(cache_control, "private, no-cache");
        assert_eq!(
            cache_control,
            crate::serve::prefetch::prefetch_cache_control()
        );
    }

    /// Only HTML: a prefetched JSON endpoint keeps whatever the controller
    /// said about caching.
    #[test]
    fn a_prefetch_of_something_that_is_not_html_is_left_alone() {
        let response = assemble(
            buffered(
                200,
                &[
                    ("Content-Type", "application/json"),
                    ("Cache-Control", "private, no-cache"),
                ],
                "{}",
            ),
            None,
            true,
            false,
            false,
            false,
        );
        assert_eq!(
            header_of(&response, "cache-control").as_deref(),
            Some("private, no-cache")
        );
    }

    /// The marker is an instruction to this function, not something a client
    /// should ever see.
    #[tokio::test]
    async fn the_no_inject_marker_suppresses_the_splice_and_never_ships() {
        let response = assemble(
            buffered(
                200,
                &[("Content-Type", "text/html"), (NO_INJECT_HEADER, "1")],
                "<html><body>compiled in</body></html>",
            ),
            None,
            false,
            true,
            true,
            false,
        );
        assert!(header_of(&response, NO_INJECT_HEADER).is_none());
        assert_eq!(
            body_of(response).await,
            "<html><body>compiled in</body></html>"
        );
    }

    #[tokio::test]
    async fn live_reload_splices_html_and_only_html() {
        let html = assemble(
            buffered(
                200,
                &[("Content-Type", "text/html")],
                "<html><body>x</body></html>",
            ),
            None,
            false,
            true,
            true,
            false,
        );
        let spliced = body_of(html).await;
        assert!(spliced.starts_with("<html><body>x"), "{spliced}");
        assert!(spliced.ends_with("</body></html>"), "{spliced}");
        assert!(spliced.contains("<script"), "{spliced}");

        let json = assemble(
            buffered(200, &[("Content-Type", "application/json")], "{\"a\":1}"),
            None,
            false,
            true,
            true,
            false,
        );
        assert_eq!(body_of(json).await, "{\"a\":1}");

        let off = assemble(
            buffered(
                200,
                &[("Content-Type", "text/html")],
                "<html><body>x</body></html>",
            ),
            None,
            false,
            true,
            false,
            false,
        );
        assert_eq!(body_of(off).await, "<html><body>x</body></html>");
    }
}

#[cfg(test)]
mod inflate_tests {
    use super::*;
    use std::io::Write;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn decoded(data: impl Into<Bytes>, limit: usize) -> Result<Bytes, InflateError> {
        inflate_gzip(data.into(), limit, None).map(|(body, _)| body)
    }

    #[test]
    fn a_gzip_body_decodes_to_its_bytes() {
        let json = "{\"clients\":[{\"raisonSociale\":\"MÉTALLIQUE\"}]}";
        let inflated = decoded(gzip(json.as_bytes()), 1024).unwrap();
        assert_eq!(&inflated[..], json.as_bytes());
    }

    #[test]
    fn two_members_decode_as_one_body() {
        let mut both = gzip(b"abc");
        both.extend(gzip(b"def"));
        assert_eq!(&decoded(both, 1024).unwrap()[..], b"abcdef");
    }

    #[test]
    fn a_body_past_the_inflated_cap_is_refused() {
        let big = vec![b'a'; 10_000];
        assert_eq!(decoded(gzip(&big), 9_999), Err(InflateError::TooLarge));
        assert_eq!(decoded(gzip(&big), 10_000).unwrap().len(), 10_000);
    }

    #[test]
    fn bytes_that_are_not_gzip_are_refused() {
        assert_eq!(
            decoded(&b"not gzip at all"[..], 1024),
            Err(InflateError::Invalid)
        );
    }

    #[test]
    fn only_a_lone_gzip_coding_is_decoded() {
        assert!(is_gzip_coding("gzip"));
        assert!(is_gzip_coding(" GZIP "));
        assert!(is_gzip_coding("x-gzip"));
        assert!(!is_gzip_coding("br"));
        assert!(!is_gzip_coding("gzip, br"));
    }
}
