//! Test-client half. Accumulate sanitized reports only on explicit request.
use super::{Limits, Query, Report};
use crate::interpreter::value::{HashKey, HashPairs, Value};
use crate::interpreter::value_json::{json_to_value, value_to_json};
use std::sync::{Mutex, OnceLock};

#[derive(Default, Debug, Clone, Copy)]
pub struct Options {
    pub summary: bool,
    pub json: bool,
    pub fail_overfetch: bool,
    pub fail_budget: bool,
}

static OPTIONS: OnceLock<Options> = OnceLock::new();
static REPORTS: Mutex<Vec<Report>> = Mutex::new(Vec::new());

#[cfg(not(target_arch = "wasm32"))]
pub fn start(options: Options, root: &std::path::Path) -> Result<(), String> {
    if options.summary || options.json || options.fail_overfetch || options.fail_budget {
        super::Config::load(root)?;
        OPTIONS.get_or_init(|| options);
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub fn start(_: Options, _: &std::path::Path) -> Result<(), String> {
    Ok(())
}

pub fn finish() -> Result<(), String> {
    let Some(options) = OPTIONS.get() else {
        return Ok(());
    };
    let mut reports = std::mem::take(&mut *REPORTS.lock().unwrap());
    reports.sort_by(|a, b| {
        a.endpoint
            .cmp(&b.endpoint)
            .then(a.query_count.cmp(&b.query_count))
    });
    if options.summary {
        println!("Performance   {} requests", reports.len());
        for r in &reports {
            let count = |v: Option<u64>| v.map_or_else(|| "n/a".into(), |n| n.to_string());
            println!(
                "  {}   {} queries   {} returned   {} hydrated   {} scanned   {} bytes   {:.2} ms DB   {:.2} ms request   {} overfetch   {} budget violations",
                r.endpoint, r.query_count, count(r.documents_loaded), r.documents_instantiated,
                count(r.documents_scanned), count(r.db_bytes), r.db_time_ms, r.request_time_ms,
                r.overfetch_count, r.budget_violations.len()
            );
            for warning in r.performance_warnings.iter().take(5) {
                let source = warning
                    .query_id
                    .and_then(|id| r.queries.iter().find(|q| q.id == id))
                    .and_then(|q| q.source.as_deref())
                    .unwrap_or_default();
                println!("    {} ({})  {}", warning.code, warning.confidence, source);
            }
        }
    }
    if options.json {
        #[derive(serde::Serialize)]
        struct Output {
            schema_version: u32,
            requests: Vec<Report>,
        }
        let file = std::fs::File::create("performance-report.json").map_err(|e| e.to_string())?;
        let mut writer = std::io::BufWriter::new(file);
        serde_json::to_writer_pretty(
            &mut writer,
            &Output {
                schema_version: 1,
                requests: reports,
            },
        )
        .map_err(|e| e.to_string())?;
        std::io::Write::flush(&mut writer).map_err(|e| e.to_string())?;
        println!("Wrote performance-report.json");
    }
    Ok(())
}

pub(crate) fn request_override(value: &Value) -> Result<String, String> {
    let limits: Limits = serde_json::from_value(value_to_json(value)?)
        .map_err(|e| format!("Invalid performance budget. {e}"))?;
    serde_json::to_string(&limits).map_err(|e| e.to_string())
}

pub(crate) fn receive(encoded: &str, response: &mut HashPairs) -> Result<(), String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| e.to_string())?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if let Some(options) = OPTIONS.get() {
        let report: Report = serde_json::from_value(json.clone()).map_err(|e| e.to_string())?;
        let failure = if options.fail_budget && !report.budget_violations.is_empty() {
            Some(
                report
                    .budget_violations
                    .iter()
                    .map(|v| {
                        diagnostic(
                            &report.endpoint,
                            &v.metric,
                            v.actual,
                            v.budget as f64,
                            &report.queries,
                            false,
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        } else if options.fail_overfetch && report.overfetch_count > 0 {
            let mut message = format!(
                "Overfetch detected on {} ({} queries)",
                report.endpoint, report.overfetch_count
            );
            for query in report
                .queries
                .iter()
                .filter(|q| !q.warnings.is_empty())
                .take(5)
            {
                for warning in &query.warnings {
                    message.push_str(&format!(
                        "\n  {}  {} ({})  {}",
                        query.collection,
                        warning.code,
                        warning.confidence,
                        query.source.as_deref().unwrap_or("source unavailable")
                    ));
                }
            }
            Some(message)
        } else {
            None
        };
        if options.summary || options.json {
            REPORTS.lock().unwrap().push(report);
        }
        if let Some(message) = failure {
            return Err(message);
        }
    }
    if let serde_json::Value::Object(fields) = json {
        for (key, value) in fields {
            response.insert(HashKey::String(key.into()), json_to_value(value)?);
        }
    }
    Ok(())
}

fn number(n: f64) -> String {
    if n.fract() != 0. {
        return format!("{n:.3}");
    }
    let s = format!("{n:.0}");
    let mut grouped = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    grouped
}

fn diagnostic(
    endpoint: &str,
    metric: &str,
    actual: Option<f64>,
    limit: f64,
    queries: &[Query],
    strict: bool,
) -> String {
    let mut title = metric.replace('_', " ");
    title[..1].make_ascii_uppercase();
    let mut text = format!(
        "Performance budget exceeded\n\n{endpoint}\n\n{title}: {}\nBudget: {} {}",
        actual.map_or_else(
            || "unavailable (the database or transport did not provide this metric)".to_string(),
            number
        ),
        if strict { "<" } else { "<=" },
        number(limit)
    );
    let mut ranked: Vec<_> = queries.iter().collect();
    ranked.sort_by(|a, b| b.cost(metric).total_cmp(&a.cost(metric)));
    if !ranked.is_empty() {
        text.push_str("\n\nMost expensive queries:\n");
    }
    for q in ranked.iter().take(5) {
        let cost = q.cost(metric);
        let unit = match metric {
            "documents_loaded" | "documents_instantiated" => "documents",
            "documents_scanned" => "scanned",
            "db_bytes" => "bytes",
            _ => "ms",
        };
        text.push_str(&format!(
            "\n  {} {unit}   {}   {}",
            if cost < 0. {
                "unavailable".into()
            } else {
                number(cost)
            },
            q.collection,
            q.source.as_deref().unwrap_or("source unavailable")
        ));
    }
    text
}

pub(crate) fn assert_under(args: &[Value], metric: &str) -> Result<(), String> {
    let [Value::Hash(response), limit] = args else {
        return Err("Expected an HTTP test response and a budget".into());
    };
    let limit = match limit {
        Value::Int(n) if *n >= 0 => *n as f64,
        Value::Float(n) if metric == "db_time_ms" && n.is_finite() && *n >= 0. => *n,
        _ => {
            return Err(
                "Expected a non-negative integer budget (milliseconds also accept decimals)".into(),
            )
        }
    };
    let response = response.borrow();
    let get = |key: &str| response.get(&HashKey::String(key.into()));
    let actual = match get(metric) {
        Some(Value::Int(n)) => Some(*n as f64),
        Some(Value::Float(n)) => Some(*n),
        _ => None,
    };
    if actual.is_some_and(|v| v < limit) {
        return Ok(());
    }
    let endpoint = match get("endpoint") {
        Some(Value::String(s)) => s.as_str(),
        _ => "Uninstrumented HTTP response",
    };
    let queries = get("queries")
        .and_then(|v| value_to_json(v).ok())
        .and_then(|json| serde_json::from_value::<Vec<Query>>(json).ok())
        .unwrap_or_default();
    Err(diagnostic(endpoint, metric, actual, limit, &queries, true))
}
