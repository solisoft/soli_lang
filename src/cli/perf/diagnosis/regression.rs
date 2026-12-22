//! Compare independent releases using one reference report, not differences
//! between process counters. Only like-for-like request series are eligible.
use super::{Options, Report, Timing};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Read};

#[derive(Deserialize)]
struct Input {
    scope: String,
    release: Option<String>,
    timings: Vec<Timing>,
}

type Key = (String, String, String, String);

impl Timing {
    fn key(&self) -> Option<Key> {
        let named = match self.phase.as_str() {
            "route" => self.target != "unmatched",
            "attempt" | "call" => self.target != "other",
            _ => false,
        };
        (named && !self.target.is_empty() && !self.method.is_empty() && !self.outcome.is_empty())
            .then(|| {
                (
                    self.phase.clone(),
                    self.target.clone(),
                    self.method.clone(),
                    self.outcome.clone(),
                )
            })
    }
}

pub(super) struct Baseline {
    release: Option<String>,
    series: BTreeMap<Key, Timing>,
}

#[derive(Serialize)]
pub(super) struct Comparison {
    pub baseline_release: Option<String>,
    pub min_samples: u32,
    pub regression_pct: u32,
    pub regression_ms: u32,
    pub compared: usize,
    pub new_series: usize,
    pub missing_series: usize,
    pub insufficient_samples: usize,
    pub regressions: Vec<Change>,
}

#[derive(Serialize)]
pub(super) struct Change {
    phase: String,
    target: String,
    method: String,
    outcome: String,
    statistic: &'static str,
    baseline_count: u64,
    current_count: u64,
    baseline_ms: f64,
    current_ms: f64,
    increase_ms: f64,
}

impl Baseline {
    pub fn load(path: &str, scope: &str) -> Result<Self, String> {
        const MAX: u64 = 32 * 1024 * 1024;
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .map_err(|e| format!("cannot open baseline: {e}"))?
            .take(MAX + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "cannot read baseline")?;
        if bytes.len() as u64 > MAX {
            return Err("baseline exceeds 32 MiB".into());
        }
        let input: Input = serde_json::from_slice(&bytes)
            .map_err(|_| "expected a single soli perf metrics JSON report as baseline")?;
        if input.scope != scope {
            return Err(
                "baseline and current report must both be interval or both cumulative".into(),
            );
        }
        if input
            .release
            .as_deref()
            .is_some_and(|s| !super::super::valid_release(s))
        {
            return Err("invalid baseline release".into());
        }
        let mut series = BTreeMap::new();
        for row in input.timings {
            let Some(key) = row.key() else { continue };
            if row.count == 0
                || row.mean_ms < 0.
                || row.p95_lower_ms.is_some_and(|lo| lo < 0.)
                || row
                    .p95_upper_ms
                    .is_some_and(|hi| row.p95_lower_ms.is_none_or(|lo| hi <= lo))
            {
                return Err("invalid baseline timing".into());
            }
            if series.insert(key, row).is_some() {
                return Err("duplicate timing in baseline".into());
            }
        }
        if series.is_empty() {
            return Err("baseline has no named route or dependency timings".into());
        }
        Ok(Self {
            release: input.release,
            series,
        })
    }

    pub fn compare(&self, report: &mut Report, options: &Options) -> Comparison {
        let mut stats = Comparison {
            baseline_release: self.release.clone(),
            min_samples: options.min_samples.unwrap_or(30),
            regression_pct: options.regression_pct.unwrap_or(20),
            regression_ms: options.regression_ms.unwrap_or(10),
            compared: 0,
            new_series: 0,
            missing_series: self.series.len(),
            insufficient_samples: 0,
            regressions: vec![],
        };
        for current in &report.timings {
            let Some(key) = current.key() else { continue };
            let Some(old) = self.series.get(&key) else {
                stats.new_series += 1;
                continue;
            };
            stats.missing_series -= 1;
            if old.count.min(current.count) < u64::from(stats.min_samples) {
                stats.insufficient_samples += 1;
                continue;
            }
            stats.compared += 1;
            // P95 is a range. Only call a regression when even the best
            // current value exceeds the worst possible baseline value.
            for (statistic, pair) in [
                ("mean", Some((old.mean_ms, current.mean_ms))),
                ("p95_bounds", old.p95_upper_ms.zip(current.p95_lower_ms)),
            ] {
                let Some((before, after)) = pair else {
                    continue;
                };
                let increase = after - before;
                if increase < f64::from(stats.regression_ms)
                    || increase < before * (f64::from(stats.regression_pct) / 100.)
                {
                    continue;
                }
                stats.regressions.push(Change {
                    phase: current.phase.clone(),
                    target: current.target.clone(),
                    method: current.method.clone(),
                    outcome: current.outcome.clone(),
                    statistic,
                    baseline_count: old.count,
                    current_count: current.count,
                    baseline_ms: before,
                    current_ms: after,
                    increase_ms: increase,
                });
            }
        }
        stats
            .regressions
            .sort_by(|a, b| b.increase_ms.total_cmp(&a.increase_ms));
        for change in &stats.regressions {
            let detail = if change.statistic == "mean" {
                format!(
                    "mean {:.2}ms to {:.2}ms",
                    change.baseline_ms, change.current_ms
                )
            } else {
                format!(
                    "p95 from <= {:.2}ms to > {:.2}ms",
                    change.baseline_ms, change.current_ms
                )
            };
            report.add("error","latency_regression",format!("{} {} {} {}  {detail}  n={} vs {}",change.phase,change.method,change.target,change.outcome,change.baseline_count,change.current_count),
                "Compare traces for the same operation and check load before attributing the change to this release.");
        }
        if stats.compared == 0 {
            report.add(
                "error",
                "no_comparable_series",
                "No matched series met the sample minimum".into(),
                "Collect more traffic on the same handlers or named dependencies in both releases.",
            );
        }
        stats
    }
}
