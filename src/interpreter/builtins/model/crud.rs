//! Database CRUD operations and JSON conversion utilities.

use crate::interpreter::value::{Class, Instance, SoliStr, Value};
use crate::performance::Metrics as QueryMetrics;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use super::core::{
    database_name, db_url, force_refresh_jwt_token, get_cursor_url, get_jwt_token, resolve_api_key,
    resolve_basic_auth,
};
pub use crate::interpreter::value_json::{
    json_ref_to_value_or_null as json_to_value, json_to_value_or_null as json_to_value_owned,
};

/// Apply DB authentication headers.
///
/// Priority matches the native driver (`solidb_driver::authenticate`):
/// API key first, then JWT, then Basic. JWT-first used to 401 on
/// privileged collections such as `_jobs` when the logged-in user is
/// not an admin but `SOLIDB_API_KEY` is.
fn apply_db_auth(builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    if let Some(key) = resolve_api_key() {
        builder.header("X-API-Key", key)
    } else if let Some(jwt) = get_jwt_token() {
        builder.header("Authorization", format!("Bearer {}", jwt))
    } else if let Some(auth) = resolve_basic_auth() {
        builder.header("Authorization", auth)
    } else {
        builder
    }
}

/// Same as [`apply_db_auth`] but never attaches a Bearer JWT. Used after
/// a 401: the token may be valid for ordinary collections and still be
/// forbidden on `_jobs` / other system collections.
fn apply_db_auth_without_jwt(builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    if let Some(key) = resolve_api_key() {
        builder.header("X-API-Key", key)
    } else if let Some(auth) = resolve_basic_auth() {
        builder.header("Authorization", auth)
    } else {
        builder
    }
}

/// Send a SolidB request through `apply_db_auth`. On a 401 response we
/// invalidate the cached JWT (so the next `get_jwt_token()` re-logs in)
/// and retry the request once. The closure must rebuild the request from
/// scratch so the retry attaches the freshly-refreshed Authorization
/// header instead of the dead one.
///
/// SolidB JWTs expire after 24h (see `db_config::CachedJwt`). The pre-
/// emptive refresh in `get_jwt_token()` covers the common case; this
/// retry covers the corner cases where the token *was* still valid at
/// request-build time but the request itself comes back unauthorised
/// (server-side revocation, clock skew between client and DB, etc.).
fn format_query_http_failure(status: reqwest::StatusCode, body: &str) -> String {
    if status == reqwest::StatusCode::UNAUTHORIZED {
        format!(
            "Query failed: 401 Unauthorized — SolidB refused this credential on a privileged collection (e.g. `_jobs`). Set SOLIDB_API_KEY to an admin key, or SOLIDB_USERNAME / SOLIDB_PASSWORD for an admin user.{}",
            if body.trim().is_empty() {
                String::new()
            } else {
                format!(" {body}")
            }
        )
    } else {
        format!("Query failed: {status} - {body}")
    }
}

crate::request_local! {
    /// Per-query override for the internal client's request timeout, in force
    /// for the duration of one DB call.
    ///
    /// The internal client's 10s `.timeout()` is baked into a shared singleton
    /// (`http_class::build_internal_client`) that every DB request on the
    /// process reuses, so it cannot be raised for one query by rebuilding the
    /// client. reqwest lets a `RequestBuilder` override the client default per
    /// request, which is what `apply_db_timeout` does — this cell is how the
    /// value reaches it without threading an `Option<Duration>` through every
    /// query signature.
    ///
    /// A thread-local is sound here because `http_class::block_on_db` drives a
    /// DB future on the *calling* thread in all four of its branches (see its
    /// docs: one thread means one runtime, one client, one pool). The future is
    /// never spawned onto another worker, so the value set by the interpreter
    /// thread is the value the request build sees.
    static DB_TIMEOUT_OVERRIDE: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
}

/// RAII guard restoring the previous DB timeout override on drop, so an early
/// return, an error, or a panic mid-query cannot leak a raised timeout into
/// the next query on this thread.
pub struct DbTimeoutGuard(Option<std::time::Duration>);

impl Drop for DbTimeoutGuard {
    fn drop(&mut self) {
        let prev = self.0;
        DB_TIMEOUT_OVERRIDE.with(|c| c.set(prev));
    }
}

/// Install a per-query timeout for as long as the returned guard lives.
/// `None` is a no-op that still restores on drop, so callers can pass a
/// builder's `timeout_secs` straight through.
#[must_use = "the override is reverted as soon as the guard is dropped"]
pub fn scoped_db_timeout(secs: Option<f64>) -> DbTimeoutGuard {
    let next = secs.and_then(|s| {
        if s.is_finite() && s > 0.0 {
            Some(std::time::Duration::from_secs_f64(s))
        } else {
            None
        }
    });
    let prev = DB_TIMEOUT_OVERRIDE.with(|c| c.get());
    if next.is_some() {
        DB_TIMEOUT_OVERRIDE.with(|c| c.set(next));
    }
    DbTimeoutGuard(prev)
}

/// The per-query timeout currently in force on this thread, if any.
///
/// `grouped(fn() { … })` registers a query instead of running it, so the
/// builder's guard has already dropped by the time the batch flushes. The
/// registration captures this value while the guard is still live and the
/// flush reinstalls it — see `batch::flush_inner`.
pub fn current_db_timeout() -> Option<std::time::Duration> {
    DB_TIMEOUT_OVERRIDE.with(|c| c.get())
}

/// Apply the active per-query timeout to a DB request, leaving the client
/// default in place when none is set.
fn apply_db_timeout(builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match DB_TIMEOUT_OVERRIDE.with(|c| c.get()) {
        Some(d) => builder.timeout(d),
        None => builder,
    }
}

async fn send_with_db_auth_retry<F>(make_request: F) -> Result<reqwest::Response, reqwest::Error>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    // Wrap the caller's builder factory so every attempt below — including the
    // two auth retries — carries the override, not just the first.
    let make_request = || apply_db_timeout(make_request());
    let resp = apply_db_auth(make_request()).send().await?;
    if resp.status() != reqwest::StatusCode::UNAUTHORIZED {
        return Ok(resp);
    }
    force_refresh_jwt_token();
    let resp = apply_db_auth(make_request()).send().await?;
    if resp.status() != reqwest::StatusCode::UNAUTHORIZED {
        return Ok(resp);
    }
    // Still 401: this JWT is not allowed on this resource. Retry with
    // API key / Basic only so `_jobs` (and other admin collections)
    // work when the operator key is configured.
    if resolve_api_key().is_some() || resolve_basic_auth().is_some() {
        return apply_db_auth_without_jwt(make_request()).send().await;
    }
    Ok(resp)
}

/// Run a model-layer DB future to completion on this thread's DB runtime.
///
/// Shares one runtime (and therefore one connection pool) with every other DB
/// path via `http_class::block_on_db` — see `WORKER_DB_RT` for why this module
/// must not keep a reactor of its own.
fn run_db_future<F, T>(future: F) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>> + 'static,
{
    crate::interpreter::builtins::http_class::block_on_db(future)
}

// Thread-local transaction state for managing database transactions.
crate::request_local! {
    static CURRENT_TX: RefCell<Option<TransactionState>> = const { RefCell::new(None) };
    /// The open transaction is a `Model.transaction()` handle's. Read through
    /// [`in_transaction_handle`], as nothing clears it when that one ends.
    static HANDLE_TX: Cell<bool> = const { Cell::new(false) };
}

/// The transaction just begun is a `Model.transaction()` handle's.
pub fn enter_transaction_handle() {
    HANDLE_TX.with(|handle| handle.set(true));
}

/// Whether the open transaction is a `Model.transaction()` handle's, not a
/// block's.
pub fn in_transaction_handle() -> bool {
    has_active_tx() && HANDLE_TX.with(Cell::get)
}

// Thread-local mock storage for testing.
thread_local! {
    static QUERY_MOCKS: RefCell<HashMap<String, Vec<serde_json::Value>>> = RefCell::new(HashMap::new());
}

/// Register a mock response for a specific query.
pub fn register_query_mock(query: String, results: Vec<serde_json::Value>) {
    QUERY_MOCKS.with(|mocks| {
        mocks.borrow_mut().insert(query, results);
    });
}

/// Clear all registered query mocks.
pub fn clear_query_mocks() {
    QUERY_MOCKS.with(|mocks| mocks.borrow_mut().clear());
}

/// Get mock response for a query if one is registered.
pub fn get_mock_for_query(query: &str) -> Option<Vec<serde_json::Value>> {
    QUERY_MOCKS.with(|mocks| mocks.borrow().get(query).cloned())
}

pub struct TransactionState {
    pub tx_id: String,
    pub database: String,
    pub host: String,
    /// Collections written during this transaction. Uncommitted rows aren't
    /// visible to readers, so live-query wakes are deferred to commit time and
    /// fired once per collection here (dropped on rollback).
    pub affected: std::collections::HashSet<String>,
    /// Why this transaction must not commit ([`refuse_commit`]).
    pub refused: Option<String>,
}

/// Get the current **SoliDB** transaction ID if one is active.
/// SQL adapters hold a pool connection instead; they do not use this id.
pub fn get_current_tx_id() -> Option<String> {
    CURRENT_TX.with(|tx| tx.borrow().as_ref().map(|t| t.tx_id.clone()))
}

/// Record that `collection` was written inside the active transaction, so
/// `commit_transaction` can wake its live queries after the rows commit.
/// No-op for SQL transactions (document backends have no live-query path).
fn record_tx_write(collection: &str) {
    CURRENT_TX.with(|tx| {
        if let Some(t) = tx.borrow_mut().as_mut() {
            t.affected.insert(collection.to_string());
        }
    });
}

/// Make the open SoliDB transaction roll back instead of committing, with
/// `reason` as the error of the block: a write that goes with the others was
/// refused, and the server would commit the rest without it. `false` when no
/// such transaction is open.
pub(super) fn refuse_commit(reason: String) -> bool {
    CURRENT_TX.with(|tx| match tx.borrow_mut().as_mut() {
        Some(open) => {
            open.refused.get_or_insert(reason);
            true
        }
        None => false,
    })
}

/// Whether SoliDB refused a write because another transaction holds the row.
pub(super) fn is_transaction_conflict(err: &str) -> bool {
    err.contains("HTTP 409") || err.contains("Query failed: 409")
}

/// Install a fake transaction on this thread for tests, cleared when the
/// returned guard drops.
#[cfg(test)]
pub fn set_current_tx_for_test(tx_id: &str) -> TestTxGuard {
    CURRENT_TX.with(|tx| {
        *tx.borrow_mut() = Some(TransactionState {
            tx_id: tx_id.to_string(),
            database: "test".to_string(),
            host: "localhost".to_string(),
            affected: std::collections::HashSet::new(),
            refused: None,
        });
    });
    TestTxGuard
}

#[cfg(test)]
pub struct TestTxGuard;

#[cfg(test)]
impl Drop for TestTxGuard {
    fn drop(&mut self) {
        CURRENT_TX.with(|tx| *tx.borrow_mut() = None);
    }
}

/// True when a transaction is open on this thread (SoliDB or SQL).
pub fn has_active_tx() -> bool {
    CURRENT_TX.with(|tx| tx.borrow().is_some()) || crate::db::sql::has_active_tx()
}

crate::request_local! {
    /// Set whenever a transaction commits on this thread; never cleared by the
    /// commit path itself.
    ///
    /// The request path clears it before handing a handler to the bytecode VM
    /// and checks it if the VM run fails. A failed VM handler is normally
    /// re-run on the tree-walker (see `serve::handle_request`), but a handler
    /// that already *committed* must not be: the second run would repeat the
    /// committed writes. One `Order.transaction { Order.create(...) }` followed
    /// by an `EngineFallback` later in the same handler is enough to create the
    /// order twice.
    static DURABLE_COMMIT: Cell<bool> = const { Cell::new(false) };
}

/// Arm the durable-commit tripwire for a fresh handler attempt.
pub fn clear_durable_commit() {
    DURABLE_COMMIT.with(|c| c.set(false));
}

/// Whether a durable write happened since the last [`clear_durable_commit`] —
/// a committed transaction, or any write made outside one.
pub fn had_durable_commit() -> bool {
    DURABLE_COMMIT.with(|c| c.get())
}

/// Note a write that is durable the moment it succeeds: one made outside any
/// transaction.
///
/// Inside a transaction the commit is what makes writes durable, and
/// `commit_transaction` marks that — marking here too would suppress the retry
/// for writes a later rollback discards.
///
/// Without this the tripwire only caught `Model.transaction { … }`, so a bare
/// `user.save()` / `Post.create(...)` on the VM followed by an `EngineFallback`
/// later in the same handler was re-run on the tree-walker with the row already
/// written — inserting it twice. That became reachable once model writes ran on
/// the VM at all.
pub(crate) fn mark_durable_write() {
    // Every write of the SQL facade comes through here: the rest of the
    // request reads the primary (`db::roles`), inside a transaction too.
    crate::db::roles::note_write();
    if !has_active_tx() {
        DURABLE_COMMIT.with(|c| c.set(true));
    }
}

/// Note an effect no rollback can take back: a job handed to the queue, a
/// mail sent. Marked even inside a transaction — the queue row of a SoliDB
/// app and a Cloudflare Queue message are not part of it, and a rolled-back
/// block has still sent its mail.
pub(crate) fn mark_durable_effect() {
    DURABLE_COMMIT.with(|c| c.set(true));
}

/// Run framework bookkeeping (the error tracker's and slow-query log's own
/// collections, the dev mail inbox) without arming the tripwire: those writes
/// are the framework's, idempotent per request, and must not stop a failing
/// handler from being re-run on the tree-walker nor demote it.
pub(crate) fn without_durable_mark<T>(run: impl FnOnce() -> T) -> T {
    let before = had_durable_commit();
    let result = run();
    DURABLE_COMMIT.with(|c| c.set(before));
    result
}

/// Run `run` inside a model-class transaction (begin on the receiver's
/// connection, commit on success, rollback + re-raise on error). Nested
/// calls join the outer transaction. Shared by the tree-walker interceptor
/// and the VM native-call path.
///
/// After the outermost commit, the block handlers of the events published
/// inside run (`interpreter::events`); an error from one is `on_event`'s —
/// the data is committed by then. The caller runs the `after_commit` blocks
/// (`events::take_after_commit`): they may be closures of its engine.
pub fn with_model_transaction<T, E>(
    class_name: &str,
    isolation: Option<&str>,
    run: impl FnOnce() -> Result<T, E>,
    on_begin: impl FnOnce(String) -> E,
    on_commit: impl FnOnce(String) -> E,
    on_event: impl FnOnce(crate::error::RuntimeError) -> E,
) -> Result<T, E> {
    // `part_of`: an aggregate's children may be written while its root's
    // transaction runs — this one, or one it joins.
    let _root = TransactionRootGuard::enter(class_name);
    if has_active_tx() {
        if isolation.is_some() {
            return Err(on_begin(
                "cannot set isolation inside an active transaction".into(),
            ));
        }
        return run();
    }
    super::registry::run_on_model_connection(class_name, || begin_transaction(isolation))
        .map_err(on_begin)?;
    match run() {
        Ok(value) => match commit_transaction() {
            Ok(()) => match crate::interpreter::events::after_outermost_commit() {
                Ok(()) => Ok(value),
                Err(e) => Err(on_event(e)),
            },
            Err(e) => {
                clear_current_tx();
                Err(on_commit(e))
            }
        },
        Err(err) => {
            // ignored: the block's own error is raised
            let _ = rollback_transaction();
            clear_current_tx();
            Err(err)
        }
    }
}

struct TransactionRootGuard;

impl TransactionRootGuard {
    fn enter(class_name: &str) -> Self {
        super::registry::TRANSACTION_ROOTS.with(|r| r.borrow_mut().push(class_name.to_string()));
        TransactionRootGuard
    }
}

impl Drop for TransactionRootGuard {
    fn drop(&mut self) {
        super::registry::TRANSACTION_ROOTS.with(|r| {
            r.borrow_mut().pop();
        });
    }
}

/// Forcibly drop the thread-local transaction state without a clean server
/// commit. SoliDB: drop tx id. SQL: ROLLBACK then return the pool connection.
/// Used after a failed commit/rollback so a reused worker never leaks a tx.
pub fn clear_current_tx() {
    CURRENT_TX.with(|tx| {
        tx.borrow_mut().take();
    });
    crate::db::sql::clear_transaction();
    crate::interpreter::events::discard_pending();
}

