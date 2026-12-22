//! Map the net diff to operator lines in the same snapshot used by the suite.
use super::*;
use std::{collections::BTreeSet, ops::RangeInclusive};

pub(super) struct Scope {
    pub revision: Option<String>,
    previous: tempfile::TempDir,
    originals: BTreeMap<String, String>,
}

impl Scope {
    pub fn load(base: Option<&str>, file: Option<&str>) -> Result<Self> {
        let (revision, changes) = git::changes(base)?;
        let mut originals = BTreeMap::new();
        // Follow each rename once per layer, from worktree back to merge base.
        let mut renames = BTreeMap::new();
        for change in &changes {
            let path = change["file"].as_str().ok_or("invalid_diff")?;
            if let Some(old) = change["from"].as_str().filter(|s| impact::source(s)) {
                renames.insert((change["area"].as_str().ok_or("invalid_diff")?, path), old);
            }
            if !eligible(path) || file.is_some_and(|f| f != path) {
                continue;
            }
            if change["kind"] == "U" {
                return Err("unmerged_index");
            }
            originals.insert(path.to_owned(), path.to_owned());
        }
        let previous = tempfile::tempdir().map_err(redact("no_tempdir"))?;
        if let Some(rev) = revision.as_deref().filter(|_| !originals.is_empty()) {
            for original in originals.values_mut() {
                for area in ["worktree", "index", "base"] {
                    if let Some(old) = renames.get(&(area, original.as_str())) {
                        *original = old.to_string();
                    }
                }
            }
            let paths: BTreeSet<_> = originals.values().map(String::as_str).collect();
            git::snapshot_sources(previous.path(), rev, |p| paths.contains(p))?;
        }
        Ok(Self {
            revision,
            previous,
            originals,
        })
    }

    // None selects the entire file. An empty set skips parsing it.
    pub fn lines(&self, path: &str, current: &Path) -> Result<Option<Vec<RangeInclusive<u32>>>> {
        let Some(original) = self.originals.get(path) else {
            return Ok(Some(Vec::new()));
        };
        let old = self.previous.path().join(original);
        if !old.try_exists().map_err(redact("snapshot_failed"))? {
            return Ok(None);
        }
        let diff = git::diff_files(
            self.previous.path(),
            &old,
            &current.join(path),
            "--unified=0",
        )?;
        match diff.status.code() {
            Some(0) => return Ok(Some(Vec::new())),
            Some(1) => (),
            _ => return Err("diff_failed"),
        }
        let mut ranges = Vec::new();
        // Parse only the new side of hunk headers. A zero count is a deletion.
        for line in diff
            .stdout
            .split(|b| *b == b'\n')
            .filter(|l| l.starts_with(b"@@ "))
        {
            let field = line.split(|b| *b == b' ').nth(2).ok_or("invalid_diff")?;
            let field = std::str::from_utf8(field)
                .map_err(redact("invalid_diff"))?
                .strip_prefix('+')
                .ok_or("invalid_diff")?;
            let (start, count) = field.split_once(',').unwrap_or((field, "1"));
            let start = start.parse::<u32>().map_err(redact("invalid_diff"))?;
            let count = count.parse::<u32>().map_err(redact("invalid_diff"))?;
            if count > 0 {
                ranges.push(start..=start.checked_add(count - 1).ok_or("invalid_diff")?);
            }
        }
        Ok(Some(ranges))
    }
}
