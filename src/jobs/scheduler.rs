//! Cron evaluation and firing, on Soli's side.
//!
//! Cron definitions live in `_cron_jobs` (one row per name). Every poller tick
//! asks for rows whose `next_run_at` has passed and tries to claim each slot
//! with a compare-and-swap on that very field. Exactly one process wins a given
//! slot, so N app processes sharing a database still fire a schedule once.
//!
//! Expressions are the same six-field form SolidB used (`sec min hour dom mon
//! dow`), evaluated here with the `cron` crate.

use std::str::FromStr;
use std::sync::{Mutex, OnceLock};

use super::{store, JobDoc};
use crate::db;
use crate::interpreter::builtins::model::crud;

/// When the next cron slot falls due, so [`tick`] can skip the read that used
/// to happen on every poller tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CronDue {
    /// Never looked, or invalidated by a declaration — must read.
    Unknown,
    /// No enabled row has a schedule position. A row another process adds
    /// or re-enables is seen at once over the changefeed, else within
    /// [`RECHECK_SECS`].
    Nothing,
    /// Earliest `next_run_at` across enabled rows, Unix seconds.
    At(i64),
}

static CRON_DUE: OnceLock<Mutex<CronDue>> = OnceLock::new();

/// When `_cron_jobs` was last read, Unix seconds.
static LAST_READ: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// How long the cached position is trusted. Another process may add a cron,
/// change its expression or re-enable it (`Cron.schedule` / `Cron.update` on
/// the web process, the worker running them): with no changefeed to say so,
/// this process sees it this long after at most. Trusted for ever, a worker
/// that had cached "nothing" never fired a cron declared after it started.
const RECHECK_SECS: i64 = 30;

fn cron_due() -> &'static Mutex<CronDue> {
    CRON_DUE.get_or_init(|| Mutex::new(CronDue::Unknown))
}

fn set_cron_due(due: CronDue) {
    if let Ok(mut slot) = cron_due().lock() {
        *slot = due;
    }
}

fn get_cron_due() -> CronDue {
    cron_due()
        .lock()
        .map(|slot| *slot)
        .unwrap_or(CronDue::Unknown)
}

/// Forget the cached schedule position, so the next [`tick`] reads again.
///
/// Called when this process declares, changes or removes a cron, and when the
/// changefeed reports another process did: the row may be due sooner than
/// whatever we last saw.
pub fn invalidate_due() {
    set_cron_due(CronDue::Unknown);
}

/// Let the cached position expire now, as [`RECHECK_SECS`] would.
#[cfg(test)]
pub fn expire_cache() {
    LAST_READ.store(0, std::sync::atomic::Ordering::Relaxed);
}

/// When the next cron slot falls due, Unix seconds, if that is known and there
/// is one. The poller folds this into its sleep deadline.
pub fn next_due_unix() -> Option<i64> {
    match get_cron_due() {
        CronDue::At(at) => Some(at),
        CronDue::Unknown | CronDue::Nothing => None,
    }
}

/// Validate a cron expression and return the next firing time after `after`
/// (Unix seconds), as an ISO-8601 UTC string.
pub fn next_run_after(expression: &str, after_unix: i64) -> Result<String, String> {
    occurrence_after(expression, after_unix)?
        .ok_or_else(|| format!("cron expression {expression:?} has no future occurrence"))
}

// A valid finite schedule can end immediately after the slot being fired.
fn occurrence_after(expression: &str, after_unix: i64) -> Result<Option<String>, String> {
    let schedule = cron::Schedule::from_str(expression).map_err(|e| {
        format!(
            "invalid cron expression {expression:?}: {e}. Soli uses six fields \
             (sec min hour day-of-month month day-of-week) — e.g. \"0 0 3 * * *\" \
             for 03:00 daily. The Cron.every/daily_at/hourly/weekly_at builders \
             emit the correct form."
        )
    })?;
    let after = chrono::DateTime::<chrono::Utc>::from_timestamp(after_unix, 0)
        .ok_or_else(|| "cron: timestamp out of range".to_string())?;
    Ok(schedule
        .after(&after)
        .next()
        .map(|next| next.format("%Y-%m-%dT%H:%M:%SZ").to_string()))
}