/// Roll back a transaction its code never ended (`Model.transaction()` with
/// no `commit`): its locks and its SQL connection go now, and nothing that
/// runs next on this thread joins it. `true` when there was one.
pub fn roll_back_unfinished() -> bool {
    if !has_active_tx() {
        return false;
    }
    // Cleared either way, as a failed rollback leaves it set.
    // ignored: the connection is discarded, and the database rolls back
    let _ = rollback_transaction();
    clear_current_tx();
    true
}

/// [`roll_back_unfinished`] at the end of a request, a socket event or a job.
pub struct UnfinishedTransactionGuard;

impl Drop for UnfinishedTransactionGuard {
    fn drop(&mut self) {
        if roll_back_unfinished() {
            eprintln!(
                "[transaction] left open by Model.transaction() and rolled back: end it with \
                 commit or rollback"
            );
        }
    }
}

/// Begin a new transaction on the **active** connection (SoliDB HTTP or SQL).
pub fn begin_transaction(isolation_level: Option<&str>) -> Result<String, String> {
    HANDLE_TX.with(|handle| handle.set(false));
    if crate::db::is_sql() {
        return crate::db::sql::begin_transaction(isolation_level);
    }
    let host = super::db_config::db_host();
    let database = database_name()?;
    // SEC-027: use the configured scheme; was forcing http:// regardless.
    let url = db_url(&format!("/_api/database/{}/transaction/begin", database));

    let body = serde_json::json!({
        "isolationLevel": isolation_level.unwrap_or("read_committed")
    });

    run_db_future(async move {
        let client = crate::interpreter::builtins::http_class::db_http_client();
        let body_str = body.to_string();
        let response = send_with_db_auth_retry(|| {
            client
                .request(reqwest::Method::POST, &url)
                .header("Content-Type", "application/json")
                .body(body_str.clone())
        })
        .await
        .map_err(|e| format!("HTTP error: {}", e))?;
        let status = response.status();
        if !status.is_success() {
            let body = crate::interpreter::builtins::http_class::read_capped_text_async(response)
                .await
                .unwrap_or_default();
            return Err(format!("Begin transaction failed: {} - {}", status, body));
        }

        let json: serde_json::Value = serde_json::from_str(
            &response
                .text()
                .await
                .map_err(|e| format!("Read error: {}", e))?,
        )
        .map_err(|e| format!("JSON error: {}", e))?;

        // SoliDB answers `{"id": "tx:…"}`; older builds (and the docs) say
        // `tx_id`. Only `tx_id` was read, so a perfectly good transaction came
        // back as "No tx_id in response" and every `with_transaction` block
        // failed against a current server. Accept either spelling.
        let tx_id = json
            .get("tx_id")
            .or_else(|| json.get("id"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("No transaction id in response: {json}"))?
            .to_string();

        CURRENT_TX.with(|tx| {
            *tx.borrow_mut() = Some(TransactionState {
                tx_id: tx_id.clone(),
                database: database.clone(),
                host: host.clone(),
                affected: std::collections::HashSet::new(),
                refused: None,
            });
        });

        Ok(tx_id)
    })
}

/// Commit the current transaction.
pub fn commit_transaction() -> Result<(), String> {
    let result = commit_transaction_inner();
    if result.is_ok() {
        // The writes are durable now. `serve` reads this to decide whether a
        // failed VM handler may be retried on the tree-walker — it may not,
        // or the committed writes happen a second time.
        DURABLE_COMMIT.with(|c| c.set(true));
    }
    result
}

fn commit_transaction_inner() -> Result<(), String> {
    if crate::db::sql::has_active_tx() {
        return crate::db::sql::commit_transaction();
    }

    let tx_id = get_current_tx_id().ok_or_else(|| "No active transaction".to_string())?;

    let refused = CURRENT_TX.with(|tx| tx.borrow_mut().as_mut().and_then(|t| t.refused.take()));
    if let Some(reason) = refused {
        return Err(match rollback_transaction_inner() {
            Ok(()) => format!("{reason}; nothing was stored"),
            Err(e) => format!("{reason}; {e}"),
        });
    }

    let database = database_name()?;
    // SEC-027: use the configured scheme.
    let url = db_url(&format!(
        "/_api/database/{}/transaction/{}/commit",
        database, tx_id
    ));

    // Commit, then hand the tx's affected-collection set back out of the async
    // block so live-query wakes fire on synchronous ground (no notify inside
    // the tokio future). On any error the tx state is left for the block-form
    // runner's defensive `clear_current_tx`.
    let affected: Vec<String> = run_db_future(async move {
        let client = crate::solidb_http::commit_client().map_err(|e| e.to_string())?;
        let response =
            send_with_db_auth_retry(|| client.request(reqwest::Method::POST, &url)).await;
        if let Err(error) = crate::solidb_http::check_commit(&tx_id, response).await {
            if error.is_commit_outcome_unknown() {
                // A fallback engine must never replay a possibly committed handler.
                DURABLE_COMMIT.with(|c| c.set(true));
            }
            return Err(error.to_string());
        }

        let affected = CURRENT_TX.with(|tx| {
            tx.borrow_mut()
                .take()
                .map(|t| t.affected.into_iter().collect::<Vec<_>>())
                .unwrap_or_default()
        });
        Ok(affected)
    })?;

    // Rows are now visible: wake subscribers to any written collection. The tx
    // only tracked collection names, not the per-row docs, so wake conservatively.
    for collection in affected {
        crate::live::live_query::notify_change(&collection, None);
    }
    Ok(())
}

/// Rollback the current transaction.
pub fn rollback_transaction() -> Result<(), String> {
    let result = rollback_transaction_inner();
    // What waited for the commit goes with the transaction — unless this
    // only closed a nested SQL level.
    if !has_active_tx() {
        crate::interpreter::events::discard_pending();
    }
    result
}

fn rollback_transaction_inner() -> Result<(), String> {
    if crate::db::sql::has_active_tx() {
        return crate::db::sql::rollback_transaction();
    }

    let tx_id = get_current_tx_id().ok_or_else(|| "No active transaction".to_string())?;

    let database = database_name()?;
    // SEC-027: use the configured scheme.
    let url = db_url(&format!(
        "/_api/database/{}/transaction/{}/rollback",
        database, tx_id
    ));

    run_db_future(async move {
        let client = crate::interpreter::builtins::http_class::db_http_client();
        let response = send_with_db_auth_retry(|| client.request(reqwest::Method::POST, &url))
            .await
            .map_err(|e| format!("HTTP error: {}", e))?;
        let status = response.status();
        if !status.is_success() {
            let body = crate::interpreter::builtins::http_class::read_capped_text_async(response)
                .await
                .unwrap_or_default();
            return Err(format!(
                "Rollback transaction failed: {} - {}",
                status, body
            ));
        }

        CURRENT_TX.with(|tx| {
            tx.borrow_mut().take();
        });
        Ok(())
    })
}

/// Normalize a document key: "default:users/UUID" → "UUID" (strip everything up to last '/').
pub fn normalize_key(key: &str) -> &str {
    key.rsplit('/').next().unwrap_or(key)
}

/// Percent-encode a document key for safe interpolation as a single URL path
/// segment. `normalize_key` strips `/`-delimited segments (so a full `_id`
/// resolves to its last component and can't traverse to another collection),
/// but a key can still contain URL-significant characters (`?`, `#`, `%`,
/// spaces, control bytes). Without encoding, an attacker-controlled key —
/// e.g. from a request param passed to `Model.find` — could inject a query
/// string/fragment or otherwise reshape the SoliDB request URL. Encoding to
/// the unreserved set neutralizes that.
///
/// The pure-dot keys `.` and `..` contain nothing `urlencoding` escapes, and
/// the URL parser resolves them (and their `%2E` spellings) as dot segments —
/// `Model.find("..")` would address the collection endpoint instead of a
/// document. Those and the empty key are refused.
pub fn encode_key_for_url(key: &str) -> Result<String, String> {
    let key = normalize_key(key);
    if key.is_empty() || key == "." || key == ".." {
        return Err(format!(
            "invalid document key {:?}: empty, \".\" and \"..\" are not valid keys",
            key
        ));
    }
    Ok(urlencoding::encode(key).into_owned())
}

/// Extract the collection from an _id: "default:organisations/UUID" → "organisations"
fn collection_from_id(id: &str) -> &str {
    let prefix = id.split_once('/').map_or(id, |(prefix, _)| prefix);
    prefix
        .rsplit_once(':')
        .map_or(prefix, |(_, collection)| collection)
}

/// Extract class name from _id field: "default:organisations/UUID" → "Organisation"
fn class_name_from_id(id: &str) -> String {
    if id.contains('/') {
        super::relations::classify(collection_from_id(id))
    } else {
        "Instance".to_string()
    }
}

/// Convert a JSON document to a class instance with all fields set.
/// For included relations, the correct class is derived from the _id field.
pub fn json_doc_to_instance(class: &Rc<Class>, json: &serde_json::Value) -> Value {
    let target_class = resolve_instance_class(class, json);
    let mut instance = Instance::with_capacity(target_class.clone(), column_count(json));
    if let serde_json::Value::Object(map) = json {
        for (k, v) in map {
            // `as_str()` avoids cloning the key into an intermediate String
            // before `Into<SoliStr>` (short keys stay inline in EcoString).
            instance.set(k.as_str(), json_to_value(v));
        }
    }
    apply_instance_post_load(&target_class, &mut instance);
    Value::Instance(Rc::new(RefCell::new(instance)))
}

/// Like [`json_doc_to_instance`] but consumes the JSON tree so string fields
/// and keys move into Soli without cloning. Prefer this when the document is
/// owned (query result rows, batch transforms).
pub fn json_doc_to_instance_owned(class: &Rc<Class>, json: serde_json::Value) -> Value {
    let class = resolve_instance_class(class, &json);
    RowLoader::new(class).load(json)
}

/// Resolve metadata once per consecutive run of rows from the same
/// collection. Keep this local to a single result, never across reloads or
/// tenants. A type discriminator always goes through the full STI check.
pub(super) fn hydrate_documents(class: &Rc<Class>, rows: Vec<serde_json::Value>) -> Vec<Value> {
    let mut previous: Option<(Option<String>, RowLoader)> = None;
    rows.into_iter()
        .map(|row| {
            if row.get("type").is_some_and(serde_json::Value::is_string) {
                return json_doc_to_instance_owned(class, row);
            }
            let id = row.get("_id").and_then(serde_json::Value::as_str);
            if id.is_some_and(|id| !id.contains('/')) {
                return json_doc_to_instance_owned(class, row);
            }
            let collection = id.map(collection_from_id);
            if let Some((key, loader)) = &previous {
                if key.as_deref() == collection {
                    return loader.load(row);
                }
            }
            let loader = RowLoader::new(resolve_instance_class(class, &row));
            let key = collection.map(str::to_owned);
            let value = loader.load(row);
            previous = Some((key, loader));
            value
        })
        .collect()
}

/// Records of `class` from the rows of a real table.
pub(super) fn hydrate_cells(
    class: &Rc<Class>,
    found: crate::db::columns::ColumnRows<Option<Value>>,
) -> Vec<Value> {
    let names = found.names.iter().map(|name| (name.as_str().into(), None));
    let mut names: Vec<(SoliStr, Option<usize>)> = names.collect();
    let loader = RowLoader::new(class.clone());
    let mut records = Vec::with_capacity(found.rows.len());
    let mut in_place = false;
    for cells in found.rows {
        let record = match in_place {
            true => loader.load_slots(cells),
            false => loader.load_cells(&names, cells),
        };
        if records.is_empty() {
            // The class knows its fields by now, and the place of each: often
            // that of its value in the row.
            for (name, slot) in &mut names {
                *slot = record.fields.slot_of(name);
            }
            let mut slots = names.iter().enumerate();
            in_place = slots.all(|(index, (_, slot))| *slot == Some(index));
        }
        records.push(Value::Instance(Rc::new(RefCell::new(record))));
    }
    records
}

struct RowLoader {
    class: Rc<Class>,
    /// Each with what its values are sealed for.
    encrypted: Vec<(String, String)>,
    types: Option<super::attributes::AttributeTypes>,
    enums: Vec<(String, Rc<Class>)>,
    values: Vec<(String, String)>,
    model: bool,
}

impl RowLoader {
    fn new(class: Rc<Class>) -> Self {
        let (encrypted, types) = super::attributes::load_transforms(&class.name);
        Self {
            encrypted,
            types,
            enums: super::registry::get_enum_fields(&class.name),
            values: super::registry::get_value_fields(&class.name),
            model: class.is_model_subclass(),
            class,
        }
    }

    fn load(&self, json: serde_json::Value) -> Value {
        let mut instance = Instance::with_capacity(self.class.clone(), column_count(&json));
        if let serde_json::Value::Object(map) = json {
            for (k, v) in map {
                instance.set(k, json_to_value_owned(v));
            }
        }
        self.finish(&mut instance);
        Value::Instance(Rc::new(RefCell::new(instance)))
    }

    /// A row whose values are in the order of `names`, each with the slot its
    /// class keeps it in when that is known.
    fn load_cells(
        &self,
        names: &[(SoliStr, Option<usize>)],
        cells: Vec<Option<Value>>,
    ) -> Instance {
        let mut instance = Instance::with_capacity(self.class.clone(), names.len());
        instance.fields.open_slots();
        for ((name, slot), value) in names.iter().zip(cells) {
            let Some(value) = value else {
                continue;
            };
            match slot {
                Some(slot) => instance.fields.set_slot(*slot, value),
                None => instance.set(name.clone(), value),
            }
        }
        self.finish(&mut instance);
        instance
    }

    /// A row whose values are where the class keeps its fields.
    fn load_slots(&self, slots: Vec<Option<Value>>) -> Instance {
        let mut instance = Instance::from_slots(self.class.clone(), slots);
        self.finish(&mut instance);
        instance
    }

    fn finish(&self, instance: &mut Instance) {
        super::query_log::instantiated();
        // Decrypt declared `encrypts` fields. Best-effort: a value that isn't valid
        // ciphertext (e.g. legacy plaintext written before `encrypts` was added) is
        // left untouched rather than erroring the whole read.
        for (field, bound_to) in &self.encrypted {
            if let Some(Value::String(ciphertext)) = instance.get(field) {
                if let Ok(plaintext) =
                    crate::interpreter::builtins::crypto::decrypt_field(&ciphertext, bound_to)
                {
                    instance.set(field.as_str(), Value::String(plaintext.into()));
                }
            }
        }
        // Typed fields: JSON has no Decimal or DateTime, and a row written before
        // the field was typed holds what the form sent.
        if let Some(types) = &self.types {
            super::attributes::cast_instance(types, instance);
        }
        // Reconstruct declared `enum_field` columns: turn the stored tag string /
        // tagged object back into the enum value (e.g. "Active" → Status.Active).
        for (field, enum_class) in &self.enums {
            if let Some(stored @ (Value::String(_) | Value::Hash(_))) = instance.get(field) {
                let enum_value = crate::interpreter::value::build_enum_value(enum_class, &stored);
                instance.set(field.as_str(), enum_value);
            }
        }
        // `value_field` columns: the stored hash (or array of them) back into
        // value objects.
        for (field, spec) in &self.values {
            if let Some(stored @ (Value::Hash(_) | Value::Array(_))) = instance.get(field) {
                if let Some(value) = crate::interpreter::domain::hydrate_field(spec, &stored) {
                    instance.set(field.as_str(), value);
                }
            }
        }
        // Dirty-tracking baseline: what this record looked like in the database.
        if self.model {
            super::dirty::seed_snapshot(instance);
        }
    }
}
pub(super) fn apply_instance_post_load(target_class: &Rc<Class>, instance: &mut Instance) {
    RowLoader::new(target_class.clone()).finish(instance);
}

/// How many fields a row's document becomes: its key count. The instance's
/// map is sized for them up front — a schemaless model declares no field,
/// and its rows (`_key`, `_id`, `_rev`, the timestamps…) regrew the map at
/// their 4th and 8th key.
fn column_count(json: &serde_json::Value) -> usize {
    match json {
        serde_json::Value::Object(map) => map.len(),
        _ => 0,
    }
}

/// Resolve the correct class for a JSON document based on its `type`
/// discriminator (STI) or, failing that, its _id collection prefix.
/// Falls back to the given class when neither resolves.
fn resolve_instance_class(default_class: &Rc<Class>, json: &serde_json::Value) -> Rc<Class> {
    if let serde_json::Value::Object(map) = json {
        // STI: a `type` field naming a model class whose hierarchy actually
        // lives in this row's collection wins. The collection guard keeps a
        // user-data field that happens to be called `type` (e.g. an events
        // row with `type: "click"` — or even one naming an unrelated model)
        // from hijacking hydration.
        if let Some(serde_json::Value::String(type_name)) = map.get("type") {
            if let Some(class) = super::registry::get_model_class(type_name) {
                let type_collection = super::core::class_name_to_collection(&class.name);
                let lives_there = match map.get("_id").and_then(|v| v.as_str()) {
                    Some(id) => collection_from_id(id) == type_collection,
                    // A SQL row has no `_id`: it is in the collection of the
                    // class that read it.
                    None => {
                        super::core::class_name_to_collection(&default_class.name)
                            == type_collection
                    }
                };
                if lives_there {
                    return class;
                }
            }
        }
        if let Some(serde_json::Value::String(id)) = map.get("_id") {
            let class_name = class_name_from_id(id);
            if let Some(class) = super::registry::get_model_class(&class_name) {
                return class;
            }
        }
    }
    default_class.clone()
}

/// Execute query returning class instances with automatic collection creation.
pub fn exec_auto_collection_as_instances(
    sdbql: String,
    collection_name: &str,
    class: &Rc<Class>,
) -> Result<Value, String> {
    let values = hydrate_documents(
        class,
        exec_with_auto_collection(sdbql, None, collection_name)?,
    );
    Ok(Value::Array(Rc::new(RefCell::new(values))))
}

/// Execute query with binds returning class instances with automatic collection creation.
pub fn exec_auto_collection_as_instances_with_binds(
    sdbql: String,
    bind_vars: HashMap<String, serde_json::Value>,
    collection_name: &str,
    class: &Rc<Class>,
) -> Result<Value, String> {
    let values = hydrate_documents(
        class,
        exec_with_auto_collection(sdbql, Some(bind_vars), collection_name)?,
    );
    Ok(Value::Array(Rc::new(RefCell::new(values))))
}

/// Split one cursor response into `(rows, has_more, cursor_id)`.
///
/// The rows are *moved* out of the response object rather than cloned -- each
/// document would otherwise be deep-cloned before it is converted to a Soli
/// Value. A response that is not an object yields no rows and no continuation.
fn split_cursor_batch(json: serde_json::Value) -> (Vec<serde_json::Value>, bool, Option<String>) {
    let serde_json::Value::Object(mut map) = json else {
        return (Vec::new(), false, None);
    };
    let rows = match map.remove("result") {
        Some(serde_json::Value::Array(rows)) => rows,
        _ => Vec::new(),
    };
    let has_more = map
        .get("has_more")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let cursor_id = map
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    (rows, has_more, cursor_id)
}

/// Arm the durable-write tripwire for an SDBQL statement that writes
/// (`INSERT`, `UPDATE`, `REMOVE`, `UPSERT`, …): a bulk `update_all` /
/// `delete_all`, `db.query("INSERT …")`, an `@sdbql{}` write. Marked when the
/// statement is sent, not when it answers: a timed-out write may still land.
/// The scan skips strings and comments and costs a pass over the query text,
/// next to a network round-trip.
pub(crate) fn mark_if_sdbql_writes(sdbql: &str) {
    if crate::interpreter::builtins::solidb::sdbql_is_data_modification(sdbql) {
        mark_durable_write();
    }
}

/// Fast async query execution - uses server's tokio runtime.
/// Uses same HTTP client as HTTP.request for consistency.
pub fn exec_async_query_with_binds(
    sdbql: String,
    bind_vars: Option<HashMap<String, serde_json::Value>>,
) -> Result<Vec<serde_json::Value>, String> {
    // SQL adapters use the structured QueryBuilder path; raw SDBQL is SoliDB-only.
    if crate::db::is_sql() {
        return Err(
            "Raw SDBQL queries are SoliDB-only. On SQL adapters use the Model \
             query builder with hash-style `.where({ ... })`. \
             See docs/sql-adapter-design.md."
                .to_string(),
        );
    }
    mark_if_sdbql_writes(&sdbql);
    // Inside a SoliDB transaction every statement goes through it, so that
    // its writes roll back with the block: neither the native driver nor the
    // cursor endpoint knows about the transaction.
    if let Some(tx_id) = get_current_tx_id() {
        let log = super::query_log::is_enabled().then(|| (sdbql.clone(), bind_vars.clone()));
        let started = web_time::Instant::now();
        let (result, metrics) = observed(exec_query_in_transaction(
            &tx_id,
            &sdbql,
            bind_vars,
            log.is_some(),
        ));
        let duration = started.elapsed();
        let ms = duration.as_secs_f64() * 1000.0;
        crate::db::trace_query(
            &sdbql,
            crate::serve::slow_queries::Dialect::Sdbql,
            started,
            duration,
        );
        crate::metrics::Metrics::global().record_db_queries(duration);
        crate::serve::query_stats::record(&sdbql, crate::serve::slow_queries::Dialect::Sdbql, ms);
        if let Some((query, binds)) = log {
            super::query_log::measured(query, binds, ms, metrics);
        }
        return result;
    }
    // Get cached values (initialized on first use after .env is loaded)
    let url = get_cursor_url()?;

    let client = crate::interpreter::builtins::http_class::db_http_client();

    // Capture inputs for the dev-mode query log before the future moves them.
    let log_enabled = super::query_log::is_enabled();
    let log_query = if log_enabled {
        Some(sdbql.clone())
    } else {
        None
    };
    let log_binds = if log_enabled { bind_vars.clone() } else { None };
    // Always timed: the slow-query tracker needs the duration of every query,
    // and an `Instant` is all a fast one costs.
    let started = web_time::Instant::now();

    // Native driver: one MessagePack round trip on a pooled connection instead of
    // an HTTP cursor POST. Returns None when the driver is off or unusable, and
    // control falls through to the reqwest path below unchanged.
    // Asked first so the binds are only copied for a driver that could take
    // the query: the copy is per query.
    if driver::query_may_handle() {
        if let Some(result) = driver::query(&sdbql, bind_vars.clone()) {
            let duration = started.elapsed();
            let ms = duration.as_secs_f64() * 1000.0;
            crate::db::trace_query(
                &sdbql,
                crate::serve::slow_queries::Dialect::Sdbql,
                started,
                duration,
            );
            crate::metrics::Metrics::global().record_db_queries(duration);
            crate::serve::query_stats::record(
                &sdbql,
                crate::serve::slow_queries::Dialect::Sdbql,
                ms,
            );
            crate::serve::slow_queries::observe(
                &sdbql,
                crate::serve::slow_queries::Dialect::Sdbql,
                ms,
                || bind_vars,
            );
            if log_enabled {
                super::query_log::measured(
                    log_query.unwrap_or_default(),
                    log_binds,
                    ms,
                    result
                        .as_ref()
                        .map(|rows| QueryMetrics::rows(rows.len()))
                        .unwrap_or_default(),
                );
            }
            return result;
        }
    }

    // Taken before the text moves into the body; read back from the body the
    // first time this thread meets it.
    let stats_key = crate::serve::query_stats::key(&sdbql);
    let mut payload = serde_json::json!({ "query": sdbql });
    if log_enabled {
        payload["profile"] = serde_json::json!("counters");
    }
    // Diagnostic: SoliDB memoizes read-only cursor results per (db, query,
    // binds) and serves repeats with executionTimeMs 0. Measured worth 2.26x
    // on the benchmark's 50-row read (97,856 vs 43,356 req/s at the cursor
    // endpoint), and no other stack in that comparison has an equivalent —
    // PostgreSQL re-plans and re-executes every request. Set
    // SOLI_DB_NO_QUERY_CACHE=1 to opt out and see the uncached cost.
    if no_query_cache() {
        payload["cache"] = serde_json::Value::Bool(false);
    }
    if let Some(bv) = bind_vars {
        // Moved into the payload, not re-serialised from a borrow.
        payload["bindVars"] = serde_json::Value::Object(bv.into_iter().collect());
    }
    // `Bytes`, so each (auth-retry) attempt shares the body instead of
    // copying it — and the slow-query tracker can read the query back out of
    // it afterwards without the fast path keeping a copy.
    let body = bytes::Bytes::from(payload.to_string());
    let sent_body = body.clone();

    let future = async move {
        let resp = send_with_db_auth_retry(|| {
            client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(body.clone())
        })
        .await
        .map_err(|e| format!("HTTP error: {}", e))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = crate::interpreter::builtins::http_class::read_capped_text_async(resp)
                .await
                .unwrap_or_default();
            return Err(format_query_http_failure(status, &body));
        }

        let (json, len) = read_cursor(resp).await?;
        let mut metrics = if log_enabled {
            QueryMetrics::cursor(&json, len)
        } else {
            QueryMetrics::default()
        };
        let (mut rows, mut has_more, mut cursor_id) = split_cursor_batch(json);

        // Drain the cursor. SoliDB caps each batch at `batchSize` (default
        // 1000) and, when rows remain, sets `has_more` plus a cursor `id` to be
        // followed via `PUT /_api/cursor/{id}`. Reading only the first batch
        // silently truncated every ORM read larger than one batch --
        // `Model.all`, an unbounded `.where`, a `grouped {}` flush, an SDBQL
        // literal -- and did so *intermittently*, because a query-cache hit
        // returns the whole set with `has_more: false`. `SoliDBClient::query`
        // has drained since the graph-build fix; this is the same loop for the
        // async ORM path, which is the default transport. A single-batch read
        // never enters the loop, so the common case is unchanged.
        while has_more {
            let Some(id) = cursor_id.as_deref() else {
                // `has_more` with no cursor id: there is nothing left to ask
                // for, and looping on it would spin forever.
                break;
            };
            let next_url = db_url(&format!("/_api/cursor/{}", urlencoding::encode(id)));
            let resp = send_with_db_auth_retry(|| client.put(&next_url))
                .await
                .map_err(|e| format!("HTTP error: {}", e))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let body = crate::interpreter::builtins::http_class::read_capped_text_async(resp)
                    .await
                    .unwrap_or_default();
                return Err(format_query_http_failure(status, &body));
            }
            let (batch, len) = read_cursor(resp).await?;
            if let Some(size) = &mut metrics.db_bytes {
                *size += len as u64;
            }
            let (batch_rows, more, next_id) = split_cursor_batch(batch);
            rows.extend(batch_rows);
            has_more = more;
            cursor_id = next_id;
        }
        if metrics.documents_returned.is_some() {
            metrics.documents_returned = Some(rows.len() as u64);
        }
        Ok((rows, metrics))
    };

    let (result, metrics) = observed(run_db_future(future));

    record_sdbql_observations(
        stats_key, started, &sent_body, log_query, log_binds, metrics,
    );

    result
}

