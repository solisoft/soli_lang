//! Shared SQL document-backend facade (Postgres, MySQL, SQLite).
//!
//! Routes through the **active** named connection (`registry::with_connection`).
//! Each backend is feature-gated (`postgres` / `mysql` / `sqlite`); calling a
//! disabled adapter yields a rebuild hint rather than a link error at app boot.

// When no SQL client is linked, every dispatch arm returns `feature_missing`
// without reading the call args — silence that noise.
#![cfg_attr(
    not(any(feature = "postgres", feature = "mysql", feature = "sqlite")),
    allow(unused_variables)
)]

use super::registry::active_adapter;
pub use super::sql_compile::ListQueryParts;
use super::sql_compile::{list_query_from_parts as build_list_query, GroupAgg, ListQuery, SqlAgg};
use super::Adapter;

/// Only referenced when one of the SQL adapters is off.
#[cfg(any(
    not(feature = "postgres"),
    not(feature = "mysql"),
    not(feature = "sqlite")
))]
fn feature_missing(adapter: &str) -> String {
    if cfg!(target_arch = "wasm32") {
        return format!(
            "the {adapter} adapter is not available on the edge (Cloudflare Workers) build: \
             use postgres (through Hyperdrive), d1 or solidb"
        );
    }
    format!(
        "SQL adapter `{adapter}` is not compiled into this soli binary. \
         Rebuild with `--features {adapter}` (or `sql` for every SQL backend). \
         Example: cargo install --path . --locked --no-default-features \
         --features embedding,llm,{adapter}"
    )
}

pub fn is_sql() -> bool {
    active_adapter().map(|a| a.is_sql()).unwrap_or(false)
}

pub fn is_postgres() -> bool {
    active_adapter()
        .map(|a| a == Adapter::Postgres)
        .unwrap_or(false)
}

pub fn is_mysql() -> bool {
    active_adapter()
        .map(|a| a == Adapter::Mysql)
        .unwrap_or(false)
}

pub fn is_sqlite() -> bool {
    active_adapter()
        .map(|a| a == Adapter::Sqlite)
        .unwrap_or(false)
}

/// Dispatch a SQL op to the active backend, or a clear missing-feature error.
macro_rules! route_sql {
    ($pg:expr, $my:expr, $lite:expr, super::d1::$f:ident($($arg:expr),* $(,)?)) => {{
        match active_adapter()? {
            Adapter::Mysql => {
                #[cfg(feature = "mysql")]
                {
                    $my
                }
                #[cfg(not(feature = "mysql"))]
                {
                    Err(feature_missing("mysql"))
                }
            }
            Adapter::Postgres => {
                // The edge build: the Worker's `pg` driver, through Hyperdrive.
                if super::hyperdrive::routes() {
                    super::hyperdrive::$f($($arg),*)
                } else {
                    #[cfg(feature = "postgres")]
                    {
                        $pg
                    }
                    #[cfg(not(feature = "postgres"))]
                    {
                        Err(feature_missing("postgres"))
                    }
                }
            }
            Adapter::Sqlite => {
                #[cfg(feature = "sqlite")]
                {
                    $lite
                }
                #[cfg(not(feature = "sqlite"))]
                {
                    Err(feature_missing("sqlite"))
                }
            }
            // Always compiled: no client library, the binding is the Worker's.
            Adapter::D1 => super::d1::$f($($arg),*),
            Adapter::Solidb => {
                Err("SQL facade used on a solidb connection (internal error; report this)".into())
            }
        }
    }};
}

/// Pass a write's result through, noting it for the durable-write tripwire
/// (`crud::mark_durable_write`) when it succeeded.
///
/// Every write of the facade goes through here, so a handler that wrote
/// before failing on the VM is not re-run on the tree-walker, whoever wrote:
/// a model save, `increment`, a job row, `db.execute`. Only `insert_many`,
/// `update_all` and `delete_all` marked before, so an action that bumped a
/// counter (`increment_field`) or enqueued a job (`insert` into `_jobs`) and
/// then raised wrote twice on each failing request.
fn mark_on_success<T>(result: Result<T, String>) -> Result<T, String> {
    if result.is_ok() {
        crate::hooks::mark_durable_write();
    }
    result
}

