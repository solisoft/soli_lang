//! Opt-in local history. Only persist fields needed for comparisons.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, io::Write};

mod estimate;

const FILE: &str = "tmp/soli-ci-history.json";
const LOCK: &str = "tmp/soli-ci-history.lock";
const LIMIT: usize = 50;
pub(super) const MIN_SAMPLES: usize = 3;
pub(super) const WINDOW: usize = 9;
const INVALID: &str = "invalid_ci_history";
const WRITE: &str = "history_write_failed";

#[derive(Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Test {
    file: String,
    class: String,
    name: String,
}
#[derive(Serialize, Deserialize)]
struct Case {
    #[serde(flatten)]
    test: Test,
    status: String,
}
#[derive(Serialize, Deserialize)]
struct Run {
    at: String,
    status: String,
    elapsed_ms: u64,
    selection: String,
    plan: String,
    source: String,
    tests: Option<u64>,
    failed: Option<u64>,
    coverage: Option<f64>,
    test_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timing: Option<estimate::Timing>,
    cases: Vec<Case>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct History {
    schema: u8,
    runs: Vec<Run>,
}

pub(super) fn fingerprint(root: &Path, files: &[String]) -> Result<String> {
    let mut hash = Sha256::new();
    for file in files
        .iter()
        .map(String::as_str)
        .chain(["soli.toml", "soli.lock"])
    {
        let path = root.join(file);
        if !path.try_exists().map_err(redact("unreadable_file"))? {
            continue;
        }
        hash.update(Sha256::digest(file.as_bytes()));
        hash.update(Sha256::digest(
            fs::read(path).map_err(redact("unreadable_file"))?,
        ));
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn validate() -> Result<()> {
    for name in ["tmp", FILE, LOCK] {
        let path = Path::new(name);
        if path.is_symlink()
            || (path.try_exists().map_err(redact(INVALID))?
                && !(if name == "tmp" {
                    path.is_dir()
                } else {
                    path.is_file()
                }))
        {
            return Err(INVALID);
        }
    }
    Ok(())
}

pub(super) fn load() -> Result<History> {
    validate()?;
    if !Path::new(FILE).try_exists().map_err(redact(INVALID))? {
        return Ok(History {
            schema: 1,
            runs: vec![],
        });
    }
    let history: History = serde_json::from_slice(&fs::read(FILE).map_err(redact(INVALID))?)
        .map_err(redact(INVALID))?;
    if history.schema != 1 || history.runs.len() > LIMIT {
        return Err(INVALID);
    }
    Ok(history)
}

pub(super) fn preflight() -> Result<()> {
    load().map(drop)
}

fn plan_key(report: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(report["test_plan"]["test_files"].to_string())
    )
}

pub(super) fn save(
    report: &Value,
    source: String,
    mutation: Option<&mutation::ci::Config>,
) -> Result<History> {
    let step = report["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|step| step["id"] == "test")
        .ok_or("invalid_test_report")?;
    let counts = &step["counts"];
    let cases = counts["cases"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|case| serde_json::from_value(case.clone()).map_err(redact("invalid_test_report")))
        .collect::<Result<Vec<Case>>>()?;
    let run = Run {
        at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        status: report["status"].as_str().unwrap_or_default().into(),
        elapsed_ms: report["elapsed_ms"].as_u64().unwrap_or_default(),
        selection: report["selection"].as_str().unwrap_or_default().into(),
        plan: plan_key(report),
        timing: Some(estimate::Timing::capture(report, mutation)?),
        source,
        tests: counts["tests"].as_u64(),
        failed: counts["failed"].as_u64(),
        coverage: counts["coverage"].as_f64(),
        test_ms: step["elapsed_ms"].as_u64(),
        cases,
    };
    validate()?;
    fs::create_dir_all("tmp").map_err(redact(WRITE))?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(LOCK)
        .map_err(redact(WRITE))?;
    lock.lock().map_err(redact(WRITE))?;
    let mut history = load()?;
    history.runs.insert(0, run);
    history.runs.truncate(LIMIT);
    let mut file = tempfile::NamedTempFile::new_in("tmp").map_err(redact(WRITE))?;
    serde_json::to_writer(&mut file, &history).map_err(redact(WRITE))?;
    file.flush().map_err(redact(WRITE))?;
    file.persist(FILE).map_err(redact(WRITE))?;
    Ok(history)
}

// Repeated names in one run cannot identify an individual test reliably.
fn unstable(runs: &[Run]) -> Vec<Value> {
    let mut seen = BTreeMap::new();
    let mut changes = BTreeMap::new();
    for run in runs {
        let mut unique = BTreeMap::new();
        for case in &run.cases {
            unique
                .entry(&case.test)
                .and_modify(|s| *s = None)
                .or_insert(Some(case.status.as_str()));
        }
        for (test, status) in unique {
            let Some(status @ ("passed" | "failed")) = status else {
                continue;
            };
            let key = (&run.selection, &run.plan, &run.source, test);
            if seen.insert(key, status).is_some_and(|prev| prev != status) {
                *changes.entry(test).or_insert(0usize) += 1;
            }
        }
    }
    let mut ranked: Vec<_> = changes.into_iter().collect();
    ranked.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    ranked.into_iter().map(|(test, changes)| {
        json!({"file":test.file,"class":test.class,"name":test.name,"changes":changes})
    }).collect()
}

fn same_plan(a: &Run, b: &Run) -> bool {
    a.selection == b.selection && a.plan == b.plan && a.tests == b.tests
}

pub(super) fn trends(history: &History) -> Value {
    let mut ranked = unstable(&history.runs);
    let total = ranked.len();
    ranked.truncate(10);
    let rows = summaries(history);
    // Compare the latest recorded selection even when its newest run failed.
    let rows: Vec<_> = history
        .runs
        .iter()
        .zip(rows)
        .rev()
        .filter(|(run, _)| run.status == "verified" && same_plan(run, &history.runs[0]))
        .map(|(_, row)| row)
        .collect();
    json!({"runs":rows,"recorded":history.runs.len(),"unstable_tests":ranked,"unstable_count":total})
}

fn summaries(history: &History) -> Vec<Value> {
    let mut rows = Vec::new();
    for (i, run) in history.runs.iter().enumerate() {
        let comparable = history.runs[i + 1..]
            .iter()
            .filter(|old| same_plan(old, run) && old.status == "verified");
        let delta = run
            .coverage
            .zip(comparable.clone().find_map(|r| r.coverage))
            .filter(|_| run.status == "verified")
            .map(|(a, b)| ((a - b) * 100.).round() / 100.);
        let mut samples: Vec<_> = comparable.filter_map(|r| r.test_ms).take(3).collect();
        samples.sort_unstable();
        let median = if samples.len() == 3 {
            Some(samples[1])
        } else {
            None
        };
        let slowdown = run.status == "verified"
            && run.test_ms.zip(median).is_some_and(|(now, base)| {
                now.saturating_sub(base) >= 100 && now as f64 >= base as f64 * 1.25
            });
        rows.push(
            json!({"at":run.at,"selection":run.selection,"status":run.status,
            "elapsed_ms":run.elapsed_ms,"tests":run.tests,"failed":run.failed,
            "test_ms":run.test_ms,"coverage":run.coverage,"coverage_delta_pp":delta,
            "baseline_ms":median,"slowdown":slowdown}),
        );
    }
    rows
}

pub(super) fn read() -> Result<Value> {
    let history = load()?;
    let rows = summaries(&history);
    Ok(
        json!({"schema":1,"scope":"ci_history","exit":0,"status":"ok","runs":rows,
        "unstable_tests":unstable(&history.runs)}),
    )
}

pub(super) fn display(report: &Value) {
    if report["runs"].as_array().is_some_and(Vec::is_empty) {
        println!("No recorded runs. Use soli ci --record to start.");
        return;
    }
    for row in report["runs"].as_array().into_iter().flatten() {
        let text = |key: &str| {
            row[key]
                .as_str()
                .unwrap_or_default()
                .escape_debug()
                .to_string()
        };
        let coverage = row["coverage"]
            .as_f64()
            .map(|v| format!("{v:.2}%"))
            .unwrap_or_else(|| "—".into());
        let delta = row["coverage_delta_pp"]
            .as_f64()
            .map(|v| format!(" ({v:+.2} pp)"))
            .unwrap_or_default();
        let slowdown = if row["slowdown"] == true {
            format!("  slowdown vs {} ms", row["baseline_ms"])
        } else {
            String::new()
        };
        let duration = row["test_ms"]
            .as_u64()
            .map(|n| format!("{n} ms"))
            .unwrap_or_else(|| "—".into());
        println!(
            "{}  {:10} {:8}  tests {}  coverage {coverage}{delta}{slowdown}",
            text("at"),
            text("status"),
            text("selection"),
            duration
        );
    }
    for t in report["unstable_tests"].as_array().into_iter().flatten() {
        println!(
            "Possibly unstable  {}  {}  {}",
            t["file"], t["class"], t["name"]
        );
    }
}
