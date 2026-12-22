//! Read only the built-in series emitted by Soli's /_metrics. No arbitrary
//! application labels or raw input lines are copied into a diagnostic.
use std::{collections::BTreeMap, io::Read, time::Duration};

const MAX_BYTES: u64 = 32 * 1024 * 1024;
const RESET: &str =
    "metrics decreased or changed shape. Use ordered snapshots from the same running process";

#[derive(Default, Clone)]
pub(super) struct Snapshot {
    start: Option<f64>,
    elapsed: Option<f64>,
    pub process: Process,
    pub counters: BTreeMap<&'static str, u64>,
    pub histograms: BTreeMap<Key, Histogram>,
}

#[derive(Default, Clone, serde::Serialize)]
pub(super) struct Process {
    pub cpu_seconds: Option<f64>,
    pub interval_seconds: Option<f64>,
    pub cpu_pct: Option<f64>,
    pub rss_bytes: Option<u64>,
    pub rss_delta_bytes: Option<i128>,
}

impl Process {
    pub fn available(&self) -> bool {
        self.cpu_seconds.is_some() || self.rss_bytes.is_some()
    }
}

#[derive(Clone, Ord, PartialOrd, Eq, PartialEq)]
pub(super) struct Key {
    pub phase: &'static str,
    pub target: String,
    pub method: String,
    pub outcome: String,
}

#[derive(Default, Clone)]
pub(super) struct Histogram {
    count: Option<u64>,
    sum: Option<f64>,
    buckets: Vec<(f64, u64)>,
}

impl Histogram {
    pub fn count(&self) -> u64 {
        self.count.unwrap_or_default()
    }

    pub fn mean_ms(&self) -> f64 {
        self.sum.unwrap_or_default() * 1000.0 / self.count().max(1) as f64
    }

    /// The bucket containing the nearest-rank p95. Never interpolate a
    /// percentile or treat the last finite boundary as an upper limit.
    pub fn p95(&self) -> Option<(f64, Option<f64>)> {
        let n = self.count();
        if n < 20 {
            return None;
        }
        let rank = n - n / 20;
        let mut lower = 0.;
        for &(bound, count) in &self.buckets {
            if count >= rank {
                return Some((lower, bound.is_finite().then_some(bound * 1000.)));
            }
            lower = bound * 1000.;
        }
        None
    }

    fn validate(&self) -> Result<(), &'static str> {
        if self.count.is_none()
            || self.sum.is_none()
            || self
                .buckets
                .windows(2)
                .any(|w| w[0].0 >= w[1].0 || w[0].1 > w[1].1)
            || self
                .buckets
                .last()
                .is_some_and(|&(le, n)| le != f64::INFINITY || n != self.count())
        {
            return Err("incomplete or inconsistent Soli histogram");
        }
        Ok(())
    }

    fn subtract(&mut self, before: Self) -> Result<(), &'static str> {
        self.count = Some(self.count().checked_sub(before.count()).ok_or(RESET)?);
        let sum = self.sum.ok_or(RESET)? - before.sum.ok_or(RESET)?;
        if sum < 0. || self.buckets.len() != before.buckets.len() {
            return Err(RESET);
        }
        self.sum = Some(sum);
        for ((bound, n), (old_bound, old)) in self.buckets.iter_mut().zip(before.buckets) {
            if *bound != old_bound {
                return Err(RESET);
            }
            *n = n.checked_sub(old).ok_or(RESET)?;
        }
        // ignored: counters that no longer add up mean a reset
        self.validate().map_err(|_| RESET)
    }
}

const RETENTION: &[&str] = &[
    "soli_http_retention_requests_total",
    "soli_http_retention_created_total",
    "soli_http_retention_retained_total",
    "soli_http_retention_cycles_total",
    "soli_http_retention_skipped_total",
    "soli_http_retention_rechecked_total",
    "soli_http_retention_survived_total",
];

const COUNTERS: &[&str] = &[
    "soli_http_requests_total",
    "soli_http_queue_rejections_total",
    "soli_http_worker_timeouts_total",
    "soli_handler_panics_total",
    "soli_metrics_dropped_total",
    "soli_http_queue_depth",
    "soli_http_queue_capacity",
];
const HISTOGRAMS: &[(&str, &str)] = &[
    ("soli_http_request_duration_seconds", "route"),
    ("soli_http_queue_duration_seconds", "queue"),
    ("soli_http_client_attempt_duration_seconds", "attempt"),
    ("soli_http_client_request_duration_seconds", "call"),
    ("soli_db_query_duration_seconds", "database"),
    ("soli_template_render_duration_seconds", "view"),
    ("soli_middleware_duration_seconds", "middleware"),
];

