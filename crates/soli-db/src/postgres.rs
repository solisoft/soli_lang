//! PostgreSQL document backend (Phase 1).
//!
//! Each model collection is a table with `_key TEXT PRIMARY KEY` and
//! `doc JSONB` holding the full Soli document (including system fields).

use super::pool::{Manager, Pool, Pooled};
use super::registry::{active_connection_name, active_spec};
use super::sql_compile::{
    compile_aggregate_d, compile_count_d, compile_delete_all_d, compile_exists_d,
    compile_extreme_d, compile_group_by_d, compile_insert_many_d, compile_select_by_keys_d,
    compile_select_d, compile_select_json_text_in_d, compile_update_all_d, create_table_sql_d,
    drop_table_sql_d, migrations_table_sql_d, Dialect, GroupAgg, ListQuery, SqlAgg, SqlBind,
};
use super::tls::MaybeTls;
use postgres::types::{ToSql, Type};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

struct PgManager {
    config: postgres::Config,
    tls: MaybeTls,
}

impl Manager for PgManager {
    type Conn = PgConn;

    fn connect(&self) -> Result<PgConn, String> {
        let client = self
            .config
            .connect(self.tls.clone())
            .map_err(|e| error_chain(&e))?;
        Ok(PgConn {
            client,
            statements: HashMap::new(),
            discard: false,
        })
    }

    fn ping(&self, conn: &mut PgConn) -> bool {
        conn.client.simple_query("").is_ok()
    }

    fn is_broken(&self, conn: &mut PgConn) -> bool {
        conn.discard || conn.client.is_closed()
    }
}

/// Statements kept per connection. The adapter's SQL comes from a few shapes,
/// but a filter can inline an `IN` list of any length: past this many the
/// cache starts over rather than growing (a dropped `Statement` is closed on
/// the server).
const STATEMENT_CACHE: usize = 256;

/// A pooled connection and the statements prepared on it.
///
/// `Client::query(&str, …)` prepares the statement on every call — a Parse /
/// Describe round trip before the Bind / Execute one — and closes it after, so
/// every query cost two round trips and a fresh plan. Here a statement is
/// prepared once per connection: a repeated query is one round trip, and the
/// server can settle on a generic plan.
///
/// The three methods shadow the `Client` ones of the same name and signature,
/// so call sites read as before; everything else derefs to the `Client`.
pub(crate) struct PgConn {
    client: postgres::Client,
    discard: bool,
    statements: HashMap<String, postgres::Statement>,
}

impl PgConn {
    fn statement(&mut self, sql: &str) -> Result<postgres::Statement, postgres::Error> {
        if let Some(statement) = self.statements.get(sql) {
            return Ok(statement.clone());
        }
        let statement = self.client.prepare(sql)?;
        if self.statements.len() >= STATEMENT_CACHE {
            self.statements.clear();
        }
        self.statements.insert(sql.to_owned(), statement.clone());
        Ok(statement)
    }

    fn run<T>(
        &mut self,
        sql: &str,
        call: impl Fn(&mut postgres::Client, &postgres::Statement) -> Result<T, postgres::Error>,
    ) -> Result<T, postgres::Error> {
        let statement = self.statement(sql)?;
        match call(&mut self.client, &statement) {
            Ok(value) => Ok(value),
            Err(e) => {
                // Whatever failed, do not keep a statement that may be stale.
                self.statements.remove(sql);
                // The server re-plans a statement after DDL by itself, but
                // refuses one whose result columns changed (0A000 "cached plan
                // must not change result type"). Prepare it again — unless a
                // transaction is open, which the error has already aborted.
                let replan = e.code() == Some(&postgres::error::SqlState::FEATURE_NOT_SUPPORTED);
                if replan && !TX_ACTIVE.get() {
                    let statement = self.statement(sql)?;
                    return call(&mut self.client, &statement);
                }
                Err(e)
            }
        }
    }

    pub fn query(
        &mut self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<postgres::Row>, postgres::Error> {
        self.run(sql, |client, statement| client.query(statement, params))
    }

    pub fn query_one(
        &mut self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<postgres::Row, postgres::Error> {
        self.run(sql, |client, statement| client.query_one(statement, params))
    }

    pub fn execute(
        &mut self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, postgres::Error> {
        self.run(sql, |client, statement| client.execute(statement, params))
    }
}

impl std::ops::Deref for PgConn {
    type Target = postgres::Client;

    fn deref(&self) -> &postgres::Client {
        &self.client
    }
}

impl std::ops::DerefMut for PgConn {
    fn deref_mut(&mut self) -> &mut postgres::Client {
        &mut self.client
    }
}

type PgPool = Pool<PgManager>;
type PgPooled = Pooled<PgManager>;

static POOLS: OnceLock<Mutex<HashMap<String, PgPool>>> = OnceLock::new();

/// The tenant pools in `POOLS`, oldest first, so a server with many tenants
/// does not keep a pool open for every one it ever served.
static TENANT_POOLS: super::tenancy::PoolBudget = super::tenancy::PoolBudget::new();

/// Open SQL transaction on this thread: holds one pool connection until
/// commit/rollback. Nested `Model.transaction` increments `nest` only.
struct TxState {
    conn: PgPooled,
    nest: u32,
    /// Connection name the tx was begun on. Ops on OTHER postgres connections
    /// must not reuse this connection — that would execute them on the wrong
    /// database (silent cross-database write).
    name: String,
}

crate::request_local! {
    static TX: RefCell<Option<TxState>> = const { RefCell::new(None) };
    /// Fast flag so `has_active_tx` never needs to borrow `TX` (avoids RefCell
    /// conflicts while `with_conn` temporarily takes the connection).
    static TX_ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Re-entrancy for `with_conn` (e.g. `insert` → `ensure_table` →
    /// `with_conn`): the live client plus the connection name it belongs to,
    /// so a nested op on a DIFFERENT named connection never borrows it.
    static ACTIVE_CLIENT: RefCell<Option<(*mut PgConn, String)>> =
        const { RefCell::new(None) };
}

/// Panic-safe reset for `ACTIVE_CLIENT`: if `f` unwinds, the pointer must not
/// dangle into the next `with_conn` on this (reused worker) thread.
struct ActiveClientGuard;

impl ActiveClientGuard {
    fn set(client: &mut PgConn, name: String) -> Self {
        ACTIVE_CLIENT.with(|c| *c.borrow_mut() = Some((client as *mut PgConn, name)));
        ActiveClientGuard
    }
}

impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        ACTIVE_CLIENT.with(|c| *c.borrow_mut() = None);
    }
}

/// A driver error's message plus the causes underneath it.
///
/// Connection failures keep the useful part in the source chain: a refused TLS
/// handshake displays as "error performing TLS handshake", and only its cause
/// says "server does not support TLS" — which is the sentence that tells an
/// operator to drop `sslmode=require` or switch TLS on server-side.
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut next = e.source();
    while let Some(cause) = next {
        let message = cause.to_string();
        if !text.contains(&message) {
            text.push_str(": ");
            text.push_str(&message);
        }
        next = cause.source();
    }
    text
}

/// Render a driver error usefully, and classify a constraint violation.
///
/// `postgres::Error`'s own `Display` is the string "db error" — every message
/// the user saw was that plus our context. The real information lives in
/// `as_db_error()`: SQLSTATE, the primary message, DETAIL, and the offending
/// column or constraint name.
fn pg_error(context: &str, e: &postgres::Error) -> String {
    let Some(db) = e.as_db_error() else {
        return format!("{context}: {}", error_chain(e));
    };
    let mut text = format!("{context}: {}", db.message());
    if let Some(detail) = db.detail() {
        text.push_str(&format!(" ({detail})"));
    }
    let kind = match db.code().code() {
        "23505" => Some(super::error::ConstraintKind::Unique),
        "23503" => Some(super::error::ConstraintKind::ForeignKey),
        "23502" => Some(super::error::ConstraintKind::NotNull),
        "23514" => Some(super::error::ConstraintKind::Check),
        _ => None,
    };
    match kind {
        // The state tells a value the column refuses (22xxx) from a failure.
        None => format!("{text} [SQLSTATE {}]", db.code().code()),
        Some(kind) => {
            // 23502 names the column directly; the key violations put it in
            // DETAIL as `Key (col)=(value)`.
            let column = db
                .column()
                .map(str::to_string)
                .or_else(|| db.detail().and_then(super::error::column_from_key_detail));
            let constraint = super::error::Constraint::new(kind)
                .with_column(column)
                .with_name(db.constraint().map(str::to_string));
            format!("{} {text}", constraint.to_marker())
        }
    }
}

/// Parse a connection URL into a driver config plus the TLS connector it asked
/// for.
///
/// The TLS options come out of the URL first: `tokio_postgres` rejects
/// `sslrootcert` as an unknown option, and of the five `sslmode` values it only
/// understands three (`verify-ca` / `verify-full` are the client's own work, not
/// the protocol's). `ssl_mode` is only overridden when the URL actually said
/// something, so a libpq keyword-form connection string — which has no query
/// string to lift — keeps the mode its own parser found.
fn config_and_tls(url: &str, name: &str) -> Result<(postgres::Config, MaybeTls), String> {
    let (cleaned, ssl) = super::tls::split_url(url)?;
    super::tls::warn_if_unverified(url, &ssl);
    let mut config = cleaned
        .parse::<postgres::Config>()
        .map_err(|e| format!("invalid DATABASE_URL ({name}): {e}"))?;
    if config.get_connect_timeout().is_none() {
        config.connect_timeout(super::pool::OPEN_TIMEOUT);
    }
    // A server that is gone without a word (a cut network, a failed host) is
    // noticed within a minute, under a query too; the system waits two hours.
    config
        .keepalives_idle(Duration::from_secs(30))
        .keepalives_interval(Duration::from_secs(10))
        .keepalives_retries(3);
    if config.get_tcp_user_timeout().is_none() {
        config.tcp_user_timeout(Duration::from_secs(60));
    }
    if ssl.mode.is_some() {
        config.ssl_mode(super::tls::postgres_driver_ssl_mode(ssl.mode()));
    }
    let tls =
        super::tls::postgres_connector(&ssl).map_err(|e| format!("connection {name:?}: {e}"))?;
    Ok((config, tls))
}

/// The TLS mode a URL asked for, when that mode forbids falling back to
/// cleartext. `None` for `disable` and `prefer`, which have nothing to promise.
fn mandatory_tls_mode(url: &str) -> Option<super::tls::SslMode> {
    let mode = super::tls::split_url(url).ok()?.1.mode();
    (mode.encrypts() && !mode.may_fall_back()).then_some(mode)
}

/// A single connection outside the pool (maintenance DDL, `db.execute`), with
/// the same TLS treatment the pool gets.
fn connect_direct(
    url: &str,
    on_error: impl Fn(&postgres::Error) -> String,
) -> Result<postgres::Client, String> {
    let (config, tls) = config_and_tls(url, "postgres")?;
    match super::pool::within_open_timeout(move || config.connect(tls))? {
        Ok(client) => Ok(client),
        Err(e) => Err(on_error(&e)),
    }
}

fn pools() -> &'static Mutex<HashMap<String, PgPool>> {
    POOLS.get_or_init(|| Mutex::new(HashMap::new()))
}

thread_local! {
    /// The pool this thread handed out last, with the connection name and url
    /// it is cached under in `POOLS`. Almost every query on a worker targets the
    /// same connection, so this answers `pool_for_active` without the global
    /// mutex, the spec copy or the `format!`ed key. A tenant pool `POOLS` has
    /// closed stays usable here until this thread asks for another one.
    static LAST_POOL: RefCell<Option<(String, String, PgPool)>> = const { RefCell::new(None) };
}

fn pool_for_active() -> Result<PgPool, String> {
    let recent = super::registry::with_active_spec(|spec| {
        if spec.adapter != super::Adapter::Postgres {
            return None;
        }
        let url = spec.url.as_deref()?;
        LAST_POOL.with(|last| {
            last.borrow()
                .as_ref()
                .filter(|(name, cached_url, _)| *name == spec.name && cached_url == url)
                .map(|(_, _, pool)| pool.clone())
        })
    })?;
    if let Some(pool) = recent {
        return Ok(pool);
    }
    pool_for_active_uncached()
}

fn pool_for_active_uncached() -> Result<PgPool, String> {
    let name = active_connection_name();
    let spec = active_spec()?;
    if spec.adapter != super::Adapter::Postgres {
        return Err(format!(
            "connection {:?} is {}, not postgres",
            name,
            spec.adapter.as_str()
        ));
    }
    let url = spec
        .url
        .clone()
        .ok_or_else(|| format!("connection {name:?}: url required for postgres"))?;
    // Keyed by name AND url, so a connection repointed at a different database
    // (a config change, an app switching at runtime) does not keep handing back
    // the pool for the old one. See the matching comment in `sqlite.rs`.
    let cache_key = format!("{name}\u{1f}{url}");
    let remember = |pool: &PgPool| {
        LAST_POOL.with(|last| {
            *last.borrow_mut() = Some((name.clone(), url.clone(), pool.clone()));
        });
    };
    let mut map = pools().lock().unwrap();
    if let Some(p) = map.get(&cache_key) {
        remember(p);
        return Ok(p.clone());
    }
    let (config, tls) = config_and_tls(&url, &name)?;
    let max = spec.pool_size.unwrap_or(10).max(1);
    let pool = Pool::new(
        PgManager { config, tls },
        max,
        Duration::from_secs(10),
        Some(super::pool::PING_AFTER),
    );
    // Open the first connection now: an unreachable server or a refused TLS
    // handshake fails here, once per pool, rather than on the first query —
    // `ensure_connected` relies on it. The connection then stays in the pool.
    if let Err(e) = pool.get() {
        return Err(match mandatory_tls_mode(&url) {
            Some(mode) => format!(
                "connection {name:?} asked for sslmode={}: {e}",
                mode.as_str()
            ),
            None => format!("postgres pool ({name}): {e}"),
        });
    }
    // A pool per tenant database, within a budget (`tenancy::PoolBudget`): the
    // oldest tenant pool closes when one more would pass it.
    if super::tenancy::active_is_template() {
        for closed in TENANT_POOLS.admit(&cache_key) {
            map.remove(&closed);
        }
    }
    map.insert(cache_key, pool.clone());
    remember(&pool);
    Ok(pool)
}

pub fn ensure_connected() -> Result<(), String> {
    let _ = pool_for_active()?;
    Ok(())
}

pub fn has_active_tx() -> bool {
    TX_ACTIVE.get()
}

/// Whether an application transaction is open **on the connection this op will
/// run against**, i.e. whether `with_conn` is about to hand back the
/// transaction's own client. Mirrors the `tx_matches` test in `with_conn`.
///
/// Code that needs its own atomic unit must ask this before issuing `BEGIN`:
/// inside an open transaction, `BEGIN` is a no-op warning and the following
/// `COMMIT` would commit the *caller's* transaction.
fn tx_open_on_active_connection() -> bool {
    if !TX_ACTIVE.get() {
        return false;
    }
    let name = active_connection_name();
    TX.with(|c| c.borrow().as_ref().is_some_and(|t| t.name == name))
}

