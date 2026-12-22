//! Versioned, project-local checkpoints. Only store typed verdicts, never
//! source, test names, commands, or generated assertions.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::sync::Mutex;

const FILE: &str = "soli-mutation-resume.json";
const LOCK: &str = "soli-mutation-resume.lock";
const WRITE: &str = "resume_write_failed";

#[derive(Serialize, Deserialize, Clone, Copy)]
enum Check {
    Verified,
    OriginalFailed,
    MutantPassed,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    schema: u8,
    fingerprint: String,
    checks: BTreeMap<usize, Check>,
    replays: BTreeMap<String, Vec<Option<bool>>>,
}

#[derive(Default)]
struct State {
    store: Store,
    matched: bool,
    checks: usize,
    replays: usize,
    proposals: usize,
}

#[derive(Default)]
pub(super) struct Checkpoint(Mutex<State>);

fn validate() -> Result<()> {
    reports::validate_files(Path::new("tmp"), &[FILE, LOCK])
}

pub(super) fn lock() -> Result<fs::File> {
    validate()?;
    fs::create_dir_all("tmp").map_err(redact(WRITE))?;
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(Path::new("tmp").join(LOCK))
        .map_err(redact(WRITE))?;
    file.try_lock().map_err(redact("resume_busy"))?;
    Ok(file)
}

impl State {
    fn save(&self) -> Result<()> {
        validate()?;
        let mut file = tempfile::NamedTempFile::new_in("tmp").map_err(redact(WRITE))?;
        serde_json::to_writer(&mut file, &self.store).map_err(redact(WRITE))?;
        file.flush().map_err(redact(WRITE))?;
        file.persist(Path::new("tmp").join(FILE))
            .map_err(redact(WRITE))?;
        Ok(())
    }
}

impl Checkpoint {
    fn state(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        self.0.lock().map_err(redact("resume_unavailable"))
    }

    pub fn reset(&self) -> Result<()> {
        *self.state()? = State::default();
        Ok(())
    }

    pub fn load(&self, snapshot: &str, plan: &[Mutation]) -> Result<()> {
        let mut digest = Sha256::new();
        digest.update(snapshot.as_bytes());
        for change in plan {
            digest.update(change.row().to_string());
        }
        let fingerprint = format!("{:x}", digest.finalize());
        let path = Path::new("tmp").join(FILE);
        let mut state = self.state()?;
        validate()?;
        if path.try_exists().map_err(redact("resume_read_failed"))? {
            let bytes = fs::read(path).map_err(redact("resume_read_failed"))?;
            if let Ok(store) = serde_json::from_slice::<Store>(&bytes) {
                if store.schema == 1
                    && store.fingerprint == fingerprint
                    && store.checks.keys().all(|i| *i < plan.len())
                    && store.replays.iter().all(|(k, v)| {
                        k.len() == 64
                            && k.bytes().all(|c| c.is_ascii_hexdigit())
                            && v.len() == plan.len()
                    })
                {
                    state.store = store;
                    state.matched = true;
                    return Ok(());
                }
            }
        }
        state.store = Store {
            schema: 1,
            fingerprint,
            ..Default::default()
        };
        state.save()
    }

    pub fn restore_checks(&self, rows: &mut [Value]) -> Result<()> {
        let mut state = self.state()?;
        for (i, row) in rows.iter_mut().enumerate() {
            if !row["suggestion"]["assertion"].is_string() {
                continue;
            }
            if let Some(check) = state.store.checks.get(&i) {
                row["suggestion"]["verification"] = match check {
                    Check::Verified => json!({"status":"verified"}),
                    Check::OriginalFailed => {
                        json!({"status":"rejected","reason":"original_failed"})
                    }
                    Check::MutantPassed => json!({"status":"rejected","reason":"mutant_passed"}),
                };
                state.checks += 1;
            }
        }
        Ok(())
    }

    pub fn save_checks(&self, rows: &[Value]) -> Result<()> {
        let mut state = self.state()?;
        for (i, row) in rows.iter().enumerate() {
            let check = &row["suggestion"]["verification"];
            let result = match (check["status"].as_str(), check["reason"].as_str()) {
                (Some("verified"), _) => Check::Verified,
                (Some("rejected"), Some("original_failed")) => Check::OriginalFailed,
                (Some("rejected"), Some("mutant_passed")) => Check::MutantPassed,
                _ => continue,
            };
            state.store.checks.insert(i, result);
        }
        state.save()
    }

    pub fn restore_replay(&self, key: &str, rows: &mut [Value]) -> Result<bool> {
        let mut state = self.state()?;
        let Some(saved) = state.store.replays.get(key) else {
            return Ok(false);
        };
        let mut hits = 0;
        for (row, verdict) in rows.iter_mut().zip(saved) {
            if let Some(killed) = verdict {
                row["status"] = json!(if *killed { "killed" } else { "survived" });
                hits += 1;
            }
        }
        state.replays += hits;
        let complete = hits == rows.len();
        state.proposals += usize::from(complete);
        Ok(complete)
    }

    pub fn save_replay(&self, key: String, rows: &[Value]) -> Result<()> {
        let mut state = self.state()?;
        let outcomes = rows
            .iter()
            .map(|row| match row["status"].as_str() {
                Some("killed") => Some(true),
                Some("survived") => Some(false),
                _ => None,
            })
            .collect();
        state.store.replays.insert(key, outcomes);
        state.save()
    }

    pub fn summary(&self) -> Result<Value> {
        let s = self.state()?;
        Ok(
            json!({"matched":s.matched,"verifications":s.checks,"replays":s.replays,"proposals":s.proposals}),
        )
    }
}

pub(super) fn key(source: &str) -> String {
    format!("{:x}", Sha256::digest(source.as_bytes()))
}
