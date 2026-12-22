//! HTTP built-in class for SoliLang.
//!
//! Provides the HTTP class with static methods for making HTTP requests:
//! - HTTP.get(url, options?) -> Future<String>
//! - HTTP.post(url, body, options?) -> Future<String>
//! - HTTP.put(url, body, options?) -> Future<String>
//! - HTTP.delete(url, options?) -> Future<String>
//! - HTTP.patch(url, body, options?) -> Future<String>
//! - HTTP.head(url, options?) -> Future<String>
//! - HTTP.get_json(url) -> Future<Value>
//! - HTTP.post_json(url, data) -> Future<Value>
//! - HTTP.put_json(url, data) -> Future<Value>
//! - HTTP.patch_json(url, data) -> Future<Value>
//! - HTTP.request(method, url, options?, body?) -> Future<HTTPResponse>
//! - HTTP.download(url, path, options?) -> Int (bytes written, blocking)
//! - HTTP.get_all(urls) -> Array<Future<String>>
//! - HTTP.get_all_json(urls) -> Array<Future<Value>>
//! - HTTP.parallel(requests) -> Array<Future<HTTPResponse>>
//!
//! Every call that returns a body takes a `response` option — `"text"` (the
//! default), `"binary"` (`Array<Int>`), `"base64"` or a charset label — read
//! like `timeout`, never sent as a header: see [`ResponseMode`].
//!
//! Also provides helpers for working with HTTP responses.

use crate::interpreter::call_shape::CallShape;
use std::cell::RefCell;
use std::collections::HashMap;
use std::net::{IpAddr, ToSocketAddrs};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;

use reqwest::Client;

use crate::interpreter::environment::Environment;
use crate::interpreter::value::{
    hash_from_pairs, Class, FutureState, HashKey, HashPairs, HttpFutureKind, NativeFunction, Value,
};
use crate::serve::get_tokio_handle;

/// The options every `HTTP.<verb>` takes.
const HTTP_OPTIONS: &str = "timeout headers follow_redirects response";
/// [`HTTP_OPTIONS`], and those of a call that sends a body.
const HTTP_BODY_OPTIONS: &str = "timeout headers follow_redirects response multipart";

const BLOCKED_SCHEMES: &[&str] = &["javascript", "file", "ftp", "ssh", "telnet", "gopher"];

/// `Send` natively, where an HTTP future may be handed to the runtime's
/// threads; no bound on the edge build, whose `fetch` futures hold JS values
/// and never leave the thread that made them.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) trait MaybeSend: Send {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Send> MaybeSend for T {}
#[cfg(target_arch = "wasm32")]
pub(crate) trait MaybeSend {}
#[cfg(target_arch = "wasm32")]
impl<T> MaybeSend for T {}

/// Run `work` off the calling thread — on a thread of its own natively. The
/// edge build has no threads, so it runs right here and `join` hands back what
/// it already produced: `HTTP.parallel*` and the async variants still answer,
/// one request after another.
#[cfg(not(target_arch = "wasm32"))]
fn offload<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> thread::JoinHandle<T> {
    thread::spawn(work)
}
#[cfg(target_arch = "wasm32")]
fn offload<T>(work: impl FnOnce() -> T) -> Done<T> {
    Done(work())
}
#[cfg(target_arch = "wasm32")]
struct Done<T>(T);
#[cfg(target_arch = "wasm32")]
impl<T> Done<T> {
    fn join(self) -> thread::Result<T> {
        Ok(self.0)
    }
}

/// SEC-017: process-wide flag that allows the SSRF blocklist to permit
/// loopback / private IPs. Previously the bypass keyed off
/// `APP_ENV=test`, but `APP_ENV` is a normal-looking env name that
/// staging/CI/etc routinely set — operators occasionally turn it on in
/// production by mistake and lost the SSRF guardrail without warning.
///
/// The flag now starts `false` in every process and is flipped to `true`
/// only by the `soli test` parent (in-process call to
/// [`enable_ssrf_test_mode`]) and by `soli serve` children spawned by
/// that parent (via the `SOLI_INTERNAL_TEST_RUNNER` env var, read once
/// at startup in `main.rs`). SEC-084: the env value must be a fresh
/// UUID v4 minted by the test runner — legacy `=1` payloads are
/// rejected so an accidental env-var leak in production cannot disable
/// the SSRF guardrail. Application code, controllers, and production
/// deployments cannot set it.
static SSRF_TEST_MODE: AtomicBool = AtomicBool::new(false);

/// Mark this process as the test runner / a test-runner-spawned child.
/// SSRF blocklist will allow loopback and private addresses while
/// running. **Never call this from production code paths.**
pub fn enable_ssrf_test_mode() {
    SSRF_TEST_MODE.store(true, Ordering::SeqCst);
}

pub fn ssrf_test_mode() -> bool {
    SSRF_TEST_MODE.load(Ordering::Relaxed)
}

/// SEC-020: cap the number of items the user can submit to a parallel
/// fan-out builtin (`HTTP.get_all`, `HTTP.get_all_json`, `HTTP.parallel`,
/// `Image.process_all`). Without this, a controller that does
/// `HTTP.get_all(req["urls"])` with attacker-supplied input lets a
/// single request spawn thousands of OS threads and exhaust the worker.
pub(crate) fn parallel_max_items() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        crate::platform::env::var("SOLI_PARALLEL_MAX_ITEMS")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(256)
    })
}

/// SEC-020: cap the number of OS threads a single parallel fan-out call
/// may have alive at once. The runner consumes the input list in chunks
/// of this size — one chunk fully completes before the next starts.
pub(crate) fn parallel_max_concurrency() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        crate::platform::env::var("SOLI_PARALLEL_MAX_CONCURRENCY")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(16)
    })
}

/// The runtime that owns every connection in [`get_user_http_client`]'s pool.
///
/// This has to outlive the pool, and that is the whole point of it existing.
/// Requests used to be driven by a fresh `new_current_thread` runtime built per
/// call and dropped on return — which is invisible over HTTP/1.1, because the
/// socket dies with its runtime and the pool just opens a new one. Over **HTTP/2**
/// the pool keeps one multiplexed connection per host and hands it to concurrent
/// requests, so a connection created by a since-dropped runtime is still handed
/// out, and sending on it fails immediately with
/// `dispatch task is gone -> runtime dropped the dispatch task`. That presented
/// as an app whose parallel `HTTP.get_all_json` failed on roughly every other
/// page load against an h2 API, with the first URL succeeding and the rest not.
///
/// Two worker threads: these only drive I/O — the futures themselves run on the
/// calling thread via `block_on` — so this is about having *a* live reactor, not
/// about throughput.
#[cfg(not(target_arch = "wasm32"))]
fn user_http_runtime() -> &'static tokio::runtime::Runtime {
    static USER_HTTP_RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    USER_HTTP_RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("soli-http")
            .enable_all()
            .build()
            .expect("Failed to create the user HTTP runtime")
    })
}

/// Drive a user HTTP future on the shared runtime that owns the pool.
///
/// The normal caller is a Soli worker thread, which is not a runtime thread: the
/// future then runs on *this* thread, so anything it reads from thread-locals
/// (the dev query log, the current request) is still there. The other two arms
/// exist only so that a call made from inside an async context cannot panic.
#[cfg(not(target_arch = "wasm32"))]
fn block_on_user_http<Fut, T>(future: Fut) -> Result<T, String>
where
    Fut: std::future::Future<Output = Result<T, String>> + Send + 'static,
    T: Send + 'static,
{
    soli_ctx::render_reads::note_outside();
    let rt = user_http_runtime();
    // A request on a coroutine hands its worker over while this waits.
    if crate::serve::coroutine::can_yield() {
        return crate::serve::coroutine::drive(rt.handle(), future);
    }
    crate::serve::coroutine::note_blocking_wait();
    let Ok(current) = tokio::runtime::Handle::try_current() else {
        return rt.block_on(future);
    };

    match current.runtime_flavor() {
        // Hand this thread back to its runtime for the duration; the future
        // still runs here, which keeps thread-locals visible to it.
        tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| rt.handle().block_on(future))
        }
        // A current-thread runtime cannot lend its thread out (`block_in_place`
        // panics there), so the future has to go to the HTTP runtime's own
        // workers and the result comes back over a channel. Reached only from
        // inside the thread-local DB/S3 runtimes, never from a request handler.
        _ => {
            let (tx, rx) = mpsc::channel();
            rt.spawn(async move {
                let _ = tx.send(future.await);
            });
            rx.recv()
                .unwrap_or_else(|_| Err("HTTP request was dropped".to_string()))
        }
    }
}
#[cfg(target_arch = "wasm32")]
fn block_on_user_http<Fut, T>(future: Fut) -> Result<T, String>
where
    Fut: std::future::Future<Output = Result<T, String>>,
{
    soli_ctx::render_reads::note_outside();
    crate::platform::jspi::block_on(future)
}

/// [`block_on_user_http`] for a future that produces a Soli `Value`.
///
/// `Value` holds `Rc`s, so these futures are `!Send` and can never be handed to
/// another thread — they only ever run on the calling thread. Same two normal
/// arms as the sendable version; the difference is the last resort.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn block_on_user_http_local<Fut, T>(future: Fut) -> Result<T, String>
where
    Fut: std::future::Future<Output = Result<T, String>>,
{
    soli_ctx::render_reads::note_outside();
    let rt = user_http_runtime();
    // Polled here either way, so a future holding `Value`s can suspend too.
    if crate::serve::coroutine::can_yield() {
        return crate::serve::coroutine::drive(rt.handle(), future);
    }
    crate::serve::coroutine::note_blocking_wait();
    let Ok(current) = tokio::runtime::Handle::try_current() else {
        return rt.block_on(future);
    };

    match current.runtime_flavor() {
        tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| rt.handle().block_on(future))
        }
        // Inside a current-thread runtime with a future that cannot leave this
        // thread, there is no legal way to reach the shared runtime, so this
        // keeps the old throwaway — and with it the h2 pool hazard described on
        // `user_http_runtime`. Not reachable from a request handler: the only
        // current-thread runtimes in the process are the thread-local DB and S3
        // ones, which wrap a single internal call and never run Soli code.
        _ => match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(throwaway) => throwaway.block_on(future),
            Err(e) => Err(format!("Failed to build tokio runtime: {}", e)),
        },
    }
}
#[cfg(target_arch = "wasm32")]
pub(crate) fn block_on_user_http_local<Fut, T>(future: Fut) -> Result<T, String>
where
    Fut: std::future::Future<Output = Result<T, String>>,
{
    soli_ctx::render_reads::note_outside();
    crate::platform::jspi::block_on(future)
}

/// Explain a `reqwest` error, cause chain included.
///
/// `Display` for `reqwest::Error` stops at the top level, so a transport failure
/// reads `error sending request for url (…)` and says nothing about *why* —
/// the actual sentence ("dispatch task is gone", "dns error", "connection closed
/// before message completed") is one or more `source()` hops down.
fn describe_request_error(e: &reqwest::Error) -> String {
    let mut message = e.to_string();
    let mut cursor = std::error::Error::source(e);
    while let Some(cause) = cursor {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        cursor = cause.source();
    }
    message
}

pub fn validate_url_for_ssrf(url: &str) -> Result<(), String> {
    validate_url_for_ssrf_impl(url, ssrf_test_mode())
}

/// SSRF check with an explicit `test_mode` flag. Splitting this out lets tests
/// force the blocklist on/off without flipping the process-global
/// `SSRF_TEST_MODE` (which races other tests that enable it).
fn validate_url_for_ssrf_impl(url: &str, test_mode: bool) -> Result<(), String> {
    let url = url.trim();

    if url.is_empty() {
        return Err("URL cannot be empty".to_string());
    }

    // SEC-087: parse with `reqwest::Url` (a re-export of `url::Url`) so
    // bracketed IPv6 literals like `http://[::1]:8080/` get normalised
    // before reaching `is_blocked_host`. The previous hand-rolled
    // authority parse split on `:` and produced `"["` as the host,
    // letting any IPv6 literal slip past the SSRF blocklist (loopback,
    // ULA, IPv4-mapped, link-local, ...). Routing through a real URL
    // parser also handles userinfo, percent-encoding, and oddly-shaped
    // authorities consistently with whatever the underlying HTTP client
    // would observe.
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| format!("URL must have a scheme (e.g., http:// or https://): {}", e))?;

    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme.is_empty() {
        return Err("URL scheme cannot be empty".to_string());
    }
    if BLOCKED_SCHEMES.contains(&scheme.as_str()) {
        return Err(format!(
            "URL scheme '{}:' is not allowed for security reasons",
            scheme
        ));
    }
    if scheme != "http" && scheme != "https" {
        return Err("Only HTTP and HTTPS URLs are allowed".to_string());
    }

    // `host()` is `None` for non-special schemes; for http/https it's
    // always populated unless the URL has no authority (e.g. `http:`
    // alone, which `parse` would reject anyway). Defensive: treat None
    // as an empty host.
    let host = parsed
        .host()
        .ok_or_else(|| "URL host cannot be empty".to_string())?;

    let blocked = match host {
        // Skip DNS — IP literals never resolve, the connect-time
        // resolver wouldn't see them, so the up-front `is_blocked_ip`
        // call is the only line of defence for these.
        url::Host::Ipv4(v4) => is_blocked_ip(IpAddr::V4(v4)),
        url::Host::Ipv6(v6) => is_blocked_ip(IpAddr::V6(v6)),
        url::Host::Domain(domain) => {
            if domain.is_empty() {
                return Err("URL host cannot be empty".to_string());
            }
            is_blocked_host(domain)
        }
    };

    if blocked {
        // SEC-017 / SEC-084: bypass loopback/private only when the
        // process is running under the test runner (in-process
        // `AtomicBool` set by `soli test`, or by `main.rs` after
        // validating a UUID-v4 `SOLI_INTERNAL_TEST_RUNNER` token).
        // Production/dev/staging — no matter what `APP_ENV` says —
        // stays blocked.
        // SEC-085: allow `SOLI_DEV_ALLOW_SSRF=1` for local development.
        let dev_allowed = dev_allows_ssrf();
        // A narrow allowance for a known sidecar, e.g. a control plane that
        // has to reach a proxy admin API on loopback. `SOLI_DEV_ALLOW_SSRF`
        // is the wrong tool for that: it disables the guard for *every*
        // request the app makes, including ones built from user-supplied URLs,
        // which is precisely how an app that also handles webhooks becomes an
        // SSRF pivot. This permits specific hosts and nothing else.
        let explicitly_allowed = host_is_allowlisted(&parsed);
        if !test_mode && !dev_allowed && !explicitly_allowed {
            return Err("Access to private/localhost addresses is not allowed".to_string());
        }
    }

    Ok(())
}

/// `SOLI_DEV_ALLOW_SSRF=1`: the blocklist is off, for local development.
fn dev_allows_ssrf() -> bool {
    crate::platform::env::var("SOLI_DEV_ALLOW_SSRF")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
        .is_some_and(|n| n != 0)
}

/// Whether this exact host (and port, when given) is named in
/// `SOLI_HTTP_ALLOW_HOSTS`.
///
/// Comma-separated `host` or `host:port` entries. An entry without a port
/// matches any port on that host; with one, the port must match too — so
/// `127.0.0.1:9090` reaches a proxy admin API without also opening every other
/// service listening on loopback.
///
/// The comparison is on the URL's literal host, never on a resolved address:
/// allowlisting by name and then resolving would let a DNS answer decide what
/// is reachable, which is the rebinding attack the blocklist exists to stop.
fn host_is_allowlisted(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let port = url.port_or_known_default();
    allowlist_names(host, |entry_port| Some(entry_port) == port)
}

/// Whether an entry of `SOLI_HTTP_ALLOW_HOSTS` names `host`, `port_matches`
/// judging the entries that also give a port.
fn allowlist_names(host: &str, port_matches: impl Fn(u16) -> bool) -> bool {
    let Ok(raw) = crate::platform::env::var("SOLI_HTTP_ALLOW_HOSTS") else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    let host = host.trim_matches(|c| c == '[' || c == ']');

    raw.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            let entry = entry.to_ascii_lowercase();
            match entry.rsplit_once(':') {
                // `[::1]:9090` and bare IPv6 both contain ':'; only treat the
                // tail as a port when it actually parses as one.
                Some((entry_host, entry_port)) if entry_port.parse::<u16>().is_ok() => {
                    entry_host.trim_matches(|c| c == '[' || c == ']') == host
                        && entry_port.parse::<u16>().is_ok_and(&port_matches)
                }
                _ => entry.trim_matches(|c| c == '[' || c == ']') == host,
            }
        })
}

/// [`host_is_allowlisted`] for a bare `host` and `port` rather than a URL —
/// for callers that dial a socket themselves (`TCP.check`).
#[cfg(not(target_arch = "wasm32"))]
/// The addresses of `host:port` a builtin may dial, by the rules `HTTP.*`
/// follows: the name is judged first, then every address it resolves to —
/// a name that passes and then resolves to a private address (DNS rebinding,
/// or simply an internal host) is refused unless `SOLI_HTTP_ALLOW_HOSTS`
/// names it. `what` prefixes the error (`Imap.new()`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn guarded_socket_addrs(
    host: &str,
    port: u16,
    what: &str,
) -> Result<Vec<std::net::SocketAddr>, String> {
    use std::net::ToSocketAddrs;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let authority = |name: &str| {
        if name.contains(':') {
            format!("https://[{name}]:{port}/")
        } else {
            format!("https://{name}:{port}/")
        }
    };
    validate_url_for_ssrf(&authority(bare)).map_err(|e| format!("{what}: {e}"))?;
    let addrs: Vec<_> = (bare, port)
        .to_socket_addrs()
        .map_err(|e| format!("{what}: DNS resolution failed for {bare}:{port}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("{what}: no address found for {bare}:{port}"));
    }
    for addr in &addrs {
        if is_blocked_ip(addr.ip())
            && validate_url_for_ssrf(&authority(&addr.ip().to_string())).is_err()
            && !host_is_allowlisted_str(bare, port)
        {
            return Err(format!(
                "{what}: {bare} resolved to {}, a private/localhost address, which is not allowed \
                 (name the host in SOLI_HTTP_ALLOW_HOSTS to reach it)",
                addr.ip()
            ));
        }
    }
    Ok(addrs)
}

pub(crate) fn host_is_allowlisted_str(host: &str, port: u16) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let url = if bare.contains(':') {
        format!("http://[{bare}]:{port}/")
    } else {
        format!("http://{bare}:{port}/")
    };
    reqwest::Url::parse(&url)
        .map(|parsed| host_is_allowlisted(&parsed))
        .unwrap_or(false)
}

fn is_blocked_host(host: &str) -> bool {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return is_blocked_ip(ip);
    }

    let lower_host = host.to_lowercase();
    if lower_host == "localhost"
        || lower_host == "localhost."
        || lower_host.starts_with("localhost.")
    {
        return true;
    }

    if let Ok(addrs) = (host, 0u16).to_socket_addrs() {
        for addr in addrs {
            if is_blocked_ip(addr.ip()) {
                return true;
            }
        }
    }

    false
}

/// SEC-016: SSRF blocklist for any IP we'd connect to. Centralised here so
/// the `validate_url_for_ssrf` up-front check, the SEC-015 connect-time DNS
/// resolver, and any future call site share one definition. Earlier the
/// IPv6 branch only blocked `fe80::` (link-local) and `ff01::` (one
/// multicast slice), missing IPv4-mapped loopback / ULA / discard / docs
/// prefixes — anything in those ranges resolved through DNS or smuggled
/// in via `[::ffff:127.0.0.1]` would have slipped past.
///
/// We deliberately do not call `Ipv6Addr::is_private` (still unstable in
/// stable Rust) — instead we check the bit patterns explicitly and let
/// the standard `is_loopback` / `is_unspecified` / `is_multicast`
/// helpers cover what they cover.
pub(crate) fn is_blocked_ip(ip: IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => {
            // RFC1918 private + RFC3927 link-local are stable on Ipv4Addr.
            if v4.is_private() || v4.is_link_local() {
                return true;
            }
            // RFC6598 carrier-grade NAT (100.64.0.0/10) — not covered by
            // `is_private`.
            let octets = v4.octets();
            if octets[0] == 100 && (octets[1] & 0xc0) == 64 {
                return true;
            }
            // "This network" 0.0.0.0/8 (RFC1122) — Linux routes 0.x.y.z to
            // the local host, so it is loopback in all but name.
            if octets[0] == 0 {
                return true;
            }
            // IETF protocol assignments 192.0.0.0/24 (RFC6890).
            if octets[0] == 192 && octets[1] == 0 && octets[2] == 0 {
                return true;
            }
            // Benchmarking 198.18.0.0/15 (RFC2544).
            if octets[0] == 198 && (octets[1] & 0xfe) == 18 {
                return true;
            }
            // Reserved 240.0.0.0/4 (RFC1112), which also covers the limited
            // broadcast address 255.255.255.255.
            if octets[0] >= 240 {
                return true;
            }
            false
        }
        IpAddr::V6(v6) => {
            // IPv4-mapped (::ffff:a.b.c.d): defer to the IPv4 rule so a
            // request to e.g. `[::ffff:127.0.0.1]` is rejected exactly
            // like `127.0.0.1`.
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_ip(IpAddr::V4(v4));
            }
            // Every other IPv6 form that carries an IPv4 address a gateway or
            // the host stack will actually reach (NAT64, 6to4, Teredo,
            // IPv4-compatible) is judged by the IPv4 rules too — otherwise
            // `[64:ff9b::7f00:1]` is `127.0.0.1` behind a NAT64 gateway.
            if let Some(blocked) = embedded_ipv4_blocked(&v6) {
                return blocked;
            }
            // ULA — RFC4193 fc00::/7 (covers fc00::/8 and fd00::/8).
            let octets = v6.octets();
            if (octets[0] & 0xfe) == 0xfc {
                return true;
            }
            // Link-local — RFC4291 fe80::/10. `(fe80..fec0)` so check
            // the high 10 bits: byte0 == 0xfe AND top two bits of
            // byte1 are `10`.
            if octets[0] == 0xfe && (octets[1] & 0xc0) == 0x80 {
                return true;
            }
            // Discard prefix — RFC6666 100::/64.
            let segments = v6.segments();
            if segments[0] == 0x0100 && segments[1] == 0 && segments[2] == 0 && segments[3] == 0 {
                return true;
            }
            // Documentation prefix — RFC3849 2001:db8::/32 is reserved
            // for examples and must never be reached on a real network.
            if segments[0] == 0x2001 && segments[1] == 0x0db8 {
                return true;
            }
            // Site-local — RFC3879 deprecated fec0::/10 — reject for
            // historical safety.
            if octets[0] == 0xfe && (octets[1] & 0xc0) == 0xc0 {
                return true;
            }
            false
        }
    }
}

/// For an IPv6 address that embeds an IPv4 one, whether the embedded address
/// (or the prefix as a whole) is blocked; `None` when `v6` embeds nothing.
fn embedded_ipv4_blocked(v6: &std::net::Ipv6Addr) -> Option<bool> {
    use std::net::Ipv4Addr;
    let seg = v6.segments();
    let low32 =
        |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    let v4_blocked = |v4: Ipv4Addr| is_blocked_ip(IpAddr::V4(v4));

    // NAT64 well-known prefix 64:ff9b::/96 (RFC6052): IPv4 in the low 32 bits.
    if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2..6].iter().all(|&s| s == 0) {
        return Some(v4_blocked(low32(seg[6], seg[7])));
    }
    // NAT64 local-use prefix 64:ff9b:1::/48 (RFC8215). The IPv4 position
    // depends on the operator's chosen prefix length, so it cannot be
    // extracted reliably — and the range is never globally routable.
    if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001 {
        return Some(true);
    }
    // 6to4 2002::/16 (RFC3056): IPv4 in bits 16..48.
    if seg[0] == 0x2002 {
        return Some(v4_blocked(low32(seg[1], seg[2])));
    }
    // Teredo 2001:0::/32 (RFC4380): server IPv4 in bits 32..64, client IPv4
    // in the low 32 bits, obfuscated by XOR with 0xffffffff.
    if seg[0] == 0x2001 && seg[1] == 0x0000 {
        let server = low32(seg[2], seg[3]);
        let client = low32(!seg[6], !seg[7]);
        return Some(v4_blocked(server) || v4_blocked(client));
    }
    // IPv4-compatible ::a.b.c.d (RFC4291, deprecated). `::` and `::1` are
    // caught by the unspecified/loopback checks before this runs.
    if seg[0..6].iter().all(|&s| s == 0) {
        return Some(v4_blocked(low32(seg[6], seg[7])));
    }
    None
}

static HTTP_CLIENT: OnceLock<Client> = OnceLock::new();
static USER_HTTP_CLIENT: OnceLock<Client> = OnceLock::new();
/// The user client for `follow_redirects: false`: identical to
/// [`USER_HTTP_CLIENT`] but for its redirect policy, which never follows —
/// the first answer (a 3xx with its `Location`) is the caller's. A second
/// cached client, because reqwest sets the policy on the client, not the
/// request.
#[cfg(not(target_arch = "wasm32"))]
static USER_HTTP_CLIENT_NO_REDIRECT: OnceLock<Client> = OnceLock::new();

/// SEC-015: DNS resolver that filters out blocked IPs at the connect-time
/// resolution. `validate_url_for_ssrf` runs once on the URL string up-front
/// — without this, the actual reqwest call would resolve DNS *again* later,
/// opening a textbook DNS-rebinding window where the first answer passes
/// the check (public IP) and the second targets `127.0.0.1`.
///
/// The exceptions of the up-front check hold here too, or a host it lets
/// through would be refused at connect time ([`connects_to_blocked_ips`]).
///
/// Plugged into `get_user_http_client` (HTTP class / SOAP — URLs come from
/// user code) only. The shared `get_http_client` used by Model queries and
/// the SoliDB HTTP path keeps the default resolver: SOLIDB_HOST typically
/// points at `localhost:6745` in dev/staging, and a blanket loopback block
/// would refuse every Model.find() call in production.
#[derive(Debug)]
struct SsrfBlockingResolver;

