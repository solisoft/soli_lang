//! Cross-module DB integration tests (SQLite + jobs + query_log + dev_bar +
//! model validation + durable-write tripwire) that exercise `soli-db` together
//! with `solilang`'s runtime hooks.

#![cfg(feature = "sqlite")]

use std::collections::HashMap;

use crate::db::registry::{
    clear_registry_override, registry_test_lock, set_registry_for_tests, ConnectionRegistry,
    ConnectionSpec,
};
use crate::db::sqlite::{
    count, ensure_doc_index, ensure_table, get, insert, insert_many, list_index_names, select,
};
use crate::db::{Adapter, ListQuery};

fn with_sqlite<F: FnOnce()>(label: &str, f: F) {
    super::install_hooks();
    let _g = registry_test_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(format!("{label}.sqlite3"));
    let url = format!("sqlite://{}", path.display());

    let mut connections = HashMap::new();
    connections.insert(
        "primary".into(),
        ConnectionSpec {
            name: "primary".into(),
            adapter: Adapter::Sqlite,
            url: Some(url),
            solidb_host: None,
            solidb_database: None,
            solidb_username: None,
            solidb_password: None,
            solidb_api_key: None,
            pool_size: Some(4),
            replicas: Vec::new(),
            replica_delay: None,
        },
    );
    struct ClearOnDrop;
    impl Drop for ClearOnDrop {
        fn drop(&mut self) {
            clear_registry_override();
        }
    }
    set_registry_for_tests(ConnectionRegistry {
        default: "primary".into(),
        connections,
        from_file: false,
    });
    let _clear = ClearOnDrop;
    f();
}

fn list_query(table: &str, eq: &[(&str, serde_json::Value)]) -> ListQuery {
    use crate::db::sql_compile::SoftDeleteMode;
    use std::collections::BTreeMap;
    let mut eq_filters = BTreeMap::new();
    let mut clauses = Vec::new();
    for (field, value) in eq {
        eq_filters.insert((*field).to_string(), value.clone());
        clauses.push(format!("doc.{field} == @{field}"));
    }
    ListQuery {
        table: table.into(),
        eq_filters,
        hash_filter: None,
        filter_sdbql: if clauses.is_empty() {
            None
        } else {
            Some(clauses.join(" AND "))
        },
        having: None,
        exists_filters: Vec::new(),
        soft_delete: SoftDeleteMode::Default,
        is_soft_delete_model: false,
        order_field: None,
        order_desc: false,
        order_more: Vec::new(),
        limit: None,
        offset: None,
    }
}

#[test]
fn enqueuing_a_job_indexes_the_queue_table() {
    with_sqlite("jobs-index", || {
        // Other tests enqueue under the same connection name, on their own
        // database: the once-per-process memo would skip this one.
        crate::jobs::store::forget_indexed();
        let job = crate::jobs::JobDoc::new(
            "TestJob",
            serde_json::json!({}),
            "default",
            crate::jobs::now_iso(),
        );
        crate::jobs::store::enqueue(&job).expect("enqueue");

        let indexes = list_index_names("_jobs").expect("indexes");
        for field in ["state", "run_at", "priority"] {
            let expected = format!("idx__jobs_{field}");
            assert!(
                indexes.contains(&expected),
                "the claim query filters/orders on {field}; indexes: {indexes:?}"
            );
        }
    });
}

