//! Development workbench. The peer and Host checks live in dev_routes.
//! The browser can select a page, never a command, argument or filesystem path.
#[cfg(not(target_arch = "wasm32"))]
#[path = "dev_database.rs"]
mod database;

use super::operator_shell::{self, Extras, Section};
use super::{full, Bytes, ResponseBody};
use hyper::{body::Incoming, Request, Response, StatusCode};
use serde_json::{json, Value};

#[derive(PartialEq, Eq)]
pub(crate) struct Screen {
    pub path: &'static str,
    pub label: &'static str,
    intro: &'static str,
}

const fn page(path: &'static str, label: &'static str, intro: &'static str) -> Screen {
    Screen { path, label, intro }
}

pub(super) static SCREENS: &[Screen] = &[
    page(
        "/__soli/overview",
        "Project health",
        "Source inventory, analysis gaps and the latest recorded checks.",
    ),
    page(
        "/__soli/debugger",
        "Debugger",
        "Stop a development request, inspect its stack and step through Soli code.",
    ),
    page(
        "/__soli/requests",
        "Request inspector",
        "Inspect request timings and compare a replay with the original.",
    ),
    page(
        "/__soli/logs",
        "Live logs",
        "HTTP events from this application, refreshed every two seconds.",
    ),
    page(
        "/__soli/playground",
        "API playground",
        "Send a request to a documented operation on this application.",
    ),
    page(
        "/__soli/database",
        "Database studio",
        "Browse explicitly enabled document collections on the default connection.",
    ),
    page(
        "/__soli/runner",
        "Test runner",
        "Run project checks or mutation tests in an isolated test workspace.",
    ),
    page(
        "/__soli/graph",
        "Dependencies",
        "Follow a route to its handler or trace a symbol back to its callers.",
    ),
    page(
        "/__soli/impact",
        "Git impact",
        "Compare the working tree with HEAD, including removed dependencies.",
    ),
    page(
        "/__soli/ci",
        "CI",
        "Preview the checks and review recorded runs without executing tests.",
    ),
    page(
        "/__soli/mutations",
        "Mutations",
        "Review surviving mutations and the assertions that could catch them.",
    ),
    page(
        "/__soli/performance",
        "Performance",
        "Process and request metrics sampled every three seconds while visible.",
    ),
    page(
        "/__soli/zeus",
        "Zeus",
        "Functions worth compiling, first those that the last requests spent their time in.",
    ),
    page(
        "/__soli/memory",
        "Memory",
        "Inspect retained instances, cycle paths and allocation sites.",
    ),
    page(
        "/__soli/security",
        "Security",
        "Static declarations only. Review runtime authorization separately.",
    ),
    page(
        "/__soli/api",
        "API explorer",
        "Browse documented operations, parameters and response schemas.",
    ),
    page(
        "/__soli/migrations",
        "Migrations",
        "Compare migration files with the configured database history.",
    ),
];

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn screen(path: &str) -> Option<&'static Screen> {
    path.starts_with("/__soli/")
        .then(|| SCREENS.iter().find(|s| s.path == path))
        .flatten()
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) async fn handle(
    screen: &'static Screen,
    method: &str,
    req: Request<Incoming>,
) -> Response<ResponseBody> {
    let response = Response::builder()
        .header("Cache-Control", "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .header("Cross-Origin-Resource-Policy", "same-origin")
        .header("X-Frame-Options", "DENY");
    let action = matches!(screen.path, "/__soli/database" | "/__soli/runner");
    if method != "GET" && !(action && method == "POST") {
        return response
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header("Allow", if action { "GET, POST" } else { "GET" })
            .body(full(Bytes::new()))
            .unwrap();
    }
    // `data`, and for some screens more: `data&file=app/models/post.sl`.
    let data = req.uri().query().and_then(|q| q.strip_prefix("data"));
    let data = data.filter(|more| more.is_empty() || more.starts_with('&'));
    if method == "POST" || data.is_some() {
        // Require an explicit same-origin fetch before starting any analysis.
        if !req
            .headers()
            .get("x-soli-console")
            .is_some_and(|v| v == "1")
            || req
                .headers()
                .get("sec-fetch-site")
                .is_some_and(|v| v != "same-origin")
        {
            return response
                .status(StatusCode::FORBIDDEN)
                .body(full(Bytes::new()))
                .unwrap();
        }
        if method == "POST" {
            use http_body_util::{BodyExt, Limited};
            let json_response = response.header("Content-Type", "application/json");
            if !req
                .headers()
                .get("content-type")
                .is_some_and(|v| v == "application/json")
            {
                return json_response
                    .status(StatusCode::UNSUPPORTED_MEDIA_TYPE)
                    .body(full(Bytes::new()))
                    .unwrap();
            }
            let Ok(body) = Limited::new(req.into_body(), 65536).collect().await else {
                return json_response
                    .status(StatusCode::PAYLOAD_TOO_LARGE)
                    .body(full(Bytes::new()))
                    .unwrap();
            };
            let bytes = body.to_bytes();
            let result = if screen.path == "/__soli/database" {
                database::execute(&bytes).await
            } else {
                run_checks(&bytes).await
            };
            let (status, data) = match result {
                Ok(data) => (StatusCode::OK, data),
                Err(message) => (StatusCode::BAD_REQUEST, json!({"error":message})),
            };
            return json_response
                .status(status)
                .body(full(Bytes::from(data.to_string())))
                .unwrap();
        }
        let data = snapshot(screen.path, data.unwrap_or_default()).await;
        return response
            .header("Content-Type", "application/json")
            .body(full(Bytes::from(data.to_string())))
            .unwrap();
    }
    let debugger = if screen.path == "/__soli/debugger" {
        concat!(
            "<style>",
            include_str!("dev_debugger.css"),
            "</style><script>",
            include_str!("dev_debugger.js"),
            "</script>"
        )
    } else {
        ""
    };
    let body = format!(
        r#"<div id="workbench" aria-busy="true">Loading project data…</div>{debugger}<script>{}</script>"#,
        include_str!("dev_console.js")
    );
    let aside = format!(
        "<button id=\"refresh\" class=\"ghost\">{}<span>Refresh</span></button>",
        operator_shell::icon("refresh")
    );
    let html = operator_shell::render(
        Section::Developer(screen),
        screen.label,
        screen.intro,
        &body,
        &Extras {
            head: concat!("<style>", include_str!("dev_console.css"), "</style>"),
            aside: &aside,
        },
        true,
    );
    response
        .header("Content-Type", "text/html; charset=utf-8")
        .body(full(Bytes::from(html)))
        .unwrap()
}

#[cfg(not(target_arch = "wasm32"))]
async fn snapshot(path: &str, query: &str) -> Value {
    match path {
        "/__soli/overview" => {
            let app = inspect(&["inspect", "app"]).await;
            let history = inspect(&["ci", "--history"]).await;
            json!({"summary":app["summary"],"status":app["status"],"error":app["error"],
                "parse_failures":app["parse_failures"],"skipped_links":app["skipped_links"],
                "unresolved_calls":app["unresolved_calls"],"history":history})
        }
        "/__soli/debugger" => json!({"enabled":crate::dap::inspector_address().is_some()}),
        "/__soli/database" => database::settings(),
        "/__soli/requests" | "/__soli/logs" => super::dev_store::events(),
        "/__soli/runner" => inspect(&["ci", "--history"]).await,
        "/__soli/graph" => inspect(&["inspect", "app"]).await,
        "/__soli/impact" => inspect(&["impact", "--changed"]).await,
        "/__soli/ci" => {
            let plan = inspect(&["ci", "--plan"]).await;
            let history = inspect(&["ci", "--history"]).await;
            json!({"plan":plan,"history":history})
        }
        "/__soli/mutations" => {
            let history = inspect(&["test", "--mutation", "--history"]).await;
            let report = report("soli-mutations.json").await;
            json!({"history":history,"report":report})
        }
        "/__soli/zeus" => zeus(query).await,
        "/__soli/memory" => report("soli-retained.json").await,
        "/__soli/security" => inspect(&["inspect", "security"]).await,
        "/__soli/migrations" => inspect(&["db:migrate", "verify"]).await,
        // OpenAPI uses the worker-owned route registry via /openapi.json.
        // Performance reads /_metrics directly, preserving its bearer-token gate.
        _ => Value::Null,
    }
}

/// What `soli zeus suggest` finds, with the time of the last requests. With
/// `file`, what concerns this file only.
#[cfg(not(target_arch = "wasm32"))]
async fn zeus(query: &str) -> Value {
    let query = crate::interpreter::builtins::server::parse_query_string(query);
    let found = inspect(&["zeus", "suggest", "--all"]).await;
    let Ok(mut report) = serde_json::from_value::<crate::zeus_advice::Report>(found.clone()) else {
        return found;
    };
    let (requests, times) = super::dev_store::times();
    if requests > 0 {
        report.add_times(&times);
    }
    if let Some(file) = query.get("file") {
        // Whoever asks about a file wants to know what holds each function.
        report.only(file);
        report
            .stays
            .retain(|stay| stay.time.is_some() || stay.why != "has no loop");
    } else {
        // A function that no request ran has nothing to say here.
        report.stays.retain(|stay| stay.time.is_some());
        report.stays.truncate(10);
    }
    json!({"report":report,"requests":requests})
}

#[cfg(not(target_arch = "wasm32"))]
const LIMIT: u64 = 8 * 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
async fn report(name: &str) -> Value {
    use tokio::io::AsyncReadExt;
    let path = super::dev_tests::app_root().join(name);
    let Ok(meta) = tokio::fs::symlink_metadata(&path).await else {
        return Value::Null;
    };
    let invalid =
        || json!({"error":format!("Expected a regular JSON file up to 8 MiB at {name}.")});
    if !meta.is_file() || meta.len() > LIMIT {
        return invalid();
    }
    let Ok(file) = tokio::fs::File::open(path).await else {
        return invalid();
    };
    let mut bytes = vec![];
    if file.take(LIMIT + 1).read_to_end(&mut bytes).await.is_err() || bytes.len() as u64 > LIMIT {
        return invalid();
    }
    serde_json::from_slice(&bytes).unwrap_or_else(|_| invalid())
}

#[cfg(not(target_arch = "wasm32"))]
async fn inspect(args: &[&str]) -> Value {
    command(args, false).await
}

#[cfg(not(target_arch = "wasm32"))]
async fn run_checks(bytes: &[u8]) -> Result<Value, &'static str> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Run {
        job: String,
    }
    let run: Run = serde_json::from_slice(bytes).map_err(|_| "Invalid run")?;
    let args: &[&str] = match run.job.as_str() {
        "ci" => &["ci", "--record"],
        "mutations" => &["test", "--mutation", "--suggest", "--record"],
        _ => return Err("Unknown test job"),
    };
    static RUNNER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let _permit = RUNNER
        .try_acquire()
        .map_err(|_| "Another console job is running.")?;
    Ok(command(args, true).await)
}

