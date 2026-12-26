//! The listening half of the server: one OS thread owning a tokio runtime, a
//! listener, and a task per connection.
//!
//! Lifted out of `run_hyper_server_worker_pool`, where it was 261 lines of
//! four nested layers — thread, runtime, accept loop, connection task — and
//! where every value it needed had already been cloned into a
//! `*_for_tokio` local just above it, which is what made it a closure rather
//! than a function. Those clones are [`Server`]'s fields now.
//!
//! The layers are four functions: [`spawn`] owns the thread and the runtime,
//! [`bind`] finds a port, [`accept_loop`] takes sockets, [`serve_connection`]
//! holds one for as long as it lives, and [`dispatch`] answers one request on
//! it.

use std::net::SocketAddr;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use bytes::Bytes;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

use super::tls::{Tls, HANDSHAKE_TIMEOUT};
use super::{
    add_header_checked, cors, full, handle_hyper_request, lanes, pipeline, server_constants,
    shutdown, spawn_drain_on_signal, strict_port_requested, tenant, vhost, worker_io, ResponseBody,
    TenantRuntime,
};

/// Everything the listening thread needs, gathered rather than captured.
pub(super) struct Server {
    /// Which interface to listen on (`SOLI_HOST`, or a default that depends
    /// on whether this is an application or a served folder).
    pub bind_host: std::net::IpAddr,
    /// The port asked for. `0` means "any", and a taken one is scanned past
    /// unless `--strict-port`.
    pub port: u16,
    /// Sized for I/O concurrency, not for the interpreter-worker count: the
    /// workers reach their outbound SoliDB and HTTP calls by `block_on` on
    /// this runtime, so it needs room for every worker's outbound call *plus*
    /// inbound serving headroom. Sizing it to the worker count starved it —
    /// with `--workers 1` the single I/O thread had to serve the inbound
    /// request and drive the outbound DB call at once, and stalled to the 30s
    /// client timeout on every request.
    pub tokio_worker_threads: usize,
    /// How many runtimes the connections are spread over. See `lanes`.
    pub net_runtimes: usize,
    /// The workers' own runtimes, instead of `net_runtimes` ones. See `worker_io`.
    pub worker_lanes: Vec<tokio::runtime::Handle>,
    /// The one application this process serves. A host serving several would
    /// build the router with one entry per mounted application; nothing in
    /// the request path would differ.
    pub runtime: TenantRuntime,
    /// HTTPS, on `port` or on a port of its own beside it.
    pub tls: Option<Tls>,
    /// Answered as soon as the runtime exists, because the interpreter
    /// workers cannot start without a handle to `block_on`.
    pub runtime_handle_tx: std::sync::mpsc::Sender<tokio::runtime::Handle>,
    /// Answered with the port the kernel actually gave us, which is not
    /// `port` when that was `0` or already taken.
    pub bound_port_tx: std::sync::mpsc::Sender<u16>,
}