#[test]
fn the_overview_sees_past_the_queue_history() {
    with_sqlite("jobs-attention", || {
        use crate::jobs::{iso_from_unix, unix_now};
        let now = unix_now();
        let row = |key: String, state: &str, run_at: i64, finished_at: Option<i64>| {
            (
                key.clone(),
                serde_json::json!({
                    "_key": key,
                    "handler": "MailJob",
                    "queue": "default",
                    "state": state,
                    "run_at": iso_from_unix(run_at),
                    "finished_at": finished_at.map(iso_from_unix),
                    "attempts": 3,
                    "max_retries": 2,
                }),
            )
        };
        let mut rows: Vec<(String, serde_json::Value)> = (0..600)
            .map(|i| {
                let at = now - 6 * 86_400 + i;
                row(format!("done-{i}"), "done", at, Some(at + 1))
            })
            .collect();
        rows.push(row(
            "old-dead".into(),
            "dead",
            now - 3 * 86_400,
            Some(now - 3 * 86_400),
        ));
        rows.push(row("fresh-dead".into(), "dead", now - 120, Some(now - 60)));
        rows.push(row("waiting".into(), "pending", now - 2400, None));
        rows.push(row("later".into(), "scheduled", now + 3600, None));
        ensure_table("_jobs").expect("table");
        insert_many("_jobs", &rows).expect("rows");

        let window = crate::jobs::store::list(None).expect("list");
        assert_eq!(window.len(), 500);
        assert!(window.iter().all(|r| r["state"] == "done"));

        let seen =
            crate::jobs::store::attention(&iso_from_unix(now), &iso_from_unix(now - 86_400), 500)
                .expect("attention");
        let keys = |rows: &[serde_json::Value]| -> Vec<String> {
            rows.iter()
                .map(|r| r["_key"].as_str().unwrap_or("").to_string())
                .collect()
        };
        assert_eq!(keys(&seen.open), ["waiting", "later"]);
        assert_eq!(keys(&seen.dead), ["fresh-dead"]);
        assert_eq!(seen.due, 1);
        assert_eq!(seen.dead_since, 1);
    });
}

#[test]
fn a_duplicate_reads_as_a_field_error_not_driver_text() {
    with_sqlite("constraint-model", || {
        let table = "accounts";
        ensure_table(table).expect("table");
        ensure_doc_index(table, &["email".to_string()], "idx_accounts_email", true).expect("index");
        insert(table, Some("a"), serde_json::json!({ "email": "a@b.c" })).expect("insert");

        let err = insert(table, Some("b"), serde_json::json!({ "email": "a@b.c" }))
            .expect_err("duplicate");

        use crate::interpreter::builtins::model::validation::{
            build_constraint_errors, is_unique_violation,
        };
        assert!(is_unique_violation(&err), "{err}");
        let errors = build_constraint_errors(&err).expect("field errors");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].field, "email");
        assert_eq!(errors[0].message, "has already been taken");
    });
}

#[test]
fn queries_reach_the_dev_query_log() {
    use crate::interpreter::builtins::model::query_log;

    with_sqlite("query-log", || {
        let table = "posts";
        ensure_table(table).expect("table");
        insert(table, Some("a"), serde_json::json!({ "status": "open" })).expect("insert");

        query_log::set_enabled(true);
        query_log::clear();

        let filter = list_query(table, &[("status", serde_json::json!("open"))]);
        select(&filter).expect("select");
        count(&filter).expect("count");

        let logged = query_log::snapshot();
        query_log::set_enabled(false);

        assert!(
            logged.len() >= 2,
            "both statements should be logged, got {}",
            logged.len()
        );
        let select_entry = logged
            .iter()
            .find(|entry| entry.query.starts_with("SELECT doc"))
            .expect("the SELECT is logged with its real SQL");
        assert!(
            select_entry.query.contains("(doc ->> '$.status')"),
            "{}",
            select_entry.query
        );
        let binds = select_entry.bind_vars.as_ref().expect("binds are captured");
        assert_eq!(binds["1"], serde_json::json!("open"));
        assert!(select_entry.duration_ms >= 0.0);
        assert!(logged.iter().any(|e| e.query.contains("COUNT(*)")));
    });
}

#[test]
fn a_repeated_query_is_detectable_as_an_n_plus_one() {
    use crate::interpreter::builtins::model::query_log;

    with_sqlite("query-log-n1", || {
        let table = "posts";
        ensure_table(table).expect("table");
        for key in ["a", "b", "c", "d"] {
            insert(table, Some(key), serde_json::json!({ "status": "open" })).expect("insert");
        }

        query_log::set_enabled(true);
        query_log::clear();
        for key in ["a", "b", "c", "d"] {
            get(table, key).expect("get");
        }
        let logged = query_log::snapshot();
        query_log::set_enabled(false);

        let groups = crate::serve::dev_bar::detect_n_plus_one(&logged, 3);
        assert!(
            !groups.is_empty(),
            "four identical lookups must register as an N+1; logged: {:?}",
            logged.iter().map(|e| &e.query).collect::<Vec<_>>()
        );
        let (_, count, _total_us) = &groups[0];
        assert!(*count >= 4, "expected at least 4 repeats, got {count}");
    });
}