/// Where a schedule goes after firing its slot at `slot_unix`: the next
/// occurrence after that slot, or — when that one has passed too, the
/// schedule having fallen behind (the app was down, the poller paused) — the
/// first occurrence after `now_unix`. A schedule that missed many slots fires
/// once for all of them and resumes on time, rather than enqueueing a job per
/// missed slot without sleeping: a `*/2` cron left 24 days behind queued about
/// a million jobs and held a core at 100 % (#1355). `None`: a finite
/// schedule with nothing left.
fn next_position(
    expression: &str,
    slot_unix: i64,
    now_unix: i64,
) -> Result<Option<String>, String> {
    match occurrence_after(expression, slot_unix)? {
        Some(next) if parse_iso(&next).is_some_and(|at| at < now_unix) => {
            occurrence_after(expression, now_unix)
        }
        other => Ok(other),
    }
}

/// Validate an expression without computing a schedule position.
pub fn validate(expression: &str) -> Result<(), String> {
    next_run_after(expression, super::unix_now()).map(|_| ())
}

/// Fire every cron row that is due. Returns the number of jobs enqueued by
/// *this* process (rows lost to another process are not counted).
pub fn tick() -> Result<usize, String> {
    let now = super::now_iso();

    // Skip the read entirely when nothing can be due yet. This ran on every
    // poller tick regardless of whether the app had declared a single cron,
    // which was half the idle round-trips a `soli serve` made.
    let fresh =
        super::unix_now() - LAST_READ.load(std::sync::atomic::Ordering::Relaxed) < RECHECK_SECS;
    match get_cron_due() {
        CronDue::Nothing if fresh => return Ok(0),
        CronDue::At(at) if fresh && at > super::unix_now() => return Ok(0),
        _ => {}
    }

    let rows = store::list_crons()?;
    LAST_READ.store(super::unix_now(), std::sync::atomic::Ordering::Relaxed);
    let mut fired = 0usize;
    // Rebuilt as we walk the rows; `Unknown` if any row leaves us unsure.
    let mut earliest: Option<i64> = None;
    let mut certain = true;

    for row in rows {
        if row.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
            continue;
        }
        let Some(name) = row
            .get("name")
            .or_else(|| row.get("_key"))
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let Some(expression) = row.get("cron_expression").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(handler) = row.get("handler").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(next_run_at) = row.get("next_run_at").and_then(|v| v.as_str()) else {
            // No schedule position yet (freshly inserted by another process
            // mid-write): compute one next tick.
            certain = false;
            continue;
        };
        if next_run_at > now.as_str() {
            // Not due. Remember it so the poller can sleep until it is.
            if let Some(at) = parse_iso(next_run_at) {
                earliest = Some(earliest.map_or(at, |e: i64| e.min(at)));
            } else {
                certain = false;
            }
            continue;
        }

        // Advance from the slot we are firing, and past "now" only when the
        // schedule has fallen behind: one job covers every slot it missed.
        let anchor = parse_iso(next_run_at).unwrap_or_else(super::unix_now);
        let following = match next_position(expression, anchor, super::unix_now()) {
            Ok(next) => next,
            Err(e) => {
                // The row stays due and cannot advance. Keep reading every tick
                // rather than caching a position we know is wrong — the
                // expression has to be fixed, and the fix invalidates anyway.
                eprintln!("[cron] {name}: {e}");
                certain = false;
                continue;
            }
        };

        // Record the advanced position before the CAS, not after: losing the
        // race means another process moved this row to the same slot, and
        // skipping it here would let us sleep past that occurrence.
        let patch = if let Some(following) = following {
            if let Some(at) = parse_iso(&following) {
                earliest = Some(earliest.map_or(at, |e: i64| e.min(at)));
            } else {
                certain = false;
            }
            serde_json::json!({"last_run_at": now, "next_run_at": following})
        } else {
            // Clear the CAS position as well as disabling the schedule.
            serde_json::json!({"last_run_at": now, "next_run_at": null, "enabled": false})
        };
        let args = row.get("args").cloned().unwrap_or(serde_json::json!({}));
        let mut job = JobDoc::new(handler, args, &super::config().default_queue, now.clone());
        job.cron_name = Some(name.to_string());
        // One run of a schedule at a time: a run that outlasts the interval
        // would otherwise overlap the next, on another worker or process,
        // and the older one could write its result over the newer.
        job.concurrency_key = Some(format!("cron:{name}"));
        if fire_slot(name, next_run_at, &row, patch, job)? {
            fired += 1;
        }
    }

    set_cron_due(match (certain, earliest) {
        (false, _) => CronDue::Unknown,
        (true, Some(at)) => CronDue::At(at),
        (true, None) => CronDue::Nothing,
    });

    Ok(fired)
}

