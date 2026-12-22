//! Compare scored runs of the exact same edits on the same target sources.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;

const FILE: &str = "tmp/soli-mutation-history.json";
const LOCK: &str = "tmp/soli-mutation-history.lock";
const INVALID: &str = "invalid_mutation_history";
const WRITE: &str = "mutation_history_write_failed";
const LIMIT: usize = 50;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    at: String,
    plan: String,
    // Source order, one character per mutation. No source or test names.
    outcomes: String,
    failed: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    detectors: explain::Detectors,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    schema: u8,
    runs: Vec<Run>,
}

fn signature(root: &Path, plan: &[Mutation]) -> Result<String> {
    let mut hash = Sha256::new();
    let mut last = None;
    for change in plan {
        if last != Some(&change.file) {
            let bytes = fs::read(root.join(&change.file)).map_err(redact("unreadable_file"))?;
            hash.update(Sha256::digest(bytes));
            last = Some(&change.file);
        }
        hash.update(Sha256::digest(change.row().to_string()));
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn load() -> Result<History> {
    reports::validate_files(
        Path::new("tmp"),
        &["soli-mutation-history.json", "soli-mutation-history.lock"],
    )
    .map_err(redact(INVALID))?;
    if !Path::new(FILE).try_exists().map_err(redact(INVALID))? {
        return Ok(History {
            schema: 1,
            runs: Vec::new(),
        });
    }
    let history: History = serde_json::from_slice(&fs::read(FILE).map_err(redact(INVALID))?)
        .map_err(redact(INVALID))?;
    if history.schema != 1
        || history.runs.len() > LIMIT
        || history.runs.iter().any(|r| {
            chrono::DateTime::parse_from_rfc3339(&r.at).is_err()
                || r.plan.len() != 64
                || !r.plan.bytes().all(|b| b.is_ascii_hexdigit())
                || r.detectors.iter().any(|(i, cases)| {
                    r.outcomes.as_bytes().get(*i) != Some(&b'K')
                        || cases.is_empty()
                        || cases.iter().any(|case| !case.valid())
                })
                || r.outcomes.is_empty()
                || !r.outcomes.bytes().all(|b| matches!(b, b'K' | b'S'))
        })
    {
        return Err(INVALID);
    }
    Ok(history)
}

pub(super) fn preflight() -> Result<()> {
    load().map(drop)
}

impl Run {
    fn comparable(&self, other: &Self) -> bool {
        self.plan == other.plan && self.outcomes.len() == other.outcomes.len()
    }

    fn killed(&self) -> usize {
        self.outcomes.bytes().filter(|b| *b == b'K').count()
    }

    fn score(&self) -> f64 {
        self.killed() as f64 * 100.0 / self.outcomes.len() as f64
    }

    fn summary(&self, previous: Option<&Self>) -> Value {
        let delta = previous.map(|p| self.score() - p.score());
        let lost = previous.map(|p| {
            p.outcomes
                .bytes()
                .zip(self.outcomes.bytes())
                .filter(|pair| *pair == (b'K', b'S'))
                .count()
        });
        json!({"at":self.at,"plan":self.plan,"status":if self.failed {"failed"} else {"completed"},
            "selected":self.outcomes.len(),"killed":self.killed(),"score":self.score(),
            "score_delta_pp":delta,"regression":delta.is_some_and(|d| d<0.0),"new_survivors":lost})
    }
}

fn summaries(runs: &[Run]) -> Vec<Value> {
    runs.iter()
        .enumerate()
        .map(|(i, run)| run.summary(runs[i + 1..].iter().find(|old| run.comparable(old))))
        .collect()
}

pub(super) fn read() -> Result<Value> {
    let rows = summaries(&load()?.runs);
    Ok(json!({"schema":1,"scope":"mutation_history","status":"ok","exit":0,"runs":rows}))
}

fn write_lock() -> Result<fs::File> {
    preflight()?;
    fs::create_dir_all("tmp").map_err(redact(WRITE))?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(LOCK)
        .map_err(redact(WRITE))?;
    lock.lock().map_err(redact(WRITE))?;
    Ok(lock)
}

pub(super) fn compare(
    root: &Path,
    plan: &[Mutation],
    report: &mut Value,
    record: bool,
    checks: Checks,
    evidence: Option<&explain::Evidence>,
) -> Result<()> {
    let rows = report["mutations"].as_array().ok_or(INVALID)?;
    let outcomes = rows
        .iter()
        .map(|m| match m["status"].as_str() {
            Some("killed") => Ok('K'),
            Some("survived") => Ok('S'),
            _ => Err(INVALID),
        })
        .collect::<Result<String>>()?;
    let key = signature(root, plan)?;
    // Compare before truncating so even the oldest retained run can serve
    // as a baseline. A read-only check never creates a directory or lock.
    let _lock = record.then(write_lock).transpose()?;
    let mut history = load()?;
    let mut current = Run {
        at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        plan: key,
        outcomes,
        failed: report["exit"] == 1,
        detectors: evidence
            .map(explain::Evidence::detectors)
            .unwrap_or_default(),
    };
    let matching: Vec<_> = history
        .runs
        .iter()
        .filter(|r| current.comparable(r))
        .collect();
    let previous = matching.first().copied();
    let mut lost = 0;
    if let Some(old) = previous.filter(|_| report.get("git_baseline").is_none()) {
        for (i, (a, b)) in old
            .outcomes
            .bytes()
            .zip(current.outcomes.bytes())
            .enumerate()
        {
            if (a, b) == (b'K', b'S') {
                lost += 1;
                report["mutations"][i]["new_survivor"] = json!(true);
            }
        }
    }
    let blocked = checks.apply(
        report,
        previous.map(Run::score),
        previous.is_some_and(|old| current.killed() < old.killed()),
        lost,
        previous.map(|r| r.at.as_str()),
    );
    current.failed |= blocked;
    let mut scores: Vec<_> = matching
        .iter()
        .take(LIMIT - 1)
        .rev()
        .map(|run| run.score())
        .collect();
    scores.push(current.score());
    report["history"] = json!({"latest":current.summary(previous),"scores":scores,
        "recorded":record && !blocked});
    if let Some(evidence) = evidence.filter(|_| report.get("git_baseline").is_none()) {
        evidence.attach(report, previous.map(|old| &old.detectors));
    }
    // A retry of the same regression must still fail.
    if record && !blocked {
        history.runs.insert(0, current);
        history.runs.truncate(LIMIT);
        let mut file = tempfile::NamedTempFile::new_in("tmp").map_err(redact(WRITE))?;
        serde_json::to_writer(&mut file, &history).map_err(redact(WRITE))?;
        file.flush().map_err(redact(WRITE))?;
        file.persist(FILE).map_err(redact(WRITE))?;
    }
    Ok(())
}

pub(super) fn comparison(row: &Value) -> String {
    let Some(delta) = row["score_delta_pp"].as_f64() else {
        return "first comparable run".into();
    };
    let flag = if row["regression"] == true {
        "regression  "
    } else {
        ""
    };
    format!(
        "{flag}{delta:+.2} pp  {} new survivors",
        row["new_survivors"]
    )
}

pub(super) fn display(report: &Value) {
    let rows = report["runs"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if rows.is_empty() {
        println!("No recorded runs. Use soli test --mutation --record to start.");
    }
    for row in rows {
        let id = row["plan"]
            .as_str()
            .and_then(|p| p.get(..8))
            .unwrap_or_default();
        println!(
            "{}  {id}  {:6.2}%  {}/{} killed  {}",
            row["at"].as_str().unwrap_or_default(),
            row["score"].as_f64().unwrap_or_default(),
            row["killed"],
            row["selected"],
            comparison(row)
        );
    }
}
