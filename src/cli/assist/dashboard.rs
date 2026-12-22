//! Read-only, session-local view of the watch loop. Requests never run code
//! or access files in the project.
use super::*;
use bytes::Bytes;
use http_body_util::Full;
use hyper::{body::Incoming, service::service_fn, Request, Response};
use std::{
    collections::VecDeque,
    convert::Infallible,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const PAGE: &str = include_str!("dashboard.html");
const HISTORY: usize = 20;
const LIMIT: usize = 500;

struct Run {
    summary: Value,
    details: Bytes,
}

#[derive(Default)]
struct State {
    running: bool,
    trends: Option<Bytes>,
    runs: VecDeque<Run>,
}

#[derive(Clone, Default)]
pub(super) struct Dashboard(Arc<Mutex<State>>, bool);

impl Dashboard {
    pub(super) fn start() -> Result<Self> {
        Self::listen(false)
    }

    pub(super) fn mutations() -> Result<Self> {
        Self::listen(true)
    }

    fn listen(mutations: bool) -> Result<Self> {
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").map_err(redact("dashboard_bind_failed"))?;
        let addr = listener
            .local_addr()
            .map_err(redact("dashboard_bind_failed"))?;
        listener
            .set_nonblocking(true)
            .map_err(redact("dashboard_bind_failed"))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(redact("dashboard_start_failed"))?;
        let socket = {
            let _guard = runtime.enter();
            tokio::net::TcpListener::from_std(listener).map_err(redact("dashboard_bind_failed"))?
        };
        let prefix = format!("/{}/", uuid::Uuid::new_v4().simple());
        let url = format!("http://{addr}{prefix}");
        let dashboard = Self(Arc::default(), mutations);
        let server = dashboard.clone();
        std::thread::Builder::new()
            .name("soli-ci-dashboard".into())
            .spawn(move || {
                runtime.block_on(async move {
                    while let Ok((stream, _)) = socket.accept().await {
                        let state = server.clone();
                        let prefix = prefix.clone();
                        tokio::spawn(async move {
                            let service = service_fn(move |req| {
                                let response = state.response(&prefix, req);
                                async move { Ok::<_, Infallible>(response) }
                            });
                            let io = hyper_util::rt::TokioIo::new(stream);
                            let connection = hyper::server::conn::http1::Builder::new()
                                .keep_alive(false)
                                .serve_connection(io, service);
                            // ignored: the browser left, or was too slow; it polls again
                            let _ = tokio::time::timeout(Duration::from_secs(5), connection).await;
                        });
                    }
                });
            })
            .map_err(redact("dashboard_start_failed"))?;
        let name = if mutations { "mutation" } else { "CI" };
        eprintln!("Soli {name} dashboard  {url}");
        Ok(dashboard)
    }

    fn response(&self, prefix: &str, req: Request<Incoming>) -> Response<Full<Bytes>> {
        let path = req.uri().path().strip_prefix(prefix);
        let mut response = Response::builder()
            .header("Cache-Control","no-store")
            .header("X-Content-Type-Options","nosniff")
            .header("Referrer-Policy","no-referrer")
            .header("Cross-Origin-Resource-Policy","same-origin")
            .header("Content-Security-Policy","default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'");
        let data = if req.method() != hyper::Method::GET {
            response = response.status(405);
            Bytes::new()
        } else if path == Some("") {
            response = response.header("Content-Type", "text/html; charset=utf-8");
            if self.1 {
                mutation::live_page().into()
            } else {
                Bytes::from_static(PAGE.as_bytes())
            }
        } else if path == Some("dashboard.js") {
            response = response.header("Content-Type", "text/javascript; charset=utf-8");
            if self.1 {
                Bytes::from_static(include_bytes!("mutation/report.js"))
            } else {
                Bytes::from_static(include_bytes!("dashboard.js"))
            }
        } else if let Some(data) = path.and_then(|path| self.data(path)) {
            response = response.header("Content-Type", "application/json");
            data
        } else {
            response = response.status(404);
            Bytes::new()
        };
        response.body(Full::new(data)).unwrap_or_default()
    }

    fn data(&self, path: &str) -> Option<Bytes> {
        let state = self.0.lock().ok()?;
        if path == "trends" {
            return state.trends.clone();
        }
        if path == "state" {
            let history: Vec<_> = state.runs.iter().map(|run| &run.summary).collect();
            return Some(
                json!({"running":state.running,"history":history,"trends":state.trends.is_some()})
                    .to_string()
                    .into(),
            );
        }
        let id = path.strip_prefix("run/")?.parse::<u64>().ok()?;
        state
            .runs
            .iter()
            .find(|r| r.summary["id"] == id)
            .map(|r| r.details.clone())
    }

    pub(super) fn begin(&self) {
        if let Ok(mut state) = self.0.lock() {
            state.running = true;
        }
    }

    pub(super) fn finish(&self, report: &Value, trends: Option<Value>) {
        if self.1 {
            self.record(report, report.to_string().into(), None);
            return;
        }
        let mut cases = Vec::new();
        let mut steps = Vec::new();
        let mut total_cases = 0;
        for step in report["steps"].as_array().into_iter().flatten() {
            let counts = &step["counts"];
            if let Some(items) = counts["cases"].as_array() {
                total_cases = items.len();
                // Surface failures before truncating a large suite.
                for status in ["failed", "skipped", "passed"] {
                    cases.extend(
                        items
                            .iter()
                            .filter(|v| v["status"] == status)
                            .take(LIMIT - cases.len()),
                    );
                }
            }
            steps.push(
                json!({"id":step["id"],"status":step["status"],"ms":step["elapsed_ms"],
                "reason":step["reason"],"tests":counts["tests"],"failed":counts["failed"],
                "pending":counts["pending"],"assertions":counts["assertions"],
                "score":step["score"],"coverage":counts["coverage"],"minimum":step["coverage_min"]}),
            );
        }
        let diagnostics = report["diagnostics"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let issues: Vec<_> = diagnostics
            .iter()
            .take(LIMIT)
            .map(|d| {
                let code = d["code"].as_str().unwrap_or("diagnostic");
                json!({"code":code,"title":sarif::description(code),"file":d["file"],
                "line":d["line"],"column":d["column"],"severity":d["severity"]})
            })
            .collect();
        let details = json!({"profile":report["profile"],"selection":report["selection"],"steps":steps,"reason":report["reason"],
            "diagnostics":issues,"diagnostic_count":diagnostics.len(),"cases":cases,"case_count":total_cases});
        self.record(report, details.to_string().into(), trends);
    }

    fn record(&self, report: &Value, details: Bytes, trends: Option<Value>) {
        if let Ok(mut state) = self.0.lock() {
            let id = state
                .runs
                .front()
                .and_then(|r| r.summary["id"].as_u64())
                .unwrap_or_default()
                + 1;
            let at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let summary =
                json!({"id":id,"at":at,"status":report["status"],"ms":report["elapsed_ms"]});
            if let Some(snapshot) = trends {
                state.trends = Some(snapshot.to_string().into());
            }
            state.runs.push_front(Run { summary, details });
            state.runs.truncate(if self.1 { 1 } else { HISTORY });
            state.running = false;
        }
    }
}