fn map_isolation(level: Option<&str>) -> Result<&'static str, String> {
    match level
        .unwrap_or("read_committed")
        .to_ascii_lowercase()
        .as_str()
    {
        "read_committed" | "read committed" => Ok("READ COMMITTED"),
        "repeatable_read" | "repeatable read" => Ok("REPEATABLE READ"),
        "serializable" => Ok("SERIALIZABLE"),
        "read_uncommitted" | "read uncommitted" => Ok("READ UNCOMMITTED"),
        other => Err(format!(
            "unsupported isolation level {other:?} for postgres \
             (use read_committed, repeatable_read, serializable)"
        )),
    }
}

/// Begin a transaction on a checked-out pool connection (held until commit/rollback).
pub fn begin_transaction(isolation_level: Option<&str>) -> Result<String, String> {
    TX.with(|cell| {
        let mut slot = cell.borrow_mut();
        let name = active_connection_name();
        if let Some(tx) = slot.as_mut() {
            if tx.name != name {
                return Err(format!(
                    "a transaction is already open on connection {:?}; cannot begin one \
                     on {:?} from the same block (one SQL transaction per thread)",
                    tx.name, name
                ));
            }
            tx.nest += 1;
            return Ok(format!("sql-pg-nested-{}", tx.nest));
        }
        let iso = map_isolation(isolation_level)?;
        let pool = pool_for_active()?;
        let mut conn = pool
            .get()
            .map_err(|e| format!("postgres transaction checkout: {e}"))?;
        conn.batch_execute(&format!("BEGIN ISOLATION LEVEL {iso}"))
            .map_err(|e| pg_error("postgres BEGIN", &e))?;
        *slot = Some(TxState {
            conn,
            nest: 0,
            name,
        });
        TX_ACTIVE.set(true);
        Ok("sql-pg".into())
    })
}

pub fn commit_transaction() -> Result<(), String> {
    TX.with(|cell| {
        let mut slot = cell.borrow_mut();
        let tx = slot
            .as_mut()
            .ok_or_else(|| "No active postgres transaction".to_string())?;
        if tx.nest > 0 {
            tx.nest -= 1;
            return Ok(());
        }
        let Some(mut state) = slot.take() else {
            return Err("No active postgres transaction".to_string());
        };
        TX_ACTIVE.set(false);
        let Err(error) = state.conn.batch_execute(super::sql::PG_COMMIT) else {
            return Ok(());
        };
        // Back to the pool out of the transaction, or not trusted.
        if state.conn.batch_execute("ROLLBACK").is_err() {
            state.conn.mark_suspect();
        }
        if error.code() == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION) {
            return Err(super::sql::PG_ABORTED.to_string());
        }
        Err(pg_error("postgres COMMIT", &error))
    })
}

pub fn rollback_transaction() -> Result<(), String> {
    TX.with(|cell| {
        let mut slot = cell.borrow_mut();
        let Some(tx) = slot.as_mut() else {
            return Ok(());
        };
        if tx.nest > 0 {
            tx.nest -= 1;
            return Ok(());
        }
        let mut state = slot.take().expect("tx present");
        TX_ACTIVE.set(false);
        state
            .conn
            .batch_execute("ROLLBACK")
            .map_err(|e| pg_error("postgres ROLLBACK", &e))
    })
}

/// Drop transaction state, rolling back if still open (defensive for worker reuse).
pub fn clear_transaction() {
    TX.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(mut state) = slot.take() {
            TX_ACTIVE.set(false);
            let _ = state.conn.batch_execute("ROLLBACK");
        }
    });
}

fn with_conn<T>(f: impl FnOnce(&mut PgConn) -> Result<T, String>) -> Result<T, String> {
    let name = active_connection_name();

    // Re-entrant (insert → ensure_table → with_conn) — reuse the outer client
    // only when the nested op targets the SAME named connection.
    let reentrant = ACTIVE_CLIENT.with(|c| match &*c.borrow() {
        Some((ptr, n)) if *n == name => Some(*ptr),
        _ => None,
    });
    if let Some(ptr) = reentrant {
        // SAFETY: pointer set only for the duration of an outer with_conn on
        // this thread; the guard clears it even on unwind.
        let client = unsafe { &mut *ptr };
        return f(client);
    }

    // Prefer the open transaction connection — but only for ops on the SAME
    // named connection: handing it to another connection's op would execute
    // that op on the wrong database. Take it out of the RefCell so nested
    // helpers (has_active_tx, begin nest) don't fight borrow_mut.
    struct RestoreTx(Option<TxState>);
    impl Drop for RestoreTx {
        fn drop(&mut self) {
            if let Some(state) = self.0.take() {
                TX.with(|c| *c.borrow_mut() = Some(state));
            }
        }
    }

    let tx_matches = TX.with(|c| c.borrow().as_ref().is_some_and(|t| t.name == name));
    if tx_matches {
        let mut restore = RestoreTx(TX.with(|c| c.borrow_mut().take()));
        if let Some(ref mut state) = restore.0 {
            let client: &mut PgConn = &mut state.conn;
            let _guard = ActiveClientGuard::set(client, name);
            return f(client);
        }
    }

    let pool = pool_for_active()?;
    let mut conn = pool.get().map_err(|e| format!("postgres checkout: {e}"))?;
    let result = {
        let client: &mut PgConn = &mut conn;
        let _guard = ActiveClientGuard::set(client, name);
        f(client)
    };
    if result.is_err() {
        conn.mark_suspect();
    }
    result
}

// ---------- document CRUD ----------

pub fn insert(
    table: &str,
    key: Option<&str>,
    document: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // Only a retry after a stale "table exists" memo needs the document twice.
    let mut document = Some(document);
    super::ensured::write_with_table(table, has_active_tx(), ensure_table, |may_retry| {
        let attempt = if may_retry {
            document.clone()
        } else {
            document.take()
        };
        insert_into_existing(
            table,
            key,
            attempt.expect("document consumed only by the last attempt"),
            false,
        )
    })
}

/// `insert` that refuses a key already taken instead of replacing that row
/// — what `Model.create(data, {"key": k})` promises.
pub fn insert_new(
    table: &str,
    key: &str,
    document: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mut document = Some(document);
    super::ensured::write_with_table(table, has_active_tx(), ensure_table, |may_retry| {
        let attempt = if may_retry {
            document.clone()
        } else {
            document.take()
        };
        insert_into_existing(
            table,
            Some(key),
            attempt.expect("document consumed only by the last attempt"),
            true,
        )
    })
}

/// `insert` minus the `ensure_table`, which `ensured::write_with_table` owns.
fn insert_into_existing(
    table: &str,
    key: Option<&str>,
    mut document: serde_json::Value,
    strict: bool,
) -> Result<serde_json::Value, String> {
    let key = resolve_key(key, &mut document)?;
    if let Some(obj) = document.as_object_mut() {
        obj.insert("_key".to_string(), serde_json::json!(key));
    }
    let table_q = Dialect::Postgres.quote_ident(table)?;
    let conflict = if strict {
        ""
    } else {
        " ON CONFLICT (_key) DO UPDATE SET doc = EXCLUDED.doc"
    };
    let sql = format!("INSERT INTO {table_q} (_key, doc) VALUES ($1, $2){conflict} RETURNING doc");
    let _trace = super::trace::start_plain(&sql);
    with_conn(|client| {
        let row = client
            .query_one(&sql, &[&key, &document])
            .map_err(|e| pg_error("postgres insert", &e))?;
        let doc: serde_json::Value = row.get(0);
        Ok(doc)
    })
}

/// Insert many documents in one statement per chunk.
pub fn insert_many(table: &str, rows: &[(String, serde_json::Value)]) -> Result<u64, String> {
    super::ensured::write_with_table(table, has_active_tx(), ensure_table, |_| {
        insert_many_into_existing(table, rows)
    })
}

/// `insert_many` minus the `ensure_table`, which `ensured::write_with_table` owns.
fn insert_many_into_existing(
    table: &str,
    rows: &[(String, serde_json::Value)],
) -> Result<u64, String> {
    let compiled = compile_insert_many_d(Dialect::Postgres, table, rows)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|client| {
        let owned = bind_owned(&compiled.params);
        let refs = bind_refs(&owned);
        client
            .execute(&compiled.sql, &refs)
            .map_err(|e| pg_error("postgres insert_many", &e))
    })
}

pub fn get(table: &str, key: &str) -> Result<Option<serde_json::Value>, String> {
    super::ensured::read_with_table(
        table,
        has_active_tx(),
        table_exists,
        || None,
        || {
            let table_q = Dialect::Postgres.quote_ident(table)?;
            let sql = format!("SELECT doc FROM {table_q} WHERE _key = $1");
            let key_bind = [SqlBind::Text(key.to_string())];
            let mut trace = super::trace::start(&sql, &key_bind);
            with_conn(|client| {
                let rows = client
                    .query(&sql, &[&key])
                    .map_err(|e| pg_error("postgres get", &e))?;
                trace.returned(rows.len());
                Ok(rows.first().map(|r| r.get(0)))
            })
        },
    )
}

/// Update a document. When `merge` is true (Model.update / soft_delete /
/// touch), patch fields into the existing JSONB with `doc || patch` so
/// unspecified keys are preserved. When false, replace the whole document.
pub fn update(
    table: &str,
    key: &str,
    document: serde_json::Value,
    merge: bool,
) -> Result<serde_json::Value, String> {
    update_with(table, key, document, merge, false)
}

/// [`update`], which inserts a row that is not there — or, with
/// `must_exist`, refuses it (`sql::update_row`).
pub fn update_with(
    table: &str,
    key: &str,
    document: serde_json::Value,
    merge: bool,
    must_exist: bool,
) -> Result<serde_json::Value, String> {
    // Only a retry after a stale "table exists" memo needs the document twice.
    let mut document = Some(document);
    super::ensured::write_with_table(table, has_active_tx(), ensure_table, |may_retry| {
        let attempt = if may_retry {
            document.clone()
        } else {
            document.take()
        };
        update_existing(
            table,
            key,
            attempt.expect("document consumed only by the last attempt"),
            merge,
            must_exist,
        )
    })
}

/// Replace the document of `key` only while its `lock_version` is still
/// `expected` (a missing one counts as 0): `false` when another write got
/// there first. Optimistic locking (`optimistic_lock` on a model) — every
/// write of a locked model bumps the version, so this one statement is the
/// whole compare-and-swap.
pub fn replace_if_version(
    table: &str,
    key: &str,
    mut document: serde_json::Value,
    expected: i64,
) -> Result<bool, String> {
    if let Some(obj) = document.as_object_mut() {
        obj.insert("_key".to_string(), serde_json::json!(key));
    }
    let table_q = Dialect::Postgres.quote_ident(table)?;
    let sql = format!(
        "UPDATE {table_q} SET doc = $2::jsonb \
         WHERE _key = $1 AND COALESCE((doc->>'lock_version')::bigint, 0) = $3"
    );
    let _trace = super::trace::start_plain(&sql);
    with_conn(|client| {
        let changed = client
            .execute(&sql, &[&key, &document, &expected])
            .map_err(|e| pg_error("postgres update (locked)", &e))?;
        Ok(changed == 1)
    })
}

/// `update` minus the `ensure_table`, which `ensured::write_with_table` owns.
fn update_existing(
    table: &str,
    key: &str,
    mut document: serde_json::Value,
    merge: bool,
    must_exist: bool,
) -> Result<serde_json::Value, String> {
    if let Some(obj) = document.as_object_mut() {
        obj.insert("_key".to_string(), serde_json::json!(key));
    }
    let table_q = Dialect::Postgres.quote_ident(table)?;
    if merge {
        // Postgres has no core RFC-7396 merge, and `||` is not one: it is
        // shallow (a nested object in the patch REPLACES the stored object,
        // destroying its other keys) and it stores a null instead of removing
        // the key. SQLite's `json_patch` and MySQL's `JSON_MERGE_PATCH` both do
        // RFC 7396, so the same `Model.update` behaved differently per adapter.
        // See `super::merge` for the canonical semantics.
        //
        // A patch of scalars/arrays/nulls only can still be done atomically in
        // one statement: `||` overwrites each key, and the trailing `- keys`
        // removes the ones whose patch value was null. A patch containing a
        // nested object needs recursion, so it takes the locked read-merge-write
        // path below.
        if !super::merge::needs_recursive_merge(&document) {
            let sql = format!(
                "UPDATE {table_q} SET doc = (COALESCE(doc, '{{}}'::jsonb) || $2::jsonb) - (\
                     SELECT COALESCE(array_agg(key), ARRAY[]::text[]) \
                     FROM jsonb_each($2::jsonb) WHERE value = 'null'::jsonb\
                 ) WHERE _key = $1 RETURNING doc"
            );
            let _trace = super::trace::start_plain(&sql);
            return with_conn(|client| {
                let rows = client
                    .query(&sql, &[&key, &document])
                    .map_err(|e| pg_error("postgres update (merge)", &e))?;
                if let Some(row) = rows.first() {
                    return Ok(row.get(0));
                }
                if must_exist {
                    return Err(super::sql::row_not_found(table, key));
                }
                // No existing row — insert the patch as the full document, with
                // its nulls dropped so the result matches a merge into `{}`.
                let mut fresh = serde_json::json!({});
                super::merge::merge_patch(&mut fresh, &document);
                let insert_sql =
                    format!("INSERT INTO {table_q} (_key, doc) VALUES ($1, $2) RETURNING doc");
                let row = client
                    .query_one(&insert_sql, &[&key, &fresh])
                    .map_err(|e| pg_error("postgres update (merge insert)", &e))?;
                Ok(row.get(0))
            });
        }

        // Recursive merge: read the row under a row lock, merge in process, write
        // it back. `FOR UPDATE` inside the transaction is what keeps this as
        // atomic as the single-statement path — two concurrent merges serialize
        // on the row rather than clobbering each other.
        let select_sql = format!("SELECT doc FROM {table_q} WHERE _key = $1 FOR UPDATE");
        let update_sql = format!("UPDATE {table_q} SET doc = $2 WHERE _key = $1 RETURNING doc");
        let insert_sql = format!("INSERT INTO {table_q} (_key, doc) VALUES ($1, $2) RETURNING doc");
        let _trace = super::trace::start_plain(&update_sql);
        // Inside an application transaction (`transaction(fn() { ... })`)
        // `with_conn` hands back that transaction's client, so a bare
        // BEGIN/COMMIT here would commit the caller's work early and make its
        // later rollback a no-op. Nest with a savepoint instead.
        let nested = tx_open_on_active_connection();
        let (open_sql, commit_sql, undo_sql) = if nested {
            (
                "SAVEPOINT soli_merge",
                "RELEASE SAVEPOINT soli_merge",
                "ROLLBACK TO SAVEPOINT soli_merge",
            )
        } else {
            ("BEGIN", "COMMIT", "ROLLBACK")
        };
        return with_conn(|client| {
            client
                .batch_execute(open_sql)
                .map_err(|e| pg_error("postgres update (merge begin)", &e))?;
            let result = (|| -> Result<serde_json::Value, String> {
                let existing = client
                    .query(&select_sql, &[&key])
                    .map_err(|e| pg_error("postgres update (merge select)", &e))?;
                match existing.first() {
                    Some(row) => {
                        let mut doc: serde_json::Value = row.get(0);
                        super::merge::merge_patch(&mut doc, &document);
                        let updated = client
                            .query_one(&update_sql, &[&key, &doc])
                            .map_err(|e| pg_error("postgres update (merge write)", &e))?;
                        Ok(updated.get(0))
                    }
                    None if must_exist => Err(super::sql::row_not_found(table, key)),
                    None => {
                        let mut fresh = serde_json::json!({});
                        super::merge::merge_patch(&mut fresh, &document);
                        let inserted = client
                            .query_one(&insert_sql, &[&key, &fresh])
                            .map_err(|e| pg_error("postgres update (merge insert)", &e))?;
                        Ok(inserted.get(0))
                    }
                }
            })();
            match result {
                Ok(doc) => {
                    client
                        .batch_execute(commit_sql)
                        .map_err(|e| pg_error("postgres update (merge commit)", &e))?;
                    Ok(doc)
                }
                Err(e) => {
                    // Undo only this merge; an enclosing transaction keeps
                    // everything it had already written and stays open so the
                    // caller decides its fate.
                    let _ = client.batch_execute(undo_sql);
                    Err(e)
                }
            }
        });
    }
    if must_exist {
        let sql = format!("UPDATE {table_q} SET doc = $2 WHERE _key = $1 RETURNING doc");
        let _trace = super::trace::start_plain(&sql);
        return with_conn(|client| {
            let rows = client
                .query(&sql, &[&key, &document])
                .map_err(|e| pg_error("postgres update (replace)", &e))?;
            match rows.first() {
                Some(row) => Ok(row.get(0)),
                None => Err(super::sql::row_not_found(table, key)),
            }
        });
    }
    let sql = format!(
        "INSERT INTO {table_q} (_key, doc) VALUES ($1, $2) \
         ON CONFLICT (_key) DO UPDATE SET doc = EXCLUDED.doc \
         RETURNING doc"
    );
    let _trace = super::trace::start_plain(&sql);
    with_conn(|client| {
        let row = client
            .query_one(&sql, &[&key, &document])
            .map_err(|e| pg_error("postgres update", &e))?;
        Ok(row.get(0))
    })
}