#[cfg(not(target_arch = "wasm32"))]
async fn command(args: &[&str], tests: bool) -> Value {
    use std::{process::Stdio, time::Duration};
    use tokio::{io::AsyncReadExt, process::Command, sync::Semaphore, time::timeout};
    static SLOTS: Semaphore = Semaphore::const_new(3);
    let Ok(_permit) = SLOTS.try_acquire() else {
        return json!({"error":"Analysis busy. Refresh to retry."});
    };
    let run = async {
        let root = super::dev_tests::app_root();
        let mut cmd = Command::new(std::env::current_exe()?);
        if tests {
            cmd.env_remove("SOLI_PROTECT_ENV").env_remove("APP_ENV");
            for key in super::dev_tests::dotenv_keys(&root) {
                cmd.env_remove(key);
            }
        }
        let mut child = cmd
            .current_dir(root)
            .env("SOLI_NO_PIN", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args(args)
            .arg("--json")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut bytes = vec![];
        child
            .stdout
            .take()
            .unwrap()
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() as u64 > LIMIT {
            return Ok::<_, std::io::Error>(
                json!({"error":"Report exceeds 8 MiB. Run the command locally."}),
            );
        }
        // Findings and incomplete inventories also produce JSON on nonzero exit.
        child.wait().await?;
        Ok(serde_json::from_slice(&bytes).unwrap_or_else(
            |_| json!({"error":"No valid report. Run the command locally for details."}),
        ))
    };
    let seconds = if tests { 300 } else { 15 };
    match timeout(Duration::from_secs(seconds), run).await {
        Ok(Ok(value)) => value,
        Ok(Err(_)) => json!({"error":"Could not start Soli analysis."}),
        // ignored: the elapsed timer holds nothing more
        Err(_) => json!({"error":format!("Analysis timed out after {seconds} seconds.")}),
    }
}