/// Start listening, on a thread of its own.
///
/// Returns immediately; the caller waits on `runtime_handle_tx` and
/// `bound_port_tx` for the two facts it needs back.
pub(super) fn spawn(server: Server) {
    let Server {
        bind_host,
        port,
        tokio_worker_threads,
        net_runtimes,
        worker_lanes,
        runtime: tenant_runtime,
        tls,
        runtime_handle_tx,
        bound_port_tx,
    } = server;

    raise_open_files_limit();

    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(tokio_worker_threads)
            .enable_all()
            .build()
            .expect("Failed to create tokio runtime");
        // Owned by this thread, which never ends: dropping one would close
        // its connections.
        let net_runtimes = lanes::start(if worker_lanes.is_empty() {
            net_runtimes
        } else {
            0
        });
        let lanes: Vec<_> = net_runtimes
            .iter()
            .map(|r| r.handle().clone())
            .chain(worker_lanes)
            .collect();

        runtime.block_on(async move {
            // Send runtime handle to main thread for workers to use
            let handle = tokio::runtime::Handle::current();
            crate::serve::websocket::set_runtime_handle(handle.clone());
            let _ = runtime_handle_tx.send(handle);

            // Bounds how many connections can be open at once (see
            // `server_constants::max_connections`). A semaphore rather than a
            // counter so the permit is released by `Drop` on every exit path.
            let connection_limiter = Arc::new(tokio::sync::Semaphore::new(
                match server_constants::max_connections() {
                    0 => tokio::sync::Semaphore::MAX_PERMITS,
                    n => n,
                },
            ));

            let listeners = bind(bind_host, port, &lanes).await;
            // Report the port the OS actually gave us, not the one we asked
            // for. They differ when `port` is 0: the caller is asking for an
            // ephemeral port, the kernel picks one — so without this the bound
            // port is undiscoverable and every consumer (the startup banner, a
            // desktop shell that has to open a browser at the right URL) sees
            // `0`.
            let bound_port = listeners
                .first()
                .and_then(|listener| listener.socket.local_addr().ok())
                .map_or(port, |addr| addr.port());
            // Before the port is announced: a server that cannot open its
            // HTTPS port does not start.
            let beside = match tls.as_ref().and_then(|tls| tls.port_beside) {
                Some(https_port) => Some(bind_exactly(bind_host, https_port, &lanes).await),
                None => None,
            };
            let _ = bound_port_tx.send(bound_port);

            // Own SIGTERM/SIGINT for the lifetime of the server so shutdown
            // drains instead of truncating.
            spawn_drain_on_signal();

            // One application, so the router is a single fallback entry that
            // answers every `Host`. A host serving several would build this
            // with `Router::new()` and one `insert` per mounted application;
            // nothing else in the request path would differ.
            //
            // One router per listener: every request bumps its count, which
            // the cores would otherwise pass around.
            let accept = |listeners: Vec<lanes::Listener>, tls: Option<TlsAcceptor>| {
                for lanes::Listener { runtime, socket } in listeners {
                    let router = Arc::new(vhost::Router::single(tenant_runtime.clone()));
                    let limiter = connection_limiter.clone();
                    runtime.spawn(accept_loop(socket, tls.clone(), router, limiter));
                }
            };

            if let Some(tls) = &tls {
                tls.watch_for_renewal();
            }
            let acceptor = tls.map(|tls| tls.acceptor);
            match beside {
                Some(https) => {
                    accept(listeners, None);
                    accept(https, acceptor);
                }
                None => accept(listeners, acceptor),
            }
            // Returning would drop the runtime, and its connections with it.
            std::future::pending::<()>().await;
        });
    });
}

/// Bind `port`, or the first free port above it.
///
/// `--strict-port` turns "already in use" into an exit instead of a scan,
/// because a caller that pinned a port is usually a script that will talk to
/// exactly that one. Every failure here exits the process: there is no server
/// without a listener, and half a server is worse than none.
async fn bind(
    bind_host: std::net::IpAddr,
    port: u16,
    lanes: &[tokio::runtime::Handle],
) -> Vec<lanes::Listener> {
    let mut try_port = port;
    loop {
        let addr = SocketAddr::from((bind_host, try_port));
        match lanes::listen(addr, lanes).await {
            Ok(listeners) => break listeners,
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                if strict_port_requested() {
                    eprintln!(
                        "Port {} is already in use and --strict-port was given, so no \
                         other port will be tried.",
                        port
                    );
                    std::process::exit(1);
                }
                if try_port == port {
                    eprintln!(
                        "Port {} is already in use, looking for a free port...",
                        port
                    );
                }
                try_port = try_port.checked_add(1).unwrap_or_else(|| {
                    eprintln!("No free port found");
                    std::process::exit(1);
                });
            }
            Err(e) => {
                eprintln!("Failed to bind: {}", e);
                std::process::exit(1);
            }
        }
    }
}

/// Bind the HTTPS port or exit: unlike [`bind`], it never takes the next one.
/// Whoever names a second port has clients that will call that one.
async fn bind_exactly(
    bind_host: std::net::IpAddr,
    port: u16,
    lanes: &[tokio::runtime::Handle],
) -> Vec<lanes::Listener> {
    match lanes::listen(SocketAddr::from((bind_host, port)), lanes).await {
        Ok(listeners) => listeners,
        Err(e) => {
            eprintln!("Failed to bind the HTTPS port {port} (SOLI_TLS_PORT): {e}");
            std::process::exit(1);
        }
    }
}

