//! Inspect a recorded dev request or diagnose production metrics without replaying traffic.
mod diagnosis;
mod metrics;
mod profile;
mod trace;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use solilang::dev_agent::{discovery, http::DevClient};
use std::time::Duration;

#[derive(Default)]
pub struct Options {
    pub route: Option<String>,
    pub compare: Option<String>,
    pub ci: bool,
    pub json: bool,
    profile: Option<String>,
    regression_bytes: Option<u32>,
    trace: Option<String>,
    trace_id: Option<String>,
    metrics: Option<String>,
    live: Option<u16>,
    seconds: Option<u64>,
    slow_ms: Option<u32>,
    max_cycles: Option<u64>,
    max_cpu_pct: Option<u32>,
    max_rss_mib: Option<u32>,
    watch: bool,
    windows: Option<u32>,
    release: Option<String>,
    baseline: Option<String>,
    min_samples: Option<u32>,
    regression_pct: Option<u32>,
    regression_ms: Option<u32>,
}

fn valid_release(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-/".contains(&b))
}

pub(super) fn parse(args: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .filter(|s| {
                    !s.is_empty()
                        && (!s.starts_with('-')
                            || (matches!(flag.as_str(), "--metrics" | "--trace" | "--profile")
                                && *s == "-"))
                })
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match flag.as_str() {
            "--ci" => options.ci = true,
            "--json" => options.json = true,
            "--route" => options.route = Some(value()?),
            "--compare" => options.compare = Some(value()?),
            "--profile" => options.profile = Some(value()?),
            "--trace" => options.trace = Some(value()?),
            "--trace-id" => options.trace_id = Some(value()?.to_ascii_lowercase()),
            "--metrics" => options.metrics = Some(value()?),
            "--live" => {
                options.live = Some(
                    value()?
                        .parse::<u16>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("--live needs a local port from 1 to 65535")?,
                )
            }
            "--seconds" => {
                options.seconds = Some(
                    value()?
                        .parse::<u64>()
                        .ok()
                        .filter(|n| (1..=3600).contains(n))
                        .ok_or("--seconds must be between 1 and 3600")?,
                )
            }
            "--max-cycles" => {
                options.max_cycles = Some(
                    value()?
                        .parse()
                        // ignored: the message says what the value must be
                        .map_err(|_| "--max-cycles needs a non-negative integer")?,
                )
            }
            "--watch" => options.watch = true,
            "--release" => {
                let name = value()?;
                if !valid_release(&name) {
                    return Err(
                        "--release expects a version or revision (up to 128 characters)".into(),
                    );
                }
                options.release = Some(name);
            }
            "--baseline" => options.baseline = Some(value()?),
            "--windows" | "--min-samples" | "--regression-pct" | "--regression-ms"
            | "--regression-bytes" | "--max-cpu-pct" | "--max-rss-mib" | "--slow-ms" => {
                let n = value()?
                    .parse::<u32>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| format!("{flag} needs a positive integer"))?;
                match flag.as_str() {
                    "--windows" => options.windows = Some(n),
                    "--min-samples" => options.min_samples = Some(n),
                    "--regression-pct" => options.regression_pct = Some(n),
                    "--regression-bytes" => options.regression_bytes = Some(n),
                    "--regression-ms" => options.regression_ms = Some(n),
                    "--max-cpu-pct" => options.max_cpu_pct = Some(n),
                    "--max-rss-mib" => options.max_rss_mib = Some(n),
                    _ => options.slow_ms = Some(n),
                }
            }
            "--help" | "-h" => {
                println!(
                    "soli perf [--route PATH|HANDLER] [--compare FILE] [--json] [--ci]
  Inspect a recorded dev request. CI fails on HTTP errors, repeated reads or a query count increase.
soli perf --profile FILE|- [--compare BEFORE.json] [--json] [--ci]
  Rank functions from a Soli speedscope JSON profile (wall time or allocations).
  CI compares total and function self costs. Defaults: --regression-pct 20
  and --regression-ms 10 or --regression-bytes 65536.
soli perf --trace dev [--route PATH|HANDLER] [--json] [--ci]
soli perf --trace FILE|- [--trace-id ID] [--json] [--ci]
  Inspect a dev flamegraph or Soli OTLP JSON. CI fails on recorded errors.
soli perf --live PORT [--seconds 5] [--slow-ms 250] [--json] [--ci]
  Compare two local /_metrics scrapes. Reads SOLI_METRICS_TOKEN if set.
soli perf --metrics FILE|- [--compare BEFORE.prom] [--slow-ms 250] [--json] [--ci]
  Diagnose Soli Prometheus text from a file or stdin. One snapshot covers process lifetime.
  CI fails on error findings. Slow timings alone are advisory.
  Process limits: --max-rss-mib N and --max-cpu-pct N (interval only, 100 per core).
  --max-cycles N checks HTTP instance cycles (requires SOLI_HTTP_RETENTION=1 and traffic).
  --live accepts --watch for continuous sampling or --windows N for N intervals.
  Each interval emits a separate report (one JSON line with --json).
  Label a report with --release REV. Compare with --baseline FILE (one JSON report).
  Defaults: --min-samples 30 --regression-pct 20 --regression-ms 10.
  With --baseline, CI also fails on regressions or no comparable series."
                );
                std::process::exit(0);
            }
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    if options.max_cycles.is_some() && options.live.is_none() && options.metrics.is_none() {
        return Err("--max-cycles requires --live or --metrics".into());
    }
    if options.profile.is_some() {
        if options.live.is_some()
            || options.metrics.is_some()
            || options.route.is_some()
            || options.trace.is_some()
            || options.trace_id.is_some()
            || options.seconds.is_some()
            || options.slow_ms.is_some()
            || options.max_cpu_pct.is_some()
            || options.max_rss_mib.is_some()
            || options.baseline.is_some()
            || options.release.is_some()
            || options.watch
            || options.windows.is_some()
            || options.min_samples.is_some()
        {
            return Err(
                "--profile accepts only --compare, --json, --ci and regression thresholds".into(),
            );
        }
        if options.compare.is_none()
            && (options.ci
                || options.regression_pct.is_some()
                || options.regression_ms.is_some()
                || options.regression_bytes.is_some())
        {
            return Err("profile CI and thresholds require --compare BEFORE.json".into());
        }
        return Ok(options);
    }
    if options.regression_bytes.is_some() {
        return Err("--regression-bytes requires --profile with --compare".into());
    }
    if options.max_cpu_pct.is_some()
        && options.live.is_none()
        && !(options.metrics.is_some() && options.compare.is_some())
    {
        return Err("--max-cpu-pct requires --live or --metrics with --compare".into());
    }
    if options.max_rss_mib.is_some() && options.live.is_none() && options.metrics.is_none() {
        return Err("--max-rss-mib requires --live or --metrics".into());
    }
    if (options.watch || options.windows.is_some()) && options.live.is_none() {
        return Err("--watch and --windows require --live".into());
    }
    if options.baseline.is_none()
        && (options.min_samples.is_some()
            || options.regression_pct.is_some()
            || options.regression_ms.is_some())
    {
        return Err("regression thresholds require --baseline".into());
    }
    if (options.baseline.is_some() || options.release.is_some())
        && options.metrics.is_none()
        && options.live.is_none()
    {
        return Err("--baseline and --release require --metrics or --live".into());
    }
    if let Some(source) = &options.trace {
        if options.metrics.is_some()
            || options.live.is_some()
            || options.compare.is_some()
            || options.seconds.is_some()
            || options.slow_ms.is_some()
        {
            return Err("--trace cannot be combined with metric or comparison options".into());
        }
        if options.route.is_some() && source != "dev" {
            return Err("--route requires --trace dev when inspecting traces".into());
        }
        if options.trace_id.is_some() && source == "dev" {
            return Err("--trace-id requires an OTLP file or stdin".into());
        }
    } else if options.trace_id.is_some() {
        return Err("--trace-id requires --trace".into());
    }
    if options.live.is_some() && (options.metrics.is_some() || options.compare.is_some()) {
        return Err(
            "--live takes its own two snapshots and cannot use --metrics or --compare".into(),
        );
    }
    if options.seconds.is_some() && options.live.is_none() {
        return Err("--seconds requires --live".into());
    }
    if options.live.is_some() || options.metrics.is_some() {
        if options.route.is_some() {
            return Err("--route selects dev requests only".into());
        }
    } else if options.slow_ms.is_some() {
        return Err("--slow-ms requires --live or --metrics".into());
    }
    Ok(options)
}