pub fn delete(table: &str, key: &str) -> Result<bool, String> {
    super::ensured::read_with_table(
        table,
        has_active_tx(),
        table_exists,
        || false,
        || {
            let table_q = Dialect::Postgres.quote_ident(table)?;
            let sql = format!("DELETE FROM {table_q} WHERE _key = $1");
            let _trace = super::trace::start_plain(&sql);
            with_conn(|client| {
                client
                    .execute(&sql, &[&key])
                    .map(|n| n > 0)
                    .map_err(|e| pg_error("postgres delete", &e))
            })
        },
    )
}

pub fn select(q: &ListQuery) -> Result<Vec<serde_json::Value>, String> {
    super::ensured::read_with_table(&q.table, has_active_tx(), table_exists, Vec::new, || {
        let compiled = compile_select_d(Dialect::Postgres, q)?;
        let _trace = super::trace::start(&compiled.sql, &compiled.params);
        _trace.rows(query_docs(&compiled.sql, &compiled.params))
    })
}

/// Batch-fetch documents by primary key (includes belongs_to).
pub fn select_by_keys(table: &str, keys: &[String]) -> Result<Vec<serde_json::Value>, String> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    super::ensured::read_with_table(table, has_active_tx(), table_exists, Vec::new, || {
        let compiled = compile_select_by_keys_d(Dialect::Postgres, table, keys)?;
        let _trace = super::trace::start(&compiled.sql, &compiled.params);
        _trace.rows(query_docs(&compiled.sql, &compiled.params))
    })
}

pub fn relation_counts(
    spec: &super::sql_compile::RelationCount<'_>,
    keys: &[String],
) -> Result<Vec<serde_json::Value>, String> {
    spec.read(
        Dialect::Postgres,
        keys,
        has_active_tx(),
        table_exists,
        |q| {
            let trace = super::trace::start(&q.sql, &q.params);
            trace.rows(query_docs(&q.sql, &q.params))
        },
    )
}

/// Batch-fetch where a JSON text field is in `values` (includes has_many/has_one).
pub fn select_json_text_in(
    table: &str,
    field: &str,
    values: &[String],
) -> Result<Vec<serde_json::Value>, String> {
    if values.is_empty() {
        return Ok(Vec::new());
    }
    super::ensured::read_with_table(table, has_active_tx(), table_exists, Vec::new, || {
        let compiled = compile_select_json_text_in_d(Dialect::Postgres, table, field, values)?;
        let _trace = super::trace::start(&compiled.sql, &compiled.params);
        _trace.rows(query_docs(&compiled.sql, &compiled.params))
    })
}

/// Multi-row GROUP BY returning plain objects keyed by group fields + aliases.
pub fn group_by(
    q: &ListQuery,
    group_fields: &[String],
    aggs: &[GroupAgg],
) -> Result<Vec<serde_json::Value>, String> {
    super::ensured::read_with_table(&q.table, has_active_tx(), table_exists, Vec::new, || {
        let compiled = compile_group_by_d(Dialect::Postgres, q, group_fields, aggs)?;
        let mut trace = super::trace::start(&compiled.sql, &compiled.params);
        with_conn(|client| {
            let owned = bind_owned(&compiled.params);
            let refs = bind_refs(&owned);
            let rows = client
                .query(&compiled.sql, &refs)
                .map_err(|e| pg_error("postgres group_by", &e))?;
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let mut map = serde_json::Map::new();
                let cols = row.columns();
                for (i, col) in cols.iter().enumerate() {
                    let name = col.name();
                    let v = crate::postgres_cell::read(&row, i)
                        .map_err(|e| format!("postgres group_by: {e}"))?;
                    map.insert(name.to_string(), v);
                }
                out.push(serde_json::Value::Object(map));
            }
            trace.returned(out.len());
            Ok(out)
        })
    })
}

pub fn count(q: &ListQuery) -> Result<i64, String> {
    super::ensured::read_with_table(
        &q.table,
        has_active_tx(),
        table_exists,
        || 0,
        || {
            let compiled = compile_count_d(Dialect::Postgres, q)?;
            let mut trace = super::trace::start(&compiled.sql, &compiled.params);
            with_conn(|client| {
                let owned = bind_owned(&compiled.params);
                let refs = bind_refs(&owned);
                let row = client
                    .query_one(&compiled.sql, &refs)
                    .map_err(|e| pg_error("postgres count", &e))?;
                let n: i64 = row.get(0);
                trace.returned(1);
                Ok(n)
            })
        },
    )
}

pub fn exists(q: &ListQuery) -> Result<bool, String> {
    super::ensured::read_with_table(
        &q.table,
        has_active_tx(),
        table_exists,
        || false,
        || {
            let compiled = compile_exists_d(Dialect::Postgres, q)?;
            let mut trace = super::trace::start(&compiled.sql, &compiled.params);
            with_conn(|client| {
                let owned = bind_owned(&compiled.params);
                let refs = bind_refs(&owned);
                let rows = client
                    .query(&compiled.sql, &refs)
                    .map_err(|e| pg_error("postgres exists", &e))?;
                trace.returned(rows.len());
                Ok(!rows.is_empty())
            })
        },
    )
}

pub fn aggregate(q: &ListQuery, func: SqlAgg, field: &str) -> Result<serde_json::Value, String> {
    super::ensured::read_with_table(
        &q.table,
        has_active_tx(),
        table_exists,
        || serde_json::Value::Null,
        || {
            if matches!(func, SqlAgg::Min | SqlAgg::Max) {
                let compiled = compile_extreme_d(Dialect::Postgres, q, func, field)?;
                let _trace = super::trace::start(&compiled.sql, &compiled.params);
                return Ok(_trace
                    .rows(query_docs(&compiled.sql, &compiled.params))?
                    .into_iter()
                    .next()
                    .unwrap_or(serde_json::Value::Null));
            }
            let compiled = compile_aggregate_d(Dialect::Postgres, q, func, field)?;
            let _trace = super::trace::start(&compiled.sql, &compiled.params);
            with_conn(|client| {
                let owned = bind_owned(&compiled.params);
                let refs = bind_refs(&owned);
                let row = client
                    .query_one(&compiled.sql, &refs)
                    .map_err(|e| pg_error("postgres aggregate", &e))?;
                // COUNT returns i64; SUM/AVG may be f64 or Decimal as string via float.
                if matches!(func, SqlAgg::Count) {
                    let n: i64 = row.get(0);
                    return Ok(serde_json::json!(n));
                }
                let v: Option<f64> = row
                    .try_get(0)
                    .map_err(|e| pg_error("postgres aggregate", &e))?;
                Ok(v.map(|f| serde_json::json!(f))
                    .unwrap_or(serde_json::Value::Null))
            })
        },
    )
}

pub fn delete_all(q: &ListQuery) -> Result<u64, String> {
    super::ensured::read_with_table(
        &q.table,
        has_active_tx(),
        table_exists,
        || 0,
        || {
            let compiled = compile_delete_all_d(Dialect::Postgres, q)?;
            let _trace = super::trace::start(&compiled.sql, &compiled.params);
            with_conn(|client| {
                let owned = bind_owned(&compiled.params);
                let refs = bind_refs(&owned);
                let n = client
                    .execute(&compiled.sql, &refs)
                    .map_err(|e| pg_error("postgres delete_all", &e))?;
                Ok(n)
            })
        },
    )
}

pub fn update_all(q: &ListQuery, patch: serde_json::Value) -> Result<u64, String> {
    super::ensured::read_with_table(
        &q.table,
        has_active_tx(),
        table_exists,
        || 0,
        || {
            let compiled = compile_update_all_d(Dialect::Postgres, q, &patch)?;
            let _trace = super::trace::start(&compiled.sql, &compiled.params);
            with_conn(|client| {
                let owned = bind_owned(&compiled.params);
                let refs = bind_refs(&owned);
                let n = client
                    .execute(&compiled.sql, &refs)
                    .map_err(|e| pg_error("postgres update_all", &e))?;
                Ok(n)
            })
        },
    )
}

fn query_docs(sql: &str, params: &[SqlBind]) -> Result<Vec<serde_json::Value>, String> {
    with_conn(|client| {
        let owned = bind_owned(params);
        let refs = bind_refs(&owned);
        let rows = client
            .query(sql, &refs)
            .map_err(|e| pg_error("postgres query", &e))?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    })
}

// ---------- schema / migrations ----------

pub fn ensure_table(table: &str) -> Result<(), String> {
    let ddl = create_table_sql_d(Dialect::Postgres, table)?;
    with_conn(|client| {
        client
            .batch_execute(&ddl)
            .map_err(|e| pg_error("postgres ensure_table", &e))
    })
}

pub fn drop_table(table: &str) -> Result<(), String> {
    // Tables may be gone after this: stop skipping their `ensure_table`.
    super::ensured::forget_all();
    let ddl = drop_table_sql_d(Dialect::Postgres, table)?;
    with_conn(|client| {
        client
            .batch_execute(&ddl)
            .map_err(|e| pg_error("postgres drop_table", &e))
    })
}

pub fn ensure_migrations_table() -> Result<(), String> {
    with_conn(|client| {
        client
            .batch_execute(migrations_table_sql_d(Dialect::Postgres))
            .map_err(|e| pg_error("postgres migrations table", &e))
    })
}

fn migration_row(r: &postgres::Row) -> Result<super::sql::MigrationRecord, postgres::Error> {
    Ok(super::sql::MigrationRecord {
        version: r.try_get("version")?,
        name: r.try_get("name")?,
        checksum: if r.columns().iter().any(|c| c.name() == "checksum") {
            r.try_get("checksum")?
        } else {
            None
        },
    })
}

pub(crate) fn locked_migration(
    version: &str,
) -> Result<Option<super::sql::MigrationRecord>, String> {
    with_conn(|client| {
        client
            .batch_execute("LOCK TABLE _migrations IN SHARE ROW EXCLUSIVE MODE")
            .map_err(|e| pg_error("postgres lock migrations", &e))?;
        client
            .query_opt("SELECT * FROM _migrations WHERE version = $1", &[&version])
            .and_then(|row| row.as_ref().map(migration_row).transpose())
            .map_err(|e| pg_error("postgres check migration", &e))
    })
}

pub fn list_applied_migrations() -> Result<Vec<(String, String)>, String> {
    Ok(migration_history()?
        .into_iter()
        .map(|m| (m.version, m.name))
        .collect())
}

pub(crate) fn migration_history() -> Result<Vec<super::sql::MigrationRecord>, String> {
    // Rollback scans configured connections even when they have no files.
    // Reading their history must not install a migrations table.
    if !table_exists("_migrations")? {
        return Ok(Vec::new());
    }
    with_conn(|client| {
        let rows = client
            .query("SELECT * FROM _migrations ORDER BY version", &[])
            .map_err(|e| pg_error("postgres list migrations", &e))?;
        rows.iter()
            .map(migration_row)
            .collect::<Result<Vec<_>, postgres::Error>>()
            .map_err(|e| pg_error("postgres migration history", &e))
    })
}

pub fn record_migration(version: &str, name: &str) -> Result<(), String> {
    ensure_migrations_table()?;
    with_conn(|client| {
        client
            .execute(
                "INSERT INTO _migrations (version, name) VALUES ($1, $2) \
                 ON CONFLICT (version) DO NOTHING",
                &[&version, &name],
            )
            .map_err(|e| pg_error("postgres record migration", &e))?;
        Ok(())
    })
}

pub fn remove_migration(version: &str) -> Result<(), String> {
    ensure_migrations_table()?;
    with_conn(|client| {
        client
            .execute("DELETE FROM _migrations WHERE version = $1", &[&version])
            .map_err(|e| pg_error("postgres remove migration", &e))?;
        Ok(())
    })
}

/// Create or drop the database the connection URL names.
///
/// `CREATE DATABASE` cannot run inside the database being created, so this
/// connects to the `postgres` maintenance database on the same server. The name
/// is quoted as an identifier, never interpolated raw.
pub fn create_or_drop_database(drop: bool) -> Result<String, String> {
    // Tables may be gone after this: stop skipping their `ensure_table`.
    super::ensured::forget_all();
    let spec = active_spec()?;
    let url = spec
        .url
        .clone()
        .ok_or_else(|| "connection has no url".to_string())?;
    let (maintenance_url, database) = split_database(&url)?;
    let quoted = Dialect::Postgres.quote_ident(&database)?;

    let mut client = connect_direct(&maintenance_url, |e| {
        format!(
            "could not connect to the postgres maintenance database ({}): {e}",
            redact(&maintenance_url)
        )
    })?;
    if drop {
        client
            .batch_execute(&format!("DROP DATABASE IF EXISTS {quoted}"))
            .map_err(|e| format!("drop database {database:?}: {e}"))?;
        return Ok(format!("dropped postgres database {database:?}"));
    }
    // Postgres has no IF NOT EXISTS for CREATE DATABASE; 42P04 means it is
    // already there, which is the outcome the caller asked for.
    match client.batch_execute(&format!("CREATE DATABASE {quoted}")) {
        Ok(()) => Ok(format!("created postgres database {database:?}")),
        Err(e) if e.code().map(|c| c.code()) == Some("42P04") => {
            Ok(format!("postgres database {database:?} already exists"))
        }
        Err(e) => Err(format!("create database {database:?}: {e}")),
    }
}

/// Split a connection URL into (url pointing at `postgres`, database name).
fn split_database(url: &str) -> Result<(String, String), String> {
    let (head, tail) = url
        .rsplit_once('/')
        .ok_or_else(|| format!("could not read a database name from {}", redact(url)))?;
    // Strip any query string: `…/app?sslmode=require`.
    let (database, query) = match tail.split_once('?') {
        Some((db, q)) => (db, Some(q)),
        None => (tail, None),
    };
    if database.is_empty() {
        return Err(format!("connection URL {} names no database", redact(url)));
    }
    let mut maintenance = format!("{head}/postgres");
    if let Some(query) = query {
        maintenance.push('?');
        maintenance.push_str(query);
    }
    Ok((maintenance, database.to_string()))
}