#[test]
fn every_facade_write_arms_the_durable_write_tripwire() {
    use crate::interpreter::builtins::model::crud::{clear_durable_commit, had_durable_commit};

    with_sqlite("tripwire", || {
        let table = "counters";
        ensure_table(table).expect("table");
        let wrote = |what: &str, run: &dyn Fn()| {
            clear_durable_commit();
            run();
            assert!(had_durable_commit(), "{what} must arm the tripwire");
        };
        wrote("insert", &|| {
            crate::db::sql::insert(table, Some("c"), serde_json::json!({ "hits": 0 }))
                .expect("insert");
        });
        wrote("increment_field", &|| {
            let hits = crate::db::sql::increment_field(table, "c", "hits", 1).expect("bump");
            assert_eq!(hits, Some(1.into()));
        });
        wrote("update", &|| {
            crate::db::sql::update(table, "c", serde_json::json!({ "hits": 5 }), true)
                .expect("update");
        });
        wrote("insert_new", &|| {
            crate::db::sql::insert_new(table, "d", serde_json::json!({ "hits": 0 }))
                .expect("insert_new");
        });
        wrote("delete", &|| {
            crate::db::sql::delete(table, "d").expect("delete");
        });
        wrote("execute_raw", &|| {
            crate::db::sql::execute_raw("DELETE FROM counters WHERE 1 = 0").expect("execute_raw");
        });

        clear_durable_commit();
        crate::db::sql::get(table, "c").expect("get");
        crate::db::sql::count(&list_query(table, &[])).expect("count");
        assert!(!had_durable_commit(), "a read must not arm the tripwire");
    });
}

/// The model-level counter path stays atomic under concurrency: this is what
/// `instance.increment`, `decrement` and counter caches call. The adapter's own
/// test in soli-db (`concurrent_increments_do_not_lose_counts`) calls
/// `increment_field` directly, so a `cas_field_delta` that went back to a
/// read-modify-write would pass there and only fail here.
#[test]
fn model_counter_increments_survive_concurrency() {
    use crate::interpreter::builtins::model::crud::cas_field_delta;
    const THREADS: i64 = 8;
    const PER_THREAD: i64 = 25;

    with_sqlite("model-increment", || {
        let table = "counters";
        ensure_table(table).expect("table");
        insert(table, Some("hits"), serde_json::json!({ "views": 0 })).expect("seed");

        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                scope.spawn(|| {
                    for _ in 0..PER_THREAD {
                        cas_field_delta(table, "hits", "views", 1).expect("increment");
                    }
                });
            }
        });

        let doc = get(table, "hits").expect("get").expect("row");
        assert_eq!(
            doc["views"].as_i64(),
            Some(THREADS * PER_THREAD),
            "every increment must survive"
        );
    });
}

/// Due jobs of one `concurrency_key`, claimed: what the poller holds before
/// it asks for the key.
fn claimed_with_key(key: &str, count: usize) -> Vec<crate::jobs::JobDoc> {
    for _ in 0..count {
        let mut job = crate::jobs::JobDoc::new(
            "ScoresJob",
            serde_json::json!({}),
            "default",
            crate::jobs::now_iso(),
        );
        job.apply_opts(&serde_json::json!({ "concurrency_key": key }))
            .expect("valid job options");
        crate::jobs::store::enqueue(&job).expect("enqueue");
    }
    let claimed = crate::jobs::claim::claim(count).expect("claim");
    assert_eq!(claimed.len(), count);
    assert!(claimed
        .iter()
        .all(|job| job.concurrency_key.as_deref() == Some(key)));
    claimed
}