pub fn ensure_connected() -> Result<(), String> {
    route_sql!(
        super::postgres::ensure_connected(),
        super::mysql::ensure_connected(),
        super::sqlite::ensure_connected(),
        super::d1::ensure_connected()
    )
}

/// True when this thread holds an open SQL transaction (Postgres or MySQL).
pub fn has_active_tx() -> bool {
    // One expression whichever adapters are built: with none, a chain of
    // `if … { return true; }` ending in `false` is clippy's `needless_bool`.
    #[allow(unused_mut)]
    let mut active = super::hyperdrive::has_active_tx();
    #[cfg(feature = "postgres")]
    {
        active = active || super::postgres::has_active_tx();
    }
    #[cfg(feature = "mysql")]
    {
        active = active || super::mysql::has_active_tx();
    }
    #[cfg(feature = "sqlite")]
    {
        active = active || super::sqlite::has_active_tx();
    }
    active
}

/// Repeat discovery under the migration transaction's lock. A concurrent
/// runner may have changed the history while this process was waiting.
pub fn check_migration_state(version: &str, expected: Option<&str>) -> Result<(), String> {
    check_migration_checksum(version, expected, None)
}

pub fn check_migration_checksum(
    version: &str,
    expected: Option<&str>,
    checksum: Option<&str>,
) -> Result<(), String> {
    if !has_active_tx() {
        return Ok(());
    }
    #[cfg(any(feature = "postgres", feature = "sqlite"))]
    let differs = |current: Option<MigrationRecord>| {
        current.as_ref().map(|m| m.name.as_str()) != expected
            || checksum
                .zip(current.as_ref().and_then(|m| m.checksum.as_deref()))
                .is_some_and(|(file, stored)| file != stored)
    };
    #[cfg(not(any(feature = "postgres", feature = "sqlite")))]
    let _ = checksum;
    let changed = match active_adapter()? {
        #[cfg(feature = "postgres")]
        Adapter::Postgres if !super::hyperdrive::routes() => {
            differs(super::postgres::locked_migration(version)?)
        }
        #[cfg(feature = "sqlite")]
        Adapter::Sqlite => differs(super::sqlite::locked_migration(version)?),
        _ => false,
    };
    if changed {
        return Err(format!(
            "Migration {version} changed concurrently (expected record {expected:?}). Retry the migration command."
        ));
    }
    Ok(())
}

/// Keep schema changes and the corresponding history write together on
/// backends with transactional DDL. MySQL DDL implicitly commits. Edge
/// adapters do not provide a session spanning arbitrary migration code.
pub fn run_migration<T>(run: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    if !(is_sqlite() || is_postgres() && !super::hyperdrive::routes()) {
        return run();
    }
    if has_active_tx() {
        return Err("Cannot start a migration inside an open SQL transaction".into());
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            clear_transaction();
            super::ensured::forget_all();
            super::introspect::clear_schema_cache();
        }
    }
    let _guard = Guard;
    #[cfg(feature = "postgres")]
    if is_postgres() {
        super::postgres::begin_migration()?;
    } else {
        begin_transaction(None)?;
    }
    #[cfg(not(feature = "postgres"))]
    begin_transaction(None)?;
    match run() {
        Ok(value) => {
            commit_transaction()?;
            Ok(value)
        }
        Err(error) => {
            rollback_transaction().map_err(|e| format!("{error}, rollback failed: {e}"))?;
            Err(error)
        }
    }
}

pub fn begin_transaction(isolation_level: Option<&str>) -> Result<String, String> {
    route_sql!(
        super::postgres::begin_transaction(isolation_level),
        super::mysql::begin_transaction(isolation_level),
        super::sqlite::begin_transaction(isolation_level),
        super::d1::begin_transaction(isolation_level)
    )
}