/// Hide the password before a URL reaches a log or an error message.
fn redact(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(scheme_end), Some(at)) if at > scheme_end => {
            format!("{}://***{}", &url[..scheme_end], &url[at..])
        }
        _ => url.to_string(),
    }
}

/// Add `delta` to a numeric JSON field **in one statement**, returning the new
/// value.
///
/// The read-modify-write this replaces lost concurrent bumps: two requests both
/// read 5, both write 6. One `UPDATE` leaves the arithmetic to the database, so
/// the row's own lock serializes the increments.
pub fn increment_field(
    table: &str,
    key: &str,
    field: &str,
    delta: i64,
) -> Result<Option<serde_json::Number>, String> {
    super::ensured::read_with_table(
        table,
        has_active_tx(),
        table_exists,
        || None,
        || {
            // Validated as an identifier before it reaches a JSON path literal.
            Dialect::Postgres.quote_ident(field)?;
            let table_q = Dialect::Postgres.quote_ident(table)?;
            let sql = format!(
                "UPDATE {table_q} SET doc = jsonb_set(doc, '{{{field}}}', \
                     to_jsonb(COALESCE((doc->>'{field}')::numeric, 0) + $1::bigint)) \
                 WHERE _key = $2 RETURNING (doc->>'{field}')"
            );
            let _trace = super::trace::start_plain(&sql);
            with_conn(|client| {
                let rows = client
                    .query(&sql, &[&delta, &key])
                    .map_err(|e| pg_error("postgres increment", &e))?;
                Ok(rows
                    .first()
                    .and_then(|r| r.get::<_, Option<String>>(0))
                    .and_then(|text| super::parse_counter(&text)))
            })
        },
    )
}

/// `record.push_to` / `add_to_set` / `pull_from`: the stored list, or `None`
/// when no row has `key` with a list (or nothing) in `field`.
pub fn list_field(
    table: &str,
    key: &str,
    field: &str,
    op: super::sql_compile::ListOp,
    value: &serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    super::ensured::read_with_table(
        table,
        has_active_tx(),
        table_exists,
        || None,
        || {
            Dialect::Postgres.quote_ident(field)?;
            let table_q = Dialect::Postgres.quote_ident(table)?;
            let sql = Dialect::Postgres.list_op_sql(&table_q, field, op);
            let _trace = super::trace::start_plain(&sql);
            let value = value.to_string();
            let text = with_conn(|client| {
                let rows = client
                    .query(&sql, &[&value, &key])
                    .map_err(|e| pg_error("postgres list update", &e))?;
                Ok(rows.first().and_then(|r| r.get::<_, Option<String>>(0)))
            })?;
            parse_list(text)
        },
    )
}

fn parse_list(text: Option<String>) -> Result<Option<serde_json::Value>, String> {
    text.map(|t| serde_json::from_str(&t).map_err(|e| format!("list read back: {e}")))
        .transpose()
}

/// Index names on `table`.
pub fn list_index_names(table: &str) -> Result<Vec<String>, String> {
    with_conn(|client| {
        let rows = client
            .query(
                "SELECT indexname FROM pg_indexes WHERE schemaname = ANY (current_schemas(false)) \
                 AND tablename = $1",
                &[&table],
            )
            .map_err(|e| pg_error("postgres list indexes", &e))?;
        Ok(rows.iter().map(|r| r.get::<_, String>(0)).collect())
    })
}

/// Create a JSON-field index on a document table if it is absent.
pub fn ensure_doc_index(
    table: &str,
    fields: &[String],
    name: &str,
    unique: bool,
) -> Result<bool, String> {
    if list_index_names(table)?.iter().any(|n| n == name) {
        return Ok(false);
    }
    for sql in super::ddl::doc_index_sql(Dialect::Postgres, table, fields, name, unique)? {
        execute_ddl(&sql)?;
    }
    Ok(true)
}

pub fn dump_schema() -> Result<String, String> {
    let versions = migration_history()?;
    let tables: Vec<String> = with_conn(|client| {
        let rows = client
            .query(
                "SELECT tablename FROM pg_tables \
                 WHERE schemaname = current_schema() AND tablename NOT LIKE 'pg_%'",
                &[],
            )
            .map_err(|e| pg_error("postgres dump tables", &e))?;
        Ok(rows.into_iter().map(|r| r.get::<_, String>(0)).collect())
    })?;
    let mut stmts = Vec::new();
    for table in &tables {
        // The generic dump drops defaults and primary keys. Let load_schema
        // recreate the ledger with the canonical definition.
        if table == "_migrations" {
            continue;
        }
        let raw = introspect_table(table)?;
        let mut cols = Vec::new();
        for (name, ty, _, nullable, _) in &raw.columns {
            let q = Dialect::Postgres.quote_ident(name)?;
            let null = if *nullable { "" } else { " NOT NULL" };
            cols.push(format!("{q} {ty}{null}"));
        }
        if !cols.is_empty() {
            let q = Dialect::Postgres.quote_ident(table)?;
            stmts.push(format!(
                "CREATE TABLE IF NOT EXISTS {q} (\n  {}\n)",
                cols.join(",\n  ")
            ));
        }
    }
    let indexes: Vec<String> = with_conn(|client| {
        let rows = client
            .query(
                "SELECT indexdef FROM pg_indexes \
                 WHERE schemaname = current_schema() AND indexname NOT LIKE '%_pkey'",
                &[],
            )
            .map_err(|e| pg_error("postgres dump indexes", &e))?;
        Ok(rows.into_iter().map(|r| r.get::<_, String>(0)).collect())
    })?;
    stmts.extend(indexes);
    Ok(super::schema_dump::format_history(
        "postgres", &versions, &stmts,
    ))
}

pub fn execute_ddl(sql: &str) -> Result<(), String> {
    // Tables may be gone after this: stop skipping their `ensure_table`.
    super::ensured::forget_all();
    with_conn(|client| {
        client
            .batch_execute(sql)
            .map_err(|e| pg_error("postgres ddl", &e))
    })
}

/// A migration can change session state with raw SQL. Retire its
/// connection after commit or rollback, including on an early error.
pub(crate) fn begin_migration() -> Result<(), String> {
    begin_transaction(None)?;
    with_conn(|conn| {
        conn.discard = true;
        Ok(())
    })
}

/// `db.execute`: a dedicated connection, dropped afterwards, so `SET ROLE` /
/// `SET search_path` cannot leak into the pool.
pub fn execute_raw(sql: &str) -> Result<(), String> {
    // Tables may be gone after this: stop skipping their `ensure_table`.
    super::ensured::forget_all();
    let name = active_connection_name();
    if TX.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|tx| tx.name == name && tx.conn.discard)
    }) {
        return execute_ddl(sql);
    }
    let spec = active_spec()?;
    let url = spec
        .url
        .as_deref()
        .ok_or_else(|| format!("connection {:?}: url required for postgres", spec.name))?;
    let mut client = connect_direct(url, |e| pg_error("postgres execute", e))?;
    client
        .batch_execute(sql)
        .map_err(|e| pg_error("postgres execute", &e))
}

// ---------- column-aware model execution ----------

use super::introspect::{ColType, TableSchema};
use super::sql_columns_compile as cols;

/// Read one row into a JSON object keyed by column name, so downstream
/// hydration is identical to the document path.
fn row_to_json(schema: &TableSchema, columns: &[String], row: &postgres::Row) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    let mut idx = 0usize;
    // Walk the columns the SELECT actually returned, in that order — the schema's
    // own order would misalign a projected row.
    for name in columns {
        let Some(col) = schema.column(name) else {
            continue;
        };
        let value = match col.ty {
            // Numbers arrive as text (see ColType::reads_as_text) so the
            // driver never has to match an exact SQL width.
            ColType::Int => row
                .get::<_, Option<String>>(idx)
                .and_then(|s| s.trim().parse::<i64>().ok())
                .map(|n| serde_json::json!(n))
                .unwrap_or(serde_json::Value::Null),
            ColType::Float => row
                .get::<_, Option<String>>(idx)
                .and_then(|s| s.trim().parse::<f64>().ok())
                .map(|f| serde_json::json!(f))
                .unwrap_or(serde_json::Value::Null),
            ColType::Bool => row
                .get::<_, Option<bool>>(idx)
                .map(|b| serde_json::json!(b))
                .unwrap_or(serde_json::Value::Null),
            ColType::Json => row
                .get::<_, Option<serde_json::Value>>(idx)
                .unwrap_or(serde_json::Value::Null),
            // Text-carried types (timestamps, uuid, exact numerics) plus plain text.
            _ => row
                .get::<_, Option<String>>(idx)
                .map(|s| serde_json::json!(normalize_text(col.ty, &s)))
                .unwrap_or(serde_json::Value::Null),
        };
        out.insert(col.name.clone(), value);
        idx += 1;
    }
    // Mirror the key under `_key` when the table has no such column, so the
    // instance plumbing (dirty tracking, delete) keeps working unchanged.
    if !schema.has_column("_key") {
        if let Some(pk) = out.get(&schema.pk) {
            let key = match pk {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            out.insert("_key".to_string(), serde_json::json!(key));
        }
    }
    serde_json::Value::Object(out)
}

/// Postgres renders `timestamptz` as `2026-08-11 10:00:00+00`; re-emit the
/// RFC 3339 form Soli's DateTime parses.
fn normalize_text(ty: ColType, raw: &str) -> String {
    if ty != ColType::DateTime {
        return raw.to_string();
    }
    let mut out = raw.replacen(' ', "T", 1);
    // "+00" / "-05" -> "+00:00" / "-05:00" so the offset is RFC 3339. Looked
    // for after the `T` only: the date's own dashes are not an offset.
    if let Some(t) = out.find('T') {
        if let Some(rel) = out[t..].rfind(['+', '-']) {
            if out.len() - (t + rel) == 3 {
                out.push_str(":00");
            }
        }
    }
    out
}

fn rows_to_json(
    schema: &TableSchema,
    columns: &[String],
    rows: &[postgres::Row],
) -> Vec<serde_json::Value> {
    rows.iter()
        .map(|r| row_to_json(schema, columns, r))
        .collect()
}

pub fn col_get(
    schema: &std::sync::Arc<TableSchema>,
    pk: &serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    let compiled = cols::compile_get_cols(Dialect::Postgres, schema, pk)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|client| {
        let owned = bind_owned(&compiled.params);
        let refs = bind_refs(&owned);
        let rows = client
            .query(&compiled.sql, &refs)
            .map_err(|e| pg_error("postgres column get", &e))?;
        let columns = cols::selected_columns(schema, &None)?;
        Ok(rows.first().map(|r| row_to_json(schema, &columns, r)))
    })
}

pub fn col_insert(
    schema: &std::sync::Arc<TableSchema>,
    doc: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let compiled = cols::compile_insert_cols(Dialect::Postgres, schema, doc)?;
    // The insert's RETURNING list is the full row, so read it that way.
    let columns = cols::selected_columns(schema, &None)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|client| {
        let owned = bind_owned(&compiled.params);
        let refs = bind_refs(&owned);
        let row = client
            .query_one(&compiled.sql, &refs)
            .map_err(|e| pg_error("postgres column insert", &e))?;
        Ok(row_to_json(schema, &columns, &row))
    })
}

pub fn col_update(
    schema: &std::sync::Arc<TableSchema>,
    pk: &serde_json::Value,
    patch: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let compiled = cols::compile_update_cols(Dialect::Postgres, schema, pk, patch)?;
    let columns = cols::selected_columns(schema, &None)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|client| {
        let owned = bind_owned(&compiled.params);
        let refs = bind_refs(&owned);
        let rows = client
            .query(&compiled.sql, &refs)
            .map_err(|e| pg_error("postgres column update", &e))?;
        match rows.first() {
            Some(row) => Ok(row_to_json(schema, &columns, row)),
            None => Err(format!(
                "no row in {:?} with {} = {}",
                schema.table, schema.pk, pk
            )),
        }
    })
}

pub fn col_delete(
    schema: &std::sync::Arc<TableSchema>,
    pk: &serde_json::Value,
) -> Result<bool, String> {
    let compiled = cols::compile_delete_cols(Dialect::Postgres, schema, pk)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|client| {
        let owned = bind_owned(&compiled.params);
        let refs = bind_refs(&owned);
        client
            .execute(&compiled.sql, &refs)
            .map(|n| n > 0)
            .map_err(|e| pg_error("postgres column delete", &e))
    })
}

/// Add `delta` to a numeric **column** of one row, atomically.
///
/// Column mode owns no schema, so the column must already be numeric; a
/// non-numeric one is refused by name rather than by a driver error.
pub fn col_increment(
    schema: &std::sync::Arc<TableSchema>,
    pk: &serde_json::Value,
    column: &str,
    delta: i64,
) -> Result<Option<serde_json::Number>, String> {
    let (sql, params) = cols::compile_increment_col(Dialect::Postgres, schema, pk, column, delta)?;
    with_conn(|client| {
        let owned = bind_owned(&params);
        let refs = bind_refs(&owned);
        let rows = client
            .query(&sql, &refs)
            .map_err(|e| pg_error("postgres column increment", &e))?;
        Ok(rows
            .first()
            .and_then(|r| r.get::<_, Option<String>>(0))
            .and_then(|text| super::parse_counter(&text)))
    })
}

/// Grouped aggregation over real columns. Values come back as text and are
/// parsed in Rust, as elsewhere on the column path.
pub fn col_group_by(
    q: &cols::ColumnQuery,
    group_fields: &[String],
    aggs: &[GroupAgg],
) -> Result<Vec<serde_json::Value>, String> {
    let compiled = cols::compile_group_by_cols(Dialect::Postgres, q, group_fields, aggs)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    let names = super::columns::group_result_names(group_fields, aggs);
    let numeric = super::columns::group_key_numeric_flags(&q.schema, group_fields);
    with_conn(|client| {
        let owned = bind_owned(&compiled.params);
        let refs = bind_refs(&owned);
        let rows = client
            .query(&compiled.sql, &refs)
            .map_err(|e| pg_error("postgres column group_by", &e))?;
        Ok(rows
            .iter()
            .map(|row| {
                let texts: Vec<Option<String>> = (0..names.len()).map(|i| row.get(i)).collect();
                super::columns::group_row_to_json(&names, &texts, group_fields.len(), &numeric)
            })
            .collect())
    })
}

pub fn col_delete_all(q: &cols::ColumnQuery) -> Result<u64, String> {
    let compiled = cols::compile_delete_all_cols(Dialect::Postgres, q)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|client| {
        let owned = bind_owned(&compiled.params);
        let refs = bind_refs(&owned);
        client
            .execute(&compiled.sql, &refs)
            .map_err(|e| pg_error("postgres column delete_all", &e))
    })
}

pub fn col_update_all(q: &cols::ColumnQuery, patch: &serde_json::Value) -> Result<u64, String> {
    let compiled = cols::compile_update_all_cols(Dialect::Postgres, q, patch)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|client| {
        let owned = bind_owned(&compiled.params);
        let refs = bind_refs(&owned);
        client
            .execute(&compiled.sql, &refs)
            .map_err(|e| pg_error("postgres column update_all", &e))
    })
}

