//! The request's own frozen report is used again when inspecting an XHR.
use super::dev_bar::html_escape;
use crate::performance::Report;
use std::fmt::Write;

fn count(value: Option<u64>) -> String {
    value.map_or_else(|| "—".into(), |v| v.to_string())
}

fn source_link(source: Option<&str>) -> String {
    let Some(source) = source else {
        return "—".into();
    };
    let label = html_escape(source);
    let Some((file, line)) = source
        .split_whitespace()
        .next()
        .and_then(|s| s.rsplit_once(':'))
    else {
        return label;
    };
    if !file.starts_with("app/") || file.contains("..") || !line.bytes().all(|b| b.is_ascii_digit())
    {
        return label;
    }
    let Some(root) = crate::interpreter::builtins::file::jail_root() else {
        return label;
    };
    let path = root.join(file);
    let path = path
        .to_string_lossy()
        .split('/')
        .map(|part| urlencoding::encode(part))
        .collect::<Vec<_>>()
        .join("/");
    format!(r##"<a style="color:#8be9fd" href="vscode://file{path}:{line}">{label}</a>"##)
}

pub(super) fn render(r: &Report) -> String {
    let mut html = String::from(
        r##"<section id="__solidev_performance" class="__solidev_panel" style="display:none;border-top:1px solid #30363d;background:#08090b;max-height:46vh;overflow:auto;padding:12px;color:#c9d1d9"><div style="display:flex;flex-wrap:wrap;gap:12px 24px;font-variant-numeric:tabular-nums">"##,
    );
    for (key, label, value) in [
        (
            "request_time_ms",
            "Request",
            format!("{:.2} ms", r.request_time_ms),
        ),
        ("db_time_ms", "Database", format!("{:.2} ms", r.db_time_ms)),
        ("query_count", "Queries", r.query_count.to_string()),
        ("documents_loaded", "Returned", count(r.documents_loaded)),
        (
            "documents_instantiated",
            "Hydrated",
            r.documents_instantiated.to_string(),
        ),
        ("documents_scanned", "Scanned", count(r.documents_scanned)),
        (
            "db_bytes",
            "Transferred",
            r.db_bytes.map_or_else(|| "—".into(), |n| format!("{n} B")),
        ),
        ("n1", "N+1", r.n_plus_one_count.to_string()),
        ("overfetch", "Overfetching", r.overfetch_count.to_string()),
    ] {
        let color = if r.budget_violations.iter().any(|b| b.metric == key) {
            "#ff6b6b"
        } else if (key == "request_time_ms" && r.slow_request)
            || (key == "n1" && r.n_plus_one_count > 0)
            || (key == "overfetch" && r.overfetch_count > 0)
        {
            "#ffb86c"
        } else if value == "—" {
            "#8b949e"
        } else {
            "#b8e986"
        };
        write!(
            html,
            r#"<span>{label} <strong style="color:{color}">{value}</strong></span>"#
        )
        .expect("write to string");
    }
    html.push_str("</div>");
    for b in &r.budget_violations {
        write!(
            html,
            r##"<div style="color:#ff6b6b;margin-top:8px">{} · budget {} · {}</div>"##,
            html_escape(&b.metric),
            b.budget,
            b.actual
                .map_or_else(|| "unavailable".into(), |n| format!("{n:.2}"))
        )
        .expect("write to string");
    }
    if r.truncated {
        html.push_str("<p>Query details truncated. Totals include all queries.</p>");
    }
    if !r.queries.is_empty() {
        html.push_str(r#"<table style="color:inherit;font:inherit;width:100%;margin-top:10px;text-align:left;border-spacing:10px 6px"><thead><tr><th>#</th><th>Collection</th><th>Duration</th><th>Scanned</th><th>Returned</th><th>Bytes</th><th>Source</th><th>Findings</th><th>Plan</th></tr></thead><tbody>"#);
        for q in &r.queries {
            let findings = q
                .warnings
                .iter()
                .map(|w| format!("{} ({})", html_escape(&w.code), html_escape(&w.confidence)))
                .collect::<Vec<_>>()
                .join("<br>");
            let plan = if q.metrics.plan.is_empty() {
                "—".to_string()
            } else {
                html_escape(&q.metrics.plan.join(" → "))
            };
            let color = if findings.is_empty() {
                "#c9d1d9"
            } else {
                "#ffb86c"
            };
            write!(html,r#"<tr style="color:{color}"><td>{}</td><td>{}</td><td>{:.2} ms</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{findings}</td><td>{plan}</td></tr>"#,q.id,html_escape(&q.collection),q.duration_ms,count(q.metrics.documents_scanned),count(q.metrics.documents_returned),count(q.metrics.db_bytes),source_link(q.source.as_deref())).expect("write to string");
        }
        html.push_str(
            "</tbody></table><small>— unavailable · Times include transport and decoding.</small>",
        );
    }
    html.push_str("</section>");
    html
}
