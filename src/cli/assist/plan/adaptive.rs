//! Preserve the normal project checks when choosing an execution profile.
use super::comparison::step;
use super::*;

pub(in crate::cli::assist) fn fallback<'a>(
    manifest: &'a toml::Value,
    cli: Option<&'a str>,
) -> Result<&'a str> {
    let invalid = "invalid_adaptive_fallback";
    let table = manifest
        .get("ci")
        .and_then(|ci| ci.get("adaptive"))
        .map(|v| v.as_table().ok_or(invalid))
        .transpose()?;
    if table.is_some_and(|t| t.keys().any(|k| k != "fallback")) {
        return Err(invalid);
    }
    let configured = table
        .and_then(|t| t.get("fallback"))
        .map(|v| v.as_str().ok_or(invalid))
        .transpose()?;
    for name in [configured, cli].into_iter().flatten() {
        if !matches!(name, "fail" | "project") && !profiles::NAMES.contains(&name) {
            return Err(invalid);
        }
    }
    Ok(cli.or(configured).unwrap_or("fail"))
}

fn conflict(project: &Value, candidate: &Value) -> Option<&'static str> {
    if project["selection"] == "full" && candidate["selection"] != "full" {
        return Some("requires_full_suite");
    }
    if candidate["selection"] != "full"
        && project["test_plan"]["test_files"] != candidate["test_plan"]["test_files"]
    {
        return Some("requires_project_tests");
    }
    if step(candidate, "test")["coverage_min"].as_f64()
        < step(project, "test")["coverage_min"].as_f64()
    {
        return Some("requires_project_coverage");
    }
    let required = step(project, "mutation");
    if required.is_null() {
        return None;
    }
    let proposed = step(candidate, "mutation");
    if proposed.is_null() {
        return Some("requires_mutation");
    }
    // Preserve the actual operator set, including when a larger limit or
    // different Git scope would select different source locations.
    if required["mutations"] != proposed["mutations"] {
        let rows: std::collections::BTreeSet<_> = proposed["mutations"]
            .as_array()
            .into_iter()
            .flatten()
            .map(Value::to_string)
            .collect();
        if required["mutations"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|row| !rows.contains(&row.to_string()))
        {
            return Some("requires_project_mutations");
        }
    }
    if ["minimum", "target_score"]
        .iter()
        .any(|key| proposed[*key].as_f64() < required[*key].as_f64())
        || [
            "fail_on_regression",
            "fail_on_new_survivors",
            "verify_suggestions",
            "verify_improvement",
            "optimize_suggestions",
        ]
        .iter()
        .any(|key| required[*key] == true && proposed[*key] != true)
        || proposed["git_baseline"] != required["git_baseline"]
    {
        return Some("requires_mutation_checks");
    }
    None
}

pub(in crate::cli::assist) fn choose(
    report: &mut Value,
    profile: &profiles::Profile,
    policy: &str,
) -> Result<Value> {
    let rows = report["candidates"]
        .as_array_mut()
        .ok_or("invalid_ci_profile")?;
    let project = rows
        .iter()
        .position(|row| row["profile"] == profile.name)
        .ok_or("invalid_ci_profile")?;
    let mut reasons = json!({});
    let mut fallback = None;
    for i in 0..rows.len() {
        let blocked = conflict(&rows[project]["plan"], &rows[i]["plan"]);
        let row = &mut rows[i];
        if let Some(reason) = blocked {
            row["eligible"] = json!(false);
            row["reason"] = json!(reason);
        } else if row["profile"] == policy || (policy == "project" && i == project) {
            fallback = Some(i);
        }
        reasons[row["profile"].as_str().ok_or("invalid_ci_profile")?] = row["reason"].clone();
    }
    let best = recommendation::best(rows);
    let reason = match (best, fallback) {
        (Some(_), _) => "best_fit",
        (_, Some(_)) => "fallback",
        _ if policy == "fail" => "no_eligible_profile",
        _ => "fallback_weakens_project",
    };
    let selected = best.or_else(|| fallback.map(|i| &rows[i]));
    let recommended = best.map(|row| row["profile"].clone());
    let matched = best.is_some();
    let mut choice = json!({"project_profile":profile.name,"project_source":profile.source,"project_trigger":profile.trigger,
        "fallback":policy,"reason":reason,"candidates":reasons,
        "selected_profile":selected.map(|row|&row["profile"]),
        "estimate":selected.map(|row|&row["plan"]["estimate"]["total"])});
    choice["budget_ms"] = report["budget_ms"].clone();
    report["recommended_profile"] = json!(recommended);
    report["reason"] = json!(if matched {
        "best_fit"
    } else {
        "no_eligible_profile"
    });
    Ok(choice)
}