/// Run a caller-supplied `SELECT` and return its rows as JSON.
///
/// A single `doc` column comes back as the document itself, so
/// `Model.find_by_sql` hydrates instances the same way the compiled path does;
/// any other shape becomes a hash keyed by column name.
pub fn query_raw(sql: &str, params: &[SqlBind]) -> Result<Vec<serde_json::Value>, String> {
    let _trace = super::trace::start(sql, params);
    with_conn(|client| {
        let owned = bind_owned(params);
        let refs = bind_refs(&owned);
        let rows = client
            .query(sql, &refs)
            .map_err(|e| pg_error("postgres raw query", &e))?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let columns = row.columns();
            if columns.len() == 1 && columns[0].name() == "doc" {
                out.push(row.get::<_, serde_json::Value>(0));
                continue;
            }
            let mut map = serde_json::Map::new();
            for (index, column) in columns.iter().enumerate() {
                let cell = match crate::postgres_cell::read(row, index)
                    .map_err(|e| format!("postgres raw query: {e}"))?
                {
                    // As on the other adapters: text that reads as a number
                    // becomes one.
                    serde_json::Value::String(text)
                        if crate::postgres_cell::is_text(column.type_()) =>
                    {
                        super::raw_cell(Some(text))
                    }
                    cell => cell,
                };
                map.insert(column.name().to_string(), cell);
            }
            out.push(serde_json::Value::Object(map));
        }
        Ok(out)
    })
}

pub fn col_select(q: &cols::ColumnQuery) -> Result<Vec<serde_json::Value>, String> {
    let compiled = cols::compile_select_cols(Dialect::Postgres, q)?;
    let columns = cols::selected_columns(&q.schema, &q.select_fields)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|client| {
        let owned = bind_owned(&compiled.params);
        let refs = bind_refs(&owned);
        let rows = client
            .query(&compiled.sql, &refs)
            .map_err(|e| pg_error("postgres column select", &e))?;
        Ok(rows_to_json(&q.schema, &columns, &rows))
    })
}

pub fn col_count(q: &cols::ColumnQuery) -> Result<i64, String> {
    let compiled = cols::compile_count_cols(Dialect::Postgres, q)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|client| {
        let owned = bind_owned(&compiled.params);
        let refs = bind_refs(&owned);
        let row = client
            .query_one(&compiled.sql, &refs)
            .map_err(|e| pg_error("postgres column count", &e))?;
        Ok(row.get(0))
    })
}

pub fn col_exists(q: &cols::ColumnQuery) -> Result<bool, String> {
    let compiled = cols::compile_exists_cols(Dialect::Postgres, q)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|client| {
        let owned = bind_owned(&compiled.params);
        let refs = bind_refs(&owned);
        let rows = client
            .query(&compiled.sql, &refs)
            .map_err(|e| pg_error("postgres column exists", &e))?;
        Ok(!rows.is_empty())
    })
}

pub fn col_aggregate(
    q: &cols::ColumnQuery,
    func: SqlAgg,
    field: &str,
) -> Result<serde_json::Value, String> {
    let compiled = cols::compile_aggregate_cols(Dialect::Postgres, q, func, field)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|client| {
        let owned = bind_owned(&compiled.params);
        let refs = bind_refs(&owned);
        let row = client
            .query_one(&compiled.sql, &refs)
            .map_err(|e| pg_error("postgres column aggregate", &e))?;
        if func == SqlAgg::Count {
            let n: i64 = row.get(0);
            return Ok(serde_json::json!(n));
        }
        let raw: Option<String> = row.get(0);
        Ok(super::columns::parse_agg_text(raw))
    })
}

// ---------- column-aware model introspection ----------

/// Read the shape of an existing table for column mode: columns in declaration
/// order (with type, nullability, and whether the database generates the value)
/// plus the primary-key columns in key order.
pub fn introspect_table(table: &str) -> Result<super::introspect::RawColumns, String> {
    with_conn(|client| {
        let column_rows = client
            .query(
                "SELECT column_name, udt_name, is_nullable, \
                        (column_default LIKE 'nextval(%' OR is_identity = 'YES') AS is_auto \
                 FROM information_schema.columns \
                 WHERE table_schema = current_schema() AND table_name = $1 \
                 ORDER BY ordinal_position",
                &[&table],
            )
            .map_err(|e| pg_error("postgres introspect columns", &e))?;

        let mut columns = Vec::with_capacity(column_rows.len());
        for row in &column_rows {
            let name: String = row.get(0);
            let udt: String = row.get(1);
            let nullable: String = row.get(2);
            let is_auto: Option<bool> = row.get(3);
            columns.push((
                name,
                udt,
                String::new(),
                nullable.eq_ignore_ascii_case("YES"),
                is_auto.unwrap_or(false),
            ));
        }

        let pk_rows = client
            .query(
                "SELECT kcu.column_name \
                 FROM information_schema.table_constraints tc \
                 JOIN information_schema.key_column_usage kcu \
                   ON kcu.constraint_name = tc.constraint_name \
                  AND kcu.table_schema = tc.table_schema \
                 WHERE tc.table_schema = current_schema() AND tc.table_name = $1 \
                   AND tc.constraint_type = 'PRIMARY KEY' \
                 ORDER BY kcu.ordinal_position",
                &[&table],
            )
            .map_err(|e| pg_error("postgres introspect primary key", &e))?;
        let pk = pk_rows.iter().map(|r| r.get::<_, String>(0)).collect();

        Ok(super::introspect::RawColumns { columns, pk })
    })
}

// ---------- Soli job engine ----------

/// Atomically claim up to `batch` due jobs from `_jobs` for the Soli job
/// engine. `FOR UPDATE SKIP LOCKED` keeps concurrent pollers (multi-process
/// deploys) from double-claiming; the lease-reclaim clause recovers jobs
/// whose worker died holding a lease. Timestamps are fixed-width ISO-8601
/// strings, so text comparison is chronological.
pub fn claim_jobs(
    now_iso: &str,
    worker_id: &str,
    locked_until_iso: &str,
    batch: usize,
) -> Result<Vec<serde_json::Value>, String> {
    super::ensured::read_with_table("_jobs", has_active_tx(), table_exists, Vec::new, || {
        let sql = "UPDATE _jobs SET doc = doc || jsonb_build_object(\
                           'state', 'running', 'locked_by', $1::text, 'locked_until', $2::text, \
                           'attempts', COALESCE((doc->>'attempts')::bigint, 0) + 1) \
                       WHERE _key IN (\
                           SELECT _key FROM _jobs \
                           WHERE ((doc->>'state') IN ('pending','scheduled','failed') \
                                  AND (doc->>'run_at') <= $3) \
                              OR ((doc->>'state') = 'running' AND (doc->>'locked_until') < $3) \
                           ORDER BY COALESCE((doc->>'priority')::bigint, 0) DESC, (doc->>'run_at') ASC \
                           LIMIT $4 FOR UPDATE SKIP LOCKED) \
                       RETURNING doc";
        let _trace = super::trace::start_plain(sql);
        with_conn(|client| {
            let rows = client
                .query(
                    sql,
                    &[&worker_id, &locked_until_iso, &now_iso, &(batch as i64)],
                )
                .map_err(|e| pg_error("postgres claim_jobs", &e))?;
            Ok(rows.iter().map(|r| r.get(0)).collect())
        })
    })
}

/// Compare-and-swap a cron slot: merge `patch` into the `_cron_jobs` row only
/// when its stored `next_run_at` still equals `expected_next_run_at`. Returns
/// true when this process won the slot (exactly one winner across processes).
pub fn claim_cron_slot(
    key: &str,
    expected_next_run_at: &str,
    patch: serde_json::Value,
) -> Result<bool, String> {
    super::ensured::read_with_table(
        "_cron_jobs",
        has_active_tx(),
        table_exists,
        || false,
        || {
            with_conn(|client| {
                let n = client
                    .execute(
                        "UPDATE _cron_jobs SET doc = doc || $1 \
                         WHERE _key = $2 AND (doc->>'next_run_at') = $3 \
                         AND (doc->>'enabled') IS DISTINCT FROM 'false'",
                        &[&patch, &key, &expected_next_run_at],
                    )
                    .map_err(|e| pg_error("postgres claim_cron_slot", &e))?;
                Ok(n == 1)
            })
        },
    )
}

/// Merge `patch` into the `_jobs` row `key` only while its `field` is one of
/// `allowed`; true when the row was written. One statement, so a claim or
/// another writer cannot slip between the check and the write.
pub fn update_job_if(
    key: &str,
    field: &str,
    allowed: &[&str],
    patch: serde_json::Value,
) -> Result<bool, String> {
    let field = job_field(field)?;
    let allowed: Vec<String> = allowed.iter().map(|s| s.to_string()).collect();
    super::ensured::read_with_table(
        "_jobs",
        has_active_tx(),
        table_exists,
        || false,
        || {
            with_conn(|client| {
                let sql = format!(
                    "UPDATE _jobs SET doc = doc || $1 \
                     WHERE _key = $2 AND (doc->>'{field}') = ANY($3)"
                );
                let n = client
                    .execute(sql.as_str(), &[&patch, &key, &allowed])
                    .map_err(|e| pg_error("postgres update_job_if", &e))?;
                Ok(n == 1)
            })
        },
    )
}

/// `field` names a top-level key of a job row: letters and underscores only,
/// since it is written into the statement.
fn job_field(field: &str) -> Result<&str, String> {
    if !field.is_empty() && field.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
        Ok(field)
    } else {
        Err(format!("update_job_if: bad field name {field:?}"))
    }
}

// ---------- helpers ----------

fn table_exists(table: &str) -> Result<bool, String> {
    with_conn(|client| {
        // `current_schema()`, not a hardcoded `'public'`: every other schema
        // query in this file resolves the schema through the connection's
        // `search_path`, and disagreeing here made an app on a non-public schema
        // see every table as missing — reads returned empty and `claim_jobs`
        // never claimed, both silently.
        let row = client
            .query_one(
                "SELECT EXISTS (
                    SELECT 1 FROM information_schema.tables
                    WHERE table_schema = current_schema() AND table_name = $1
                )",
                &[&table],
            )
            .map_err(|e| pg_error("postgres table_exists", &e))?;
        Ok(row.get(0))
    })
}

fn resolve_key(key: Option<&str>, document: &mut serde_json::Value) -> Result<String, String> {
    if let Some(k) = key {
        return Ok(k.to_string());
    }
    if let Some(k) = document.get("_key").and_then(|v| v.as_str()) {
        return Ok(k.to_string());
    }
    // Not from an `id` field of the document. A document is what the caller
    // was given — often request data — and inserts are upserts: a client
    // sending `{"id": "<someone's key>"}` to a `Model.create(params)` replaced
    // that row, owner field and all. A key is chosen through `key` (the
    // options hash of `create`) or a `_key` the framework set itself.
    Ok(uuid::Uuid::new_v4().to_string())
}

/// Owned bind values so we can build `&dyn ToSql` slices.
#[derive(Debug)]
enum OwnedParam {
    I64(i64),
    F64(f64),
    Bool(bool),
    Text(String),
    Json(serde_json::Value),
}

impl OwnedParam {
    /// The whole number this value is, for an integer placeholder.
    fn as_int(&self) -> Option<i64> {
        let whole = |f: f64| (f.fract() == 0.0 && f.abs() < 9.0e15).then_some(f as i64);
        match self {
            OwnedParam::I64(n) => Some(*n),
            OwnedParam::F64(f) => whole(*f),
            OwnedParam::Bool(_) => None,
            OwnedParam::Text(s) => s.trim().parse().ok(),
            OwnedParam::Json(j) => j.as_i64().or_else(|| j.as_f64().and_then(whole)),
        }
    }

    /// The number this value is, for a floating-point placeholder.
    fn as_float(&self) -> Option<f64> {
        match self {
            OwnedParam::I64(n) => Some(*n as f64),
            OwnedParam::F64(f) => Some(*f),
            OwnedParam::Bool(_) => None,
            OwnedParam::Text(s) => s.trim().parse().ok(),
            OwnedParam::Json(j) => j.as_f64(),
        }
    }

    /// The error for a value the placeholder's type cannot hold.
    fn refused(&self, ty: &Type) -> String {
        let value = match self {
            OwnedParam::I64(n) => n.to_string(),
            OwnedParam::F64(f) => f.to_string(),
            OwnedParam::Bool(b) => b.to_string(),
            OwnedParam::Text(s) => format!("{s:?}"),
            OwnedParam::Json(j) => j.to_string(),
        };
        format!("{value} is not a {ty} value")
    }
}

