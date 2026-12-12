//! The job store against a real SoliDB.
//!
//! On SQL a conditional job write is one `UPDATE … WHERE`; on SoliDB it is a
//! read, a check of the claim token, and an `If-Match` write. These tests run
//! that second path, which the SQLite integration tests never reach. 3.3.3
//! shipped with a revision mismatch read as "another worker took the job":
//! the worker's own lease renewal landing between its read and its write made
//! it leave a finished job `running`, to be run again when the lease ran out.
//!
//! Needs a server: `SOLIDB_DRIVER_TEST_HOST=127.0.0.1:6745` (credentials from
//! `SOLIDB_USERNAME` / `SOLIDB_PASSWORD`, `admin`/`admin` by default). Without
//! one the tests skip, or fail under `SOLI_REQUIRE_DB=1` (CI).
#![cfg(feature = "solidb-driver")]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use solilang::interpreter::builtins::model::crud;
use solilang::jobs::{self, claim, store, JobDoc, JobState};

type TestResult = Result<(), String>;

/// One database for the whole binary: the model layer reads its connection
/// settings once. `None` when no server is configured.
fn database() -> Option<&'static str> {
    static DATABASE: OnceLock<Option<String>> = OnceLock::new();
    DATABASE
        .get_or_init(|| {
            let host = match std::env::var("SOLIDB_DRIVER_TEST_HOST") {
                Ok(host) if !host.is_empty() => host,
                _ => return None,
            };
            solilang::install_runtime_hooks();
            let database = format!("soli_jobs_test_{}", std::process::id());
            let user = std::env::var("SOLIDB_USERNAME").unwrap_or_else(|_| "admin".into());
            let pass = std::env::var("SOLIDB_PASSWORD").unwrap_or_else(|_| "admin".into());
            std::env::set_var("SOLIDB_HOST", format!("http://{host}"));
            std::env::set_var("SOLIDB_DATABASE", &database);
            std::env::set_var("SOLIDB_USERNAME", &user);
            std::env::set_var("SOLIDB_PASSWORD", &pass);
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            rt.block_on(async {
                let mut client = soli_solidb::solidb_client::SoliDBClient::connect(&host)
                    .await
                    .ok()?;
                client.auth("_system", &user, &pass).await.ok()?;
                client.create_database(&database).await.ok()?;
                for collection in ["_jobs", "_job_locks"] {
                    client
                        .create_collection(&database, collection, None)
                        .await
                        .ok()?;
                }
                Some(())
            })?;
            Some(database)
        })
        .as_deref()
}

/// The tests claim from one queue table: one at a time, or one would claim
/// the other's job.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn server_or_skip() -> bool {
    if database().is_some() {
        return true;
    }
    solilang::platform::test_skip::skip("solidb", "SOLIDB_DRIVER_TEST_HOST is unset");
    false
}

/// A job enqueued on its own queue and claimed by this process.
fn claimed(queue: &str) -> Result<JobDoc, String> {
    let job = JobDoc::new("NoopJob", serde_json::json!({}), queue, jobs::now_iso());
    store::enqueue(&job)?;
    claim_again(&job.key)
}

/// The claim that picks up `key`, already enqueued.
fn claim_again(key: &str) -> Result<JobDoc, String> {
    claim::claim(64)?
        .into_iter()
        .find(|doc| doc.key == key)
        .ok_or_else(|| format!("job {key} was not claimed"))
}

/// Lease renewals per round in the race test: three before the outcome is
/// written, at most eight during it.
const RENEWALS: i64 = 11;

