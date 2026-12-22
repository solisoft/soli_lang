//! Measure concrete profiles using the normal CI runner and its local history.
use super::*;
use std::time::Instant;

#[derive(Default)]
struct Options<'a> {
    plan: bool,
    profile: Option<&'a str>,
    samples: Option<usize>,
    base: Option<&'a str>,
    coverage: Option<&'a str>,
}

impl<'a> Options<'a> {
    fn parse(mut args: &[&'a str]) -> Result<Self> {
        let mut options = Self::default();
        let mut calibrate = false;
        while let Some((&flag, tail)) = args.split_first() {
            args = tail;
            match flag {
                "--calibrate" if !calibrate => calibrate = true,
                "--plan" if !options.plan => options.plan = true,
                _ => {
                    let (key, value) = if let Some(pair) = flag.split_once('=') {
                        pair
                    } else {
                        let (&value, tail) = args.split_first().ok_or("invalid_arguments")?;
                        args = tail;
                        (flag, value)
                    };
                    if value.is_empty() || value.starts_with('-') {
                        return Err("invalid_arguments");
                    }
                    match key {
                        "--profile" if options.profile.is_none() => {
                            if !profiles::NAMES.contains(&value) {
                                return Err("invalid_ci_profile");
                            }
                            options.profile = Some(value);
                        }
                        "--samples" if options.samples.is_none() => {
                            options.samples = Some(
                                value
                                    .parse::<usize>()
                                    .ok()
                                    .filter(|n| {
                                        value.bytes().all(|b| b.is_ascii_digit())
                                            && (1..=history::WINDOW).contains(n)
                                    })
                                    .ok_or("invalid_samples")?,
                            );
                        }
                        "--base" if options.base.is_none() => options.base = Some(value),
                        "--coverage-min" if options.coverage.is_none() => {
                            options.coverage = Some(value)
                        }
                        _ => return Err("invalid_arguments"),
                    }
                }
            }
        }
        if !calibrate {
            return Err("invalid_arguments");
        }
        Ok(options)
    }

    fn pass(&self, name: &str, preview: bool) -> Result<Value> {
        let mut args = vec!["--profile", name];
        if let Some(base) = self.base {
            args.extend(["--base", base]);
        }
        if let Some(min) = self.coverage {
            args.extend(["--coverage-min", min]);
        }
        if preview {
            args.extend(["--plan", "--estimate"]);
        } else {
            args.push("--record");
        }
        verify::run(&args, Instant::now(), true, false, None, None)
    }
}

fn summary(run: &Value) -> Value {
    let failures: Vec<_> = run["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| matches!(s["status"].as_str(), Some("failed" | "incomplete")))
        .map(|s| json!({"id":s["id"],"status":s["status"],"reason":s["reason"]}))
        .collect();
    json!({"status":run["status"],"exit":run["exit"],"elapsed_ms":run["elapsed_ms"],
        "selection":run["selection"],"failures":failures})
}

pub(super) fn run(args: &[&str], machine: bool, start: Instant) -> Result<Value> {
    let options = Options::parse(args)?;
    let samples = options.samples.unwrap_or(history::MIN_SAMPLES);
    let names: Vec<_> = profiles::NAMES
        .into_iter()
        .filter(|name| options.profile.is_none_or(|p| p == *name))
        .collect();
    // Validate every requested plan before executing project code or writing history.
    let mut rows = Vec::new();
    for &name in &names {
        let plan = options.pass(name, true)?;
        rows.push(json!({"profile":name,"selection":plan["selection"],
            "test_files":plan["test_plan"]["summary"]["selected_files"].as_u64().unwrap_or_default(),
            "steps":plan["steps"].as_array().into_iter().flatten().map(|s|&s["id"]).collect::<Vec<_>>(),
            "estimate":plan["estimate"]["total"],"runs":[],"verified":0,"status":"planned"}));
    }
    let mut exit = 0;
    let mut recorded = 0;
    if !options.plan {
        for (&name, row) in names.iter().zip(&mut rows) {
            for number in 1..=samples {
                if verify::interrupted() {
                    return Err("interrupted");
                }
                if !machine {
                    eprintln!("Calibrating {name} · {number}/{samples}");
                }
                let run = options.pass(name, false)?;
                recorded += 1;
                row["runs"]
                    .as_array_mut()
                    .ok_or("invalid_test_report")?
                    .push(summary(&run));
                row["status"] = run["status"].clone();
                if verify::interrupted() {
                    return Err("interrupted");
                }
                if run["exit"] != 0 {
                    exit = exit.max(run["exit"].as_i64().unwrap_or(2));
                    break;
                }
                row["verified"] = json!(number);
            }
            // Read back comparable samples, including recordings from previous sessions.
            row["estimate"] = options.pass(name, true)?["estimate"]["total"].take();
        }
    }
    Ok(
        json!({"schema":1,"scope":"ci_calibration","dry_run":options.plan,
        "status":match exit {2=>"incomplete",1=>"failed",_ if options.plan=>"planned",_=>"completed"},
        "exit":exit,"samples_per_profile":samples,"planned_runs":names.len()*samples,
        "recorded_runs":recorded,"profiles":rows,"elapsed_ms":start.elapsed().as_millis()}),
    )
}

pub(super) fn display(report: &Value) {
    println!(
        "CI calibration · {} planned · {} recorded",
        report["planned_runs"], report["recorded_runs"]
    );
    for row in report["profiles"].as_array().into_iter().flatten() {
        let total = &row["estimate"];
        let duration = total["median_ms"].as_u64().map_or_else(
            || "no estimate".into(),
            |ms| {
                format!(
                    "{ms} ms median · {} confidence",
                    total["confidence"].as_str().unwrap_or_default()
                )
            },
        );
        println!(
            "  {} · {} · test files {} · {duration} · n={}",
            row["profile"].as_str().unwrap_or_default(),
            row["status"].as_str().unwrap_or_default(),
            row["test_files"],
            total["samples"]
        );
        for run in row["runs"].as_array().into_iter().flatten() {
            for failure in run["failures"].as_array().into_iter().flatten() {
                println!(
                    "    {} · {}",
                    failure["id"].as_str().unwrap_or_default(),
                    failure["reason"]
                        .as_str()
                        .or(failure["status"].as_str())
                        .unwrap_or_default()
                );
            }
        }
    }
}
