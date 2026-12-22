//! Per-request wall time from Soli Chrome events or OTLP/JSON. Never echo
//! raw paths, query text, span metadata, exception messages or response data.
use super::{Options, Value};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    io::Read,
};

type Interval = (u64, u64);
const LIMIT: u64 = 32 * 1024 * 1024;

#[derive(Serialize)]
struct Report {
    requests: Vec<Request>,
    unlinked_spans: usize,
}

#[derive(Default, Serialize)]
struct Request {
    trace_id: Option<String>,
    span_id: Option<String>,
    handler: Option<String>,
    method: Option<String>,
    status: Option<u16>,
    error: bool,
    elapsed_us: u64,
    covered_us: u64,
    outside_groups_us: u64,
    groups: Vec<Group>,
    action: Option<&'static str>,
}

#[derive(Serialize)]
struct Group {
    kind: &'static str,
    target: String,
    count: usize,
    covered_us: u64,
    longest_us: u64,
    longest_start_us: u64,
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn attribute<'a>(span: &'a Value, key: &str) -> Option<&'a Value> {
    span["attributes"]
        .as_array()?
        .iter()
        .find(|a| a["key"] == key)
        .map(|a| &a["value"])
}

fn attr<'a>(span: &'a Value, key: &str) -> Option<&'a str> {
    attribute(span, key)?["stringValue"].as_str()
}

fn method(raw: &str) -> Option<String> {
    matches!(
        raw,
        "GET" | "HEAD" | "POST" | "PATCH" | "PUT" | "DELETE" | "OPTIONS"
    )
    .then(|| raw.to_owned())
}

fn handler(name: &str) -> Option<String> {
    let (controller, action) = name.split_once('#')?;
    (!controller.is_empty()
        && !action.is_empty()
        && name.len() <= 160
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_:#-".contains(&c)))
    .then(|| name.to_owned())
}

fn db_target(name: &str, meta: Option<&str>) -> String {
    for raw in [name, meta.unwrap_or_default()] {
        if let Some(("sql" | "sdbql", id)) = raw.split_once(':') {
            if id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return raw.to_owned();
            }
        }
    }
    // Older traces may carry a query prefix including literals.
    match name
        .split_ascii_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        verb @ ("SELECT" | "INSERT" | "UPDATE" | "DELETE" | "WITH" | "FOR" | "RETURN"
        | "UPSERT" | "REMOVE") => verb.to_owned(),
        _ => "query".into(),
    }
}

fn union(ranges: &mut [Interval]) -> u64 {
    ranges.sort_unstable();
    let (mut total, mut until) = (0, 0);
    for &(start, end) in ranges.iter() {
        total += end.saturating_sub(until.max(start));
        until = until.max(end);
    }
    total
}

fn interval(span: &Value, chrome: bool) -> Result<Interval, String> {
    let (start, end) = if chrome {
        let start = number(&span["ts"]).ok_or("missing event timestamp")?;
        let end = start
            .checked_add(number(&span["dur"]).ok_or("missing event duration")?)
            .ok_or("event duration overflow")?;
        (start, end)
    } else {
        (
            number(&span["startTimeUnixNano"]).ok_or("missing OTLP start")?,
            number(&span["endTimeUnixNano"]).ok_or("missing OTLP end")?,
        )
    };
    if end < start {
        return Err("span end precedes start".into());
    }
    Ok((start, end))
}