/// Whether a connection to the name `host` may reach a blocked address: under
/// the test runner, with `SOLI_DEV_ALLOW_SSRF`, or when the operator named
/// this host in `SOLI_HTTP_ALLOW_HOSTS`.
///
/// It is the *name asked for* that must be listed, never the address it
/// resolved to: with `127.0.0.1` in the list, a stranger's name that points
/// there is still refused. A resolver is not told the port, so an entry
/// `host:port` counts for the host; the port was held to the entry by
/// [`validate_url_for_ssrf`], which every request and every redirect goes
/// through before it gets here.
#[cfg(not(target_arch = "wasm32"))]
fn connects_to_blocked_ips(host: &str) -> bool {
    ssrf_test_mode() || dev_allows_ssrf() || allowlist_names(host, |_| true)
}

#[cfg(not(target_arch = "wasm32"))]
impl reqwest::dns::Resolve for SsrfBlockingResolver {
    #[cfg(not(target_arch = "wasm32"))]
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            // `to_socket_addrs` is blocking; spawn_blocking keeps the
            // tokio I/O driver thread responsive on slow DNS.
            let safe = tokio::task::spawn_blocking(
                move || -> Result<Vec<std::net::SocketAddr>, std::io::Error> {
                    let raw: Vec<std::net::SocketAddr> =
                        (host.as_str(), 0u16).to_socket_addrs()?.collect();
                    let allow_blocked = connects_to_blocked_ips(&host);
                    let safe: Vec<std::net::SocketAddr> = raw
                        .into_iter()
                        .filter(|sa| allow_blocked || !is_blocked_ip(sa.ip()))
                        .collect();
                    if safe.is_empty() {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            format!(
                                "SSRF: hostname {:?} resolved only to blocked addresses",
                                host
                            ),
                        ));
                    }
                    Ok(safe)
                },
            )
            .await
            .map_err(|join_err| {
                Box::new(std::io::Error::other(format!(
                    "DNS task panicked: {}",
                    join_err
                ))) as Box<dyn std::error::Error + Send + Sync>
            })?
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
            Ok(Box::new(safe.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Build the SEC-007 redirect policy that re-runs `validate_url_for_ssrf`
/// on each hop and caps the chain at 10 redirects. Same policy for both
/// clients — internal Model traffic doesn't expect redirects but the cap
/// is harmless, and a misconfigured SoliDB shouldn't be allowed to follow
/// a redirect into the cloud metadata IP either.
#[cfg(not(target_arch = "wasm32"))]
fn build_ssrf_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        // `previous()` holds every URL already requested, the first one
        // included: 10 entries means 10 hops followed — the 11th is refused,
        // as reqwest's own `Policy::limited(10)` does.
        if attempt.previous().len() > 10 {
            return attempt.error(std::io::Error::other("too many redirects (max 10)"));
        }
        if let Err(e) = validate_url_for_ssrf(attempt.url().as_str()) {
            return attempt.error(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("SSRF: redirect target rejected: {}", e),
            ));
        }
        attempt.follow()
    })
}

/// Idle lifetime for pooled connections in the internal SoliDB client
/// (`SOLI_DB_POOL_IDLE_SECS`, default 90). A retired idle connection means
/// the next DB query pays a fresh DNS + TCP (+ TLS for a remote host)
/// connect — observed as request-latency spikes (~40ms → 400ms+) on
/// low-traffic servers whenever the gap between requests exceeded the old
/// 5s idle window. The keep-warm ping (`model::db_config::spawn_db_keep_warm`)
/// is sized from this value so a pooled connection stays alive between
/// sparse requests.
pub fn db_pool_idle_secs() -> u64 {
    static SECS: OnceLock<u64> = OnceLock::new();
    *SECS.get_or_init(|| {
        crate::platform::env::var("SOLI_DB_POOL_IDLE_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(90)
            .max(1)
    })
}

/// How many idle DB connections the pool keeps per host.
///
/// At 8, a server serving more than 8 concurrent DB-backed requests discards
/// every connection past the eighth and re-connects on the next query. Measured
/// on loopback at 200 concurrent requests that is ~1300 TCP connects/sec, which
/// puts sustained pressure on the ephemeral port range (28k ports against a
/// 60s TIME-WAIT) and shows up as a throughput ceiling that does not move when
/// you add workers. Tunable so the tradeoff can be measured rather than argued.
pub fn db_pool_max_idle() -> usize {
    static MAX_IDLE: OnceLock<usize> = OnceLock::new();
    *MAX_IDLE.get_or_init(|| {
        crate::platform::env::var("SOLI_DB_POOL_MAX_IDLE")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(8)
            .max(1)
    })
}

/// Kill-switch: `SOLI_DB_SHARED_REACTOR=1` restores the pre-worker-reactor
/// behavior where every DB query is driven by the server's shared tokio
/// runtime. The shared reactor funnels all DB I/O readiness through a single
/// driver thread that must cross-thread-wake each parked worker (two futex
/// handoffs per query, ~190µs at 16 workers and growing with worker count),
/// which is why per-worker reactors are now the default. Keep this only as an
/// escape hatch while the new path proves itself.
pub fn db_shared_reactor() -> bool {
    static SHARED: OnceLock<bool> = OnceLock::new();
    *SHARED
        .get_or_init(|| crate::platform::env::var("SOLI_DB_SHARED_REACTOR").as_deref() == Ok("1"))
        || DB_SHARED_HERE.with(|s| s.get())
}

/// Puts this thread's DB I/O on the server's shared runtime for good. A
/// worker running requests on coroutines needs it: a query waited on by a
/// suspended request must be driven while the worker serves others, which
/// the thread-local reactor (only driven inside `block_on_db`) cannot do.
/// Set before the worker's first query, so no connection of the local
/// client or reactor is ever mixed in.
pub(crate) fn use_shared_db_reactor_on_this_thread() {
    DB_SHARED_HERE.with(|s| s.set(true));
}

thread_local! {
    /// Per-worker internal HTTP client. A connection's background task is
    /// spawned on whatever runtime is current when the connection is
    /// established, so connections created on a worker's thread-local reactor
    /// must never be handed to another thread's pool — hence one client (and
    /// one pool) per worker thread. Each worker drives at most one DB query at
    /// a time, so this pool holds a single hot connection that is reused on
    /// every query with zero cross-thread wakeups.
    static WORKER_DB_CLIENT: std::cell::OnceCell<Client> = const { std::cell::OnceCell::new() };

    /// This thread's DB reactor, paired 1:1 with [`WORKER_DB_CLIENT`].
    ///
    /// The pairing is load-bearing, and it is why every DB code path must go
    /// through [`block_on_db`] rather than spinning up its own thread-local
    /// runtime. A pooled connection may only ever be driven by the runtime
    /// that created it: give one pool two runtimes and whichever path checks
    /// out the other's connection writes its request onto a reactor nobody is
    /// currently driving, then waits for a response that cannot arrive until
    /// the client timeout fires. That is a silent multi-second stall per
    /// alternation, not an error, so keep this the only DB runtime per thread.
    static WORKER_DB_RT: tokio::runtime::Runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("Failed to create per-thread DB runtime");

    /// True while this thread is inside a [`block_on_db`] driving DB work on
    /// its own reactor. Lets `db_http_client()` pick the thread-local client
    /// even though `Handle::try_current()` reports an (ambient,
    /// current-thread) runtime.
    static DRIVING_LOCAL_DB_REACTOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// Set by [`use_shared_db_reactor_on_this_thread`].
    static DB_SHARED_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Drive a DB future to completion from synchronous code.
///
/// The single entry point for all blocking DB I/O — the Model layer,
/// `SoliDBClient`, sessions, jobs and uploads all funnel through here so that
/// one thread means one runtime, one client and one connection pool. See
/// [`WORKER_DB_RT`] for why a second per-thread DB runtime would reintroduce
/// multi-second stalls.
#[cfg(not(target_arch = "wasm32"))]
pub fn block_on_db<F>(future: F) -> F::Output
where
    F: std::future::Future,
{
    soli_ctx::render_reads::note_outside();
    // A request on a coroutine hands its worker over while the query runs,
    // on the shared runtime this worker uses for all its DB I/O.
    if crate::serve::coroutine::can_yield() {
        if let Some(handle) = get_tokio_handle() {
            return crate::serve::coroutine::drive(&handle, future);
        }
    }
    crate::serve::coroutine::note_blocking_wait();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        // Already on a Tokio thread (typically a `tokio-rt-worker` from the
        // server runtime, or a job/session warmup that entered that handle).
        // Building another Runtime here panics: "Cannot start a runtime from
        // within a runtime". Drive the future on the ambient handle instead.
        match handle.runtime_flavor() {
            tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| handle.block_on(future))
            }
            // Current-thread cannot `block_in_place` and cannot host a
            // nested Runtime. Request workers are multi-thread, so this
            // arm is only the per-thread DB reactor calling itself.
            // Drive on that same thread-local runtime's handle — the
            // caller is already inside its `block_on`, so this panics
            // with a Tokio message if we ever nest for real.
            _ => handle.block_on(future),
        }
    } else if db_shared_reactor() {
        // Kill-switch: old behavior — drive the future on the server's shared
        // runtime (single I/O driver, cross-thread wakeup per completion).
        match get_tokio_handle() {
            Some(rt) => rt.block_on(future),
            None => WORKER_DB_RT.with(|rt| rt.block_on(future)),
        }
    } else {
        // Default: drive DB I/O on this thread's own reactor. Readiness is
        // polled by the very thread that waits on it — no shared-driver
        // handoff, no futex wakeup queue growing with worker count.
        let _guard = enter_local_db_reactor();
        WORKER_DB_RT.with(|rt| rt.block_on(future))
    }
}
#[cfg(target_arch = "wasm32")]
pub fn block_on_db<F>(future: F) -> F::Output
where
    F: std::future::Future,
{
    soli_ctx::render_reads::note_outside();
    crate::platform::jspi::block_on(future)
}

/// RAII guard marking this thread as driving DB futures on its local reactor.
pub struct LocalDbReactorGuard(bool);

pub fn enter_local_db_reactor() -> LocalDbReactorGuard {
    let prev = DRIVING_LOCAL_DB_REACTOR.with(|f| f.replace(true));
    LocalDbReactorGuard(prev)
}

impl Drop for LocalDbReactorGuard {
    fn drop(&mut self) {
        let prev = self.0;
        DRIVING_LOCAL_DB_REACTOR.with(|f| f.set(prev));
    }
}

/// The internal HTTP client to use for a DB request, chosen to match the
/// reactor that will drive it:
///
/// - worker/REPL thread (no ambient runtime, or inside the thread-local
///   fallback runtime) → this thread's own client, so the connection lives
///   and dies with this thread's reactor;
/// - inside an async context (scoped runtime path) or with the kill-switch
///   on → the shared static client, exactly as before.
pub fn db_http_client() -> Client {
    if db_shared_reactor() {
        return get_http_client().clone();
    }
    let local = DRIVING_LOCAL_DB_REACTOR.with(|f| f.get())
        || tokio::runtime::Handle::try_current().is_err();
    if local {
        WORKER_DB_CLIENT.with(|c| {
            c.get_or_init(|| build_internal_client(local_db_pool_idle_secs()))
                .clone()
        })
    } else {
        get_http_client().clone()
    }
}

/// Internal HTTP client — used by Model queries and SoliDB's HTTP path.
/// URL is operator-configured (`SOLIDB_HOST`, typically loopback in dev
/// and a private hostname behind a VPC in production), so the SSRF
/// blocklist would refuse every connection. Default DNS resolver +
/// SEC-007 redirect policy.
pub fn get_http_client() -> &'static Client {
    HTTP_CLIENT.get_or_init(|| build_internal_client(db_pool_idle_secs()))
}

/// Idle window for a *thread-local* DB pool, which cannot be as generous as
/// the shared one.
///
/// A thread-local reactor is only polled inside [`block_on_db`], so between
/// requests nothing observes the peer closing an idle keep-alive connection:
/// the pool goes on handing out a socket the server has already dropped, and
/// the request fails (or stalls) on first use. The shared-reactor client has
/// no such problem — its driver thread runs continuously and evicts the
/// connection the moment the FIN lands.
///
/// So the pool must retire idle connections before the server does. SoliDB
/// closes idle HTTP/1 keep-alives after 30s (`header_read_timeout` in the
/// db crate's `main.rs`); 25s leaves margin without giving up reuse across
/// the queries of a single page. `SOLI_DB_POOL_IDLE_SECS` still overrides it,
/// but must be kept below the idle-close of whatever is on the other end.
///
/// The keep-warm ping cannot cover this: it runs on its own thread, and with
/// one pool per thread it only ever refreshes its own connection.
const LOCAL_REACTOR_POOL_IDLE_SECS: u64 = 25;

