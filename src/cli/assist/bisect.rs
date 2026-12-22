//! Binary search on the first-parent chain. Never check out a revision.
mod explain;
pub(super) mod replay;
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

#[derive(Clone, Copy)]
enum Metric {
    Tests,
    Coverage(f64),
    Duration(u64),
}

impl Metric {
    fn describe(self) -> (&'static str, Value) {
        match self {
            Metric::Tests => ("tests", Value::Null),
            Metric::Duration(n) => ("test_ms", json!(n)),
            Metric::Coverage(n) => ("coverage", json!(n)),
        }
    }
}

use super::git::resolve;

fn chain(good: &str, bad: &str) -> Result<Vec<String>> {
    let good = resolve(good)?;
    let bad = resolve(bad)?;
    let log = git::git(&[
        "rev-list",
        "--first-parent",
        "--reverse",
        &format!("{good}..{bad}"),
        "--",
    ])?;
    let mut commits = vec![good];
    commits.extend(log.lines().map(str::to_owned));
    // A merge can have the requested ancestor only on a side branch.
    if commits.len() < 2 || resolve(&format!("{}^1", commits[1])).as_ref() != Ok(&commits[0]) {
        return Err("invalid_first_parent_range");
    }
    Ok(commits)
}

type Cases = BTreeMap<String, Vec<u64>>;

fn inventory(counts: &Value) -> Result<Cases> {
    let mut cases = Cases::new();
    for case in counts["cases"].as_array().ok_or("invalid_test_report")? {
        if !matches!(case["status"].as_str(), Some("passed" | "failed")) {
            return Err("incomplete_test_run");
        }
        let key = json!([case["file"], case["class"], case["name"]]).to_string();
        let assertions = case["assertions"].as_u64().ok_or("invalid_test_report")?;
        cases.entry(key).or_default().push(assertions);
    }
    if cases.is_empty()
        || counts["tests"].as_u64() != Some(cases.values().map(Vec::len).sum::<usize>() as u64)
    {
        return Err("incomplete_case_inventory");
    }
    for values in cases.values_mut() {
        values.sort_unstable();
    }
    Ok(cases)
}

enum Evidence {
    Summary,
    Failures,
    Inventory { strict: bool },
}