/// Run one SDBQL statement inside the open SoliDB transaction `tx_id`.
///
/// The server stages the statement's writes on the transaction, so an
/// `update_all`, a `delete_all` or an `@sdbql{}` write made inside a
/// `transaction` block commits and rolls back with the block's other writes.
/// Every query used to go to the cursor endpoint or the native driver, outside
/// the transaction: such a write applied at once and survived the rollback.
/// A read runs on committed data, as on the cursor endpoint, so it does not
/// see the transaction's own writes. The endpoint answers with every row at
/// once: there is no cursor to drain.
fn exec_query_in_transaction(
    tx_id: &str,
    sdbql: &str,
    bind_vars: Option<HashMap<String, serde_json::Value>>,
    log_enabled: bool,
) -> Result<(Vec<serde_json::Value>, QueryMetrics), String> {
    let url = db_url(&format!(
        "/_api/database/{}/transaction/{}/query",
        database_name()?,
        tx_id
    ));
    let mut payload = serde_json::json!({ "query": sdbql });
    if log_enabled {
        payload["profile"] = serde_json::json!("counters");
    }
    if let Some(bv) = bind_vars {
        // `bind_vars`, not the cursor's `bindVars`: SoliDB up to 2.9.0 reads
        // only this spelling here and drops the other without a word, and a
        // bind variable it does not have evaluates to null — `update_all`
        // updated nothing and `find_by` found nothing, silently.
        payload["bind_vars"] = serde_json::Value::Object(bv.into_iter().collect());
    }
    let body = bytes::Bytes::from(payload.to_string());
    let client = crate::interpreter::builtins::http_class::db_http_client();
    run_db_future(async move {
        let resp = send_with_db_auth_retry(|| {
            client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(body.clone())
        })
        .await
        .map_err(|e| format!("HTTP error: {}", e))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = crate::interpreter::builtins::http_class::read_capped_text_async(resp)
                .await
                .unwrap_or_default();
            return Err(format_query_http_failure(status, &body));
        }
        let (mut json, len) = read_cursor(resp).await?;
        let metrics = if log_enabled {
            QueryMetrics::cursor(&json, len)
        } else {
            QueryMetrics::default()
        };
        match json.get_mut("result").map(serde_json::Value::take) {
            Some(serde_json::Value::Array(rows)) => Ok((rows, metrics)),
            _ => Err("transactional query: the response has no result rows".to_string()),
        }
    })
}

async fn read_cursor(resp: reqwest::Response) -> Result<(serde_json::Value, usize), String> {
    let bytes = resp.bytes().await.map_err(|e| format!("JSON error: {e}"))?;
    serde_json::from_slice(&bytes)
        .map(|value| (value, bytes.len()))
        .map_err(|e| format!("JSON error: {e}"))
}

// Futures can resume on a different runtime. Return plain counters through
// the future, then update the caller's request-local context after the join.
fn observed<T>(result: Result<(T, QueryMetrics), String>) -> (Result<T, String>, QueryMetrics) {
    match result {
        Ok((value, metrics)) => (Ok(value), metrics),
        Err(e) => (Err(e), QueryMetrics::default()),
    }
}

/// Feed query statistics, the slow-query tracker and metrics. Trace spans
/// are independent of the dev query log and never require rendering binds.
fn record_sdbql_observations(
    stats_key: Option<u64>,
    started: web_time::Instant,
    sent_body: &bytes::Bytes,
    log_query: Option<String>,
    log_binds: Option<HashMap<String, serde_json::Value>>,
    metrics: QueryMetrics,
) {
    let duration = started.elapsed();
    let elapsed = duration.as_secs_f64() * 1000.0;
    crate::serve::query_stats::record_key(
        stats_key,
        crate::serve::slow_queries::Dialect::Sdbql,
        elapsed,
        || sent_query(sent_body),
    );
    if crate::serve::slow_queries::is_slow(elapsed) {
        observe_sent_query(sent_body, elapsed);
    }

    if crate::serve::span_log::is_enabled() {
        let query = log_query
            .as_deref()
            .map(std::borrow::Cow::Borrowed)
            .or_else(|| sent_query(sent_body).map(std::borrow::Cow::Owned));
        if let Some(q) = query {
            crate::db::trace_query(
                &q,
                crate::serve::slow_queries::Dialect::Sdbql,
                started,
                duration,
            );
        }
    }
    if let Some(q) = log_query {
        super::query_log::measured(q, log_binds, elapsed, metrics);
    }
    crate::metrics::Metrics::global().record_db_queries(duration);
}

/// Simple async query without bind variables - convenience wrapper.
pub fn exec_async_query(sdbql: String) -> Result<Value, String> {
    // Consuming conversion: moves string bytes into Soli Values.
    let values: Vec<Value> = exec_async_query_with_binds(sdbql, None)?
        .into_iter()
        .map(json_to_value_owned)
        .collect();
    Ok(Value::Array(Rc::new(RefCell::new(values))))
}

/// The query text of a cursor request body that was sent.
fn sent_query(body: &[u8]) -> Option<String> {
    let payload = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    payload.get("query")?.as_str().map(str::to_string)
}

/// Hand a slow cursor query to the slow-query tracker, reading the query and
/// its binds back out of the request body that was sent.
fn observe_sent_query(body: &[u8], ms: f64) {
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(body) else {
        return;
    };
    let query = payload.get("query").and_then(|q| q.as_str()).unwrap_or("");
    crate::serve::slow_queries::observe(
        query,
        crate::serve::slow_queries::Dialect::Sdbql,
        ms,
        || {
            payload
                .get("bindVars")
                .and_then(|b| b.as_object())
                .map(|b| b.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        },
    );
}

/// Async query returning raw JSON string (no Value conversion - fastest).
/// Uses same HTTP client as HTTP.request for consistency.
/// The bound values a raw query is given (`db_query_raw(q, binds)`,
/// `Model.transaction(q, binds)`): a hash of name → value, `"x"` for `@x`, a
/// model class standing for its collection's name (`DOC_AS_OF(@c, …)`).
/// SoliDB binds no collection: `FOR d IN @c` walks the value. `nil` or no
/// hash: none.
pub fn raw_query_binds(
    value: Option<&Value>,
    caller: &str,
) -> Result<Option<HashMap<String, serde_json::Value>>, String> {
    let hash = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Hash(hash)) => hash,
        Some(other) => {
            return Err(format!(
                "{caller} expects its bound values as a hash ({{\"name\": value}}), got {}",
                other.type_name()
            ))
        }
    };
    let mut binds = HashMap::new();
    for (key, value) in hash.borrow().iter() {
        let crate::interpreter::value::HashKey::String(name) = key else {
            return Err(format!("{caller}: a bound value's name must be a string"));
        };
        let json = match value {
            Value::Class(class) => {
                serde_json::Value::String(super::core::class_name_to_collection(&class.name))
            }
            other => crate::interpreter::value::value_to_json(other)?,
        };
        binds.insert(name.to_string(), json);
    }
    Ok((!binds.is_empty()).then_some(binds))
}