/// Write a plain decimal (`-12`, `3.50`) in the wire format of `numeric`:
/// base-10000 digits, the weight of the first, sign and display scale. `None`
/// when `text` is not a plain decimal.
fn write_numeric(text: &str, out: &mut bytes::BytesMut) -> Option<()> {
    use bytes::BufMut;
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    if !whole
        .bytes()
        .chain(fraction.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let scale = i16::try_from(fraction.len()).ok()?;
    // Pad both sides to groups of four decimal digits around the point.
    let mut digits = "0".repeat((4 - whole.len() % 4) % 4);
    digits.push_str(whole);
    let mut weight = (digits.len() / 4) as i64 - 1;
    digits.push_str(fraction);
    digits.push_str(&"0".repeat((4 - fraction.len() % 4) % 4));
    let mut groups: Vec<i16> = Vec::with_capacity(digits.len() / 4);
    for group in digits.as_bytes().chunks(4) {
        groups.push(
            group
                .iter()
                .fold(0i16, |n, b| n * 10 + i16::from(*b - b'0')),
        );
    }
    while groups.last() == Some(&0) {
        groups.pop();
    }
    let leading = groups.iter().take_while(|g| **g == 0).count();
    groups.drain(..leading);
    weight -= leading as i64;
    if groups.is_empty() {
        weight = 0;
    }
    let negative = negative && !groups.is_empty();
    out.put_i16(i16::try_from(groups.len()).ok()?);
    out.put_i16(i16::try_from(weight).ok()?);
    out.put_u16(if negative { 0x4000 } else { 0x0000 });
    out.put_i16(scale);
    for group in groups {
        out.put_i16(group);
    }
    Some(())
}

impl ToSql for OwnedParam {
    fn to_sql(
        &self,
        ty: &Type,
        out: &mut bytes::BytesMut,
    ) -> Result<postgres::types::IsNull, Box<dyn std::error::Error + Sync + Send>> {
        // The server chooses `ty` from the SQL around the placeholder, and reads
        // the bytes as that type: a value is written as what is asked for, or
        // refused. An `i64` written as eight bytes into a `float8` placeholder
        // was read as 7.4e-323, and `{ "price": { "gte": 15 } }` matched every row.
        match *ty {
            Type::JSON | Type::JSONB => match self {
                OwnedParam::I64(n) => serde_json::json!(n).to_sql(ty, out),
                OwnedParam::F64(f) => serde_json::json!(f).to_sql(ty, out),
                OwnedParam::Bool(b) => serde_json::json!(b).to_sql(ty, out),
                OwnedParam::Text(s) => s.to_sql(ty, out),
                OwnedParam::Json(j) => j.to_sql(ty, out),
            },
            Type::INT2 | Type::INT4 | Type::INT8 => {
                let n = self.as_int().ok_or_else(|| self.refused(ty))?;
                match *ty {
                    Type::INT2 => i16::try_from(n)?.to_sql(ty, out),
                    Type::INT4 => i32::try_from(n)?.to_sql(ty, out),
                    _ => n.to_sql(ty, out),
                }
            }
            Type::FLOAT4 | Type::FLOAT8 => {
                let f = self.as_float().ok_or_else(|| self.refused(ty))?;
                match *ty {
                    Type::FLOAT4 => (f as f32).to_sql(ty, out),
                    _ => f.to_sql(ty, out),
                }
            }
            Type::NUMERIC => {
                let text = match self {
                    OwnedParam::I64(n) => n.to_string(),
                    OwnedParam::F64(f) if f.is_finite() => f.to_string(),
                    OwnedParam::Text(s) => s.trim().to_string(),
                    OwnedParam::Json(serde_json::Value::Number(n)) => n.to_string(),
                    _ => return Err(self.refused(ty).into()),
                };
                write_numeric(&text, out).ok_or_else(|| self.refused(ty))?;
                Ok(postgres::types::IsNull::No)
            }
            Type::BOOL => match self {
                OwnedParam::Bool(b) => b.to_sql(ty, out),
                OwnedParam::Json(serde_json::Value::Bool(b)) => b.to_sql(ty, out),
                _ => Err(self.refused(ty).into()),
            },
            _ => match self {
                OwnedParam::I64(n) => n.to_string().to_sql(ty, out),
                OwnedParam::F64(f) => f.to_string().to_sql(ty, out),
                OwnedParam::Bool(b) => b.to_string().to_sql(ty, out),
                OwnedParam::Text(s) => s.to_sql(ty, out),
                OwnedParam::Json(j) => j.to_string().to_sql(ty, out),
            },
        }
    }

    fn accepts(ty: &Type) -> bool {
        matches!(
            *ty,
            Type::BOOL
                | Type::INT2
                | Type::INT4
                | Type::INT8
                | Type::FLOAT4
                | Type::FLOAT8
                | Type::NUMERIC
                | Type::TEXT
                | Type::VARCHAR
                | Type::BPCHAR
                | Type::JSON
                | Type::JSONB
                | Type::UNKNOWN
        ) || <serde_json::Value as ToSql>::accepts(ty)
    }

    postgres::types::to_sql_checked!();
}

fn bind_owned(params: &[SqlBind]) -> Vec<OwnedParam> {
    params
        .iter()
        .map(|v| match v {
            // JSON null binds as 'null'::jsonb, NOT SQL NULL — `(doc->'f') = NULL`
            // is never true, which would make {f: null} filters match nothing.
            SqlBind::Json(j) => OwnedParam::Json(j.clone()),
            SqlBind::I64(n) => OwnedParam::I64(*n),
            SqlBind::F64(f) => OwnedParam::F64(*f),
            SqlBind::Bool(b) => OwnedParam::Bool(*b),
            SqlBind::Text(s) => OwnedParam::Text(s.clone()),
        })
        .collect()
}

fn bind_refs(owned: &[OwnedParam]) -> Vec<&(dyn ToSql + Sync)> {
    owned.iter().map(|p| p as &(dyn ToSql + Sync)).collect()
}

#[cfg(test)]
mod normalize_tests {
    use super::*;

    #[test]
    fn a_timestamp_offset_is_padded_to_rfc_3339_either_side_of_utc() {
        // A server not on UTC sends `-05`; only `+00` used to be padded.
        let t = |raw| normalize_text(ColType::DateTime, raw);
        assert_eq!(t("2026-10-07 06:00:00-04"), "2026-10-07T06:00:00-04:00");
        assert_eq!(t("2026-10-07 10:00:00.5+00"), "2026-10-07T10:00:00.5+00:00");
        assert_eq!(t("2026-10-07 15:30:00+05:30"), "2026-10-07T15:30:00+05:30");
        // A plain timestamp: the date's dashes are not an offset.
        assert_eq!(t("2026-10-07 10:00:00"), "2026-10-07T10:00:00");
    }
}

#[cfg(test)]
mod integration_tests {
    use super::super::sql_compile::SoftDeleteMode;
    use super::*;
    use std::collections::BTreeMap;

    fn with_pg(f: impl FnOnce()) {
        with_pg_conns(&["primary"], f)
    }

    /// Like [`with_pg`], but registers every name in `names` as a postgres
    /// connection on the same URL (first name is the default). Lets tests
    /// exercise multi-connection routing against a single server.
    fn with_pg_conns(names: &[&str], f: impl FnOnce()) {
        // Cross-module lock: the registry override is process-global, so all
        // override-installing test modules must serialize on the same mutex.
        let _g = crate::registry::registry_test_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let url = crate::platform::env::var("PG_DATABASE_URL")
            .or_else(|_| crate::platform::env::var("DATABASE_URL"))
            .ok()
            .filter(|u| u.starts_with("postgres"))
            .unwrap_or_else(|| "postgres://soli@localhost:5432/soli_test".into());
        // Probe through the same path the pool uses, so a TLS misconfiguration
        // shows up here rather than as a mystery failure inside a test body.
        if let Err(e) = connect_direct(&url, |e| e.to_string()) {
            crate::skip_unless_required(&format!("postgres not reachable at {url}: {e}"));
            return;
        }
        use crate::registry::{
            clear_registry_override, set_registry_for_tests, ConnectionRegistry, ConnectionSpec,
        };
        use crate::Adapter;
        use std::collections::HashMap;
        let mut connections = HashMap::new();
        for name in names {
            connections.insert(
                (*name).to_string(),
                ConnectionSpec {
                    name: (*name).to_string(),
                    adapter: Adapter::Postgres,
                    url: Some(url.clone()),
                    solidb_host: None,
                    solidb_database: None,
                    solidb_username: None,
                    solidb_password: None,
                    solidb_api_key: None,
                    pool_size: Some(5),
                    replicas: Vec::new(),
                    replica_delay: None,
                },
            );
        }
        set_registry_for_tests(ConnectionRegistry {
            default: names[0].to_string(),
            connections,
            from_file: false,
        });
        // Clear on unwind too — a panicking test must not leak its override
        // into whichever test takes the (poison-recovered) lock next.
        struct ClearOnDrop;
        impl Drop for ClearOnDrop {
            fn drop(&mut self) {
                clear_registry_override();
            }
        }
        let _clear = ClearOnDrop;
        f();
    }

    /// The Postgres twin of the SQLite concurrency test: one statement per bump,
    /// so parallel increments cannot overwrite each other.
    #[test]
    fn concurrent_increments_do_not_lose_counts_when_pg_available() {
        const THREADS: i64 = 8;
        const PER_THREAD: i64 = 25;

        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            let table = "soli_pg_increment_test";
            let _ = drop_table(table);
            if let Err(e) = ensure_table(table) {
                crate::skip_unless_required(&format!("postgres ensure_table: {e}"));
                return;
            }
            insert(table, Some("hits"), serde_json::json!({ "views": 0 })).expect("seed");

            std::thread::scope(|scope| {
                for _ in 0..THREADS {
                    scope.spawn(|| {
                        for _ in 0..PER_THREAD {
                            increment_field(table, "hits", "views", 1).expect("increment");
                        }
                    });
                }
            });

            let doc = get(table, "hits").unwrap().expect("row");
            assert_eq!(doc["views"].as_i64().unwrap(), THREADS * PER_THREAD);

            // A missing field starts at 0; a decrement is a negative delta.
            assert_eq!(
                increment_field(table, "hits", "other", 2).unwrap(),
                Some(2.into())
            );
            assert_eq!(
                increment_field(table, "hits", "other", -5).unwrap(),
                Some((-3).into())
            );
            assert_eq!(increment_field(table, "nope", "views", 1).unwrap(), None);
            let _ = drop_table(table);
        });
    }

    /// Postgres reports the richest information of the three: SQLSTATE, DETAIL,
    /// and the constraint name. Its driver's own `Display` is just "db error",
    /// so this also pins the readable message.
    #[test]
    fn constraint_violations_are_classified_when_pg_available() {
        use crate::error::{Constraint, ConstraintKind};

        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            let table = "soli_pg_constraint_test";
            let _ = execute_ddl(&format!("DROP TABLE IF EXISTS {table}"));
            if let Err(e) = execute_ddl(&format!(
                "CREATE TABLE {table} (id BIGSERIAL PRIMARY KEY, code TEXT UNIQUE, \
                 ref BIGINT REFERENCES {table}(id), needed TEXT NOT NULL)"
            )) {
                panic!("create {table}: {e}");
            }
            let raw = introspect_table(table).expect("introspect");
            let schema = std::sync::Arc::new(
                super::super::introspect::build_schema("primary", table, raw, |t, _| {
                    super::super::introspect::pg_coltype(t)
                })
                .expect("schema"),
            );
            col_insert(&schema, &serde_json::json!({ "code": "x", "needed": "y" }))
                .expect("insert");

            let err = col_insert(&schema, &serde_json::json!({ "code": "x", "needed": "y" }))
                .expect_err("duplicate");
            // The message is readable now — not the driver's literal "db error".
            assert!(err.contains("duplicate key value"), "{err}");
            let violation = Constraint::parse(&err).expect("classified");
            assert_eq!(violation.kind, ConstraintKind::Unique);
            assert_eq!(violation.field().as_deref(), Some("code"));

            let err = col_insert(
                &schema,
                &serde_json::json!({ "code": "z", "ref": 999_999, "needed": "y" }),
            )
            .expect_err("dangling fk");
            let violation = Constraint::parse(&err).expect("classified");
            assert_eq!(violation.kind, ConstraintKind::ForeignKey);
            assert_eq!(violation.field().as_deref(), Some("ref"));

            let err = col_insert(&schema, &serde_json::json!({ "code": "w", "needed": null }))
                .expect_err("null in a NOT NULL column");
            let violation = Constraint::parse(&err).expect("classified");
            assert_eq!(violation.kind, ConstraintKind::NotNull);
            assert_eq!(violation.field().as_deref(), Some("needed"));

            let _ = execute_ddl(&format!("DROP TABLE IF EXISTS {table}"));
        });
    }

    #[test]
    fn crud_roundtrip_when_pg_available() {
        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool init failed: {e}"));
                return;
            }
            let table = "soli_pg_crud_test";
            let _ = drop_table(table);
            if let Err(e) = ensure_table(table) {
                crate::skip_unless_required(&format!("postgres ensure_table: {e}"));
                return;
            }
            let doc = serde_json::json!({
                "_key": "k1",
                "name": "Ada",
                "status": "up"
            });
            let inserted = insert(table, Some("k1"), doc).expect("insert");
            assert_eq!(inserted["name"], "Ada");
            let got = get(table, "k1").expect("get").expect("row");
            assert_eq!(got["status"], "up");
            let updated = update(
                table,
                "k1",
                serde_json::json!({ "_key": "k1", "name": "Ada", "status": "late" }),
                false,
            )
            .expect("update");
            assert_eq!(updated["status"], "late");
            let mut eq = BTreeMap::new();
            eq.insert("status".into(), serde_json::json!("late"));
            let q = ListQuery {
                table: table.into(),
                eq_filters: eq,
                hash_filter: None,
                filter_sdbql: Some("doc.status == @status".into()),
                having: None,
                exists_filters: Vec::new(),
                soft_delete: SoftDeleteMode::Default,
                is_soft_delete_model: false,
                order_field: None,
                order_desc: false,
                order_more: Vec::new(),
                limit: Some(10),
                offset: None,
            };
            let rows = select(&q).expect("select");
            assert_eq!(rows.len(), 1);
            assert_eq!(count(&q).unwrap(), 1);
            assert!(exists(&q).unwrap());
            delete(table, "k1").expect("delete");
            assert!(get(table, "k1").unwrap().is_none());
            let _ = drop_table(table);
        });
    }

    /// `where({field: null})` must match documents whose field is JSON null.
    /// Binding SQL NULL would compile to `(doc->'f') = NULL`, which is never
    /// true — the filter would silently return 0 rows.
    #[test]
    fn null_filter_matches_json_null() {
        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            let table = "soli_pg_null_filter_test";
            let _ = drop_table(table);
            if let Err(e) = ensure_table(table) {
                crate::skip_unless_required(&format!("postgres ensure_table: {e}"));
                return;
            }
            insert(
                table,
                Some("t1"),
                serde_json::json!({ "_key": "t1", "assignee_id": null }),
            )
            .expect("insert");
            insert(
                table,
                Some("t2"),
                serde_json::json!({ "_key": "t2", "assignee_id": "u9" }),
            )
            .expect("insert");
            let mut eq = BTreeMap::new();
            eq.insert("assignee_id".into(), serde_json::Value::Null);
            let q = ListQuery {
                table: table.into(),
                eq_filters: eq,
                hash_filter: None,
                filter_sdbql: Some("doc.assignee_id == @assignee_id".into()),
                having: None,
                exists_filters: Vec::new(),
                soft_delete: SoftDeleteMode::Default,
                is_soft_delete_model: false,
                order_field: None,
                order_desc: false,
                order_more: Vec::new(),
                limit: None,
                offset: None,
            };
            let rows = select(&q).expect("select");
            assert_eq!(rows.len(), 1, "null filter must match the JSON-null row");
            assert_eq!(rows[0]["_key"], "t1");
            assert_eq!(count(&q).unwrap(), 1);
            let _ = drop_table(table);
        });
    }

    /// Model.update / soft_delete pass merge=true with a partial payload.
    /// Replacing the whole JSONB would wipe sibling fields — this must merge.
    #[test]
    fn partial_merge_preserves_sibling_fields() {
        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            let table = "soli_pg_merge_test";
            let _ = drop_table(table);
            if let Err(e) = ensure_table(table) {
                crate::skip_unless_required(&format!("postgres ensure_table: {e}"));
                return;
            }
            insert(
                table,
                Some("u1"),
                serde_json::json!({
                    "_key": "u1",
                    "name": "Ada",
                    "status": "up",
                    "age": 36
                }),
            )
            .expect("insert");
            // Partial update — only status (same shape as Model.update(id, {status: …}))
            let patched = update(table, "u1", serde_json::json!({ "status": "late" }), true)
                .expect("merge update");
            assert_eq!(patched["status"], "late", "status should change");
            assert_eq!(patched["name"], "Ada", "name must survive merge");
            assert_eq!(patched["age"], 36, "age must survive merge");
            // soft_delete-shaped patch: only deleted_at
            let soft = update(
                table,
                "u1",
                serde_json::json!({ "deleted_at": "2026-08-10T00:00:00Z" }),
                true,
            )
            .expect("soft delete patch");
            assert_eq!(soft["deleted_at"], "2026-08-10T00:00:00Z");
            assert_eq!(soft["name"], "Ada");
            assert_eq!(soft["status"], "late");
            // restore-shaped: set deleted_at to null via merge.
            //
            // RFC 7396 (what `super::merge` defines and every adapter now
            // produces) treats a null as "absent", so the key is REMOVED rather
            // than stored as JSON null. This used to assert the key survived with
            // a null value, which was Postgres-only behaviour — SQLite and MySQL
            // already removed it, so the same restore left two different
            // documents depending on the adapter.
            //
            // Either representation satisfies the soft-delete scope, since
            // `doc ->> 'deleted_at' IS NULL` is true for an absent key as well as
            // a JSON null. What must hold is that the field no longer reads as a
            // value.
            let restored = update(
                table,
                "u1",
                serde_json::json!({ "deleted_at": serde_json::Value::Null }),
                true,
            )
            .expect("restore");
            assert!(
                restored.get("deleted_at").is_none(),
                "a null patch removes the key: {restored}"
            );
            assert!(
                restored
                    .get("deleted_at")
                    .map(|v| v.is_null())
                    .unwrap_or(true),
                "and it must never read as a value"
            );
            assert_eq!(restored["name"], "Ada");
            let _ = drop_table(table);
        });
    }

    #[test]
    fn sum_aggregate_when_pg_available() {
        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            let table = "soli_pg_agg_test";
            let _ = drop_table(table);
            if let Err(e) = ensure_table(table) {
                crate::skip_unless_required(&format!("postgres ensure_table: {e}"));
                return;
            }
            insert(
                table,
                Some("a"),
                serde_json::json!({"_key": "a", "amount": 10}),
            )
            .unwrap();
            insert(
                table,
                Some("b"),
                serde_json::json!({"_key": "b", "amount": 5}),
            )
            .unwrap();
            let q = ListQuery {
                table: table.into(),
                eq_filters: BTreeMap::new(),
                hash_filter: None,
                filter_sdbql: None,
                having: None,
                exists_filters: Vec::new(),
                soft_delete: SoftDeleteMode::Default,
                is_soft_delete_model: false,
                order_field: None,
                order_desc: false,
                order_more: Vec::new(),
                limit: None,
                offset: None,
            };
            let sum = aggregate(&q, SqlAgg::Sum, "amount").expect("sum");
            assert_eq!(sum.as_f64().unwrap_or(0.0), 15.0);
            let cnt = aggregate(&q, SqlAgg::Count, "").expect("count");
            assert_eq!(cnt.as_i64().unwrap_or(0), 2);
            let _ = drop_table(table);
        });
    }

    /// A numeric document field sorts as a number (10 after 9), strings by the
    /// collation — `ORDER BY doc->>'n'` used to put "10" before "9".
    #[test]
    fn order_sorts_numbers_as_numbers_when_pg_available() {
        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            let table = "soli_pg_order_test";
            let _ = drop_table(table);
            for (key, n, name) in [("a", 9, "pear"), ("b", 10, "Apple"), ("c", 2, "fig")] {
                insert(table, Some(key), serde_json::json!({"n": n, "name": name})).unwrap();
            }
            let order = |field: &str, desc: bool| {
                let q = ListQuery {
                    table: table.into(),
                    eq_filters: BTreeMap::new(),
                    hash_filter: None,
                    filter_sdbql: None,
                    having: None,
                    exists_filters: Vec::new(),
                    soft_delete: SoftDeleteMode::Default,
                    is_soft_delete_model: false,
                    order_field: Some(field.into()),
                    order_desc: desc,
                    order_more: Vec::new(),
                    limit: None,
                    offset: None,
                };
                select(&q)
                    .unwrap()
                    .iter()
                    .map(|d| d["_key"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
                    .join("")
            };
            assert_eq!(order("n", false), "cab");
            assert_eq!(order("n", true), "bac");
            let _ = drop_table(table);
        });
    }

    #[test]
    fn migrations_table_roundtrip_when_pg_available() {
        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            if let Err(e) = ensure_migrations_table() {
                crate::skip_unless_required(&format!("postgres migrations table: {e}"));
                return;
            }
            let _ = remove_migration("20990101000000");
            record_migration("20990101000000", "test_mig").expect("record");
            let applied = list_applied_migrations().expect("list");
            assert!(applied.iter().any(|(v, _)| v == "20990101000000"));
            remove_migration("20990101000000").expect("remove");
        });
    }

    #[test]
    fn raw_migration_sql_uses_the_transaction_session_when_pg_available() {
        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            let result: Result<(), String> = crate::sql::run_migration(|| {
                execute_raw("CREATE TEMP TABLE migration_probe (id INTEGER)")?;
                execute_ddl("INSERT INTO pg_temp.migration_probe VALUES (1)")?;
                Err("roll back probe".into())
            });
            assert_eq!(result, Err("roll back probe".into()));
            assert!(!has_active_tx());
        });
    }

    /// Every cell of a raw query was null unless its column was text.
    #[test]
    fn raw_queries_read_every_type_when_pg_available() {
        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).expect("json");
            for (expression, expected) in [
                ("7::int2", "7"),
                ("-7::int4", "-7"),
                ("9007199254740993::int8", "9007199254740993"),
                ("count(*)", "1"),
                ("0.1::float4", "0.1"),
                ("2.5::float8", "2.5"),
                ("'NaN'::float8", "\"NaN\""),
                ("'-infinity'::float4", "\"-Infinity\""),
                ("19.90::numeric(8, 2)", "19.9"),
                ("12345678.9::numeric", "12345678.9"),
                ("sum(3::int8)", "3"),
                ("true", "true"),
                ("NULL::int4", "null"),
                ("NULL::text", "null"),
                ("'[\"a\", 1]'::jsonb", "[\"a\", 1]"),
                ("'{\"a\": null}'::json", "{\"a\": null}"),
                ("'abc'::text", "\"abc\""),
                ("'abc'::varchar(5)", "\"abc\""),
                // As on the other adapters, for text only.
                ("'12'::text", "12"),
                // Read as a float, these had no JSON form.
                ("'Nan'::text", "\"Nan\""),
                ("'infinity'::text", "\"infinity\""),
                ("ARRAY['x', NULL, 'y']", "[\"x\", null, \"y\"]"),
                ("ARRAY[1, 2]", "[1, 2]"),
                ("'\\x00ff'::bytea", "\"\\\\x00ff\""),
                (
                    "'2026-08-11 10:00:00.25+02'::timestamptz",
                    "\"2026-08-11T08:00:00.25+00:00\"",
                ),
                (
                    "'1969-07-20 20:17:40'::timestamp",
                    "\"1969-07-20T20:17:40\"",
                ),
                ("pg_sleep(0)", "null"),
                // As psql prints it; its `::text` says `/32`.
                ("'192.0.2.7'::inet", "\"192.0.2.7\""),
            ] {
                let rows = query_raw(&format!("SELECT {expression} AS cell"), &[])
                    .unwrap_or_else(|e| panic!("{expression}: {e}"));
                assert_eq!(rows[0]["cell"], json(expected), "{expression}");
            }

            // The types with a text form are read as Postgres writes them.
            for expression in [
                "'3f2504e0-4f89-11d3-9a0c-0305e82c3301'::uuid",
                "'2026-02-28'::date",
                "'0044-03-15'::date",
                "'infinity'::date",
                "'23:59:59.5'::time",
                "'24:00'::time",
                "'192.0.2.7/24'::inet",
                "'2001:db8::/32'::cidr",
            ] {
                let sql = format!("SELECT {expression} AS cell, ({expression})::text AS text");
                let rows = query_raw(&sql, &[]).unwrap_or_else(|e| panic!("{expression}: {e}"));
                assert_eq!(rows[0]["cell"], rows[0]["text"], "{expression}");
            }

            // Not a null: that would read as an empty column.
            let refused = query_raw("SELECT 1 AS ok, to_tsvector('a b') AS words", &[]);
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.contains("`words`") && e.contains("tsvector")),
                "{refused:?}"
            );
        });
    }

    #[test]
    fn transaction_commit_and_rollback_when_pg_available() {
        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            clear_transaction();
            let table = "soli_pg_tx_test";
            let _ = drop_table(table);
            if let Err(e) = ensure_table(table) {
                crate::skip_unless_required(&format!("postgres ensure_table: {e}"));
                return;
            }

            // Commit path: row visible after commit.
            begin_transaction(None).expect("begin");
            assert!(has_active_tx());
            insert(
                table,
                Some("commit-me"),
                serde_json::json!({"_key": "commit-me", "n": 1}),
            )
            .expect("insert in tx");
            commit_transaction().expect("commit");
            assert!(!has_active_tx());
            assert!(get(table, "commit-me").unwrap().is_some());

            // Rollback path: row never lands.
            begin_transaction(None).expect("begin2");
            insert(
                table,
                Some("rollback-me"),
                serde_json::json!({"_key": "rollback-me", "n": 2}),
            )
            .expect("insert in tx2");
            rollback_transaction().expect("rollback");
            assert!(!has_active_tx());
            assert!(get(table, "rollback-me").unwrap().is_none());

            let _ = drop_table(table);
        });
    }

    /// A transaction on one named connection must NOT capture operations on a
    /// different connection of the same adapter — those would execute on the
    /// wrong database. Both names point at the same server here; routing
    /// correctness is still observable: if the "secondary" write wrongly
    /// joined the primary tx, the rollback would erase it.
    #[test]
    fn transaction_does_not_capture_other_connections() {
        with_pg_conns(&["primary", "secondary"], || {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            clear_transaction();
            let table = "soli_pg_tx_route_test";
            let _ = drop_table(table);
            if let Err(e) = ensure_table(table) {
                crate::skip_unless_required(&format!("postgres ensure_table: {e}"));
                return;
            }

            begin_transaction(None).expect("begin on primary");

            // Same-connection write joins the tx.
            insert(table, Some("inside"), serde_json::json!({"_key": "inside"}))
                .expect("insert inside tx");

            // Other-connection write must run on its own pool connection.
            crate::with_connection("secondary", || {
                insert(
                    table,
                    Some("outside"),
                    serde_json::json!({"_key": "outside"}),
                )
                .expect("insert outside tx")
            });

            // A nested begin on a different connection is refused, not joined.
            let err = crate::with_connection("secondary", || begin_transaction(None))
                .expect_err("cross-connection begin must fail");
            assert!(err.contains("already open"), "{err}");

            rollback_transaction().expect("rollback");
            assert!(
                get(table, "inside").unwrap().is_none(),
                "tx write must roll back"
            );
            assert!(
                get(table, "outside").unwrap().is_some(),
                "other-connection write must persist through the rollback"
            );

            let _ = drop_table(table);
        });
    }

    #[test]
    fn group_by_and_batch_keys_when_pg_available() {
        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            let table = "soli_pg_group_test";
            let _ = drop_table(table);
            if let Err(e) = ensure_table(table) {
                crate::skip_unless_required(&format!("postgres ensure_table: {e}"));
                return;
            }
            insert(
                table,
                Some("1"),
                serde_json::json!({"_key": "1", "country": "FR", "amount": 10}),
            )
            .unwrap();
            insert(
                table,
                Some("2"),
                serde_json::json!({"_key": "2", "country": "FR", "amount": 5}),
            )
            .unwrap();
            insert(
                table,
                Some("3"),
                serde_json::json!({"_key": "3", "country": "US", "amount": 7}),
            )
            .unwrap();
            let q = ListQuery {
                table: table.into(),
                eq_filters: BTreeMap::new(),
                hash_filter: None,
                filter_sdbql: None,
                having: None,
                exists_filters: Vec::new(),
                soft_delete: SoftDeleteMode::Default,
                is_soft_delete_model: false,
                order_field: Some("country".into()),
                order_desc: false,
                order_more: Vec::new(),
                limit: None,
                offset: None,
            };
            let aggs = vec![GroupAgg {
                alias: "total".into(),
                func: SqlAgg::Sum,
                field: "amount".into(),
            }];
            let rows = group_by(&q, &["country".into()], &aggs).expect("group_by");
            assert_eq!(rows.len(), 2);
            let by_keys = select_by_keys(table, &["1".into(), "3".into()]).expect("keys");
            assert_eq!(by_keys.len(), 2);
            let kids = select_json_text_in(table, "country", &["FR".into()]).expect("in");
            assert_eq!(kids.len(), 2);
            let _ = drop_table(table);
        });
    }
}

