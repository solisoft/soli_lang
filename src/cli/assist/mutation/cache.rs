//! Keep only conclusive outcomes for the latest project snapshot.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

const FILE: &str = "tmp/soli-mutation-cache.json";
const LOCK: &str = "tmp/soli-mutation-cache.lock";
const INVALID: &str = "invalid_mutation_cache";
const WRITE: &str = "mutation_cache_write_failed";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    schema: u8,
    snapshot: String,
    outcomes: BTreeMap<String, bool>,
}

pub(super) struct Cache {
    store: Store,
    keys: Vec<String>,
}

fn digest_file(path: &Path, hash: &mut Sha256) -> Result<()> {
    let mut file = fs::File::open(path).map_err(redact("unreadable_file"))?;
    let mut content = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        if verify::interrupted() {
            return Err("interrupted");
        }
        let n = file.read(&mut buf).map_err(redact("unreadable_file"))?;
        if n == 0 {
            break;
        }
        content.update(&buf[..n]);
    }
    hash.update(content.finalize());
    Ok(())
}

fn fingerprint(root: &Path, expected: &[String]) -> Result<String> {
    let mut hash = Sha256::new();
    digest_file(
        &std::env::current_exe().map_err(redact("missing_binary"))?,
        &mut hash,
    )?;
    digest_file(&verify::database_binary()?, &mut hash)?;
    hash.update(Sha256::digest(json!(expected).to_string()));
    for key in ["PATH", "SystemRoot", "WINDIR", "LANG"] {
        hash.update(Sha256::digest(
            std::env::var_os(key).unwrap_or_default().as_encoded_bytes(),
        ));
    }
    hash_project(root, hash)
}

pub(super) fn hash_project(root: &Path, mut hash: Sha256) -> Result<String> {
    // Fixtures and configuration may affect tests even without a .sl suffix.
    for entry in walkdir::WalkDir::new(root).sort_by_file_name() {
        let entry = entry.map_err(redact("unreadable_file"))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .strip_prefix(root)
            .map_err(redact("invalid_path"))?;
        hash.update(Sha256::digest(path.as_os_str().as_encoded_bytes()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            hash.update(
                entry
                    .metadata()
                    .map_err(redact("unreadable_file"))?
                    .permissions()
                    .mode()
                    .to_le_bytes(),
            );
        }
        digest_file(entry.path(), &mut hash)?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn validate() -> Result<()> {
    for name in ["tmp", FILE, LOCK] {
        let path = Path::new(name);
        if path.is_symlink()
            || (path.try_exists().map_err(redact(INVALID))?
                && !(if name == "tmp" {
                    path.is_dir()
                } else {
                    path.is_file()
                }))
        {
            return Err(INVALID);
        }
    }
    Ok(())
}

impl Store {
    fn read(snapshot: &str) -> Result<Self> {
        validate()?;
        if Path::new(FILE).try_exists().map_err(redact(INVALID))? {
            let bytes = fs::read(FILE).map_err(redact(INVALID))?;
            if let Ok(store) = serde_json::from_slice::<Self>(&bytes) {
                if store.schema == 1
                    && store.snapshot == snapshot
                    && store
                        .outcomes
                        .keys()
                        .all(|k| k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()))
                {
                    return Ok(store);
                }
            }
        }
        Ok(Self {
            schema: 1,
            snapshot: snapshot.into(),
            outcomes: BTreeMap::new(),
        })
    }
}

impl Cache {
    pub fn snapshot(&self) -> &str {
        &self.store.snapshot
    }
    pub fn load(root: &Path, expected: &[String], plan: &[Mutation]) -> Result<Self> {
        let store = Store::read(&fingerprint(root, expected)?)?;
        let keys = plan
            .iter()
            .map(|m| {
                let key = json!([m.file, m.offset, m.from, m.to]);
                format!("{:x}", Sha256::digest(key.to_string()))
            })
            .collect();
        Ok(Self { store, keys })
    }

    pub fn restore(&self, rows: &mut [Value], explain: bool) -> usize {
        let mut hits = 0;
        for (row, key) in rows.iter_mut().zip(&self.keys) {
            // The cache has verdicts only. Replay kills to observe the failing cases.
            let outcome = self
                .store
                .outcomes
                .get(key)
                .filter(|killed| !explain || !**killed);
            row["cached"] = json!(outcome.is_some());
            if let Some(&killed) = outcome {
                row["status"] = json!(if killed { "killed" } else { "survived" });
                row["ms"] = json!(0);
                hits += 1;
            }
        }
        hits
    }

    pub fn save(self, rows: &[Value]) -> Result<()> {
        let mut updates = rows
            .iter()
            .zip(self.keys)
            .filter_map(|(row, key)| {
                if row["cached"] == true {
                    return None;
                }
                match row["status"].as_str()? {
                    "killed" => Some((key, true)),
                    "survived" => Some((key, false)),
                    _ => None,
                }
            })
            .peekable();
        if updates.peek().is_none() {
            return Ok(());
        }
        validate()?;
        fs::create_dir_all("tmp").map_err(redact(WRITE))?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(LOCK)
            .map_err(redact(WRITE))?;
        lock.lock().map_err(redact(WRITE))?;
        // Merge results from concurrent invocations only for the same snapshot.
        let mut store = Store::read(&self.store.snapshot)?;
        store.outcomes.extend(updates);
        let mut tmp = tempfile::NamedTempFile::new_in("tmp").map_err(redact(WRITE))?;
        serde_json::to_writer(&mut tmp, &store).map_err(redact(WRITE))?;
        tmp.flush().map_err(redact(WRITE))?;
        tmp.persist(FILE).map_err(redact(WRITE))?;
        Ok(())
    }
}