fn local_db_pool_idle_secs() -> u64 {
    static SECS: OnceLock<u64> = OnceLock::new();
    *SECS.get_or_init(|| {
        crate::platform::env::var("SOLI_DB_POOL_IDLE_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(LOCAL_REACTOR_POOL_IDLE_SECS)
            .max(1)
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn build_internal_client(pool_idle_secs: u64) -> Client {
    {
        Client::builder()
            // Bound any residual stall (e.g. a stale-connection half-open read)
            // to 10s instead of 30s. The real deadlock that produced 30s hangs
            // was tokio-runtime starvation (the runtime was sized to --workers),
            // fixed separately in `serve::mod`; this is just a backstop.
            .timeout(std::time::Duration::from_secs(10))
            // Fail fast on an unreachable/slow SoliDB host instead of letting a
            // dead connect ride the full timeout.
            .connect_timeout(std::time::Duration::from_secs(5))
            // Keep-alive pooling IS worth it: a typical page fires several
            // queries, and reusing one connection across them avoids a TCP
            // setup (syscalls + CPU) per query. The idle timeout was once 5s
            // so a connection the peer/intermediary silently dropped would be
            // retired quickly — but that meant ANY >5s gap between requests
            // forced a cold DNS+TCP+TLS connect mid-request (400ms+ spikes on
            // quiet servers). For the shared client it is 90s
            // (SOLI_DB_POOL_IDLE_SECS) and the half-open-socket concern is
            // handled by the periodic keep-warm ping (`spawn_db_keep_warm`),
            // which exercises the pooled connection well inside both this
            // window and typical NAT/LB idle limits, plus the tcp_keepalive
            // probe below. Thread-local pools pass a shorter window — see
            // `LOCAL_REACTOR_POOL_IDLE_SECS`.
            .pool_idle_timeout(std::time::Duration::from_secs(pool_idle_secs))
            .pool_max_idle_per_host(db_pool_max_idle())
            .tcp_keepalive(std::time::Duration::from_secs(60))
            .redirect(build_ssrf_redirect_policy())
            // SEC-042: pin a hard floor of TLS 1.2. The `rustls-tls`
            // backend already refuses TLS 1.0/1.1 today, but the
            // explicit setting is defense in depth — if reqwest's
            // default ever broadens, or someone swaps the backend,
            // we don't silently regain a downgrade-prone handshake.
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .build()
            .expect("Failed to create internal HTTP client")
    }
}
#[cfg(target_arch = "wasm32")]
fn build_internal_client(_pool_idle_secs: u64) -> Client {
    // On wasm reqwest is `fetch`: no pool, keep-alive or TLS knobs to set.
    Client::builder()
        .build()
        .expect("Failed to create internal HTTP client")
}

/// SEC-018: maximum bytes Soli will buffer from a single outbound HTTP
/// response body. The defaults of `reqwest::Response::text()` and
/// `ureq::Response::into_string()` are unbounded — a malicious or
/// compromised upstream returning a multi-GB body would OOM the worker.
/// Configurable via `SOLI_HTTP_MAX_RESPONSE_BYTES`; default 50 MiB,
/// which is generous for legitimate JSON / HTML / file payloads.
fn http_max_response_bytes() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        crate::platform::env::var("SOLI_HTTP_MAX_RESPONSE_BYTES")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(50 * 1024 * 1024)
    })
}

/// Read a reqwest response body into a `String`, aborting once the
/// accumulated bytes exceed [`http_max_response_bytes`]. Used in place
/// of the unbounded `Response::text().await`.
pub async fn read_capped_text_async(resp: reqwest::Response) -> Result<String, String> {
    use futures_util::StreamExt;
    let cap = http_max_response_bytes();
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        if buf.len().saturating_add(chunk.len()) > cap {
            return Err(format!(
                "HTTP response exceeded {} bytes (SOLI_HTTP_MAX_RESPONSE_BYTES)",
                cap
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|e| format!("invalid UTF-8 in response body: {}", e))
}

/// Read a reqwest response body into bytes, aborting once the
/// accumulated bytes exceed [`http_max_response_bytes`].
///
/// The text reader above ends in `String::from_utf8`, which is right for
/// every body Soli otherwise handles and wrong for the one thing
/// `HTTP.download` exists for: a picture, a sound, a PDF. Same cap, same
/// streaming, no decode.
pub async fn read_capped_bytes_async(resp: reqwest::Response) -> Result<Vec<u8>, String> {
    read_bytes_up_to(resp, http_max_response_bytes()).await
}

/// [`read_capped_bytes_async`] with the cap given, for a test that cannot
/// set `SOLI_HTTP_MAX_RESPONSE_BYTES` (read once per process).
async fn read_bytes_up_to(resp: reqwest::Response, cap: usize) -> Result<Vec<u8>, String> {
    use futures_util::StreamExt;
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        if buf.len().saturating_add(chunk.len()) > cap {
            return Err(format!(
                "HTTP response exceeded {} bytes (SOLI_HTTP_MAX_RESPONSE_BYTES)",
                cap
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// How a response body is handed back: the `response` option of every
/// `HTTP.*` call that returns a body. Consumed like `timeout`, never sent as
/// a header.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ResponseMode {
    /// `"text"`, the default: the body is UTF-8, and anything else raises.
    Text,
    /// `"binary"`: the raw bytes, as an `Array<Int 0-255>` — the shape of
    /// `slurp(path, "binary")`.
    Binary,
    /// `"base64"`: the raw bytes base64-encoded (standard alphabet, padded —
    /// what `Base64.encode` gives), without the `Array<Int>` in between.
    Base64,
    /// A charset label (`"latin1"`, `"windows-1252"`, `"shift_jis"`, …): the
    /// bytes decoded from that charset into a UTF-8 String.
    Charset(&'static encoding_rs::Encoding),
}

/// Read the `response` key of an options hash. Missing / `null` is
/// [`ResponseMode::Text`]; a value that is not a String, or a String that is
/// neither a mode nor a charset label `encoding_rs` knows, is a hard error.
fn extract_response_mode(options: Option<&Value>) -> Result<ResponseMode, String> {
    let Some(Value::Hash(hash)) = options else {
        return Ok(ResponseMode::Text);
    };
    match hash.borrow().get(&HashKey::String("response".into())) {
        None | Some(Value::Null) => Ok(ResponseMode::Text),
        Some(Value::String(mode)) => parse_response_mode(mode),
        Some(other) => Err(format!(
            "HTTP response must be a string (\"text\", \"binary\", \"base64\" or a charset label), got {}",
            other.type_name()
        )),
    }
}

fn parse_response_mode(mode: &str) -> Result<ResponseMode, String> {
    if mode.eq_ignore_ascii_case("text") {
        return Ok(ResponseMode::Text);
    }
    if mode.eq_ignore_ascii_case("binary") {
        return Ok(ResponseMode::Binary);
    }
    if mode.eq_ignore_ascii_case("base64") {
        return Ok(ResponseMode::Base64);
    }
    encoding_rs::Encoding::for_label(mode.as_bytes())
        .map(ResponseMode::Charset)
        .ok_or_else(|| {
            format!(
                "HTTP response must be \"text\", \"binary\", \"base64\" or a charset label like \"latin1\", got {:?}",
                mode
            )
        })
}

/// Refuse a byte mode where the body has to be parsed as text (the `*_json`
/// helpers, `HTTP.stream_to`): there is no JSON in a PNG. `"text"` and a
/// charset are fine.
fn refuse_byte_mode(mode: ResponseMode, caller: &str) -> Result<(), String> {
    match mode {
        ResponseMode::Binary | ResponseMode::Base64 => Err(format!(
            "{caller} parses the body as text; {{\"response\": \"binary\"|\"base64\"}} applies to HTTP.get, HTTP.request and the other calls that return the body"
        )),
        ResponseMode::Text | ResponseMode::Charset(_) => Ok(()),
    }
}

/// A response body read in a [`ResponseMode`]: a String (text, a decoded
/// charset, or base64), or raw bytes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ResponseBody {
    Text(String),
    Bytes(Vec<u8>),
}

impl ResponseBody {
    /// The Soli value: a String, or an `Array<Int 0-255>`.
    fn into_value(self) -> Value {
        match self {
            ResponseBody::Text(text) => Value::String(text.into()),
            ResponseBody::Bytes(bytes) => byte_array(&bytes),
        }
    }

    /// The form that crosses a thread boundary in a Future's String channel:
    /// the text itself, or the bytes as base64 (turned back into bytes by
    /// [`HttpFutureKind::Bytes`] / [`HttpFutureKind::FullResponseBytes`]).
    fn into_wire(self) -> String {
        match self {
            ResponseBody::Text(text) => text,
            ResponseBody::Bytes(bytes) => base64_encode(&bytes),
        }
    }
}

impl PartialEq<&str> for ResponseBody {
    fn eq(&self, other: &&str) -> bool {
        matches!(self, ResponseBody::Text(text) if text == other)
    }
}

/// The future kind of a body-returning call in `mode`.
fn body_future_kind(mode: ResponseMode) -> HttpFutureKind {
    match mode {
        ResponseMode::Binary => HttpFutureKind::Bytes,
        _ => HttpFutureKind::String,
    }
}

/// Bytes as an `Array<Int 0-255>`, the shape of `slurp(path, "binary")`.
fn byte_array(bytes: &[u8]) -> Value {
    Value::Array(Rc::new(RefCell::new(
        bytes.iter().map(|&b| Value::Int(b as i64)).collect(),
    )))
}

/// Base64 exactly as `Base64.encode` writes it (standard alphabet, padded).
fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Bytes decoded from `encoding` into a UTF-8 String, as `Encoding.decode`
/// does (a BOM wins; a malformed sequence becomes U+FFFD).
fn decode_charset(bytes: &[u8], encoding: &'static encoding_rs::Encoding) -> String {
    encoding.decode(bytes).0.into_owned()
}

/// Read a response body in `mode`, under the same cap as every other read
/// ([`http_max_response_bytes`], `SOLI_HTTP_MAX_RESPONSE_BYTES`).
async fn read_response_body(
    resp: reqwest::Response,
    mode: ResponseMode,
) -> Result<ResponseBody, String> {
    read_response_body_up_to(resp, mode, http_max_response_bytes()).await
}

/// [`read_response_body`] with the cap given.
async fn read_response_body_up_to(
    resp: reqwest::Response,
    mode: ResponseMode,
    cap: usize,
) -> Result<ResponseBody, String> {
    let bytes = read_bytes_up_to(resp, cap).await?;
    Ok(match mode {
        ResponseMode::Text => ResponseBody::Text(String::from_utf8(bytes).map_err(|e| {
            format!(
                "invalid UTF-8 in response body: {} (use {{\"response\": \"binary\"|\"base64\"}} for bytes, or a charset like {{\"response\": \"latin1\"}})",
                e
            )
        })?),
        ResponseMode::Binary => ResponseBody::Bytes(bytes),
        ResponseMode::Base64 => ResponseBody::Text(base64_encode(&bytes)),
        ResponseMode::Charset(encoding) => ResponseBody::Text(decode_charset(&bytes, encoding)),
    })
}

/// [`read_response_body`] for a caller that parses the body as text: one
/// that has already [`refuse_byte_mode`]d, so the body is never bytes.
async fn read_response_text(resp: reqwest::Response, mode: ResponseMode) -> Result<String, String> {
    match read_response_body(resp, mode).await? {
        ResponseBody::Text(text) => Ok(text),
        ResponseBody::Bytes(_) => Err("HTTP: a byte body where text was expected".to_string()),
    }
}

/// Read a reqwest response body into bytes with an explicit `cap`, for
/// callers whose natural ceiling is far below [`http_max_response_bytes`]
/// (an embedded image, a timestamp token).
#[cfg(feature = "pdf")]
async fn read_capped_bytes_with_cap(
    resp: reqwest::Response,
    cap: usize,
) -> Result<Vec<u8>, String> {
    use futures_util::StreamExt;
    if resp.content_length().is_some_and(|len| len > cap as u64) {
        return Err(format!("HTTP response exceeds {} bytes", cap));
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        if buf.len().saturating_add(chunk.len()) > cap {
            return Err(format!("HTTP response exceeds {} bytes", cap));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Blocking request for an internal caller (PDF image loader, PAdES TSA)
/// whose URL may be user-influenced, made through the SSRF-guarded user
/// client: the URL is validated up front, every connect-time DNS answer is
/// filtered by `SsrfBlockingResolver` (no rebinding window), each redirect
/// hop is re-validated, and the body is read up to `cap` bytes. A non-2xx
/// status is an error naming the status.
#[cfg(feature = "pdf")]
pub(crate) fn guarded_request_bytes(
    method: reqwest::Method,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<Vec<u8>>,
    timeout: std::time::Duration,
    cap: usize,
) -> Result<Vec<u8>, String> {
    validate_url_for_ssrf(url)?;
    let url = url.to_string();
    let headers: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    run_user_http_request(move |client| async move {
        let mut builder = client.request(method, &url).timeout(timeout);
        for (name, value) in &headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        if let Some(body) = body {
            builder = builder.body(body);
        }
        let resp = builder
            .send()
            .await
            .map_err(|e| describe_request_error(&e))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("HTTP {}", status));
        }
        read_capped_bytes_with_cap(resp, cap).await
    })
}

/// [`guarded_request_bytes`] as a GET, in the shape the PDF crate's
/// `UrlFetcher` hook expects.
#[cfg(feature = "pdf")]
pub(crate) fn guarded_get_bytes(
    url: &str,
    timeout: std::time::Duration,
    cap: usize,
) -> Result<Vec<u8>, String> {
    guarded_request_bytes(reqwest::Method::GET, url, &[], None, timeout, cap)
}

/// Read a ureq response body into a `String`, aborting once the
/// accumulated bytes exceed [`http_max_response_bytes`]. Used in place
/// of the unbounded `Response::into_string()`.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_capped_text_sync(resp: ureq::Response) -> Result<String, String> {
    use std::io::Read;
    let cap = http_max_response_bytes();
    let mut buf: Vec<u8> = Vec::new();
    resp.into_reader()
        .take((cap as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() > cap {
        return Err(format!(
            "HTTP response exceeded {} bytes (SOLI_HTTP_MAX_RESPONSE_BYTES)",
            cap
        ));
    }
    String::from_utf8(buf).map_err(|e| format!("invalid UTF-8 in response body: {}", e))
}

/// User-facing HTTP client — used by `HTTP.*` builtins and SOAP. URL
/// comes from user Soli code, so DNS rebinding is a real threat:
/// `SsrfBlockingResolver` filters resolved IPs through `is_blocked_ip`
/// at connect time, closing the TOCTOU between `validate_url_for_ssrf`
/// and the actual TCP connect. Same SEC-007 redirect policy as the
/// internal client.
#[cfg(not(target_arch = "wasm32"))]
pub fn get_user_http_client() -> &'static Client {
    user_http_client(true)
}

/// The user client for one request: the SEC-007 redirect-following one, or
/// with `follow_redirects == false` its twin that returns a 3xx as-is. Both
/// carry the same resolver, pool sizing, timeouts and TLS floor.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn user_http_client(follow_redirects: bool) -> &'static Client {
    if follow_redirects {
        USER_HTTP_CLIENT.get_or_init(|| build_user_http_client(build_ssrf_redirect_policy()))
    } else {
        USER_HTTP_CLIENT_NO_REDIRECT
            .get_or_init(|| build_user_http_client(reqwest::redirect::Policy::none()))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn build_user_http_client(redirect: reqwest::redirect::Policy) -> Client {
    {
        Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            // Match get_http_client's 15s floor: a longer client idle than the
            // peer's keep-alive window lets the pool hand back a connection the
            // server already dropped, stalling the reuse for seconds (see
            // get_http_client). External APIs commonly close idle keep-alives
            // near 60s, so keep this well under it.
            .pool_idle_timeout(std::time::Duration::from_secs(15))
            .pool_max_idle_per_host(8)
            .tcp_keepalive(std::time::Duration::from_secs(60))
            .redirect(redirect)
            .dns_resolver(std::sync::Arc::new(SsrfBlockingResolver))
            // SEC-042: same TLS-1.2 floor as the internal client (see
            // `get_http_client`).
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .build()
            .expect("Failed to create user HTTP client")
    }
}
#[cfg(target_arch = "wasm32")]
/// On the edge build reqwest is `fetch`: no pool, resolver, redirect policy or
/// TLS floor to set. `validate_url_for_ssrf` still screens every URL up front;
/// redirects are followed by the runtime, which cannot reach private networks.
pub fn get_user_http_client() -> &'static Client {
    USER_HTTP_CLIENT.get_or_init(|| {
        Client::builder()
            .build()
            .expect("Failed to create user HTTP client")
    })
}

/// The edge build has one client: `fetch` follows redirects itself and
/// reqwest's wasm backend exposes no `redirect: "manual"`, so
/// [`extract_follow_redirects`] refuses `false` there before a request is
/// built.
#[cfg(target_arch = "wasm32")]
pub(crate) fn user_http_client(_follow_redirects: bool) -> &'static Client {
    get_user_http_client()
}

/// Shared `ureq::Agent` for the HTTP class. SEC-007: redirects are
/// disabled (`redirects(0)`) — ureq has no per-redirect callback hook,
/// so the only safe option is to refuse the auto-follow and surface the
/// 3xx response to the caller. Apps that need transparent redirect
/// support should use the reqwest-backed paths (Model queries / async
/// futures), which install a custom policy that re-runs
/// `validate_url_for_ssrf` on each hop.
///
/// SEC-042: TLS minimum is governed by ureq's default `tls` feature,
/// which uses rustls — and rustls only implements TLS 1.2 and 1.3, so a
/// downgrade to 1.0/1.1 isn't reachable from this agent today.
/// `AgentBuilder` has no `.min_tls_version` knob; if the feature flag
/// were ever swapped to `native-tls`, the floor would need to be
/// re-asserted via a custom `tls_connector`.
#[cfg(not(target_arch = "wasm32"))]
static UREQ_AGENT: OnceLock<ureq::Agent> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
pub fn ureq_agent() -> &'static ureq::Agent {
    UREQ_AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout(std::time::Duration::from_secs(30))
            .redirects(0)
            .build()
    })
}

#[allow(clippy::arc_with_non_send_sync)]
fn spawn_http_future<F>(f: F, kind: HttpFutureKind) -> Value
where
    F: FnOnce() -> Result<String, String> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    offload(move || {
        let result = f();
        let _ = tx.send(result);
    });
    crate::interpreter::value::note_future_created();
    Value::Future(Arc::new(Mutex::new(FutureState::Pending {
        receiver: rx,
        kind,
    })))
}

/// SEC-015a: route a fallback (no-shared-tokio-handle) HTTP call through
/// the user-facing reqwest client instead of `ureq_agent()`. The reqwest
/// client carries `SsrfBlockingResolver` from SEC-015 — every connect-time
/// DNS lookup goes through the same blocked-IP filter as
/// `validate_url_for_ssrf`, closing the DNS-rebinding TOCTOU. `ureq` has
/// no DNS-resolver hook, so any code path that calls `ureq_agent()` for a
/// user-supplied URL is rebinding-vulnerable.
///
/// Builds a private current-thread runtime per call. CLI HTTP usage is
/// infrequent and the build cost is sub-millisecond, so a thread-local
/// cache buys nothing — we'd be on a fresh thread anyway.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
fn run_user_http_request<F, Fut, T>(f: F) -> Result<T, String>
where
    F: FnOnce(reqwest::Client) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>> + MaybeSend + 'static,
    T: MaybeSend + 'static,
{
    run_user_http_request_with(true, f)
}

/// [`run_user_http_request`] on the client [`user_http_client`] picks for
/// `follow_redirects`.
fn run_user_http_request_with<F, Fut, T>(follow_redirects: bool, f: F) -> Result<T, String>
where
    F: FnOnce(reqwest::Client) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>> + MaybeSend + 'static,
    T: MaybeSend + 'static,
{
    let client = user_http_client(follow_redirects).clone();
    block_on_user_http(f(client))
}

fn value_to_json(value: &Value) -> Result<String, String> {
    crate::interpreter::value::stringify_to_string(value)
}

/// Per-call request timeout. Reads a `timeout` key (in **seconds**, given as
/// an `Int` or `Float`) from an options hash and converts it to a `Duration`,
/// overriding the client-wide 30s default for this one request. Returns
/// `Ok(None)` when no options hash is supplied, it isn't a hash, or it has no
/// `timeout` key (or the key is null) — in which case the client default
/// applies. A non-numeric or non-positive value is a hard error so a typo
/// fails loudly instead of being silently ignored.
fn extract_timeout(options: Option<&Value>) -> Result<Option<std::time::Duration>, String> {
    let Some(Value::Hash(hash)) = options else {
        return Ok(None);
    };
    let hash = hash.borrow();
    let raw = match hash.get(&HashKey::String("timeout".into())) {
        Some(v) => v,
        None => return Ok(None),
    };
    let secs = match raw {
        Value::Int(n) => *n as f64,
        Value::Float(f) => *f,
        Value::Null => return Ok(None),
        other => {
            return Err(format!(
                "HTTP timeout must be a number of seconds, got {}",
                other.type_name()
            ))
        }
    };
    if !secs.is_finite() || secs <= 0.0 {
        return Err(format!(
            "HTTP timeout must be a positive number of seconds, got {}",
            secs
        ));
    }
    Ok(Some(std::time::Duration::from_secs_f64(secs)))
}

/// Apply an optional per-call timeout to a request builder, leaving it
/// untouched (client default applies) when `None`.
fn apply_timeout(
    builder: reqwest::RequestBuilder,
    timeout: Option<std::time::Duration>,
) -> reqwest::RequestBuilder {
    match timeout {
        Some(d) => builder.timeout(d),
        None => builder,
    }
}

/// Per-call request options shared by every `HTTP.<verb>` builtin: the
/// `timeout` (seconds) and `headers` keys of the trailing options hash.
#[derive(Debug, Clone, PartialEq)]
struct RequestOptions {
    timeout: Option<std::time::Duration>,
    headers: Vec<(String, String)>,
    /// `follow_redirects` (default true) — see [`extract_follow_redirects`].
    follow_redirects: bool,
    /// `response` (default text) — see [`extract_response_mode`].
    response: ResponseMode,
}

impl Default for RequestOptions {
    fn default() -> Self {
        RequestOptions {
            timeout: None,
            headers: Vec::new(),
            follow_redirects: true,
            response: ResponseMode::Text,
        }
    }
}

impl RequestOptions {
    /// True when the caller supplied `name` (case-insensitively) in `headers`.
    fn has_header(&self, name: &str) -> bool {
        self.headers
            .iter()
            .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
    }

    /// Apply the options to a request builder. `defaults` are the headers the
    /// builtin would normally set on its own (`Content-Type`, `Accept`); each
    /// one is only added when the caller did not override it, so
    /// `HTTP.post(url, body, {"headers": {"Content-Type": "..."}})` sends a
    /// single `Content-Type`. Caller headers are added after the defaults,
    /// then the timeout.
    fn apply(
        &self,
        mut builder: reqwest::RequestBuilder,
        defaults: &[(&str, &str)],
    ) -> reqwest::RequestBuilder {
        for (name, value) in defaults {
            if !self.has_header(name) {
                builder = builder.header(*name, *value);
            }
        }
        for (name, value) in &self.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        apply_timeout(builder, self.timeout)
    }
}

/// Read the `headers` key of an options hash into `(name, value)` pairs.
/// Missing / `null` yields an empty list; anything but a hash is a hard
/// error, as is a header name or value reqwest would refuse (the failure
/// would otherwise surface at `.send()` as an opaque "builder error").
/// String values are sent verbatim; other scalars are stringified the same
/// way `HTTP.request` does; a `null` value skips the header.
fn extract_headers(options: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    let Some(Value::Hash(hash)) = options else {
        return Ok(Vec::new());
    };
    let hash = hash.borrow();
    let raw = match hash.get(&HashKey::String("headers".into())) {
        Some(Value::Null) | None => return Ok(Vec::new()),
        Some(v) => v,
    };
    let Value::Hash(headers) = raw else {
        return Err(format!(
            "HTTP headers must be a hash of name => value, got {}",
            raw.type_name()
        ));
    };
    let mut out = Vec::new();
    for (key, value) in headers.borrow().iter() {
        let name = match key {
            HashKey::String(s) => s.to_string(),
            other => {
                return Err(format!(
                    "HTTP header names must be strings, got {:?}",
                    other
                ))
            }
        };
        let value = match value {
            Value::String(s) => s.to_string(),
            Value::Null => continue,
            other => format!("{}", other),
        };
        validate_header(&name, &value)?;
        out.push((name, value));
    }
    Ok(out)
}

/// Message-framing headers the client derives from the body. A caller-supplied
/// `Content-Length` is sent verbatim by hyper (a mismatch desyncs the upstream
/// connection — request smuggling if the value came from an inbound request),
/// so both are refused rather than silently honoured.
const FRAMING_HEADERS: [&str; 2] = ["content-length", "transfer-encoding"];

/// Validate one caller-supplied request header before it reaches the builder.
///
/// The value is deliberately **not** echoed in the error: the header that
/// most often fails (a pasted token with a trailing newline) is a credential,
/// and the message ends up in the error page, the app log and any
/// `catch`-and-log site.
fn validate_header(name: &str, value: &str) -> Result<(), String> {
    reqwest::header::HeaderName::from_bytes(name.as_bytes())
        .map_err(|_| format!("Invalid HTTP header name: {:?}", name))?;
    if FRAMING_HEADERS
        .iter()
        .any(|framing| name.eq_ignore_ascii_case(framing))
    {
        return Err(format!(
            "HTTP header {} is derived from the body and cannot be set",
            name
        ));
    }
    reqwest::header::HeaderValue::from_str(value).map_err(|_| {
        format!(
            "Invalid value for HTTP header {}: must be visible ASCII with no CR/LF",
            name
        )
    })?;
    Ok(())
}

/// Parse the trailing options hash of an `HTTP.<verb>` call: `timeout`
/// (see [`extract_timeout`]) and `headers` (see [`extract_headers`]).
fn extract_options(options: Option<&Value>) -> Result<RequestOptions, String> {
    Ok(RequestOptions {
        timeout: extract_timeout(options)?,
        headers: extract_headers(options)?,
        follow_redirects: extract_follow_redirects(options)?,
        response: extract_response_mode(options)?,
    })
}

/// Read the `follow_redirects` key of an options hash. Missing / `null` is
/// `true`: up to 10 hops are followed, each re-checked against the SSRF
/// blocklist. `false` returns the first answer as-is — a 3xx with its
/// `location` header — for a caller that handles the redirect itself.
/// Anything but a Bool is a hard error, so `"false"` cannot quietly follow.
/// On the edge build `false` is refused: `fetch` always follows.
fn extract_follow_redirects(options: Option<&Value>) -> Result<bool, String> {
    let Some(Value::Hash(hash)) = options else {
        return Ok(true);
    };
    match hash
        .borrow()
        .get(&HashKey::String("follow_redirects".into()))
    {
        None | Some(Value::Null) => Ok(true),
        #[cfg(target_arch = "wasm32")]
        Some(Value::Bool(false)) => Err(
            "HTTP follow_redirects: false is not supported on the edge build: fetch follows redirects itself"
                .to_string(),
        ),
        Some(Value::Bool(follow)) => Ok(*follow),
        Some(other) => Err(format!(
            "HTTP follow_redirects must be true or false, got {}",
            other.type_name()
        )),
    }
}

/// An outgoing request body: text (a String, or a Hash sent as JSON), raw
/// bytes (an Array of Ints 0..=255 — what `slurp(path, "binary")` and
/// `Base64.decode` return), or a `multipart/form-data` form (a Hash, with the
/// `"multipart": true` option). There used to be no way to send bytes: an
/// Array was refused by `HTTP.post` and stringified (`"[0, 1, …]"`) by
/// `HTTP.request`, and a hand-built multipart body through a String
/// re-encoded every byte ≥ 0x80 as UTF-8.
#[derive(Debug, Clone, PartialEq)]
enum OutgoingBody {
    Text(String),
    Bytes(Vec<u8>),
    Multipart(Vec<MultipartPart>),
}

#[derive(Debug, Clone, PartialEq)]
struct MultipartPart {
    name: String,
    data: MultipartData,
}

#[derive(Debug, Clone, PartialEq)]
enum MultipartData {
    Text(String),
    File {
        bytes: Vec<u8>,
        filename: Option<String>,
        content_type: Option<String>,
    },
}

impl OutgoingBody {
    /// Put the body on the request. A multipart form sets its own
    /// `Content-Type` (with the boundary), so it has no default here.
    fn attach(self, builder: reqwest::RequestBuilder) -> Result<reqwest::RequestBuilder, String> {
        Ok(match self {
            OutgoingBody::Text(text) => builder.body(text),
            OutgoingBody::Bytes(bytes) => builder.body(bytes),
            OutgoingBody::Multipart(parts) => {
                let mut form = reqwest::multipart::Form::new();
                for part in parts {
                    let built = match part.data {
                        MultipartData::Text(text) => reqwest::multipart::Part::text(text),
                        MultipartData::File {
                            bytes,
                            filename,
                            content_type,
                        } => {
                            let mut file = reqwest::multipart::Part::bytes(bytes);
                            if let Some(name) = filename {
                                file = file.file_name(name);
                            }
                            file.mime_str(
                                content_type
                                    .as_deref()
                                    .unwrap_or("application/octet-stream"),
                            )
                            .map_err(|e| format!("multipart content_type: {e}"))?
                        }
                    };
                    form = form.part(part.name, built);
                }
                builder.multipart(form)
            }
        })
    }
}

/// The body argument of `HTTP.post`/`put`/`patch`/`request`, and the
/// `Content-Type` it implies (`None` for multipart, which sets its own).
fn outgoing_body(
    value: &Value,
    options: Option<&Value>,
    caller: &str,
) -> Result<(OutgoingBody, Option<&'static str>), String> {
    let multipart = matches!(options, Some(Value::Hash(h))
        if matches!(h.borrow().get(&HashKey::String("multipart".into())), Some(Value::Bool(true))));
    if multipart {
        let Value::Hash(fields) = value else {
            return Err(format!(
                "{caller} with \"multipart\": true expects a hash of fields, got {}",
                value.type_name()
            ));
        };
        let mut parts = Vec::new();
        for (key, field) in fields.borrow().iter() {
            let HashKey::String(name) = key else {
                return Err(format!("{caller}: multipart field names must be strings"));
            };
            match field {
                // `tags[]`-style repeated fields.
                Value::Array(items) => {
                    for item in items.borrow().iter() {
                        parts.push(multipart_part(name, item, caller)?);
                    }
                }
                Value::Null => {}
                other => parts.push(multipart_part(name, other, caller)?),
            }
        }
        return Ok((OutgoingBody::Multipart(parts), None));
    }
    match value {
        Value::String(s) => Ok((OutgoingBody::Text(s.to_string()), Some("text/plain"))),
        Value::Hash(_) => Ok((
            OutgoingBody::Text(value_to_json(value)?),
            Some("application/json"),
        )),
        Value::Array(_) => Ok((
            OutgoingBody::Bytes(bytes_from_array(value, caller)?),
            Some("application/octet-stream"),
        )),
        other => Err(format!(
            "{caller} expects a string, hash or byte-array body, got {}",
            other.type_name()
        )),
    }
}

/// An Array of Ints 0..=255 as bytes.
fn bytes_from_array(value: &Value, caller: &str) -> Result<Vec<u8>, String> {
    let Value::Array(items) = value else {
        return Err(format!("{caller}: expected an array of bytes"));
    };
    items
        .borrow()
        .iter()
        .map(|item| match item {
            Value::Int(n) if (0..=255).contains(n) => Ok(*n as u8),
            other => Err(format!(
                "{caller}: a byte-array body holds Ints 0..=255, found {}",
                match other {
                    Value::Int(n) => n.to_string(),
                    v => v.type_name(),
                }
            )),
        })
        .collect()
}

/// The file of a multipart `{"path": "…"}` part, under the rules of
/// `File.read`: inside the app root and through no symlink once a jail is
/// installed (`soli serve`, the job worker). The hash may well come from a
/// request parameter, and what is read here leaves for another server. A
/// script has no jail and opens any path, symlinks included.
fn read_part_file(path: &str, name: &str, caller: &str) -> Result<Vec<u8>, String> {
    use crate::interpreter::builtins::file;
    use std::io::Read;
    // `resolve_readable_path` adds the parentheses to the name it is given.
    let resolved = file::resolve_readable_path(path, caller.trim_end_matches("()"))?;
    let mut bytes = Vec::new();
    file::open_for_read(&resolved, file::jail_root().is_none())
        .and_then(|mut opened| opened.read_to_end(&mut bytes))
        .map_err(|e| format!("{caller}: multipart field \"{name}\" cannot read {path}: {e}"))?;
    Ok(bytes)
}

/// One multipart field. A scalar is a text part; a Hash is a file part —
/// `{"path": "…"}` reads the file, `{"bytes": [...]}` or `{"content": "…"}`
/// carries it inline, with optional `filename` and `content_type`.
fn multipart_part(name: &str, value: &Value, caller: &str) -> Result<MultipartPart, String> {
    let data = match value {
        Value::String(s) => MultipartData::Text(s.to_string()),
        Value::Int(_) | Value::Float(_) | Value::Decimal(_) | Value::Bool(_) => {
            MultipartData::Text(value.to_string())
        }
        Value::Hash(spec) => {
            let spec = spec.borrow();
            let get = |k: &str| spec.get(&HashKey::String(k.into())).cloned();
            let text = |k: &str| -> Result<Option<String>, String> {
                match get(k) {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::String(s)) => Ok(Some(s.to_string())),
                    Some(other) => Err(format!(
                        "{caller}: multipart field \"{name}\" `{k}` must be a string, got {}",
                        other.type_name()
                    )),
                }
            };
            let path = text("path")?;
            let bytes = match (&path, get("bytes"), text("content")?) {
                (Some(path), None, None) => read_part_file(path, name, caller)?,
                (None, Some(array), None) => bytes_from_array(&array, caller)?,
                (None, None, Some(content)) => content.into_bytes(),
                _ => {
                    return Err(format!(
                        "{caller}: multipart field \"{name}\" needs exactly one of \
                         `path`, `bytes` or `content`"
                    ))
                }
            };
            let filename = text("filename")?.or_else(|| {
                path.as_deref().and_then(|p| {
                    std::path::Path::new(p)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                })
            });
            MultipartData::File {
                bytes,
                filename,
                content_type: text("content_type")?,
            }
        }
        other => {
            return Err(format!(
                "{caller}: multipart field \"{name}\" must be a string, number, bool or file \
                 hash, got {}",
                other.type_name()
            ))
        }
    };
    Ok(MultipartPart {
        name: name.to_string(),
        data,
    })
}

/// Send a reqwest request, recording method/url/status/duration in the
/// per-request HTTP log when dev mode is on. Returns the response on success
/// or the original error string on failure.
///
/// With tracing on, the request also carries the W3C `traceparent` (and the
/// inbound `tracestate`) naming the CLIENT span recorded for it, unless the
/// caller set those headers itself — see `serve::otel_propagation`. Runs on
/// the calling thread (`block_on_user_http` polls it there), which is where
/// the trace being served lives.
pub(crate) async fn send_logged(
    method: &str,
    url: &str,
    builder: reqwest::RequestBuilder,
) -> Result<reqwest::Response, String> {
    let outbound = crate::serve::otel_propagation::OutboundCall::begin();
    // Either log enables timing capture — http_log for the queries panel,
    // span_log for the flamegraph. They share the same `start` instant.
    let logging = crate::interpreter::builtins::http_log::is_enabled()
        || crate::serve::span_log::is_enabled();
    let start = logging.then(web_time::Instant::now);
    let sent = match with_trace_headers(builder, outbound.as_ref()) {
        Ok(builder) => builder.send().await,
        Err(e) => Err(e),
    };
    let span = outbound.and_then(|call| call.span);
    match sent {
        Ok(resp) => {
            if let Some(s) = start {
                crate::interpreter::builtins::http_log::record_call(
                    method.to_string(),
                    url.to_string(),
                    resp.status().as_u16(),
                    s.elapsed().as_secs_f64() * 1000.0,
                    None,
                    s,
                    span,
                );
            }
            Ok(resp)
        }
        Err(e) => {
            // Cause chain included: "error sending request for url (…)" alone
            // never says whether it was DNS, TLS, a closed connection or a dead
            // reactor.
            let msg = describe_request_error(&e);
            if let Some(s) = start {
                crate::interpreter::builtins::http_log::record_call(
                    method.to_string(),
                    url.to_string(),
                    0,
                    s.elapsed().as_secs_f64() * 1000.0,
                    Some(msg.clone()),
                    s,
                    span,
                );
            }
            Err(msg)
        }
    }
}

/// Add the trace headers of `call` to a built request, keeping any
/// `traceparent` / `tracestate` the caller set. A builder that does not build
/// returns its error, which `send` would have returned anyway.
#[cfg(not(target_arch = "wasm32"))]
fn with_trace_headers(
    builder: reqwest::RequestBuilder,
    call: Option<&crate::serve::otel_propagation::OutboundCall>,
) -> Result<reqwest::RequestBuilder, reqwest::Error> {
    let Some(call) = call else {
        return Ok(builder);
    };
    let (client, request) = builder.build_split();
    let mut request = request?;
    let missing = call.headers_missing(|name| request.headers().contains_key(name));
    for (name, value) in missing {
        if let Ok(value) = reqwest::header::HeaderValue::from_str(&value) {
            request.headers_mut().insert(name, value);
        }
    }
    Ok(reqwest::RequestBuilder::from_parts(client, request))
}
/// The edge build serves no OTLP trace: nothing to add.
#[cfg(target_arch = "wasm32")]
fn with_trace_headers(
    builder: reqwest::RequestBuilder,
    _call: Option<&crate::serve::otel_propagation::OutboundCall>,
) -> Result<reqwest::RequestBuilder, reqwest::Error> {
    Ok(builder)
}

pub fn register_http_class(env: &mut Environment) {
    let mut http_static_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();

    http_static_methods.insert(
        "get".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.get",
            CallShape::up_to(2).options(1, HTTP_OPTIONS),
            |args| {
                if args.is_empty() {
                    return Err("HTTP.get() requires a URL".to_string());
                }
                let url = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "HTTP.get() expects string URL, got {}",
                            other.type_name()
                        ))
                    }
                };

                validate_url_for_ssrf(&url)?;

                let opts = extract_options(args.get(1))?;
                let follow = opts.follow_redirects;
                let mode = opts.response;

                match get_tokio_handle() {
                    Some(_) => {
                        let client = user_http_client(follow).clone();
                        match block_on_user_http(async move {
                            let resp = send_logged("GET", &url, opts.apply(client.get(&*url), &[]))
                                .await?;

                            let status = resp.status();
                            if !status.is_success() {
                                let body = read_capped_text_async(resp).await.unwrap_or_default();
                                return Err(format!("HTTP {} error: {}", status.as_u16(), body));
                            }

                            read_response_body(resp, mode).await
                        }) {
                            Ok(body) => Ok(body.into_value()),
                            Err(e) => Err(e),
                        }
                    }
                    _ => Ok(spawn_http_future(
                        move || {
                            run_user_http_request_with(follow, move |client| async move {
                                let resp =
                                    opts.apply(client.get(&*url), &[]).send().await.map_err(
                                        |e| {
                                            format!(
                                                "HTTP request failed: {}",
                                                describe_request_error(&e)
                                            )
                                        },
                                    )?;
                                let status = resp.status();
                                if !status.is_success() {
                                    let body =
                                        read_capped_text_async(resp).await.unwrap_or_default();
                                    return Err(format!(
                                        "HTTP {} error: {}",
                                        status.as_u16(),
                                        body
                                    ));
                                }
                                read_response_body(resp, mode)
                                    .await
                                    .map(ResponseBody::into_wire)
                            })
                        },
                        body_future_kind(mode),
                    )),
                }
            },
        )),
    );

    http_static_methods.insert(
        "post".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.post",
            CallShape::up_to(3).options(2, HTTP_BODY_OPTIONS),
            |args| {
                if args.len() < 2 {
                    return Err("HTTP.post() requires a URL and body".to_string());
                }
                let url = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "HTTP.post() expects string URL, got {}",
                            other.type_name()
                        ))
                    }
                };

                validate_url_for_ssrf(&url)?;

                let (body, content_type) = outgoing_body(&args[1], args.get(2), "HTTP.post()")?;

                let opts = extract_options(args.get(2))?;
                let follow = opts.follow_redirects;
                let mode = opts.response;

                match get_tokio_handle() {
                    Some(_) => {
                        let client = user_http_client(follow).clone();
                        match block_on_user_http(async move {
                            let defaults: Vec<(&str, &str)> = content_type
                                .map(|ct| ("Content-Type", ct))
                                .into_iter()
                                .collect();
                            let req = opts.apply(body.attach(client.post(&*url))?, &defaults);
                            let resp = send_logged("POST", &url, req).await?;

                            let status = resp.status();
                            if !status.is_success() {
                                let body = read_capped_text_async(resp).await.unwrap_or_default();
                                return Err(format!("HTTP {} error: {}", status.as_u16(), body));
                            }

                            read_response_body(resp, mode).await
                        }) {
                            Ok(body) => Ok(body.into_value()),
                            Err(e) => Err(e),
                        }
                    }
                    _ => Ok(spawn_http_future(
                        move || {
                            run_user_http_request_with(follow, move |client| async move {
                                let defaults: Vec<(&str, &str)> = content_type
                                    .map(|ct| ("Content-Type", ct))
                                    .into_iter()
                                    .collect();
                                let resp = opts
                                    .apply(body.attach(client.post(&*url))?, &defaults)
                                    .send()
                                    .await
                                    .map_err(|e| {
                                        format!(
                                            "HTTP request failed: {}",
                                            describe_request_error(&e)
                                        )
                                    })?;
                                let status = resp.status();
                                if !status.is_success() {
                                    let body =
                                        read_capped_text_async(resp).await.unwrap_or_default();
                                    return Err(format!(
                                        "HTTP {} error: {}",
                                        status.as_u16(),
                                        body
                                    ));
                                }
                                read_response_body(resp, mode)
                                    .await
                                    .map(ResponseBody::into_wire)
                            })
                        },
                        body_future_kind(mode),
                    )),
                }
            },
        )),
    );

    http_static_methods.insert(
        "put".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.put",
            CallShape::up_to(3).options(2, HTTP_BODY_OPTIONS),
            |args| {
                if args.len() < 2 {
                    return Err("HTTP.put() requires a URL and body".to_string());
                }
                let url = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "HTTP.put() expects string URL, got {}",
                            other.type_name()
                        ))
                    }
                };

                validate_url_for_ssrf(&url)?;

                let (body, content_type) = outgoing_body(&args[1], args.get(2), "HTTP.put()")?;

                let opts = extract_options(args.get(2))?;
                let follow = opts.follow_redirects;
                let mode = opts.response;

                match get_tokio_handle() {
                    Some(_) => {
                        let client = user_http_client(follow).clone();
                        match block_on_user_http(async move {
                            let defaults: Vec<(&str, &str)> = content_type
                                .map(|ct| ("Content-Type", ct))
                                .into_iter()
                                .collect();
                            let req = opts.apply(body.attach(client.put(&*url))?, &defaults);
                            let resp = send_logged("PUT", &url, req).await?;

                            let status = resp.status();
                            if !status.is_success() {
                                let body = read_capped_text_async(resp).await.unwrap_or_default();
                                return Err(format!("HTTP {} error: {}", status.as_u16(), body));
                            }

                            read_response_body(resp, mode).await
                        }) {
                            Ok(body) => Ok(body.into_value()),
                            Err(e) => Err(e),
                        }
                    }
                    _ => Ok(spawn_http_future(
                        move || {
                            run_user_http_request_with(follow, move |client| async move {
                                let defaults: Vec<(&str, &str)> = content_type
                                    .map(|ct| ("Content-Type", ct))
                                    .into_iter()
                                    .collect();
                                let resp = opts
                                    .apply(body.attach(client.put(&*url))?, &defaults)
                                    .send()
                                    .await
                                    .map_err(|e| {
                                        format!(
                                            "HTTP request failed: {}",
                                            describe_request_error(&e)
                                        )
                                    })?;
                                let status = resp.status();
                                if !status.is_success() {
                                    let body =
                                        read_capped_text_async(resp).await.unwrap_or_default();
                                    return Err(format!(
                                        "HTTP {} error: {}",
                                        status.as_u16(),
                                        body
                                    ));
                                }
                                read_response_body(resp, mode)
                                    .await
                                    .map(ResponseBody::into_wire)
                            })
                        },
                        body_future_kind(mode),
                    )),
                }
            },
        )),
    );

    http_static_methods.insert(
        "patch".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.patch",
            CallShape::up_to(3).options(2, HTTP_BODY_OPTIONS),
            |args| {
                if args.len() < 2 {
                    return Err("HTTP.patch() requires a URL and body".to_string());
                }
                let url = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "HTTP.patch() expects string URL, got {}",
                            other.type_name()
                        ))
                    }
                };

                validate_url_for_ssrf(&url)?;

                let (body, content_type) = outgoing_body(&args[1], args.get(2), "HTTP.patch()")?;

                let opts = extract_options(args.get(2))?;
                let follow = opts.follow_redirects;
                let mode = opts.response;

                match get_tokio_handle() {
                    Some(_) => {
                        let client = user_http_client(follow).clone();
                        match block_on_user_http(async move {
                            let defaults: Vec<(&str, &str)> = content_type
                                .map(|ct| ("Content-Type", ct))
                                .into_iter()
                                .collect();
                            let req = opts.apply(body.attach(client.patch(&*url))?, &defaults);
                            let resp = send_logged("PATCH", &url, req).await?;

                            let status = resp.status();
                            if !status.is_success() {
                                let body = read_capped_text_async(resp).await.unwrap_or_default();
                                return Err(format!("HTTP {} error: {}", status.as_u16(), body));
                            }

                            read_response_body(resp, mode).await
                        }) {
                            Ok(body) => Ok(body.into_value()),
                            Err(e) => Err(e),
                        }
                    }
                    _ => Ok(spawn_http_future(
                        move || {
                            run_user_http_request_with(follow, move |client| async move {
                                let defaults: Vec<(&str, &str)> = content_type
                                    .map(|ct| ("Content-Type", ct))
                                    .into_iter()
                                    .collect();
                                let resp = opts
                                    .apply(body.attach(client.patch(&*url))?, &defaults)
                                    .send()
                                    .await
                                    .map_err(|e| {
                                        format!(
                                            "HTTP request failed: {}",
                                            describe_request_error(&e)
                                        )
                                    })?;
                                let status = resp.status();
                                if !status.is_success() {
                                    let body =
                                        read_capped_text_async(resp).await.unwrap_or_default();
                                    return Err(format!(
                                        "HTTP {} error: {}",
                                        status.as_u16(),
                                        body
                                    ));
                                }
                                read_response_body(resp, mode)
                                    .await
                                    .map(ResponseBody::into_wire)
                            })
                        },
                        body_future_kind(mode),
                    )),
                }
            },
        )),
    );

    http_static_methods.insert(
        "delete".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.delete",
            CallShape::up_to(2).options(1, HTTP_OPTIONS),
            |args| {
                if args.is_empty() {
                    return Err("HTTP.delete() requires a URL".to_string());
                }
                let url = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "HTTP.delete() expects string URL, got {}",
                            other.type_name()
                        ))
                    }
                };

                validate_url_for_ssrf(&url)?;

                let opts = extract_options(args.get(1))?;
                let follow = opts.follow_redirects;
                let mode = opts.response;

                match get_tokio_handle() {
                    Some(_) => {
                        let client = user_http_client(follow).clone();
                        match block_on_user_http(async move {
                            let resp =
                                send_logged("DELETE", &url, opts.apply(client.delete(&*url), &[]))
                                    .await?;

                            let status = resp.status();
                            if !status.is_success() {
                                let body = read_capped_text_async(resp).await.unwrap_or_default();
                                return Err(format!("HTTP {} error: {}", status.as_u16(), body));
                            }

                            read_response_body(resp, mode).await
                        }) {
                            Ok(body) => Ok(body.into_value()),
                            Err(e) => Err(e),
                        }
                    }
                    _ => Ok(spawn_http_future(
                        move || {
                            run_user_http_request_with(follow, move |client| async move {
                                let resp =
                                    opts.apply(client.delete(&*url), &[]).send().await.map_err(
                                        |e| {
                                            format!(
                                                "HTTP request failed: {}",
                                                describe_request_error(&e)
                                            )
                                        },
                                    )?;
                                let status = resp.status();
                                if !status.is_success() {
                                    let body =
                                        read_capped_text_async(resp).await.unwrap_or_default();
                                    return Err(format!(
                                        "HTTP {} error: {}",
                                        status.as_u16(),
                                        body
                                    ));
                                }
                                read_response_body(resp, mode)
                                    .await
                                    .map(ResponseBody::into_wire)
                            })
                        },
                        body_future_kind(mode),
                    )),
                }
            },
        )),
    );

    http_static_methods.insert(
        "head".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.head",
            CallShape::up_to(2).options(1, HTTP_OPTIONS),
            |args| {
                if args.is_empty() {
                    return Err("HTTP.head() requires a URL".to_string());
                }
                let url = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "HTTP.head() expects string URL, got {}",
                            other.type_name()
                        ))
                    }
                };

                validate_url_for_ssrf(&url)?;

                let opts = extract_options(args.get(1))?;
                let follow = opts.follow_redirects;

                match get_tokio_handle() {
                    Some(_) => {
                        let client = user_http_client(follow).clone();
                        match block_on_user_http(async move {
                            let resp =
                                send_logged("HEAD", &url, opts.apply(client.head(&*url), &[]))
                                    .await?;
                            let status = resp.status().as_u16();
                            Ok(format!(
                                "{} {}",
                                status,
                                resp.status().canonical_reason().unwrap_or("")
                            ))
                        }) {
                            Ok(text) => Ok(Value::String(text.into())),
                            Err(e) => Err(e),
                        }
                    }
                    _ => Ok(spawn_http_future(
                        move || {
                            run_user_http_request_with(follow, move |client| async move {
                                let resp =
                                    opts.apply(client.head(&*url), &[]).send().await.map_err(
                                        |e| {
                                            format!(
                                                "HTTP request failed: {}",
                                                describe_request_error(&e)
                                            )
                                        },
                                    )?;
                                let status = resp.status();
                                Ok(format!(
                                    "{} {}",
                                    status.as_u16(),
                                    status.canonical_reason().unwrap_or("")
                                ))
                            })
                        },
                        HttpFutureKind::String,
                    )),
                }
            },
        )),
    );

    // HTTP.download(url, path, options?) -> Int
    //
    // The one call in this class that does not decode: it streams the
    // body to a file under the same cap as every other read, and writes
    // it through the `File` jail, so a picture or a sound a server chose
    // can become an asset the application serves. Blocking on purpose —
    // the caller wants the file on disk before it renders the node that
    // names it, and a future here would only move the wait.
    http_static_methods.insert(
        "download".to_string(),
        Rc::new(NativeFunction::new("HTTP.download", None, |args| {
            if args.len() < 2 {
                return Err("HTTP.download() requires a URL and a path".to_string());
            }
            let url = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "HTTP.download() expects string URL, got {}",
                        other.type_name()
                    ))
                }
            };
            let path = match &args[1] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "HTTP.download() expects string path, got {}",
                        other.type_name()
                    ))
                }
            };

            validate_url_for_ssrf(&url)?;

            let opts = extract_options(args.get(2))?;
            let follow = opts.follow_redirects;
            let fetch = |client: reqwest::Client| {
                let url = url.clone();
                async move {
                    let resp = send_logged("GET", &url, opts.apply(client.get(&*url), &[])).await?;
                    let status = resp.status();
                    if !status.is_success() {
                        return Err(format!("HTTP {} error for {}", status.as_u16(), url));
                    }
                    read_capped_bytes_async(resp).await
                }
            };

            let bytes = match get_tokio_handle() {
                Some(_) => block_on_user_http(fetch(user_http_client(follow).clone()))?,
                _ => run_user_http_request_with(follow, fetch)?,
            };

            let written = bytes.len();
            crate::interpreter::builtins::file::write_bytes_jailed(&path, "HTTP.download", &bytes)?;
            Ok(Value::Int(i64::try_from(written).unwrap_or(i64::MAX)))
        })),
    );

    http_static_methods.insert(
        "get_json".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.get_json",
            CallShape::up_to(2).options(1, HTTP_OPTIONS),
            |args| {
                if args.is_empty() {
                    return Err("HTTP.get_json() requires a URL".to_string());
                }
                let url = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "HTTP.get_json() expects string URL, got {}",
                            other.type_name()
                        ))
                    }
                };

                validate_url_for_ssrf(&url)?;

                let opts = extract_options(args.get(1))?;
                let follow = opts.follow_redirects;
                let mode = opts.response;
                refuse_byte_mode(mode, "HTTP.get_json()")?;

                match get_tokio_handle() {
                    Some(_) => {
                        let client = user_http_client(follow).clone();
                        match block_on_user_http_local(async move {
                            let req =
                                opts.apply(client.get(&*url), &[("Accept", "application/json")]);
                            let resp = send_logged("GET", &url, req).await?;

                            let status = resp.status();
                            if !status.is_success() {
                                let body = read_capped_text_async(resp).await.unwrap_or_default();
                                return Err(format!("HTTP {} error: {}", status.as_u16(), body));
                            }

                            let text = read_response_text(resp, mode).await?;
                            crate::interpreter::value::parse_json(&text)
                                .map_err(|e| format!("Failed to parse JSON: {}", e))
                        }) {
                            Ok(v) => Ok(v),
                            Err(e) => Err(e),
                        }
                    }
                    _ => Ok(spawn_http_future(
                        move || {
                            run_user_http_request_with(follow, move |client| async move {
                                let resp = opts
                                    .apply(client.get(&*url), &[("Accept", "application/json")])
                                    .send()
                                    .await
                                    .map_err(|e| {
                                        format!(
                                            "HTTP request failed: {}",
                                            describe_request_error(&e)
                                        )
                                    })?;
                                let status = resp.status();
                                if !status.is_success() {
                                    let body =
                                        read_capped_text_async(resp).await.unwrap_or_default();
                                    return Err(format!(
                                        "HTTP {} error: {}",
                                        status.as_u16(),
                                        body
                                    ));
                                }
                                read_response_text(resp, mode).await
                            })
                        },
                        HttpFutureKind::Json,
                    )),
                }
            },
        )),
    );

    // HTTP.get_jsonp(url) - Fetch a JSONP endpoint and unwrap the `callback(...)`
    // padding, returning the parsed value. Mirrors get_json but strips the
    // JavaScript wrapper before parsing.
    http_static_methods.insert(
        "get_jsonp".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.get_jsonp",
            CallShape::up_to(2).options(1, HTTP_OPTIONS),
            |args| {
                if args.is_empty() {
                    return Err("HTTP.get_jsonp() requires a URL".to_string());
                }
                let url = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "HTTP.get_jsonp() expects string URL, got {}",
                            other.type_name()
                        ))
                    }
                };

                validate_url_for_ssrf(&url)?;

                let opts = extract_options(args.get(1))?;
                let follow = opts.follow_redirects;
                let mode = opts.response;
                refuse_byte_mode(mode, "HTTP.get_jsonp()")?;

                match get_tokio_handle() {
                    Some(_) => {
                        let client = user_http_client(follow).clone();
                        match block_on_user_http_local(async move {
                            let req = opts.apply(client.get(&*url), &[]);
                            let resp = send_logged("GET", &url, req).await?;

                            let status = resp.status();
                            if !status.is_success() {
                                let body = read_capped_text_async(resp).await.unwrap_or_default();
                                return Err(format!("HTTP {} error: {}", status.as_u16(), body));
                            }

                            let text = read_response_text(resp, mode).await?;
                            let inner = crate::interpreter::jsonp::strip_jsonp_padding(&text)?;
                            crate::interpreter::value::parse_json(inner)
                                .map_err(|e| format!("Failed to parse JSONP: {}", e))
                        }) {
                            Ok(v) => Ok(v),
                            Err(e) => Err(e),
                        }
                    }
                    _ => Ok(spawn_http_future(
                        move || {
                            run_user_http_request_with(follow, move |client| async move {
                                let resp =
                                    opts.apply(client.get(&*url), &[]).send().await.map_err(
                                        |e| {
                                            format!(
                                                "HTTP request failed: {}",
                                                describe_request_error(&e)
                                            )
                                        },
                                    )?;
                                let status = resp.status();
                                if !status.is_success() {
                                    let body =
                                        read_capped_text_async(resp).await.unwrap_or_default();
                                    return Err(format!(
                                        "HTTP {} error: {}",
                                        status.as_u16(),
                                        body
                                    ));
                                }
                                read_response_text(resp, mode).await
                            })
                        },
                        HttpFutureKind::Jsonp,
                    )),
                }
            },
        )),
    );

    http_static_methods.insert(
        "post_json".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.post_json",
            CallShape::up_to(3).options(2, HTTP_BODY_OPTIONS),
            |args| {
                if args.len() < 2 {
                    return Err("HTTP.post_json() requires a URL and data".to_string());
                }
                let url = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "HTTP.post_json() expects string URL, got {}",
                            other.type_name()
                        ))
                    }
                };

                validate_url_for_ssrf(&url)?;

                let json_body = value_to_json(&args[1])?;

                let opts = extract_options(args.get(2))?;
                let follow = opts.follow_redirects;
                let mode = opts.response;
                refuse_byte_mode(mode, "HTTP.post_json()")?;

                match get_tokio_handle() {
                    Some(_) => {
                        let client = user_http_client(follow).clone();
                        match block_on_user_http_local(async move {
                            let req = opts.apply(
                                client.post(&*url).body(json_body),
                                &[("Content-Type", "application/json")],
                            );
                            let resp = send_logged("POST", &url, req).await?;

                            let status = resp.status();
                            if !status.is_success() {
                                let body = read_capped_text_async(resp).await.unwrap_or_default();
                                return Err(format!("HTTP {} error: {}", status.as_u16(), body));
                            }

                            let text = read_response_text(resp, mode).await?;
                            crate::interpreter::value::parse_json(&text)
                                .map_err(|e| format!("Failed to parse JSON: {}", e))
                        }) {
                            Ok(v) => Ok(v),
                            Err(e) => Err(e),
                        }
                    }
                    _ => Ok(spawn_http_future(
                        move || {
                            run_user_http_request_with(follow, move |client| async move {
                                let resp = opts
                                    .apply(
                                        client.post(&*url).body(json_body),
                                        &[("Content-Type", "application/json")],
                                    )
                                    .send()
                                    .await
                                    .map_err(|e| {
                                        format!(
                                            "HTTP request failed: {}",
                                            describe_request_error(&e)
                                        )
                                    })?;
                                let status = resp.status();
                                if !status.is_success() {
                                    let body =
                                        read_capped_text_async(resp).await.unwrap_or_default();
                                    return Err(format!(
                                        "HTTP {} error: {}",
                                        status.as_u16(),
                                        body
                                    ));
                                }
                                read_response_text(resp, mode).await
                            })
                        },
                        HttpFutureKind::Json,
                    )),
                }
            },
        )),
    );

    http_static_methods.insert(
        "put_json".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.put_json",
            CallShape::up_to(3).options(2, HTTP_BODY_OPTIONS),
            |args| {
                if args.len() < 2 {
                    return Err("HTTP.put_json() requires a URL and data".to_string());
                }
                let url = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "HTTP.put_json() expects string URL, got {}",
                            other.type_name()
                        ))
                    }
                };

                validate_url_for_ssrf(&url)?;

                let json_body = value_to_json(&args[1])?;

                let opts = extract_options(args.get(2))?;
                let follow = opts.follow_redirects;
                let mode = opts.response;
                refuse_byte_mode(mode, "HTTP.put_json()")?;

                match get_tokio_handle() {
                    Some(_) => {
                        let client = user_http_client(follow).clone();
                        match block_on_user_http_local(async move {
                            let req = opts.apply(
                                client.put(&*url).body(json_body),
                                &[("Content-Type", "application/json")],
                            );
                            let resp = send_logged("PUT", &url, req).await?;

                            let status = resp.status();
                            if !status.is_success() {
                                let body = read_capped_text_async(resp).await.unwrap_or_default();
                                return Err(format!("HTTP {} error: {}", status.as_u16(), body));
                            }

                            let text = read_response_text(resp, mode).await?;
                            crate::interpreter::value::parse_json(&text)
                                .map_err(|e| format!("Failed to parse JSON: {}", e))
                        }) {
                            Ok(v) => Ok(v),
                            Err(e) => Err(e),
                        }
                    }
                    _ => Ok(spawn_http_future(
                        move || {
                            run_user_http_request_with(follow, move |client| async move {
                                let resp = opts
                                    .apply(
                                        client.put(&*url).body(json_body),
                                        &[("Content-Type", "application/json")],
                                    )
                                    .send()
                                    .await
                                    .map_err(|e| {
                                        format!(
                                            "HTTP request failed: {}",
                                            describe_request_error(&e)
                                        )
                                    })?;
                                let status = resp.status();
                                if !status.is_success() {
                                    let body =
                                        read_capped_text_async(resp).await.unwrap_or_default();
                                    return Err(format!(
                                        "HTTP {} error: {}",
                                        status.as_u16(),
                                        body
                                    ));
                                }
                                read_response_text(resp, mode).await
                            })
                        },
                        HttpFutureKind::Json,
                    )),
                }
            },
        )),
    );

    http_static_methods.insert(
        "patch_json".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.patch_json",
            CallShape::up_to(3).options(2, HTTP_BODY_OPTIONS),
            |args| {
                if args.len() < 2 {
                    return Err("HTTP.patch_json() requires a URL and data".to_string());
                }
                let url = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "HTTP.patch_json() expects string URL, got {}",
                            other.type_name()
                        ))
                    }
                };

                validate_url_for_ssrf(&url)?;

                let json_body = value_to_json(&args[1])?;

                let opts = extract_options(args.get(2))?;
                let follow = opts.follow_redirects;
                let mode = opts.response;
                refuse_byte_mode(mode, "HTTP.patch_json()")?;

                match get_tokio_handle() {
                    Some(_) => {
                        let client = user_http_client(follow).clone();
                        match block_on_user_http_local(async move {
                            let req = opts.apply(
                                client.patch(&*url).body(json_body),
                                &[("Content-Type", "application/json")],
                            );
                            let resp = send_logged("PATCH", &url, req).await?;

                            let status = resp.status();
                            if !status.is_success() {
                                let body = read_capped_text_async(resp).await.unwrap_or_default();
                                return Err(format!("HTTP {} error: {}", status.as_u16(), body));
                            }

                            let text = read_response_text(resp, mode).await?;
                            crate::interpreter::value::parse_json(&text)
                                .map_err(|e| format!("Failed to parse JSON: {}", e))
                        }) {
                            Ok(v) => Ok(v),
                            Err(e) => Err(e),
                        }
                    }
                    _ => Ok(spawn_http_future(
                        move || {
                            run_user_http_request_with(follow, move |client| async move {
                                let resp = opts
                                    .apply(
                                        client.patch(&*url).body(json_body),
                                        &[("Content-Type", "application/json")],
                                    )
                                    .send()
                                    .await
                                    .map_err(|e| {
                                        format!(
                                            "HTTP request failed: {}",
                                            describe_request_error(&e)
                                        )
                                    })?;
                                let status = resp.status();
                                if !status.is_success() {
                                    let body =
                                        read_capped_text_async(resp).await.unwrap_or_default();
                                    return Err(format!(
                                        "HTTP {} error: {}",
                                        status.as_u16(),
                                        body
                                    ));
                                }
                                read_response_text(resp, mode).await
                            })
                        },
                        HttpFutureKind::Json,
                    )),
                }
            },
        )),
    );

    http_static_methods.insert(
        "request".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.request",
            CallShape::up_to(4),
            |args| {
                if args.len() < 2 {
                    return Err("HTTP.request() requires at least method and URL".to_string());
                }

                let method = match &args[0] {
                    Value::String(s) => s.to_uppercase(),
                    other => {
                        return Err(format!(
                            "HTTP.request() method must be string, got {}",
                            other.type_name()
                        ))
                    }
                };

                let url = match &args[1] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "HTTP.request() URL must be string, got {}",
                            other.type_name()
                        ))
                    }
                };

                validate_url_for_ssrf(&url)?;

                // The 3rd arg is a flat headers hash. A `timeout` key (seconds) is
                // pulled out as the per-call timeout rather than sent as a header,
                // and a nested `headers` hash is merged in so the same options
                // shape as `HTTP.get(url, {"headers": ...})` works here too.
                let timeout = extract_timeout(args.get(2))?;
                let follow = extract_follow_redirects(args.get(2))?;
                let mode = extract_response_mode(args.get(2))?;

                let mut headers_vec: Vec<(String, String)> = extract_headers(args.get(2))?;
                if args.len() > 2 {
                    if let Value::Hash(headers) = &args[2] {
                        for (key, value) in headers.borrow().iter() {
                            let key_str = match key {
                                HashKey::String(s) => s.clone(),
                                _ => continue,
                            };
                            if matches!(
                                key_str.as_ref(),
                                "timeout"
                                    | "headers"
                                    | "multipart"
                                    | "follow_redirects"
                                    | "response"
                            ) {
                                continue;
                            }
                            let value_str = match value {
                                Value::String(s) => s.clone(),
                                Value::Null => continue,
                                _ => format!("{}", value).into(),
                            };
                            validate_header(&key_str, &value_str)?;
                            headers_vec.push((key_str.to_string(), value_str.to_string()));
                        }
                    }
                }

                // Same body rules as `HTTP.post` (a byte Array is sent raw, a
                // Hash as JSON, or as multipart with `"multipart": true` in the
                // 3rd argument) — except that no Content-Type is implied: the
                // headers here are the caller's.
                let body_opt: Option<OutgoingBody> = match args.get(3) {
                    None => None,
                    Some(Value::Null) => Some(OutgoingBody::Text(String::new())),
                    Some(v @ (Value::String(_) | Value::Hash(_) | Value::Array(_))) => {
                        Some(outgoing_body(v, args.get(2), "HTTP.request()")?.0)
                    }
                    Some(other) => Some(OutgoingBody::Text(format!("{}", other))),
                };

                match get_tokio_handle() {
                    Some(_) => {
                        let client = user_http_client(follow).clone();
                        let method_clone = method.clone();
                        let body_opt_clone = body_opt.clone();
                        let headers_vec_clone = headers_vec.clone();
                        match block_on_user_http_local(async move {
                            let mut request = match method_clone.as_str() {
                                "GET" => client.get(&*url),
                                "POST" => client.post(&*url),
                                "PUT" => client.put(&*url),
                                "DELETE" => client.delete(&*url),
                                "PATCH" => client.patch(&*url),
                                "HEAD" => client.head(&*url),
                                _ => {
                                    return Err(format!(
                                        "Unsupported HTTP method: {}",
                                        method_clone
                                    ))
                                }
                            };

                            for (key, value) in &headers_vec_clone {
                                request = request.header(key.as_str(), value.as_str());
                            }

                            if let Some(body) = body_opt_clone {
                                request = body.attach(request)?;
                            }

                            let request = apply_timeout(request, timeout);
                            let resp = send_logged(&method_clone, &url, request).await?;

                            let status = resp.status().as_u16();
                            let status_text =
                                resp.status().canonical_reason().unwrap_or("").to_string();

                            let headers = response_headers_hash(header_map_pairs(resp.headers()));

                            let body = read_response_body(resp, mode).await?;

                            create_http_response(status, status_text, headers, body)
                        }) {
                            Ok(v) => Ok(v),
                            Err(e) => Err(e),
                        }
                    }
                    _ => {
                        let method_clone = method.clone();
                        let body_opt_clone = body_opt.clone();
                        let headers_vec_clone = headers_vec.clone();
                        Ok(spawn_http_future(
                            move || {
                                run_user_http_request_with(follow, move |client| async move {
                                    let mut request = match method_clone.as_str() {
                                        "GET" => client.get(&*url),
                                        "POST" => client.post(&*url),
                                        "PUT" => client.put(&*url),
                                        "DELETE" => client.delete(&*url),
                                        "PATCH" => client.patch(&*url),
                                        "HEAD" => client.head(&*url),
                                        _ => {
                                            return Err(format!(
                                                "Unsupported HTTP method: {}",
                                                method_clone
                                            ))
                                        }
                                    };

                                    for (key, value) in &headers_vec_clone {
                                        request = request.header(key.as_str(), value.as_str());
                                    }

                                    if let Some(body) = body_opt_clone {
                                        request = body.attach(request)?;
                                    }

                                    let request = apply_timeout(request, timeout);
                                    let resp = request.send().await.map_err(|e| {
                                        format!(
                                            "HTTP request failed: {}",
                                            describe_request_error(&e)
                                        )
                                    })?;

                                    let status = resp.status().as_u16();
                                    let status_text =
                                        resp.status().canonical_reason().unwrap_or("").to_string();

                                    let headers_map =
                                        response_headers_json(header_map_pairs(resp.headers()));

                                    let body = read_response_body(resp, mode).await?.into_wire();

                                    let result = serde_json::json!({
                                        "status": status,
                                        "status_text": status_text,
                                        "headers": headers_map,
                                        "body": body
                                    });

                                    Ok(result.to_string())
                                })
                            },
                            if mode == ResponseMode::Binary {
                                HttpFutureKind::FullResponseBytes
                            } else {
                                HttpFutureKind::FullResponse
                            },
                        ))
                    }
                }
            },
        )),
    );

    http_static_methods.insert(
        "json_parse".to_string(),
        Rc::new(NativeFunction::new("HTTP.json_parse", Some(1), |args| {
            let json_str = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "HTTP.json_parse() expects string, got {}",
                        other.type_name()
                    ))
                }
            };

            crate::interpreter::value::parse_json(&json_str)
                .map_err(|e| format!("Failed to parse JSON: {}", e))
        })),
    );

    http_static_methods.insert(
        "json_stringify".to_string(),
        Rc::new(NativeFunction::new(
            "HTTP.json_stringify",
            Some(1),
            |args| value_to_json(&args[0]).map(|s| Value::String(s.into())),
        )),
    );

    http_static_methods.insert(
        "get_all".to_string(),
        Rc::new(NativeFunction::checked("HTTP.get_all", CallShape::up_to(2).options(1, HTTP_OPTIONS), |args| {
            if args.is_empty() {
                return Err("HTTP.get_all() requires an array of URLs".to_string());
            }
            let urls = match &args[0] {
                Value::Array(arr) => {
                    let mut url_strings = Vec::new();
                    for item in arr.borrow().iter() {
                        match item {
                            Value::String(s) => url_strings.push(s.to_string()),
                            other => {
                                return Err(format!(
                                    "HTTP.get_all() expects array of strings, got {}",
                                    other.type_name()
                                ))
                            }
                        }
                    }
                    url_strings
                }
                other => {
                    return Err(format!(
                        "HTTP.get_all() expects array of URLs, got {}",
                        other.type_name()
                    ))
                }
            };

            // SEC-020: refuse oversized input lists before they fan out.
            let cap = parallel_max_items();
            if urls.len() > cap {
                return Err(format!(
                    "HTTP.get_all() input size {} exceeds limit {} (set SOLI_PARALLEL_MAX_ITEMS to raise)",
                    urls.len(),
                    cap
                ));
            }

            for u in &urls {
                validate_url_for_ssrf(u)?;
            }

            // Optional trailing options hash applies one timeout / header set
            // to every request in the batch.
            let opts = extract_options(args.get(1))?;

            let results = run_parallel_gets(urls, opts);

            let values: Vec<Value> = results
                .into_iter()
                .map(|r| match r {
                    Ok(body) => body.into_value(),
                    Err(e) => hash_from_pairs([("error".to_string(), Value::String(e.into()))]),
                })
                .collect();

            Ok(Value::Array(Rc::new(RefCell::new(values))))
        })),
    );

    http_static_methods.insert(
        "get_all_json".to_string(),
        Rc::new(NativeFunction::checked("HTTP.get_all_json", CallShape::up_to(2).options(1, HTTP_OPTIONS), |args| {
            if args.is_empty() {
                return Err("HTTP.get_all_json() requires an array of URLs".to_string());
            }
            let urls = match &args[0] {
                Value::Array(arr) => {
                    let mut url_strings = Vec::new();
                    for item in arr.borrow().iter() {
                        match item {
                            Value::String(s) => url_strings.push(s.to_string()),
                            other => {
                                return Err(format!(
                                    "HTTP.get_all_json() expects array of strings, got {}",
                                    other.type_name()
                                ))
                            }
                        }
                    }
                    url_strings
                }
                other => {
                    return Err(format!(
                        "HTTP.get_all_json() expects array of URLs, got {}",
                        other.type_name()
                    ))
                }
            };

            // SEC-020: refuse oversized input lists before they fan out.
            let cap = parallel_max_items();
            if urls.len() > cap {
                return Err(format!(
                    "HTTP.get_all_json() input size {} exceeds limit {} (set SOLI_PARALLEL_MAX_ITEMS to raise)",
                    urls.len(),
                    cap
                ));
            }

            for u in &urls {
                validate_url_for_ssrf(u)?;
            }

            // Optional trailing options hash applies one timeout / header set
            // to every request in the batch.
            let opts = extract_options(args.get(1))?;
            refuse_byte_mode(opts.response, "HTTP.get_all_json()")?;

            let results = run_parallel_gets_json(urls, opts);

            let values: Vec<Value> = results
                .into_iter()
                .map(|r| match r {
                    Ok(value) => value,
                    Err(e) => hash_from_pairs([("error".to_string(), Value::String(e.into()))]),
                })
                .collect();

            Ok(Value::Array(Rc::new(RefCell::new(values))))
        })),
    );

    http_static_methods.insert(
        "parallel".to_string(),
        Rc::new(NativeFunction::new("HTTP.parallel", Some(1), |args| {
            let requests = match &args[0] {
                Value::Array(arr) => {
                    let mut req_configs = Vec::new();
                    for item in arr.borrow().iter() {
                        let config = parse_request_config(item)?;
                        req_configs.push(config);
                    }
                    req_configs
                }
                other => {
                    return Err(format!(
                        "HTTP.parallel() expects array of request configs, got {}",
                        other.type_name()
                    ))
                }
            };

            // SEC-020: refuse oversized input lists before they fan out.
            let cap = parallel_max_items();
            if requests.len() > cap {
                return Err(format!(
                    "HTTP.parallel() input size {} exceeds limit {} (set SOLI_PARALLEL_MAX_ITEMS to raise)",
                    requests.len(),
                    cap
                ));
            }

            for c in &requests {
                validate_url_for_ssrf(&c.url)?;
            }

            let results = run_parallel_requests(requests);

            let values: Vec<Value> = results
                .into_iter()
                .map(|r| match r {
                    Ok(response) => response_to_value(response),
                    Err(e) => hash_from_pairs([("error".to_string(), Value::String(e.into()))]),
                })
                .collect();

            Ok(Value::Array(Rc::new(RefCell::new(values))))
        })),
    );

    #[cfg(not(target_arch = "wasm32"))]
    register_http_stream(&mut http_static_methods);

    let http_class = Class {
        name: "HTTP".to_string(),
        superclass: None,
        native_static_methods: http_static_methods,
        native_methods: HashMap::new(),
        static_fields: Rc::new(RefCell::new(HashMap::new())),
        nested_classes: Rc::new(RefCell::new(HashMap::new())),
        ..Default::default()
    };

    env.define("HTTP".to_string(), Value::Class(Rc::new(http_class)));
}