/// How a Postgres transaction is committed. Once a statement in it has failed,
/// Postgres answers a bare `COMMIT` with a rollback and no error, and the
/// writes of the block were lost while the app was told they were stored. A
/// query in front of it, in the same round trip, is refused in that state.
pub(crate) const PG_COMMIT: &str = "SELECT 1; COMMIT";

/// What the commit of a transaction Postgres gave up on raises.
pub(crate) const PG_ABORTED: &str = "postgres COMMIT: nothing was stored. A statement failed \
     inside the transaction (a constraint reported in `_errors`, or an error the block \
     rescued) and Postgres rolls the whole transaction back";

pub fn commit_transaction() -> Result<(), String> {
    // Route by whichever adapter HOLDS the tx, not the active spec — the tx
    // may live on a named connection while the ambient default is something
    // else entirely (even solidb).
    if super::hyperdrive::has_active_tx() {
        return super::hyperdrive::commit_transaction();
    }
    #[cfg(feature = "postgres")]
    if super::postgres::has_active_tx() {
        return super::postgres::commit_transaction();
    }
    #[cfg(feature = "mysql")]
    if super::mysql::has_active_tx() {
        return super::mysql::commit_transaction();
    }
    #[cfg(feature = "sqlite")]
    if super::sqlite::has_active_tx() {
        return super::sqlite::commit_transaction();
    }
    Err("No active SQL transaction".into())
}

pub fn rollback_transaction() -> Result<(), String> {
    // Holder-routed like commit; no-op success when nothing is open
    // (mirrors defensive rollback paths).
    if super::hyperdrive::has_active_tx() {
        return super::hyperdrive::rollback_transaction();
    }
    #[cfg(feature = "postgres")]
    if super::postgres::has_active_tx() {
        return super::postgres::rollback_transaction();
    }
    #[cfg(feature = "mysql")]
    if super::mysql::has_active_tx() {
        return super::mysql::rollback_transaction();
    }
    #[cfg(feature = "sqlite")]
    if super::sqlite::has_active_tx() {
        return super::sqlite::rollback_transaction();
    }
    Ok(())
}

pub fn clear_transaction() {
    super::hyperdrive::clear_transaction();
    #[cfg(feature = "postgres")]
    super::postgres::clear_transaction();
    #[cfg(feature = "mysql")]
    super::mysql::clear_transaction();
    #[cfg(feature = "sqlite")]
    super::sqlite::clear_transaction();
}

/// Atomically claim up to `batch` due jobs for the Soli job engine.
pub fn claim_jobs(
    now_iso: &str,
    worker_id: &str,
    locked_until_iso: &str,
    batch: usize,
) -> Result<Vec<serde_json::Value>, String> {
    route_sql!(
        super::postgres::claim_jobs(now_iso, worker_id, locked_until_iso, batch),
        super::mysql::claim_jobs(now_iso, worker_id, locked_until_iso, batch),
        super::sqlite::claim_jobs(now_iso, worker_id, locked_until_iso, batch),
        super::d1::claim_jobs(now_iso, worker_id, locked_until_iso, batch)
    )
}

/// CAS a `_cron_jobs` slot on its stored `next_run_at`; true = this process won.
pub fn claim_cron_slot(
    key: &str,
    expected_next_run_at: &str,
    patch: serde_json::Value,
) -> Result<bool, String> {
    route_sql!(
        super::postgres::claim_cron_slot(key, expected_next_run_at, patch),
        super::mysql::claim_cron_slot(key, expected_next_run_at, patch),
        super::sqlite::claim_cron_slot(key, expected_next_run_at, patch),
        super::d1::claim_cron_slot(key, expected_next_run_at, patch)
    )
}

/// Merge `patch` into the `_jobs` row `key` only while its `field` is one
/// of `allowed`, in one statement; true when the row was written.
pub fn update_job_if(
    key: &str,
    field: &str,
    allowed: &[&str],
    patch: serde_json::Value,
) -> Result<bool, String> {
    route_sql!(
        super::postgres::update_job_if(key, field, allowed, patch),
        super::mysql::update_job_if(key, field, allowed, patch),
        super::sqlite::update_job_if(key, field, allowed, patch),
        super::d1::update_job_if(key, field, allowed, patch)
    )
}