#[test]
fn jobs_sharing_a_concurrency_key_run_one_at_a_time() {
    use crate::jobs::{limit, store, JobState};
    with_sqlite("jobs-concurrency", || {
        let jobs = claimed_with_key("scores:acme", 2);
        let (first, second) = (&jobs[0], &jobs[1]);

        assert!(limit::acquire(first).expect("first"), "a free key is taken");
        assert!(
            !limit::acquire(second).expect("second"),
            "the key is held by a running job"
        );
        assert!(
            limit::acquire(first).expect("again"),
            "a job taken back after its worker died holds its key still"
        );
        let other = claimed_with_key("scores:globex", 1);
        assert!(
            limit::acquire(&other[0]).expect("other key"),
            "another key runs beside it"
        );

        limit::defer(second).expect("defer");
        let waiting = store::get(&second.key).expect("get").expect("row");
        assert_eq!(waiting.state, JobState::Pending);
        assert!(
            waiting.run_at > crate::jobs::now_iso(),
            "{}",
            waiting.run_at
        );
        assert_eq!(waiting.attempts, 0, "the wait is not an attempt");
        assert!(waiting.locked_by.is_none() && waiting.locked_until.is_none());
        assert!(
            crate::jobs::claim::claim(5).expect("claim").is_empty(),
            "not due before its wait is over"
        );

        // The holder ends: the waiting job takes the key once due.
        assert!(store::complete(first).expect("complete"));
        crate::db::sql::update(
            "_jobs",
            &second.key,
            serde_json::json!({ "run_at": crate::jobs::now_iso() }),
            true,
        )
        .expect("make due");
        let again = crate::jobs::claim::claim(5).expect("claim again");
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].attempts, 1);
        assert!(limit::acquire(&again[0]).expect("after the holder"));
        assert!(
            !limit::acquire(first).expect("done"),
            "the key moved: the old holder may not take it back"
        );
    });
}

#[test]
fn a_concurrency_key_is_freed_by_a_holder_whose_lease_ran_out() {
    use crate::jobs::limit;
    with_sqlite("jobs-concurrency-lease", || {
        let jobs = claimed_with_key("risks:acme", 2);
        assert!(limit::acquire(&jobs[0]).expect("first"));
        assert!(!limit::acquire(&jobs[1]).expect("held"));

        // Its worker died: no one renews the lease.
        let past = crate::jobs::iso_from_unix(crate::jobs::unix_now() - 60);
        crate::db::sql::update(
            "_jobs",
            &jobs[0].key,
            serde_json::json!({ "locked_until": past }),
            true,
        )
        .expect("expire");
        assert!(limit::acquire(&jobs[1]).expect("freed"));
    });
}

/// Several pollers asking at once for a key nobody holds yet: one wins,
/// on the insert that creates the lock row and on the swap that moves it.
#[test]
fn one_of_many_pollers_racing_for_a_key_wins_it() {
    use crate::jobs::limit;
    const POLLERS: usize = 6;
    with_sqlite("jobs-concurrency-race", || {
        for round in 0..3 {
            let key = format!("race:{round}");
            if round > 0 {
                // A lock row already there, its holder ended: the swap path.
                let ended = &claimed_with_key(&key, 1)[0];
                assert!(limit::acquire(ended).expect("seed the lock"));
                assert!(crate::jobs::store::complete(ended).expect("complete"));
            }
            let jobs = claimed_with_key(&key, POLLERS);
            let won = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|scope| {
                for job in &jobs {
                    let won = &won;
                    scope.spawn(move || {
                        if limit::acquire(job).expect("acquire") {
                            won.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                    });
                }
            });
            assert_eq!(won.into_inner(), 1, "round {round}");
        }
    });
}

/// One job, claimed a second time once the first claim's lease ran out —
/// what happens when a worker stalls and another takes its job back.
fn claimed_twice() -> (crate::jobs::JobDoc, crate::jobs::JobDoc) {
    let mut job = crate::jobs::JobDoc::new(
        "RefreshJob",
        serde_json::json!({}),
        "default",
        crate::jobs::now_iso(),
    );
    job.apply_opts(&serde_json::json!({ "concurrency_key": "refresh:acme" }))
        .expect("valid job options");
    crate::jobs::store::enqueue(&job).expect("enqueue");
    let first = crate::jobs::claim::claim(1).expect("claim").remove(0);
    let past = crate::jobs::iso_from_unix(crate::jobs::unix_now() - 60);
    crate::db::sql::update(
        "_jobs",
        &job.key,
        serde_json::json!({ "locked_until": past }),
        true,
    )
    .expect("expire the lease");
    let second = crate::jobs::claim::claim(1).expect("reclaim").remove(0);
    assert_eq!(second.key, first.key);
    assert_ne!(
        second.locked_by, first.locked_by,
        "each claim has its own token"
    );
    (first, second)
}