/// The `(name, value)` pairs of a reqwest header map, in wire order. A value
/// that is not visible ASCII is left out, as it always was.
pub(crate) fn header_map_pairs(
    headers: &reqwest::header::HeaderMap,
) -> impl Iterator<Item = (&str, &str)> {
    headers
        .iter()
        .filter_map(|(name, value)| value.to_str().ok().map(|v| (name.as_str(), v)))
}

/// Response headers grouped by lowercase name, in the order each name first
/// appears, every value of a repeated header kept.
fn group_response_headers<'a, I>(headers: I) -> Vec<(String, Vec<String>)>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut grouped: Vec<(String, Vec<String>)> = Vec::new();
    for (name, value) in headers {
        let name = name.to_ascii_lowercase();
        match grouped.iter_mut().find(|(seen, _)| *seen == name) {
            Some((_, values)) => values.push(value.to_string()),
            None => grouped.push((name, vec![value.to_string()])),
        }
    }
    grouped
}

/// The one header whose repeats cannot be joined: a cookie's `Expires`
/// attribute holds a comma, so `set-cookie` stays a list (RFC 6265 §3).
const SET_COOKIE: &str = "set-cookie";

/// An HTTP response's headers as the Soli hash every client builtin answers:
/// lowercase names; `set-cookie` is always an Array of strings, one per
/// `Set-Cookie` line (even a single one); any other repeated header is
/// joined with `", "` (RFC 9110 §5.3).
pub(crate) fn response_headers_hash<'a, I>(headers: I) -> HashPairs
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    group_response_headers(headers)
        .into_iter()
        .map(|(name, values)| {
            let value = if name == SET_COOKIE {
                let cookies = values
                    .into_iter()
                    .map(|v| Value::String(v.into()))
                    .collect();
                Value::Array(Rc::new(RefCell::new(cookies)))
            } else {
                Value::String(values.join(", ").into())
            };
            (HashKey::String(name.into()), value)
        })
        .collect()
}