pub fn insert(
    table: &str,
    key: Option<&str>,
    document: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let result = route_sql!(
        super::postgres::insert(table, key, document),
        super::mysql::insert(table, key, document),
        super::sqlite::insert(table, key, document),
        super::d1::insert(table, key, document)
    );
    mark_on_success(result)
}

/// `insert` refusing a taken key (see `postgres::insert_new`).
pub fn insert_new(
    table: &str,
    key: &str,
    document: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let result = route_sql!(
        super::postgres::insert_new(table, key, document),
        super::mysql::insert_new(table, key, document),
        super::sqlite::insert_new(table, key, document),
        super::d1::insert_new(table, key, document)
    );
    mark_on_success(result)
}

pub fn get(table: &str, key: &str) -> Result<Option<serde_json::Value>, String> {
    super::roles::read(|| {
        route_sql!(
            super::postgres::get(table, key),
            super::mysql::get(table, key),
            super::sqlite::get(table, key),
            super::d1::get(table, key)
        )
    })
}

/// What an update answers for a key that names no row. The words "not
/// found" are what the model layer reads as "the row is gone"
/// (`document_already_gone`), as SoliDB's own answer is.
pub(crate) fn row_not_found(table: &str, key: &str) -> String {
    format!("document not found: {table}/{key}")
}

/// [`update`] for a row that must be there: a record's `update` / `save`,
/// `Model.update(id, …)`, a soft delete, a touch. `update` itself is an
/// upsert — a key that names no row gets one — which is right for the
/// stores that patch by key whether or not the row exists (jobs, crons) and
/// wrong for a record: a row deleted while a request still held it came
/// back, written whole from that request's copy — a revoked token, a
/// removed passkey, a deleted account. Here a missing row is an error.
pub fn update_row(
    table: &str,
    key: &str,
    document: serde_json::Value,
    merge: bool,
) -> Result<serde_json::Value, String> {
    let result = route_sql!(
        super::postgres::update_with(table, key, document, merge, true),
        super::mysql::update_with(table, key, document, merge, true),
        super::sqlite::update_with(table, key, document, merge, true),
        super::d1::update_with(table, key, document, merge, true)
    );
    mark_on_success(result)
}

pub fn update(
    table: &str,
    key: &str,
    document: serde_json::Value,
    merge: bool,
) -> Result<serde_json::Value, String> {
    let result = route_sql!(
        super::postgres::update(table, key, document, merge),
        super::mysql::update(table, key, document, merge),
        super::sqlite::update(table, key, document, merge),
        super::d1::update(table, key, document, merge)
    );
    mark_on_success(result)
}

/// See `postgres::replace_if_version`: a compare-and-swap on `lock_version`.
pub fn replace_if_version(
    table: &str,
    key: &str,
    document: serde_json::Value,
    expected: i64,
) -> Result<bool, String> {
    let result = route_sql!(
        super::postgres::replace_if_version(table, key, document, expected),
        super::mysql::replace_if_version(table, key, document, expected),
        super::sqlite::replace_if_version(table, key, document, expected),
        super::d1::replace_if_version(table, key, document, expected)
    );
    if let Ok(true) = result {
        crate::hooks::mark_durable_write();
    }
    result
}

/// Delete the row under `key`; whether there was one.
pub fn delete(table: &str, key: &str) -> Result<bool, String> {
    let result = route_sql!(
        super::postgres::delete(table, key),
        super::mysql::delete(table, key),
        super::sqlite::delete(table, key),
        super::d1::delete(table, key)
    );
    mark_on_success(result)
}

pub fn select(q: &ListQuery) -> Result<Vec<serde_json::Value>, String> {
    super::roles::read(|| {
        route_sql!(
            super::postgres::select(q),
            super::mysql::select(q),
            super::sqlite::select(q),
            super::d1::select(q)
        )
    })
}