/// Accept for as long as the process lives, a drain included: a load balancer
/// has to reach `/_ready` to learn this instance is going away.
async fn accept_loop(
    listener: TcpListener,
    // `None` for plain HTTP.
    tls: Option<TlsAcceptor>,
    router: Arc<vhost::Router<TenantRuntime>>,
    connection_limiter: Arc<tokio::sync::Semaphore>,
) {
    loop {
        let (stream, peer_addr) = match listener.accept().await {
            Ok(conn) => conn,
            Err(e) if accept_error_is_exhaustion(&e) => {
                // Out of file descriptors (or kernel memory): the pending
                // connection stays in the backlog and accept fails again at
                // once, so retrying straight away spins this thread at 100%
                // until something closes. Back off and say why, instead.
                if exhaustion_warning_due() {
                    eprintln!(
                        "[serve] cannot accept connections: {e}; retrying every {} ms \
                         (raise the open-files limit, `ulimit -n`)",
                        ACCEPT_EXHAUSTION_BACKOFF.as_millis()
                    );
                }
                tokio::time::sleep(ACCEPT_EXHAUSTION_BACKOFF).await;
                continue;
            }
            // Per-connection failures (a peer that reset before we got to
            // it): nothing is exhausted, take the next one.
            Err(_) => continue,
        };
        // Disable Nagle's algorithm: without this, small responses
        // written across multiple TCP segments stall ~40ms waiting on
        // the peer's delayed-ACK, even when the CPU is idle. Matches the
        // proxy/db convention which already set this on their sockets.
        let _ = stream.set_nodelay(true);

        // Global connection cap. Without one, a client that opens
        // sockets and trickles bodies exhausts file descriptors and
        // memory long before any per-request limit applies. Closing
        // immediately past the cap sheds the flood while keeping the
        // listener responsive for everyone else.
        let connection_permit = match connection_limiter.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                // Drop the stream: a RST is the fastest possible signal
                // to a well-behaved client to back off.
                drop(stream);
                continue;
            }
        };

        let router = router.clone(); // Arc clone is cheap
        let Some(tls) = tls.clone() else {
            let io = TokioIo::new(stream);
            tokio::spawn(serve_connection(
                io,
                false,
                router,
                peer_addr,
                connection_permit,
            ));
            continue;
        };
        // The handshake is the connection's own task: here it would hold up
        // every other client.
        tokio::spawn(async move {
            let handshake = tokio::time::timeout(HANDSHAKE_TIMEOUT, tls.accept(stream)).await;
            // One that failed or never finished is a scanner, or a client that
            // refuses the certificate, and it knows.
            if let Ok(Ok(stream)) = handshake {
                let io = TokioIo::new(stream);
                serve_connection(io, true, router, peer_addr, connection_permit).await;
            }
        });
    }
}

/// How long the accept loop waits after a resource-exhaustion error.
const ACCEPT_EXHAUSTION_BACKOFF: Duration = Duration::from_millis(50);
/// How often it says so while the condition lasts.
const ACCEPT_EXHAUSTION_WARN_EVERY: Duration = Duration::from_secs(10);

/// Whether to say it now: a long run of failures logs once per interval, for
/// all the accept loops together.
fn exhaustion_warning_due() -> bool {
    static LAST: std::sync::Mutex<Option<web_time::Instant>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = web_time::Instant::now();
    let due = last.is_none_or(|t| now.duration_since(t) >= ACCEPT_EXHAUSTION_WARN_EVERY);
    if due {
        *last = Some(now);
    }
    due
}

/// Errors that mean the process or the kernel is out of something, rather than
/// that one connection went wrong: retrying immediately cannot succeed.
fn accept_error_is_exhaustion(e: &std::io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::EMFILE) | Some(libc::ENFILE) | Some(libc::ENOBUFS) | Some(libc::ENOMEM)
    )
}