/// [`response_headers_hash`] as JSON, for the responses that cross a thread
/// as text before they become a Soli value.
fn response_headers_json<'a, I>(headers: I) -> serde_json::Map<String, serde_json::Value>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    group_response_headers(headers)
        .into_iter()
        .map(|(name, values)| {
            let value = if name == SET_COOKIE {
                serde_json::Value::Array(
                    values.into_iter().map(serde_json::Value::String).collect(),
                )
            } else {
                serde_json::Value::String(values.join(", "))
            };
            (name, value)
        })
        .collect()
}

fn create_http_response(
    status: u16,
    status_text: String,
    response_headers: HashPairs,
    body: ResponseBody,
) -> Result<Value, String> {
    let mut result: HashPairs = HashPairs::default();
    result.insert(HashKey::String("status".into()), Value::Int(status as i64));
    result.insert(
        HashKey::String("status_text".into()),
        Value::String(status_text.into()),
    );
    result.insert(
        HashKey::String("headers".into()),
        Value::Hash(Rc::new(RefCell::new(response_headers))),
    );
    result.insert(HashKey::String("body".into()), body.into_value());

    Ok(Value::Hash(Rc::new(RefCell::new(result))))
}

#[derive(Clone)]
struct RequestConfig {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<OutgoingBody>,
    timeout: Option<std::time::Duration>,
    follow_redirects: bool,
    response: ResponseMode,
}

struct HttpResponse {
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
    body: ResponseBody,
}

fn parse_request_config(value: &Value) -> Result<RequestConfig, String> {
    match value {
        Value::String(url) => Ok(RequestConfig {
            method: "GET".to_string(),
            url: url.clone().to_string(),
            headers: vec![],
            body: None,
            timeout: None,
            follow_redirects: true,
            response: ResponseMode::Text,
        }),
        Value::Hash(hash) => {
            let hash = hash.borrow();
            let mut url = None;
            let mut method = "GET".to_string();
            let headers = extract_headers(Some(value))?;
            let mut body = None;
            let timeout = extract_timeout(Some(value))?;
            let follow_redirects = extract_follow_redirects(Some(value))?;
            let response = extract_response_mode(Some(value))?;

            for (k, v) in hash.iter() {
                if let HashKey::String(key) = k {
                    match key.as_ref() {
                        "url" => {
                            if let Value::String(s) = v {
                                url = Some(s.clone());
                            }
                        }
                        "method" => {
                            if let Value::String(s) = v {
                                method = s.to_uppercase().to_string();
                            }
                        }
                        "body" => {
                            body = match v {
                                Value::Null => None,
                                Value::String(_) | Value::Hash(_) | Value::Array(_) => {
                                    Some(outgoing_body(v, Some(value), "HTTP.parallel()")?.0)
                                }
                                other => Some(OutgoingBody::Text(format!("{}", other))),
                            }
                        }
                        _ => {}
                    }
                }
            }

            let url = url.ok_or("Request config must have 'url' field")?;
            Ok(RequestConfig {
                method,
                url: url.to_string(),
                headers,
                body,
                timeout,
                follow_redirects,
                response,
            })
        }
        other => Err(format!(
            "Request config must be string URL or hash, got {}",
            other.type_name()
        )),
    }
}

/// Per-call timing+status snapshot captured on the worker thread so the
/// main thread can replay it into the dev-bar logs after `join()`. Both
/// `http_log` and `span_log` are thread-local, so logging from the worker
/// directly would write into a never-read store.
struct ParallelCallStats {
    method: String,
    url: String,
    start: web_time::Instant,
    duration_ms: f64,
    status: u16,
    error: Option<String>,
    /// The CLIENT span id its `traceparent` named, taken on the calling thread.
    span: Option<crate::serve::span_log::Reserved>,
}

fn record_parallel_stats(stats: Vec<ParallelCallStats>) {
    if !crate::interpreter::builtins::http_log::is_enabled()
        && !crate::serve::span_log::is_enabled()
    {
        return;
    }
    for s in stats {
        crate::interpreter::builtins::http_log::record_call(
            s.method,
            s.url,
            s.status,
            s.duration_ms,
            s.error,
            s.start,
            s.span,
        );
    }
}

/// Trace headers for one call of a parallel fan-out, taken on the calling
/// thread (the trace being served is a thread-local there, not on the worker
/// thread that sends). Returns the CLIENT span id they name.
fn trace_parallel_call(
    headers: &mut Vec<(String, String)>,
) -> Option<crate::serve::span_log::Reserved> {
    let call = crate::serve::otel_propagation::OutboundCall::begin()?;
    call.inject_into(headers);
    call.span
}

/// One GET of a batch: its status (0 when nothing answered) and its body.
type GetOutcome = (u16, Result<ResponseBody, String>);

fn run_parallel_gets(urls: Vec<String>, opts: RequestOptions) -> Vec<Result<ResponseBody, String>> {
    // SEC-020: process at most `parallel_max_concurrency()` URLs at a time.
    // Each chunk fully completes before the next starts so we never hold
    // more than that many OS threads alive.
    let max_concurrency = parallel_max_concurrency();
    let mut joined: Vec<(Result<ResponseBody, String>, ParallelCallStats)> =
        Vec::with_capacity(urls.len());
    let mut iter = urls.into_iter();
    loop {
        let chunk: Vec<String> = iter.by_ref().take(max_concurrency).collect();
        if chunk.is_empty() {
            break;
        }
        let handles: Vec<_> = chunk
            .into_iter()
            .map(|url| {
                let mut opts = opts.clone();
                let span = trace_parallel_call(&mut opts.headers);
                let handle = offload(move || {
                    let start = web_time::Instant::now();
                    let url_for_call = url.clone();
                    // SEC-015a: route through the SSRF-aware reqwest client so
                    // the connect-time DNS lookup goes through
                    // `SsrfBlockingResolver` (no equivalent on `ureq`).
                    let (status, body): GetOutcome = match run_user_http_request_with(
                        opts.follow_redirects,
                        move |client| async move {
                            let resp = opts
                                .apply(client.get(&url_for_call), &[])
                                .send()
                                .await
                                .map_err(|e| {
                                    format!("Request failed: {}", describe_request_error(&e))
                                })?;
                            let code = resp.status().as_u16();
                            if !resp.status().is_success() {
                                let body = read_capped_text_async(resp).await.unwrap_or_default();
                                return Ok((code, Err(format!("HTTP {} error: {}", code, body))));
                            }
                            let body = read_response_body(resp, opts.response)
                                .await
                                .map_err(|e| format!("Failed to read response: {}", e));
                            Ok((code, body))
                        },
                    ) {
                        Ok(pair) => pair,
                        Err(e) => (0, Err(e)),
                    };
                    let duration_ms = start.elapsed().as_secs_f64() * 1000.0;
                    let stats = ParallelCallStats {
                        method: "GET".to_string(),
                        url,
                        start,
                        duration_ms,
                        status,
                        error: body.as_ref().err().cloned(),
                        span,
                    };
                    (body, stats)
                });
                (span, handle)
            })
            .collect();
        for (span, h) in handles {
            joined.push(h.join().unwrap_or_else(|_| {
                (
                    Err("Thread panicked".to_string()),
                    ParallelCallStats {
                        method: "GET".to_string(),
                        url: String::new(),
                        start: web_time::Instant::now(),
                        duration_ms: 0.0,
                        status: 0,
                        error: Some("Thread panicked".to_string()),
                        span,
                    },
                )
            }));
        }
    }

    let (results, stats): (Vec<_>, Vec<_>) = joined.into_iter().unzip();
    record_parallel_stats(stats);
    results
}

fn run_parallel_gets_json(urls: Vec<String>, opts: RequestOptions) -> Vec<Result<Value, String>> {
    // Fetch bodies on worker threads, then parse JSON on the main thread —
    // `Value` is `!Send` (contains Rc), so JSON parsing can't happen inside
    // the spawned threads.
    //
    // SEC-020: bound concurrent threads at `parallel_max_concurrency()`.
    let max_concurrency = parallel_max_concurrency();
    let mut joined: Vec<(Result<String, String>, ParallelCallStats)> =
        Vec::with_capacity(urls.len());
    let mut iter = urls.into_iter();
    loop {
        let chunk: Vec<String> = iter.by_ref().take(max_concurrency).collect();
        if chunk.is_empty() {
            break;
        }
        let handles: Vec<_> = chunk
            .into_iter()
            .map(|url| {
                let mut opts = opts.clone();
                let span = trace_parallel_call(&mut opts.headers);
                let handle = offload(move || {
                    let start = web_time::Instant::now();
                    let url_for_call = url.clone();
                    // SEC-015a: SSRF-aware reqwest client.
                    let (status, body): (u16, Result<String, String>) =
                        match run_user_http_request_with::<_, _, (u16, Result<String, String>)>(
                            opts.follow_redirects,
                            move |client| async move {
                                let resp = opts
                                    .apply(
                                        client.get(&url_for_call),
                                        &[("Accept", "application/json")],
                                    )
                                    .send()
                                    .await
                                    .map_err(|e| {
                                        format!("Request failed: {}", describe_request_error(&e))
                                    })?;
                                let code = resp.status().as_u16();
                                if !resp.status().is_success() {
                                    let body =
                                        read_capped_text_async(resp).await.unwrap_or_default();
                                    return Ok((
                                        code,
                                        Err(format!("HTTP {} error: {}", code, body)),
                                    ));
                                }
                                let body = read_response_text(resp, opts.response)
                                    .await
                                    .map_err(|e| format!("Failed to read response: {}", e));
                                Ok((code, body))
                            },
                        ) {
                            Ok(pair) => pair,
                            Err(e) => (0, Err(e)),
                        };
                    let duration_ms = start.elapsed().as_secs_f64() * 1000.0;
                    let stats = ParallelCallStats {
                        method: "GET".to_string(),
                        url,
                        start,
                        duration_ms,
                        status,
                        error: body.as_ref().err().cloned(),
                        span,
                    };
                    (body, stats)
                });
                (span, handle)
            })
            .collect();
        for (span, h) in handles {
            joined.push(h.join().unwrap_or_else(|_| {
                (
                    Err("Thread panicked".to_string()),
                    ParallelCallStats {
                        method: "GET".to_string(),
                        url: String::new(),
                        start: web_time::Instant::now(),
                        duration_ms: 0.0,
                        status: 0,
                        error: Some("Thread panicked".to_string()),
                        span,
                    },
                )
            }));
        }
    }

    let (bodies, stats): (Vec<_>, Vec<_>) = joined.into_iter().unzip();
    record_parallel_stats(stats);

    bodies
        .into_iter()
        .map(|body_result| {
            let body = body_result?;
            crate::interpreter::value::parse_json(&body)
                .map_err(|e| format!("Failed to parse JSON: {}", e))
        })
        .collect()
}

fn run_parallel_requests(requests: Vec<RequestConfig>) -> Vec<Result<HttpResponse, String>> {
    // SEC-020: bound concurrent threads at `parallel_max_concurrency()`.
    let max_concurrency = parallel_max_concurrency();
    let mut joined: Vec<(Result<HttpResponse, String>, ParallelCallStats)> =
        Vec::with_capacity(requests.len());
    let mut iter = requests.into_iter();
    loop {
        let chunk: Vec<RequestConfig> = iter.by_ref().take(max_concurrency).collect();
        if chunk.is_empty() {
            break;
        }
        let handles: Vec<_> = chunk
            .into_iter()
            .map(|mut config| {
                let span = trace_parallel_call(&mut config.headers);
                let handle = offload(move || {
                    let method = config.method.clone();
                    let url = config.url.clone();
                    let start = web_time::Instant::now();
                    let result = execute_request(config);
                    let duration_ms = start.elapsed().as_secs_f64() * 1000.0;
                    let (status, error) = match &result {
                        Ok(resp) => (resp.status, None),
                        Err(e) => (0, Some(e.clone())),
                    };
                    let stats = ParallelCallStats {
                        method,
                        url,
                        start,
                        duration_ms,
                        status,
                        error,
                        span,
                    };
                    (result, stats)
                });
                (span, handle)
            })
            .collect();
        for (span, h) in handles {
            joined.push(h.join().unwrap_or_else(|_| {
                (
                    Err("Thread panicked".to_string()),
                    ParallelCallStats {
                        method: String::new(),
                        url: String::new(),
                        start: web_time::Instant::now(),
                        duration_ms: 0.0,
                        status: 0,
                        error: Some("Thread panicked".to_string()),
                        span,
                    },
                )
            }));
        }
    }

    let (results, stats): (Vec<_>, Vec<_>) = joined.into_iter().unzip();
    record_parallel_stats(stats);
    results
}

fn execute_request(config: RequestConfig) -> Result<HttpResponse, String> {
    // SEC-015a: SSRF-aware reqwest client with `SsrfBlockingResolver`.
    // Was on `ureq_agent()` which had no DNS-resolver hook, so the
    // SEC-015 DNS-rebinding TOCTOU defense couldn't apply here.
    let follow_redirects = config.follow_redirects;
    run_user_http_request_with::<_, _, HttpResponse>(follow_redirects, move |client| async move {
        let mut request = match config.method.as_str() {
            "GET" => client.get(&config.url),
            "POST" => client.post(&config.url),
            "PUT" => client.put(&config.url),
            "DELETE" => client.delete(&config.url),
            "PATCH" => client.patch(&config.url),
            "HEAD" => client.head(&config.url),
            _ => return Err(format!("Unsupported HTTP method: {}", config.method)),
        };

        for (key, value) in &config.headers {
            request = request.header(key.as_str(), value.as_str());
        }

        if let Some(body) = config.body {
            request = body.attach(request)?;
        }

        let request = apply_timeout(request, config.timeout);
        let resp = request
            .send()
            .await
            .map_err(|e| format!("Request failed: {}", describe_request_error(&e)))?;

        let status = resp.status().as_u16();
        let status_text = resp.status().canonical_reason().unwrap_or("").to_string();
        let headers = header_map_pairs(resp.headers())
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let body = read_response_body(resp, config.response)
            .await
            .map_err(|e| format!("Failed to read response: {}", e))?;

        Ok(HttpResponse {
            status,
            status_text,
            headers,
            body,
        })
    })
}

fn response_to_value(response: HttpResponse) -> Value {
    let headers = response_headers_hash(
        response
            .headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
    );

    let mut result: HashPairs = HashPairs::default();
    result.insert(
        HashKey::String("status".into()),
        Value::Int(response.status as i64),
    );
    result.insert(
        HashKey::String("status_text".into()),
        Value::String(response.status_text.into()),
    );
    result.insert(
        HashKey::String("headers".into()),
        Value::Hash(Rc::new(RefCell::new(headers))),
    );
    result.insert(HashKey::String("body".into()), response.body.into_value());

    Value::Hash(Rc::new(RefCell::new(result)))
}

// ---------------------------------------------------------------------------
// HTTP.stream — a response read line by line, as it arrives
// ---------------------------------------------------------------------------
//
// `HTTP.request` waits for the whole body, and its timeout counts from the
// start: an AI model that thinks for ten minutes before it answers in
// pieces (server-sent events) is cut off. `HTTP.stream` answers as soon as
// the headers are in, with an object the caller reads one line at a time:
//
//     stream = HTTP.stream("POST", url, {"Authorization": "…", "timeout": 120}, body)
//     line = stream.next_line          # nil once the body is over
//     stream.status / stream.headers / stream.close
//
// Its `timeout` is how long it waits for the next bytes, not for the whole:
// a stream that keeps sending runs as long as it sends. Plain natives cannot
// call a Soli block (see `retry.rs`), hence a reader rather than `do |line|`.
// The same guards as `HTTP.request`: the SSRF check and resolver, the
// header checks, and the response cap (`SOLI_HTTP_MAX_RESPONSE_BYTES`).