fn key(phase: &'static str, mut labels: &str) -> Option<(Key, Option<f64>)> {
    let mut target = None;
    let mut method = None;
    let mut outcome = None;
    let mut le = None;
    while !labels.is_empty() {
        let (name, value) = labels.split_once('=')?;
        // Soli's escaped label strings use the JSON subset \\, \" and \n.
        let mut strings = serde_json::Deserializer::from_str(value).into_iter::<String>();
        let text = strings.next()?.ok()?;
        let rest = &value[strings.byte_offset()..];
        labels = if rest.is_empty() {
            ""
        } else {
            rest.strip_prefix(',')?
        };
        if text.len() > 512 || text.chars().any(char::is_control) {
            return None;
        }
        match name {
            "le" if le.is_none() => {
                let bound = if text == "+Inf" {
                    f64::INFINITY
                } else {
                    let seconds = text.parse::<f64>().ok()?;
                    if seconds < 0. || !(seconds * 1000.).is_finite() {
                        return None;
                    }
                    seconds
                };
                le = Some(bound);
            }
            "route" if phase == "route" && target.is_none() => target = Some(text),
            "dependency" if matches!(phase, "attempt" | "call") && target.is_none() => {
                target = Some(text)
            }
            "method" if method.is_none() => method = Some(text),
            "status_class" if phase == "route" && outcome.is_none() => outcome = Some(text),
            "outcome" if matches!(phase, "attempt" | "call") && outcome.is_none() => {
                outcome = Some(text)
            }
            _ => return None,
        }
    }
    let labelled = matches!(phase, "route" | "attempt" | "call");
    if [target.is_some(), method.is_some(), outcome.is_some()]
        .iter()
        .any(|&v| v != labelled)
    {
        return None;
    }
    Some((
        Key {
            phase,
            target: target.unwrap_or_default(),
            method: method.unwrap_or_default(),
            outcome: outcome.unwrap_or_default(),
        },
        le,
    ))
}