// The job payload comes from the poll snapshot. A fresh revision may
// still have the same timestamp after a disable or a handler change.
fn same_active_slot(
    listed: &serde_json::Value,
    current: &serde_json::Value,
    expected: &str,
) -> bool {
    current.get("enabled").and_then(|v| v.as_bool()) != Some(false)
        && current.get("next_run_at").and_then(|v| v.as_str()) == Some(expected)
        && listed
            .get("_rev")
            .is_none_or(|rev| current.get("_rev") == Some(rev))
}

/// Persist one job per occurrence, even if a worker retries after a crash.
fn fire_slot(
    name: &str,
    expected_next_run_at: &str,
    listed: &serde_json::Value,
    patch: serde_json::Value,
    mut job: JobDoc,
) -> Result<bool, String> {
    if db::is_sql() {
        return store::fire_sql_slot(name, expected_next_run_at, patch, &job);
    }
    // SoliDB: If-Match CAS on the row's _rev. A mismatch means another process
    // updated the row first, i.e. it won this slot.
    let Some(current) = store::get_cron(name)? else {
        return Ok(false);
    };
    // Re-check under the read we are about to CAS on: if the position already
    // moved, someone else fired this slot.
    if !same_active_slot(listed, &current, expected_next_run_at) {
        return Ok(false);
    }
    // SoliDB's HTTP CAS covers a single document. Insert first with a
    // stable key so competing pollers and retries cannot reset a running job.
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{name}\0{expected_next_run_at}"));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    job.key = uuid::Uuid::from_bytes(bytes).to_string();
    match crud::exec_insert_new(super::JOBS_COLLECTION, &job.key, job.to_json()?) {
        Ok(_) => super::wake::notify(),
        Err(e) => {
            if store::get(&job.key)?.and_then(|j| j.cron_name).as_deref() != Some(name) {
                return Err(e);
            }
        }
    }
    let Some(rev) = current.get("_rev").and_then(|v| v.as_str()) else {
        // No _rev to guard with — fall back to a plain update. Single-process
        // dev setups behave correctly; multi-process needs a versioned store.
        store::update_cron(name, patch)?;
        return Ok(true);
    };
    match crud::exec_update_if_match(super::CRON_COLLECTION, name, patch, rev) {
        Ok(_) => Ok(true),
        Err(e) if crud::is_rev_mismatch_error(&e) => Ok(false),
        Err(e) => Err(format!("cron slot CAS failed for {name}: {e}")),
    }
}

/// Register (or refresh) a cron definition, computing its first firing time.
pub fn upsert(
    name: &str,
    expression: &str,
    handler: &str,
    args: serde_json::Value,
) -> Result<String, String> {
    validate(expression)?;
    let next = next_run_after(expression, super::unix_now())?;
    let id = store::upsert_cron(name, expression, handler, args, &next)?;
    // The new row may fall due sooner than whatever we last cached, and the
    // poller may be part-way through a long backstop sleep.
    invalidate_due();
    super::wake::notify();
    Ok(id)
}