/// The wait for the next bytes when the caller names none, in seconds.
#[cfg(not(target_arch = "wasm32"))]
const HTTP_STREAM_IDLE: u64 = 120;

/// A stream's whole length, past which it is cut off however it sends: a day.
#[cfg(not(target_arch = "wasm32"))]
const HTTP_STREAM_LONGEST: std::time::Duration = std::time::Duration::from_secs(86_400);

/// One open stream: its response, the bytes read and not yet given out.
#[cfg(not(target_arch = "wasm32"))]
struct OpenStream {
    response: Option<reqwest::Response>,
    pending: LineBuffer,
    read: usize,
    idle: std::time::Duration,
    /// The `response` option: a charset decodes `next_line`, `"base64"` makes
    /// `next_chunk` a String.
    mode: ResponseMode,
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// The HTTPStream class, built when the HTTP class is registered.
    static STREAM_CLASS: RefCell<Option<Rc<Class>>> = const { RefCell::new(None) };
}

#[cfg(not(target_arch = "wasm32"))]
crate::request_local! {
    /// The open streams of this thread, by the id their object carries.
    static OPEN_STREAMS: RefCell<HashMap<i64, OpenStream>> = RefCell::new(HashMap::new());
    static NEXT_STREAM: std::cell::Cell<i64> = const { std::cell::Cell::new(1) };
}

/// Bytes of a stream read and not yet given out, handed over line by line.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct LineBuffer {
    bytes: Vec<u8>,
    /// How far `bytes` is known to hold no `\n`. Without it every chunk of a
    /// body with no line end had the whole buffer searched again.
    searched: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl LineBuffer {
    fn extend(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
    }

    /// The next line (its `\n` and a `\r` before it taken off); none while no
    /// `\n` has come.
    fn take_line(&mut self) -> Option<Vec<u8>> {
        let unsearched = &self.bytes[self.searched..];
        let Some(at) = unsearched.iter().position(|b| *b == b'\n') else {
            self.searched = self.bytes.len();
            return None;
        };
        let mut line: Vec<u8> = self.bytes.drain(..=self.searched + at).collect();
        self.searched = 0;
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Some(line)
    }

    /// [`take_line`](Self::take_line) as text, an invalid sequence as U+FFFD.
    fn take_text_line(&mut self) -> Option<String> {
        self.take_line()
            .map(|line| String::from_utf8_lossy(&line).into_owned())
    }

    /// Everything left, line ends included.
    fn take_all(&mut self) -> Vec<u8> {
        self.searched = 0;
        std::mem::take(&mut self.bytes)
    }
}

/// A line of a stream as `next_line` gives it: decoded from the stream's
/// charset, else UTF-8 with an invalid sequence as U+FFFD.
#[cfg(not(target_arch = "wasm32"))]
fn decode_line(line: &[u8], mode: ResponseMode) -> String {
    match mode {
        ResponseMode::Charset(encoding) => decode_charset(line, encoding),
        _ => String::from_utf8_lossy(line).into_owned(),
    }
}

/// The request of a stream, its whole-answer timeout lifted. The client's own
/// (30 s) counts the body too, so a stream would be cut off after it however
/// steadily it sends: the only limit left is the caller's wait for the next
/// bytes.
#[cfg(not(target_arch = "wasm32"))]
fn stream_request(
    client: &reqwest::Client,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<OutgoingBody>,
) -> Result<reqwest::RequestBuilder, String> {
    let mut request = match method {
        "GET" => client.get(url),
        "POST" => client.post(url),
        "PUT" => client.put(url),
        "DELETE" => client.delete(url),
        "PATCH" => client.patch(url),
        _ => return Err(format!("HTTP.stream: unsupported method {method}")),
    };
    for (key, value) in headers {
        request = request.header(key.as_str(), value.as_str());
    }
    if let Some(body) = body {
        request = body.attach(request)?;
    }
    Ok(request.timeout(HTTP_STREAM_LONGEST))
}

/// What `HTTP.stream` and `HTTP.stream_to` are asked for: their first four
/// arguments, checked.
#[cfg(not(target_arch = "wasm32"))]
struct StreamCall {
    method: String,
    url: String,
    idle: std::time::Duration,
    headers: Vec<(String, String)>,
    body: Option<OutgoingBody>,
    follow_redirects: bool,
    response: ResponseMode,
}

/// Reads `(method, url, options?, body?)`: `options` as `HTTP.request`'s
/// (headers, a nested "headers" hash, "multipart"), its "timeout" the wait
/// for the next bytes (default 120 s).
#[cfg(not(target_arch = "wasm32"))]
fn stream_call(args: &[Value], what: &str) -> Result<StreamCall, String> {
    let method = match args.first() {
        Some(Value::String(s)) => s.to_uppercase().to_string(),
        _ => return Err(format!("{what}() requires a method and a URL")),
    };
    let url = match args.get(1) {
        Some(Value::String(s)) => s.to_string(),
        _ => return Err(format!("{what}() URL must be a string")),
    };
    validate_url_for_ssrf(&url)?;
    let idle =
        extract_timeout(args.get(2))?.unwrap_or(std::time::Duration::from_secs(HTTP_STREAM_IDLE));
    let follow_redirects = extract_follow_redirects(args.get(2))?;
    let response = extract_response_mode(args.get(2))?;
    let mut headers = extract_headers(args.get(2))?;
    if let Some(Value::Hash(options)) = args.get(2) {
        for (key, value) in options.borrow().iter() {
            let HashKey::String(key) = key else { continue };
            if matches!(
                key.as_ref(),
                "timeout" | "headers" | "multipart" | "follow_redirects" | "response"
            ) {
                continue;
            }
            let value = match value {
                Value::String(s) => s.to_string(),
                Value::Null => continue,
                other => format!("{}", other),
            };
            validate_header(key, &value)?;
            headers.push((key.to_string(), value));
        }
    }
    let body = match args.get(3) {
        None | Some(Value::Null) => None,
        Some(v @ (Value::String(_) | Value::Hash(_) | Value::Array(_))) => {
            Some(outgoing_body(v, args.get(2), &format!("{what}()"))?.0)
        }
        Some(other) => Some(OutgoingBody::Text(format!("{}", other))),
    };
    Ok(StreamCall {
        method,
        url,
        idle,
        headers,
        body,
        follow_redirects,
        response,
    })
}

/// A stream just opened: its id, status and headers.
#[cfg(not(target_arch = "wasm32"))]
type OpenedStream = (i64, u16, Vec<(String, String)>);

/// [`open_stream_as`] for text, as the tests read it.
#[cfg(test)]
fn open_stream(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<OutgoingBody>,
    idle: std::time::Duration,
    follow_redirects: bool,
) -> Result<OpenedStream, String> {
    open_stream_as(
        method,
        url,
        headers,
        body,
        idle,
        follow_redirects,
        ResponseMode::Text,
    )
}

/// Opens a stream to `url` (checked by the caller) and keeps it under a new id:
/// `(id, status, headers)`.
#[cfg(not(target_arch = "wasm32"))]
fn open_stream_as(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<OutgoingBody>,
    idle: std::time::Duration,
    follow_redirects: bool,
    mode: ResponseMode,
) -> Result<OpenedStream, String> {
    let client = user_http_client(follow_redirects).clone();
    let (method, url, headers) = (method.to_string(), url.to_string(), headers.to_vec());
    let response = block_on_user_http_local(async move {
        let request = stream_request(&client, &method, &url, &headers, body)?;
        // Waiting for the headers counts as waiting for bytes.
        match tokio::time::timeout(idle, send_logged(&method, &url, request)).await {
            Ok(sent) => sent,
            Err(_) => Err(format!("HTTP.stream: no answer in {} s", idle.as_secs())),
        }
    })?;
    let status = response.status().as_u16();
    let headers = header_map_pairs(response.headers())
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    let id = NEXT_STREAM.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    OPEN_STREAMS.with(|s| {
        s.borrow_mut().insert(
            id,
            OpenStream {
                response: Some(response),
                pending: LineBuffer::default(),
                read: 0,
                idle,
                mode,
            },
        )
    });
    Ok((id, status, headers))
}

/// The next line of stream `id`, waiting at most its idle time for more
/// bytes; none once the body is over (its last line, unended, given first).
#[cfg(not(target_arch = "wasm32"))]
fn stream_next_line(id: i64) -> Result<Option<String>, String> {
    stream_next(id, |pending, mode, over| {
        if over {
            let rest = pending.take_all();
            return (!rest.is_empty()).then(|| decode_line(&rest, mode));
        }
        pending.take_line().map(|line| decode_line(&line, mode))
    })
}

/// The next bytes of stream `id` as they came — what is buffered, else the
/// next piece read, waiting at most its idle time; none once the body is over.
/// Lines are not looked for, and no `\r\n` is taken off.
#[cfg(not(target_arch = "wasm32"))]
fn stream_next_chunk(id: i64) -> Result<Option<Vec<u8>>, String> {
    stream_next(id, |pending, _, _| {
        Some(pending.take_all()).filter(|bytes| !bytes.is_empty())
    })
}

/// The mode stream `id` was opened in; text once it is forgotten.
#[cfg(not(target_arch = "wasm32"))]
fn stream_mode(id: i64) -> ResponseMode {
    OPEN_STREAMS.with(|s| {
        s.borrow()
            .get(&id)
            .map_or(ResponseMode::Text, |open| open.mode)
    })
}

/// Reads stream `id` until `take` finds what it wants in the buffered bytes
/// (`over` is true once the body has ended: the last call, on what is left).
#[cfg(not(target_arch = "wasm32"))]
fn stream_next<T>(
    id: i64,
    mut take: impl FnMut(&mut LineBuffer, ResponseMode, bool) -> Option<T>,
) -> Result<Option<T>, String> {
    loop {
        let (response, idle) = {
            let taken = OPEN_STREAMS.with(|s| {
                let mut streams = s.borrow_mut();
                let open = streams.get_mut(&id)?;
                if let Some(found) = take(&mut open.pending, open.mode, false) {
                    return Some(Ok(Some(found)));
                }
                match open.response.take() {
                    Some(response) => Some(Err((response, open.idle))),
                    // The body is over: what is left is the last of it.
                    None => Some(Ok(take(&mut open.pending, open.mode, true))),
                }
            });
            match taken {
                None => return Ok(None),
                Some(Ok(line)) => return Ok(line),
                Some(Err(pair)) => pair,
            }
        };
        let mut response = response;
        let chunk = block_on_user_http_local(async move {
            let next = match tokio::time::timeout(idle, response.chunk()).await {
                Ok(Ok(chunk)) => Ok(chunk),
                Ok(Err(e)) => Err(format!(
                    "HTTP.stream: the answer broke off: {}",
                    describe_request_error(&e)
                )),
                Err(_) => Err(format!(
                    "HTTP.stream: nothing received for {} s",
                    idle.as_secs()
                )),
            };
            next.map(|chunk| (chunk, response))
        });
        match chunk {
            Ok((Some(bytes), response)) => {
                let over = OPEN_STREAMS.with(|s| {
                    let mut streams = s.borrow_mut();
                    let Some(open) = streams.get_mut(&id) else {
                        return false;
                    };
                    open.read += bytes.len();
                    open.pending.extend(&bytes);
                    open.response = Some(response);
                    open.read > http_max_response_bytes()
                });
                if over {
                    stream_close(id);
                    return Err(format!(
                        "HTTP.stream: the answer passed {} bytes (SOLI_HTTP_MAX_RESPONSE_BYTES)",
                        http_max_response_bytes()
                    ));
                }
            }
            // The body is over; the response is dropped, its connection freed.
            Ok((None, _)) => {}
            Err(e) => {
                stream_close(id);
                return Err(e);
            }
        }
    }
}

/// Forgets stream `id`, its connection with it.
#[cfg(not(target_arch = "wasm32"))]
fn stream_close(id: i64) {
    OPEN_STREAMS.with(|s| s.borrow_mut().remove(&id));
}

/// The id an HTTPStream object carries.
#[cfg(not(target_arch = "wasm32"))]
fn stream_id(args: &[Value], what: &str) -> Result<i64, String> {
    if let Some(Value::Instance(inst)) = args.first() {
        if let Some(Value::Int(id)) = inst.borrow().get("_id") {
            return Ok(id);
        }
    }
    Err(format!(
        "{what} must be called on a stream from HTTP.stream"
    ))
}

/// `HTTP.stream(method, url, options?, body?)`, read with [`stream_call`].
#[cfg(not(target_arch = "wasm32"))]
fn http_stream(args: &[Value]) -> Result<Value, String> {
    let call = stream_call(args, "HTTP.stream")?;
    let (id, status, response_headers) = open_stream_as(
        &call.method,
        &call.url,
        &call.headers,
        call.body,
        call.idle,
        call.follow_redirects,
        call.response,
    )?;
    let class = STREAM_CLASS
        .with(|c| c.borrow().clone())
        .unwrap_or_else(|| {
            Rc::new(Class {
                name: "HTTPStream".to_string(),
                ..Default::default()
            })
        });
    let mut inst = crate::interpreter::value::Instance::new(class);
    inst.set("_id", Value::Int(id));
    inst.set("status", Value::Int(status as i64));
    let pairs = response_headers_hash(
        response_headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
    );
    inst.set("headers", Value::Hash(Rc::new(RefCell::new(pairs))));
    Ok(Value::Instance(Rc::new(RefCell::new(inst))))
}

/// Registers `HTTP.stream` and the class of what it answers.
#[cfg(not(target_arch = "wasm32"))]
fn register_http_stream(static_methods: &mut HashMap<String, Rc<NativeFunction>>) {
    let mut methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    methods.insert(
        "next_line".to_string(),
        Rc::new(NativeFunction::new(
            "HTTPStream.next_line",
            Some(0),
            |args| {
                let id = stream_id(args, "next_line")?;
                Ok(stream_next_line(id)?.map_or(Value::Null, |line| Value::String(line.into())))
            },
        )),
    );
    // next_chunk: the next bytes as they came, an Array<Int 0-255> — or a
    // base64 String when the stream was opened with {"response": "base64"}.
    methods.insert(
        "next_chunk".to_string(),
        Rc::new(NativeFunction::new(
            "HTTPStream.next_chunk",
            Some(0),
            |args| {
                let id = stream_id(args, "next_chunk")?;
                let mode = stream_mode(id);
                Ok(match stream_next_chunk(id)? {
                    None => Value::Null,
                    Some(bytes) if mode == ResponseMode::Base64 => {
                        Value::String(base64_encode(&bytes).into())
                    }
                    Some(bytes) => byte_array(&bytes),
                })
            },
        )),
    );
    methods.insert(
        "close".to_string(),
        Rc::new(NativeFunction::new("HTTPStream.close", Some(0), |args| {
            stream_close(stream_id(args, "close")?);
            Ok(Value::Null)
        })),
    );
    let class = Rc::new(Class {
        name: "HTTPStream".to_string(),
        native_methods: methods,
        ..Default::default()
    });
    STREAM_CLASS.with(|c| *c.borrow_mut() = Some(class));
    static_methods.insert(
        "stream".to_string(),
        Rc::new(NativeFunction::checked(
            "HTTP.stream",
            CallShape::up_to(4),
            http_stream,
        )),
    );
    stream_to::register(static_methods);
}

#[cfg(not(target_arch = "wasm32"))]
mod stream_to;
#[cfg(not(target_arch = "wasm32"))]
pub use stream_to::wait_for_background_streams;

#[cfg(test)]
mod http_stream_tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    #[test]
    fn lines_come_out_whole_their_ends_taken_off() {
        let mut pending = LineBuffer::default();
        pending.extend(b"data: one\r\ndata: tw");
        assert_eq!(pending.take_text_line().as_deref(), Some("data: one"));
        assert_eq!(pending.take_text_line(), None, "no end yet");
        assert_eq!(pending.searched, pending.bytes.len(), "searched once");
        pending.extend(b"o\n\nrest");
        assert_eq!(pending.take_text_line().as_deref(), Some("data: two"));
        assert_eq!(pending.take_text_line().as_deref(), Some(""));
        assert_eq!(pending.take_line(), None);
        assert_eq!(pending.take_all(), b"rest");
        // A buffer emptied that way is searched from its start again.
        pending.extend(b"a\nb");
        assert_eq!(pending.take_text_line().as_deref(), Some("a"));
        assert_eq!(pending.take_all(), b"b");
    }

    /// 24 MB with no line end, in chunks of 1 KB: 300 GB of searching when
    /// each chunk started over, some 24 MB now.
    #[test]
    fn a_body_with_no_line_end_is_searched_once() {
        let started = std::time::Instant::now();
        let mut pending = LineBuffer::default();
        for _ in 0..24 * 1024 {
            pending.extend(&[b'x'; 1024]);
            assert!(pending.take_line().is_none());
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    /// A server that answers the headers, writes `parts` with `gap` between
    /// them, then waits `hold` before closing.
    fn slow_server(
        parts: Vec<&'static str>,
        gap: std::time::Duration,
        hold: std::time::Duration,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback must be bindable");
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = std::io::Read::read(&mut stream, &mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            for part in parts {
                let _ = stream.write_all(part.as_bytes());
                let _ = stream.flush();
                thread::sleep(gap);
            }
            thread::sleep(hold);
        });
        format!("http://{}/stream", addr)
    }

    #[test]
    fn a_stream_is_read_line_by_line_as_it_comes_then_ends() {
        let url = slow_server(
            vec!["data: a\n\nda", "ta: b\n\n", "last"],
            std::time::Duration::from_millis(150),
            std::time::Duration::ZERO,
        );
        let (id, status, headers) = open_stream(
            "GET",
            &url,
            &[],
            None,
            std::time::Duration::from_secs(5),
            true,
        )
        .unwrap();
        assert_eq!(status, 200);
        assert!(headers
            .iter()
            .any(|(k, v)| k == "content-type" && v == "text/event-stream"));
        let mut lines = Vec::new();
        while let Some(line) = stream_next_line(id).unwrap() {
            lines.push(line);
        }
        assert_eq!(
            lines,
            ["data: a", "", "data: b", "", "last"],
            "the last line, unended, comes last"
        );
        assert_eq!(stream_next_line(id).unwrap(), None, "over, and forgotten");
    }

    #[test]
    fn a_stream_that_keeps_sending_outlives_its_idle_time_and_one_that_stops_does_not() {
        // 4 pieces 300 ms apart: 1.2 s in all, with an idle time of 1 s.
        let url = slow_server(
            vec!["1\n", "2\n", "3\n", "4\n"],
            std::time::Duration::from_millis(300),
            std::time::Duration::ZERO,
        );
        let (id, _, _) = open_stream(
            "GET",
            &url,
            &[],
            None,
            std::time::Duration::from_secs(1),
            true,
        )
        .unwrap();
        let mut count = 0;
        while stream_next_line(id).unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 4);
        // One piece, then silence longer than the idle time.
        let url = slow_server(
            vec!["only\n"],
            std::time::Duration::ZERO,
            std::time::Duration::from_secs(3),
        );
        let (id, _, _) = open_stream(
            "GET",
            &url,
            &[],
            None,
            std::time::Duration::from_secs(1),
            true,
        )
        .unwrap();
        assert_eq!(stream_next_line(id).unwrap().as_deref(), Some("only"));
        let err = stream_next_line(id).expect_err("silence past the idle time");
        assert!(err.contains("nothing received for 1 s"), "got: {err}");
        assert_eq!(stream_next_line(id).unwrap(), None, "closed by the error");
    }

    #[test]
    fn http_stream_refuses_what_http_request_refuses() {
        let err = http_stream(&[
            Value::String("GET".into()),
            Value::String("file:///etc/passwd".into()),
        ])
        .expect_err("file://");
        assert!(err.contains("not allowed"), "got: {err}");
        assert!(
            http_stream(&[Value::String("GET".into())]).is_err(),
            "a URL is required"
        );
        let err = http_stream(&[
            Value::String("GET".into()),
            Value::String("https://example.com/".into()),
            hash_from_pairs([("timeout".to_string(), Value::String("soon".into()))]),
        ])
        .expect_err("a timeout is seconds");
        assert!(!err.is_empty());
    }
}