fn analyze(root: &Value, children: Vec<&Value>, chrome: bool) -> Result<Request, String> {
    let (start, end) = interval(root, chrome)?;
    let scale = if chrome { 1 } else { 1000 };
    let status = attribute(root, "http.response.status_code")
        .and_then(|v| number(&v["intValue"]))
        .and_then(|s| u16::try_from(s).ok());
    let mut report = Request {
        elapsed_us: (end - start) / scale,
        status,
        method: attr(root, "http.request.method")
            .or_else(|| root["name"].as_str()?.split_ascii_whitespace().next())
            .and_then(method),
        error: status.is_some_and(|s| s >= 400) || failed(root),
        ..Default::default()
    };
    let mut groups = BTreeMap::<(&'static str, String), Vec<Interval>>::new();
    let mut all = Vec::new();
    for span in children {
        let kind = if chrome {
            span["cat"].as_str()
        } else {
            attr(span, "soli.span.kind")
        };
        let name = span["name"].as_str().unwrap_or_default();
        report.error |= failed(span);
        let key = match kind {
            Some("action") => {
                if report.handler.is_none() {
                    report.handler = handler(name);
                }
                continue;
            }
            Some("db") => (
                "db",
                db_target(
                    name,
                    attr(span, "soli.span.meta").or_else(|| span["args"]["meta"].as_str()),
                ),
            ),
            Some("http") => {
                let (verb, url) = name.split_once(' ').unwrap_or_default();
                let alias = solilang::interpreter::builtins::http_class::dependency_name(url);
                (
                    "http",
                    format!("{} {alias}", method(verb).as_deref().unwrap_or("OTHER")),
                )
            }
            Some("view" | "partial" | "component") => ("view", "render".into()),
            Some("middleware" | "before_action" | "after_action") => ("middleware", "hooks".into()),
            Some("kv") => ("kv", "store".into()),
            _ => continue,
        };
        let (from, to) = interval(span, chrome)?;
        if from > end || to < start {
            continue;
        }
        let range = (from.max(start) - start, to.min(end) - start);
        groups.entry(key).or_default().push(range);
        all.push(range);
    }
    report.covered_us = union(&mut all) / scale;
    report.outside_groups_us = report.elapsed_us - report.covered_us;
    for ((kind, target), mut ranges) in groups {
        let covered_us = union(&mut ranges) / scale;
        if let Some(&(from, to)) = ranges.iter().max_by_key(|(a, b)| b - a) {
            report.groups.push(Group {
                kind,
                target,
                count: ranges.len(),
                covered_us,
                longest_us: (to - from) / scale,
                longest_start_us: from / scale,
            });
        }
    }
    report
        .groups
        .sort_by_key(|g| std::cmp::Reverse(g.covered_us));
    report.action = report.groups.first().map(|g| match g.kind {
        "db" => "Check the leading database group in query statistics and inspect repeated reads.",
        "http" => "Compare the leading dependency with outbound latency and retry metrics.",
        "view" => "Inspect rendering spans for repeated components.",
        "kv" => "Check store latency and repeated cache lookups.",
        _ => "Check the middleware and controller hooks on this request.",
    });
    Ok(report)
}

fn failed(span: &Value) -> bool {
    number(&span["status"]["code"]) == Some(2) || span["status"]["code"] == "STATUS_CODE_ERROR"
}

fn chrome(events: &[Value]) -> Result<Report, String> {
    let mut roots = events
        .iter()
        .filter(|e| e["ph"] == "X" && e["cat"] == "request");
    let root = roots.next().ok_or("missing Soli request event")?;
    if roots.next().is_some() {
        return Err("expected one dev request per Chrome trace".into());
    }
    let children = events
        .iter()
        .filter(|s| {
            s["ph"] == "X"
                && s["cat"] != "request"
                && s["pid"] == root["pid"]
                && s["tid"] == root["tid"]
        })
        .collect();
    Ok(Report {
        requests: vec![analyze(root, children, true)?],
        unlinked_spans: 0,
    })
}

fn id(value: &Value, len: usize) -> Result<String, String> {
    let raw = value.as_str().unwrap_or_default();
    if raw.len() != len
        || !raw.bytes().all(|b| b.is_ascii_hexdigit())
        || raw.bytes().all(|b| b == b'0')
    {
        return Err("invalid OTLP trace or span identifier".into());
    }
    Ok(raw.to_ascii_lowercase())
}

fn otlp(doc: &Value, filter: Option<&str>) -> Result<Report, String> {
    let mut requests = Vec::new();
    let mut traces = BTreeMap::<String, BTreeMap<String, &Value>>::new();
    for resource in doc["resourceSpans"]
        .as_array()
        .ok_or("expected Soli traceEvents or OTLP resourceSpans")?
    {
        for scope in resource["scopeSpans"]
            .as_array()
            .ok_or("missing OTLP scopeSpans")?
        {
            for span in scope["spans"].as_array().ok_or("missing OTLP spans")? {
                let trace = id(&span["traceId"], 32)?;
                if filter.is_some_and(|f| f != trace) {
                    continue;
                }
                let key = id(&span["spanId"], 16)?;
                if traces.entry(trace).or_default().insert(key, span).is_some() {
                    return Err("duplicate OTLP span identifier within a trace".into());
                }
            }
        }
    }
    let mut unlinked_spans = 0;
    for (trace, spans) in traces {
        let mut roots = Vec::new();
        let mut edges = HashMap::<String, Vec<&String>>::new();
        for (key, span) in &spans {
            if attr(span, "soli.span.kind") == Some("request")
                || (attribute(span, "http.request.method").is_some()
                    && (span["kind"] == 2 || span["kind"] == "SPAN_KIND_SERVER"))
            {
                roots.push(key);
            } else if span["parentSpanId"].as_str().is_some_and(|s| !s.is_empty()) {
                edges
                    .entry(id(&span["parentSpanId"], 16)?)
                    .or_default()
                    .push(key);
            }
        }
        // Each child has one parent. Cutting the incoming edges of server
        // roots prevents a downstream request from inflating its caller.
        let mut linked = 0;
        for key in roots {
            let mut work = vec![key];
            let mut children = Vec::new();
            while let Some(node) = work.pop() {
                linked += 1;
                if node != key {
                    children.push(spans[node]);
                }
                if let Some(mut nested) = edges.remove(node) {
                    work.append(&mut nested);
                }
            }
            let mut request = analyze(spans[key], children, false)?;
            request.trace_id = Some(trace.clone());
            request.span_id = Some(key.clone());
            requests.push(request);
        }
        unlinked_spans += spans.len() - linked;
    }
    if requests.is_empty() {
        return Err("no matching HTTP request in OTLP trace".into());
    }
    requests.sort_by(|a, b| {
        b.elapsed_us
            .cmp(&a.elapsed_us)
            .then(a.trace_id.cmp(&b.trace_id))
            .then(a.span_id.cmp(&b.span_id))
    });
    Ok(Report {
        requests,
        unlinked_spans,
    })
}

fn read(reader: impl Read) -> Result<Value, String> {
    let mut bytes = Vec::new();
    reader
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read trace")?;
    if bytes.len() as u64 > LIMIT {
        return Err("trace exceeds 32 MiB".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| {
        format!(
            "invalid trace JSON at line {}, column {}",
            e.line(),
            e.column()
        )
    })
}

fn load(options: &Options, source: &str) -> Result<Report, String> {
    if source == "dev" {
        let (client, row) = super::select_dev(options)?;
        let key = row["id"].as_str().ok_or("missing dev request id")?;
        let data = super::get(
            &client,
            &format!("/__solidev/trace/{}", urlencoding::encode(key)),
        )?;
        let mut report = chrome(
            data["traceEvents"]
                .as_array()
                .ok_or("missing trace events")?,
        )?;
        let req = &mut report.requests[0];
        req.status = number(&row["status"]).and_then(|v| u16::try_from(v).ok());
        req.error |= req.status.is_some_and(|s| s >= 400);
        if req.handler.is_none() {
            req.handler = row["route"].as_str().and_then(handler);
        }
        return Ok(report);
    }
    let doc = if source == "-" {
        read(std::io::stdin().lock())?
    } else {
        read(std::fs::File::open(source).map_err(|e| format!("cannot open trace: {e}"))?)?
    };
    if let Some(events) = doc["traceEvents"].as_array() {
        if options.trace_id.is_some() {
            return Err("--trace-id requires OTLP JSON".into());
        }
        chrome(events)
    } else {
        otlp(&doc, options.trace_id.as_deref())
    }
}

pub(super) fn run(options: &Options, source: &str) -> Result<bool, String> {
    let report = load(options, source)?;
    if options.json {
        println!(
            "{}",
            serde_json::to_string(&report).map_err(|e| e.to_string())?
        );
    } else {
        for r in &report.requests {
            println!(
                "{} {}  {}  {:.3}ms  trace {}",
                r.method.as_deref().unwrap_or("?"),
                r.handler.as_deref().unwrap_or("unknown handler"),
                r.status
                    .map_or_else(|| "status unknown".into(), |s| format!("HTTP {s}")),
                r.elapsed_us as f64 / 1000.,
                r.trace_id.as_deref().unwrap_or("dev")
            );
            println!(
                "  Covered {}us, outside measured groups {}us",
                r.covered_us, r.outside_groups_us
            );
            for g in r.groups.iter().take(10) {
                println!(
                    "  {} {}  n={}  covered={}us  longest={}us at +{}us",
                    g.kind, g.target, g.count, g.covered_us, g.longest_us, g.longest_start_us
                );
            }
            if r.groups.len() > 10 {
                println!(
                    "  {} more groups available with --json",
                    r.groups.len() - 10
                );
            }
            if r.error {
                println!("  Error recorded in this request.");
            }
            if let Some(action) = r.action {
                println!("  {action}");
            }
        }
        if report.unlinked_spans > 0 {
            println!(
                "Skipped {} spans outside request trees.",
                report.unlinked_spans
            );
        }
    }
    Ok(options.ci && report.requests.iter().any(|r| r.error))
}
