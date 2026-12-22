//! Production triage from a bounded Soli scrape or a pair of scrapes.
mod regression;
use super::{
    metrics::{self, Snapshot},
    Options,
};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct Report {
    scope: &'static str,
    slow_ms: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    release: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    captured_unix_ms: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    comparison: Option<regression::Comparison>,
    #[serde(skip_serializing_if = "Option::is_none")]
    process: Option<metrics::Process>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retention: Option<Retention>,
    requests: Option<u64>,
    queue_depth: Option<u64>,
    queue_capacity: Option<u64>,
    timings: Vec<Timing>,
    findings: Vec<Finding>,
}

#[derive(Serialize, Copy, Clone)]
struct Retention {
    requests: u64,
    created: u64,
    retained: u64,
    cycles: u64,
    skipped: u64,
    rechecked: u64,
    survived: u64,
}

#[derive(Serialize, Deserialize)]
struct Timing {
    phase: String,
    target: String,
    method: String,
    outcome: String,
    count: u64,
    mean_ms: f64,
    p95_lower_ms: Option<f64>,
    p95_upper_ms: Option<f64>,
}

#[derive(Serialize)]
struct Finding {
    severity: &'static str,
    code: &'static str,
    evidence: String,
    action: &'static str,
}

impl Timing {
    // A concrete failure already includes the timing evidence. Do not
    // displace other findings with a second generic latency warning.
    fn finding(&self, slow_ms: u32) -> Option<Finding> {
        let slow = self.mean_ms >= slow_ms as f64
            || self.p95_lower_ms.is_some_and(|v| v >= slow_ms as f64);
        let (severity, code, action) = match (self.phase.as_str(), self.outcome.as_str()) {
            ("route", "5xx") => (
                "error", "route_error",
                "Inspect this handler's error logs and traces for the same interval.",
            ),
            ("call", "circuit_open") => (
                "error", "circuit_open",
                "Check the dependency and the circuit cooldown before allowing more traffic.",
            ),
            ("call", "deadline") => (
                "error", "deadline",
                "Compare attempt duration with the call budget, retry delays and response body time.",
            ),
            ("call", "429") => (
                "error", "rate_limit",
                "Reduce concurrency and honor Retry-After for this dependency.",
            ),
            ("call", "5xx" | "error" | "invalid_url" | "cancelled") => (
                "error", "dependency_error",
                "Check the final response, URL configuration and dependency logs.",
            ),
            ("attempt", "429" | "5xx" | "error" | "connect_error" | "timeout" | "cancelled") => (
                "warning", "attempt_failure",
                "Compare with final call outcomes. A retry may have recovered.",
            ),
            _ if slow => {
                let action = match self.phase.as_str() {
                    "queue" => "Check for blocked workers and bursts of concurrent traffic.",
                    "database" => "Check query counts, indexes and repeated reads in the DB panel.",
                    "view" => "Inspect rendering spans and repeated partials.",
                    "middleware" => "Time individual middleware stages and external lookups.",
                    "attempt" => "Check connection setup and time to response headers at the dependency.",
                    "call" => "Compare attempt timings, backoff and body download time.",
                    _ => "Inspect this handler's trace for database, view and HTTP spans.",
                };
                ("warning", "slow", action)
            }
            _ => return None,
        };
        Some(Finding {
            severity,
            code,
            evidence: self.describe(),
            action,
        })
    }

    fn describe(&self) -> String {
        let label = if self.target.is_empty() {
            self.phase.to_string()
        } else {
            format!(
                "{} {} {} {}",
                self.phase, self.method, self.target, self.outcome
            )
        };
        let mut line = format!("{label}  n={} mean={:.2}ms", self.count, self.mean_ms);
        if let Some(lower) = self.p95_lower_ms {
            line.push_str(&match self.p95_upper_ms {
                Some(upper) => format!(" p95=({lower},{upper}]ms"),
                None => format!(" p95>{lower}ms"),
            });
        }
        line
    }
}

impl Report {
    fn add(
        &mut self,
        severity: &'static str,
        code: &'static str,
        evidence: String,
        action: &'static str,
    ) {
        self.findings.push(Finding {
            severity,
            code,
            evidence,
            action,
        });
    }