#[test]
fn a_worker_that_lost_its_job_records_nothing_over_the_one_running_it() {
    use crate::jobs::{limit, store, JobState};
    with_sqlite("jobs-lost-claim", || {
        let (stale, current) = claimed_twice();
        assert!(limit::acquire(&current).expect("the key"));

        assert!(!store::complete(&stale).expect("late complete"));
        assert_eq!(
            store::fail(&stale, "late").expect("late fail"),
            store::Failure::NotHeld
        );
        assert!(
            !store::renew_lease(&stale.key, stale.locked_by.as_deref().unwrap(), 60)
                .expect("late renewal")
        );
        limit::defer(&stale).expect("late defer");

        let row = store::get(&current.key).expect("get").expect("row");
        assert_eq!(row.state, JobState::Running, "still the current worker's");
        assert_eq!(row.locked_by, current.locked_by);
        assert!(row.last_error.is_none());

        // Its concurrency key stays taken while the current worker runs.
        let other = claimed_with_key("refresh:acme", 1);
        assert!(!limit::acquire(&other[0]).expect("still held"));

        assert!(
            store::renew_lease(&current.key, current.locked_by.as_deref().unwrap(), 60)
                .expect("renewal")
        );
        assert!(store::complete(&current).expect("complete"));
        assert_eq!(
            store::get(&current.key).expect("get").expect("row").state,
            JobState::Done
        );
    });
}

#[test]
fn retry_and_cancel_refuse_a_job_a_worker_claimed_in_between() {
    use crate::jobs::{store, JobState};
    with_sqlite("jobs-retry-race", || {
        let mut job = crate::jobs::JobDoc::new(
            "FlakyJob",
            serde_json::json!({}),
            "default",
            crate::jobs::now_iso(),
        );
        job.max_retries = 3;
        store::enqueue(&job).expect("enqueue");
        let claimed = crate::jobs::claim::claim(1).expect("claim").remove(0);
        assert_eq!(
            store::fail(&claimed, "boom").expect("fail"),
            store::Failure::Retrying
        );
        // Its retry falls due and a worker claims it.
        crate::db::sql::update(
            "_jobs",
            &job.key,
            serde_json::json!({ "run_at": crate::jobs::now_iso() }),
            true,
        )
        .expect("make due");
        let running = crate::jobs::claim::claim(1).expect("claim retry").remove(0);

        let err = store::retry(&job.key).expect_err("running: not retried");
        assert!(err.contains("running"), "{err}");
        let err = store::cancel(&job.key).expect_err("running: not cancelled");
        assert!(err.contains("running"), "{err}");
        let row = store::get(&job.key).expect("get").expect("row");
        assert_eq!(row.state, JobState::Running);
        assert_eq!(row.locked_by, running.locked_by);

        // A waiting job is cancelled, and gone.
        let waiting = crate::jobs::JobDoc::new(
            "Later",
            serde_json::json!({}),
            "default",
            crate::jobs::now_iso(),
        );
        store::enqueue(&waiting).expect("enqueue");
        assert!(store::cancel(&waiting.key).expect("cancel"));
        assert!(store::get(&waiting.key).expect("get").is_none());
    });
}

#[test]
fn final_cron_occurrence_fires_once_and_retires() {
    use crate::jobs::{scheduler, store};
    with_sqlite("cron-final", || {
        store::upsert_cron(
            "once",
            "0 0 0 1 1 * 2025",
            "MailJob",
            serde_json::json!({"old":1}),
            "2025-01-01T00:00:00Z",
        )
        .expect("schedule");
        store::update_cron("once", serde_json::json!({"args":{}})).expect("clear");
        scheduler::invalidate_due();
        assert_eq!(scheduler::tick().expect("last"), 1);
        scheduler::invalidate_due();
        assert_eq!(scheduler::tick().expect("again"), 0);
        let row = store::get_cron("once").expect("fetch").expect("schedule");
        assert_eq!(row["enabled"], false);
        assert!(row["next_run_at"].is_null());
        assert_eq!(
            store::list(None).expect("jobs")[0]["args"],
            serde_json::json!({})
        );
        scheduler::invalidate_due();
    });
}

