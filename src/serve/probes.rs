//! The three endpoints an orchestrator and a scraper ask for: liveness,
//! readiness, and Prometheus metrics.
//!
//! Lifted out of `handle_hyper_request`. They answer from the path, the request
//! headers and the peer address, and they run before any routing — so they are
//! a function, not a stage of the request pipeline.

use std::net::IpAddr;

use bytes::Bytes;
use hyper::{HeaderMap, Response, StatusCode};

use super::{full, metrics_request_allowed, shutdown, ResponseBody};

fn process_metrics(metrics: &mut String) {
    use std::{fmt::Write, sync::OnceLock, time::Instant};
    // A server-side monotonic clock keeps rates independent of network delays
    // and clock corrections, including when comparing saved scrapes.
    static FIRST: OnceLock<Instant> = OnceLock::new();
    let elapsed = FIRST.get_or_init(Instant::now).elapsed().as_secs_f64();
    let _ = writeln!(metrics, "# HELP soli_metrics_elapsed_seconds Monotonic seconds since the first metrics scrape.\n# TYPE soli_metrics_elapsed_seconds gauge\nsoli_metrics_elapsed_seconds {elapsed}");
    #[cfg(unix)]
    {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: getrusage writes a complete rusage on success.
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } == 0 {
            let usage = unsafe { usage.assume_init() };
            let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
            let cpu = seconds(usage.ru_utime) + seconds(usage.ru_stime);
            let _ = writeln!(metrics, "# HELP soli_process_cpu_seconds_total User and system CPU time for all process threads.\n# TYPE soli_process_cpu_seconds_total counter\nsoli_process_cpu_seconds_total {cpu}");
        }
    }
    if let Some(bytes) = super::dev_bar::read_rss_kb().and_then(|kb| kb.checked_mul(1024)) {
        let _ = writeln!(metrics, "# HELP soli_process_resident_memory_bytes Current process resident memory.\n# TYPE soli_process_resident_memory_bytes gauge\nsoli_process_resident_memory_bytes {bytes}");
    }
}

fn plain(status: StatusCode, body: &'static [u8]) -> Response<ResponseBody> {
    Response::builder()
        .status(status)
        .header("Content-Type", "text/plain; charset=utf-8")
        .header("Cache-Control", "no-store")
        .body(full(Bytes::from_static(body)))
        .expect("static plain-text response is always valid")
}

/// `/_health`, `/_ready` and `/_metrics`, or `None` for anything else.
pub(super) fn handle(
    path: &str,
    method: &str,
    headers: &HeaderMap,
    peer_ip: IpAddr,
    request_tx: &super::WorkerSender,
) -> Option<Response<ResponseBody>> {
    let head_or_get = method == "GET" || method == "HEAD";

    match path {
        // Liveness: is this process up at all? 200 for as long as the server is
        // running, **including mid-drain** — a draining process is healthy, it
        // just does not want new traffic. An orchestrator that gets a non-200
        // here restarts the container, so it must not fail during a normal
        // shutdown.
        "/_health" if head_or_get => Some(plain(StatusCode::OK, b"ok")),

        // Readiness: should this instance be in the load balancer right now?
        // 503 while the workers are still booting, and again for the whole
        // drain, so a rolling deploy stops routing here before connections
        // start being refused.
        "/_ready" if head_or_get => {
            let (status, body) = if shutdown::is_ready() {
                (StatusCode::OK, &b"ready"[..])
            } else if shutdown::is_draining() {
                (StatusCode::SERVICE_UNAVAILABLE, &b"draining"[..])
            } else {
                (StatusCode::SERVICE_UNAVAILABLE, &b"starting"[..])
            };
            Some(plain(status, body))
        }

        // Prometheus. No CSRF check — it is meant to be scraped.
        //
        // The text tells whoever reads it the request volume, timing
        // distribution and error rate of the whole application, and it was
        // served to anybody who asked on the same public port.
        // `SOLI_METRICS_TOKEN` requires a bearer token; unset, access is
        // limited to loopback and private-range peers, where a scraper normally
        // lives — so an in-cluster Prometheus keeps working with no
        // configuration while the public internet stops seeing it. A refusal is
        // a 404, not a 403: the endpoint does not advertise that it is there.
        "/_metrics" if method == "GET" => {
            if !metrics_request_allowed(headers, peer_ip) {
                return Some(
                    Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .header("Content-Type", "text/plain; charset=utf-8")
                        .body(full(Bytes::from_static(b"Not Found")))
                        .expect("static 404 is always valid"),
                );
            }
            // Sample this tenant's live channel only on authorised scrapes.
            let (depth, capacity) = request_tx.queue_stats();
            let mut metrics = crate::metrics::Metrics::global().render_prometheus();
            process_metrics(&mut metrics);
            super::retention::render(&mut metrics);
            let start = crate::metrics::otlp::start_time_nanos() as f64 / 1e9;
            metrics.push_str(&format!(
                "# HELP soli_metrics_start_time_seconds Unix timestamp when the process started counting metrics.\n\
                 # TYPE soli_metrics_start_time_seconds gauge\nsoli_metrics_start_time_seconds {start}\n\
                 # HELP soli_http_queue_depth Occupied HTTP queue slots for this application.\n\
                 # TYPE soli_http_queue_depth gauge\nsoli_http_queue_depth {depth}\n\
                 # HELP soli_http_queue_capacity Total HTTP queue slots for this application.\n\
                 # TYPE soli_http_queue_capacity gauge\nsoli_http_queue_capacity {capacity}\n"
            ));
            Some(
                Response::builder()
                    .status(StatusCode::OK)
                    .header("Content-Type", "text/plain; charset=utf-8")
                    .body(full(Bytes::from(metrics)))
                    .expect("metrics response is always valid"),
            )
        }

        _ => None,
    }
}
