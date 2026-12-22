//! Recheck a pinned boundary. The manifest contains data only, never commands.
use super::*;
mod strict;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
};

const INVALID: &str = "invalid_reproduction";
const WRITE: &str = "reproduction_write_failed";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    schema: u8,
    project: String,
    version: String,
    build: String,
    last_good: String,
    first_bad: String,
    criterion: Criterion,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "metric", rename_all = "snake_case", deny_unknown_fields)]
enum Criterion {
    Tests { failure_sha256: String },
    Coverage { minimum: f64 },
    TestMs { maximum: u64 },
}

pub(super) fn fingerprint(counts: &Value) -> String {
    let mut cases: Vec<_> = counts["cases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|case| case["status"] == "failed")
        .map(|case| (&case["file"], &case["class"], &case["name"]))
        .map(|case| json!(case).to_string())
        .collect();
    cases.sort();
    let signature = json!([
        cases,
        counts["failed"],
        counts["empty"],
        counts["assertions"] == 0
    ]);
    format!("{:x}", Sha256::digest(signature.to_string()))
}

fn project() -> Result<String> {
    let prefix = git::git(&["rev-parse", "--show-prefix"])?;
    Ok(prefix.strip_suffix('\n').unwrap_or(&prefix).to_owned())
}

pub(super) fn save(
    good: &str,
    bad: &str,
    metric: Metric,
    fingerprint: Option<String>,
) -> Result<String> {
    let criterion = match metric {
        Metric::Tests => Criterion::Tests {
            failure_sha256: fingerprint.ok_or("missing_failure_signature")?,
        },
        Metric::Coverage(minimum) => Criterion::Coverage { minimum },
        Metric::Duration(maximum) => Criterion::TestMs { maximum },
    };
    let scenario = Scenario {
        schema: 1,
        project: project()?,
        version: env!("CARGO_PKG_VERSION").into(),
        build: env!("SOLI_SOURCE_SHA256").into(),
        last_good: good.into(),
        first_bad: bad.into(),
        criterion,
    };
    let bytes = serde_json::to_vec_pretty(&scenario).map_err(redact(WRITE))?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let name = format!("tmp/soli-repro-{}.json", &digest[..24]);
    let dir = Path::new("tmp");
    if dir.is_symlink() || Path::new(&name).is_symlink() {
        return Err(WRITE);
    }
    fs::create_dir_all(dir).map_err(redact(WRITE))?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(redact(WRITE))?;
    temp.write_all(&bytes).map_err(redact(WRITE))?;
    if let Err(err) = temp.persist_noclobber(&name) {
        // Repeated searches with identical inputs can reuse a previous manifest.
        if err.error.kind() != std::io::ErrorKind::AlreadyExists
            || read(Path::new(&name)).map_err(redact(WRITE))? != bytes
        {
            return Err(WRITE);
        }
    }
    Ok(name)
}

fn read(path: &Path) -> Result<Vec<u8>> {
    if path.is_symlink() || !path.is_file() {
        return Err(INVALID);
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(redact(INVALID))?
        .take(65537)
        .read_to_end(&mut bytes)
        .map_err(redact(INVALID))?;
    if bytes.len() > 65536 {
        return Err(INVALID);
    }
    Ok(bytes)
}

fn pinned(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit())
}

pub(in crate::cli::assist) fn run(mut args: &[&str]) -> Result<Value> {
    let (mut path, mut verify_fix, mut strict) = (None, false, false);
    while !args.is_empty() {
        match args {
            ["--replay", file, tail @ ..] if path.is_none() && !file.starts_with('-') => {
                path = Some(Path::new(file));
                args = tail;
            }
            ["--verify-fix", tail @ ..] if !verify_fix => {
                verify_fix = true;
                args = tail;
            }
            ["--strict", tail @ ..] if !strict => {
                strict = true;
                args = tail;
            }
            _ => return Err("invalid_arguments"),
        }
    }
    if strict && !verify_fix {
        return Err("invalid_arguments");
    }
    let path = path.ok_or("invalid_arguments")?;
    let scenario: Scenario = serde_json::from_slice(&read(path)?).map_err(redact(INVALID))?;
    let good = &scenario.last_good;
    let bad = &scenario.first_bad;
    if scenario.schema != 1 || !pinned(good) || !pinned(bad) {
        return Err(INVALID);
    }
    let (metric, expected) = match scenario.criterion {
        Criterion::Tests { failure_sha256 }
            if failure_sha256.len() == 64 && pinned(&failure_sha256) =>
        {
            (Metric::Tests, Some(failure_sha256))
        }
        Criterion::Coverage { minimum } if (0.0..=100.0).contains(&minimum) => {
            (Metric::Coverage(minimum), None)
        }
        Criterion::TestMs { maximum } if maximum > 0 => (Metric::Duration(maximum), None),
        _ => return Err(INVALID),
    };
    if scenario.project != project()? {
        return Err("reproduction_project_mismatch");
    }
    if resolve(good)? != *good || resolve(bad)? != *bad || resolve(&format!("{bad}^1"))? != *good {
        return Err("invalid_reproduction_boundary");
    }
    verify::install_interrupt_handler()?;
    let (name, threshold) = metric.describe();
    let mut report = json!({"schema":1,"scope":"ci_replay","exit":2,"status":"incomplete",
        "metric":name,"threshold":threshold,"last_good":good,"first_bad":bad,"build_matches":scenario.version==env!("CARGO_PKG_VERSION") && scenario.build==env!("SOLI_SOURCE_SHA256")});
    if strict {
        report["strict"] = json!(true);
    }
    let mut required = Cases::new();
    if verify_fix {
        report["verify_fix"] = json!(true);
    }
    let mut rows = Vec::new();
    let mut mismatch = None;
    for (commit, should_fail) in [(good, false), (bad, true)] {
        let probe = match probe(
            Target::Commit(commit),
            metric,
            if verify_fix && should_fail {
                Evidence::Inventory { strict }
            } else if matches!(metric, Metric::Tests) {
                Evidence::Failures
            } else {
                Evidence::Summary
            },
        ) {
            Ok(p) => p,
            Err(reason) => {
                report["reason"] = json!(reason);
                report["blocked_commit"] = json!(commit);
                report["probes"] = json!(rows);
                return Ok(report);
            }
        };
        if should_fail {
            required = probe.inventory;
        }
        rows.push(probe.row);
        if !should_fail && probe.bad {
            mismatch = Some("good_revision_failed");
        }
        if should_fail && mismatch.is_none() {
            if !probe.bad {
                mismatch = Some("bad_revision_passed");
            } else if probe.fingerprint != expected {
                mismatch = Some("different_failure");
            }
        }
    }
    report["probes"] = json!(rows);
    if let Some(reason) = mismatch {
        report["reason"] = json!(reason);
        report["exit"] = json!(1);
        report["status"] = json!("not_reproduced");
    } else if verify_fix {
        report["reproduced"] = json!(true);
        if let Err(reason) = check_worktree(
            metric,
            &required,
            strict.then_some(bad.as_str()),
            &mut report,
        ) {
            report["reason"] = json!(reason);
        }
    } else {
        report["exit"] = json!(0);
        report["status"] = json!("reproduced");
    }
    Ok(report)
}

fn check_worktree(
    metric: Metric,
    required: &Cases,
    baseline: Option<&str>,
    report: &mut Value,
) -> Result<()> {
    // Freeze once so all three timing samples exercise the same edits.
    let frozen = tempfile::tempdir().map_err(redact("no_tempdir"))?;
    snapshot(frozen.path(), false)?;
    let strict = baseline.is_some();
    if let Some(commit) = baseline {
        let issues = strict::review(commit, frozen.path())?;
        if !issues.is_empty() {
            reject(report, issues);
            return Ok(());
        }
    }
    let local = probe(
        Target::Worktree(frozen.path()),
        metric,
        Evidence::Inventory { strict },
    )?;
    let missing: usize = required
        .iter()
        .map(|(key, counts)| {
            counts
                .len()
                .saturating_sub(local.inventory.get(key).map_or(0, Vec::len))
        })
        .sum();
    report["worktree"] = local.row;
    report["worktree"]["missing_tests"] = json!(missing);
    if missing > 0 {
        report["worktree"]["result"] = json!("incomplete");
        return Err("missing_original_tests");
    }
    if strict && !local.bad {
        let issues = strict::weaker(required, &local.inventory);
        if !issues.is_empty() {
            report["worktree"]["result"] = json!("bad");
            reject(report, issues);
            return Ok(());
        }
    }
    if local.bad {
        report["status"] = json!("fix_failed");
        report["exit"] = json!(1);
        report["reason"] = json!(if local.tests_failed {
            "tests_failed"
        } else if matches!(metric, Metric::Coverage(_)) {
            "coverage_below_minimum"
        } else {
            "test_duration_exceeded"
        });
    } else {
        report["status"] = json!("fix_verified");
        report["exit"] = json!(0);
    }
    Ok(())
}

fn reject(report: &mut Value, issues: Vec<Value>) {
    report["status"] = json!("fix_failed");
    report["exit"] = json!(1);
    report["reason"] = json!("strict_check_failed");
    report["violations"] = json!(issues);
}
