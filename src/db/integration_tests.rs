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
