//! Conservative, read-only profile selection using the same estimates as --compare.
use super::comparison::step;
use super::*;

fn decision(plan: &Value, budget: u64) -> &'static str {
    let summary = &plan["test_plan"]["summary"];
    let total = &plan["estimate"]["total"];
    if summary["selected_files"].as_u64().unwrap_or_default() == 0 {
        "no_tests"
    } else if summary["browser_specs_skipped"]
        .as_u64()
        .unwrap_or_default()
        > 0
    {
        "browser_specs_skipped"
    } else if step(plan, "mutation")["required"] == true && step(plan, "mutation")["selected"] == 0
    {
        "no_mutations"
    } else if total["max_ms"].is_null() {
        "no_history"
    } else if !matches!(total["confidence"].as_str(), Some("medium" | "high")) {
        "low_confidence"
    } else if total["max_ms"].as_u64().is_some_and(|ms| ms > budget) {
        "over_budget"
    } else {
        "eligible"
    }
}

fn rank(a: &Value, b: &Value) -> std::cmp::Ordering {
    let files = |p: &Value| p["test_plan"]["summary"]["selected_files"].as_u64();
    let mutations = |p: &Value| step(p, "mutation")["selected"].as_u64().unwrap_or_default();
    let threshold = |p: &Value, id: &str, key: &str| step(p, id)[key].as_f64().unwrap_or(-1.);
    files(a)
        .cmp(&files(b))
        .then_with(|| mutations(a).cmp(&mutations(b)))
        .then_with(|| {
            threshold(a, "test", "coverage_min").total_cmp(&threshold(b, "test", "coverage_min"))
        })
        .then_with(|| {
            threshold(a, "mutation", "minimum").total_cmp(&threshold(b, "mutation", "minimum"))
        })
}

pub(super) fn best(candidates: &[Value]) -> Option<&Value> {
    candidates
        .iter()
        .filter(|c| c["eligible"] == true)
        .max_by(|a, b| rank(&a["plan"], &b["plan"]))
}

pub(in crate::cli::assist) fn recommend(plans: Vec<Value>, budget: u64) -> Value {
    // max_by takes the last equal candidate. NAMES orders ties fast, standard, strict.
    let mut candidates = Vec::new();
    for plan in plans {
        let reason = decision(&plan, budget);
        let mut candidate =
            json!({"profile":plan["profile"],"reason":reason,"eligible":reason=="eligible"});
        candidate["plan"] = plan;
        candidates.push(candidate);
    }
    let best = best(&candidates);
    let mut report = json!({"schema":1,"scope":"ci_plan_recommendation","status":"planned","dry_run":true,"exit":0,
        "budget_ms":budget,"recommended_profile":best.map(|c|&c["profile"]),
        "reason":if best.is_some() {"best_fit"} else {"no_eligible_profile"}});
    report["candidates"] = Value::Array(candidates);
    report
}

pub(super) fn display(out: &mut impl Write, report: &Value) -> io::Result<()> {
    writeln!(
        out,
        "CI profile recommendation · budget {} ms · no checks run",
        report["budget_ms"]
    )?;
    let candidates = report["candidates"].as_array().into_iter().flatten();
    for candidate in candidates.clone() {
        let plan = &candidate["plan"];
        let total = &plan["estimate"]["total"];
        let profile = candidate["profile"].as_str().unwrap_or_default();
        let tests = plan["test_plan"]["summary"]["selected_files"]
            .as_u64()
            .unwrap_or_default();
        let mutations = step(plan, "mutation")["selected"]
            .as_u64()
            .unwrap_or_default();
        writeln!(
            out,
            "  {profile} · test files {tests} · mutations {mutations} · {}",
            candidate["reason"].as_str().unwrap_or_default()
        )?;
        if let Some(ms) = total["median_ms"].as_u64() {
            writeln!(
                out,
                "    Median {ms} ms · max {} ms · {} confidence · n={}",
                total["max_ms"],
                total["confidence"].as_str().unwrap_or_default(),
                total["samples"]
            )?;
        }
    }
    if let Some(name) = report["recommended_profile"].as_str() {
        writeln!(out, "Recommended profile · {name}")?;
    } else {
        writeln!(out, "No eligible profile")?;
    }
    writeln!(
        out,
        "Requires medium or high confidence and a recent maximum within budget."
    )?;
    if candidates
        .clone()
        .any(|c| matches!(c["reason"].as_str(), Some("no_history" | "low_confidence")))
    {
        writeln!(
            out,
            "Collect more samples with soli ci --record --profile NAME"
        )?;
    }
    for candidate in candidates {
        let plan = &candidate["plan"];
        if !plan["explanation"].is_null() {
            writeln!(out)?;
            display_plan(out, plan)?;
        }
    }
    if let Some(choice) = report.get("adaptive") {
        writeln!(
            out,
            "Adaptive selection · {} · {} · project profile {}",
            choice["selected_profile"].as_str().unwrap_or("none"),
            choice["reason"].as_str().unwrap_or_default(),
            choice["project_profile"].as_str().unwrap_or_default()
        )?;
    }
    Ok(())
}