pub fn select_by_keys(table: &str, keys: &[String]) -> Result<Vec<serde_json::Value>, String> {
    super::roles::read(|| {
        route_sql!(
            super::postgres::select_by_keys(table, keys),
            super::mysql::select_by_keys(table, keys),
            super::sqlite::select_by_keys(table, keys),
            super::d1::select_by_keys(table, keys)
        )
    })
}

pub fn relation_counts(
    spec: &super::sql_compile::RelationCount<'_>,
    keys: &[String],
) -> Result<Vec<serde_json::Value>, String> {
    super::roles::read(|| {
        route_sql!(
            super::postgres::relation_counts(spec, keys),
            super::mysql::relation_counts(spec, keys),
            super::sqlite::relation_counts(spec, keys),
            super::d1::relation_counts(spec, keys)
        )
    })
}

pub fn select_json_text_in(
    table: &str,
    field: &str,
    values: &[String],
) -> Result<Vec<serde_json::Value>, String> {
    super::roles::read(|| {
        route_sql!(
            super::postgres::select_json_text_in(table, field, values),
            super::mysql::select_json_text_in(table, field, values),
            super::sqlite::select_json_text_in(table, field, values),
            super::d1::select_json_text_in(table, field, values)
        )
    })
}

pub fn group_by(
    q: &ListQuery,
    group_fields: &[String],
    aggs: &[GroupAgg],
) -> Result<Vec<serde_json::Value>, String> {
    super::roles::read(|| {
        route_sql!(
            super::postgres::group_by(q, group_fields, aggs),
            super::mysql::group_by(q, group_fields, aggs),
            super::sqlite::group_by(q, group_fields, aggs),
            super::d1::group_by(q, group_fields, aggs)
        )
    })
}

pub fn count(q: &ListQuery) -> Result<i64, String> {
    super::roles::read(|| {
        route_sql!(
            super::postgres::count(q),
            super::mysql::count(q),
            super::sqlite::count(q),
            super::d1::count(q)
        )
    })
}

pub fn exists(q: &ListQuery) -> Result<bool, String> {
    super::roles::read(|| {
        route_sql!(
            super::postgres::exists(q),
            super::mysql::exists(q),
            super::sqlite::exists(q),
            super::d1::exists(q)
        )
    })
}

pub fn aggregate(q: &ListQuery, func: SqlAgg, field: &str) -> Result<serde_json::Value, String> {
    super::roles::read(|| {
        route_sql!(
            super::postgres::aggregate(q, func, field),
            super::mysql::aggregate(q, func, field),
            super::sqlite::aggregate(q, func, field),
            super::d1::aggregate(q, func, field)
        )
    })
}

pub fn delete_all(q: &ListQuery) -> Result<u64, String> {
    let result = route_sql!(
        super::postgres::delete_all(q),
        super::mysql::delete_all(q),
        super::sqlite::delete_all(q),
        super::d1::delete_all(q)
    );
    if result.is_ok() {
        crate::hooks::mark_durable_write();
    }
    result
}

pub fn update_all(q: &ListQuery, patch: serde_json::Value) -> Result<u64, String> {
    let result = route_sql!(
        super::postgres::update_all(q, patch),
        super::mysql::update_all(q, patch),
        super::sqlite::update_all(q, patch),
        super::d1::update_all(q, patch)
    );
    if result.is_ok() {
        crate::hooks::mark_durable_write();
    }
    result
}

pub fn ensure_table(table: &str) -> Result<(), String> {
    route_sql!(
        super::postgres::ensure_table(table),
        super::mysql::ensure_table(table),
        super::sqlite::ensure_table(table),
        super::d1::ensure_table(table)
    )
}

pub fn drop_table(table: &str) -> Result<(), String> {
    route_sql!(
        super::postgres::drop_table(table),
        super::mysql::drop_table(table),
        super::sqlite::drop_table(table),
        super::d1::drop_table(table)
    )
}

/// Run raw DDL on the active SQL connection.
pub fn execute_ddl(sql: &str) -> Result<(), String> {
    route_sql!(
        super::postgres::execute_ddl(sql),
        super::mysql::execute_ddl(sql),
        super::sqlite::execute_ddl(sql),
        super::d1::execute_ddl(sql)
    )
}