    fn analyze(snapshot: Snapshot, scope: &'static str, slow_ms: u32) -> Self {
        let counter = |name| snapshot.counters.get(name).copied();
        let mut report = Self {
            scope,
            slow_ms,
            release: None,
            window: None,
            captured_unix_ms: None,
            comparison: None,
            process: snapshot.process.available().then_some(snapshot.process),
            retention: counter("soli_http_retention_requests_total").map(|requests| Retention {
                requests,
                created: snapshot.counters["soli_http_retention_created_total"],
                retained: snapshot.counters["soli_http_retention_retained_total"],
                cycles: snapshot.counters["soli_http_retention_cycles_total"],
                skipped: snapshot.counters["soli_http_retention_skipped_total"],
                rechecked: snapshot.counters["soli_http_retention_rechecked_total"],
                survived: snapshot.counters["soli_http_retention_survived_total"],
            }),
            requests: counter("soli_http_requests_total"),
            queue_depth: counter("soli_http_queue_depth"),
            queue_capacity: counter("soli_http_queue_capacity"),
            timings: Vec::new(),
            findings: Vec::new(),
        };
        for (metric, severity, code, action) in [
            (
                "soli_handler_panics_total",
                "error",
                "handler_panic",
                "Inspect the server panic log and match the failing handler.",
            ),
            (
                "soli_http_worker_timeouts_total",
                "error",
                "worker_timeout",
                "Inspect stalled handlers and outbound deadlines before retrying writes.",
            ),
            (
                "soli_http_queue_rejections_total",
                "error",
                "queue_rejection",
                "Check worker availability and queue wait before changing the queue timeout.",
            ),
            (
                "soli_metrics_dropped_total",
                "warning",
                "metrics_dropped",
                "Check tag cardinality and DogStatsD delivery. Samples may be missing.",
            ),
        ] {
            if let Some(n) = counter(metric).filter(|n| *n > 0) {
                report.add(severity, code, format!("{metric}={n}"), action);
            }
        }
        if let (Some(depth), Some(capacity)) = (report.queue_depth, report.queue_capacity) {
            if capacity > 0 && depth as f64 / capacity as f64 >= 0.8 {
                report.add(
                    "warning",
                    "queue_pressure",
                    format!("{depth}/{capacity} slots occupied at last scrape"),
                    "Check whether queue wait or rejections persist across another interval.",
                );
            }
        }
        for (key, h) in snapshot.histograms {
            if h.count() == 0 {
                continue;
            }
            let bounds = h.p95();
            let timing = Timing {
                phase: key.phase.to_owned(),
                target: key.target,
                method: key.method,
                outcome: key.outcome,
                count: h.count(),
                mean_ms: h.mean_ms(),
                p95_lower_ms: bounds.map(|b| b.0),
                p95_upper_ms: bounds.and_then(|b| b.1),
            };
            report.timings.push(timing);
        }
        if report.timings.is_empty() {
            report.add(
                "info",
                "no_timings",
                "No duration samples".into(),
                "Enable SOLI_METRICS=1 and sample while the service handles application traffic.",
            );
        }
        report
            .timings
            .sort_by(|a, b| b.mean_ms.total_cmp(&a.mean_ms));
        report
            .findings
            .extend(report.timings.iter().filter_map(|t| t.finding(slow_ms)));
        report
    }