#[cfg(test)]
mod user_http_runtime_tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    /// A keep-alive HTTP/1.1 server that counts accepted connections.
    fn counting_server() -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback must be bindable");
        let addr = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&connections);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                thread::spawn(move || {
                    let mut buf = [0u8; 2048];
                    loop {
                        match std::io::Read::read(&mut stream, &mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(_) => {}
                        }
                        let body = "{\"ok\":true}";
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        if stream.write_all(response.as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (format!("http://{}/", addr), connections)
    }

    /// The pool is only worth having if a connection outlives the call that
    /// opened it. It used to not: every request built its own runtime and dropped
    /// it on return, killing the connection with it — invisible over HTTP/1.1
    /// beyond the wasted handshake, fatal over h2, where the pool hands a
    /// multiplexed connection whose driver is gone to the next request
    /// ("runtime dropped the dispatch task").
    #[test]
    fn a_connection_outlives_the_call_that_opened_it() {
        let (url, connections) = counting_server();

        // Six calls, so systematic non-reuse is unmistakable in the count.
        let attempts = 6;
        for attempt in 1..=attempts {
            let target = url.clone();
            let body = run_user_http_request(move |client| async move {
                let resp = client
                    .get(&target)
                    .send()
                    .await
                    .map_err(|e| describe_request_error(&e))?;
                resp.text().await.map_err(|e| describe_request_error(&e))
            })
            .unwrap_or_else(|e| panic!("attempt {} failed: {}", attempt, e));
            assert!(body.contains("\"ok\""));
            // Let the connection make it back to the idle pool before the next
            // attempt asks for one.
            //
            // `run_user_http_request` returns as soon as the body is read, but
            // reqwest returns the connection to the pool on the runtime's own
            // schedule. Dispatching the next request inside that window makes
            // the pool open a *second* connection — which is why this failed in
            // CI (a loaded runner widens the window) while passing locally. The
            // wait removes the race without weakening the assertion: the bug
            // this test guards killed the connection outright, so no amount of
            // waiting would make a per-call runtime reuse one.
            thread::sleep(std::time::Duration::from_millis(50));
        }

        // One connection is the norm and what a healthy pool does. Two is
        // tolerated: reqwest hands a connection back to the idle pool on the
        // runtime's own schedule, so a call dispatched inside that window opens
        // a second one — CI hit exactly that (2 connections for 3 requests) on a
        // loaded runner while an idle machine never reproduced it. The bug this
        // test guards is not subtle by comparison: a per-call runtime kills the
        // connection with it, giving one connection *per call*, so six calls
        // would count six.
        let opened = connections.load(Ordering::SeqCst);
        assert!(
            opened <= 2,
            "{attempts} sequential requests opened {opened} connections — the pool \
             is not reusing them across calls"
        );
    }

    #[test]
    fn the_http_runtime_is_one_long_lived_multi_thread_runtime() {
        let first = user_http_runtime();
        let second = user_http_runtime();
        assert!(std::ptr::eq(first, second), "the runtime must be shared");
        assert_eq!(
            first.handle().runtime_flavor(),
            tokio::runtime::RuntimeFlavor::MultiThread,
            "block_in_place and spawn both need the multi-thread flavor"
        );
    }

    /// The chain is the diagnosis; `Display` alone is "error sending request".
    #[test]
    fn a_request_error_carries_its_cause_chain() {
        let (url, _connections) = counting_server();
        // A port nobody listens on, so the failure is a connect error with a
        // nested cause rather than a protocol-level one.
        let dead = url.replace("http://127.0.0.1:", "http://127.0.0.1:1");
        let err = run_user_http_request(move |client| async move {
            client
                .get(&dead)
                .timeout(std::time::Duration::from_secs(2))
                .send()
                .await
                .map_err(|e| describe_request_error(&e))
                .map(|_| ())
        })
        .expect_err("a connection to a dead port must fail");
        assert!(
            err.matches(": ").count() >= 1,
            "the message should carry at least one cause: {}",
            err
        );
    }
}

#[cfg(test)]
mod parallel_ssrf_tests {
    use super::*;

    fn http_static(name: &str) -> Rc<NativeFunction> {
        let mut env = Environment::new();
        register_http_class(&mut env);
        match env.get("HTTP").expect("HTTP class registered") {
            Value::Class(c) => c
                .native_static_methods
                .get(name)
                .cloned()
                .unwrap_or_else(|| panic!("HTTP.{} not registered", name)),
            other => panic!("HTTP is not a Class: {:?}", other),
        }
    }

    fn arr(items: Vec<Value>) -> Value {
        Value::Array(Rc::new(RefCell::new(items)))
    }

    /// `file://` is rejected by the scheme guard regardless of APP_ENV, so this
    /// test exercises the parallel-helper SSRF check without depending on the
    /// localhost bypass that `soli test` enables.
    #[test]
    fn get_all_rejects_blocked_scheme() {
        let f = http_static("get_all");
        let err = (f.func)(&[arr(vec![Value::String("file:///etc/passwd".into())])])
            .expect_err("get_all should reject file:// URLs");
        assert!(err.contains("not allowed"), "got: {}", err);
    }

    #[test]
    fn get_all_json_rejects_blocked_scheme() {
        let f = http_static("get_all_json");
        let err = (f.func)(&[arr(vec![
            Value::String("https://example.com/ok".into()),
            Value::String("gopher://internal/".into()),
        ])])
        .expect_err("get_all_json should reject gopher:// URLs");
        assert!(err.contains("not allowed"), "got: {}", err);
    }

    #[test]
    fn parallel_rejects_blocked_scheme_in_config() {
        let f = http_static("parallel");
        let cfg = {
            let mut h = HashPairs::default();
            h.insert(
                HashKey::String("url".into()),
                Value::String("ftp://internal/etc/passwd".into()),
            );
            Value::Hash(Rc::new(RefCell::new(h)))
        };
        let err = (f.func)(&[arr(vec![cfg])]).expect_err("parallel should reject ftp:// URLs");
        assert!(err.contains("not allowed"), "got: {}", err);
    }

    /// SEC-020: oversized inputs must be rejected before any thread spawns.
    /// Generates `parallel_max_items() + 1` `https://` URLs (no actual I/O —
    /// the cap fires before validate_url_for_ssrf does any DNS work).
    #[test]
    fn get_all_rejects_oversized_input() {
        let f = http_static("get_all");
        let cap = parallel_max_items();
        let urls: Vec<Value> = (0..=cap)
            .map(|i| Value::String(format!("https://example.com/{}", i).into()))
            .collect();
        let err = (f.func)(&[arr(urls)]).expect_err("get_all should reject oversized input");
        assert!(
            err.contains("exceeds limit") && err.contains("SOLI_PARALLEL_MAX_ITEMS"),
            "got: {}",
            err
        );
    }
}

#[cfg(test)]
mod parallel_logging_tests {
    use super::*;
    use crate::interpreter::builtins::http_log;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn spawn_mock_server() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("local_addr").port();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                thread::spawn(move || {
                    let mut s = stream;
                    let mut buf = [0u8; 4096];
                    let mut total = Vec::new();
                    loop {
                        let n = s.read(&mut buf).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        total.extend_from_slice(&buf[..n]);
                        if total.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                        if total.len() > 64 * 1024 {
                            break;
                        }
                    }
                    let body = b"{\"ok\":true}";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.write_all(body);
                });
            }
        });
        port
    }

    /// Bundles all three parallel-helper checks into one test so we don't
    /// race on the process-global `http_log::ENABLED` flag with concurrent
    /// tests.
    #[test]
    fn parallel_helpers_record_to_http_log() {
        let port = spawn_mock_server();
        let url = |p: &str| format!("http://127.0.0.1:{}{}", port, p);

        http_log::set_enabled(true);

        // get_all
        http_log::clear();
        let urls = vec![url("/a"), url("/b"), url("/c")];
        let _ = run_parallel_gets(urls.clone(), RequestOptions::default());
        let snap = http_log::snapshot();
        assert_eq!(snap.len(), 3, "get_all should record 3 entries");
        for (i, entry) in snap.iter().enumerate() {
            assert_eq!(entry.method, "GET");
            assert_eq!(entry.status, 200);
            assert!(entry.error.is_none());
            assert_eq!(entry.url, urls[i]);
        }

        // get_all_json
        http_log::clear();
        let urls = vec![url("/x"), url("/y")];
        let _ = run_parallel_gets_json(urls.clone(), RequestOptions::default());
        let snap = http_log::snapshot();
        assert_eq!(snap.len(), 2, "get_all_json should record 2 entries");
        for (i, entry) in snap.iter().enumerate() {
            assert_eq!(entry.method, "GET");
            assert_eq!(entry.status, 200);
            assert_eq!(entry.url, urls[i]);
        }

        // parallel (mixed methods)
        http_log::clear();
        let configs = vec![
            RequestConfig {
                method: "GET".to_string(),
                url: url("/g"),
                headers: vec![],
                body: None,
                timeout: None,
                follow_redirects: true,
                response: ResponseMode::Text,
            },
            RequestConfig {
                method: "POST".to_string(),
                url: url("/p"),
                headers: vec![],
                body: Some(OutgoingBody::Text("{}".to_string())),
                timeout: None,
                follow_redirects: true,
                response: ResponseMode::Text,
            },
        ];
        let _ = run_parallel_requests(configs);
        let snap = http_log::snapshot();
        assert_eq!(snap.len(), 2, "parallel should record 2 entries");
        assert_eq!(snap[0].method, "GET");
        assert_eq!(snap[1].method, "POST");
        assert_eq!(snap[0].status, 200);
        assert_eq!(snap[1].status, 200);

        // Errors: no listener at the chosen port → status 0, error populated.
        http_log::clear();
        let dead_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = dead_listener.local_addr().unwrap().port();
        drop(dead_listener);
        let _ = run_parallel_gets(
            vec![format!("http://127.0.0.1:{}/", dead_port)],
            RequestOptions::default(),
        );
        let snap = http_log::snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].status, 0);
        assert!(snap[0].error.is_some());

        // Disabled mode: same thread, same TLS LOG — recording must
        // short-circuit when neither dev log is enabled.
        http_log::set_enabled(false);
        http_log::clear();
        let _ = run_parallel_gets(vec![url("/d1"), url("/d2")], RequestOptions::default());
        let snap = http_log::snapshot();
        assert_eq!(
            snap.len(),
            0,
            "calls must not be logged when http_log is disabled"
        );

        http_log::clear();
    }

    // SEC-016 — `is_blocked_ip` regression coverage. Each test names the
    // RFC the rule comes from so the intent stays obvious if the ranges
    // are ever touched again.
    mod ssrf_blocklist {
        use super::super::is_blocked_ip;
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

        #[test]
        fn blocks_ipv4_loopback_and_unspecified() {
            assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
            assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(127, 1, 2, 3))));
            assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0))));
        }

        #[test]
        fn blocks_ipv4_rfc1918_private_ranges() {
            assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
            assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(172, 16, 5, 5))));
            assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(172, 31, 5, 5))));
            assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))));
        }

        #[test]
        fn blocks_ipv4_link_local_and_cgnat() {
            assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)))); // metadata
            assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)))); // CGNAT
            assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(100, 127, 0, 1))));
        }

        #[test]
        fn blocks_ipv4_multicast() {
            assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1))));
        }

        #[test]
        fn allows_public_ipv4() {
            assert!(!is_blocked_ip(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
            assert!(!is_blocked_ip(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))));
            // 172.32 is right outside 172.16/12 — stays unblocked.
            assert!(!is_blocked_ip(IpAddr::V4(Ipv4Addr::new(172, 32, 0, 1))));
            // 100.128 is right outside 100.64/10.
            assert!(!is_blocked_ip(IpAddr::V4(Ipv4Addr::new(100, 128, 0, 1))));
        }

        #[test]
        fn blocks_ipv6_loopback_and_unspecified() {
            assert!(is_blocked_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
            assert!(is_blocked_ip(IpAddr::V6(Ipv6Addr::UNSPECIFIED)));
        }

        #[test]
        fn blocks_ipv4_mapped_ipv6() {
            // `::ffff:127.0.0.1` — the bypass the previous IPv6 branch missed.
            let mapped = Ipv4Addr::new(127, 0, 0, 1).to_ipv6_mapped();
            assert!(is_blocked_ip(IpAddr::V6(mapped)));
            // Same for an RFC1918 mapped address.
            let mapped_priv = Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped();
            assert!(is_blocked_ip(IpAddr::V6(mapped_priv)));
            // Mapped public IP stays unblocked.
            let mapped_public = Ipv4Addr::new(8, 8, 8, 8).to_ipv6_mapped();
            assert!(!is_blocked_ip(IpAddr::V6(mapped_public)));
        }

        #[test]
        fn blocks_ipv6_unique_local() {
            // fc00::/7 — both fc00::/8 and fd00::/8.
            assert!(is_blocked_ip(IpAddr::V6("fc00::1".parse().unwrap())));
            assert!(is_blocked_ip(IpAddr::V6(
                "fd12:3456:789a::1".parse().unwrap()
            )));
        }

        #[test]
        fn blocks_ipv6_link_local() {
            assert!(is_blocked_ip(IpAddr::V6("fe80::1".parse().unwrap())));
            assert!(is_blocked_ip(IpAddr::V6("febf::ffff".parse().unwrap())));
        }

        #[test]
        fn blocks_ipv6_site_local_deprecated() {
            assert!(is_blocked_ip(IpAddr::V6("fec0::1".parse().unwrap())));
        }

        #[test]
        fn blocks_ipv6_multicast_and_documentation_and_discard() {
            assert!(is_blocked_ip(IpAddr::V6("ff01::1".parse().unwrap())));
            assert!(is_blocked_ip(IpAddr::V6("ff02::1".parse().unwrap())));
            assert!(is_blocked_ip(IpAddr::V6("2001:db8::1".parse().unwrap())));
            assert!(is_blocked_ip(IpAddr::V6("100::1".parse().unwrap())));
        }

        #[test]
        fn blocks_reserved_ipv4_ranges() {
            for ip in [
                Ipv4Addr::new(0, 1, 2, 3),      // 0.0.0.0/8
                Ipv4Addr::new(192, 0, 0, 8),    // 192.0.0.0/24
                Ipv4Addr::new(198, 18, 0, 1),   // 198.18.0.0/15
                Ipv4Addr::new(198, 19, 255, 1), // 198.18.0.0/15
                Ipv4Addr::new(240, 0, 0, 1),    // 240.0.0.0/4
                Ipv4Addr::new(255, 255, 255, 255),
            ] {
                assert!(is_blocked_ip(IpAddr::V4(ip)), "{ip}");
            }
            // Neighbours just outside each range stay reachable.
            assert!(!is_blocked_ip(IpAddr::V4(Ipv4Addr::new(192, 0, 1, 1))));
            assert!(!is_blocked_ip(IpAddr::V4(Ipv4Addr::new(198, 20, 0, 1))));
            assert!(!is_blocked_ip(IpAddr::V4(Ipv4Addr::new(223, 255, 255, 1))));
        }

        #[test]
        fn blocks_ipv6_forms_embedding_blocked_ipv4() {
            for addr in [
                "64:ff9b::7f00:1",                      // NAT64 -> 127.0.0.1
                "64:ff9b::a9fe:a9fe",                   // NAT64 -> 169.254.169.254
                "64:ff9b:1::1",                         // NAT64 local-use, blocked outright
                "2002:7f00:1::",                        // 6to4 -> 127.0.0.1
                "2002:a00:1::1",                        // 6to4 -> 10.0.0.1
                "::7f00:1",                             // IPv4-compatible 127.0.0.1
                "::a9fe:a9fe",                          // IPv4-compatible 169.254.169.254
                "2001:0:4136:e378:8000:63bf:80ff:fffe", // Teredo client 127.0.0.1
            ] {
                assert!(
                    is_blocked_ip(IpAddr::V6(addr.parse().unwrap())),
                    "{addr} should be blocked"
                );
            }
        }

        #[test]
        fn allows_ipv6_forms_embedding_public_ipv4() {
            for addr in [
                "64:ff9b::808:808", // NAT64 -> 8.8.8.8
                "2002:808:808::1",  // 6to4 -> 8.8.8.8
                "::808:808",        // IPv4-compatible 8.8.8.8
                // Teredo: server 65.54.227.120, client 8.8.8.8 (xor'd).
                "2001:0:4136:e378:8000:63bf:f7f7:f7f7",
            ] {
                assert!(
                    !is_blocked_ip(IpAddr::V6(addr.parse().unwrap())),
                    "{addr} should be allowed"
                );
            }
        }

        #[test]
        fn allows_public_ipv6() {
            assert!(!is_blocked_ip(IpAddr::V6(
                "2606:4700:4700::1111".parse().unwrap()
            ))); // Cloudflare
            assert!(!is_blocked_ip(IpAddr::V6(
                "2001:4860:4860::8888".parse().unwrap()
            ))); // Google
        }
    }

    // SEC-018 — `http_max_response_bytes` honours the env override.
    #[test]
    fn http_max_response_bytes_default_50_mib() {
        // The OnceLock caches the first read. We can't safely set an env
        // and then expect it to be read by the global helper, but we can
        // assert the parser logic by reading directly.
        let from_env = crate::platform::env::var("SOLI_HTTP_MAX_RESPONSE_BYTES")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(50 * 1024 * 1024);
        assert_eq!(super::http_max_response_bytes(), from_env);
    }

    #[test]
    fn ssrf_validate_ignores_app_env_test() {
        // The blocklist is bypassed only by the explicit test-mode flag — never
        // by `APP_ENV` (which `validate_url_for_ssrf` doesn't read). Passing the
        // flag directly keeps this race-free with tests that toggle the
        // process-global `SSRF_TEST_MODE`.
        let err = super::validate_url_for_ssrf_impl("http://127.0.0.1/", false).unwrap_err();
        assert!(
            err.contains("private/localhost"),
            "blocklist must fire when test-mode is off; got: {}",
            err
        );
        // With the flag on, loopback is allowed.
        assert!(super::validate_url_for_ssrf_impl("http://127.0.0.1/", true).is_ok());
    }

    // SEC-087 — IPv6 literals must be parsed correctly so the SSRF blocklist
    // sees the real address, not the `[` byte the previous string-splitting
    // parser handed it.

    // SEC-087 — IPv6 literals must be parsed correctly so the SSRF blocklist
    // sees the real address, not the `[` byte the previous string-splitting
    // parser handed it. These pass `false` for `test_mode` so the blocklist is
    // forced active without touching the process-global `SSRF_TEST_MODE`.

    #[test]
    fn ssrf_rejects_ipv6_loopback_literal() {
        for url in ["http://[::1]/", "http://[::1]:8080/path"] {
            let err = super::validate_url_for_ssrf_impl(url, false)
                .unwrap_err_or_else_else_panic_with_url(url);
            assert!(
                err.contains("private/localhost"),
                "expected loopback rejection for {}, got: {}",
                url,
                err
            );
        }
    }

    #[test]
    fn ssrf_rejects_ipv4_mapped_ipv6_loopback() {
        // `[::ffff:127.0.0.1]` — IPv4-mapped IPv6 form of 127.0.0.1.
        // is_blocked_ip's v6_to_ipv4_mapped branch handles this; the
        // SEC-087 fix is making sure the URL parser hands the right
        // address to that branch in the first place.
        let err = super::validate_url_for_ssrf_impl("http://[::ffff:127.0.0.1]/", false)
            .expect_err("IPv4-mapped loopback must be rejected");
        assert!(err.contains("private/localhost"), "{}", err);
    }

    #[test]
    fn ssrf_rejects_ipv6_ula_literal() {
        let err = super::validate_url_for_ssrf_impl("http://[fd00::1]/", false)
            .expect_err("ULA fd00::/8 must be rejected");
        assert!(err.contains("private/localhost"), "{}", err);
    }

    #[test]
    fn ssrf_rejects_ipv6_link_local_literal() {
        let err = super::validate_url_for_ssrf_impl("http://[fe80::1]/", false)
            .expect_err("link-local fe80::/10 must be rejected");
        assert!(err.contains("private/localhost"), "{}", err);
    }

    #[test]
    fn ssrf_rejects_ipv6_documentation_prefix() {
        let err = super::validate_url_for_ssrf_impl("http://[2001:db8::1]/", false)
            .expect_err("RFC3849 docs prefix must be rejected");
        assert!(err.contains("private/localhost"), "{}", err);
    }

    #[test]
    fn ssrf_allows_public_ipv6_literal() {
        // Cloudflare DNS is the canonical "public reachable IPv6" — make
        // sure the new parser-based path doesn't accidentally over-block.
        super::validate_url_for_ssrf_impl("http://[2606:4700:4700::1111]/", false)
            .expect("public IPv6 literal must be allowed");
    }

    #[test]
    fn ssrf_existing_ipv4_and_hostname_behaviour_unchanged() {
        // SEC-087 regression coverage: the parser swap must not change
        // the behaviour for the two cases that already worked.
        let err = super::validate_url_for_ssrf_impl("http://127.0.0.1/", false)
            .expect_err("IPv4 loopback must still be rejected");
        assert!(err.contains("private/localhost"), "{}", err);
        super::validate_url_for_ssrf_impl("https://example.com/", false)
            .expect("public hostname must remain allowed");
        let err = super::validate_url_for_ssrf_impl("file:///etc/passwd", false)
            .expect_err("file:// must remain rejected");
        assert!(err.contains("not allowed"), "{}", err);
    }

    /// Tiny extension trait so the test loop above can produce a useful
    /// panic message when `validate_url_for_ssrf` unexpectedly succeeds.
    trait UnwrapErrPanic<T> {
        fn unwrap_err_or_else_else_panic_with_url(self, url: &str) -> T;
    }
    impl<T, E: std::fmt::Display> UnwrapErrPanic<E> for Result<T, E> {
        fn unwrap_err_or_else_else_panic_with_url(self, url: &str) -> E {
            match self {
                Ok(_) => panic!("expected error for {}, got Ok", url),
                Err(e) => e,
            }
        }
    }
}

#[cfg(test)]
mod per_call_timeout_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn opts(pairs: Vec<(&str, Value)>) -> Value {
        let mut h = HashPairs::default();
        for (k, v) in pairs {
            h.insert(HashKey::String(k.into()), v);
        }
        Value::Hash(Rc::new(RefCell::new(h)))
    }

    #[test]
    fn extract_timeout_parses_int_and_float_seconds() {
        let h = opts(vec![("timeout", Value::Int(5))]);
        assert_eq!(
            extract_timeout(Some(&h)).unwrap(),
            Some(std::time::Duration::from_secs(5))
        );

        let h = opts(vec![("timeout", Value::Float(0.25))]);
        assert_eq!(
            extract_timeout(Some(&h)).unwrap(),
            Some(std::time::Duration::from_millis(250))
        );
    }

    #[test]
    fn extract_timeout_absent_or_null_is_none() {
        // No options hash at all.
        assert_eq!(extract_timeout(None).unwrap(), None);
        // Hash present but no `timeout` key.
        let h = opts(vec![("headers", opts(vec![]))]);
        assert_eq!(extract_timeout(Some(&h)).unwrap(), None);
        // Explicit null falls back to the client default.
        let h = opts(vec![("timeout", Value::Null)]);
        assert_eq!(extract_timeout(Some(&h)).unwrap(), None);
        // A non-hash arg is ignored, not an error.
        assert_eq!(
            extract_timeout(Some(&Value::String("x".into()))).unwrap(),
            None
        );
    }

    #[test]
    fn extract_timeout_rejects_bad_values() {
        for bad in [Value::Int(0), Value::Int(-3), Value::Float(-1.0)] {
            let h = opts(vec![("timeout", bad)]);
            assert!(
                extract_timeout(Some(&h)).is_err(),
                "non-positive timeout should error"
            );
        }
        let h = opts(vec![("timeout", Value::String("nope".into()))]);
        assert!(
            extract_timeout(Some(&h)).is_err(),
            "non-numeric timeout should error"
        );
    }

    /// A server that accepts the connection and reads the request but never
    /// replies, so the only way the client returns is via the per-call
    /// timeout. The handler thread sleeps well past the test's timeout and is
    /// reaped when the process exits.
    fn spawn_stalling_server() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("local_addr").port();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                thread::spawn(move || {
                    let mut s = stream;
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf);
                    thread::sleep(std::time::Duration::from_secs(30));
                    let _ = s.write_all(b"");
                });
            }
        });
        port
    }

    #[test]
    fn short_timeout_aborts_slow_request() {
        let port = spawn_stalling_server();
        let url = format!("http://127.0.0.1:{}/", port);
        let started = web_time::Instant::now();
        let results = run_parallel_gets(
            vec![url],
            RequestOptions {
                timeout: Some(std::time::Duration::from_millis(300)),
                headers: vec![],
                ..RequestOptions::default()
            },
        );
        let elapsed = started.elapsed();

        assert_eq!(results.len(), 1);
        results[0]
            .as_ref()
            .expect_err("a short per-call timeout should error out");
        // The connect succeeds (the server accepts), so the request can only
        // return via the per-call deadline. Returning around the configured
        // 300ms — and far under the client-wide 30s default — proves the
        // per-call timeout fired rather than a connect refusal or the client
        // default. (reqwest's top-level error string is generic, so we assert
        // on timing rather than message text.)
        assert!(
            elapsed >= std::time::Duration::from_millis(200)
                && elapsed < std::time::Duration::from_secs(5),
            "expected the request to abort near the 300ms per-call timeout, took {:?}",
            elapsed
        );
    }
}

#[cfg(test)]
mod ssrf_allowlist_tests {
    use super::{allowlist_names, validate_url_for_ssrf_impl};

    /// Tests share one process environment, so they must not run concurrently.
    fn with_allowlist<T>(value: Option<&str>, body: impl FnOnce() -> T) -> T {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        match value {
            Some(v) => std::env::set_var("SOLI_HTTP_ALLOW_HOSTS", v),
            None => std::env::remove_var("SOLI_HTTP_ALLOW_HOSTS"),
        }
        let out = body();
        std::env::remove_var("SOLI_HTTP_ALLOW_HOSTS");
        out
    }

    #[test]
    fn loopback_is_blocked_without_an_allowlist() {
        with_allowlist(None, || {
            assert!(validate_url_for_ssrf_impl("http://127.0.0.1:9090/x", false).is_err());
        });
    }

    #[test]
    fn an_allowlisted_host_and_port_is_permitted() {
        with_allowlist(Some("127.0.0.1:9090"), || {
            assert!(validate_url_for_ssrf_impl("http://127.0.0.1:9090/api", false).is_ok());
        });
    }

    /// The point of naming a port: allowlisting the proxy admin API must not
    /// also expose the database and cache listening on the same interface.
    #[test]
    fn an_allowlisted_port_does_not_open_other_ports_on_that_host() {
        with_allowlist(Some("127.0.0.1:9090"), || {
            assert!(
                validate_url_for_ssrf_impl("http://127.0.0.1:6745/_api/database", false).is_err(),
                "allowlisting one port exposed another"
            );
        });
    }

    /// What the resolver asks when it connects: the name is listed, whatever
    /// the port, and never because of an address in the list.
    #[test]
    fn the_resolver_lets_through_the_names_listed_and_no_other() {
        with_allowlist(Some("Billing.internal:8080, 127.0.0.1, [::1]:80"), || {
            let named = |host: &str| allowlist_names(host, |_| true);
            assert!(named("billing.internal"));
            assert!(named("127.0.0.1"));
            assert!(named("::1"));
            assert!(!named("rebind.example"), "a name pointing at 127.0.0.1");
            assert!(!named("evil-billing.internal"));
            assert!(!named("billing.internal.example"));
            assert!(!named("internal"));
        });
        with_allowlist(None, || assert!(!allowlist_names("localhost", |_| true)));
    }

    #[test]
    fn an_allowlist_entry_does_not_open_other_hosts() {
        with_allowlist(Some("127.0.0.1:9090"), || {
            assert!(validate_url_for_ssrf_impl("http://10.0.0.5:9090/", false).is_err());
            assert!(
                validate_url_for_ssrf_impl("http://169.254.169.254/latest/meta-data", false)
                    .is_err()
            );
        });
    }

    #[test]
    fn a_portless_entry_matches_any_port_on_that_host_only() {
        with_allowlist(Some("127.0.0.1"), || {
            assert!(validate_url_for_ssrf_impl("http://127.0.0.1:9090/", false).is_ok());
            assert!(validate_url_for_ssrf_impl("http://127.0.0.1:6745/", false).is_ok());
            assert!(validate_url_for_ssrf_impl("http://127.0.0.2:9090/", false).is_err());
        });
    }

    #[test]
    fn public_addresses_are_unaffected_by_the_allowlist() {
        with_allowlist(Some("127.0.0.1:9090"), || {
            assert!(validate_url_for_ssrf_impl("https://example.com/", false).is_ok());
        });
    }
}

