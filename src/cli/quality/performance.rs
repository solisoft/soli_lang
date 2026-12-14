//! Reproducible, sequential loopback HTTP probes. No implicit app boot.
use super::Result;
use serde::{Deserialize, Serialize};
use std::{
    env, fs, io,
    process::Command,
    time::{Duration, Instant},
};

const BASELINE: &str = "soli-bench.json";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    url: String,
    samples: Option<usize>,
    max_p95_ms: Option<f64>,
    max_p99_ms: Option<f64>,
    max_rss_mb: Option<f64>,
    max_cpu_percent: Option<f64>,
    max_queries: Option<u64>,
    max_regression_percent: Option<f64>,
}
#[derive(Deserialize, Serialize)]
struct Measurement {
    url: String,
    samples: usize,
    p95_ms: f64,
    p99_ms: f64,
    rss_mb: Option<f64>,
    cpu_percent: Option<f64>,
    queries: Option<u64>,
}

fn cpu_ticks(pid: u32) -> Result<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let tail = stat.rsplit_once(')').ok_or("invalid process stat")?.1;
    let mut fields = tail.split_whitespace().skip(11);
    let user: u64 = fields.next().ok_or("missing utime")?.parse()?;
    let system: u64 = fields.next().ok_or("missing stime")?.parse()?;
    Ok(user + system)
}

fn rss(pid: u32) -> Result<f64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    let kb = status
        .lines()
        .find_map(|s| s.strip_prefix("VmRSS:"))
        .and_then(|s| s.split_whitespace().next())
        .ok_or("missing VmRSS")?;
    Ok(kb.parse::<f64>()? / 1024.0)
}

fn percentile(times: &[f64], p: usize) -> f64 {
    times[(p * times.len()).div_ceil(100) - 1]
}

pub fn run(b: &Budget, baseline: bool) -> Result<()> {
    let url = url::Url::parse(&b.url)?;
    if url.scheme() != "http"
        || !matches!(url.host(),Some(url::Host::Ipv4(ip)) if ip.is_loopback())
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("benchmark URL must use HTTP on IPv4 loopback without credentials".into());
    }
    let samples = b.samples.unwrap_or(100);
    if !(1..=10000).contains(&samples) {
        return Err("samples must be between 1 and 10000".into());
    }
    let limits = [
        b.max_p95_ms,
        b.max_p99_ms,
        b.max_rss_mb,
        b.max_cpu_percent,
        b.max_regression_percent,
    ];
    if limits.iter().flatten().any(|x| !x.is_finite() || *x < 0.) {
        return Err("performance limits must be finite and nonnegative".into());
    }
    if !baseline && limits.iter().all(Option::is_none) && b.max_queries.is_none() {
        return Err("no performance limits configured".into());
    }

    let pid = if b.max_cpu_percent.is_some() || b.max_rss_mb.is_some() {
        Some(
            env::var("SOLI_BENCH_PID")
                .map_err(|e| format!("Linux CPU/RSS budgets require SOLI_BENCH_PID ({e})"))?
                .parse::<u32>()?,
        )
    } else {
        None
    };
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(10))
        .build();
    let probe = || -> Result<(f64, Option<u64>)> {
        let start = Instant::now();
        let response = agent.get(url.as_str()).call()?;
        if !(200..300).contains(&response.status()) {
            return Err(format!("unexpected HTTP status {}", response.status()).into());
        }
        let queries = response
            .header("x-soli-test-query-count")
            .map(str::parse)
            .transpose()?;
        if b.max_queries.is_some() && queries.is_none() {
            return Err("missing x-soli-test-query-count response header".into());
        }
        io::copy(&mut response.into_reader(), &mut io::sink())?;
        Ok((start.elapsed().as_secs_f64() * 1000., queries))
    };
    probe()?;
    let cpu = if let Some(pid) = pid.filter(|_| b.max_cpu_percent.is_some()) {
        let output = Command::new("getconf").arg("CLK_TCK").output()?;
        let hz = std::str::from_utf8(&output.stdout)?.trim().parse::<u64>()?;
        if hz == 0 {
            return Err("invalid clock tick frequency".into());
        }
        Some((pid, hz, cpu_ticks(pid)?))
    } else {
        None
    };
    let start = Instant::now();
    let mut times = Vec::with_capacity(samples);
    let mut queries = None;
    let mut rss_mb = None;
    for _ in 0..samples {
        let (ms, count) = probe()?;
        times.push(ms);
        queries = queries.max(count);
        if let Some(pid) = pid.filter(|_| b.max_rss_mb.is_some()) {
            rss_mb = match rss_mb {
                Some(previous) => Some(f64::max(previous, rss(pid)?)),
                None => Some(rss(pid)?),
            };
        }
    }
    let cpu_percent = if let Some((pid, hz, before)) = cpu {
        let delta = cpu_ticks(pid)?
            .checked_sub(before)
            .ok_or("process changed")?;
        let elapsed = start.elapsed().as_secs_f64();
        // One scheduler tick should contribute at most ten percentage points.
        if elapsed * (hz as f64) < 10. {
            return Err("CPU sample too short for the clock resolution; increase samples".into());
        }
        Some(delta as f64 * 100. / hz as f64 / elapsed)
    } else {
        None
    };
    times.sort_by(f64::total_cmp);
    let current = Measurement {
        url: b.url.clone(),
        samples,
        p95_ms: percentile(&times, 95),
        p99_ms: percentile(&times, 99),
        rss_mb,
        cpu_percent,
        queries,
    };
    let report = serde_json::to_string_pretty(&current)?;
    println!("{report}");
    if baseline {
        fs::write(BASELINE, report + "\n")?;
        return Ok(());
    }
    let mut violations = vec![];
    let mut check = |name: &str, value: f64, limit: Option<f64>| {
        if let Some(max) = limit {
            if value > max {
                violations.push(format!("{name}: {value:.3} exceeds {max:.3}"))
            }
        }
    };
    check("p95_ms", current.p95_ms, b.max_p95_ms);
    check("p99_ms", current.p99_ms, b.max_p99_ms);
    if let Some(value) = rss_mb {
        check("rss_mb", value, b.max_rss_mb)
    }
    if let Some(value) = cpu_percent {
        check("cpu_percent", value, b.max_cpu_percent)
    }
    if let Some(value) = queries {
        check("queries", value as f64, b.max_queries.map(|n| n as f64))
    }
    if let Some(percent) = b.max_regression_percent {
        let old: Measurement = serde_json::from_slice(&fs::read(BASELINE)?)?;
        if old.url != current.url || old.samples != samples {
            return Err("benchmark URL or sample count changed".into());
        }
        let factor = 1. + percent / 100.;
        check("p95 regression", current.p95_ms, Some(old.p95_ms * factor));
        check("p99 regression", current.p99_ms, Some(old.p99_ms * factor));
    }
    if !violations.is_empty() {
        return Err(violations.join("\n").into());
    }
    Ok(())
}
