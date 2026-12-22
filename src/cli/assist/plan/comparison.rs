//! Directional differences between two ordinary previews.
use super::*;
use std::collections::BTreeSet;

fn files(plan: &Value) -> BTreeSet<&str> {
    plan["test_plan"]["test_files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

pub(super) fn step<'a>(plan: &'a Value, id: &str) -> &'a Value {
    plan["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["id"] == id)
        .unwrap_or(&Value::Null)
}

fn change(left: &Value, right: &Value) -> Value {
    json!({"left":left,"right":right})
}

pub(in crate::cli::assist) fn compare(left: Value, right: Value) -> Value {
    let a = files(&left);
    let b = files(&right);
    let tests = json!({"added":b.difference(&a).collect::<Vec<_>>(),
        "removed":a.difference(&b).collect::<Vec<_>>(),"common":a.intersection(&b).count(),
        "files_delta":b.len() as i64 - a.len() as i64});
    let before = step(&left, "mutation");
    let after = step(&right, "mutation");
    let mut settings = json!({});
    for key in [
        "status",
        "changed",
        "minimum",
        "target_score",
        "limit",
        "jobs",
        "budget_ms",
        "cache",
        "resume",
        "fail_on_regression",
        "fail_on_new_survivors",
        "record",
        "suggest",
        "explain",
        "verify_suggestions",
        "verify_improvement",
        "optimize_suggestions",
        "revision",
        "git_baseline",
    ] {
        if before[key] != after[key] {
            settings[key] = change(&before[key], &after[key]);
        }
    }
    let count = |row: &Value| row["selected"].as_i64().unwrap_or_default();
    let diff = json!({
        "tests":tests,
        "coverage_min":change(&step(&left,"test")["coverage_min"],&step(&right,"test")["coverage_min"]),
        "mutation":{"enabled":{"left":!before.is_null(),"right":!after.is_null()},
            "selected_delta":count(after)-count(before),"settings":settings}
    });
    let mut report = json!({"schema":1,"scope":"ci_plan_comparison","status":"planned","dry_run":true,"exit":0,"diff":diff});
    if !left["estimate"].is_null() {
        let total = |p: &Value| p["estimate"]["total"]["median_ms"].as_i64();
        report["diff"]["estimated_delta_ms"] =
            json!(total(&right).zip(total(&left)).map(|(r, l)| r - l));
    }
    report["left"] = left;
    report["right"] = right;
    report
}

fn label(value: &Value) -> String {
    match value {
        Value::Null => "—".into(),
        Value::String(s) => s.escape_debug().to_string(),
        _ => value.to_string(),
    }
}

pub(super) fn display(out: &mut impl Write, report: &Value) -> io::Result<()> {
    let left = &report["left"];
    let right = &report["right"];
    let diff = &report["diff"];
    writeln!(
        out,
        "CI plan comparison · {} → {} · no checks run",
        label(&left["profile"]),
        label(&right["profile"])
    )?;
    for (side, plan) in [("Left", left), ("Right", right)] {
        let tests = &plan["test_plan"];
        let selected = tests["summary"]["selected_files"]
            .as_u64()
            .unwrap_or_default();
        let unit = if selected == 1 { "file" } else { "files" };
        let coverage = step(plan, "test")["coverage_min"]
            .as_f64()
            .map_or_else(|| "unset".to_string(), |n| format!("{n}%"));
        writeln!(
            out,
            "  {side} · {} · {} · {selected} test {unit} · minimum coverage {coverage}",
            label(&plan["profile"]),
            label(&plan["selection"])
        )?;
        if plan["explanation"].is_null() {
            display_estimate(out, plan)?;
        }
        let mutation = step(plan, "mutation");
        if mutation.is_null() {
            writeln!(out, "    Mutations disabled")?;
        } else {
            let budget = mutation["budget_ms"]
                .as_u64()
                .map_or_else(|| "unlimited".to_string(), |ms| format!("{ms} ms"));
            writeln!(
                out,
                "    Mutations {} of {} · jobs {} · budget {budget}",
                mutation["selected"], mutation["candidates"], mutation["jobs"],
            )?;
        }
    }
    if let Some(delta) = diff.get("estimated_delta_ms") {
        if let Some(ms) = delta.as_i64() {
            writeln!(out, "  Estimated duration change · {ms:+} ms")?;
        } else {
            writeln!(out, "  Estimated duration change unavailable")?;
        }
    }
    writeln!(out, "  Test files · {} shared", diff["tests"]["common"])?;
    for (key, sign) in [("added", "+"), ("removed", "-")] {
        for file in diff["tests"][key].as_array().into_iter().flatten() {
            writeln!(out, "    {sign} {}", label(file))?;
        }
    }
    writeln!(
        out,
        "  Selected mutations · {:+}",
        diff["mutation"]["selected_delta"]
            .as_i64()
            .unwrap_or_default()
    )?;
    if let Some(settings) = diff["mutation"]["settings"].as_object() {
        for (key, values) in settings {
            // The summary already shows concurrency and budget. Keep disabled
            // defaults out of the text when only one profile runs mutations.
            if matches!(key.as_str(), "jobs" | "budget_ms")
                || (values["left"].is_null() && values["right"] == false)
                || (values["right"].is_null() && values["left"] == false)
            {
                continue;
            }
            let name = match key.as_str() {
                "minimum" => "Minimum mutation score",
                "target_score" => "Target mutation score",
                "limit" => "Mutation limit",
                _ => key,
            };
            let format_value = |v: &Value| match (key.as_str(), v.as_f64()) {
                ("minimum" | "target_score", Some(n)) => format!("{n}%"),
                _ => label(v),
            };
            writeln!(
                out,
                "    {name} · {} → {}",
                format_value(&values["left"]),
                format_value(&values["right"])
            )?;
        }
    }
    if !left["explanation"].is_null() {
        for plan in [left, right] {
            writeln!(out)?;
            display_plan(out, plan)?;
        }
    }
    Ok(())
}