impl Snapshot {
    fn sample(&mut self, line: &str) -> Option<()> {
        let end = line.find(['{', ' ', '\t']).unwrap_or(line.len());
        let name = &line[..end];
        let scalar = || {
            line[end..]
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.)
        };
        match name {
            "soli_metrics_start_time_seconds" => {
                return self.start.replace(scalar()?).is_none().then_some(())
            }
            "soli_metrics_elapsed_seconds" => {
                return self.elapsed.replace(scalar()?).is_none().then_some(())
            }
            "soli_process_cpu_seconds_total" => {
                return self
                    .process
                    .cpu_seconds
                    .replace(scalar()?)
                    .is_none()
                    .then_some(())
            }
            "soli_process_resident_memory_bytes" => {
                return self
                    .process
                    .rss_bytes
                    .replace(line[end..].trim().parse().ok()?)
                    .is_none()
                    .then_some(())
            }
            _ => {}
        }
        if let Some(&counter) = COUNTERS.iter().chain(RETENTION).find(|&&c| c == name) {
            let number = line[end..].trim().parse().ok()?;
            return self
                .counters
                .insert(counter, number)
                .is_none()
                .then_some(());
        }
        let Some((base, suffix)) = name.rsplit_once('_') else {
            return Some(());
        };
        let Some(&(_, phase)) = HISTOGRAMS.iter().find(|&&(metric, _)| base == metric) else {
            return Some(());
        };
        let (head, value) = line.rsplit_once(char::is_whitespace)?;
        let tail = head.get(end..)?.trim();
        let labels = if tail.is_empty() {
            ""
        } else {
            tail.strip_prefix('{')?.strip_suffix('}')?
        };
        let (id, le) = key(phase, labels)?;
        let hist = self.histograms.entry(id).or_default();
        match (suffix, le) {
            ("bucket", Some(bound)) => hist.buckets.push((bound, value.parse().ok()?)),
            ("count", None) if hist.count.is_none() => hist.count = Some(value.parse().ok()?),
            ("sum", None) if hist.sum.is_none() => {
                let sum: f64 = value.parse().ok()?;
                if sum < 0. || !(sum * 1000.).is_finite() {
                    return None;
                }
                hist.sum = Some(sum);
            }
            _ => return None,
        }
        Some(())
    }

    pub fn read(reader: impl Read) -> Result<Self, String> {
        let mut input = String::new();
        reader
            .take(MAX_BYTES + 1)
            .read_to_string(&mut input)
            .map_err(|_| "cannot read metrics as UTF-8")?;
        if input.len() as u64 > MAX_BYTES {
            return Err("metrics exceed 32 MiB".into());
        }
        let mut result = Self::default();
        for (index, line) in input.lines().enumerate() {
            if line.starts_with("soli_") && result.sample(line.trim_end()).is_none() {
                return Err(format!("invalid Soli metric at line {}", index + 1));
            }
        }
        if result.counters.is_empty() && result.histograms.is_empty() && !result.process.available()
        {
            return Err("no supported Soli series. Supply the text from /_metrics".into());
        }
        result.validate_retention()?;
        for h in result.histograms.values() {
            h.validate()?;
        }
        Ok(result)
    }

    fn validate_retention(&self) -> Result<(), &'static str> {
        let count = RETENTION
            .iter()
            .filter(|name| self.counters.contains_key(**name))
            .count();
        if count == 0 {
            return Ok(());
        }
        if count != RETENTION.len()
            || self.counters["soli_http_retention_cycles_total"]
                > self.counters["soli_http_retention_retained_total"]
            || self.counters["soli_http_retention_retained_total"]
                > self.counters["soli_http_retention_created_total"]
            || self.counters["soli_http_retention_survived_total"]
                > self.counters["soli_http_retention_rechecked_total"]
        {
            return Err("incomplete or inconsistent HTTP retention counters");
        }
        Ok(())
    }

    pub fn since(&mut self, before: Self) -> Result<(), &'static str> {
        if self.start != before.start {
            return Err("metrics process changed between snapshots. Start a new sampling window");
        }
        if self.counters.contains_key(RETENTION[0]) != before.counters.contains_key(RETENTION[0]) {
            return Err(RESET);
        }
        let process = &mut self.process;
        process.interval_seconds = self
            .elapsed
            .zip(before.elapsed)
            .map(|(end, start)| end - start);
        process.cpu_seconds = process
            .cpu_seconds
            .zip(before.process.cpu_seconds)
            .map(|(end, start)| end - start);
        if process.interval_seconds.is_some_and(|s| s <= 0.)
            || process.cpu_seconds.is_some_and(|s| s < 0.)
        {
            return Err(RESET);
        }
        if let Some((cpu, duration)) = process.cpu_seconds.zip(process.interval_seconds) {
            let pct = cpu / duration * 100.;
            if !pct.is_finite() {
                return Err("invalid CPU rate");
            }
            process.cpu_pct = Some(pct);
        }
        process.rss_delta_bytes = process
            .rss_bytes
            .zip(before.process.rss_bytes)
            .map(|(end, start)| i128::from(end) - i128::from(start));
        for (name, old) in before.counters {
            if matches!(name, "soli_http_queue_depth" | "soli_http_queue_capacity") {
                continue;
            }
            let n = self.counters.get_mut(name).ok_or(RESET)?;
            *n = n.checked_sub(old).ok_or(RESET)?;
        }
        self.validate_retention()?;
        for (id, old) in before.histograms {
            self.histograms.get_mut(&id).ok_or(RESET)?.subtract(old)?;
        }
        Ok(())
    }
}

pub(super) fn file(path: &str) -> Result<Snapshot, String> {
    if path == "-" {
        return Snapshot::read(std::io::stdin().lock());
    }
    Snapshot::read(std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?)
}

pub(super) fn live(port: u16) -> Result<Snapshot, String> {
    let agent = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout(Duration::from_secs(5))
        .build();
    let mut request = agent.get(&format!("http://127.0.0.1:{port}/_metrics"));
    if let Ok(token) = std::env::var("SOLI_METRICS_TOKEN") {
        if !token.trim().is_empty() {
            request = request.set("Authorization", &format!("Bearer {}", token.trim()));
        }
    }
    match request.call() {
        Ok(resp) if resp.status() == 200 => Snapshot::read(resp.into_reader()),
        Ok(resp) | Err(ureq::Error::Status(_, resp)) => Err(format!(
            "local /_metrics returned HTTP {}. Check the port and SOLI_METRICS_TOKEN",
            resp.status()
        )),
        Err(_) => Err(format!("cannot reach /_metrics on 127.0.0.1:{port}")),
    }
}