pub fn exec_async_query_raw(
    sdbql: String,
    bind_vars: Option<HashMap<String, serde_json::Value>>,
) -> Result<Value, String> {
    mark_if_sdbql_writes(&sdbql);
    // In a transaction, through it (see `exec_query_in_transaction`), answered
    // in the cursor's shape.
    if get_current_tx_id().is_some() {
        let rows = exec_async_query_with_binds(sdbql, bind_vars)?;
        return Ok(Value::String(
            serde_json::json!({ "result": rows }).to_string().into(),
        ));
    }
    // Get cached values (initialized on first use after .env is loaded)
    let url = get_cursor_url()?;
    // SEC-036: build the JSON body with serde_json so the SDBQL value is
    // escaped correctly. The previous `format!` used a `r#"\"#` replacement
    // (a single backslash), which produced malformed JSON for any quoted
    // SDBQL and let a `"` in the input inject sibling fields into the body.
    let stats_key = crate::serve::query_stats::key(&sdbql);
    let log_enabled = super::query_log::is_enabled();
    let log_binds = if log_enabled { bind_vars.clone() } else { None };
    let mut payload = serde_json::json!({ "query": sdbql });
    if log_enabled {
        payload["profile"] = serde_json::json!("counters");
    }
    if let Some(binds) = bind_vars {
        payload["bindVars"] = serde_json::Value::Object(binds.into_iter().collect());
    }
    let body = serde_json::to_string(&payload).map_err(|e| e.to_string())?;

    let log_query = if log_enabled {
        Some(sdbql.clone())
    } else {
        None
    };
    let started = web_time::Instant::now();
    // `Bytes`: each attempt and the slow-query tracker share one buffer.
    let body = bytes::Bytes::from(body);
    let sent_body = body.clone();

    let client = crate::interpreter::builtins::http_class::db_http_client();
    let result = run_db_future(async move {
        let resp = send_with_db_auth_retry(|| {
            client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(body.clone())
        })
        .await
        .map_err(|e| format!("HTTP error: {}", e))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = crate::interpreter::builtins::http_class::read_capped_text_async(resp)
                .await
                .unwrap_or_default();
            return Err(format_query_http_failure(status, &body));
        }

        let text = crate::interpreter::builtins::http_class::read_capped_text_async(resp)
            .await
            .map_err(|e| format!("Read error: {}", e))?;
        whole_json_object(&text)?;
        Ok(text)
    })
    .map(|text| Value::String(text.into()));

    let metrics = match &result {
        Ok(Value::String(text)) if log_enabled => QueryMetrics::raw(text),
        _ => QueryMetrics::default(),
    };
    record_sdbql_observations(
        stats_key, started, &sent_body, log_query, log_binds, metrics,
    );

    result
}

/// Hardcoded query - exact same pattern as HTTP.request for comparison.
pub fn exec_query_hardcoded(sdbql: String) -> Result<Value, String> {
    mark_if_sdbql_writes(&sdbql);
    // Use environment variables for credentials
    let host = crate::platform::env::var("SOLIDB_HOST")
        .unwrap_or_else(|_| "http://localhost:6745".to_string());
    let api_key = crate::platform::env::var("SOLIDB_API_KEY").unwrap_or_else(|_| {
        eprintln!("WARNING: SOLIDB_API_KEY not set, database queries will fail");
        String::new()
    });
    // SEC-036: same hand-rolled-JSON anti-pattern as exec_async_query_raw —
    // build the body with serde_json so backslashes, control chars, and
    // unicode in the SDBQL are escaped correctly.
    let body =
        serde_json::to_string(&serde_json::json!({ "query": sdbql })).map_err(|e| e.to_string())?;

    let client = crate::interpreter::builtins::http_class::db_http_client();
    let db_name =
        crate::platform::env::var("SOLIDB_DATABASE").unwrap_or_else(|_| "solipay".to_string());
    let url = format!(
        "{}/_api/database/{}/cursor",
        host.trim_end_matches('/'),
        db_name
    );
    let started = web_time::Instant::now();
    let result = run_db_future(async move {
        let request = client
            .post(url)
            .header("Content-Type", "application/json")
            .header("X-API-Key", api_key)
            .body(body);

        let resp = request.send().await.map_err(|e| e.to_string())?;
        // The status was discarded here, so a refusal with an empty body —
        // which is exactly what a 401 from SoliDB looks like — came back as
        // an empty string, indistinguishable from an empty result set. The
        // caller's contract is that this never returns nothing: either the
        // server's JSON, or a legible error. `exec_async_query_raw` has
        // always done this; this path was simply missing it.
        if !resp.status().is_success() {
            let status = resp.status();
            let body = crate::interpreter::builtins::http_class::read_capped_text_async(resp)
                .await
                .unwrap_or_default();
            return Err(format_query_http_failure(status, &body));
        }
        crate::interpreter::builtins::http_class::read_capped_text_async(resp)
            .await
            .map_err(|e| e.to_string())
    });
    let duration = started.elapsed();
    crate::db::trace_query(
        &sdbql,
        crate::serve::slow_queries::Dialect::Sdbql,
        started,
        duration,
    );
    crate::metrics::Metrics::global().record_db_queries(duration);
    if super::query_log::is_enabled() {
        let metrics = result
            .as_ref()
            .map(|text| QueryMetrics::raw(text))
            .unwrap_or_default();
        super::query_log::measured(sdbql, None, duration.as_secs_f64() * 1000., metrics);
    }
    result.map(|text| Value::String(text.into()))
}

fn is_collection_not_found_error(error: &str) -> bool {
    let error_lower = error.to_lowercase();
    error_lower.contains("collection")
        && (error_lower.contains("not found")
            || error_lower.contains("not exist")
            || error_lower.contains("does not exist")
            || error_lower.contains("unknown collection"))
}

fn is_database_not_found_error(error: &str) -> bool {
    let error_lower = error.to_lowercase();
    error_lower.contains("database")
        && (error_lower.contains("not found")
            || error_lower.contains("not exist")
            || error_lower.contains("does not exist")
            || error_lower.contains("unknown database"))
}

/// True when an operation failed because the target collection *or* its parent
/// database does not exist yet. Both are auto-created on first use, so the
/// document/query call sites retry through `create_collection_sync` (which now
/// also creates the database) on either condition.
fn is_missing_collection_or_database_error(error: &str) -> bool {
    is_collection_not_found_error(error) || is_database_not_found_error(error)
}

/// Create the configured database. Mirrors `create_collection_sync`: a 409
/// (already exists) is treated as success so concurrent first-callers race
/// cleanly, and the database is created on first use the same way collections
/// are created on demand.
fn create_database_sync(name: &str) -> Result<bool, String> {
    // SEC-027: preserve the operator-set scheme (or pick https for
    // remote, http for loopback) instead of forcing http://.
    let (scheme, host) = solidb_scheme_host();
    // Note: `/_api/databases` (plural) is GET-only (list); creation is a POST
    // to the singular `/_api/database`.
    let url = format!("{}{}/_api/database", scheme, host);

    let body = serde_json::json!({ "name": name }).to_string();

    let client = crate::interpreter::builtins::http_class::db_http_client();

    run_db_future(async move {
        let resp = send_with_db_auth_retry(|| {
            client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(body.clone())
        })
        .await
        .map_err(|e| format!("HTTP error: {}", e))?;

        if !resp.status().is_success() {
            let status = resp.status();
            // 409 = database already exists — exactly the state we want.
            if status == reqwest::StatusCode::CONFLICT {
                return Ok(false);
            }
            let body = crate::interpreter::builtins::http_class::read_capped_text_async(resp)
                .await
                .unwrap_or_default();
            return Err(format!("Create database failed: {} - {}", status, body));
        }

        Ok(true)
    })
}

/// A tenant database of a test run was just created: run the migrations that
/// declare its connection, as `soli db:migrate --tenant` does for a real one —
/// its unique indexes and typed collections are part of what specs check. On a
/// thread of its own: a spec's request state is not a migration's.
#[cfg(not(target_arch = "wasm32"))]
fn migrate_test_tenant(database: &str) -> Result<(), String> {
    use crate::db::tenancy;
    let (Some(worker), Some(app), Some(tenant)) = (
        tenancy::test_worker(),
        tenancy::test_app(),
        tenancy::current(),
    ) else {
        return Ok(());
    };
    if !database.contains(tenancy::TEST_MARKER) {
        return Ok(());
    }
    let connection = crate::db::active_connection_name();
    let app_id = crate::serve::tenant::current_id();
    let run = move || {
        tenancy::set_test_worker(&worker);
        tenancy::set(Some(tenant));
        crate::db::with_connection(&connection, || {
            let config = crate::migration::DbConfig::from_env(&app);
            crate::migration::MigrationRunner::new(config, &app)
                .quiet(true)
                .migrate_up()
                .map(|_| ())
        })
    };
    std::thread::Builder::new()
        .stack_size(crate::serve::server_constants::worker_stack_bytes())
        .spawn(move || crate::serve::tenant::scoped(app_id, run))
        .map_err(|e| format!("tenant test database: {e}"))?
        .join()
        .unwrap_or_else(|_| Err("the migration panicked".to_string()))
        .map_err(|e| format!("migrating the tenant test database {database}: {e}"))
}

/// Make sure `name` exists, creating it (and its database) if not.
///
/// The changefeed refuses a subscription to a collection that does not exist
/// yet, and the job engine's `_jobs` only appears on the first enqueue — so an
/// app that has never run a job could never subscribe, which is exactly the
/// idle case the subscription exists to make cheap. An existing collection
/// answers 409, which this treats as success.
pub fn ensure_collection(name: &str) -> Result<(), String> {
    match create_collection_sync(name) {
        Ok(()) => Ok(()),
        Err(e) if e.contains("409") || e.to_lowercase().contains("already exists") => Ok(()),
        Err(e) => Err(e),
    }
}

/// Make sure a hash index on `field` exists for `collection`.
///
/// `create_index_sync` already treats 409 as success, so this is idempotent and
/// safe to call on every boot. Exposed because the job queue needs it on the
/// SoliDB backend: `store::ensure_sql_indexes` only ever ran in the SQL branch
/// of `enqueue`, so a SoliDB app indexed nothing and every claim scanned the
/// whole collection — measured at 738ms against 128k rows, on every poll.
pub fn ensure_index(collection: &str, field: &str) -> Result<(), String> {
    create_index_sync(collection, field)
}

/// Create a collection, auto-creating the parent database first if it does not
/// exist yet. The collection endpoint returns 404 (or a database-not-found
/// message) when the database path is missing; in that case we create the
/// database and retry the collection creation once.
fn create_collection_sync(name: &str) -> Result<(), String> {
    let result = match try_create_collection_once(name) {
        Err(e) if is_database_not_found_error(&e) => {
            let database = database_name()?;
            let created = create_database_sync(&database)?;
            #[cfg(not(target_arch = "wasm32"))]
            if created {
                migrate_test_tenant(&database)?;
            }
            #[cfg(target_arch = "wasm32")]
            let _: bool = created;
            try_create_collection_once(name)
        }
        other => other,
    };
    if result.is_ok() && super::registry::get_collection_type(name).as_deref() == Some("edge") {
        // Without _from/_to indexes the DB falls back to a full edge scan per
        // traversal. Best-effort: a failure here must not fail the write that
        // triggered the auto-create.
        for field in ["_from", "_to"] {
            if let Err(e) = create_index_sync(name, field) {
                eprintln!(
                    "WARNING: could not create {} index on '{}': {}",
                    field, name, e
                );
            }
        }
    }
    result
}

/// Best-effort hash-index creation used by the edge auto-create path.
/// A create-index refusal that only says the index is already there.
fn index_already_exists(status: u16, body: &str) -> bool {
    status == 409 || (status == 400 && body.to_ascii_lowercase().contains("already exists"))
}

fn create_index_sync(collection: &str, field: &str) -> Result<(), String> {
    post_index_sync(
        collection,
        serde_json::json!({
            "name": format!("idx_{}_{}", collection, field.trim_start_matches('_')),
            "field": field,
            "type": "hash",
            "unique": false,
        }),
    )
}

/// A sorted ("persistent") index named `name` on `fields`, in that order,
/// made unless it exists. A hash index (`ensure_index`) only answers
/// equality; a query that also filters a range or sorts (the job queue's
/// claim: `state IN … AND run_at <= now SORT priority, run_at`) needs this.
pub fn ensure_sorted_index(collection: &str, name: &str, fields: &[&str]) -> Result<(), String> {
    post_index_sync(
        collection,
        serde_json::json!({
            "name": name,
            "fields": fields,
            "type": "persistent",
            "unique": false,
        }),
    )
}

fn post_index_sync(collection: &str, index: serde_json::Value) -> Result<(), String> {
    let (scheme, host) = solidb_scheme_host();
    let database = database_name()?;
    let url = format!(
        "{}{}/_api/database/{}/index/{}",
        scheme, host, database, collection
    );
    let body = index.to_string();

    let client = crate::interpreter::builtins::http_class::db_http_client();

    run_db_future(async move {
        let resp = send_with_db_auth_retry(|| {
            client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(body.clone())
        })
        .await
        .map_err(|e| format!("HTTP error: {}", e))?;

        // 409 = index already exists — fine.
        if !resp.status().is_success() && resp.status() != reqwest::StatusCode::CONFLICT {
            let status = resp.status();
            let body = crate::interpreter::builtins::http_class::read_capped_text_async(resp)
                .await
                .unwrap_or_default();
            // Current SoliDB answers an existing index with a 400 that says
            // so, not a 409. Treated as a failure, every boot of every app
            // logged "could not index / could not prepare … already exists"
            // for each internal collection, and a caller that stops on the
            // error (a push subscription) failed outright.
            if index_already_exists(status.as_u16(), &body) {
                return Ok(());
            }
            return Err(format!("Create index failed: {} - {}", status, body));
        }
        Ok(())
    })
}

fn try_create_collection_once(name: &str) -> Result<(), String> {
    // SEC-027: preserve the operator-set scheme (or pick https for
    // remote, http for loopback) instead of forcing http://.
    let (scheme, host) = solidb_scheme_host();
    let database = database_name()?;
    let url = format!("{}{}/_api/database/{}/collection", scheme, host, database);

    // Send the declared collection type ("edge", "timeseries", ...) when the
    // model's class-body DSL registered one — the DB only applies type-driven
    // behavior (e.g. insert-only) when the collection is created with it.
    let body = match super::registry::get_collection_type(name) {
        Some(ctype) => serde_json::json!({ "name": name, "type": ctype }).to_string(),
        None => serde_json::json!({ "name": name }).to_string(),
    };

    let client = crate::interpreter::builtins::http_class::db_http_client();

    run_db_future(async move {
        let resp = send_with_db_auth_retry(|| {
            client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(body.clone())
        })
        .await
        .map_err(|e| format!("HTTP error: {}", e))?;

        if !resp.status().is_success() {
            let status = resp.status();
            // 409 = collection already exists — that's exactly the state the
            // auto-create path wants to reach. Treat as success so the caller
            // retries the original query against the now-known-to-exist
            // collection instead of bubbling a fake failure.
            if status == reqwest::StatusCode::CONFLICT {
                return Ok(());
            }
            let body = crate::interpreter::builtins::http_class::read_capped_text_async(resp)
                .await
                .unwrap_or_default();
            // A 404 on the collection endpoint means the parent database path
            // is missing. Surface it as a database-not-found so the caller
            // creates the database first and retries.
            if status == reqwest::StatusCode::NOT_FOUND || is_database_not_found_error(&body) {
                return Err(format!("Database not found: {} - {}", status, body));
            }
            return Err(format!("Create collection failed: {} - {}", status, body));
        }

        Ok(())
    })
}

/// `(scheme, host)` of the SoliDB HTTP API, from `SOLIDB_HOST` (default
/// `http://localhost:6745`), parsed once per process. The model layer latches
/// the database address at first use anyway (see the desktop boot ordering),
/// so re-reading the environment and re-parsing it on every call bought
/// nothing.
fn solidb_scheme_host() -> &'static (String, String) {
    static BASE: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();
    BASE.get_or_init(|| {
        let raw = crate::platform::env::var("SOLIDB_HOST")
            .unwrap_or_else(|_| "http://localhost:6745".to_string());
        super::db_config::parse_solidb_host(&raw)
    })
}