/// Integration tests for column-aware models: a real table with real columns,
/// exercised end to end. Skips when Postgres is unreachable.
#[cfg(test)]
mod column_integration_tests {
    use super::*;
    use crate::introspect::{clear_schema_cache, ColType};
    use crate::registry::{
        clear_registry_override, registry_test_lock, set_registry_for_tests, ConnectionRegistry,
        ConnectionSpec,
    };
    use crate::sql_columns_compile::ColumnQuery;
    use std::collections::HashMap;
    use std::sync::Arc;

    const TABLE: &str = "soli_col_orders";

    fn with_pg(f: impl FnOnce()) {
        let _g = registry_test_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let url = crate::platform::env::var("PG_DATABASE_URL")
            .or_else(|_| crate::platform::env::var("DATABASE_URL"))
            .ok()
            .filter(|u| u.starts_with("postgres"))
            .unwrap_or_else(|| "postgres://soli@localhost:5432/soli_test".into());
        let mut connections = HashMap::new();
        connections.insert(
            "primary".into(),
            ConnectionSpec {
                name: "primary".into(),
                adapter: crate::Adapter::Postgres,
                url: Some(url),
                solidb_host: None,
                solidb_database: None,
                solidb_username: None,
                solidb_password: None,
                solidb_api_key: None,
                pool_size: Some(5),
                replicas: Vec::new(),
                replica_delay: None,
            },
        );
        set_registry_for_tests(ConnectionRegistry {
            default: "primary".into(),
            connections,
            from_file: false,
        });
        struct ClearOnDrop;
        impl Drop for ClearOnDrop {
            fn drop(&mut self) {
                clear_registry_override();
                // Schemas are cached per (connection, table); the next test
                // must not answer from this test's table.
                clear_schema_cache();
            }
        }
        let _clear = ClearOnDrop;
        clear_schema_cache();
        f();
    }