enum Target<'a> {
    Commit(&'a str),
    Worktree(&'a Path),
}

struct Probe {
    inventory: Cases,
    tests_failed: bool,
    bad: bool,
    row: Value,
    failed_files: BTreeSet<String>,
    fingerprint: Option<String>,
}

fn probe(target: Target<'_>, metric: Metric, evidence: Evidence) -> Result<Probe> {
    let cases = !matches!(evidence, Evidence::Summary);
    let mut observed = None;
    let commit = match target {
        Target::Commit(id) => Some(id),
        Target::Worktree(_) => None,
    };
    let mut times = Vec::new();
    let repeats = if matches!(metric, Metric::Duration(_)) {
        3
    } else {
        1
    };
    let mut counts = Value::Null;
    let mut failed = false;
    for _ in 0..repeats {
        if verify::interrupted() {
            return Err("interrupted");
        }
        let tmp = tempfile::tempdir().map_err(redact("no_tempdir"))?;
        let dest = tmp.path().join("project");
        match target {
            Target::Commit(id) => git::snapshot_project(&dest, id)?,
            Target::Worktree(root) => {
                snapshot_from(root, &dest, false, None)?;
            }
        }
        let start = Instant::now();
        let step = verify::step(
            "test",
            tmp.path(),
            None,
            &mut Vec::new(),
            None,
            verify::StepOptions {
                cases,
                coverage: matches!(metric, Metric::Coverage(_)),
                timeout: None,
                deadline: None,
            },
        )?;
        times.push(start.elapsed().as_millis() as u64);
        if step["status"] == "incomplete" {
            return Err("incomplete_test_run");
        }
        failed = step["status"] == "failed";
        if failed && commit.is_some() && !matches!(metric, Metric::Tests) {
            return Err("tests_failed");
        }
        counts = step["counts"].clone();
        if let Evidence::Inventory { strict } = evidence {
            let mut current = inventory(&counts)?;
            if !strict {
                for values in current.values_mut() {
                    values.fill(0);
                }
            }
            if observed
                .as_ref()
                .is_some_and(|previous| previous != &current)
            {
                return Err("inconsistent_test_cases");
            }
            observed = Some(current);
        }
        if failed {
            break;
        }
    }
    times.sort_unstable();
    let ms = times[times.len() / 2];
    let bad = failed
        || match metric {
            Metric::Tests => false,
            Metric::Coverage(min) => {
                counts["coverage"].as_f64().ok_or("coverage_unavailable")? < min
            }
            Metric::Duration(max) => ms > max,
        };
    let failed_files = counts["cases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|case| case["status"] == "failed")
        .filter_map(|case| case["file"].as_str())
        .filter(|file| allowed(Path::new(file)) && Path::new(file).is_relative())
        .map(str::to_owned)
        .collect();
    let fingerprint = (cases && failed).then(|| replay::fingerprint(&counts));
    Ok(Probe {
        inventory: observed.unwrap_or_default(),
        tests_failed: failed,
        bad,
        row: json!({"commit":commit,"result":if bad {"bad"} else {"good"},
        "tests":counts["tests"],"failed":counts["failed"],"coverage":counts["coverage"],
        "test_ms":ms,"samples_ms":times}),
        failed_files,
        fingerprint,
    })
}

pub(super) fn run(args: &[&str]) -> Result<Value> {
    let mut rest = args;
    let mut explain = false;
    let mut reproduce = false;
    let (mut good, mut bad, mut metric, mut enabled) = (None, None, None, false);
    while !rest.is_empty() {
        match rest {
            ["--reproduce", tail @ ..] if !reproduce => {
                reproduce = true;
                rest = tail;
            }
            ["--explain", tail @ ..] if !explain => {
                explain = true;
                rest = tail;
            }
            ["--bisect", tail @ ..] if !enabled => {
                enabled = true;
                rest = tail;
            }
            ["--good", v, tail @ ..] if good.is_none() && !v.is_empty() && !v.starts_with('-') => {
                good = Some(*v);
                rest = tail;
            }
            ["--bad", v, tail @ ..] if bad.is_none() && !v.is_empty() && !v.starts_with('-') => {
                bad = Some(*v);
                rest = tail;
            }
            ["--coverage-min", v, tail @ ..] if metric.is_none() => {
                metric = Some(Metric::Coverage(
                    v.parse::<f64>()
                        .ok()
                        .filter(|n| (0.0..=100.0).contains(n))
                        .ok_or("invalid_threshold")?,
                ));
                rest = tail;
            }
            ["--test-max-ms", v, tail @ ..] if metric.is_none() => {
                metric = Some(Metric::Duration(
                    v.parse::<u64>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("invalid_threshold")?,
                ));
                rest = tail;
            }
            _ => return Err("invalid_arguments"),
        }
    }
    let metric = metric.unwrap_or(Metric::Tests);
    let commits = chain(good.ok_or("missing_good")?, bad.unwrap_or("HEAD"))?;
    verify::install_interrupt_handler()?;
    let (mut lo, mut hi) = (0, commits.len() - 1);
    let (name, threshold) = metric.describe();
    let mut report = json!({"schema":1,"scope":"ci_bisect","status":"incomplete","exit":2,
        "metric":name,"threshold":threshold,"good":commits[lo],"bad":commits[hi],
        "commits":commits.len(),"probes":[]});
    let mut index = lo;
    let mut probes = Vec::new();
    let mut failed_files = BTreeSet::new();
    let mut fingerprint = None;
    loop {
        let commit = &commits[index];
        let is_bad = match probe(
            Target::Commit(commit),
            metric,
            if (explain || reproduce) && matches!(metric, Metric::Tests) {
                Evidence::Failures
            } else {
                Evidence::Summary
            },
        ) {
            Ok(probe) => {
                if probe.bad {
                    failed_files = probe.failed_files;
                    fingerprint = probe.fingerprint;
                }
                probes.push(probe.row);
                probe.bad
            }
            Err(reason) => {
                report["reason"] = json!(reason);
                report["blocked_commit"] = json!(commit);
                break;
            }
        };
        if index == 0 {
            if is_bad {
                report["reason"] = json!("good_revision_failed");
                break;
            }
            index = hi;
            continue;
        }
        if index == commits.len() - 1 && !is_bad {
            report["reason"] = json!("bad_revision_passed");
            break;
        }
        if is_bad {
            hi = index;
        } else {
            lo = index;
        }
        if hi - lo == 1 {
            report["first_bad"] = json!(commits[hi]);
            report["last_good"] = json!(commits[lo]);
            if explain {
                report["explanation"] = explain::compare(&commits[lo], &commits[hi], &failed_files)
                    .unwrap_or_else(|reason| json!({"status":"incomplete","reason":reason}));
            }
            if reproduce {
                match replay::save(&commits[lo], &commits[hi], metric, fingerprint) {
                    Ok(file) => {
                        report["reproduction"] =
                            json!({"file":file,"argv":["soli","ci","--replay",file]})
                    }
                    Err(reason) => {
                        report["reason"] = json!(reason);
                        break;
                    }
                }
            }
            report["status"] = json!("found");
            report["exit"] = json!(0);
            break;
        }
        index = lo + (hi - lo) / 2;
    }
    report["probes"] = json!(probes);
    Ok(report)
}

pub(super) fn display(report: &Value) {
    for row in report["probes"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(report.get("worktree"))
    {
        let coverage = row["coverage"]
            .as_f64()
            .map(|n| format!("  {n:.2}% coverage"))
            .unwrap_or_default();
        println!(
            "{}  {:4}  {} tests  {} ms{coverage}",
            row["commit"].as_str().unwrap_or("Worktree"),
            row["result"].as_str().unwrap_or_default(),
            row["tests"],
            row["test_ms"]
        );
    }
    if report["scope"] == "ci_replay" {
        println!("Replay  {}", report["status"].as_str().unwrap_or_default());
        for issue in report["violations"].as_array().into_iter().flatten() {
            let line = issue["line"]
                .as_u64()
                .or_else(|| issue["old_line"].as_u64())
                .map(|n| format!(":{n}"))
                .unwrap_or_default();
            println!(
                "  {}  {}{line}",
                issue["code"].as_str().unwrap_or_default(),
                issue["file"]
            );
        }
        if report["build_matches"] == false {
            eprintln!("Soli build differs from the recorded build");
        }
        if let Some(reason) = report["reason"].as_str() {
            eprintln!("  {reason}");
        }
        return;
    }
    if let Some(commit) = report["first_bad"].as_str() {
        if let Some(file) = report["reproduction"]["file"].as_str() {
            println!("Replay with  soli ci --replay {file}");
        }
        if let Some(reason) = report["reason"].as_str() {
            eprintln!("  {reason}");
        }
        println!("First bad commit  {commit}");
        if let Some(data) = report.get("explanation") {
            explain::display(data);
        }
    } else {
        eprintln!(
            "Bisect incomplete  {}  {}",
            report["reason"].as_str().unwrap_or_default(),
            report["blocked_commit"].as_str().unwrap_or_default()
        );
    }
}