/// The JSON of a successful answer. Only a 204 may be empty: an empty 200 is
/// not SoliDB's, and read as "done" it answered `true` for a write nobody made.
fn answered_json(status: reqwest::StatusCode, text: &str) -> Result<serde_json::Value, String> {
    if text.is_empty() && status == reqwest::StatusCode::NO_CONTENT {
        return Ok(serde_json::Value::Null);
    }
    serde_json::from_str(text).map_err(|e| format!("JSON error: {}", e))
}

/// The text of an answer handed on without being parsed, checked at both ends:
/// a proxy's page, or a listing that stops in the middle, is not one.
fn whole_json_object(text: &str) -> Result<(), String> {
    let text = text.trim();
    if text.starts_with('{') && text.ends_with('}') {
        return Ok(());
    }
    Err("JSON error: the answer is not a JSON object".to_string())
}

/// Generic JSON request against a database-scoped API path (used by the
/// columnar/vector/geo model layers). `path_suffix` is appended to
/// `/_api/database/{db}` (so pass e.g. "/columnar/page_views/insert").
/// Returns the parsed JSON body; non-2xx surfaces as Err with the body text.
pub fn exec_db_api_request(
    method: reqwest::Method,
    path_suffix: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    // These endpoints (vector/hybrid/geo search, columnar, index sync) only
    // exist on SoliDB. Without this gate a SQL connection would post to the
    // env-default SOLIDB_HOST — a database the user never configured.
    if crate::db::is_sql() {
        return Err(format!(
            "This operation requires SoliDB ({} is the active adapter): \
             vector/hybrid/geo search, columnar, and index APIs are not \
             available on SQL connections.",
            crate::db::adapter_label()
        ));
    }
    let (scheme, host) = solidb_scheme_host();
    let database = database_name()?;
    let url = format!(
        "{}{}/_api/database/{}{}",
        scheme, host, database, path_suffix
    );

    let body_str = body.map(|b| b.to_string());
    let client = crate::interpreter::builtins::http_class::db_http_client();

    run_db_future(async move {
        let resp = send_with_db_auth_retry(|| {
            let mut req = client.request(method.clone(), &url);
            if let Some(ref b) = body_str {
                req = req
                    .header("Content-Type", "application/json")
                    .body(b.clone());
            }
            req
        })
        .await
        .map_err(|e| format!("HTTP error: {}", e))?;

        let status = resp.status();
        let text = crate::interpreter::builtins::http_class::read_capped_text_async(resp).await;
        if !status.is_success() {
            return Err(format!("{} - {}", status, text.unwrap_or_default()));
        }
        answered_json(status, &text?)
    })
}

/// Prune a (timeseries) collection: delete every document whose UUIDv7 key
/// embeds a timestamp older than `older_than_iso` (RFC3339). Returns the
/// number of deleted documents. A missing collection prunes to 0 rather than
/// erroring — nothing to delete is a success for retention.
pub fn exec_prune(collection: &str, older_than_iso: &str) -> Result<i64, String> {
    // A SQL-bound model would prune the same-named collection of whatever
    // SoliDB the environment points at — by default the local one.
    if collection_is_sql(collection) {
        return Err(
            "prune() is SoliDB-only: on a SQL connection delete the rows with \
                    `.where({ … }).delete_all`"
                .to_string(),
        );
    }
    mark_durable_write();
    let (scheme, host) = solidb_scheme_host();
    let database = database_name()?;
    let url = format!(
        "{}{}/_api/database/{}/collection/{}/prune",
        scheme, host, database, collection
    );

    let body = serde_json::json!({ "older_than": older_than_iso }).to_string();

    let client = crate::interpreter::builtins::http_class::db_http_client();

    run_db_future(async move {
        let resp = send_with_db_auth_retry(|| {
            client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(body.clone())
        })
        .await
        .map_err(|e| format!("HTTP error: {}", e))?;

        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(0);
        }
        let text = crate::interpreter::builtins::http_class::read_capped_text_async(resp)
            .await
            .unwrap_or_default();
        if !status.is_success() {
            return Err(format!("Prune failed: {} - {}", status, text));
        }
        let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        Ok(json
            .get("deleted")
            .or_else(|| json.get("count"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0))
    })
}

/// Execute query with automatic collection creation on collection-related error.
/// This is used for Model operations to auto-create collections when they don't exist.
/// Returns mock data if registered for the query.
pub fn exec_with_auto_collection(
    sdbql: String,
    bind_vars: Option<HashMap<String, serde_json::Value>>,
    collection_name: &str,
) -> Result<Vec<serde_json::Value>, String> {
    // Check for mock response first
    if let Some(mock_results) = get_mock_for_query(&sdbql) {
        return Ok(mock_results);
    }

    let result = exec_async_query_with_binds(sdbql.clone(), bind_vars.clone());

    if let Err(ref e) = result {
        if is_missing_collection_or_database_error(e) {
            if let Err(create_err) = create_collection_sync(collection_name) {
                return Err(format!(
                    "Collection '{}' (or its database) not found, and failed to create it: {}",
                    collection_name, create_err
                ));
            }
            return exec_async_query_with_binds(sdbql, bind_vars);
        }
    }

    result
}

/// Execute query returning Value with automatic collection creation.
pub fn exec_auto_collection(sdbql: String, collection_name: &str) -> Result<Value, String> {
    exec_values_with_auto_collection(sdbql, None, collection_name)
        .map(|values| Value::Array(Rc::new(RefCell::new(values))))
}

/// [`exec_with_auto_collection`] for a caller that wants Soli values.
///
/// On the native driver the rows are decoded straight from MessagePack into
/// Soli values (`driver::query_values`), skipping the `serde_json::Value`
/// tree the JSON path builds and then converts — the largest per-row cost of
/// a plain read. Everything that path does not cover (a registered mock, a
/// SQL adapter, a missing collection to create, the HTTP transport) takes the
/// JSON path below, unchanged.
fn exec_values_with_auto_collection(
    sdbql: String,
    bind_vars: Option<HashMap<String, serde_json::Value>>,
    collection_name: &str,
) -> Result<Vec<Value>, String> {
    // Not in a transaction: the driver does not know about it, and the JSON
    // path below routes the statement through it.
    if get_current_tx_id().is_none()
        && driver::query_may_handle()
        && !crate::db::is_sql()
        && get_mock_for_query(&sdbql).is_none()
    {
        let log_enabled = super::query_log::is_enabled();
        let log_binds = if log_enabled { bind_vars.clone() } else { None };
        let started = web_time::Instant::now();
        if let Some(result) = driver::query_values(&sdbql, bind_vars.clone()) {
            let duration = started.elapsed();
            let ms = duration.as_secs_f64() * 1000.0;
            crate::db::trace_query(
                &sdbql,
                crate::serve::slow_queries::Dialect::Sdbql,
                started,
                duration,
            );
            crate::metrics::Metrics::global().record_db_queries(duration);
            crate::serve::query_stats::record(
                &sdbql,
                crate::serve::slow_queries::Dialect::Sdbql,
                ms,
            );
            crate::serve::slow_queries::observe(
                &sdbql,
                crate::serve::slow_queries::Dialect::Sdbql,
                ms,
                || bind_vars.clone(),
            );
            if log_enabled {
                super::query_log::measured(
                    sdbql.clone(),
                    log_binds,
                    ms,
                    result
                        .as_ref()
                        .map(|rows| QueryMetrics::rows(rows.len()))
                        .unwrap_or_default(),
                );
            }
            match result {
                // Let the JSON path create the collection and retry.
                Err(ref e) if is_missing_collection_or_database_error(e) => {}
                other => return other,
            }
        }
    }
    exec_with_auto_collection(sdbql, bind_vars, collection_name)
        .map(|rows| rows.into_iter().map(json_to_value_owned).collect())
}

/// Execute query with binds returning Value with automatic collection creation.
pub fn exec_auto_collection_with_binds(
    sdbql: String,
    bind_vars: HashMap<String, serde_json::Value>,
    collection_name: &str,
) -> Result<Value, String> {
    exec_values_with_auto_collection(sdbql, Some(bind_vars), collection_name)
        .map(|values| Value::Array(Rc::new(RefCell::new(values))))
}

/// Native-driver dispatch.
///
/// Each `driver_*` helper returns `Some(result)` when the native SoliDB driver
/// transport handled the operation and `None` when the caller should fall
/// through to HTTP — which is always the case unless the crate was built with
/// `--features solidb-driver` and `SOLI_DB_DRIVER` is not `0`. Keeping the
/// fallback in the type means the driver can only change the transport, never
/// the semantics.
mod driver {
    use serde_json::Value;

    #[cfg(feature = "solidb-driver")]
    use crate::solidb_driver as imp;

    #[cfg(feature = "solidb-driver")]
    fn document<T>(
        method: &str,
        collection: &str,
        run: impl FnOnce() -> Option<Result<T, String>>,
    ) -> Option<Result<T, String>> {
        let start = super::super::query_log::is_enabled().then(web_time::Instant::now);
        let result = run()?;
        if let Some(start) = start {
            // Document modification replies are acknowledgements. Only a
            // successful GET returns a data row.
            super::super::query_log::measured(
                format!("{method} {collection}"),
                None,
                start.elapsed().as_secs_f64() * 1000.,
                crate::performance::Metrics::rows(usize::from(method == "GET" && result.is_ok())),
            );
        }
        Some(result)
    }

    // Each wrapper takes the URL the HTTP path would have used, so a refusal
    // reads exactly as it does over HTTP (see `DriverFailure`).
    pub fn insert(
        c: &str,
        doc: &Value,
        key: Option<&str>,
        url: &str,
    ) -> Option<Result<Value, String>> {
        #[cfg(feature = "solidb-driver")]
        return document("POST", c, || {
            imp::try_insert(c, doc, key).map(|r| r.map_err(|e| e.document_error(url)))
        });
        #[cfg(not(feature = "solidb-driver"))]
        {
            let _ = (c, doc, key, url);
            None
        }
    }

    pub fn bulk_insert(c: &str, docs: Vec<Value>) -> Option<Result<usize, String>> {
        #[cfg(feature = "solidb-driver")]
        return document("POST", c, || {
            imp::try_bulk_insert(c, docs).map(|r| r.map_err(|e| e.query_error()))
        });
        #[cfg(not(feature = "solidb-driver"))]
        {
            let _ = (c, docs);
            None
        }
    }

    pub fn update(c: &str, key: &str, doc: &Value, url: &str) -> Option<Result<Value, String>> {
        #[cfg(feature = "solidb-driver")]
        return document("PUT", c, || {
            imp::try_update(c, key, doc).map(|r| r.map_err(|e| e.document_error(url)))
        });
        #[cfg(not(feature = "solidb-driver"))]
        {
            let _ = (c, key, doc, url);
            None
        }
    }

    pub fn delete(c: &str, key: &str, url: &str) -> Option<Result<Value, String>> {
        #[cfg(feature = "solidb-driver")]
        return document("DELETE", c, || {
            imp::try_delete(c, key).map(|r| r.map_err(|e| e.document_error(url)))
        });
        #[cfg(not(feature = "solidb-driver"))]
        {
            let _ = (c, key, url);
            None
        }
    }

    pub fn get(c: &str, key: &str, url: &str) -> Option<Result<Value, String>> {
        #[cfg(feature = "solidb-driver")]
        return document("GET", c, || {
            imp::try_get(c, key).map(|r| r.map_err(|e| e.document_error(url)))
        });
        #[cfg(not(feature = "solidb-driver"))]
        {
            let _ = (c, key, url);
            None
        }
    }

    /// Whether `query` could take a query at all. `false` guarantees `query`
    /// returns `None`, so the caller can skip preparing its arguments.
    pub fn query_may_handle() -> bool {
        #[cfg(feature = "solidb-driver")]
        return imp::query_may_handle();
        #[cfg(not(feature = "solidb-driver"))]
        {
            false
        }
    }

    pub fn query(
        sdbql: &str,
        binds: Option<std::collections::HashMap<String, Value>>,
    ) -> Option<Result<Vec<Value>, String>> {
        #[cfg(feature = "solidb-driver")]
        return imp::try_query(sdbql, binds).map(|r| r.map_err(|e| e.query_error()));
        #[cfg(not(feature = "solidb-driver"))]
        {
            let _ = (sdbql, binds);
            None
        }
    }

    /// [`query`], with rows decoded straight into Soli values.
    pub fn query_values(
        sdbql: &str,
        binds: Option<std::collections::HashMap<String, Value>>,
    ) -> Option<Result<Vec<crate::interpreter::value::Value>, String>> {
        #[cfg(feature = "solidb-driver")]
        return imp::try_query_values(sdbql, binds).map(|r| r.map_err(|e| e.query_error()));
        #[cfg(not(feature = "solidb-driver"))]
        {
            let _ = (sdbql, binds);
            None
        }
    }
}

/// Opt out of SoliDB's read-result memoization (see the call site in
/// `exec_async_query_with_binds`). Read once — this sits in the query hot path.
fn no_query_cache() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::platform::env::var("SOLI_DB_NO_QUERY_CACHE").as_deref() == Ok("1"))
}

/// Build the base URL for document operations: {scheme}{host}/_api/database/{db}/document/{collection}.
/// SEC-027: use the configured scheme; was forcing http:// regardless.
fn document_base_url(collection: &str) -> Result<String, String> {
    Ok(db_url(&format!(
        "/_api/database/{}/document/{}",
        database_name()?,
        collection
    )))
}

/// Execute a single SDBQL query in transactional context.
///
/// SEC-035: previously wrapped the SDBQL in a server-side JavaScript function
/// (`function() { return AQL_QUERY('...', {}); }`) and POSTed it to
/// `/_api/transaction`. Single-quote escaping was insufficient — backslashes,
/// newlines, comments, and template literals could all break out of the JS
/// string literal and execute attacker-controlled JS.
///
/// We now route through the cursor endpoint with `{query, bindVars}`, so the
/// SDBQL string is sent as a query parameter and is never interpolated into
/// JavaScript source. A single AQL query on the cursor endpoint is atomic
/// (server-side single-statement transaction), preserving the previous
/// transactional semantics for the one-shot string form.
pub fn exec_transaction_sdbql(
    sdbql: &str,
    bind_vars: Option<HashMap<String, serde_json::Value>>,
) -> Result<serde_json::Value, String> {
    let results = exec_async_query_with_binds(sdbql.to_string(), bind_vars)?;
    Ok(serde_json::Value::Array(results))
}

/// Execute a direct HTTP document operation using the shared runtime and client.
fn exec_document_request(
    method: reqwest::Method,
    url: String,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    exec_document_request_with_headers(method, url, body, &[])
}