#[derive(Serialize, Deserialize)]
struct Report {
    method: String,
    path: String,
    status: u16,
    elapsed_us: u64,
    query_count: usize,
    db_us: u64,
    view_us: u64,
    middleware_us: u64,
    http_us: u64,
    kv_us: u64,
    n_plus_one_groups: usize,
    overlapping_groups: usize,
}

#[derive(Serialize)]
struct Delta {
    elapsed_us: i128,
    query_count: i128,
}

impl Report {
    fn compare(&self, before: &Self) -> Result<Delta, String> {
        if self.method != before.method || self.path != before.path || self.status != before.status
        {
            return Err("baseline must match the method, path and response status".into());
        }
        Ok(Delta {
            elapsed_us: i128::from(self.elapsed_us) - i128::from(before.elapsed_us),
            query_count: self.query_count as i128 - before.query_count as i128,
        })
    }

    fn print(&self, delta: Option<&Delta>) {
        println!(
            "{} {}   HTTP {}   {:.3} ms",
            self.method,
            self.path,
            self.status,
            self.elapsed_us as f64 / 1000.
        );
        for (name, us) in [
            ("Database", self.db_us),
            ("Views", self.view_us),
            ("Middleware", self.middleware_us),
            ("HTTP", self.http_us),
            ("KV", self.kv_us),
        ] {
            println!("  {name:<12} {:>9.3} ms", us as f64 / 1000.);
        }
        println!(
            "Queries  {}    N+1 groups  {}    Possible redundant read groups  {}",
            self.query_count, self.n_plus_one_groups, self.overlapping_groups
        );
        if self.overlapping_groups > 0 {
            println!("Check the DB panel for repeated reads. Verify ordering and freshness before sharing results.");
        } else if self.n_plus_one_groups > 0 {
            println!("Check the DB panel for loops. Consider includes for related models.");
        }
        if let Some(delta) = delta {
            println!(
                "Change  {:+.3} ms    Query count  {:+}",
                delta.elapsed_us as f64 / 1000.,
                delta.query_count
            );
        }
    }
}