/// Run caller-supplied SQL (`db.execute`) off the request pool.
///
/// Compiled helpers use [`execute_ddl`] on a pooled connection — their SQL is
/// ours. This path is the escape hatch, so it must not leave `SET` / `ATTACH`
/// / `PRAGMA` sitting on a connection the next request will check out.
pub fn execute_raw(sql: &str) -> Result<(), String> {
    let result = route_sql!(
        super::postgres::execute_raw(sql),
        super::mysql::execute_raw(sql),
        super::sqlite::execute_raw(sql),
        super::d1::execute_raw(sql)
    );
    mark_on_success(result)
}

/// Insert many documents. Chunked so no backend's bind limit is exceeded, and
/// wrapped in one transaction so a partial failure does not leave half a batch.
pub fn insert_many(rows_table: &str, rows: &[(String, serde_json::Value)]) -> Result<u64, String> {
    // Postgres allows 65535 binds per statement and each row takes two, so 500
    // rows per statement stays far inside every backend's limit.
    const CHUNK: usize = 500;
    if rows.is_empty() {
        return Ok(0);
    }
    let single_chunk = rows.len() <= CHUNK;
    // One transaction for the whole batch — unless the caller already opened one,
    // in which case joining it is both correct and what they asked for.
    let joined = has_active_tx();
    if !joined && !single_chunk {
        begin_transaction(None)?;
    }
    let mut total = 0u64;
    for chunk in rows.chunks(CHUNK) {
        // Annotated: with every SQL feature off, all `route_sql!` arms are the
        // `Err(feature_missing(..))` fallback, which leaves `Ok` unconstrained
        // and fails `--no-default-features` with E0282.
        let inserted: Result<u64, String> = route_sql!(
            super::postgres::insert_many(rows_table, chunk),
            super::mysql::insert_many(rows_table, chunk),
            super::sqlite::insert_many(rows_table, chunk),
            super::d1::insert_many(rows_table, chunk)
        );
        match inserted {
            Ok(n) => total += n,
            Err(e) => {
                if !joined && !single_chunk {
                    let _ = rollback_transaction();
                }
                return Err(e);
            }
        }
    }
    if !joined && !single_chunk {
        commit_transaction()?;
    }
    // This path runs (and commits) its own transaction through
    // `sql::commit_transaction`, so it never reaches the tripwire that
    // `crud::commit_transaction` arms. Mark it here or a bulk insert followed
    // by an `EngineFallback` re-runs the handler and inserts the batch twice.
    crate::hooks::mark_durable_write();
    Ok(total)
}

/// Run a caller-supplied `SELECT` (the `Model.find_by_sql` escape hatch).
pub fn query_raw(
    sql: &str,
    params: &[super::sql_compile::SqlBind],
) -> Result<Vec<serde_json::Value>, String> {
    let run = || -> Result<Vec<serde_json::Value>, String> {
        route_sql!(
            super::postgres::query_raw(sql, params),
            super::mysql::query_raw(sql, params),
            super::sqlite::query_raw(sql, params),
            super::d1::query_raw(sql, params)
        )
    };
    // A plain SELECT may read a replica; anything else stays on the primary.
    if super::roles::is_plain_select(sql) {
        super::roles::read(run)
    } else {
        run()
    }
}

/// Create or drop the database the active SQL connection points at. Returns a
/// human-readable summary of what happened.
pub fn create_or_drop_database(drop: bool) -> Result<String, String> {
    route_sql!(
        super::postgres::create_or_drop_database(drop),
        super::mysql::create_or_drop_database(drop),
        super::sqlite::create_or_drop_database(drop),
        super::d1::create_or_drop_database(drop)
    )
}

/// Add `delta` to a numeric JSON field of one row, atomically, returning the new
/// value (`None` when the table or row is absent).
pub fn increment_field(
    table: &str,
    key: &str,
    field: &str,
    delta: i64,
) -> Result<Option<serde_json::Number>, String> {
    let result = route_sql!(
        super::postgres::increment_field(table, key, field, delta),
        super::mysql::increment_field(table, key, field, delta),
        super::sqlite::increment_field(table, key, field, delta),
        super::d1::increment_field(table, key, field, delta)
    );
    mark_on_success(result)
}