/// Parse one of our own fixed-width ISO stamps back to Unix seconds.
fn parse_iso(value: &str) -> Option<i64> {
    super::parse_iso_secs(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_or_disabled_solidb_cron_is_not_claimed() {
        let row = serde_json::json!({"next_run_at":"due", "_rev":"first", "enabled":true});
        assert!(same_active_slot(&row, &row, "due"));
        let mut current = row.clone();
        current["enabled"] = false.into();
        assert!(!same_active_slot(&row, &current, "due"));
        current["enabled"] = true.into();
        current["_rev"] = "changed".into();
        assert!(!same_active_slot(&row, &current, "due"));
        assert!(!same_active_slot(&row, &row, "next"));
    }

    #[test]
    fn six_field_expressions_are_accepted() {
        // The forms the Cron.* builders emit.
        for expr in [
            "0 */5 * * * *",
            "0 0 3 * * *",
            "0 0 * * * *",
            "0 0 9 * * Mon",
            "0 0 0 */2 * *",
        ] {
            assert!(validate(expr).is_ok(), "{expr} should be valid");
        }
    }

    #[test]
    fn five_field_unix_expressions_are_rejected_with_guidance() {
        // Users copying crontab lines get told what shape Soli wants.
        let err = validate("*/5 * * * *").expect_err("5-field must be rejected");
        assert!(err.contains("six fields"), "{err}");
        assert!(err.contains("Cron.every"), "{err}");
    }

    #[test]
    fn next_run_advances_and_is_fixed_width() {
        // 03:00 daily, evaluated from a known instant (2021-01-01T00:00:00Z).
        let base = 1_609_459_200;
        let next = next_run_after("0 0 3 * * *", base).unwrap();
        assert_eq!(next, "2021-01-01T03:00:00Z");
        // Firing from that slot yields the following day, never the same slot.
        let following = next_run_after("0 0 3 * * *", parse_iso(&next).unwrap()).unwrap();
        assert_eq!(following, "2021-01-02T03:00:00Z");
    }

    #[test]
    fn a_schedule_behind_fires_once_and_resumes_after_now() {
        // `*/2` seconds, last fired 24 days ago (#1355).
        let slot = 1_609_459_200;
        let now = slot + 24 * 86_400 + 1;
        let next = next_position("*/2 * * * * *", slot, now).unwrap().unwrap();
        assert!(parse_iso(&next).unwrap() > now, "{next}");
        assert_eq!(parse_iso(&next).unwrap() - now, 1);
    }

    #[test]
    fn a_schedule_on_time_steps_from_its_slot() {
        // Fired at its slot, polled a second later: the next slot is still
        // ahead, so nothing is skipped.
        let slot = 1_609_459_200;
        let next = next_position("0 * * * * *", slot, slot + 1).unwrap();
        assert_eq!(next.as_deref(), Some("2021-01-01T00:01:00Z"));
        // Exactly due again at the next slot: that slot is not skipped either.
        let at_next = next_position("0 * * * * *", slot, slot + 59).unwrap();
        assert_eq!(at_next.as_deref(), Some("2021-01-01T00:01:00Z"));
    }

    #[test]
    fn a_finite_schedule_behind_ends_after_one_run() {
        // 2021-01-01 03:00, a single year: two years later nothing is left.
        let slot = 1_609_470_000;
        let now = slot + 2 * 366 * 86_400;
        assert_eq!(next_position("0 0 3 1 1 * 2021", slot, now).unwrap(), None);
    }

    #[test]
    fn every_minute_schedule_steps_one_minute() {
        let base = 1_609_459_200; // midnight
        let next = next_run_after("0 * * * * *", base).unwrap();
        assert_eq!(next, "2021-01-01T00:01:00Z");
    }

    #[test]
    fn iso_round_trips_through_parse() {
        let stamp = super::super::iso_from_unix(1_609_459_200);
        assert_eq!(parse_iso(&stamp), Some(1_609_459_200));
        assert_eq!(parse_iso("not-a-date"), None);
    }
}