fn get(client: &DevClient, path: &str) -> Result<Value, String> {
    let response = client.get(path)?;
    if response.status != 200 {
        return Err(format!(
            "dev server returned HTTP {} while reading request history",
            response.status
        ));
    }
    serde_json::from_slice(&response.body).map_err(|e| e.to_string())
}

fn select_dev(options: &Options) -> Result<(DevClient, Value), String> {
    let dir = std::env::current_dir().map_err(|e| e.to_string())?;
    let info = discovery::read(&dir)?;
    let client = DevClient {
        port: info.port,
        dev_token: None,
        timeout: Duration::from_secs(5),
    };
    let list = get(&client, "/__solidev/requests")?;
    let request = list["requests"]
        .as_array()
        .ok_or("invalid dev request list")?
        .iter()
        .find(|row| {
            options.route.as_ref().is_none_or(|target| {
                row["path"] == target.as_str() || row["route"] == target.as_str()
            })
        })
        .ok_or("no matching request in the dev buffer; visit the route first")?;
    Ok((client, request.clone()))
}

fn inspect(options: &Options) -> Result<bool, String> {
    let (client, request) = select_dev(options)?;
    let id = request["id"].as_str().ok_or("missing request id")?;
    let detail = get(
        &client,
        &format!("/__solidev/requests/{}", urlencoding::encode(id)),
    )?;
    let report: Report = serde_json::from_value(detail["performance"].clone()).map_err(|error| {
        format!("invalid performance data ({error}). Restart the dev server with this version of Soli")
    })?;
    let delta = options
        .compare
        .as_ref()
        .map(|file| {
            let bytes = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            let before =
                serde_json::from_slice(&bytes).map_err(|e| format!("invalid baseline: {e}"))?;
            report.compare(&before)
        })
        .transpose()?;
    if options.json {
        let mut output = serde_json::to_value(&report).map_err(|e| e.to_string())?;
        if let Some(change) = &delta {
            output["change"] = serde_json::to_value(change).map_err(|e| e.to_string())?;
        }
        println!("{output}");
    } else {
        report.print(delta.as_ref());
    }
    Ok(options.ci
        && (report.status >= 400
            || report.n_plus_one_groups > 0
            || report.overlapping_groups > 0
            || delta.is_some_and(|d| d.query_count > 0)))
}

pub(super) fn run(options: &Options) {
    let result = if let Some(source) = &options.profile {
        profile::run(options, source)
    } else if let Some(source) = &options.trace {
        trace::run(options, source)
    } else if options.live.is_some() || options.metrics.is_some() {
        diagnosis::run(options)
    } else {
        inspect(options)
    };
    match result {
        Ok(false) => (),
        Ok(true) => std::process::exit(1),
        Err(error) => {
            eprintln!("soli perf: {error}");
            std::process::exit(1);
        }
    }
}