#[cfg(test)]
mod request_header_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn opts(pairs: Vec<(&str, Value)>) -> Value {
        let mut h = HashPairs::default();
        for (k, v) in pairs {
            h.insert(HashKey::String(k.into()), v);
        }
        Value::Hash(Rc::new(RefCell::new(h)))
    }

    #[test]
    fn extract_headers_absent_or_null_is_empty() {
        assert!(extract_headers(None).unwrap().is_empty());
        let h = opts(vec![("timeout", Value::Int(5))]);
        assert!(extract_headers(Some(&h)).unwrap().is_empty());
        let h = opts(vec![("headers", Value::Null)]);
        assert!(extract_headers(Some(&h)).unwrap().is_empty());
        // A non-hash options arg is ignored, like `extract_timeout`.
        assert!(extract_headers(Some(&Value::String("x".into())))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn extract_headers_reads_pairs_and_stringifies_scalars() {
        let h = opts(vec![(
            "headers",
            opts(vec![
                ("Authorization", Value::String("Bearer tok".into())),
                ("X-Retry", Value::Int(3)),
                ("X-Skipped", Value::Null),
            ]),
        )]);
        let mut got = extract_headers(Some(&h)).unwrap();
        got.sort();
        assert_eq!(
            got,
            vec![
                ("Authorization".to_string(), "Bearer tok".to_string()),
                ("X-Retry".to_string(), "3".to_string()),
            ]
        );
    }

    #[test]
    fn extract_headers_rejects_bad_shapes() {
        // `headers` must be a hash.
        let h = opts(vec![("headers", Value::String("Authorization: x".into()))]);
        let err = extract_headers(Some(&h)).unwrap_err();
        assert!(err.contains("must be a hash"), "{err}");

        // Names reqwest would refuse fail up-front with the name in the message.
        let h = opts(vec![(
            "headers",
            opts(vec![("Bad Header", Value::String("v".into()))]),
        )]);
        let err = extract_headers(Some(&h)).unwrap_err();
        assert!(err.contains("Invalid HTTP header name"), "{err}");

        // So do values with a CR/LF (header injection).
        let h = opts(vec![(
            "headers",
            opts(vec![("X-Ok", Value::String("a\r\nX-Evil: b".into()))]),
        )]);
        let err = extract_headers(Some(&h)).unwrap_err();
        assert!(err.contains("Invalid value for HTTP header X-Ok"), "{err}");
        // …without echoing the (possibly secret) value back.
        assert!(!err.contains("X-Evil"), "value leaked into error: {err}");
    }

    /// A rejected `Authorization` value never lands in the error string —
    /// that string reaches the error page and the app log.
    #[test]
    fn invalid_header_error_does_not_echo_the_value() {
        let err = validate_header("Authorization", "Bearer s3cr3t-token\n").unwrap_err();
        assert!(
            err.starts_with("Invalid value for HTTP header Authorization"),
            "{err}"
        );
        assert!(!err.contains("s3cr3t"), "secret leaked: {err}");
    }

    /// Framing headers are computed from the body; a caller-supplied
    /// `Content-Length` would be sent verbatim and desync the connection.
    #[test]
    fn framing_headers_are_refused() {
        for name in ["Content-Length", "content-length", "Transfer-Encoding"] {
            let err = validate_header(name, "5").unwrap_err();
            assert!(err.contains("derived from the body"), "{name}: {err}");
        }
        // Ordinary headers still pass.
        validate_header("Content-Type", "text/plain").unwrap();
        validate_header("X-Request-Id", "abc-123").unwrap();
    }

    #[test]
    fn extract_options_combines_timeout_and_headers() {
        let h = opts(vec![
            ("timeout", Value::Float(1.5)),
            ("headers", opts(vec![("X-A", Value::String("1".into()))])),
        ]);
        let got = extract_options(Some(&h)).unwrap();
        assert_eq!(got.timeout, Some(std::time::Duration::from_millis(1500)));
        assert_eq!(got.headers, vec![("X-A".to_string(), "1".to_string())]);
    }

    /// Caller headers override the builtin's defaults (case-insensitively)
    /// instead of being appended alongside them, and untouched defaults
    /// still go out.
    #[test]
    fn apply_lets_caller_override_default_headers() {
        let client = reqwest::Client::new();
        let opts = RequestOptions {
            timeout: None,
            headers: vec![
                (
                    "content-type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                ),
                ("X-Custom".to_string(), "yes".to_string()),
            ],
            ..RequestOptions::default()
        };
        let req = opts
            .apply(
                client.post("http://example.invalid/"),
                &[
                    ("Content-Type", "application/json"),
                    ("Accept", "application/json"),
                ],
            )
            .build()
            .expect("valid request");
        let headers = req.headers();
        let content_types: Vec<_> = headers.get_all("content-type").iter().collect();
        assert_eq!(content_types.len(), 1, "no duplicate Content-Type");
        assert_eq!(content_types[0], "application/x-www-form-urlencoded");
        assert_eq!(headers.get("accept").unwrap(), "application/json");
        assert_eq!(headers.get("x-custom").unwrap(), "yes");
    }

    fn byte_array(bytes: impl IntoIterator<Item = i64>) -> Value {
        Value::Array(Rc::new(std::cell::RefCell::new(
            bytes.into_iter().map(Value::Int).collect(),
        )))
    }

    #[test]
    fn a_byte_array_body_goes_out_byte_for_byte() {
        let (body, content_type) = outgoing_body(&byte_array(0..256), None, "HTTP.post()").unwrap();
        assert_eq!(content_type, Some("application/octet-stream"));
        let req = body
            .attach(reqwest::Client::new().post("http://example.invalid/"))
            .unwrap()
            .build()
            .unwrap();
        let sent = req.body().and_then(|b| b.as_bytes()).unwrap();
        assert_eq!(sent, (0..=255u8).collect::<Vec<_>>().as_slice());

        let err = outgoing_body(&byte_array([1, 256]), None, "HTTP.post()").unwrap_err();
        assert!(err.contains("0..=255"), "{err}");
    }

    #[test]
    fn a_multipart_body_carries_text_and_binary_parts() {
        let file = opts(vec![
            ("bytes", byte_array([0, 128, 255])),
            ("filename", Value::String("a.bin".into())),
            ("content_type", Value::String("image/png".into())),
        ]);
        let fields = opts(vec![
            ("title", Value::String("hi".into())),
            ("count", Value::Int(3)),
            ("file", file),
            (
                "tags[]",
                Value::Array(Rc::new(std::cell::RefCell::new(vec![
                    Value::String("a".into()),
                    Value::String("b".into()),
                ]))),
            ),
        ]);
        let multipart = opts(vec![("multipart", Value::Bool(true))]);
        let (body, content_type) = outgoing_body(&fields, Some(&multipart), "HTTP.post()").unwrap();
        assert_eq!(content_type, None, "multipart sets its own Content-Type");
        let OutgoingBody::Multipart(parts) = &body else {
            panic!("expected multipart, got {body:?}")
        };
        let names: Vec<_> = parts.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["title", "count", "file", "tags[]", "tags[]"]);
        assert_eq!(
            parts[2].data,
            MultipartData::File {
                bytes: vec![0, 128, 255],
                filename: Some("a.bin".to_string()),
                content_type: Some("image/png".to_string()),
            }
        );
        let req = body
            .attach(reqwest::Client::new().post("http://example.invalid/"))
            .unwrap()
            .build()
            .unwrap();
        let header = req.headers().get("content-type").unwrap().to_str().unwrap();
        assert!(
            header.starts_with("multipart/form-data; boundary="),
            "{header}"
        );

        // A file part needs exactly one source.
        let bad = opts(vec![(
            "f",
            opts(vec![("filename", Value::String("x".into()))]),
        )]);
        assert!(outgoing_body(&bad, Some(&multipart), "HTTP.post()").is_err());
    }

    /// Echoes the raw request head back as the response body so the test can
    /// assert on what actually went over the wire.
    fn spawn_echo_server() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("local_addr").port();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                thread::spawn(move || {
                    let mut s = stream;
                    let mut buf = [0u8; 4096];
                    let mut head = Vec::new();
                    loop {
                        let n = s.read(&mut buf).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        head.extend_from_slice(&buf[..n]);
                        if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() > 64 * 1024 {
                            break;
                        }
                    }
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        head.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.write_all(&head);
                });
            }
        });
        port
    }

    #[test]
    fn headers_reach_the_wire() {
        let port = spawn_echo_server();
        let url = format!("http://127.0.0.1:{}/echo", port);
        let opts = RequestOptions {
            timeout: None,
            headers: vec![
                (
                    "Authorization".to_string(),
                    "Bearer secret-token".to_string(),
                ),
                ("X-Request-Source".to_string(), "soli-test".to_string()),
            ],
            ..RequestOptions::default()
        };
        let results = run_parallel_gets(vec![url], opts);
        let head = match results[0].as_ref().expect("echo server answered") {
            ResponseBody::Text(text) => text.to_lowercase(),
            other => panic!("a text body, got {other:?}"),
        };
        assert!(
            head.contains("authorization: bearer secret-token"),
            "missing Authorization in request head:\n{head}"
        );
        assert!(
            head.contains("x-request-source: soli-test"),
            "missing custom header in request head:\n{head}"
        );
    }
}

/// #659 — several `Set-Cookie` lines in one response all survive: `set-cookie`
/// is an Array of strings (even with one cookie), any other repeated header
/// is joined with `", "`.
#[cfg(all(test, not(target_arch = "wasm32")))]
mod response_headers_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn header<'a>(hash: &'a HashPairs, name: &str) -> &'a Value {
        hash.get(&HashKey::String(name.into()))
            .unwrap_or_else(|| panic!("no {name} header"))
    }

    fn strings(value: &Value) -> Vec<String> {
        match value {
            Value::Array(items) => items.borrow().iter().map(string).collect(),
            other => panic!("expected an Array, got {other:?}"),
        }
    }

    fn string(value: &Value) -> String {
        match value {
            Value::String(s) => s.to_string(),
            other => panic!("expected a String, got {other:?}"),
        }
    }

    /// Answers every connection with `head` (the header lines) and a body.
    fn server(head: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut s = stream;
                let mut buf = [0u8; 4096];
                let mut got = Vec::new();
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => got.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\n{head}Content-Length: 2\r\nConnection: close\r\n\r\nok"
                    )
                    .as_bytes(),
                );
            }
        });
        format!("http://{addr}/")
    }

    const TWO_COOKIES: &str = "Set-Cookie: a=1; Path=/; Expires=Wed, 21 Oct 2026 07:28:00 GMT\r\n\
        X-Thing: one\r\nSet-Cookie: b=2; HttpOnly\r\nX-Thing: two\r\n";

    fn fetch(url: String) -> HashPairs {
        let response = run_parallel_requests(vec![RequestConfig {
            method: "GET".to_string(),
            url,
            headers: vec![],
            body: None,
            timeout: Some(std::time::Duration::from_secs(10)),
            follow_redirects: true,
            response: ResponseMode::Text,
        }])
        .pop()
        .unwrap()
        .expect("the test server answers");
        let Value::Hash(hash) = response_to_value(response) else {
            panic!("a response is a hash")
        };
        let headers = header(&hash.borrow(), "headers").clone();
        let Value::Hash(headers) = headers else {
            panic!("headers is a hash")
        };
        let pairs = headers.borrow().clone();
        pairs
    }

    #[test]
    fn two_set_cookie_lines_are_a_two_element_array() {
        let headers = fetch(server(TWO_COOKIES));
        assert_eq!(
            strings(header(&headers, "set-cookie")),
            [
                "a=1; Path=/; Expires=Wed, 21 Oct 2026 07:28:00 GMT",
                "b=2; HttpOnly"
            ]
        );
        assert_eq!(string(header(&headers, "x-thing")), "one, two");
        assert_eq!(string(header(&headers, "content-length")), "2");
    }

    #[test]
    fn one_set_cookie_line_is_a_one_element_array() {
        let headers = fetch(server("Set-Cookie: only=1\r\n"));
        assert_eq!(strings(header(&headers, "set-cookie")), ["only=1"]);
    }

    #[test]
    fn a_stream_keeps_every_cookie_too() {
        let url = server(TWO_COOKIES);
        let (_, _, raw) = open_stream(
            "GET",
            &url,
            &[],
            None,
            std::time::Duration::from_secs(5),
            true,
        )
        .unwrap();
        let headers = response_headers_hash(
            raw.iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        );
        assert_eq!(strings(header(&headers, "set-cookie")).len(), 2);
        assert_eq!(string(header(&headers, "x-thing")), "one, two");
    }

    /// The background path sends the response as JSON text; it parses back
    /// to the same shape.
    #[test]
    fn the_json_form_parses_back_to_the_same_shape() {
        let pairs = [
            ("Set-Cookie", "a=1"),
            ("vary", "accept"),
            ("set-cookie", "b=2"),
            ("Vary", "origin"),
        ];
        let json = serde_json::Value::Object(response_headers_json(pairs)).to_string();
        let Value::Hash(parsed) = crate::interpreter::value::parse_json(&json).unwrap() else {
            panic!("an object parses to a hash")
        };
        let parsed = parsed.borrow();
        assert_eq!(strings(header(&parsed, "set-cookie")), ["a=1", "b=2"]);
        assert_eq!(string(header(&parsed, "vary")), "accept, origin");

        let direct = response_headers_hash(pairs);
        assert_eq!(strings(header(&direct, "set-cookie")), ["a=1", "b=2"]);
        assert_eq!(string(header(&direct, "vary")), "accept, origin");
        let names: Vec<String> = direct.keys().map(|k| k.to_string()).collect();
        assert_eq!(names, ["set-cookie", "vary"], "lowercase, first-seen order");
    }
}

#[cfg(test)]
mod redirect_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// `/hop/N` answers 302 to `/hop/N-1`; `/hop/0` answers 200 "landed".
    fn redirect_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut s = stream;
                let mut buf = [0u8; 4096];
                let mut got = Vec::new();
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => got.extend_from_slice(&buf[..n]),
                    }
                }
                let request = String::from_utf8_lossy(&got);
                let path = request.split_whitespace().nth(1).unwrap_or("/");
                let hops: u32 = path
                    .strip_prefix("/hop/")
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                let answer = if hops == 0 {
                    "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nlanded"
                        .to_string()
                } else {
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{addr}/hop/{}\r\n\
                         Content-Length: 5\r\nConnection: close\r\n\r\nmoved",
                        hops - 1
                    )
                };
                let _ = s.write_all(answer.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    fn get(url: String, follow_redirects: bool) -> Result<HttpResponse, String> {
        // Each followed hop is re-checked against the SSRF blocklist, which
        // refuses loopback outside the test runner.
        enable_ssrf_test_mode();
        run_parallel_requests(vec![RequestConfig {
            method: "GET".to_string(),
            url,
            headers: vec![],
            body: None,
            timeout: Some(std::time::Duration::from_secs(10)),
            follow_redirects,
            response: ResponseMode::Text,
        }])
        .pop()
        .expect("one request, one result")
    }

    fn location(response: &HttpResponse) -> Option<&str> {
        response
            .headers
            .iter()
            .find(|(name, _)| name == "location")
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn a_redirect_is_followed_by_default() {
        let base = redirect_server();
        let response = get(format!("{base}/hop/2"), true).expect("followed");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, "landed");
        assert_eq!(location(&response), None);
    }

    #[test]
    fn follow_redirects_false_returns_the_first_answer() {
        let base = redirect_server();
        let response = get(format!("{base}/hop/2"), false).expect("answered");
        assert_eq!(response.status, 302);
        assert_eq!(response.body, "moved");
        assert_eq!(location(&response), Some(format!("{base}/hop/1").as_str()));
    }

    #[test]
    fn a_chain_longer_than_ten_still_errors_by_default() {
        let base = redirect_server();
        let ten = get(format!("{base}/hop/10"), true).expect("ten hops are allowed");
        assert_eq!(ten.status, 200);
        let err = match get(format!("{base}/hop/11"), true) {
            Ok(response) => panic!("eleven hops followed, got {}", response.status),
            Err(e) => e,
        };
        assert!(err.contains("too many redirects"), "got: {err}");
    }

    #[test]
    fn a_stream_can_stop_at_the_redirect_too() {
        let base = redirect_server();
        let url = format!("{base}/hop/1");
        let timeout = std::time::Duration::from_secs(5);
        let (_, status, headers) = open_stream("GET", &url, &[], None, timeout, false).unwrap();
        assert_eq!(status, 302);
        assert!(headers.iter().any(|(name, _)| name == "location"));
        let (_, status, _) = open_stream("GET", &url, &[], None, timeout, true).unwrap();
        assert_eq!(status, 200);
    }

    #[test]
    fn follow_redirects_is_a_bool_and_defaults_to_true() {
        let options = |value: Value| hash_from_pairs([("follow_redirects".to_string(), value)]);
        assert_eq!(extract_follow_redirects(None), Ok(true));
        assert_eq!(extract_follow_redirects(Some(&Value::Null)), Ok(true));
        assert_eq!(
            extract_follow_redirects(Some(&options(Value::Null))),
            Ok(true)
        );
        assert_eq!(
            extract_follow_redirects(Some(&options(Value::Bool(false)))),
            Ok(false)
        );
        let err = extract_follow_redirects(Some(&options(Value::String("false".into()))))
            .expect_err("a string is not a bool");
        assert!(err.contains("true or false"), "got: {err}");
        assert!(
            !extract_options(Some(&options(Value::Bool(false))))
                .unwrap()
                .follow_redirects
        );
    }

    #[test]
    fn follow_redirects_is_not_sent_as_a_header() {
        let call = stream_call(
            &[
                Value::String("GET".into()),
                Value::String("https://example.com/".into()),
                hash_from_pairs([
                    ("follow_redirects".to_string(), Value::Bool(false)),
                    ("X-Thing".to_string(), Value::String("yes".into())),
                ]),
            ],
            "HTTP.stream",
        )
        .unwrap();
        assert!(!call.follow_redirects);
        assert_eq!(call.headers, [("X-Thing".to_string(), "yes".to_string())]);
    }
}

/// The `response` option: a body handed back as text (the default, UTF-8 or
/// an error), bytes, base64 or a decoded charset — on every path a body takes.
#[cfg(all(test, not(target_arch = "wasm32")))]
mod response_mode_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// What a text read chokes on: a PNG signature (0x89, CR LF, 0x1A), a
    /// NUL, 0xFF 0xFE, and a Latin-1 é.
    const BYTES: &[u8] = &[
        0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0x00, 0xff, 0xfe, 0xe9,
    ];

    /// `/bytes` answers [`BYTES`], `/empty` nothing, `/latin1` "café\r\nà"
    /// in Latin-1, `/big` 64 KiB of 0xFF, anything else "plain".
    fn server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut s = stream;
                let mut buf = [0u8; 4096];
                let mut got = Vec::new();
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => got.extend_from_slice(&buf[..n]),
                    }
                }
                let request = String::from_utf8_lossy(&got);
                let body: Vec<u8> = match request.split_whitespace().nth(1).unwrap_or("/") {
                    "/bytes" => BYTES.to_vec(),
                    "/empty" => Vec::new(),
                    "/latin1" => b"caf\xe9\r\n\xe0".to_vec(),
                    "/big" => vec![0xff; 64 * 1024],
                    _ => b"plain".to_vec(),
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes());
                // Two writes, so a stream reads more than one piece.
                let (first, rest) = body.split_at(body.len() / 2);
                let _ = s.write_all(first);
                let _ = s.flush();
                thread::sleep(std::time::Duration::from_millis(20));
                let _ = s.write_all(rest);
            }
        });
        enable_ssrf_test_mode();
        format!("http://{addr}")
    }

    fn options(mode: &str) -> Value {
        hash_from_pairs([("response".to_string(), Value::String(mode.into()))])
    }

    fn mode(name: &str) -> ResponseMode {
        parse_response_mode(name).unwrap()
    }

    /// `HTTP.<name>(args…)`, its Future resolved.
    fn call(name: &str, args: &[Value]) -> Result<Value, String> {
        let mut env = Environment::new();
        register_http_class(&mut env);
        let Some(Value::Class(class)) = env.get("HTTP") else {
            panic!("HTTP class registered")
        };
        let f = class.native_static_methods.get(name).cloned().unwrap();
        (f.func)(args)?.resolve()
    }

    fn url(base: &str, path: &str) -> Value {
        Value::String(format!("{base}{path}").into())
    }

    fn bytes_of(value: &Value) -> Vec<u8> {
        match value {
            Value::Array(items) => items
                .borrow()
                .iter()
                .map(|item| match item {
                    Value::Int(n) => u8::try_from(*n).expect("a byte"),
                    other => panic!("a byte, got {other:?}"),
                })
                .collect(),
            other => panic!("an Array of bytes, got {other:?}"),
        }
    }

    fn string_of(value: &Value) -> String {
        match value {
            Value::String(s) => s.to_string(),
            other => panic!("a String, got {other:?}"),
        }
    }

    fn body_of(response: &Value) -> Value {
        let Value::Hash(hash) = response else {
            panic!("a response hash, got {response:?}")
        };
        let body = hash.borrow().get(&HashKey::String("body".into())).cloned();
        body.expect("a body")
    }

    fn parallel(url: String, response: ResponseMode) -> Result<HttpResponse, String> {
        run_parallel_requests(vec![RequestConfig {
            method: "GET".to_string(),
            url,
            headers: vec![],
            body: None,
            timeout: Some(std::time::Duration::from_secs(10)),
            follow_redirects: true,
            response,
        }])
        .pop()
        .expect("one request, one result")
    }

    #[test]
    fn the_option_parses_and_refuses_what_it_does_not_know() {
        assert_eq!(extract_response_mode(None), Ok(ResponseMode::Text));
        assert_eq!(
            extract_response_mode(Some(&hash_from_pairs([(
                "response".to_string(),
                Value::Null
            )]))),
            Ok(ResponseMode::Text)
        );
        assert_eq!(mode("text"), ResponseMode::Text);
        assert_eq!(mode("binary"), ResponseMode::Binary);
        assert_eq!(mode("BASE64"), ResponseMode::Base64);
        assert_eq!(
            mode("latin1"),
            ResponseMode::Charset(encoding_rs::WINDOWS_1252)
        );
        assert_eq!(
            mode("iso-8859-1"),
            ResponseMode::Charset(encoding_rs::WINDOWS_1252)
        );
        assert_eq!(
            mode("shift_jis"),
            ResponseMode::Charset(encoding_rs::SHIFT_JIS)
        );

        let err = extract_response_mode(Some(&options("bytes"))).unwrap_err();
        assert!(
            err.contains("\"text\", \"binary\", \"base64\" or a charset label")
                && err.contains("\"bytes\""),
            "got: {err}"
        );
        let err = extract_response_mode(Some(&hash_from_pairs([(
            "response".to_string(),
            Value::Int(1),
        )])))
        .unwrap_err();
        assert!(
            err.contains("must be a string") && err.contains("int"),
            "got: {err}"
        );
        assert_eq!(
            extract_options(Some(&options("base64"))).unwrap().response,
            ResponseMode::Base64
        );
    }

    #[test]
    fn the_option_is_not_sent_as_a_header() {
        let call = stream_call(
            &[
                Value::String("GET".into()),
                Value::String("https://example.com/".into()),
                hash_from_pairs([
                    ("response".to_string(), Value::String("binary".into())),
                    ("X-Thing".to_string(), Value::String("yes".into())),
                ]),
            ],
            "HTTP.stream",
        )
        .unwrap();
        assert_eq!(call.response, ResponseMode::Binary);
        assert_eq!(call.headers, [("X-Thing".to_string(), "yes".to_string())]);
    }

    #[test]
    fn http_request_hands_back_bytes_base64_or_a_charset() {
        let base = server();
        let binary = call(
            "request",
            &[
                Value::String("GET".into()),
                url(&base, "/bytes"),
                options("binary"),
            ],
        )
        .unwrap();
        assert_eq!(bytes_of(&body_of(&binary)), BYTES);

        let encoded = call(
            "request",
            &[
                Value::String("GET".into()),
                url(&base, "/bytes"),
                options("base64"),
            ],
        )
        .unwrap();
        assert_eq!(string_of(&body_of(&encoded)), base64_encode(BYTES));
        assert_eq!(base64_encode(BYTES), "iVBORw0KGgoA//7p");

        let latin1 = call(
            "request",
            &[
                Value::String("GET".into()),
                url(&base, "/latin1"),
                options("latin1"),
            ],
        )
        .unwrap();
        assert_eq!(string_of(&body_of(&latin1)), "café\r\nà");

        let empty = call(
            "request",
            &[
                Value::String("GET".into()),
                url(&base, "/empty"),
                options("binary"),
            ],
        )
        .unwrap();
        assert_eq!(bytes_of(&body_of(&empty)), Vec::<u8>::new());
    }

    #[test]
    fn the_default_is_unchanged_and_its_error_names_the_option() {
        let base = server();
        let plain = call(
            "request",
            &[Value::String("GET".into()), url(&base, "/plain")],
        )
        .unwrap();
        assert_eq!(string_of(&body_of(&plain)), "plain");
        let err = call(
            "request",
            &[Value::String("GET".into()), url(&base, "/bytes")],
        )
        .expect_err("bytes are not UTF-8");
        assert!(err.contains("invalid UTF-8 in response body"), "got: {err}");
        assert!(
            err.contains("{\"response\": \"binary\"|\"base64\"}"),
            "got: {err}"
        );
        let err = call(
            "request",
            &[
                Value::String("GET".into()),
                url(&base, "/plain"),
                options("utf-32"),
            ],
        )
        .expect_err("an unknown mode");
        assert!(err.contains("charset label"), "got: {err}");
    }

    #[test]
    fn the_verb_helpers_take_it_and_the_json_ones_refuse_bytes() {
        let base = server();
        let got = call("get", &[url(&base, "/bytes"), options("binary")]).unwrap();
        assert_eq!(bytes_of(&got), BYTES);
        let got = call("get", &[url(&base, "/bytes"), options("base64")]).unwrap();
        assert_eq!(string_of(&got), base64_encode(BYTES));
        let got = call(
            "post",
            &[
                url(&base, "/latin1"),
                Value::String("".into()),
                options("latin1"),
            ],
        )
        .unwrap();
        assert_eq!(string_of(&got), "café\r\nà");
        let got = call("delete", &[url(&base, "/empty"), options("base64")]).unwrap();
        assert_eq!(string_of(&got), "");

        let err = call("get_json", &[url(&base, "/plain"), options("binary")]).unwrap_err();
        assert!(
            err.contains("HTTP.get_json() parses the body as text"),
            "got: {err}"
        );
        let err = call(
            "get_all_json",
            &[
                Value::Array(Rc::new(RefCell::new(vec![url(&base, "/plain")]))),
                options("base64"),
            ],
        )
        .unwrap_err();
        assert!(err.contains("HTTP.get_all_json()"), "got: {err}");

        let all = call(
            "get_all",
            &[
                Value::Array(Rc::new(RefCell::new(vec![
                    url(&base, "/bytes"),
                    url(&base, "/empty"),
                ]))),
                options("binary"),
            ],
        )
        .unwrap();
        let Value::Array(items) = all else {
            panic!("an array")
        };
        assert_eq!(bytes_of(&items.borrow()[0]), BYTES);
        assert_eq!(bytes_of(&items.borrow()[1]), Vec::<u8>::new());
    }

    #[test]
    fn http_parallel_items_take_it_each() {
        let base = server();
        let response = parallel(format!("{base}/bytes"), ResponseMode::Binary).unwrap();
        assert_eq!(response.body, ResponseBody::Bytes(BYTES.to_vec()));
        let response = parallel(format!("{base}/bytes"), ResponseMode::Base64).unwrap();
        assert_eq!(response.body, base64_encode(BYTES).as_str());
        let response = parallel(format!("{base}/plain"), ResponseMode::Text).unwrap();
        assert_eq!(response.body, "plain");

        let config = hash_from_pairs([
            (
                "url".to_string(),
                Value::String(format!("{base}/bytes").into()),
            ),
            ("response".to_string(), Value::String("binary".into())),
        ]);
        assert_eq!(
            parse_request_config(&config).unwrap().response,
            ResponseMode::Binary
        );
    }

    #[test]
    fn the_response_cap_still_applies_to_bytes() {
        let base = server();
        let url = format!("{base}/big");
        let err = run_user_http_request(move |client| async move {
            let resp = client.get(&url).send().await.map_err(|e| e.to_string())?;
            read_response_body_up_to(resp, ResponseMode::Binary, 1024).await
        })
        .expect_err("64 KiB is over a 1 KiB cap");
        assert!(
            err.contains("exceeded 1024 bytes (SOLI_HTTP_MAX_RESPONSE_BYTES)"),
            "got: {err}"
        );
    }

    #[test]
    fn a_stream_gives_raw_chunks_and_decodes_lines_from_a_charset() {
        let base = server();
        let idle = std::time::Duration::from_secs(5);
        let (id, _, _) = open_stream_as(
            "GET",
            &format!("{base}/bytes"),
            &[],
            None,
            idle,
            true,
            ResponseMode::Binary,
        )
        .unwrap();
        let mut got = Vec::new();
        while let Some(chunk) = stream_next_chunk(id).unwrap() {
            assert!(!chunk.is_empty(), "no empty chunk");
            got.extend(chunk);
        }
        assert_eq!(got, BYTES, "every byte, CR LF included");

        let (id, _, _) = open_stream_as(
            "GET",
            &format!("{base}/latin1"),
            &[],
            None,
            idle,
            true,
            mode("latin1"),
        )
        .unwrap();
        assert_eq!(stream_next_line(id).unwrap().as_deref(), Some("café"));
        assert_eq!(stream_next_line(id).unwrap().as_deref(), Some("à"));
        assert_eq!(stream_next_line(id).unwrap(), None);
    }
}