/// `record.push_to` / `add_to_set` / `pull_from` on a document table: the
/// stored list, or `None` when no row has `key` with a list in `field`.
pub fn list_field(
    table: &str,
    key: &str,
    field: &str,
    op: super::sql_compile::ListOp,
    value: &serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    let result = route_sql!(
        super::postgres::list_field(table, key, field, op, value),
        super::mysql::list_field(table, key, field, op, value),
        super::sqlite::list_field(table, key, field, op, value),
        super::d1::list_field(table, key, field, op, value)
    );
    mark_on_success(result)
}

/// Index names on `table` for the active connection.
pub fn list_index_names(table: &str) -> Result<Vec<String>, String> {
    route_sql!(
        super::postgres::list_index_names(table),
        super::mysql::list_index_names(table),
        super::sqlite::list_index_names(table),
        super::d1::list_index_names(table)
    )
}

/// Create a JSON-field index on a document table if it is absent. Returns true
/// when this call created it.
pub fn ensure_doc_index(
    table: &str,
    fields: &[String],
    name: &str,
    unique: bool,
) -> Result<bool, String> {
    route_sql!(
        super::postgres::ensure_doc_index(table, fields, name, unique),
        super::mysql::ensure_doc_index(table, fields, name, unique),
        super::sqlite::ensure_doc_index(table, fields, name, unique),
        super::d1::ensure_doc_index(table, fields, name, unique)
    )
}

pub fn dump_schema() -> Result<String, String> {
    route_sql!(
        super::postgres::dump_schema(),
        super::mysql::dump_schema(),
        super::sqlite::dump_schema(),
        super::d1::dump_schema()
    )
}

pub fn load_schema(dump: &str) -> Result<(), String> {
    let versions = super::schema_dump::parse_versions(dump);
    let checksums = super::schema_dump::parse_checksums(dump)?;
    if checksums
        .keys()
        .any(|key| !versions.iter().any(|(version, _)| version == key))
    {
        return Err("migration checksum without a version".into());
    }
    let body = super::schema_dump::sql_body(dump);
    if !body.trim().is_empty() {
        execute_raw(&body)?;
    }
    ensure_migration_checksums()?;
    for (version, name) in versions {
        if let Some(sum) = checksums.get(&version) {
            record_checked_migration(&version, &name, sum)?;
        } else {
            record_migration(&version, &name)?;
        }
    }
    Ok(())
}

/// Dialect of the active connection — for compiling DDL before executing it.
pub fn active_dialect() -> Result<super::sql_compile::Dialect, String> {
    use super::sql_compile::Dialect;
    match active_adapter()? {
        Adapter::Postgres => Ok(Dialect::Postgres),
        Adapter::Mysql => Ok(Dialect::Mysql),
        Adapter::Sqlite | Adapter::D1 => Ok(Dialect::Sqlite),
        Adapter::Solidb => Err("SQL dialect requested on a solidb connection".into()),
    }
}

pub fn ensure_migrations_table() -> Result<(), String> {
    route_sql!(
        super::postgres::ensure_migrations_table(),
        super::mysql::ensure_migrations_table(),
        super::sqlite::ensure_migrations_table(),
        super::d1::ensure_migrations_table()
    )
}

#[derive(Debug, Clone)]
pub struct MigrationRecord {
    pub version: String,
    pub name: String,
    pub checksum: Option<String>,
}

pub(crate) fn decode_migration_rows(
    columns: &[String],
    rows: &[Vec<serde_json::Value>],
) -> Result<Vec<MigrationRecord>, String> {
    rows.iter()
        .map(|row| {
            let text = |key: &str| -> Result<Option<String>, String> {
                let Some(i) = columns.iter().position(|name| name == key) else {
                    return Ok(None);
                };
                match row.get(i) {
                    Some(serde_json::Value::Null) => Ok(None),
                    Some(serde_json::Value::String(s)) => Ok(Some(s.clone())),
                    _ => Err(format!("invalid migration {key}")),
                }
            };
            Ok(MigrationRecord {
                version: text("version")?.ok_or("missing migration version")?,
                name: text("name")?.ok_or("missing migration name")?,
                checksum: text("checksum")?,
            })
        })
        .collect()
}

