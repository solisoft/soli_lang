//! Read-only CI preview, using the same profile and selections as execution.
use super::*;
use std::io::{self, Write};

mod adaptive;
pub(super) use adaptive::{choose, fallback};
mod comparison;
mod recommendation;
pub(super) use comparison::compare;
pub(super) use recommendation::recommend;

pub(super) fn tests(min: Option<f64>, base: Option<&str>, full: bool) -> Result<Option<Value>> {
    match crate::cli::commands::preview_report(false, min, true, base, full) {
        Ok(mut value) => {
            if let Some(object) = value.as_object_mut() {
                object.remove("dry_run");
            }
            Ok(Some(value))
        }
        Err("missing_test_path") => Ok(None),
        Err(reason) => Err(reason),
    }
}

pub(super) const CHECKS: [&str; 4] = ["fmt", "lint", "check", "test"];

pub(super) fn build(
    profile: &profiles::Profile,
    min: Option<f64>,
    base: Option<&str>,
    tests: Option<Value>,
    explain: Option<(&toml::Value, [Option<f64>; 3])>,
) -> Result<Value> {
    let mut steps = Vec::new();
    for id in CHECKS {
        let mut step = json!({"id":id,"required":true,"status":"planned"});
        if id == "test" {
            step["coverage_min"] = json!(min);
            if tests.is_none() {
                step["reason"] = json!("no_tests");
            }
        } else {
            step["scope"] = json!("project");
        }
        steps.push(step);
    }
    if let Some(config) = &profile.mutation {
        steps.push(config.plan(base)?);
    }
    if verify::interrupted() {
        return Err("interrupted");
    }
    let mut report = json!({"schema":1,"scope":"ci_plan","status":"planned","dry_run":true,"exit":0,
        "selection":tests.as_ref().map_or(json!("none"), |p| p["mode"].clone()),
        "test_plan":tests,"steps":steps,"diagnostics":[],"omitted":[]});
    profile.annotate(&mut report);
    if let Some((manifest, floors)) = explain {
        report["explanation"] = explain_plan(profile, manifest, floors, min, base, &report);
    }
    Ok(report)
}

// Only emit validated option names. In particular, never echo environment values
// or copy arbitrary manifest keys into the report.
fn explain_plan(
    profile: &profiles::Profile,
    manifest: &toml::Value,
    floors: [Option<f64>; 3],
    min: Option<f64>,
    base: Option<&str>,
    report: &Value,
) -> Value {
    let name = profile.name;
    let source = match profile.source {
        "cli" => "--profile",
        "env" => "SOLI_CI_PROFILE",
        "manifest" => "ci.profile",
        _ => "default",
    };
    let coverage: Vec<_> = [
        "--coverage-min".to_owned(),
        format!("ci.profiles.{name}.coverage_min"),
        "test.coverage_min".to_owned(),
    ]
    .into_iter()
    .zip(floors)
    .filter_map(|(source, value)| {
        value.map(|n| json!({"source":source,"value":n,"effective":Some(n)==min}))
    })
    .collect();

    let ci = manifest.get("ci");
    let shared = ci.and_then(|c| c.get("mutation"));
    let local = ci
        .and_then(|c| c.get("profiles"))
        .and_then(|p| p.get(name))
        .and_then(|p| p.get("mutation"));
    let section = format!("ci.profiles.{name}.mutation");
    let mut sources = json!({});
    for (table, path) in [(shared, "ci.mutation"), (local, section.as_str())] {
        if let Some(table) = table.and_then(toml::Value::as_table) {
            for key in table.keys() {
                sources[key] = json!(format!("{path}.{key}"));
            }
        }
    }
    let enabled = profile.mutation.is_some();
    let reason = if name == "fast" && local.is_none() {
        "fast_skips_inherited"
    } else if shared.is_none() && local.is_none() {
        "not_configured"
    } else if !enabled {
        "disabled"
    } else if local.is_some() {
        "profile_configuration"
    } else {
        "shared_configuration"
    };
    let mut mutation = json!({"enabled":enabled,"reason":reason});
    if enabled || reason == "disabled" {
        mutation["sources"] = sources;
    }
    if enabled {
        let step = &report["steps"][CHECKS.len()];
        for key in ["limit", "jobs", "changed"] {
            if mutation["sources"][key].is_null() {
                mutation["sources"][key] = json!("default");
            }
        }
        mutation["selection"] = if step["changed"] == true {
            if mutation["sources"]["base"].is_null() {
                mutation["sources"]["base"] = json!(if base.is_some() {
                    "--base"
                } else {
                    "working_tree"
                });
            }
            json!("changed_lines")
        } else {
            json!("all_eligible_lines")
        };
        mutation["limited"] = json!(step["selected"].as_u64() < step["candidates"].as_u64());
    }
    let tests = &report["test_plan"];
    let reason = if tests.is_null() {
        "no_tests"
    } else {
        tests["fallback_reason"].as_str().unwrap_or("affected")
    };
    let mut checks = json!({});
    for id in CHECKS {
        checks[id] = json!("required_by_ci");
    }
    checks["mutation"] = mutation["reason"].clone();
    json!({"profile":{"source":source,"trigger":profile.trigger},
        "checks":checks,"coverage":{"rule":"maximum","inputs":coverage},
        "tests":{"reason":reason},"mutation":mutation})
}

