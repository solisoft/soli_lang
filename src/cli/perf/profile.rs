//! Analyze a Soli speedscope export without running the profiled code.
use super::Options;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Read};

#[derive(Deserialize)]
struct Export {
    shared: Shared,
    profiles: [Samples; 1],
}
#[derive(Deserialize)]
struct Shared {
    frames: Vec<Frame>,
}
#[derive(Deserialize, Serialize, Eq, PartialEq, Ord, PartialOrd)]
struct Frame {
    name: String,
    file: Option<String>,
    line: Option<u32>,
}
#[derive(Deserialize)]
struct Samples {
    #[serde(rename = "type")]
    kind: String,
    name: String,
    unit: String,
    samples: Vec<Vec<usize>>,
    weights: Vec<f64>,
}

#[derive(Default, Serialize)]
struct Cost {
    self_cost: f64,
    inclusive: f64,
}
struct Profile {
    name: String,
    unit: String,
    total: f64,
    functions: BTreeMap<Frame, Cost>,
}

fn valid(text: &str) -> bool {
    !text.is_empty() && text.len() <= 4096 && !text.chars().any(char::is_control)
}

fn load(path: &str) -> Result<Profile, String> {
    const MAX: u64 = 32 * 1024 * 1024;
    let input: Box<dyn Read> = if path == "-" {
        Box::new(std::io::stdin().lock())
    } else {
        Box::new(std::fs::File::open(path).map_err(|e| format!("cannot open profile: {e}"))?)
    };
    let mut bytes = Vec::new();
    input
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read profile")?;
    if bytes.len() as u64 > MAX {
        return Err("profile exceeds 32 MiB".into());
    }
    let Export {
        shared,
        profiles: [p],
    } = serde_json::from_slice(&bytes).map_err(|error| {
        format!("expected one Soli speedscope JSON profile ({error}). Capture with --profile-out run.json")
    })?;
    if p.kind != "sampled"
        || !matches!(p.unit.as_str(), "milliseconds" | "bytes")
        || !valid(&p.name)
        || p.samples.len() != p.weights.len()
    {
        return Err("invalid sampled profile or unsupported unit".into());
    }
    let mut costs: Vec<Cost> = shared.frames.iter().map(|_| Cost::default()).collect();
    // Mark each function once per stack, even in deep recursion.
    let mut seen = vec![None; costs.len()];
    let mut total = 0.;
    for (index, (stack, weight)) in p.samples.iter().zip(p.weights).enumerate() {
        total += weight;
        if weight < 0. || !total.is_finite() || (p.unit == "bytes" && weight.fract() != 0.) {
            return Err("invalid profile weight".into());
        }
        for &id in stack {
            let cost = costs.get_mut(id).ok_or("invalid profile frame index")?;
            if seen[id] != Some(index) {
                cost.inclusive += weight;
                seen[id] = Some(index);
            }
        }
        let leaf = *stack.last().ok_or("empty profile stack")?;
        costs[leaf].self_cost += weight;
    }
    if total == 0. {
        return Err("empty profile. Run a longer workload".into());
    }
    let mut functions = BTreeMap::new();
    for (frame, cost) in shared.frames.into_iter().zip(costs) {
        if !valid(&frame.name) || frame.file.as_ref().is_some_and(|s| !valid(s)) {
            return Err("invalid profile frame".into());
        }
        if cost.inclusive > 0. && functions.insert(frame, cost).is_some() {
            return Err("duplicate profile frame".into());
        }
    }
    Ok(Profile {
        name: p.name,
        unit: p.unit,
        total,
        functions,
    })
}

#[derive(Serialize)]
struct Row<'a> {
    #[serde(flatten)]
    frame: &'a Frame,
    #[serde(flatten)]
    cost: &'a Cost,
    self_pct: f64,
    previous_self: Option<f64>,
    self_delta: Option<f64>,
    regression: bool,
}

#[derive(Serialize)]
struct Report<'a> {
    name: &'a str,
    unit: &'a str,
    total: f64,
    previous_total: Option<f64>,
    total_regression: bool,
    matched: usize,
    removed: usize,
    functions: Vec<Row<'a>>,
}