#[test]
fn a_write_between_the_read_and_the_write_does_not_lose_the_job() -> TestResult {
    if !server_or_skip() {
        return Ok(());
    }
    let _serial = serial();
    // The poller renews the lease of every job in flight while it runs; the
    // renewal and the outcome race on the same row.
    for round in 0..100 {
        let job = claimed(&format!("renewed-{round}"))?;
        let token = job.locked_by.clone().ok_or("a claim writes its token")?;
        let stop = Arc::new(AtomicBool::new(false));
        let renewed = Arc::new(AtomicUsize::new(0));
        let renewer = {
            let (stop, renewed) = (stop.clone(), renewed.clone());
            let (key, token) = (job.key.clone(), token.clone());
            std::thread::spawn(move || -> Result<(), String> {
                let mut lease = 60;
                // Back to back, so that one lands between the outcome's read
                // and its write; each with another deadline, as the poller's
                // renewals have (an identical write keeps the revision). A
                // bounded burst: the outcome waits for the first three, then
                // can lose the race at most eight times, fewer than its
                // tries. The fix must win them all; a single lost race used
                // to drop the job.
                while !stop.load(Ordering::Relaxed) && lease < 60 + RENEWALS {
                    lease += 1;
                    if store::renew_lease(&key, &token, lease)? {
                        renewed.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Ok(())
            })
        };
        // The renewals are under way before the outcome is written.
        let started = std::time::Instant::now();
        while renewed.load(Ordering::Relaxed) < 3 {
            if started.elapsed() > std::time::Duration::from_secs(10) {
                stop.store(true, Ordering::Relaxed);
                renewer.join().map_err(|_| "the renewer panicked")??;
                return Err(format!("round {round}: the lease was never renewed"));
            }
            std::thread::yield_now();
        }
        let completed = store::complete(&job);
        stop.store(true, Ordering::Relaxed);
        renewer.join().map_err(|_| "the renewer panicked")??;

        assert!(
            completed?,
            "round {round}: the holder's outcome was refused"
        );
        let row = store::get(&job.key)?.ok_or("row")?;
        assert_eq!(row.state, JobState::Done, "round {round}");
        assert!(row.locked_by.is_none(), "round {round}: token cleared");
        assert!(row.locked_until.is_none(), "round {round}: lease cleared");
    }
    Ok(())
}

#[test]
fn a_worker_that_lost_its_job_records_nothing_on_solidb() -> TestResult {
    if !server_or_skip() {
        return Ok(());
    }
    let _serial = serial();
    let stale = claimed("lost")?;
    let past = jobs::iso_from_unix(jobs::unix_now() - 60);
    crud::exec_update(
        "_jobs",
        &stale.key,
        serde_json::json!({ "locked_until": past }),
        true,
    )?;
    let current = claim_again(&stale.key)?;
    assert_ne!(
        current.locked_by, stale.locked_by,
        "each claim has its token"
    );

    assert!(
        !store::complete(&stale)?,
        "the stale worker's done is refused"
    );
    assert_eq!(store::fail(&stale, "late")?, store::Failure::NotHeld);
    let row = store::get(&current.key)?.ok_or("row")?;
    assert_eq!(row.state, JobState::Running);
    assert_eq!(row.locked_by, current.locked_by);

    assert_eq!(store::fail(&current, "boom")?, store::Failure::Retrying);
    let row = store::get(&current.key)?.ok_or("row")?;
    assert_eq!(row.state, JobState::Failed);
    assert!(
        row.locked_by.is_none(),
        "a null in the patch clears the token"
    );
    assert!(row.locked_until.is_none(), "and the lease");
    Ok(())
}

#[test]
fn retrying_a_cron_slot_does_not_replace_the_existing_job() -> TestResult {
    if !server_or_skip() {
        return Ok(());
    }
    let _serial = serial();
    let due = "2021-01-01T00:00:00Z";
    store::upsert_cron(
        "retry",
        "0 0 * * * *",
        "MailJob",
        serde_json::json!({}),
        due,
    )?;
    jobs::scheduler::invalidate_due();
    assert_eq!(jobs::scheduler::tick()?, 1);
    let scheduled = || -> Result<Vec<serde_json::Value>, String> {
        Ok(store::list(None)?
            .into_iter()
            .filter(|j| j["cron_name"] == "retry")
            .collect())
    };
    let rows = scheduled()?;
    assert_eq!(rows.len(), 1);
    let key = rows[0]["_key"].as_str().ok_or("missing job ID")?;
    crud::exec_update("_jobs", key, serde_json::json!({"attempts":2}), true)?;
    // Simulate the schedule CAS being lost after the durable insert.
    store::update_cron("retry", serde_json::json!({"next_run_at":due}))?;
    jobs::scheduler::invalidate_due();
    assert_eq!(jobs::scheduler::tick()?, 1);
    let retried = scheduled()?;
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0]["attempts"], 2);
    store::delete_cron("retry")?;
    crud::exec_delete("_jobs", key)?;
    Ok(())
}