    fn emit(
        mut self,
        options: &Options,
        baseline: Option<&regression::Baseline>,
        window: Option<u64>,
    ) -> Result<bool, String> {
        if let Some(r) = self.retention {
            if r.cycles > 0 {
                let severity = if options.max_cycles.is_some_and(|max| r.cycles > max) {
                    "error"
                } else {
                    "warning"
                };
                self.add(
                    severity,
                    "retention_cycles",
                    format!(
                        "{} cyclic instances across {} requests",
                        r.cycles, r.requests
                    ),
                    "Check the first cycle in server logs and reproduce with --profile=retained.",
                );
            }
            if r.skipped > 0 {
                self.add(
                    if options.max_cycles.is_some() {
                        "error"
                    } else {
                        "warning"
                    },
                    "retention_incomplete",
                    format!("{} skipped instance checks", r.skipped),
                    "Reduce the workload per request and sample again.",
                );
            }
        }
        if options.max_cycles.is_some() && self.retention.is_none_or(|r| r.requests == 0) {
            self.add("error","retention_unavailable","No completed HTTP retention checks".into(),
                "Start the server with SOLI_HTTP_RETENTION=1 and send application requests during the window.");
        }
        let process = self.process.as_ref();
        for (limit, measured, unit, code, action) in [
            (
                options.max_cpu_pct,
                process.and_then(|p| p.cpu_pct),
                "% CPU",
                "cpu_limit",
                "Check worker concurrency and CPU-heavy tasks across the process.",
            ),
            (
                options.max_rss_mib,
                process
                    .and_then(|p| p.rss_bytes)
                    .map(|v| v as f64 / 1048576.),
                "MiB RSS",
                "rss_limit",
                "Compare memory across windows under similar traffic and check cache sizes.",
            ),
        ] {
            if let Some(max) = limit {
                match measured {
                    None => self.add(
                        "error",
                        "process_metric_unavailable",
                        format!("Cannot check limit of {max} {unit}"),
                        "Check platform support and collect fresh metrics with the current server.",
                    ),
                    Some(value) if value > f64::from(max) => self.add(
                        "error",
                        code,
                        format!("{value:.2} {unit} exceeds {max} {unit}"),
                        action,
                    ),
                    _ => {}
                }
            }
        }
        self.release = options.release.clone();
        self.window = window;
        if window.is_some() {
            self.captured_unix_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis());
        }
        if let Some(baseline) = baseline {
            self.comparison = Some(baseline.compare(&mut self, options));
        }
        self.findings.sort_by_key(|f| match f.severity {
            "error" => 0,
            "warning" => 1,
            _ => 2,
        });
        if options.json {
            println!(
                "{}",
                serde_json::to_string(&self).map_err(|e| e.to_string())?
            );
        } else {
            self.print();
        }
        Ok(options.ci && self.findings.iter().any(|f| f.severity == "error"))
    }

    fn print(&self) {
        println!(
            "Soli HTTP diagnostics ({})  slow threshold {}ms",
            self.scope, self.slow_ms
        );
        if let Some(window) = self.window {
            println!("Window {window}");
        }
        if let Some(release) = &self.release {
            println!("Release  {release}");
        }
        if let Some(c) = &self.comparison {
            println!(
                "Baseline  {}  compared={} new={} missing={} insufficient={} regressions={}",
                c.baseline_release.as_deref().unwrap_or("unlabelled"),
                c.compared,
                c.new_series,
                c.missing_series,
                c.insufficient_samples,
                c.regressions.len()
            );
        }
        if let Some(process) = &self.process {
            if let Some(cpu) = process.cpu_seconds {
                let rate = process
                    .cpu_pct
                    .map(|v| format!("  {v:.2}%"))
                    .unwrap_or_default();
                println!("Process CPU  {cpu:.4}s{rate}");
            }
            if let Some(bytes) = process.rss_bytes {
                let delta = process
                    .rss_delta_bytes
                    .map(|d| format!("  change {:+.2} MiB", d as f64 / 1048576.))
                    .unwrap_or_default();
                println!("Process RSS  {:.2} MiB{delta}", bytes as f64 / 1048576.);
            }
        }
        if let Some(r) = self.retention {
            println!(
                "HTTP retention  requests={} created={} retained={} cycles={} skipped={}",
                r.requests, r.created, r.retained, r.cycles, r.skipped
            );
            println!(
                "Still alive after next worker completion  {}/{}",
                r.survived, r.rechecked
            );
        }
        if let Some(n) = self.requests {
            println!("Requests including probes  {n}");
        }
        if let (Some(d), Some(c)) = (self.queue_depth, self.queue_capacity) {
            println!("Queue at last scrape  {d}/{c}");
        }
        if !self.timings.is_empty() {
            println!("\nHighest mean durations");
            for timing in self.timings.iter().take(5) {
                println!("  {}", timing.describe());
            }
        }
        if self.findings.is_empty() {
            println!("\nNo configured threshold or error signal detected.");
        }
        for f in self.findings.iter().take(20) {
            println!(
                "\n[{}] {}  {}\n  {}",
                f.severity, f.code, f.evidence, f.action
            );
        }
        if self.findings.len() > 20 {
            println!(
                "{} more findings available with --json",
                self.findings.len() - 20
            );
        }
    }
}

pub(super) fn run(options: &Options) -> Result<bool, String> {
    let scope = if options.live.is_some() || options.compare.is_some() {
        "interval"
    } else {
        "cumulative"
    };
    let baseline = options
        .baseline
        .as_deref()
        .map(|file| regression::Baseline::load(file, scope))
        .transpose()?;
    let emit = |snapshot, window| {
        Report::analyze(snapshot, scope, options.slow_ms.unwrap_or(250)).emit(
            options,
            baseline.as_ref(),
            window,
        )
    };
    if let Some(port) = options.live {
        let mut before = metrics::live(port)?;
        let limit =
            options
                .windows
                .map(u64::from)
                .unwrap_or(if options.watch { u64::MAX } else { 1 });
        let mut failed = false;
        for window in 1..=limit {
            std::thread::sleep(std::time::Duration::from_secs(options.seconds.unwrap_or(5)));
            let after = metrics::live(port)?;
            // Keep the raw end reading for the next window, never its delta.
            let mut delta = after.clone();
            delta.since(before)?;
            before = after;
            failed |= emit(delta, Some(window))?;
            if failed && options.windows.is_none() {
                break;
            }
        }
        return Ok(failed);
    }
    let mut after = metrics::file(options.metrics.as_deref().ok_or("missing metrics input")?)?;
    if let Some(path) = &options.compare {
        after.since(metrics::file(path)?)?;
    }
    emit(after, None)
}
