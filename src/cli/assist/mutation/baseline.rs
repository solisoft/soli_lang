//! Replay committed tests against the exact sources and edits used locally.
use super::*;

fn test_input(path: &Path) -> bool {
    path.starts_with("tests")
        || (path.starts_with("app/features")
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("_spec.sl")))
}

pub(super) fn compare(
    root: &Path,
    revision: &str,
    plan: &[Mutation],
    options: Options<'_>,
    evidence: &explain::Evidence,
    report: &mut Value,
) -> Result<bool> {
    let reference = tempfile::tempdir().map_err(redact("no_tempdir"))?;
    snapshot_where(root, reference.path(), false, |path| !test_input(path))?;
    git::snapshot_project_where(reference.path(), revision, test_input)?;
    let mut rows: Vec<_> = plan.iter().map(Mutation::row).collect();
    let mut base = json!({"revision":revision,"score":null});
    // The local cache contains one snapshot. Do not evict it for a different suite.
    let mut previous = explain::Evidence::default();
    let result = evaluate(
        reference.path(),
        plan,
        &mut rows,
        Options {
            minimum: None,
            cache: false,
            ..options
        },
        &mut previous,
        &mut base,
    );
    report["git_baseline"] = base;
    result?;
    let score = report["git_baseline"]["score"]
        .as_f64()
        .ok_or("invalid_test_report")?;
    let current = report["score"].as_f64().ok_or("invalid_test_report")?;
    let mut lost = 0;
    let mut gained = 0;
    for (row, old) in report["mutations"]
        .as_array_mut()
        .ok_or("invalid_test_report")?
        .iter_mut()
        .zip(rows)
    {
        row["baseline_status"] = old["status"].clone();
        if row["status"] == "survived" && old["status"] == "killed" {
            row["new_survivor"] = json!(true);
            lost += 1;
        } else if row["status"] == "killed" && old["status"] == "survived" {
            row["new_kill"] = json!(true);
            gained += 1;
        }
    }
    let regression = lost > gained;
    let base = &mut report["git_baseline"];
    base["score_delta_pp"] = json!(current - score);
    base["new_survivors"] = json!(lost);
    base["new_kills"] = json!(gained);
    base["regression"] = json!(regression);
    if options.explain {
        evidence.attach(report, Some(&previous.detectors()));
    }
    Ok(options
        .checks
        .apply(report, Some(score), regression, lost, None))
}