    /// Create a table with the column types a real legacy schema mixes.
    fn setup_table() -> bool {
        if let Err(e) = ensure_connected() {
            crate::skip_unless_required(&format!("postgres pool: {e}"));
            return false;
        }
        let _ = execute_ddl(&format!("DROP TABLE IF EXISTS {TABLE}"));
        execute_ddl(&format!(
            "CREATE TABLE {TABLE} (
                 id BIGSERIAL PRIMARY KEY,
                 name TEXT NOT NULL,
                 qty INT,
                 price NUMERIC(10,2),
                 active BOOLEAN,
                 meta JSONB,
                 created_at TIMESTAMPTZ,
                 updated_at TIMESTAMPTZ
             )"
        ))
        .expect("create table");
        true
    }

    fn schema() -> Arc<crate::introspect::TableSchema> {
        crate::introspect::get_schema(TABLE).expect("introspect")
    }

    #[test]
    fn introspection_reads_columns_types_and_the_generated_key() {
        with_pg(|| {
            if !setup_table() {
                return;
            }
            let s = schema();
            assert_eq!(s.pk, "id");
            assert_eq!(s.pk_type, ColType::Int);
            assert!(s.pk_auto, "BIGSERIAL is database-generated");
            assert_eq!(s.column("name").unwrap().ty, ColType::Text);
            assert!(!s.column("name").unwrap().nullable);
            assert_eq!(s.column("qty").unwrap().ty, ColType::Int);
            assert_eq!(s.column("price").unwrap().ty, ColType::Decimal);
            assert_eq!(s.column("active").unwrap().ty, ColType::Bool);
            assert_eq!(s.column("meta").unwrap().ty, ColType::Json);
            assert_eq!(s.column("created_at").unwrap().ty, ColType::DateTime);
            assert!(s.has_created_at && s.has_updated_at);
            let _ = execute_ddl(&format!("DROP TABLE IF EXISTS {TABLE}"));
        });
    }

    #[test]
    fn crud_round_trips_every_column_type() {
        with_pg(|| {
            if !setup_table() {
                return;
            }
            let s = schema();

            // INSERT: the generated key is assigned by the database.
            let doc = serde_json::json!({
                "name": "Ada",
                "qty": 3,
                "price": "19.99",
                "active": true,
                "meta": { "tier": "gold" },
                "created_at": "2026-08-11T10:00:00Z"
            });
            let inserted = super::super::columns::insert_row(&s, &doc).expect("insert");
            let id = inserted["id"].as_i64().expect("generated id");
            assert!(id > 0, "the database assigned the key");
            assert_eq!(inserted["name"], "Ada");
            assert_eq!(inserted["qty"], 3);
            assert_eq!(inserted["active"], true);
            assert_eq!(inserted["meta"]["tier"], "gold");
            // Exact numerics keep their scale by travelling as text.
            assert_eq!(inserted["price"], "19.99");
            // Timestamps come back RFC 3339 so Soli's DateTime can parse them.
            let created = inserted["created_at"].as_str().expect("created_at");
            assert!(created.contains('T'), "{created}");
            // The key is mirrored for the instance plumbing.
            assert_eq!(inserted["_key"], id.to_string());

            // GET by primary key.
            let fetched = super::super::columns::get_row(&s, &serde_json::json!(id))
                .expect("get")
                .expect("row");
            assert_eq!(fetched["name"], "Ada");

            // UPDATE patches only the named columns.
            let updated = super::super::columns::update_row(
                &s,
                &serde_json::json!(id),
                &serde_json::json!({ "qty": 10 }),
            )
            .expect("update");
            assert_eq!(updated["qty"], 10);
            assert_eq!(updated["name"], "Ada", "unnamed columns are preserved");

            // DELETE.
            super::super::columns::delete_row(&s, &serde_json::json!(id)).expect("delete");
            assert!(super::super::columns::get_row(&s, &serde_json::json!(id))
                .expect("get")
                .is_none());

            let _ = execute_ddl(&format!("DROP TABLE IF EXISTS {TABLE}"));
        });
    }

    #[test]
    fn column_mode_sorts_numbers_as_numbers() {
        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            assert_eq!(super::super::columns::numbers_sort_as_numbers(), Ok(()));
        });
    }

    #[test]
    fn filters_order_count_exists_and_aggregates() {
        with_pg(|| {
            if !setup_table() {
                return;
            }
            let s = schema();
            for (name, qty, price, active) in [
                ("a", Some(1), "10.00", true),
                ("b", Some(5), "20.50", true),
                ("c", None, "30.00", false),
            ] {
                let mut doc = serde_json::json!({
                    "name": name, "price": price, "active": active
                });
                if let Some(q) = qty {
                    doc["qty"] = serde_json::json!(q);
                }
                super::super::columns::insert_row(&s, &doc).expect("insert");
            }

            // Equality filter on a bool column.
            let mut q = ColumnQuery::new(s.clone());
            q.eq_filters
                .insert("active".into(), serde_json::json!(true));
            assert_eq!(super::super::columns::count(&q).expect("count"), 2);
            assert!(super::super::columns::exists(&q).expect("exists"));

            // NULL filter must match the row whose qty is NULL — the bug that
            // `col = NULL` would silently produce zero rows.
            let mut null_q = ColumnQuery::new(s.clone());
            null_q
                .eq_filters
                .insert("qty".into(), serde_json::Value::Null);
            let null_rows = super::super::columns::select_rows(&null_q).expect("select");
            assert_eq!(null_rows.len(), 1);
            assert_eq!(null_rows[0]["name"], "c");

            // Order + limit.
            let mut ordered = ColumnQuery::new(s.clone());
            ordered.order_field = Some("name".into());
            ordered.order_desc = true;
            ordered.limit = Some(2);
            let rows = super::super::columns::select_rows(&ordered).expect("select");
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0]["name"], "c");
            assert_eq!(rows[1]["name"], "b");

            // Aggregates over real numeric columns.
            let all = ColumnQuery::new(s.clone());
            let sum = super::super::columns::aggregate(&all, SqlAgg::Sum, "price").expect("sum");
            assert_eq!(sum.as_f64().expect("numeric sum"), 60.50);
            let max = super::super::columns::aggregate(&all, SqlAgg::Max, "qty").expect("max");
            assert_eq!(max.as_i64(), Some(5));
            let count = super::super::columns::aggregate(&all, SqlAgg::Count, "id").expect("count");
            assert_eq!(count.as_i64(), Some(3));

            // A non-numeric aggregate is refused, not silently zero.
            let err = super::super::columns::aggregate(&all, SqlAgg::Sum, "name")
                .expect_err("sum over text must error");
            assert!(err.contains("not numeric"), "{err}");

            let _ = execute_ddl(&format!("DROP TABLE IF EXISTS {TABLE}"));
        });
    }

    #[test]
    fn column_writes_participate_in_transactions() {
        with_pg(|| {
            if !setup_table() {
                return;
            }
            clear_transaction();
            let s = schema();

            // Committed insert survives.
            begin_transaction(None).expect("begin");
            let kept =
                super::super::columns::insert_row(&s, &serde_json::json!({ "name": "keep" }))
                    .expect("insert in tx");
            commit_transaction().expect("commit");
            let id = kept["id"].as_i64().unwrap();
            assert!(super::super::columns::get_row(&s, &serde_json::json!(id))
                .expect("get")
                .is_some());

            // Rolled-back insert vanishes — proof the column path reuses the
            // transaction's held connection rather than its own.
            begin_transaction(None).expect("begin2");
            let dropped =
                super::super::columns::insert_row(&s, &serde_json::json!({ "name": "drop" }))
                    .expect("insert in tx2");
            let dropped_id = dropped["id"].as_i64().unwrap();
            rollback_transaction().expect("rollback");
            assert!(
                super::super::columns::get_row(&s, &serde_json::json!(dropped_id))
                    .expect("get")
                    .is_none(),
                "a rolled-back column write must not persist"
            );

            let _ = execute_ddl(&format!("DROP TABLE IF EXISTS {TABLE}"));
        });
    }

    #[test]
    fn composite_and_missing_primary_keys_fail_introspection() {
        with_pg(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
                return;
            }
            let composite = "soli_col_composite";
            let _ = execute_ddl(&format!("DROP TABLE IF EXISTS {composite}"));
            execute_ddl(&format!(
                "CREATE TABLE {composite} (
                     order_id BIGINT NOT NULL,
                     item_id BIGINT NOT NULL,
                     PRIMARY KEY (order_id, item_id)
                 )"
            ))
            .expect("create composite table");
            let err =
                crate::introspect::get_schema(composite).expect_err("composite PK must be refused");
            assert!(err.contains("composite primary key"), "{err}");
            assert!(err.contains("order_id, item_id"), "{err}");

            let keyless = "soli_col_keyless";
            let _ = execute_ddl(&format!("DROP TABLE IF EXISTS {keyless}"));
            execute_ddl(&format!("CREATE TABLE {keyless} (message TEXT)"))
                .expect("create keyless table");
            let err =
                crate::introspect::get_schema(keyless).expect_err("missing PK must be refused");
            assert!(err.contains("no primary key"), "{err}");

            // A table that does not exist names the connection and the table.
            let err = crate::introspect::get_schema("soli_col_ghost")
                .expect_err("missing table must be refused");
            assert!(err.contains("not found"), "{err}");
            assert!(err.contains("never creates or alters"), "{err}");

            let _ = execute_ddl(&format!("DROP TABLE IF EXISTS {composite}"));
            let _ = execute_ddl(&format!("DROP TABLE IF EXISTS {keyless}"));
        });
    }

    /// The TLS path, checked against whatever the server is actually
    /// configured for: an `ssl = on` server must report the session as
    /// encrypted under `sslmode=require`, and an `ssl = off` server must refuse
    /// that URL outright rather than quietly connecting in cleartext.
    #[test]
    fn require_mode_matches_what_the_server_offers() {
        let url = crate::platform::env::var("PG_DATABASE_URL")
            .or_else(|_| crate::platform::env::var("DATABASE_URL"))
            .ok()
            .filter(|u| u.starts_with("postgres"))
            .unwrap_or_else(|| "postgres://soli@localhost:5432/soli_test".into());
        let Ok(mut plain) = connect_direct(&url, |e| e.to_string()) else {
            crate::skip_unless_required(&format!("postgres not reachable at {url}"));
            return;
        };
        let server_tls: bool = plain
            .query_one("SELECT current_setting('ssl') = 'on'", &[])
            .map(|row| row.get(0))
            .expect("read the server's ssl setting");

        let separator = if url.contains('?') { "&" } else { "?" };
        let secured = format!("{url}{separator}sslmode=require");
        match connect_direct(&secured, |e| e.to_string()) {
            Ok(mut client) => {
                assert!(
                    server_tls,
                    "sslmode=require connected to a server with ssl off"
                );
                let encrypted: bool = client
                    .query_one(
                        "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
                        &[],
                    )
                    .map(|row| row.get(0))
                    .expect("pg_stat_ssl");
                assert!(encrypted, "require connected but the session is cleartext");
            }
            Err(e) => {
                assert!(!server_tls, "sslmode=require failed on a TLS server: {e}");
                assert!(
                    e.to_lowercase().contains("tls") || e.to_lowercase().contains("ssl"),
                    "require failed for a non-TLS reason: {e}"
                );
            }
        }
    }

    /// `prefer` is the default now, so a server with TLS switched off must
    /// still be reachable — the negotiation falls back to cleartext.
    #[test]
    fn prefer_connects_to_a_server_without_tls() {
        with_pg(|| {
            // Connecting *is* the assertion: no TLS options anywhere, so this
            // exercises the default `prefer` negotiation end to end.
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("postgres pool: {e}"));
            }
        });
    }
}

/// Read replicas (`db::roles`), with a second database on the same server
/// standing in for the replica: the same key holds a different title in each,
/// so every read says which database answered it.
#[cfg(test)]
mod replica_integration_tests {
    use super::*;
    use crate::registry::{
        clear_registry_override, registry_test_lock, set_registry_for_tests, ConnectionRegistry,
        ConnectionSpec,
    };
    use crate::roles::{self, Role};
    use crate::sql;
    use std::collections::HashMap;

    const TABLE: &str = "soli_replica_docs";

    fn spec(name: &str, url: &str, replicas: Vec<String>) -> ConnectionSpec {
        ConnectionSpec {
            name: name.to_string(),
            adapter: crate::Adapter::Postgres,
            url: Some(url.to_string()),
            solidb_host: None,
            solidb_database: None,
            solidb_username: None,
            solidb_password: None,
            solidb_api_key: None,
            pool_size: Some(2),
            replicas,
            replica_delay: None,
        }
    }

    /// Who answered a read of the shared key.
    fn answered() -> String {
        sql::get(TABLE, "k1")
            .expect("get")
            .and_then(|doc| {
                doc.get("title")
                    .and_then(|t| t.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "nothing".to_string())
    }

    #[test]
    fn reads_under_reading_go_to_the_replica_and_writes_pin_the_primary() {
        let _g = registry_test_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let url = crate::platform::env::var("PG_DATABASE_URL")
            .or_else(|_| crate::platform::env::var("DATABASE_URL"))
            .ok()
            .filter(|u| u.starts_with("postgres"))
            .unwrap_or_else(|| "postgres://soli@localhost:5432/soli_test".into());
        if let Err(e) = connect_direct(&url, |e| e.to_string()) {
            crate::skip_unless_required(&format!("postgres not reachable at {url}: {e}"));
            return;
        }
        let (maintenance, database) = split_database(&url).expect("database name");
        let replica_db = format!("{database}_replica");
        let replica_url = url.replacen(&format!("/{database}"), &format!("/{replica_db}"), 1);
        let mut admin = connect_direct(&maintenance, |e| e.to_string()).expect("maintenance");
        let _ = admin.batch_execute(&format!("CREATE DATABASE \"{replica_db}\""));

        let connections: HashMap<_, _> = [
            (
                "primary".to_string(),
                spec("primary", &url, vec![replica_url.clone()]),
            ),
            (
                "standin".to_string(),
                spec("standin", &replica_url, Vec::new()),
            ),
        ]
        .into_iter()
        .collect();
        set_registry_for_tests(ConnectionRegistry {
            default: "primary".to_string(),
            connections,
            from_file: false,
        });
        struct Cleanup;
        impl Drop for Cleanup {
            fn drop(&mut self) {
                roles::clear();
                clear_registry_override();
            }
        }
        let _cleanup = Cleanup;

        roles::clear();
        let _ = sql::delete(TABLE, "k1");
        sql::insert(TABLE, Some("k1"), serde_json::json!({"title": "primary"})).expect("primary");
        crate::with_connection("standin", || {
            let _ = sql::delete(TABLE, "k1");
            sql::insert(TABLE, Some("k1"), serde_json::json!({"title": "replica"}))
                .expect("replica")
        });

        // Outside a request: writing, the primary.
        roles::clear();
        assert_eq!(answered(), "primary");

        // A GET reads the replica; a write sends the rest of it to the primary
        // and leaves the sticky cookie.
        roles::begin_request("GET", None);
        assert_eq!(roles::current(), Role::Reading);
        assert_eq!(answered(), "replica");
        assert_eq!(roles::summary().as_deref(), Some("reading"));
        sql::update(TABLE, "k1", serde_json::json!({"seen": true}), true).expect("update");
        assert_eq!(answered(), "primary", "a request reads what it wrote");
        // An explicit reading block still reads the replica.
        assert_eq!(roles::scoped(Role::Reading, answered), "replica");

        // The next GET from that client stays on the primary.
        let until = web_time::SystemTime::now()
            .duration_since(web_time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 5;
        roles::begin_request("GET", Some(&format!("{}={until}", roles::STICKY_COOKIE)));
        assert_eq!(roles::current(), Role::Writing);
        assert_eq!(answered(), "primary");

        // A POST reads the primary; with_role("reading") opts in.
        roles::begin_request("POST", None);
        assert_eq!(answered(), "primary");
        assert_eq!(roles::scoped(Role::Reading, answered), "replica");

        // A transaction keeps every read on the primary.
        roles::begin_request("GET", None);
        sql::begin_transaction(None).expect("begin");
        let in_tx = answered();
        sql::rollback_transaction().expect("rollback");
        assert_eq!(in_tx, "primary");
        assert_eq!(answered(), "replica");
    }
}

#[cfg(test)]
mod numeric_tests {
    use super::write_numeric;

    /// The binary NUMERIC: group count, weight, sign, scale, base-10000 groups.
    fn words(text: &str) -> Option<Vec<i16>> {
        let mut out = bytes::BytesMut::new();
        write_numeric(text, &mut out)?;
        Some(
            out.chunks(2)
                .map(|w| i16::from_be_bytes([w[0], w[1]]))
                .collect(),
        )
    }

    #[test]
    fn a_decimal_is_written_as_numeric() {
        assert_eq!(words("0"), Some(vec![0, 0, 0, 0]));
        assert_eq!(words("9"), Some(vec![1, 0, 0, 0, 9]));
        assert_eq!(
            words("-12345.678"),
            Some(vec![3, 1, 0x4000, 3, 1, 2345, 6780])
        );
        assert_eq!(words("0.0001"), Some(vec![1, -1, 0, 4, 1]));
        assert_eq!(words("10000"), Some(vec![1, 1, 0, 0, 1]));
        for not in ["", ".", "1e5", "ten", "1.2.3"] {
            assert_eq!(words(not), None, "{not}");
        }
    }
}