/// Raise the soft open-files limit to the hard one, once, at startup.
///
/// Every connection, WebSocket, database pool socket and log file is a
/// descriptor, and many distributions still default the soft limit to 1,024
/// while allowing far more: a server holding a thousand WebSockets plus its
/// database pools crosses it, and `accept` starts failing. The hard limit is
/// what the operator allowed; the soft one is only where the shell started.
#[cfg(unix)]
fn raise_open_files_limit() {
    // SAFETY: getrlimit/setrlimit only read and write the struct passed in.
    unsafe {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 || limit.rlim_cur >= limit.rlim_max
        {
            return;
        }
        // macOS reports an unlimited hard limit but refuses a soft limit above
        // OPEN_MAX; a bounded target works everywhere.
        let target = limit.rlim_max.min(1 << 20);
        let raised = libc::rlimit {
            rlim_cur: target,
            rlim_max: limit.rlim_max,
        };
        if libc::setrlimit(libc::RLIMIT_NOFILE, &raised) != 0 && target > 10_240 {
            let fallback = libc::rlimit {
                rlim_cur: 10_240,
                rlim_max: limit.rlim_max,
            };
            libc::setrlimit(libc::RLIMIT_NOFILE, &fallback);
        }
    }
}

#[cfg(not(unix))]
fn raise_open_files_limit() {}

/// One connection, for as long as it is open.
async fn serve_connection<S>(
    io: TokioIo<S>,
    over_tls: bool,
    router: Arc<vhost::Router<TenantRuntime>>,
    peer_addr: SocketAddr,
    // Released when this connection ends, however it ends.
    _connection_permit: tokio::sync::OwnedSemaphorePermit,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    // Held for the whole connection so the drain knows when the
    // last client has actually finished. Dropped on every exit
    // path, including error and panic.
    let _conn = shutdown::ConnectionGuard::new();
    // Request accounting for the idle watchdog below: how many requests have
    // started on this connection, and how many are still being answered.
    let activity = Arc::new(ConnectionActivity::default());
    let service_activity = activity.clone();
    let service = service_fn(move |req| {
        let router = router.clone(); // Arc clone is cheap
        let in_flight = InFlight::start(service_activity.clone());
        async move {
            let _in_flight = in_flight;
            let Some(common) = worker_io::answered_elsewhere(&req) else {
                return dispatch(req, &router, peer_addr, over_tls).await;
            };
            let answer = async move { dispatch(req, &router, peer_addr, over_tls).await };
            common.spawn(answer).await.unwrap_or_else(|e| {
                eprintln!("[serve] a request ended without an answer: {e}");
                Ok(pipeline::internal_error())
            })
        }
    });
    // `hyper_util::server::conn::auto::Builder` auto-detects
    // HTTP/1.1 vs HTTP/2 (h2c prior knowledge) from the first
    // bytes the client sends. h1 connections go through the
    // same `http1::Builder` as before; h2c connections get a
    // multiplexed stream handler with one TCP connection
    // carrying N concurrent requests. SEC-045's 10 s header
    // read timeout still applies on the h1 path.
    //
    // `Builder::new` takes an executor (used by h2 to spawn
    // stream tasks), not the IO — the IO goes into
    // `serve_connection_with_upgrades` below.
    let mut builder = auto::Builder::new(hyper_util::rt::TokioExecutor::new());
    // Configure h1: bound the header read timeout so slowloris
    // attackers don't pin accept slots. h2c has its own
    // header-equivalent timeouts inside hyper.
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(10));
    // h2c had no liveness bound at all: a peer that vanished without a FIN
    // (or never sent another byte) held its task and a connection permit
    // forever. Ping it; no acknowledgement within the timeout closes the
    // connection. The timer is required for the pings to run.
    builder
        .http2()
        .timer(TokioTimer::new())
        .keep_alive_interval(Duration::from_secs(
            server_constants::h2_keep_alive_interval_secs(),
        ))
        .keep_alive_timeout(Duration::from_secs(20));
    // MUST be the `_with_upgrades` variant: plain
    // `serve_connection` never performs the HTTP/1.1 protocol
    // upgrade after a 101, so every WebSocket (live reload,
    // /ws/* routes, LiveView, presence) dies with
    // "Handshake not finished". h2 streams are unaffected by
    // the wrapper — it only arms the h1 upgrade path.
    let connection = builder.serve_connection_with_upgrades(io, service);
    tokio::pin!(connection);

    // Idle watchdog. Pings only prove the peer is alive, and a live client
    // can hold an h2c connection open forever without sending a request —
    // twenty thousand of those exhaust `SOLI_MAX_CONNECTIONS`. (h1 already
    // closes an idle keep-alive connection through `header_read_timeout`.)
    // A connection with nothing in flight and no new request for a whole idle
    // period is shut down gracefully: h2 sends GOAWAY and lets open streams
    // (SSE included) finish; h1 finishes the current response first.
    let idle = Duration::from_secs(server_constants::connection_idle_timeout_secs());
    let mut seen_requests = activity.started();
    let mut shutting_down = false;
    loop {
        tokio::select! {
            _result = connection.as_mut() => {
                // Connection errors are silently ignored, as before.
                break;
            }
            _ = tokio::time::sleep(idle), if !shutting_down => {
                let started = activity.started();
                if started == seen_requests && activity.in_flight() == 0 {
                    connection.as_mut().graceful_shutdown();
                    shutting_down = true;
                }
                seen_requests = started;
            }
        }
    }
}