/// Same as `exec_document_request` but allows passing extra request headers
/// (used for `If-Match` on conditional PUTs).
fn exec_document_request_with_headers(
    method: reqwest::Method,
    url: String,
    body: Option<serde_json::Value>,
    extra_headers: &[(&'static str, String)],
) -> Result<serde_json::Value, String> {
    let client = crate::interpreter::builtins::http_class::db_http_client();
    let extra: Vec<(&'static str, String)> =
        extra_headers.iter().map(|(k, v)| (*k, v.clone())).collect();

    let body_str = body.as_ref().map(|b| b.to_string());

    let operation = if super::query_log::is_enabled() {
        url.split_once("/document/")
            .and_then(|(_, suffix)| suffix.split(['/', '?']).next())
            .map(|collection| {
                (
                    format!("{method} {collection}"),
                    web_time::Instant::now(),
                    method == reqwest::Method::GET,
                )
            })
    } else {
        None
    };
    let answer = run_db_future(async move {
        let resp = send_with_db_auth_retry(|| {
            let mut r = client.request(method.clone(), &url);
            if let Some(ref bs) = body_str {
                r = r
                    .header("Content-Type", "application/json")
                    .body(bs.clone());
            }
            for (k, v) in &extra {
                r = r.header(*k, v.as_str());
            }
            r
        })
        .await
        .map_err(|e| format!("HTTP error: {}", e))?;

        let status = resp.status();
        if !status.is_success() {
            let body = crate::interpreter::builtins::http_class::read_capped_text_async(resp)
                .await
                .unwrap_or_default();
            return Err(format!("HTTP {} {}: {}", status, url, body));
        }

        let text = resp
            .text()
            .await
            .map_err(|e| format!("Read error: {}", e))?;
        answered_json(status, &text).map(|json| (json, text.len()))
    });
    if let Some((statement, start, read)) = operation {
        let mut metrics = QueryMetrics::rows(usize::from(read && answer.is_ok()));
        metrics.db_bytes = answer.as_ref().ok().map(|(_, len)| *len as u64);
        super::query_log::measured(
            statement,
            None,
            start.elapsed().as_secs_f64() * 1000.,
            metrics,
        );
    }
    answer.map(|(json, _)| json)
}

/// Whether `collection` resolves (via its model's `connection` declaration or
/// the active default) to a SQL adapter.
pub(crate) fn collection_is_sql(collection: &str) -> bool {
    super::registry::run_on_collection_connection(collection, crate::db::is_sql)
}

/// A SQL-bound model was written inside a **SoliDB** `transaction(){}` block
/// (`get_current_tx_id()` is SoliDB-only; SQL transactions hold a pool
/// connection instead and never hit this). Routing the write through the
/// SoliDB tx would silently create the document in SoliDB instead of the SQL
/// table, so refuse instead.
fn sql_write_in_tx_error(collection: &str) -> String {
    format!(
        "transaction(): collection '{collection}' is on a SQL connection, but the open \
         transaction is a SoliDB transaction — writes cannot span both. Move this write \
         outside the transaction block."
    )
}

/// Insert every document in one round trip.
///
/// The native driver sends `BulkInsert`. Without it, one SDBQL
/// `FOR d IN @docs INSERT d INTO …` statement does the same job. A single
/// `Model.create` still writes immediately — its return value is the stored
/// row, including the key the server stamped — so a `grouped` block does not
/// defer creates. `create_many` is the batch.
pub fn exec_insert_many(
    collection: &str,
    documents: Vec<serde_json::Value>,
) -> Result<usize, String> {
    if documents.is_empty() {
        return Ok(0);
    }
    if get_current_tx_id().is_some() {
        return Err(
            "bulk insert cannot run inside a transaction; insert one row at a time".to_string(),
        );
    }
    let attempt = |docs: &[serde_json::Value]| -> Result<usize, String> {
        match driver::bulk_insert(collection, docs.to_vec()) {
            Some(result) => result,
            None => insert_many_via_aql(collection, docs),
        }
    };
    let result = match attempt(&documents) {
        Err(ref e) if is_missing_collection_or_database_error(e) => {
            create_collection_sync(collection)?;
            attempt(&documents)
        }
        other => other,
    };
    if result.is_ok() {
        mark_durable_write();
        crate::live::live_query::notify_change(collection, None);
    }
    result
}

fn insert_many_via_aql(collection: &str, documents: &[serde_json::Value]) -> Result<usize, String> {
    if collection.is_empty()
        || !collection
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(format!("invalid collection name '{collection}'"));
    }
    let sdbql = format!("FOR d IN @docs INSERT d INTO {collection}");
    let mut binds = HashMap::new();
    binds.insert(
        "docs".to_string(),
        serde_json::Value::Array(documents.to_vec()),
    );
    exec_with_auto_collection(sdbql, Some(binds), collection)?;
    Ok(documents.len())
}

/// After an insert: take the fields the database gave the document and the
/// record does not hold. SoliDB answers an insert with the stored document,
/// and a counter field (`db.create_counter` in a migration) is numbered by
/// the server: without this the record would show no number until it was
/// read back. Only a field that is absent or null on the record is taken,
/// so nothing the application set is replaced. An insert staged in a
/// transaction is numbered when it commits, and its answer holds no number:
/// read the record back after the commit.
pub fn adopt_assigned_fields(
    inst: &mut crate::interpreter::value::Instance,
    stored: &serde_json::Value,
) {
    let Some(map) = stored.as_object() else {
        return;
    };
    for (key, value) in map {
        if key.starts_with('_') || value.is_null() {
            continue;
        }
        if matches!(inst.get(key), None | Some(Value::Null)) {
            inst.set(key.clone(), json_to_value_owned(value.clone()));
        }
    }
}

/// Execute an insert with automatic collection creation.
/// Insert a document, arming the durable-write tripwire on success.
pub fn exec_insert(
    collection: &str,
    key: Option<&str>,
    document: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let result = exec_insert_inner(collection, key, document, false);
    if result.is_ok() {
        mark_durable_write();
    }
    result
}

/// `exec_insert` under a key the caller chose, refused when a row already
/// holds it — `Model.create(data, {"key": k})`. SoliDB refuses a taken key
/// on its own; the SQL adapters' plain insert replaces the row instead.
pub fn exec_insert_new(
    collection: &str,
    key: &str,
    document: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let result = exec_insert_inner(collection, Some(key), document, true);
    if result.is_ok() {
        mark_durable_write();
    }
    result
}

fn exec_insert_inner(
    collection: &str,
    key: Option<&str>,
    mut document: serde_json::Value,
    exclusive: bool,
) -> Result<serde_json::Value, String> {
    // Encrypt declared `encrypts` fields before the write (covers tx and
    // non-tx paths; the tx delegation below carries the already-encrypted doc).
    super::registry::encrypt_document_fields(collection, &mut document)?;
    // Multi-DB: SQL-bound collections dispatch BEFORE the transaction check —
    // an open SoliDB tx must not capture (and misroute) a SQL model's write.
    if collection_is_sql(collection) {
        if get_current_tx_id().is_some() {
            return Err(sql_write_in_tx_error(collection));
        }
        return super::registry::run_on_collection_connection(collection, || {
            // Column-aware models write real columns of an existing table.
            if let Some(schema) = super::column_mode::require_schema(collection)? {
                let mut doc = super::column_mode::prepare_write(&schema, &document, true)?;
                if let Some(k) = key {
                    // An explicit key means the caller chose the primary key.
                    if let Some(obj) = doc.as_object_mut() {
                        obj.insert(schema.pk.clone(), serde_json::json!(k));
                    }
                }
                return crate::db::columns::insert_row(&schema, &doc);
            }
            match key {
                Some(k) if exclusive => crate::db::sql::insert_new(collection, k, document.clone()),
                _ => crate::db::sql::insert(collection, key, document.clone()),
            }
        });
    }
    // When a transaction is open on this thread, route the write through the
    // transaction endpoint so it participates in (and rolls back with) the tx.
    // `exec_insert_tx` delegates straight back here when no tx is active, so
    // this never recurses.
    if get_current_tx_id().is_some() {
        return exec_insert_tx(collection, key, document);
    }
    if let Some(k) = key {
        if let Some(obj) = document.as_object_mut() {
            obj.insert("_key".to_string(), serde_json::json!(k));
        }
    }
    let url = document_base_url(collection)?;
    let result = match driver::insert(collection, &document, key, &url) {
        Some(r) => r,
        None => exec_document_request(reqwest::Method::POST, url.clone(), Some(document.clone())),
    };

    let result = match &result {
        Err(e) if is_missing_collection_or_database_error(e) => {
            create_collection_sync(collection)?;
            match driver::insert(collection, &document, key, &url) {
                Some(r) => r,
                None => exec_document_request(reqwest::Method::POST, url, Some(document.clone())),
            }
        }
        _ => result,
    };
    // Wake any LiveView whose live query matches the written row (no-op when
    // none; only reached on the non-transaction path — the tx short-circuit
    // above returns first, and `commit_transaction` fires notify for committed
    // rows instead). `document` is the just-written row for per-row matching.
    if result.is_ok() {
        crate::live::live_query::notify_change(collection, Some(&document));
    }
    result
}

/// Execute a get with automatic collection creation.
pub fn exec_get(collection: &str, key: &str) -> Result<serde_json::Value, String> {
    // SQL-bound collections read straight from SQL even when a SoliDB tx is
    // open (SQL writes inside a SoliDB tx are refused, so there is no SQL
    // state that read could miss). Inside a SQL transaction, with_conn in the
    // adapter reuses the held tx connection, so uncommitted writes are seen.
    if collection_is_sql(collection) {
        return exec_get_sql(collection, key)?
            .ok_or_else(|| format!("Document '{}/{}' not found", collection, key));
    }
    // Read through the active transaction so it sees uncommitted writes.
    if get_current_tx_id().is_some() {
        return exec_get_tx(collection, key);
    }
    exec_get_committed(collection, key)
}

/// [`exec_get`] for a caller to whom an absent document is an answer: `None`
/// when the store said there is none, and an error when it could not say.
pub fn exec_find(collection: &str, key: &str) -> Result<Option<serde_json::Value>, String> {
    if collection_is_sql(collection) {
        return exec_get_sql(collection, key);
    }
    absent_is_none(exec_get(collection, key))
}

fn absent_is_none(
    answer: Result<serde_json::Value, String>,
) -> Result<Option<serde_json::Value>, String> {
    match answer {
        Ok(serde_json::Value::Null) => Ok(None),
        Ok(document) => Ok(Some(document)),
        // How both the HTTP client and the driver word a missing document.
        Err(e) if e.starts_with("HTTP 404") => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod find_tests {
    use super::absent_is_none;
    use serde_json::json;

    #[test]
    fn only_a_404_means_there_is_no_document() {
        assert_eq!(
            absent_is_none(Ok(json!({"a": 1}))),
            Ok(Some(json!({"a": 1})))
        );
        assert_eq!(absent_is_none(Ok(json!(null))), Ok(None));
        let missing = "HTTP 404 Not Found http://db/x: Document with key 'k' not found";
        assert_eq!(absent_is_none(Err(missing.to_string())), Ok(None));
        for failure in [
            "HTTP 500 Internal Server Error http://db/x: index not found",
            "HTTP error: error sending request for url (http://db/x)",
        ] {
            assert_eq!(
                absent_is_none(Err(failure.to_string())),
                Err(failure.to_string())
            );
        }
    }
}

/// The row of a SQL-bound collection under `key` — a document, or a
/// column-aware model's row by its primary key — or `None`.
pub(crate) fn exec_get_sql(
    collection: &str,
    key: &str,
) -> Result<Option<serde_json::Value>, String> {
    super::registry::run_on_collection_connection(collection, || {
        if let Some(schema) = super::column_mode::require_schema(collection)? {
            let pk = super::column_mode::pk_value(&schema, key)?;
            return crate::db::columns::get_row(&schema, &pk);
        }
        crate::db::sql::get(collection, key)
    })
}

/// The targets of a has_and_belongs_to_many relation on SQL, in join-row
/// order: the join rows naming `owner_key`, then the documents they point at
/// (each table on its own connection). A dangling join row contributes nothing.
pub(crate) fn habtm_targets_sql(
    join_table: &str,
    owner_fk: &str,
    assoc_fk: &str,
    owner_key: &str,
    collection: &str,
) -> Result<Vec<serde_json::Value>, String> {
    let owner = [owner_key.to_string()];
    let join_rows = super::registry::run_on_collection_connection(join_table, || {
        crate::db::sql::select_json_text_in(join_table, owner_fk, &owner)
    })?;
    let keys = join_rows
        .into_iter()
        .filter_map(|mut row| match row.get_mut(assoc_fk)?.take() {
            serde_json::Value::String(key) => Some(key),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .collect::<indexmap::IndexSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let targets = super::registry::run_on_collection_connection(collection, || {
        crate::db::sql::select_by_keys(collection, &keys)
    })?;
    // SQL IN does not guarantee order. Consume targets in first-link order.
    let mut by_key = std::collections::HashMap::with_capacity(targets.len());
    for doc in targets {
        if let Some(key) = doc.get("_key").and_then(|v| v.as_str()) {
            by_key.entry(key.to_owned()).or_insert(doc);
        }
    }
    Ok(keys.iter().filter_map(|key| by_key.remove(key)).collect())
}

/// A SoliDB document as committed, whatever transaction is open.
fn exec_get_committed(collection: &str, key: &str) -> Result<serde_json::Value, String> {
    let url = format!(
        "{}/{}",
        document_base_url(collection)?,
        encode_key_for_url(key)?
    );
    let result = match driver::get(collection, key, &url) {
        Some(r) => r,
        None => exec_document_request(reqwest::Method::GET, url.clone(), None),
    };

    match &result {
        Err(e) if is_missing_collection_or_database_error(e) => {
            create_collection_sync(collection)?;
            match driver::get(collection, key, &url) {
                Some(r) => r,
                None => exec_document_request(reqwest::Method::GET, url, None),
            }
        }
        _ => result,
    }
}

/// [`exec_update`] for a record: the row must be there. On SoliDB an update
/// of a document that is gone already fails; on the SQL adapters it was an
/// upsert, and a record deleted while a request still held it came back,
/// written whole from that request's copy. A missing row is the error
/// SoliDB gives ("… not found"), which the model layer hands back in band.
pub fn exec_update_row(
    collection: &str,
    key: &str,
    document: serde_json::Value,
    merge: bool,
) -> Result<serde_json::Value, String> {
    let result = exec_update_inner(collection, key, document, merge, true);
    if result.is_ok() {
        mark_durable_write();
    }
    result
}

/// Execute an update (PUT) with automatic collection creation.
///
/// `merge == true` (Model.update / soft_delete / touch / restore) patches the
/// provided fields into the existing document. `merge == false` replaces.
/// Update a document, arming the durable-write tripwire on success.
pub fn exec_update(
    collection: &str,
    key: &str,
    document: serde_json::Value,
    merge: bool,
) -> Result<serde_json::Value, String> {
    let result = exec_update_inner(collection, key, document, merge, false);
    if result.is_ok() {
        mark_durable_write();
    }
    result
}

fn exec_update_inner(
    collection: &str,
    key: &str,
    mut document: serde_json::Value,
    merge: bool,
    row_must_exist: bool,
) -> Result<serde_json::Value, String> {
    super::registry::encrypt_document_fields(collection, &mut document)?;
    // SQL-bound collections dispatch before the tx check — see exec_insert.
    if collection_is_sql(collection) {
        if get_current_tx_id().is_some() {
            return Err(sql_write_in_tx_error(collection));
        }
        return super::registry::run_on_collection_connection(collection, || {
            if let Some(schema) = super::column_mode::require_schema(collection)? {
                // Column mode always patches named columns: a whole-row replace
                // has no meaning when the schema is fixed.
                let patch = super::column_mode::prepare_write(&schema, &document, false)?;
                let pk = super::column_mode::pk_value(&schema, key)?;
                return crate::db::columns::update_row(&schema, &pk, &patch);
            }
            if row_must_exist {
                crate::db::sql::update_row(collection, key, document.clone(), merge)
            } else {
                crate::db::sql::update(collection, key, document.clone(), merge)
            }
        });
    }
    // Route the update through the active transaction when one is open.
    if get_current_tx_id().is_some() {
        return exec_update_tx(collection, key, document);
    }
    let url = format!(
        "{}/{}",
        document_base_url(collection)?,
        encode_key_for_url(key)?
    );
    let result = match driver::update(collection, key, &document, &url) {
        Some(r) => r,
        None => exec_document_request(reqwest::Method::PUT, url.clone(), Some(document.clone())),
    };

    let result = match &result {
        Err(e) if is_missing_collection_or_database_error(e) => {
            create_collection_sync(collection)?;
            match driver::update(collection, key, &document, &url) {
                Some(r) => r,
                None => exec_document_request(reqwest::Method::PUT, url, Some(document.clone())),
            }
        }
        _ => result,
    };
    // The document PUT merges what it is sent (a save sends the fields it
    // changed): live queries match on the stored document it answers.
    if let Ok(stored) = &result {
        let doc = if stored.get("_key").is_some() {
            stored
        } else {
            &document
        };
        crate::live::live_query::notify_change(collection, Some(doc));
    }
    result
}

/// What a locked update did: written (the stored document), or refused
/// because the record changed since it was read.
pub enum LockedWrite {
    Written(serde_json::Value),
    Stale,
}

/// The `lock_version` a stored document carries (0 when it has none).
pub fn lock_version_of(document: &serde_json::Value) -> i64 {
    document
        .get("lock_version")
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
}

/// Update `key` with `patch` — merged into the stored document — only while
/// its `lock_version` is still `expected`; the write sets it to
/// `expected + 1` (`optimistic_lock`).
///
/// SQL: read, merge, then one `UPDATE … WHERE lock_version = expected`.
/// SoliDB: read, then a PUT with `If-Match` on the revision just read, so a
/// write landing in between is refused too. Inside a SoliDB transaction
/// (where `If-Match` does not apply) the check is the read itself.
pub fn exec_update_locked(
    collection: &str,
    key: &str,
    patch: serde_json::Value,
    expected: i64,
) -> Result<LockedWrite, String> {
    let result = exec_update_locked_inner(collection, key, patch, expected);
    if let Ok(LockedWrite::Written(_)) = result {
        mark_durable_write();
    }
    result
}

fn exec_update_locked_inner(
    collection: &str,
    key: &str,
    mut patch: serde_json::Value,
    expected: i64,
) -> Result<LockedWrite, String> {
    if let Some(obj) = patch.as_object_mut() {
        obj.remove("_key");
        obj.insert("lock_version".to_string(), serde_json::json!(expected + 1));
    }
    super::registry::encrypt_document_fields(collection, &mut patch)?;
    if collection_is_sql(collection) {
        if get_current_tx_id().is_some() {
            return Err(sql_write_in_tx_error(collection));
        }
        return super::registry::run_on_collection_connection(collection, || {
            if let Some(schema) = super::column_mode::require_schema(collection)? {
                // A real table: `UPDATE … WHERE pk = ? AND lock_version = ?`,
                // one row changed or stale, then the row read back.
                if schema.column("lock_version").is_none() {
                    return Err(format!(
                        "optimistic_lock: table `{collection}` has no `lock_version` column"
                    ));
                }
                let changes = super::column_mode::prepare_write(&schema, &patch, false)?;
                let pk = super::column_mode::pk_value(&schema, key)?;
                let mut query = crate::db::sql_columns_compile::ColumnQuery::new(schema.clone());
                query.eq_filters.insert(schema.pk.clone(), pk.clone());
                query
                    .eq_filters
                    .insert("lock_version".to_string(), serde_json::json!(expected));
                if crate::db::columns::update_all(&query, &changes)? != 1 {
                    return Ok(LockedWrite::Stale);
                }
                return match crate::db::columns::get_row(&schema, &pk)? {
                    Some(row) => Ok(LockedWrite::Written(row)),
                    None => Ok(LockedWrite::Stale),
                };
            }
            let Some(mut current) = crate::db::sql::get(collection, key)? else {
                return Ok(LockedWrite::Stale);
            };
            if lock_version_of(&current) != expected {
                return Ok(LockedWrite::Stale);
            }
            crate::db::merge::merge_patch(&mut current, &patch);
            if crate::db::sql::replace_if_version(collection, key, current.clone(), expected)? {
                Ok(LockedWrite::Written(current))
            } else {
                Ok(LockedWrite::Stale)
            }
        });
    }
    let current = match exec_get(collection, key) {
        Ok(doc) if !doc.is_null() => doc,
        _ => return Ok(LockedWrite::Stale),
    };
    if lock_version_of(&current) != expected {
        return Ok(LockedWrite::Stale);
    }
    let mut merged = current.clone();
    crate::db::merge::merge_patch(&mut merged, &patch);
    if let Some(obj) = merged.as_object_mut() {
        obj.retain(|k, _| !matches!(k.as_str(), "_key" | "_id" | "_rev"));
    }
    if get_current_tx_id().is_some() {
        return exec_update_tx(collection, key, merged).map(LockedWrite::Written);
    }
    let Some(rev) = current.get("_rev").and_then(|r| r.as_str()) else {
        return Err(format!(
            "optimistic_lock: {collection}/{key} has no revision"
        ));
    };
    match exec_update_if_match_inner(collection, key, merged.clone(), rev) {
        Ok(result) => {
            crate::live::live_query::notify_change(collection, Some(&merged));
            Ok(LockedWrite::Written(result))
        }
        Err(e) if is_rev_mismatch_error(&e) => Ok(LockedWrite::Stale),
        Err(e) => Err(e),
    }
}

/// Conditional PUT with an `If-Match: <expected_rev>` header. SoliDB returns
/// HTTP 409 with a "has been modified" message when the revision no longer
/// matches; callers use that to drive a CAS retry loop.
/// Compare-and-swap update, arming the durable-write tripwire on success.
pub fn exec_update_if_match(
    collection: &str,
    key: &str,
    document: serde_json::Value,
    expected_rev: &str,
) -> Result<serde_json::Value, String> {
    let result = exec_update_if_match_inner(collection, key, document, expected_rev);
    if result.is_ok() {
        mark_durable_write();
    }
    result
}

fn exec_update_if_match_inner(
    collection: &str,
    key: &str,
    document: serde_json::Value,
    expected_rev: &str,
) -> Result<serde_json::Value, String> {
    let url = format!(
        "{}/{}",
        document_base_url(collection)?,
        encode_key_for_url(key)?
    );
    let headers = [("If-Match", expected_rev.to_string())];
    exec_document_request_with_headers(reqwest::Method::PUT, url, Some(document), &headers)
}

/// True if `err` is the rev-mismatch surface of `exec_update_if_match`.
pub fn is_rev_mismatch_error(err: &str) -> bool {
    err.contains("HTTP 409") && err.contains("has been modified")
}

/// Why an `increment` of a field that holds no number is refused: it was
/// counted from 0, and the text it held was lost.
fn not_a_number(collection: &str, key: &str, field: &str) -> String {
    format!("\"{field}\" of {collection}/{key} is not a number")
}

/// What a stored field becomes when `delta` is added: nothing yet counts as 0,
/// a whole number stays whole, `1.5 + 1` is `2.5`, the text of a number counts
/// as that number. `None` for anything else.
fn add_to_stored(stored: Option<&serde_json::Value>, delta: i64) -> Option<serde_json::Number> {
    use serde_json::{Number, Value};
    match stored {
        None | Some(Value::Null) => Some(delta.into()),
        Some(Value::Number(n)) => match n.as_i64().map(|n| n.checked_add(delta)) {
            Some(sum) => sum.map(Number::from),
            None => Number::from_f64(n.as_f64()? + delta as f64),
        },
        Some(Value::String(text)) => match text.trim().parse::<i64>() {
            Ok(n) => n.checked_add(delta).map(Number::from),
            Err(_) => Number::from_f64(text.trim().parse::<f64>().ok()? + delta as f64),
        },
        Some(_) => None,
    }
}

/// Atomically apply `delta` to a numeric `field` on document `key` in
/// `collection`: a fetch + If-Match CAS retry loop, or one statement of the
/// open transaction. Returns the new value and the resulting `_rev` so the
/// caller can refresh the in-memory instance.
///
/// On the collection's own connection, which is not always the caller's: a
/// counter cache bumps a parent that may live in another database.
pub fn cas_field_delta(
    collection: &str,
    key: &str,
    field: &str,
    delta: i64,
) -> Result<(serde_json::Number, String), String> {
    super::registry::run_on_collection_connection(collection, || {
        cas_field_delta_here(collection, key, field, delta)
    })
}

/// [`cas_field_delta`] inside a SoliDB transaction, which the write is part
/// of: a plain `If-Match` PUT applied at once, so a rollback kept the bump.
///
/// The arithmetic is one statement, which locks the row for writing from the
/// start. Reading it first took a shared lock, and two transactions that each
/// held one refused each other's write.
fn add_in_transaction(
    collection: &str,
    key: &str,
    field: &str,
    delta: i64,
) -> Result<(serde_json::Number, String), String> {
    // SDBQL answers a float past an i64: a number that large is added below.
    let sdbql = format!(
        "FOR d IN {collection} FILTER d._key == @key LET held = d[@field] \
         FILTER held == null OR (IS_NUMBER(held) AND ABS(held) < 4503599627370496) \
         UPDATE d WITH {{ [@field]: NOT_NULL(held, 0) + @delta }} IN {collection} \
         RETURN {{ value: NEW[@field], rev: NEW._rev }}"
    );
    let binds = HashMap::from([
        ("key".to_string(), normalize_key(key).into()),
        ("field".to_string(), field.into()),
        ("delta".to_string(), delta.into()),
    ]);
    let changed = exec_async_query_with_binds(sdbql, Some(binds))?;
    if let Some(row) = changed.first() {
        record_tx_write(collection);
        return match (&row["value"], &row["rev"]) {
            (serde_json::Value::Number(value), serde_json::Value::String(rev)) => {
                Ok((value.clone(), rev.clone()))
            }
            _ => Err(format!("unexpected answer to an increment: {row}")),
        };
    }

    // No such row, or a field the statement leaves alone: the text of a
    // number, a very large one, or no number.
    let stored = exec_get(collection, key)?;
    let value = add_to_stored(stored.get(field), delta)
        .ok_or_else(|| not_a_number(collection, key, field))?;
    let mut body = serde_json::Map::new();
    body.insert(field.to_string(), value.clone().into());
    let written = exec_update(collection, key, serde_json::Value::Object(body), true)?;
    let rev = written["_rev"].as_str().unwrap_or_default();
    Ok((value, rev.to_string()))
}

fn cas_field_delta_here(
    collection: &str,
    key: &str,
    field: &str,
    delta: i64,
) -> Result<(serde_json::Number, String), String> {
    // SQL has no `_rev` / If-Match, so atomicity comes from doing the
    // arithmetic inside one statement rather than from a CAS loop: a
    // read-modify-write here let two concurrent bumps both read 5 and both
    // write 6. There is no `_rev` to report on this path.
    if crate::db::is_sql() {
        if let Some(schema) = super::column_mode::schema_for_collection(collection) {
            let pk = super::column_mode::pk_value(&schema, key)?;
            let value = crate::db::columns::increment_column(&schema, &pk, field, delta)?
                .ok_or_else(|| format!("no row in {:?} with key {key}", schema.table))?;
            return Ok((value, String::new()));
        }
        let Some(value) = crate::db::sql::increment_field(collection, key, field, delta)? else {
            return Err(match crate::db::sql::get(collection, key)? {
                Some(_) => not_a_number(collection, key, field),
                None => format!("Document '{collection}/{key}' not found"),
            });
        };
        return Ok((value, String::new()));
    }

    if get_current_tx_id().is_some() {
        return add_in_transaction(collection, key, field, delta);
    }

    const MAX_ATTEMPTS: usize = 10;

    for _ in 0..MAX_ATTEMPTS {
        let current_doc = exec_get(collection, key)?;
        let rev = current_doc
            .get("_rev")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("Document '{}/{}' has no _rev field", collection, key))?
            .to_string();
        let new_value = add_to_stored(current_doc.get(field), delta)
            .ok_or_else(|| not_a_number(collection, key, field))?;

        let mut body = serde_json::Map::new();
        body.insert(
            field.to_string(),
            serde_json::Value::Number(new_value.clone()),
        );

        match exec_update_if_match(collection, key, serde_json::Value::Object(body), &rev) {
            Ok(resp) => {
                let new_rev = resp
                    .get("_rev")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&rev)
                    .to_string();
                return Ok((new_value, new_rev));
            }
            Err(e) if is_rev_mismatch_error(&e) => continue,
            Err(e) => return Err(e),
        }
    }

    Err(format!(
        "Atomic update of {}.{} failed after {} attempts (too much contention)",
        collection, field, MAX_ATTEMPTS
    ))
}

/// Execute a delete with automatic collection creation.
/// Delete a document, arming the durable-write tripwire on success.
pub fn exec_delete(collection: &str, key: &str) -> Result<serde_json::Value, String> {
    let result = exec_delete_inner(collection, key);
    if result.is_ok() {
        mark_durable_write();
    }
    result
}

fn exec_delete_inner(collection: &str, key: &str) -> Result<serde_json::Value, String> {
    // SQL-bound collections dispatch before the tx check — see exec_insert.
    if collection_is_sql(collection) {
        if get_current_tx_id().is_some() {
            return Err(sql_write_in_tx_error(collection));
        }
        return super::registry::run_on_collection_connection(collection, || {
            if let Some(schema) = super::column_mode::require_schema(collection)? {
                let pk = super::column_mode::pk_value(&schema, key)?;
                if !crate::db::columns::delete_row(&schema, &pk)? {
                    return Err(format!("no row in {:?} with pk = {key}", schema.table));
                }
                return Ok(serde_json::json!({ "_key": key }));
            }
            // Nothing deleted is not a delete: a second `record.delete` counted
            // as one, down to the counter caches.
            if !crate::db::sql::delete(collection, key)? {
                return Err(format!("document not found: {collection}/{key}"));
            }
            Ok(serde_json::json!({ "_key": key }))
        });
    }
    // Route the delete through the active transaction when one is open.
    if get_current_tx_id().is_some() {
        return exec_delete_tx(collection, key);
    }
    let url = format!(
        "{}/{}",
        document_base_url(collection)?,
        encode_key_for_url(key)?
    );
    let result = match driver::delete(collection, key, &url) {
        Some(r) => r,
        None => exec_document_request(reqwest::Method::DELETE, url.clone(), None),
    };

    let result = match &result {
        Err(e) if is_missing_collection_or_database_error(e) => {
            create_collection_sync(collection)?;
            match driver::delete(collection, key, &url) {
                Some(r) => r,
                None => exec_document_request(reqwest::Method::DELETE, url, None),
            }
        }
        _ => result,
    };
    // Delete carries no row body, so wake conservatively (matcher gets `None`).
    if result.is_ok() {
        crate::live::live_query::notify_change(collection, None);
    }
    result.map(|deleted| deleted_document(deleted, key))
}

/// SoliDB answers a delete with no body: say what went, as on SQL.
fn deleted_document(answer: serde_json::Value, key: &str) -> serde_json::Value {
    match answer {
        serde_json::Value::Null => serde_json::json!({ "_key": key }),
        deleted => deleted,
    }
}

/// Execute a query with automatic collection creation.
pub fn exec_query(collection: &str, sdbql: String) -> Result<Vec<serde_json::Value>, String> {
    exec_with_auto_collection(sdbql, None, collection)
}

/// Transaction-aware document insert.
/// If a transaction is active, uses the transaction endpoint.
pub fn exec_insert_tx(
    collection: &str,
    key: Option<&str>,
    mut document: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if let Some(k) = key {
        if let Some(obj) = document.as_object_mut() {
            obj.insert("_key".to_string(), serde_json::json!(k));
        }
    }

    if let Some(tx_id) = get_current_tx_id() {
        let database = database_name()?;
        // SEC-027: use the configured scheme.
        let url = db_url(&format!(
            "/_api/database/{}/transaction/{}/document/{}",
            database, tx_id, collection
        ));
        let result =
            match exec_document_request(reqwest::Method::POST, url.clone(), Some(document.clone()))
            {
                // The first write to a collection inside a transaction: create
                // it (outside the transaction, as collections are) and retry.
                Err(e) if is_missing_collection_or_database_error(&e) => {
                    create_collection_sync(collection)?;
                    exec_document_request(reqwest::Method::POST, url, Some(document))
                }
                other => other,
            };
        if result.is_ok() {
            record_tx_write(collection);
        }
        result
    } else {
        exec_insert(collection, key, document)
    }
}

/// Transaction-aware document get: the document as the open transaction
/// sees it, its own uncommitted writes included.
///
/// SoliDB servers before the transactional GET route answer it 405; there
/// the read falls back to the committed document (the transaction's own
/// writes are then not visible, but a committed record is found — it used to
/// read as missing).
pub fn exec_get_tx(collection: &str, key: &str) -> Result<serde_json::Value, String> {
    if let Some(tx_id) = get_current_tx_id() {
        let database = database_name()?;
        // SEC-027: use the configured scheme.
        let url = db_url(&format!(
            "/_api/database/{}/transaction/{}/document/{}/{}",
            database,
            tx_id,
            collection,
            encode_key_for_url(key)?
        ));
        match exec_document_request(reqwest::Method::GET, url, None) {
            Err(e) if e.contains("HTTP 405") => exec_get_committed(collection, key),
            result => result,
        }
    } else {
        exec_get(collection, key)
    }
}

/// Transaction-aware document update.
/// If a transaction is active, uses the transaction endpoint.
pub fn exec_update_tx(
    collection: &str,
    key: &str,
    document: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if let Some(tx_id) = get_current_tx_id() {
        let database = database_name()?;
        // SEC-027: use the configured scheme.
        let url = db_url(&format!(
            "/_api/database/{}/transaction/{}/document/{}/{}",
            database,
            tx_id,
            collection,
            encode_key_for_url(key)?
        ));
        let result = exec_document_request(reqwest::Method::PUT, url, Some(document));
        if result.is_ok() {
            record_tx_write(collection);
        }
        result
    } else {
        // A record's update, outside a transaction: the row must be there.
        exec_update_row(collection, key, document, false)
    }
}

/// Transaction-aware document delete.
/// If a transaction is active, uses the transaction endpoint.
pub fn exec_delete_tx(collection: &str, key: &str) -> Result<serde_json::Value, String> {
    if let Some(tx_id) = get_current_tx_id() {
        let database = database_name()?;
        // SEC-027: use the configured scheme.
        let url = db_url(&format!(
            "/_api/database/{}/transaction/{}/document/{}/{}",
            database,
            tx_id,
            collection,
            encode_key_for_url(key)?
        ));
        let result = exec_document_request(reqwest::Method::DELETE, url, None);
        if result.is_ok() {
            record_tx_write(collection);
        }
        result.map(|deleted| deleted_document(deleted, key))
    } else {
        exec_delete(collection, key)
    }
}

/// Did the store refuse the key itself, before any read? `/orders/abc` on an
/// integer or uuid key, a document key that normalizes to nothing: such a
/// key names no row, which is a miss — not a failure of the database.
///
/// For a READ by key only, where the key is all that was bound. A write
/// binds its values too: "invalid input syntax for type date" is then a bad
/// value in the patch, on a row that is there — see [`key_refused`].
pub fn key_names_no_row(error: &str) -> bool {
    key_refused(error) || error.contains("invalid input syntax for type")
}

/// The refusals that can only be about the key, whatever else was sent.
pub fn key_refused(error: &str) -> bool {
    (error.contains("primary key") && error.contains("is not a number"))
        || error.contains("invalid document key")
        || error.contains("lookup requires a primary-key value")
}

/// Does a delete's refusal say the row was not there? SoliDB answers a
/// missing document, a missing collection and an expired transaction with
/// the same 404 and a body that is only a name, so the text cannot tell them
/// apart: this is the test the `dependent: "delete"` cascade has always
/// used, shared by the callers that mean the same thing.
pub fn document_already_gone(error: &str) -> bool {
    let said = error.to_lowercase();
    // (`no row in "table" with pk = …` is how a column-mode table says it:
    // the whole message, from its first word — not a database's complaint
    // about a value that happens to hold those words.)
    said.contains("not found")
        || said.contains("documentnotfound")
        || said
            .trim_start_matches("error: ")
            .starts_with("no row in \"")
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_stored_value_is_added_to_as_what_it_is() {
        use serde_json::json;
        let add = |stored: serde_json::Value, delta| {
            add_to_stored(Some(&stored), delta).map(serde_json::Value::Number)
        };
        assert_eq!(add(json!(4), 2), Some(json!(6)));
        assert_eq!(add(json!(1.5), 1), Some(json!(2.5)));
        assert_eq!(add(json!("10"), 1), Some(json!(11)));
        assert_eq!(add(json!("2.5"), -1), Some(json!(1.5)));
        assert_eq!(add(json!(null), 3), Some(json!(3)));
        assert_eq!(add_to_stored(None, 3), Some(3.into()));
        // Not numbers, and a sum past the range: refused, not wrapped.
        for refused in [json!("one"), json!(true), json!([1]), json!(i64::MAX)] {
            assert_eq!(add(refused, 1), None);
        }
    }

    #[test]
    fn an_existing_index_is_not_a_failure() {
        let body = r#"{"code":400,"error":"Index 'idx__jobs_state' already exists","type":"InvalidDocument"}"#;
        assert!(index_already_exists(400, body));
        assert!(index_already_exists(409, ""));
        assert!(!index_already_exists(400, r#"{"error":"bad field"}"#));
        assert!(!index_already_exists(500, "already exists"));
    }

    use super::*;

    /// A key the store cannot address names no row — a miss. A value the
    /// store cannot store is not that: on a write, Postgres's "invalid
    /// input syntax" is as likely a bad date in the patch, on a row that is
    /// there, and must not be answered "not found".
    #[test]
    fn a_column_table_says_no_row_and_a_refused_value_does_not() {
        assert!(document_already_gone(r#"no row in "orders" with id = 7"#));
        assert!(document_already_gone(
            r#"Error: no row in "orders" with id = 7"#
        ));
        assert!(document_already_gone("document not found: tokens/abc"));
        // A value the database refused, quoted back in its complaint.
        assert!(!document_already_gone(
            r#"db error: ERROR: invalid input syntax for type date: "no row in sight""#
        ));
        assert!(!document_already_gone(
            "Incorrect date value: 'no row in sight' for column 'due'"
        ));
    }

    #[test]
    fn a_refused_key_is_a_miss_and_a_refused_value_is_not() {
        let integer_key = r#""orders" has an integer primary key (id); "abc" is not a number"#;
        let uuid_text = r#"db error: ERROR: invalid input syntax for type uuid: "abc""#;
        let date_value = r#"db error: ERROR: invalid input syntax for type date: "tomorrow""#;
        let nothing_bound = "lookup requires a primary-key value";
        let empty_key = r#"invalid document key "": empty, "." and ".." are not valid keys"#;

        // A read by key: the key is all that was bound.
        for refusal in [integer_key, uuid_text, nothing_bound, empty_key] {
            assert!(key_names_no_row(refusal), "{refusal}");
        }
        // A write binds its values too: only what can only be the key.
        for refusal in [integer_key, nothing_bound, empty_key] {
            assert!(key_refused(refusal), "{refusal}");
        }
        assert!(!key_refused(uuid_text));
        assert!(!key_refused(date_value));
        // A database that did not answer is neither.
        for failure in [
            "HTTP error: error sending request for url (http://db:6745/…)",
            "sqlite pool (primary): file is not a database",
            r#"column "total" is integer — cannot store a string"#,
        ] {
            assert!(
                !key_names_no_row(failure) && !key_refused(failure),
                "{failure}"
            );
            assert!(!document_already_gone(failure), "{failure}");
        }

        use super::super::core::in_band_if_gone;
        // In band: the row is not there, or the key names none.
        let missing = "HTTP 404 Not Found http://db:6745/_api/database/app/document/orders/k: …";
        assert!(matches!(in_band_if_gone(missing), Ok(Value::String(_))));
        assert!(matches!(in_band_if_gone(integer_key), Ok(Value::String(_))));
        // Raised: a bad value, a database that did not answer.
        assert!(in_band_if_gone(date_value).is_err());
        // A delete binds only the key: a malformed uuid there is a miss.
        use super::super::core::in_band_if_no_row;
        assert!(matches!(in_band_if_no_row(uuid_text), Ok(Value::String(_))));
        assert!(in_band_if_gone(uuid_text).is_err());
        let numeric_key = r#""rates" has a numeric primary key (id); "abc" is not a number"#;
        assert!(key_refused(numeric_key) && key_names_no_row(numeric_key));
        assert!(in_band_if_gone("HTTP 500 Internal Server Error …").is_err());
        assert!(in_band_if_gone("HTTP error: error sending request …").is_err());
    }
    use crate::interpreter::builtins::model::registry::{
        clear_model_classes, register_model_class,
    };

    #[test]
    fn cursor_batch_reports_continuation() {
        let (rows, has_more, id) = split_cursor_batch(serde_json::json!({
            "result": [{"_key": "a"}, {"_key": "b"}],
            "has_more": true,
            "id": "c-1"
        }));
        assert_eq!(rows.len(), 2);
        assert!(has_more);
        assert_eq!(id.as_deref(), Some("c-1"));
    }

    #[test]
    fn cursor_batch_without_continuation_is_terminal() {
        // The single-batch case -- and the query-cache hit, which returns the
        // whole result set with no cursor at all.
        let (rows, has_more, id) = split_cursor_batch(serde_json::json!({
            "result": [{"_key": "a"}],
            "has_more": false
        }));
        assert_eq!(rows.len(), 1);
        assert!(!has_more);
        assert_eq!(id, None);
    }

    #[test]
    fn cursor_batch_claiming_more_without_an_id_terminates() {
        // The drain loop breaks on this rather than spinning: there is no
        // cursor to ask for the next batch.
        let (rows, has_more, id) = split_cursor_batch(serde_json::json!({
            "result": [{"_key": "a"}],
            "has_more": true
        }));
        assert_eq!(rows.len(), 1);
        assert!(has_more);
        assert_eq!(id, None, "loop must break when has_more has no cursor id");
    }

    #[test]
    fn cursor_batch_of_a_non_object_yields_nothing() {
        let (rows, has_more, id) = split_cursor_batch(serde_json::json!("boom"));
        assert!(rows.is_empty());
        assert!(!has_more);
        assert_eq!(id, None);
    }

    #[test]
    fn scoped_db_timeout_sets_and_restores() {
        assert_eq!(current_db_timeout(), None);
        {
            let _g = scoped_db_timeout(Some(120.0));
            assert_eq!(
                current_db_timeout(),
                Some(std::time::Duration::from_secs(120))
            );
        }
        // The guard must revert on drop, or a raised timeout leaks into the
        // next query on this thread.
        assert_eq!(current_db_timeout(), None);
    }

    #[test]
    fn scoped_db_timeout_nests_innermost_wins_then_restores() {
        let _outer = scoped_db_timeout(Some(30.0));
        assert_eq!(
            current_db_timeout(),
            Some(std::time::Duration::from_secs(30))
        );
        {
            let _inner = scoped_db_timeout(Some(90.0));
            assert_eq!(
                current_db_timeout(),
                Some(std::time::Duration::from_secs(90))
            );
        }
        assert_eq!(
            current_db_timeout(),
            Some(std::time::Duration::from_secs(30))
        );
    }

    #[test]
    fn scoped_db_timeout_none_leaves_an_outer_override_alone() {
        let _outer = scoped_db_timeout(Some(45.0));
        {
            // A builder with no `.timeout()` must not clear a timeout an
            // enclosing scope established.
            let _inner = scoped_db_timeout(None);
            assert_eq!(
                current_db_timeout(),
                Some(std::time::Duration::from_secs(45))
            );
        }
        assert_eq!(
            current_db_timeout(),
            Some(std::time::Duration::from_secs(45))
        );
    }

    #[test]
    fn scoped_db_timeout_ignores_non_positive_and_non_finite() {
        for bad in [0.0, -5.0, f64::NAN, f64::INFINITY] {
            let _g = scoped_db_timeout(Some(bad));
            assert_eq!(current_db_timeout(), None, "{bad} should not be installed");
        }
    }

    #[test]
    fn scoped_db_timeout_accepts_sub_second_values() {
        let _g = scoped_db_timeout(Some(0.25));
        assert_eq!(
            current_db_timeout(),
            Some(std::time::Duration::from_millis(250))
        );
    }

    #[test]
    fn test_normalize_key_composite_id() {
        assert_eq!(normalize_key("default:users/abc123"), "abc123");
    }

    #[test]
    fn test_normalize_key_with_multiple_slashes() {
        assert_eq!(normalize_key("default:some/nested/path/uuid"), "uuid");
    }

    #[test]
    fn test_normalize_key_plain_key() {
        assert_eq!(normalize_key("abc123"), "abc123");
    }

    #[test]
    fn test_normalize_key_empty() {
        assert_eq!(normalize_key(""), "");
    }

    #[test]
    fn test_normalize_key_trailing_slash() {
        assert_eq!(normalize_key("default:users/"), "");
    }

    #[test]
    fn test_encode_key_for_url_refuses_dot_and_empty_keys() {
        for bad in ["", ".", "..", "default:users/..", "default:users/"] {
            assert!(encode_key_for_url(bad).is_err(), "{bad:?} must be refused");
        }
        assert_eq!(encode_key_for_url("a.b").unwrap(), "a.b");
        assert_eq!(encode_key_for_url("default:users/abc").unwrap(), "abc");
        assert_eq!(encode_key_for_url("a?b").unwrap(), "a%3Fb");
    }

    #[test]
    fn test_json_doc_to_instance_creates_instance() {
        let class = Rc::new(Class::default());
        let json = serde_json::json!({
            "_key": "abc-xyz",
            "_id": "default:test/abc-xyz",
            "name": "Alice",
            "active": true
        });
        let val = json_doc_to_instance(&class, &json);
        match val {
            Value::Instance(inst) => {
                let inst_ref = inst.borrow();
                assert_eq!(inst_ref.get("_key"), Some(Value::String("abc-xyz".into())));
                assert_eq!(inst_ref.get("name"), Some(Value::String("Alice".into())));
                assert_eq!(inst_ref.get("active"), Some(Value::Bool(true)));
            }
            _ => panic!("Expected Value::Instance"),
        }
    }

    #[test]
    fn test_json_doc_to_instance_with_nested_values() {
        let class = Rc::new(Class::default());
        let json = serde_json::json!({
            "count": 42,
            "score": std::f64::consts::PI
        });
        let val = json_doc_to_instance(&class, &json);
        match val {
            Value::Instance(inst) => {
                let inst_ref = inst.borrow();
                assert_eq!(inst_ref.get("count"), Some(Value::Int(42)));
                assert_eq!(
                    inst_ref.get("score"),
                    Some(Value::Float(std::f64::consts::PI))
                );
            }
            _ => panic!("Expected Value::Instance"),
        }
    }

    #[test]
    fn test_json_doc_to_instance_with_null_json() {
        let class = Rc::new(Class::default());
        let json = serde_json::Value::Null;
        let val = json_doc_to_instance(&class, &json);
        match val {
            Value::Instance(inst) => {
                assert!(inst.borrow().fields.is_empty());
            }
            _ => panic!("Expected Value::Instance"),
        }
    }

    #[test]
    fn test_json_doc_to_instance_preserves_class() {
        let class = Rc::new(Class {
            name: "User".to_string(),
            ..Default::default()
        });
        let json = serde_json::json!({ "name": "Bob" });
        let val = json_doc_to_instance(&class, &json);
        match val {
            Value::Instance(inst) => {
                assert_eq!(inst.borrow().class.name, "User");
            }
            _ => panic!("Expected Value::Instance"),
        }
    }

    #[test]
    fn test_class_name_from_id() {
        assert_eq!(
            class_name_from_id("default:organisations/abc123"),
            "Organisation"
        );
        assert_eq!(class_name_from_id("default:users/xyz789"), "User");
        assert_eq!(class_name_from_id("default:blog_posts/def456"), "BlogPost");
        assert_eq!(class_name_from_id("no_slash"), "Instance");
    }

    #[test]
    fn batch_hydration_matches_single_rows_across_collections_and_types() {
        clear_model_classes();
        let class = Rc::new(Class {
            name: "Contact".into(),
            ..Default::default()
        });
        let org = Rc::new(Class {
            name: "Organisation".into(),
            ..Default::default()
        });
        register_model_class("Contact", class.clone());
        register_model_class("Organisation", org);
        let rows = vec![
            serde_json::json!({"_id":"a:organisations/1","n":1}),
            serde_json::json!({"_id":"a:organisations/2","n":2}),
            serde_json::json!({"_id":"a:contacts/3","type":"Organisation","n":3}),
            serde_json::json!({"type":"Organisation","n":4}),
            serde_json::json!({"n":5}),
            serde_json::json!({"_id":"b:organisations/6","n":6}),
        ];
        for (loaded, row) in hydrate_documents(&class, rows.clone())
            .into_iter()
            .zip(&rows)
        {
            let Value::Instance(record) = loaded else {
                panic!("expected instance")
            };
            let record = record.borrow();
            assert!(Rc::ptr_eq(
                &record.class,
                &resolve_instance_class(&class, row)
            ));
            assert_eq!(record.get("n"), Some(json_to_value(&row["n"])));
        }
        clear_model_classes();
    }

    #[test]
    fn test_json_doc_to_instance_with_id_derives_correct_class() {
        clear_model_classes();

        let contact_class = Rc::new(Class {
            name: "Contact".to_string(),
            ..Default::default()
        });
        let organisation_class = Rc::new(Class {
            name: "Organisation".to_string(),
            ..Default::default()
        });

        register_model_class("Contact", contact_class.clone());
        register_model_class("Organisation", organisation_class.clone());

        let json = serde_json::json!({
            "_id": "default:organisations/019da674-194a-713d-94c7-47228ed73f90",
            "_key": "019da674-194a-713d-94c7-47228ed73f90",
            "name": "solisoft",
            "email": "contact@solisoft.net"
        });

        let val = json_doc_to_instance(&contact_class, &json);
        match val {
            Value::Instance(inst) => {
                assert_eq!(inst.borrow().class.name, "Organisation");
                assert_eq!(
                    inst.borrow().get("name"),
                    Some(Value::String("solisoft".into()))
                );
                assert_eq!(
                    inst.borrow().get("email"),
                    Some(Value::String("contact@solisoft.net".into()))
                );
            }
            _ => panic!("Expected Value::Instance, got {:?}", val),
        }

        clear_model_classes();
    }

    #[test]
    fn test_json_doc_to_instance_falls_back_when_class_not_found() {
        clear_model_classes();

        let contact_class = Rc::new(Class {
            name: "Contact".to_string(),
            ..Default::default()
        });

        let json = serde_json::json!({
            "_id": "default:organisations/some-uuid",
            "_key": "some-uuid",
            "name": "solisoft"
        });

        let val = json_doc_to_instance(&contact_class, &json);
        match val {
            Value::Instance(inst) => {
                assert_eq!(inst.borrow().class.name, "Contact");
            }
            _ => panic!("Expected Value::Instance"),
        }

        clear_model_classes();
    }
}