#[test]
fn failed_enqueue_keeps_the_501st_slot_due_for_retry() {
    use crate::jobs::{scheduler, store};
    with_sqlite("cron-retry", || {
        let due = "2021-01-01T00:00:00Z";
        store::upsert_cron("z", "0 0 * * * *", "MailJob", serde_json::json!({}), due)
            .expect("schedule");
        let rows: Vec<_> = (0..500)
            .map(|i| {
                let name = format!("a{i}");
                (
                    name.clone(),
                    serde_json::json!({"name": name, "enabled":false}),
                )
            })
            .collect();
        insert_many("_cron_jobs", &rows).expect("other schedules");
        ensure_table("_jobs").expect("jobs");
        super::sql::execute_raw("CREATE TRIGGER reject_job BEFORE INSERT ON _jobs BEGIN SELECT RAISE(ABORT,'enqueue failed'); END").expect("trigger");
        scheduler::invalidate_due();
        assert!(scheduler::tick().is_err_and(|e| e.contains("enqueue failed")));
        let row = store::get_cron("z").expect("fetch").expect("schedule");
        assert_eq!(row["next_run_at"], due);
        super::sql::execute_raw("DROP TRIGGER reject_job").expect("drop trigger");
        assert_eq!(scheduler::tick().expect("retry"), 1);
        assert_eq!(store::list(None).expect("jobs").len(), 1);
        scheduler::invalidate_due();
    });
}

/// A schedule left far behind (the app was down) fires once for every slot it
/// missed and resumes after now. It used to fire one job per missed slot, one
/// per poller wake, without sleeping: a `*/2` cron 24 days behind queued about
/// a million jobs and held a core at 100 % (#1355).
#[test]
fn a_schedule_far_behind_fires_once_and_resumes_after_now() {
    use crate::jobs::{scheduler, store};
    with_sqlite("cron-behind", || {
        store::upsert_cron(
            "push",
            "*/2 * * * * *",
            "PushJob",
            serde_json::json!({}),
            "2021-01-01T00:00:00Z",
        )
        .expect("schedule");
        scheduler::invalidate_due();
        assert_eq!(scheduler::tick().expect("first"), 1);
        let row = store::get_cron("push").expect("fetch").expect("schedule");
        let next = row["next_run_at"].as_str().expect("a position");
        assert!(next > crate::jobs::now_iso().as_str(), "{next}");
        scheduler::invalidate_due();
        assert_eq!(scheduler::tick().expect("again"), 0, "nothing more is due");
        assert_eq!(store::list(None).expect("jobs").len(), 1);
        scheduler::invalidate_due();
    });
}

#[test]
fn missing_sql_schedules_cannot_be_updated_or_deleted() {
    use crate::jobs::store;
    with_sqlite("cron-missing", || {
        ensure_table("_cron_jobs").expect("schedules");
        assert!(store::update_cron("absent", serde_json::json!({"enabled":true})).is_err());
        assert!(store::delete_cron("absent").is_err());
        assert!(store::list_crons().expect("schedules").is_empty());
    });
}

/// A cron another process declares, on a database this process already read
/// and found no cron in: the cached "nothing due" must not outlive the
/// recheck window.
#[test]
fn a_cron_declared_by_another_process_fires_here() {
    use crate::jobs::{scheduler, store};
    with_sqlite("jobs-cron-elsewhere", || {
        scheduler::invalidate_due();
        assert_eq!(scheduler::tick().expect("first read"), 0, "no cron yet");

        // Written straight to the table: no `invalidate_due` in this process.
        let past = crate::jobs::iso_from_unix(crate::jobs::unix_now() - 5);
        store::upsert_cron(
            "elsewhere",
            "0 * * * * *",
            "NightlyJob",
            serde_json::json!({}),
            &past,
        )
        .expect("cron row");
        assert_eq!(
            scheduler::tick().expect("cached"),
            0,
            "inside the recheck window the cache answers"
        );

        scheduler::expire_cache();
        assert_eq!(
            scheduler::tick().expect("re-read"),
            1,
            "fired once the cache expired"
        );
        let queued = crate::db::sql::select(&list_query(
            "_jobs",
            &[("handler", serde_json::json!("NightlyJob"))],
        ))
        .expect("jobs");
        assert_eq!(queued.len(), 1);
        assert_eq!(
            queued[0]["concurrency_key"],
            serde_json::json!("cron:elsewhere"),
            "two runs of one schedule never overlap"
        );
    });
}