/// Per-connection request counters for the idle watchdog in
/// [`serve_connection`]. Two relaxed atomics per request.
#[derive(Default)]
struct ConnectionActivity {
    started: std::sync::atomic::AtomicU64,
    in_flight: std::sync::atomic::AtomicUsize,
}

impl ConnectionActivity {
    fn started(&self) -> u64 {
        self.started.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn in_flight(&self) -> usize {
        self.in_flight.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// One request being answered; dropped (on every path) when its handler
/// future completes or is cancelled.
struct InFlight(Arc<ConnectionActivity>);

impl InFlight {
    fn start(activity: Arc<ConnectionActivity>) -> Self {
        activity
            .started
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        activity
            .in_flight
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        InFlight(activity)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0
            .in_flight
            .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// One request, from the connection task to `handle_hyper_request` and back.
///
/// Three things happen around the handler and none of them is routing: the
/// drain check, choosing which application serves this `Host`, and CORS.
async fn dispatch(
    mut req: Request<Incoming>,
    router: &vhost::Router<TenantRuntime>,
    peer_addr: SocketAddr,
    over_tls: bool,
) -> Result<Response<ResponseBody>, hyper::Error> {
    // Draining: refuse new work, but let the probes
    // through — `/_ready` answering 503 is precisely how
    // a load balancer learns to stop routing here, and it
    // cannot do that if the drain check swallows it.
    if shutdown::is_draining() && !matches!(req.uri().path(), "/_health" | "/_ready") {
        return Ok(Response::builder()
            .status(StatusCode::SERVICE_UNAVAILABLE)
            .header("Connection", "close")
            .body(full(Bytes::from("Server shutting down")))
            .unwrap());
    }
    if req.version() == hyper::Version::HTTP_2 {
        let authority = req.uri().authority().cloned();
        http2_headers_as_http1(req.headers_mut(), authority.as_ref());
    }
    // Operator and probe paths never belong in a search index: stamped
    // `X-Robots-Tag` below, on every answer — the page, its 401/404 and the
    // probes alike (`stamp_noindex`).
    let noindex = is_noindex_path(req.uri().path());
    // Which application serves this. `Host` first (an
    // HTTP/2 request has one from its `:authority`, just
    // above), and the URI authority behind it, for an
    // HTTP/1 request in absolute form.
    let host = req
        .headers()
        .get(hyper::header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| req.uri().host());
    // Borrowed, not cloned: the bundle holds several channel senders whose
    // shared refcounts every request would otherwise bump and drop.
    let Some(runtime) = router.resolve(host) else {
        // No application claims this host and there is
        // no fallback. 421 is the answer that tells a
        // client it reached the wrong server, rather
        // than handing it whichever app is first.
        return Ok(Response::builder()
            .status(StatusCode::MISDIRECTED_REQUEST)
            .header("Server", "soliMVC")
            .body(full(Bytes::from("Misdirected request")))
            .unwrap());
    };
    // Everything from here runs as that tenant, on
    // every thread this future is polled on: the CORS
    // and CSRF policies, the cookie jar, the session
    // config and the dev-bar store are all keyed by it,
    // and a thread-local binding does not survive an
    // `.await`.
    let tenant_id = runtime.tenant;
    let (result, cors_decision) = tenant::task_scope(tenant_id, async move {
        // Built-in CORS (`cors("/api/*", {...})` in
        // config/routes.sl). Wraps the whole handler so
        // every response of a CORS-managed path —
        // buffered, streamed, static, or error — carries
        // the allow headers, and preflights are answered
        // before routing.
        let cors_decision = cors::evaluate(req.method().as_str(), req.uri().path(), req.headers());
        if let Some(preflight) = cors_decision.as_ref().and_then(|d| d.preflight.as_ref()) {
            let mut builder = Response::builder()
                .status(StatusCode::NO_CONTENT)
                .header("Server", "soliMVC");
            for (key, value) in preflight {
                builder = add_header_checked(builder, key, value);
            }
            let preflight_response = Ok(builder
                .body(full(Bytes::new()))
                .unwrap_or_else(|_| Response::new(full(Bytes::new()))));
            // A preflight carries no allow headers of
            // its own beyond the ones just added.
            return (preflight_response, None);
        }
        let result = handle_hyper_request(req, runtime, peer_addr, over_tls).await;
        // The decision leaves the scope with the result:
        // the allow headers are stamped on the response
        // below, outside it.
        (result, cors_decision)
    })
    .await;
    let result = result.map(|mut response| {
        if noindex {
            stamp_noindex(&mut response);
        }
        response
    });
    match (result, cors_decision) {
        (Ok(mut response), Some(decision)) => {
            for (key, value) in decision.response_headers {
                if let (Ok(name), Ok(val)) = (
                    hyper::header::HeaderName::try_from(key.as_str()),
                    hyper::header::HeaderValue::try_from(value.as_str()),
                ) {
                    response.headers_mut().append(name, val);
                }
            }
            Ok(response)
        }
        (result, _) => result,
    }
}

/// Two headers HTTP/2 spells its own way, put as the rest of the server reads
/// them: `Host`, which a client sends as `:authority` and hyper leaves in the
/// URI, and `Cookie`, which a client may split into one field per cookie
/// (RFC 9113 §8.2.3 has the server join them with `; `). Without this the
/// CSRF check had no host to compare an `Origin` to, and only the first cookie
/// existed: no session, and every POST a 403.
fn http2_headers_as_http1(
    headers: &mut hyper::HeaderMap,
    authority: Option<&hyper::http::uri::Authority>,
) {
    use hyper::header::{HeaderValue, COOKIE, HOST};
    if !headers.contains_key(HOST) {
        // An authority is a valid header value; one that is not adds nothing.
        if let Some(host) = authority.and_then(|a| HeaderValue::from_str(a.as_str()).ok()) {
            headers.insert(HOST, host);
        }
    }
    let mut cookies = headers.get_all(COOKIE).iter();
    if cookies.next().is_some() && cookies.next().is_some() {
        let fields: Vec<&[u8]> = headers
            .get_all(COOKIE)
            .iter()
            .map(HeaderValue::as_bytes)
            .collect();
        if let Ok(joined) = HeaderValue::from_bytes(&fields.join(&b"; "[..])) {
            headers.insert(COOKIE, joined);
        }
    }
}

/// The framework's own operator pages (`/__soli/…`: jobs, errors, slow
/// queries, mailers, mobile…) and probes (`/_health`, `/_ready`, `/_metrics`,
/// `/up`). They answer before the application, so the application cannot
/// mark them itself; their HTML says `noindex`, but a 401 challenge, a 404 or
/// a plain-text probe has no HTML to say it in.
fn is_noindex_path(path: &str) -> bool {
    path == "/__soli"
        || path.starts_with("/__soli/")
        || matches!(path, "/_health" | "/_ready" | "/_metrics" | "/up")
}

/// `X-Robots-Tag: noindex, nofollow`, unless the response already set one.
fn stamp_noindex(response: &mut Response<ResponseBody>) {
    response
        .headers_mut()
        .entry("x-robots-tag")
        .or_insert(hyper::header::HeaderValue::from_static("noindex, nofollow"));
}

#[cfg(test)]
mod http2_tests {
    use super::http2_headers_as_http1;
    use hyper::header::{HeaderValue, COOKIE, HOST};
    use hyper::http::uri::Authority;

    #[test]
    fn the_authority_is_the_host_and_split_cookies_are_joined() {
        let authority = Authority::from_static("app.example:8443");
        let mut headers = hyper::HeaderMap::new();
        for cookie in ["a=1", "session_id=x; b=2", "c=3"] {
            headers.append(COOKIE, HeaderValue::from_static(cookie));
        }
        http2_headers_as_http1(&mut headers, Some(&authority));
        assert_eq!(headers[HOST], "app.example:8443");
        let cookies: Vec<_> = headers.get_all(COOKIE).iter().collect();
        assert_eq!(cookies, ["a=1; session_id=x; b=2; c=3"]);

        // What is there already stays as it is.
        let mut headers = hyper::HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("other.example"));
        headers.insert(COOKIE, HeaderValue::from_static("a=1"));
        http2_headers_as_http1(&mut headers, Some(&authority));
        assert_eq!(headers[HOST], "other.example");
        assert_eq!(headers[COOKIE], "a=1");
        let mut headers = hyper::HeaderMap::new();
        http2_headers_as_http1(&mut headers, None);
        assert!(headers.is_empty());
    }
}

#[cfg(test)]
mod noindex_tests {
    use super::{full, is_noindex_path, stamp_noindex, Bytes, Response};

    #[test]
    fn operator_pages_and_probes_are_noindex() {
        for path in [
            "/__soli",
            "/__soli/jobs",
            "/__soli/errors",
            "/__soli/slow_queries/0123456789abcdef/delete",
            "/__soli/mailers/",
            "/_health",
            "/_ready",
            "/_metrics",
            "/up",
        ] {
            assert!(is_noindex_path(path), "{path}");
        }
    }

    #[test]
    fn application_paths_are_left_alone() {
        for path in [
            "/",
            "/admin",
            "/__solid",
            "/_healthz",
            "/upload",
            "/soli/jobs",
            "/openapi",
        ] {
            assert!(!is_noindex_path(path), "{path}");
        }
    }

    #[test]
    fn the_header_is_added_once_and_an_existing_one_is_kept() {
        let mut response = Response::new(full(Bytes::new()));
        stamp_noindex(&mut response);
        stamp_noindex(&mut response);
        let values: Vec<_> = response.headers().get_all("x-robots-tag").iter().collect();
        assert_eq!(values, ["noindex, nofollow"]);

        let mut own = Response::builder()
            .header("X-Robots-Tag", "noindex")
            .body(full(Bytes::new()))
            .unwrap();
        stamp_noindex(&mut own);
        assert_eq!(own.headers()["x-robots-tag"], "noindex");
    }
}

#[cfg(test)]
mod accept_error_tests {
    use super::accept_error_is_exhaustion;
    use std::io::{Error, ErrorKind};

    #[test]
    fn running_out_of_descriptors_is_exhaustion() {
        for code in [libc::EMFILE, libc::ENFILE, libc::ENOBUFS, libc::ENOMEM] {
            assert!(
                accept_error_is_exhaustion(&Error::from_raw_os_error(code)),
                "{code}"
            );
        }
    }

    #[test]
    fn a_connection_that_went_away_is_not() {
        assert!(!accept_error_is_exhaustion(&Error::from_raw_os_error(
            libc::ECONNABORTED
        )));
        assert!(!accept_error_is_exhaustion(&Error::from(
            ErrorKind::ConnectionReset
        )));
    }
}