pub(super) fn display(report: &Value, machine: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    if machine {
        return writeln!(out, "{report}");
    }
    if report["scope"] == "ci_plan_recommendation" {
        return recommendation::display(&mut out, report);
    }
    if report["scope"] == "ci_plan_comparison" {
        return comparison::display(&mut out, report);
    }
    display_plan(&mut out, report)
}

fn display_estimate(out: &mut impl Write, report: &Value) -> io::Result<()> {
    let estimate = &report["estimate"];
    if estimate.is_null() {
        return Ok(());
    }
    let row = |name: &str, sample: &Value, out: &mut dyn Write| -> io::Result<()> {
        let confidence = sample["confidence"].as_str().unwrap_or_default();
        if let Some(ms) = sample["median_ms"].as_u64() {
            writeln!(
                out,
                "    {name} · {ms} ms · {confidence} confidence · n={}",
                sample["samples"]
            )
        } else {
            writeln!(out, "    {name} · {confidence}")
        }
    };
    writeln!(out, "  Estimated duration · recent medians")?;
    row("total", &estimate["total"], out)?;
    for step in report["steps"].as_array().into_iter().flatten() {
        if let Some(id) = step["id"].as_str() {
            row(id, &estimate["steps"][id], out)?;
        }
    }
    if estimate["total"]["median_ms"].is_null() {
        writeln!(
            out,
            "    No comparable total. Collect samples with soli ci --record --profile {}",
            report["profile"].as_str().unwrap_or_default()
        )?;
    }
    Ok(())
}

fn display_plan(out: &mut impl Write, report: &Value) -> io::Result<()> {
    let string = |v: &Value| v.as_str().unwrap_or_default().escape_default().to_string();
    writeln!(
        out,
        "CI plan · {} ({}) · no checks run",
        string(&report["profile"]),
        string(&report["profile_source"])
    )?;
    display_estimate(out, report)?;
    let why = &report["explanation"];
    if !why.is_null() {
        writeln!(out, "  Profile from {}", string(&why["profile"]["source"]))?;
        if let Some(trigger) = why["profile"]["trigger"].as_str() {
            writeln!(
                out,
                "  Auto selected {} via {trigger}",
                string(&report["profile"])
            )?;
        }
        writeln!(out, "  Every CI profile requires fmt, lint, check and test")?;
        let mutation = &why["mutation"];
        writeln!(out, "  Mutation policy · {}", string(&mutation["reason"]))?;
        if let Some(sources) = mutation["sources"].as_object() {
            for (key, source) in sources {
                writeln!(out, "    {key} ← {}", string(source))?;
            }
        }
    }
    for step in report["steps"].as_array().into_iter().flatten() {
        match step["id"].as_str() {
            Some("test") => {
                let plan = &report["test_plan"];
                writeln!(out, "  test · {}", string(&report["selection"]))?;
                if let Some(n) = step["coverage_min"].as_f64() {
                    writeln!(out, "    Minimum coverage {n}%")?;
                }
                if !why.is_null() {
                    for input in why["coverage"]["inputs"].as_array().into_iter().flatten() {
                        let label = if input["effective"] == true {
                            "maximum"
                        } else {
                            "lower floor"
                        };
                        writeln!(
                            out,
                            "    {}% from {} ({label})",
                            input["value"],
                            string(&input["source"])
                        )?;
                    }
                    for detail in plan["details"].as_array().into_iter().flatten() {
                        writeln!(out, "    {}", string(detail))?;
                    }
                }
                if let Some(reason) = plan["fallback_reason"].as_str() {
                    writeln!(out, "    {reason}")?;
                }
                for file in plan["test_files"].as_array().into_iter().flatten() {
                    writeln!(out, "    {}", string(file))?;
                    if !why.is_null() {
                        let path = file.as_str().unwrap_or_default();
                        for evidence in plan["reasons"][path].as_array().into_iter().flatten() {
                            writeln!(out, "      {}", string(evidence))?;
                        }
                    }
                }
            }
            Some("mutation") => {
                writeln!(
                    out,
                    "  mutation · {} of {} candidates · full suite after passing tests",
                    step["selected"], step["candidates"]
                )?;
                if !why.is_null() {
                    writeln!(
                        out,
                        "    {} · source order up to the configured limit",
                        string(&why["mutation"]["selection"])
                    )?;
                }
                writeln!(out, "    Limit {} · jobs {}", step["limit"], step["jobs"])?;
                if let Some(ms) = step["budget_ms"].as_u64() {
                    writeln!(out, "    Budget {ms} ms")?;
                }
                for flag in ["fail_on_regression", "fail_on_new_survivors"] {
                    if step[flag] == true {
                        writeln!(out, "    {flag}")?;
                    }
                }
                if let Some(n) = step["minimum"].as_f64() {
                    writeln!(out, "    Minimum score {n}%")?;
                }
                if let Some(n) = step["target_score"].as_f64() {
                    writeln!(out, "    Target score {n}%")?;
                }
                for row in step["mutations"].as_array().into_iter().flatten() {
                    writeln!(
                        out,
                        "    {}:{}:{}  {} → {}",
                        string(&row["file"]),
                        row["line"],
                        row["column"],
                        string(&row["from"]),
                        string(&row["to"])
                    )?;
                }
            }
            _ => writeln!(out, "  {} · project", string(&step["id"]))?,
        }
        if let Some(reason) = step["reason"].as_str() {
            writeln!(out, "    {} ({reason})", string(&step["status"]))?;
        }
    }
    Ok(())
}
