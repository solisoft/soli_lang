//! One running job per concurrency key.
//!
//! `Job.enqueue(handler, args, {"concurrency_key": "scores:#{id}"})`: of the
//! jobs that share a key, one runs at a time, whatever the number of workers
//! and processes on the database. A job claimed while another of its key runs
//! goes back to the queue a little later (`DEFER_SECS`) — not counted as an
//! attempt.
//!
//! The lock is a row of `_job_locks` per key, naming the job that holds it.
//! It is free when that job no longer runs: done, failed, dead, gone, or
//! `running` with a lease past its end (its worker died; the claim takes the
//! job back the same way). So nothing has to release it, and a crashed
//! worker never wedges a key. Taking it is atomic on every store:
//! the row is created with an insert that refuses a taken key, and moved to
//! another job with a compare-and-swap on its `lock_version`.

use super::{JobDoc, JobState, JOBS_COLLECTION};
use crate::interpreter::builtins::model::crud;
use sha2::{Digest, Sha256};

/// Collection/table of the concurrency locks (`_key` = digest of the key).
pub const LOCKS_COLLECTION: &str = "_job_locks";

/// How long a job whose key is taken waits before it is claimed again.
pub const DEFER_SECS: i64 = 2;

/// The row id of a key: a digest, since a key is any text the app chose
/// and a SoliDB `_key` takes only some characters.
fn lock_id(concurrency_key: &str) -> String {
    let digest = Sha256::digest(concurrency_key.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether the job a lock names still holds it.
fn holder_runs(holder: &str, now: &str) -> Result<bool, String> {
    let Some(job) = super::store::get(holder)? else {
        return Ok(false);
    };
    Ok(job.state == JobState::Running
        && job
            .locked_until
            .as_deref()
            .is_some_and(|until| until >= now))
}

fn get_lock(id: &str) -> Result<Option<serde_json::Value>, String> {
    if crate::db::is_sql() {
        return crate::db::sql::get(LOCKS_COLLECTION, id);
    }
    // A missing document is a normal answer here, not an error.
    match crud::exec_get(LOCKS_COLLECTION, id) {
        Ok(doc) if !doc.is_null() => Ok(Some(doc)),
        _ => Ok(None),
    }
}

/// Take the lock of `job`'s key for it. True when the job may run: it has no
/// key, it holds the lock, or the lock was free and is now its own. False
/// when another job of the key is running.
pub fn acquire(job: &JobDoc) -> Result<bool, String> {
    let Some(key) = job.concurrency_key.as_deref() else {
        return Ok(true);
    };
    let id = lock_id(key);
    let now = super::now_iso();
    // Twice at most: a lock created between our read and our insert is read
    // again once.
    for _ in 0..2 {
        let Some(lock) = get_lock(&id)? else {
            let row = serde_json::json!({
                "concurrency_key": key,
                "job": job.key,
                "lock_version": 0,
            });
            match crud::exec_insert_new(LOCKS_COLLECTION, &id, row) {
                Ok(_) => return Ok(true),
                // Someone created it first: decide on what they wrote.
                Err(e) => match get_lock(&id)? {
                    Some(_) => continue,
                    None => return Err(format!("job lock {key}: {e}")),
                },
            }
        };
        let holder = lock.get("job").and_then(|v| v.as_str()).unwrap_or("");
        if holder == job.key {
            // Its own lock: a job taken back after its worker died.
            return Ok(true);
        }
        if !holder.is_empty() && holder_runs(holder, &now)? {
            return Ok(false);
        }
        let expected = crud::lock_version_of(&lock);
        let patch = serde_json::json!({ "job": job.key });
        return match crud::exec_update_locked(LOCKS_COLLECTION, &id, patch, expected)? {
            crud::LockedWrite::Written(_) => Ok(true),
            // Another worker moved it first, to a job that now runs.
            crud::LockedWrite::Stale => Ok(false),
        };
    }
    Ok(false)
}

/// Put back a claimed job whose key is taken: due again in `DEFER_SECS`,
/// its attempt not counted.
pub fn defer(job: &JobDoc) -> Result<(), String> {
    let at = super::unix_now() + DEFER_SECS;
    let patch = serde_json::json!({
        "state": JobState::Pending.as_str(),
        "run_at": super::iso_from_unix(at),
        "attempts": (job.attempts - 1).max(0),
        "locked_by": serde_json::Value::Null,
        "locked_until": serde_json::Value::Null,
    });
    if crate::db::is_sql() {
        crate::db::sql::update(JOBS_COLLECTION, &job.key, patch, true)?;
    } else {
        crud::exec_update(JOBS_COLLECTION, &job.key, patch, true)?;
    }
    super::note_future_run_at(at);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_id_is_a_fixed_digest_of_the_key() {
        let id = lock_id("scores:customer/42 é");
        assert_eq!(id.len(), 64);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()), "{id}");
        assert_eq!(id, lock_id("scores:customer/42 é"));
        assert_ne!(id, lock_id("scores:customer/43 é"));
    }

    #[test]
    fn a_job_without_a_key_never_touches_the_store() {
        let job = JobDoc::new(
            "Free",
            serde_json::json!({}),
            "default",
            super::super::now_iso(),
        );
        assert!(acquire(&job).expect("no key, no lock"));
    }
}