pub fn migration_history() -> Result<Vec<MigrationRecord>, String> {
    route_sql!(
        super::postgres::migration_history(),
        super::mysql::migration_history(),
        super::sqlite::migration_history(),
        super::d1::migration_history()
    )
}

// Migration metadata must always use the selected writer, even for SELECT.
fn migration_query(
    sql: &str,
    params: &[super::sql_compile::SqlBind],
) -> Result<Vec<serde_json::Value>, String> {
    route_sql!(
        super::postgres::query_raw(sql, params),
        super::mysql::query_raw(sql, params),
        super::sqlite::query_raw(sql, params),
        super::d1::query_raw(sql, params)
    )
}

/// Upgrade an old ledger only before a write. Never fill in historical
/// checksums from today's files, which may have changed since deployment.
pub fn ensure_migration_checksums() -> Result<(), String> {
    use super::sql_compile::Dialect;
    ensure_migrations_table()?;
    let probe = match active_dialect()? {
        Dialect::Postgres => "SELECT attname::text FROM pg_attribute WHERE attrelid = '_migrations'::regclass AND attname = 'checksum' AND NOT attisdropped",
        Dialect::Mysql => "SELECT COLUMN_NAME FROM information_schema.columns WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = '_migrations' AND COLUMN_NAME = 'checksum'",
        Dialect::Sqlite => "SELECT name FROM pragma_table_info('_migrations') WHERE name = 'checksum'",
    };
    if migration_query(probe, &[])?.is_empty() {
        execute_ddl("ALTER TABLE _migrations ADD COLUMN checksum VARCHAR(64)")?;
    }
    Ok(())
}

pub fn record_checked_migration(version: &str, name: &str, checksum: &str) -> Result<(), String> {
    use super::sql_compile::SqlBind::Text;
    let sql = if is_postgres() {
        "INSERT INTO _migrations (version, name, checksum) VALUES ($1, $2, $3)"
    } else {
        "INSERT INTO _migrations (version, name, checksum) VALUES (?, ?, ?)"
    };
    migration_query(
        sql,
        &[
            Text(version.into()),
            Text(name.into()),
            Text(checksum.into()),
        ],
    )
    .map(|_| ())
}

pub fn list_applied_migrations() -> Result<Vec<(String, String)>, String> {
    route_sql!(
        super::postgres::list_applied_migrations(),
        super::mysql::list_applied_migrations(),
        super::sqlite::list_applied_migrations(),
        super::d1::list_applied_migrations()
    )
}

pub fn record_migration(version: &str, name: &str) -> Result<(), String> {
    route_sql!(
        super::postgres::record_migration(version, name),
        super::mysql::record_migration(version, name),
        super::sqlite::record_migration(version, name),
        super::d1::record_migration(version, name)
    )
}

pub fn remove_migration(version: &str) -> Result<(), String> {
    route_sql!(
        super::postgres::remove_migration(version),
        super::mysql::remove_migration(version),
        super::sqlite::remove_migration(version),
        super::d1::remove_migration(version)
    )
}

pub fn list_query_from_parts(parts: ListQueryParts) -> Result<ListQuery, String> {
    use super::sql_compile::Dialect;
    let dialect = match active_adapter()? {
        Adapter::Mysql => Dialect::Mysql,
        Adapter::Postgres => Dialect::Postgres,
        Adapter::Sqlite | Adapter::D1 => Dialect::Sqlite,
        Adapter::Solidb => {
            return Err("list_query_from_parts on solidb connection".into());
        }
    };
    // Validation only — no live DB; works even if the matching feature is off
    // so unit tests and error paths stay consistent. Real I/O fails at route_sql.
    build_list_query(parts, dialect)
}