// A line shift alone should not break a match. For overloaded names and
// lambdas in the same file require the line as well.
type NameIndex<'a> = BTreeMap<(&'a str, Option<&'a str>), Option<&'a Cost>>;
fn names(p: &Profile) -> NameIndex<'_> {
    let mut index = BTreeMap::new();
    for (frame, cost) in &p.functions {
        index
            .entry((frame.name.as_str(), frame.file.as_deref()))
            .and_modify(|cost| *cost = None)
            .or_insert(Some(cost));
    }
    index
}

pub(super) fn run(options: &Options, path: &str) -> Result<bool, String> {
    let current = load(path)?;
    let before = options.compare.as_deref().map(load).transpose()?;
    if before
        .as_ref()
        .is_some_and(|b| b.name != current.name || b.unit != current.unit)
    {
        return Err("profiles must have the same workload name and unit".into());
    }
    let absolute = match current.unit.as_str() {
        "bytes" if options.regression_ms.is_none() => options.regression_bytes.unwrap_or(65536),
        "milliseconds" if options.regression_bytes.is_none() => options.regression_ms.unwrap_or(10),
        _ => return Err("regression threshold does not match profile unit".into()),
    };
    let pct = options.regression_pct.unwrap_or(20);
    let regressed = |old: f64, new: f64| {
        new - old >= f64::from(absolute) && new - old >= old * (f64::from(pct) / 100.)
    };
    let old_names = before.as_ref().map(names).unwrap_or_default();
    let current_names = names(&current);
    let mut functions = Vec::new();
    let mut matched = 0;
    for (frame, cost) in &current.functions {
        let key = (frame.name.as_str(), frame.file.as_deref());
        let old = before
            .as_ref()
            .and_then(|b| b.functions.get(frame))
            .or_else(|| {
                current_names.get(&key)?.as_ref()?;
                *old_names.get(&key)?
            });
        let previous_self = old.map(|c| c.self_cost);
        matched += usize::from(old.is_some());
        functions.push(Row {
            frame,
            cost,
            self_pct: cost.self_cost / current.total * 100.,
            previous_self,
            self_delta: previous_self.map(|v| cost.self_cost - v),
            regression: previous_self.is_some_and(|v| regressed(v, cost.self_cost)),
        });
    }
    functions.sort_by(|a, b| {
        b.regression
            .cmp(&a.regression)
            .then(b.cost.self_cost.total_cmp(&a.cost.self_cost))
            .then(b.cost.inclusive.total_cmp(&a.cost.inclusive))
    });
    let report = Report {
        name: &current.name,
        unit: &current.unit,
        total: current.total,
        previous_total: before.as_ref().map(|b| b.total),
        total_regression: before
            .as_ref()
            .is_some_and(|b| regressed(b.total, current.total)),
        matched,
        removed: before.as_ref().map_or(0, |b| b.functions.len() - matched),
        functions,
    };
    if options.json {
        println!(
            "{}",
            serde_json::to_string(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "{}  {:.2} {} ({})",
            report.name,
            report.total,
            report.unit,
            if report.unit == "bytes" {
                "allocated"
            } else {
                "sampled wall time"
            }
        );
        if let Some(old) = report.previous_total {
            println!(
                "Previous {old:.2}  matched={} new={} removed={}{}",
                matched,
                report.functions.len() - matched,
                report.removed,
                if report.total_regression {
                    "  TOTAL REGRESSION"
                } else {
                    ""
                }
            );
            if matched == 0 {
                println!("No matching functions");
            }
        }
        println!("       self   inclusive    self %   self delta  function");
        for row in report.functions.iter().take(20) {
            let delta = row
                .self_delta
                .map(|d| format!("{d:+.2}"))
                .unwrap_or_else(|| "-".into());
            print!(
                "{:11.2} {:11.2} {:9.2} {delta:>12}  {}",
                row.cost.self_cost, row.cost.inclusive, row.self_pct, row.frame.name
            );
            if let Some(file) = &row.frame.file {
                print!(" ({file}");
                if let Some(line) = row.frame.line {
                    print!(":{line}");
                }
                print!(")");
            }
            println!("{}", if row.regression { "  REGRESSION" } else { "" });
        }
        if report.functions.len() > 20 {
            println!("Use --json for all functions.");
        }
    }
    Ok(options.ci
        && (matched == 0
            || report.total_regression
            || report.functions.iter().any(|r| r.regression)))
}
