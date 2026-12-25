//! MySQL / MariaDB document backend (Phase 2).
//!
//! Same document model as PostgreSQL: `_key` PK + `doc` JSON column.

use super::pool::{Manager, Pool, Pooled};
use super::registry::{active_connection_name, active_spec};
use super::sql_compile::{
    compile_aggregate_d, compile_count_d, compile_delete_all_d, compile_exists_d,
    compile_extreme_d, compile_group_by_d, compile_insert_many_d, compile_select_by_keys_d,
    compile_select_d, compile_select_json_text_in_d, compile_update_all_d, create_table_sql_d,
    drop_table_sql_d, migrations_table_sql_d, Dialect, GroupAgg, ListQuery, SqlAgg, SqlBind,
};
use mysql::prelude::*;
use mysql::{Opts, OptsBuilder, Value as MysqlValue};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

struct MyManager(OptsBuilder);

impl Manager for MyManager {
    type Conn = mysql::Conn;

    fn connect(&self) -> Result<mysql::Conn, String> {
        mysql::Conn::new(self.0.clone()).map_err(|e| e.to_string())
    }

    fn ping(&self, conn: &mut mysql::Conn) -> bool {
        conn.ping().is_ok()
    }
}

type MyPool = Pool<MyManager>;
type MyConn = Pooled<MyManager>;

static POOLS: OnceLock<Mutex<HashMap<String, MyPool>>> = OnceLock::new();

/// The tenant pools in `POOLS`, oldest first, so a server with many tenants
/// does not keep a pool open for every one it ever served.
static TENANT_POOLS: super::tenancy::PoolBudget = super::tenancy::PoolBudget::new();

struct TxState {
    conn: MyConn,
    nest: u32,
    /// Connection name the tx was begun on. Ops on OTHER mysql connections
    /// must not reuse this connection — that would execute them on the wrong
    /// database (silent cross-database write).
    name: String,
}

crate::request_local! {
    static TX: RefCell<Option<TxState>> = const { RefCell::new(None) };
    static TX_ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Re-entrancy for `with_conn`: the live connection plus the connection
    /// name it belongs to, so a nested op on a DIFFERENT named connection
    /// never borrows it.
    static ACTIVE_CONN: RefCell<Option<(*mut MyConn, String)>> = const { RefCell::new(None) };
}

/// Panic-safe reset for `ACTIVE_CONN`: if `f` unwinds, the pointer must not
/// dangle into the next `with_conn` on this (reused worker) thread.
struct ActiveConnGuard;

impl ActiveConnGuard {
    fn set(conn: &mut MyConn, name: String) -> Self {
        ACTIVE_CONN.with(|c| *c.borrow_mut() = Some((conn as *mut MyConn, name)));
        ActiveConnGuard
    }
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        ACTIVE_CONN.with(|c| *c.borrow_mut() = None);
    }
}

/// Render a driver error, and classify a constraint violation by MySQL's error
/// number. MySQL names the *index* rather than the column, which is usually
/// enough to recover the field (`idx_orders_code`, `orders.code`).
fn my_error(context: &str, e: &mysql::Error) -> String {
    let text = format!("{context}: {e}");
    let mysql::Error::MySqlError(db) = e else {
        return text;
    };
    let kind = match db.code {
        1062 | 1586 => Some(super::error::ConstraintKind::Unique),
        1216 | 1217 | 1451 | 1452 => Some(super::error::ConstraintKind::ForeignKey),
        1048 | 1364 => Some(super::error::ConstraintKind::NotNull),
        3819 => Some(super::error::ConstraintKind::Check),
        _ => None,
    };
    let Some(kind) = kind else {
        return text;
    };
    // "Duplicate entry 'x' for key 'orders.idx_orders_code'" → the index name.
    let name = db.message.split("for key '").nth(1).and_then(|rest| {
        rest.split('\'')
            .next()
            .map(|key| key.rsplit('.').next().unwrap_or(key).to_string())
    });
    // "Column 'needed' cannot be null" → the column name.
    let column = db
        .message
        .split("Column '")
        .nth(1)
        .and_then(|rest| rest.split('\'').next().map(str::to_string));
    let constraint = super::error::Constraint::new(kind)
        .with_column(column)
        .with_name(name);
    format!("{} {text}", constraint.to_marker())
}

/// Build driver options from a connection URL, plus the TLS mode it asked for.
///
/// `Opts::from_url` rejects any parameter it does not know, so the TLS options
/// are lifted out of the URL before it ever sees them.
fn opts_for(url: &str, name: &str) -> Result<(OptsBuilder, super::tls::SslMode), String> {
    let (cleaned, ssl) = super::tls::split_url(url)?;
    super::tls::warn_if_unverified(url, &ssl);
    let opts =
        Opts::from_url(&cleaned).map_err(|e| format!("invalid DATABASE_URL ({name}): {e}"))?;
    let ssl_opts =
        super::tls::mysql_ssl_opts(&ssl).map_err(|e| format!("connection {name:?}: {e}"))?;
    // As for Postgres: a server that is gone is noticed, under a query too.
    let mut builder = OptsBuilder::from_opts(opts)
        .tcp_connect_timeout(Some(super::pool::OPEN_TIMEOUT))
        .tcp_keepalive_time_ms(Some(30_000))
        .ssl_opts(ssl_opts);
    let mode = ssl.mode();
    if mode.encrypts() && !mode.may_fall_back() {
        // The driver prefers a Unix socket for a localhost URL and then skips
        // TLS on it outright ("won't secure socket connection"), which would
        // satisfy `require` with a cleartext connection. A mandatory mode takes
        // TCP so the promise is real; `prefer` keeps the socket, since a local
        // socket is not on the network in the first place.
        builder = builder.prefer_socket(false);
    }
    Ok((builder, mode))
}

/// A connection outside the pool, within the pool's time.
fn open(builder: OptsBuilder) -> Result<mysql::Conn, String> {
    super::pool::within_open_timeout(move || mysql::Conn::new(builder).map_err(|e| e.to_string()))?
}

/// Pool options, with the TLS mode resolved up front.
///
/// The driver has no opportunistic mode and the pool builds its own
/// connections, so `prefer` is settled here: probe once with TLS and, if the
/// handshake cannot be made, hand back cleartext options. A mandatory mode is
/// probed too, but never downgraded — the probe is there so a certificate
/// failure is reported as one. Pools are cached per connection name, so this
/// costs one extra connection per pool, not per checkout.
fn pool_opts_for(url: &str, name: &str) -> Result<OptsBuilder, String> {
    let (builder, mode) = opts_for(url, name)?;
    if !mode.encrypts() {
        return Ok(builder);
    }
    if mode.may_fall_back() {
        return Ok(match open(builder.clone()) {
            Ok(_) => builder,
            Err(_) => builder.ssl_opts(None),
        });
    }
    // A mandatory mode is worth one probe connection: it fails the pool's
    // creation with the mode named beside the certificate error, instead of
    // leaving a bare driver error to the first query.
    open(builder.clone()).map_err(|e| {
        format!(
            "connection {name:?} asked for ssl-mode={}: {e}",
            mode.as_str()
        )
    })?;
    Ok(builder)
}

/// Open one connection, retrying without TLS only when the mode allows it.
///
/// The direct callers (`db.execute`, `db:create` / `db:drop`) build their own
/// options and so need the same `prefer` rule the pool gets from
/// [`pool_opts_for`].
fn connect_with_fallback(
    builder: OptsBuilder,
    mode: super::tls::SslMode,
) -> Result<mysql::Conn, mysql::Error> {
    match mysql::Conn::new(builder.clone()) {
        Ok(conn) => Ok(conn),
        Err(e) if mode.may_fall_back() && mode.encrypts() => {
            // Report the TLS attempt's error if the cleartext retry also fails:
            // the first one says what actually went wrong.
            mysql::Conn::new(builder.ssl_opts(None)).map_err(|_| e)
        }
        Err(e) => Err(e),
    }
}

fn pools() -> &'static Mutex<HashMap<String, MyPool>> {
    POOLS.get_or_init(|| Mutex::new(HashMap::new()))
}

thread_local! {
    /// The pool this thread handed out last, with the connection name and url
    /// it is cached under in `POOLS`. Almost every query on a worker targets the
    /// same connection, so this answers `pool_for_active` without the global
    /// mutex, the spec copy or the `format!`ed key. A tenant pool `POOLS` has
    /// closed stays usable here until this thread asks for another one.
    static LAST_POOL: RefCell<Option<(String, String, MyPool)>> = const { RefCell::new(None) };
}

fn pool_for_active() -> Result<MyPool, String> {
    let recent = super::registry::with_active_spec(|spec| {
        if spec.adapter != super::Adapter::Mysql {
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

fn pool_for_active_uncached() -> Result<MyPool, String> {
    let name = active_connection_name();
    let spec = active_spec()?;
    if spec.adapter != super::Adapter::Mysql {
        return Err(format!(
            "connection {:?} is {}, not mysql",
            name,
            spec.adapter.as_str()
        ));
    }
    let url = spec
        .url
        .clone()
        .ok_or_else(|| format!("connection {name:?}: url required for mysql"))?;
    // Keyed by name AND url, so a connection repointed at a different database
    // (a config change, an app switching at runtime) does not keep handing back
    // the pool for the old one. See the matching comment in `sqlite.rs`.
    let cache_key = format!("{name}\u{1f}{url}");
    let remember = |pool: &MyPool| {
        LAST_POOL.with(|last| {
            *last.borrow_mut() = Some((name.clone(), url.clone(), pool.clone()));
        });
    };
    let mut map = pools().lock().unwrap();
    if let Some(p) = map.get(&cache_key) {
        remember(p);
        return Ok(p.clone());
    }
    let builder = pool_opts_for(&url, &name)?;
    let max = spec.pool_size.unwrap_or(10).max(1);
    let pool = Pool::new(
        MyManager(builder),
        max,
        Duration::from_secs(10),
        Some(super::pool::PING_AFTER),
    );
    // Open the first connection now: an unreachable server fails here, once
    // per pool, rather than on the first query — `ensure_connected` relies on
    // it. The connection then stays in the pool.
    if let Err(e) = pool.get() {
        return Err(format!("mysql pool ({name}): {e}"));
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
            "unsupported isolation level {other:?} for mysql \
             (use read_committed, repeatable_read, serializable)"
        )),
    }
}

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
            return Ok(format!("sql-mysql-nested-{}", tx.nest));
        }
        let iso = map_isolation(isolation_level)?;
        let pool = pool_for_active()?;
        let mut conn = pool
            .get()
            .map_err(|e| format!("mysql transaction checkout: {e}"))?;
        // SET TRANSACTION must run before START TRANSACTION for isolation.
        conn.query_drop(format!("SET TRANSACTION ISOLATION LEVEL {iso}"))
            .map_err(|e| my_error("mysql SET TRANSACTION", &e))?;
        conn.query_drop("START TRANSACTION")
            .map_err(|e| my_error("mysql START TRANSACTION", &e))?;
        *slot = Some(TxState {
            conn,
            nest: 0,
            name,
        });
        TX_ACTIVE.set(true);
        Ok("sql-mysql".into())
    })
}

pub fn commit_transaction() -> Result<(), String> {
    TX.with(|cell| {
        let mut slot = cell.borrow_mut();
        let tx = slot
            .as_mut()
            .ok_or_else(|| "No active mysql transaction".to_string())?;
        if tx.nest > 0 {
            tx.nest -= 1;
            return Ok(());
        }
        let mut state = slot.take().expect("tx present");
        TX_ACTIVE.set(false);
        state
            .conn
            .query_drop("COMMIT")
            .map_err(|e| my_error("mysql COMMIT", &e))?;
        Ok(())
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
            .query_drop("ROLLBACK")
            .map_err(|e| my_error("mysql ROLLBACK", &e))
    })
}

pub fn clear_transaction() {
    TX.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(mut state) = slot.take() {
            TX_ACTIVE.set(false);
            let _ = state.conn.query_drop("ROLLBACK");
        }
    });
}

fn with_conn<T>(f: impl FnOnce(&mut MyConn) -> Result<T, String>) -> Result<T, String> {
    let name = active_connection_name();

    // Re-entrant — reuse the outer connection only when the nested op targets
    // the SAME named connection.
    let reentrant = ACTIVE_CONN.with(|c| match &*c.borrow() {
        Some((ptr, n)) if *n == name => Some(*ptr),
        _ => None,
    });
    if let Some(ptr) = reentrant {
        // SAFETY: pointer set only for the duration of an outer with_conn on
        // this thread; the guard clears it even on unwind.
        let conn = unsafe { &mut *ptr };
        return f(conn);
    }

    // Prefer the open transaction connection — but only for ops on the SAME
    // named connection: handing it to another connection's op would execute
    // that op on the wrong database.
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
            let conn: &mut MyConn = &mut state.conn;
            let _guard = ActiveConnGuard::set(conn, name);
            return f(conn);
        }
    }

    let pool = pool_for_active()?;
    let mut conn = pool.get().map_err(|e| format!("mysql checkout: {e}"))?;
    let result = {
        let _guard = ActiveConnGuard::set(&mut conn, name);
        f(&mut conn)
    };
    if result.is_err() {
        conn.mark_suspect();
    }
    result
}

fn to_mysql_params(params: &[SqlBind]) -> Vec<MysqlValue> {
    params
        .iter()
        .map(|p| match p {
            SqlBind::Text(s) => MysqlValue::from(s.as_str()),
            SqlBind::I64(n) => MysqlValue::from(*n),
            SqlBind::F64(f) => MysqlValue::from(*f),
            SqlBind::Bool(b) => MysqlValue::from(*b),
            SqlBind::Json(j) => MysqlValue::from(j.to_string()),
        })
        .collect()
}

// ---------- CRUD ----------

/// SELECT one doc on an already-checked-out connection. Write paths use this
/// instead of `get` — a second pool checkout while holding a connection
/// stalls (and with pool_size=1, deadlocks) under concurrency.
fn get_on(conn: &mut MyConn, table: &str, key: &str) -> Result<Option<serde_json::Value>, String> {
    let table_q = Dialect::Mysql.quote_ident(table)?;
    let sql = format!("SELECT doc FROM {table_q} WHERE _key = ?");
    // Traced here rather than in `get`: this is the per-key lookup a loop turns
    // into an N+1, and write paths read back through it too.
    let key_bind = [SqlBind::Text(key.to_string())];
    let mut trace = super::trace::start(&sql, &key_bind);
    let row: Option<String> = conn
        .exec_first(&sql, (key,))
        .map_err(|e| my_error("mysql get", &e))?;
    trace.returned(usize::from(row.is_some()));
    match row {
        Some(s) => serde_json::from_str(&s)
            .map(Some)
            .map_err(|e| format!("mysql get json: {e}")),
        None => Ok(None),
    }
}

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
    let table_q = Dialect::Mysql.quote_ident(table)?;
    let conflict = if strict {
        ""
    } else {
        " ON DUPLICATE KEY UPDATE doc = VALUES(doc)"
    };
    let sql = format!("INSERT INTO {table_q} (_key, doc) VALUES (?, CAST(? AS JSON)){conflict}");
    let doc_str = document.to_string();
    let _trace = super::trace::start_plain(&sql);
    with_conn(|conn| {
        conn.exec_drop(&sql, (&key, &doc_str))
            .map_err(|e| my_error("mysql insert", &e))?;
        get_on(conn, table, &key)?.ok_or_else(|| "mysql insert: row missing after write".into())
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
    let compiled = compile_insert_many_d(Dialect::Mysql, table, rows)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|conn| {
        let result = conn
            .exec_iter(&compiled.sql, to_mysql_params(&compiled.params))
            .map_err(|e| my_error("mysql insert_many", &e))?;
        Ok(result.affected_rows())
    })
}

pub fn get(table: &str, key: &str) -> Result<Option<serde_json::Value>, String> {
    super::ensured::read_with_table(
        table,
        has_active_tx(),
        table_exists,
        || None,
        || with_conn(|conn| get_on(conn, table, key)),
    )
}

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
    let table_q = Dialect::Mysql.quote_ident(table)?;
    // The new document always carries `expected + 1`, so a matched row is a
    // changed row even with CLIENT_FOUND_ROWS off.
    let sql = format!(
        "UPDATE {table_q} SET doc = CAST(? AS JSON) WHERE _key = ? \
         AND CAST(COALESCE(JSON_EXTRACT(doc, '$.lock_version'), 0) AS SIGNED) = ?"
    );
    let _trace = super::trace::start_plain(&sql);
    let doc_str = document.to_string();
    with_conn(|conn| {
        conn.exec_drop(&sql, (&doc_str, key, expected))
            .map_err(|e| my_error("mysql update (locked)", &e))?;
        Ok(conn.affected_rows() == 1)
    })
}

/// The rows an UPDATE matched, from the server's own answer to it
/// ("Rows matched: 1  Changed: 0  Warnings: 0"). `affected_rows()` counts
/// the rows it *changed* (CLIENT_FOUND_ROWS is off), so a merge that
/// changes nothing looks like a row that is not there; this does not.
/// `None` when the answer carries no such line.
fn rows_matched(info: &str) -> Option<u64> {
    info.split("Rows matched:")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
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
    let table_q = Dialect::Mysql.quote_ident(table)?;
    let doc_str = document.to_string();
    if merge {
        let sql = format!(
            "UPDATE {table_q} SET doc = JSON_MERGE_PATCH(COALESCE(doc, '{{}}'), CAST(? AS JSON)) \
             WHERE _key = ?"
        );
        return with_conn(|conn| {
            conn.exec_drop(&sql, (&doc_str, key))
                .map_err(|e| my_error("mysql update merge", &e))?;
            // affected_rows() can't tell "row missing" from "no-op merge"
            // (CLIENT_FOUND_ROWS is off, so it reports CHANGED rows) — read
            // back instead, and only insert when the row truly isn't there.
            // With `must_exist`, the UPDATE itself says whether it found
            // the row: a read-back alone would take a row inserted between
            // the two statements for one this update wrote.
            if must_exist && rows_matched(&conn.info_str()) == Some(0) {
                return Err(super::sql::row_not_found(table, key));
            }
            if let Some(doc) = get_on(conn, table, key)? {
                return Ok(doc);
            }
            if must_exist {
                return Err(super::sql::row_not_found(table, key));
            }
            // Insert patch as full document; merge on a concurrent insert.
            let ins = format!(
                "INSERT INTO {table_q} (_key, doc) VALUES (?, CAST(? AS JSON)) \
                 ON DUPLICATE KEY UPDATE \
                 doc = JSON_MERGE_PATCH(COALESCE(doc, '{{}}'), CAST(? AS JSON))"
            );
            conn.exec_drop(&ins, (key, &doc_str, &doc_str))
                .map_err(|e| my_error("mysql update merge insert", &e))?;
            get_on(conn, table, key)?.ok_or_else(|| "mysql update: row missing".into())
        });
    }
    if must_exist {
        let sql = format!("UPDATE {table_q} SET doc = CAST(? AS JSON) WHERE _key = ?");
        let _trace = super::trace::start_plain(&sql);
        return with_conn(|conn| {
            conn.exec_drop(&sql, (&doc_str, key))
                .map_err(|e| my_error("mysql update (replace)", &e))?;
            if rows_matched(&conn.info_str()) == Some(0) {
                return Err(super::sql::row_not_found(table, key));
            }
            get_on(conn, table, key)?.ok_or_else(|| super::sql::row_not_found(table, key))
        });
    }
    let sql = format!(
        "INSERT INTO {table_q} (_key, doc) VALUES (?, CAST(? AS JSON)) \
         ON DUPLICATE KEY UPDATE doc = VALUES(doc)"
    );
    let _trace = super::trace::start_plain(&sql);
    with_conn(|conn| {
        conn.exec_drop(&sql, (key, &doc_str))
            .map_err(|e| my_error("mysql update", &e))?;
        get_on(conn, table, key)?.ok_or_else(|| "mysql update: row missing".into())
    })
}

pub fn delete(table: &str, key: &str) -> Result<bool, String> {
    super::ensured::read_with_table(
        table,
        has_active_tx(),
        table_exists,
        || false,
        || {
            let table_q = Dialect::Mysql.quote_ident(table)?;
            let sql = format!("DELETE FROM {table_q} WHERE _key = ?");
            let _trace = super::trace::start_plain(&sql);
            with_conn(|conn| {
                conn.exec_drop(&sql, (key,))
                    .map_err(|e| my_error("mysql delete", &e))?;
                Ok(conn.affected_rows() > 0)
            })
        },
    )
}

pub fn select(q: &ListQuery) -> Result<Vec<serde_json::Value>, String> {
    super::ensured::read_with_table(&q.table, has_active_tx(), table_exists, Vec::new, || {
        let compiled = compile_select_d(Dialect::Mysql, q)?;
        let _trace = super::trace::start(&compiled.sql, &compiled.params);
        _trace.rows(query_docs(&compiled.sql, &compiled.params))
    })
}

pub fn select_by_keys(table: &str, keys: &[String]) -> Result<Vec<serde_json::Value>, String> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    super::ensured::read_with_table(table, has_active_tx(), table_exists, Vec::new, || {
        let compiled = compile_select_by_keys_d(Dialect::Mysql, table, keys)?;
        let _trace = super::trace::start(&compiled.sql, &compiled.params);
        _trace.rows(query_docs(&compiled.sql, &compiled.params))
    })
}

pub fn relation_counts(
    spec: &super::sql_compile::RelationCount<'_>,
    keys: &[String],
) -> Result<Vec<serde_json::Value>, String> {
    spec.read(Dialect::Mysql, keys, has_active_tx(), table_exists, |q| {
        let trace = super::trace::start(&q.sql, &q.params);
        trace.rows(query_docs(&q.sql, &q.params))
    })
}

pub fn select_json_text_in(
    table: &str,
    field: &str,
    values: &[String],
) -> Result<Vec<serde_json::Value>, String> {
    if values.is_empty() {
        return Ok(Vec::new());
    }
    super::ensured::read_with_table(table, has_active_tx(), table_exists, Vec::new, || {
        let compiled = compile_select_json_text_in_d(Dialect::Mysql, table, field, values)?;
        let _trace = super::trace::start(&compiled.sql, &compiled.params);
        _trace.rows(query_docs(&compiled.sql, &compiled.params))
    })
}

pub fn group_by(
    q: &ListQuery,
    group_fields: &[String],
    aggs: &[GroupAgg],
) -> Result<Vec<serde_json::Value>, String> {
    super::ensured::read_with_table(&q.table, has_active_tx(), table_exists, Vec::new, || {
        let compiled = compile_group_by_d(Dialect::Mysql, q, group_fields, aggs)?;
        let mut trace = super::trace::start(&compiled.sql, &compiled.params);
        // Build expected column order: group fields then agg aliases (or "n").
        let mut col_names: Vec<String> = group_fields.to_vec();
        if aggs.is_empty() {
            col_names.push("n".into());
        } else {
            for a in aggs {
                col_names.push(a.alias.clone());
            }
        }
        with_conn(|conn| {
            let params = to_mysql_params(&compiled.params);
            let rows: Vec<mysql::Row> = conn
                .exec(&compiled.sql, params)
                .map_err(|e| my_error("mysql group_by", &e))?;
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let mut map = serde_json::Map::new();
                for (i, name) in col_names.iter().enumerate() {
                    let v: Option<MysqlValue> = row.get(i);
                    // Group keys keep whatever the column held; only aggregates are
                    // numeric by construction. Coercing keys turned a `"00042"`
                    // group into `42` and merged `"01"` with `"1"`.
                    map.insert(
                        name.clone(),
                        mysql_value_to_json(v, i >= group_fields.len()),
                    );
                }
                out.push(serde_json::Value::Object(map));
            }
            trace.returned(out.len());
            Ok(out)
        })
    })
}

/// Convert one MySQL cell to JSON.
///
/// `parse_text` decides what happens to a `Bytes` payload: aggregates are numeric
/// by construction so their text is parsed, while a group key is returned as the
/// string the column held. Parsing keys as well turned `"00042"` into `42`.
fn mysql_value_to_json(v: Option<MysqlValue>, parse_text: bool) -> serde_json::Value {
    match v {
        None | Some(MysqlValue::NULL) => serde_json::Value::Null,
        Some(MysqlValue::Int(n)) => serde_json::json!(n),
        Some(MysqlValue::UInt(n)) => serde_json::json!(n),
        Some(MysqlValue::Float(n)) => serde_json::json!(n),
        Some(MysqlValue::Double(n)) => serde_json::json!(n),
        Some(MysqlValue::Bytes(b)) => {
            let s = String::from_utf8_lossy(&b).into_owned();
            if parse_text {
                super::columns::parse_aggregate_text(s)
            } else {
                serde_json::Value::String(s)
            }
        }
        Some(other) => serde_json::Value::String(format!("{other:?}")),
    }
}

pub fn count(q: &ListQuery) -> Result<i64, String> {
    super::ensured::read_with_table(
        &q.table,
        has_active_tx(),
        table_exists,
        || 0,
        || {
            let compiled = compile_count_d(Dialect::Mysql, q)?;
            let mut trace = super::trace::start(&compiled.sql, &compiled.params);
            with_conn(|conn| {
                let params = to_mysql_params(&compiled.params);
                let n: Option<i64> = conn
                    .exec_first(&compiled.sql, params)
                    .map_err(|e| my_error("mysql count", &e))?;
                trace.returned(1);
                Ok(n.unwrap_or(0))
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
            let compiled = compile_exists_d(Dialect::Mysql, q)?;
            let mut trace = super::trace::start(&compiled.sql, &compiled.params);
            with_conn(|conn| {
                let params = to_mysql_params(&compiled.params);
                let row: Option<i64> = conn
                    .exec_first(&compiled.sql, params)
                    .map_err(|e| my_error("mysql exists", &e))?;
                trace.returned(usize::from(row.is_some()));
                Ok(row.is_some())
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
                let compiled = compile_extreme_d(Dialect::Mysql, q, func, field)?;
                let _trace = super::trace::start(&compiled.sql, &compiled.params);
                return Ok(_trace
                    .rows(query_docs(&compiled.sql, &compiled.params))?
                    .into_iter()
                    .next()
                    .unwrap_or(serde_json::Value::Null));
            }
            let compiled = compile_aggregate_d(Dialect::Mysql, q, func, field)?;
            let _trace = super::trace::start(&compiled.sql, &compiled.params);
            with_conn(|conn| {
                let params = to_mysql_params(&compiled.params);
                if matches!(func, SqlAgg::Count) {
                    let n: Option<i64> = conn
                        .exec_first(&compiled.sql, params)
                        .map_err(|e| my_error("mysql aggregate", &e))?;
                    return Ok(serde_json::json!(n.unwrap_or(0)));
                }
                // SUM/AVG may come back as Decimal string or f64
                let row: Option<MysqlValue> = conn
                    .exec_first(&compiled.sql, params)
                    .map_err(|e| my_error("mysql aggregate", &e))?;
                Ok(match row {
                    None | Some(MysqlValue::NULL) => serde_json::Value::Null,
                    Some(v) => {
                        let s = match v {
                            MysqlValue::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                            MysqlValue::Int(n) => n.to_string(),
                            MysqlValue::UInt(n) => n.to_string(),
                            MysqlValue::Float(n) => n.to_string(),
                            MysqlValue::Double(n) => n.to_string(),
                            other => format!("{other:?}"),
                        };
                        if let Ok(f) = s.parse::<f64>() {
                            serde_json::json!(f)
                        } else {
                            serde_json::Value::String(s)
                        }
                    }
                })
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
            let compiled = compile_delete_all_d(Dialect::Mysql, q)?;
            let _trace = super::trace::start(&compiled.sql, &compiled.params);
            with_conn(|conn| {
                let params = to_mysql_params(&compiled.params);
                let result = conn
                    .exec_iter(&compiled.sql, params)
                    .map_err(|e| my_error("mysql delete_all", &e))?;
                Ok(result.affected_rows())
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
            let compiled = compile_update_all_d(Dialect::Mysql, q, &patch)?;
            let _trace = super::trace::start(&compiled.sql, &compiled.params);
            with_conn(|conn| {
                let params = to_mysql_params(&compiled.params);
                let result = conn
                    .exec_iter(&compiled.sql, params)
                    .map_err(|e| my_error("mysql update_all", &e))?;
                Ok(result.affected_rows())
            })
        },
    )
}

fn query_docs(sql: &str, params: &[SqlBind]) -> Result<Vec<serde_json::Value>, String> {
    with_conn(|conn| {
        let params = to_mysql_params(params);
        let rows: Vec<String> = conn
            .exec(sql, params)
            .map_err(|e| my_error("mysql query", &e))?;
        rows.into_iter()
            .map(|s| serde_json::from_str(&s).map_err(|e| format!("mysql row json: {e}")))
            .collect()
    })
}

// ---------- schema ----------

pub fn ensure_table(table: &str) -> Result<(), String> {
    // Any CREATE TABLE commits an open MySQL transaction — `IF NOT EXISTS` on a
    // table that exists included — so a document write inside `transaction`
    // committed everything before it and left nothing to roll back. Inside a
    // transaction, ask first: `information_schema` reads commit nothing.
    if has_active_tx() && table_exists(table)? {
        return Ok(());
    }
    let ddl = create_table_sql_d(Dialect::Mysql, table)?;
    with_conn(|conn| {
        conn.query_drop(&ddl)
            .map_err(|e| my_error("mysql ensure_table", &e))
    })
}

pub fn drop_table(table: &str) -> Result<(), String> {
    // Tables may be gone after this: stop skipping their `ensure_table`.
    super::ensured::forget_all();
    let ddl = drop_table_sql_d(Dialect::Mysql, table)?;
    with_conn(|conn| {
        conn.query_drop(&ddl)
            .map_err(|e| my_error("mysql drop_table", &e))
    })
}

/// Create or drop the database the connection URL names.
///
/// Connects without a database selected, since the target may not exist yet.
pub fn create_or_drop_database(drop: bool) -> Result<String, String> {
    // Tables may be gone after this: stop skipping their `ensure_table`.
    super::ensured::forget_all();
    let spec = active_spec()?;
    let url = spec
        .url
        .clone()
        .ok_or_else(|| "connection has no url".to_string())?;
    let (cleaned, ssl) = super::tls::split_url(&url)?;
    let opts = Opts::from_url(&cleaned).map_err(|e| format!("invalid DATABASE_URL: {e}"))?;
    let database = opts
        .get_db_name()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "connection URL names no database".to_string())?
        .to_string();
    let quoted = Dialect::Mysql.quote_ident(&database)?;

    // Same server, no database selected.
    let server = OptsBuilder::from_opts(opts)
        .db_name(None::<String>)
        .ssl_opts(super::tls::mysql_ssl_opts(&ssl)?);
    let mut conn = connect_with_fallback(server, ssl.mode())
        .map_err(|e| format!("could not connect to the mysql server: {e}"))?;
    let sql = if drop {
        format!("DROP DATABASE IF EXISTS {quoted}")
    } else {
        format!("CREATE DATABASE IF NOT EXISTS {quoted}")
    };
    conn.query_drop(&sql).map_err(|e| {
        format!(
            "{} database {database:?}: {e}",
            if drop { "drop" } else { "create" }
        )
    })?;
    Ok(format!(
        "{} mysql database {database:?}",
        if drop {
            "dropped"
        } else {
            "created (or it already existed)"
        }
    ))
}

/// Add `delta` to a numeric JSON field **in one statement**, returning the new
/// value. See the Postgres twin for why this is not read-modify-write.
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
            Dialect::Mysql.quote_ident(field)?;
            let table_q = Dialect::Mysql.quote_ident(table)?;
            let countable = Dialect::Mysql.json_is_countable(field);
            let null = Dialect::Mysql.json_is_null("doc", field);
            // Adding to a JSON value gives a DOUBLE: a counter became `1.0`. A
            // whole number (or nothing yet) is added to as one.
            let whole = format!(
                "COALESCE(JSON_TYPE(JSON_EXTRACT(doc, '$.{field}')), 'NULL') \
                 IN ('INTEGER', 'UNSIGNED INTEGER', 'NULL')"
            );
            let update = format!(
                "UPDATE {table_q} SET doc = JSON_SET(doc, '$.{field}', \
                     IF({whole}, \
                        CAST(IF({null}, 0, CAST(JSON_EXTRACT(doc, '$.{field}') AS SIGNED)) \
                             + ? AS JSON), \
                        CAST(JSON_UNQUOTE(JSON_EXTRACT(doc, '$.{field}')) + ? AS JSON))) \
                 WHERE _key = ? AND {countable}"
            );
            // MySQL has no RETURNING, so the read-back rides the same connection —
            // still inside the statement's own atomicity for the write itself.
            let select = format!(
                "SELECT JSON_UNQUOTE(JSON_EXTRACT(doc, '$.{field}')) FROM {table_q} \
                 WHERE _key = ? AND {countable}"
            );
            with_conn(|conn| {
                conn.exec_drop(&update, (delta, delta, key))
                    .map_err(|e| my_error("mysql increment", &e))?;
                let text: Option<Option<String>> = conn
                    .exec_first(&select, (key,))
                    .map_err(|e| my_error("mysql increment read-back", &e))?;
                Ok(text.flatten().and_then(|t| super::parse_counter(&t)))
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
            Dialect::Mysql.quote_ident(field)?;
            let table_q = Dialect::Mysql.quote_ident(table)?;
            let update = Dialect::Mysql.list_op_sql(&table_q, field, op);
            // No RETURNING: the list is read back on the same connection, and
            // only if it is a list now (no row, or not a list: nothing).
            let select = Dialect::Mysql.list_read_sql(&table_q, field);
            let value = value.to_string();
            let mut params: Vec<MysqlValue> = (0..op.mysql_value_binds())
                .map(|_| MysqlValue::from(value.as_str()))
                .collect();
            params.push(MysqlValue::from(key));
            let text = with_conn(|conn| {
                conn.exec_drop(&update, params)
                    .map_err(|e| my_error("mysql list update", &e))?;
                let text: Option<Option<String>> = conn
                    .exec_first(&select, (key,))
                    .map_err(|e| my_error("mysql list read", &e))?;
                Ok(text.flatten())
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
    with_conn(|conn| {
        let rows: Vec<String> = conn
            .exec(
                "SELECT DISTINCT INDEX_NAME FROM information_schema.STATISTICS \
                 WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ?",
                (table,),
            )
            .map_err(|e| my_error("mysql list indexes", &e))?;
        Ok(rows)
    })
}

/// Column names on `table` — used to skip a generated column that already
/// exists, since MySQL has no `ADD COLUMN IF NOT EXISTS`.
fn list_column_names(table: &str) -> Result<Vec<String>, String> {
    with_conn(|conn| {
        let rows: Vec<String> = conn
            .exec(
                "SELECT COLUMN_NAME FROM information_schema.COLUMNS \
                 WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ?",
                (table,),
            )
            .map_err(|e| my_error("mysql list columns", &e))?;
        Ok(rows)
    })
}

/// Create a JSON-field index on a document table if it is absent.
///
/// MySQL cannot index a JSON extract, so each field first gets a generated
/// `STORED` column. Both steps are skipped individually when they already
/// exist — MySQL supports `IF NOT EXISTS` on neither.
pub fn ensure_doc_index(
    table: &str,
    fields: &[String],
    name: &str,
    unique: bool,
) -> Result<bool, String> {
    if list_index_names(table)?.iter().any(|n| n == name) {
        return Ok(false);
    }
    let existing_columns = list_column_names(table)?;
    let statements = super::ddl::doc_index_sql(Dialect::Mysql, table, fields, name, unique)?;
    for (field, sql) in fields.iter().zip(statements.iter()) {
        let generated = super::ddl::generated_column_name(field);
        if existing_columns.contains(&generated) {
            continue;
        }
        execute_ddl(sql)?;
    }
    // The last statement is the index itself.
    if let Some(create_index) = statements.last() {
        execute_ddl(create_index)?;
    }
    Ok(true)
}

pub fn dump_schema() -> Result<String, String> {
    let versions = migration_history()?;
    let tables: Vec<String> = with_conn(|conn| {
        let names: Vec<String> = conn
            .query("SHOW TABLES")
            .map_err(|e| my_error("mysql dump tables", &e))?;
        Ok(names)
    })?;
    let mut stmts = Vec::new();
    for table in tables {
        let create = with_conn(|conn| {
            let q = format!("SHOW CREATE TABLE `{}`", table.replace('`', "``"));
            let row: Option<(String, String)> = conn
                .query_first(q)
                .map_err(|e| my_error("mysql show create", &e))?;
            Ok(row.map(|(_, sql)| sql).unwrap_or_default())
        })?;
        if !create.is_empty() {
            stmts.push(create);
        }
    }
    Ok(super::schema_dump::format_history(
        "mysql", &versions, &stmts,
    ))
}

/// Run compiled DDL (migrations' column-table helpers).
pub fn execute_ddl(sql: &str) -> Result<(), String> {
    // Tables may be gone after this: stop skipping their `ensure_table`.
    super::ensured::forget_all();
    with_conn(|conn| conn.query_drop(sql).map_err(|e| my_error("mysql ddl", &e)))
}

/// `db.execute`: a dedicated connection, dropped afterwards, so
/// `SET FOREIGN_KEY_CHECKS=0` cannot leak into the pool.
pub fn execute_raw(sql: &str) -> Result<(), String> {
    // Tables may be gone after this: stop skipping their `ensure_table`.
    super::ensured::forget_all();
    let spec = active_spec()?;
    let url = spec
        .url
        .as_deref()
        .ok_or_else(|| format!("connection {:?}: url required for mysql", spec.name))?;
    let (builder, mode) = opts_for(url, "mysql")?;
    let mut conn =
        connect_with_fallback(builder, mode).map_err(|e| my_error("mysql execute", &e))?;
    conn.query_drop(sql)
        .map_err(|e| my_error("mysql execute", &e))
}

pub fn ensure_migrations_table() -> Result<(), String> {
    with_conn(|conn| {
        conn.query_drop(migrations_table_sql_d(Dialect::Mysql))
            .map_err(|e| my_error("mysql migrations table", &e))
    })
}

pub fn list_applied_migrations() -> Result<Vec<(String, String)>, String> {
    Ok(migration_history()?
        .into_iter()
        .map(|m| (m.version, m.name))
        .collect())
}

pub(crate) fn migration_history() -> Result<Vec<super::sql::MigrationRecord>, String> {
    use super::sql::MigrationRecord;
    // Rollback scans configured connections even when they have no files.
    // Reading their history must not install a migrations table.
    if !table_exists("_migrations")? {
        return Ok(Vec::new());
    }
    with_conn(|conn| {
        let rows: Vec<mysql::Row> = conn
            .query("SELECT * FROM `_migrations` ORDER BY version")
            .map_err(|e| my_error("mysql list migrations", &e))?;
        rows.iter()
            .map(|r| {
                let text = |key: &str| {
                    r.get_opt::<Option<String>, _>(key)
                        .transpose()
                        .map(|v| v.flatten())
                        .map_err(|e| format!("mysql migration {key}: {e}"))
                };
                Ok(MigrationRecord {
                    version: text("version")?.ok_or("missing migration version")?,
                    name: text("name")?.ok_or("missing migration name")?,
                    checksum: text("checksum")?,
                })
            })
            .collect()
    })
}

pub fn record_migration(version: &str, name: &str) -> Result<(), String> {
    ensure_migrations_table()?;
    with_conn(|conn| {
        conn.exec_drop(
            "INSERT IGNORE INTO `_migrations` (version, name) VALUES (?, ?)",
            (version, name),
        )
        .map_err(|e| my_error("mysql record migration", &e))?;
        Ok(())
    })
}

pub fn remove_migration(version: &str) -> Result<(), String> {
    ensure_migrations_table()?;
    with_conn(|conn| {
        conn.exec_drop("DELETE FROM `_migrations` WHERE version = ?", (version,))
            .map_err(|e| my_error("mysql remove migration", &e))?;
        Ok(())
    })
}

// ---------- column-aware model execution ----------

use super::introspect::{ColType, TableSchema};
use super::sql_columns_compile as cols;

/// Convert one driver row into a JSON object keyed by column name, so
/// downstream hydration matches the document path.
fn row_to_json(schema: &TableSchema, columns: &[String], row: &mysql::Row) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    let mut idx = 0usize;
    // Walk the columns the SELECT actually returned, in that order — the schema's
    // own order would misalign a projected row.
    for name in columns {
        let Some(col) = schema.column(name) else {
            continue;
        };
        let value = match col.ty {
            // Numbers arrive as text (see ColType::reads_as_text) so neither
            // backend has to match an exact SQL width.
            ColType::Int => row
                .get_opt::<Option<String>, usize>(idx)
                .and_then(Result::ok)
                .flatten()
                .and_then(|s| s.trim().parse::<i64>().ok())
                .map(|n| serde_json::json!(n))
                .unwrap_or(serde_json::Value::Null),
            ColType::Float => row
                .get_opt::<Option<String>, usize>(idx)
                .and_then(Result::ok)
                .flatten()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .map(|f| serde_json::json!(f))
                .unwrap_or(serde_json::Value::Null),
            // MySQL has no native bool: tinyint(1) arrives as 0/1.
            ColType::Bool => row
                .get_opt::<Option<i64>, usize>(idx)
                .and_then(Result::ok)
                .flatten()
                .map(|n| serde_json::json!(n != 0))
                .unwrap_or(serde_json::Value::Null),
            ColType::Json => row
                .get_opt::<Option<String>, usize>(idx)
                .and_then(Result::ok)
                .flatten()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or(serde_json::Value::Null),
            _ => row
                .get_opt::<Option<String>, usize>(idx)
                .and_then(Result::ok)
                .flatten()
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

/// MySQL renders DATETIME as `2026-08-11 10:00:00`; re-emit the RFC 3339 form
/// Soli's DateTime parses. MySQL stores no offset, so UTC is assumed — the
/// documented convention for column-aware models.
fn normalize_text(ty: ColType, raw: &str) -> String {
    if ty != ColType::DateTime {
        return raw.to_string();
    }
    let mut out = raw.replacen(' ', "T", 1);
    if !out.ends_with('Z') && !out.contains('+') {
        out.push('Z');
    }
    out
}

/// Re-read a row by primary key on the connection already held, so an insert or
/// update can return the stored row (MySQL has no RETURNING).
fn read_back(
    conn: &mut MyConn,
    schema: &TableSchema,
    pk: &serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    let compiled = cols::compile_get_cols(Dialect::Mysql, schema, pk)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    let params = to_mysql_params(&compiled.params);
    let row: Option<mysql::Row> = conn
        .exec_first(&compiled.sql, params)
        .map_err(|e| my_error("mysql column read-back", &e))?;
    let columns = cols::selected_columns(schema, &None)?;
    Ok(row.map(|r| row_to_json(schema, &columns, &r)))
}

pub fn col_get(
    schema: &std::sync::Arc<TableSchema>,
    pk: &serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    with_conn(|conn| read_back(conn, schema, pk))
}

pub fn col_insert(
    schema: &std::sync::Arc<TableSchema>,
    doc: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let compiled = cols::compile_insert_cols(Dialect::Mysql, schema, doc)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|conn| {
        let params = to_mysql_params(&compiled.params);
        conn.exec_drop(&compiled.sql, params)
            .map_err(|e| my_error("mysql column insert", &e))?;
        // A generated key comes from LAST_INSERT_ID(); an explicit one is
        // whatever the caller supplied. Both must read back on THIS connection.
        let key = if schema.pk_auto && doc.get(&schema.pk).is_none_or(|v| v.is_null()) {
            serde_json::json!(conn.last_insert_id())
        } else {
            doc.get(&schema.pk)
                .cloned()
                .unwrap_or(serde_json::Value::Null)
        };
        read_back(conn, schema, &key)?.ok_or_else(|| {
            format!(
                "mysql column insert: row missing after write in {:?}",
                schema.table
            )
        })
    })
}

pub fn col_update(
    schema: &std::sync::Arc<TableSchema>,
    pk: &serde_json::Value,
    patch: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let compiled = cols::compile_update_cols(Dialect::Mysql, schema, pk, patch)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|conn| {
        let params = to_mysql_params(&compiled.params);
        conn.exec_drop(&compiled.sql, params)
            .map_err(|e| my_error("mysql column update", &e))?;
        // Read back rather than trusting affected_rows: MySQL reports 0 for a
        // no-op update, which would look like a missing row.
        read_back(conn, schema, pk)?
            .ok_or_else(|| format!("no row in {:?} with {} = {}", schema.table, schema.pk, pk))
    })
}

pub fn col_delete(
    schema: &std::sync::Arc<TableSchema>,
    pk: &serde_json::Value,
) -> Result<bool, String> {
    let compiled = cols::compile_delete_cols(Dialect::Mysql, schema, pk)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|conn| {
        let params = to_mysql_params(&compiled.params);
        conn.exec_drop(&compiled.sql, params)
            .map_err(|e| my_error("mysql column delete", &e))?;
        Ok(conn.affected_rows() > 0)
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
    let (sql, params) = cols::compile_increment_col(Dialect::Mysql, schema, pk, column, delta)?;
    // No RETURNING on MySQL: read back on the same connection.
    let read_back = cols::compile_read_column(Dialect::Mysql, schema, pk, column)?;
    with_conn(|conn| {
        conn.exec_drop(&sql, to_mysql_params(&params))
            .map_err(|e| my_error("mysql column increment", &e))?;
        let text: Option<Option<String>> = conn
            .exec_first(&read_back.sql, to_mysql_params(&read_back.params))
            .map_err(|e| my_error("mysql column increment read-back", &e))?;
        Ok(text.flatten().and_then(|t| super::parse_counter(&t)))
    })
}

/// Grouped aggregation over real columns.
pub fn col_group_by(
    q: &cols::ColumnQuery,
    group_fields: &[String],
    aggs: &[GroupAgg],
) -> Result<Vec<serde_json::Value>, String> {
    let compiled = cols::compile_group_by_cols(Dialect::Mysql, q, group_fields, aggs)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    let names = super::columns::group_result_names(group_fields, aggs);
    let numeric = super::columns::group_key_numeric_flags(&q.schema, group_fields);
    with_conn(|conn| {
        let rows: Vec<mysql::Row> = conn
            .exec(&compiled.sql, to_mysql_params(&compiled.params))
            .map_err(|e| my_error("mysql column group_by", &e))?;
        Ok(rows
            .iter()
            .map(|row| {
                let texts: Vec<Option<String>> = (0..names.len())
                    .map(|i| {
                        row.get_opt::<Option<String>, usize>(i)
                            .and_then(Result::ok)
                            .flatten()
                    })
                    .collect();
                super::columns::group_row_to_json(&names, &texts, group_fields.len(), &numeric)
            })
            .collect())
    })
}

pub fn col_delete_all(q: &cols::ColumnQuery) -> Result<u64, String> {
    let compiled = cols::compile_delete_all_cols(Dialect::Mysql, q)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|conn| {
        let result = conn
            .exec_iter(&compiled.sql, to_mysql_params(&compiled.params))
            .map_err(|e| my_error("mysql column delete_all", &e))?;
        Ok(result.affected_rows())
    })
}

pub fn col_update_all(q: &cols::ColumnQuery, patch: &serde_json::Value) -> Result<u64, String> {
    let compiled = cols::compile_update_all_cols(Dialect::Mysql, q, patch)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|conn| {
        let result = conn
            .exec_iter(&compiled.sql, to_mysql_params(&compiled.params))
            .map_err(|e| my_error("mysql column update_all", &e))?;
        Ok(result.affected_rows())
    })
}

/// Run a caller-supplied `SELECT` and return its rows as JSON. See the Postgres
/// twin for the single-`doc`-column convention.
pub fn query_raw(sql: &str, params: &[SqlBind]) -> Result<Vec<serde_json::Value>, String> {
    let _trace = super::trace::start(sql, params);
    with_conn(|conn| {
        let rows: Vec<mysql::Row> = conn
            .exec(sql, to_mysql_params(params))
            .map_err(|e| my_error("mysql raw query", &e))?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let names: Vec<String> = row
                .columns_ref()
                .iter()
                .map(|c| c.name_str().to_string())
                .collect();
            if names.len() == 1 && names[0] == "doc" {
                let text: Option<String> = row
                    .get_opt::<Option<String>, usize>(0)
                    .and_then(Result::ok)
                    .flatten();
                out.push(match text {
                    Some(t) => serde_json::from_str(&t).unwrap_or(serde_json::Value::Null),
                    None => serde_json::Value::Null,
                });
                continue;
            }
            let mut map = serde_json::Map::new();
            for (index, name) in names.iter().enumerate() {
                let cell = row.as_ref(index).unwrap_or(&mysql::Value::NULL);
                let is_date = row.columns_ref()[index].column_type()
                    == mysql::consts::ColumnType::MYSQL_TYPE_DATE;
                map.insert(name.clone(), raw_value(cell, is_date));
            }
            out.push(serde_json::Value::Object(map));
        }
        Ok(out)
    })
}

/// One cell of a raw query. A prepared statement answers numbers, dates and
/// times typed, and the driver refuses to read those as text.
fn raw_value(cell: &mysql::Value, is_date: bool) -> serde_json::Value {
    use mysql::Value;
    use serde_json::json;
    let fraction = |micros: u32| match micros {
        0 => String::new(),
        _ => format!(".{micros:06}"),
    };
    match cell {
        Value::NULL => serde_json::Value::Null,
        Value::Int(n) => json!(n),
        Value::UInt(n) => json!(n),
        // Through its shortest text: 0.1 widened to eight bytes is
        // 0.10000000149011612.
        Value::Float(f) => json!(f.to_string().parse::<f64>().unwrap_or(f64::from(*f))),
        Value::Double(f) => json!(f),
        Value::Date(year, month, day, ..) if is_date => {
            json!(format!("{year:04}-{month:02}-{day:02}"))
        }
        Value::Date(year, month, day, hour, minute, second, micros) => json!(normalize_text(
            ColType::DateTime,
            &format!(
                "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}{}",
                fraction(*micros)
            )
        )),
        Value::Time(negative, days, hours, minutes, seconds, micros) => json!(format!(
            "{}{:02}:{minutes:02}:{seconds:02}{}",
            if *negative { "-" } else { "" },
            days * 24 + u32::from(*hours),
            fraction(*micros)
        )),
        Value::Bytes(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => super::raw_cell(Some(text.to_string())),
            // ignored: a blob has no JSON form. Its size, as on SQLite.
            Err(_) => json!(format!("<blob {} bytes>", bytes.len())),
        },
    }
}

pub fn col_select(q: &cols::ColumnQuery) -> Result<Vec<serde_json::Value>, String> {
    let compiled = cols::compile_select_cols(Dialect::Mysql, q)?;
    let columns = cols::selected_columns(&q.schema, &q.select_fields)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|conn| {
        let params = to_mysql_params(&compiled.params);
        let rows: Vec<mysql::Row> = conn
            .exec(&compiled.sql, params)
            .map_err(|e| my_error("mysql column select", &e))?;
        Ok(rows
            .iter()
            .map(|r| row_to_json(&q.schema, &columns, r))
            .collect())
    })
}

pub fn col_count(q: &cols::ColumnQuery) -> Result<i64, String> {
    let compiled = cols::compile_count_cols(Dialect::Mysql, q)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|conn| {
        let params = to_mysql_params(&compiled.params);
        let n: Option<i64> = conn
            .exec_first(&compiled.sql, params)
            .map_err(|e| my_error("mysql column count", &e))?;
        Ok(n.unwrap_or(0))
    })
}

pub fn col_exists(q: &cols::ColumnQuery) -> Result<bool, String> {
    let compiled = cols::compile_exists_cols(Dialect::Mysql, q)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|conn| {
        let params = to_mysql_params(&compiled.params);
        let hit: Option<i64> = conn
            .exec_first(&compiled.sql, params)
            .map_err(|e| my_error("mysql column exists", &e))?;
        Ok(hit.is_some())
    })
}

pub fn col_aggregate(
    q: &cols::ColumnQuery,
    func: SqlAgg,
    field: &str,
) -> Result<serde_json::Value, String> {
    let compiled = cols::compile_aggregate_cols(Dialect::Mysql, q, func, field)?;
    let _trace = super::trace::start(&compiled.sql, &compiled.params);
    with_conn(|conn| {
        let params = to_mysql_params(&compiled.params);
        if func == SqlAgg::Count {
            let n: Option<i64> = conn
                .exec_first(&compiled.sql, params)
                .map_err(|e| my_error("mysql column aggregate", &e))?;
            return Ok(serde_json::json!(n.unwrap_or(0)));
        }
        let raw: Option<Option<String>> = conn
            .exec_first(&compiled.sql, params)
            .map_err(|e| my_error("mysql column aggregate", &e))?;
        Ok(super::columns::parse_agg_text(raw.flatten()))
    })
}

// ---------- column-aware model introspection ----------

/// Read the shape of an existing table for column mode. `COLUMN_TYPE` is
/// carried alongside `DATA_TYPE` because only the former distinguishes
/// `tinyint(1)` (the MySQL bool convention) from a wider tinyint, and shows
/// `unsigned`.
pub fn introspect_table(table: &str) -> Result<super::introspect::RawColumns, String> {
    with_conn(|conn| {
        let rows: Vec<(String, String, String, String, String, String)> = conn
            .exec(
                "SELECT COLUMN_NAME, DATA_TYPE, COLUMN_TYPE, IS_NULLABLE, \
                        COALESCE(COLUMN_KEY, ''), COALESCE(EXTRA, '') \
                 FROM information_schema.COLUMNS \
                 WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? \
                 ORDER BY ORDINAL_POSITION",
                (table,),
            )
            .map_err(|e| my_error("mysql introspect columns", &e))?;

        let mut columns = Vec::with_capacity(rows.len());
        let mut pk = Vec::new();
        for (name, data_type, column_type, nullable, key, extra) in rows {
            if key.eq_ignore_ascii_case("PRI") {
                pk.push(name.clone());
            }
            let is_auto = extra.to_ascii_lowercase().contains("auto_increment");
            columns.push((
                name,
                data_type,
                column_type,
                nullable.eq_ignore_ascii_case("YES"),
                is_auto,
            ));
        }

        Ok(super::introspect::RawColumns { columns, pk })
    })
}

// ---------- Soli job engine ----------

/// Atomically claim up to `batch` due jobs from `_jobs` for the Soli job
/// engine. MySQL forbids self-referencing subqueries in UPDATE, so this uses
/// the token-claim pattern: one atomic `UPDATE … ORDER BY … LIMIT n` stamps a
/// unique claim token into `locked_by`, then a SELECT retrieves exactly the
/// rows this call won. The lease-reclaim clause recovers jobs whose worker
/// died holding a lease.
pub fn claim_jobs(
    now_iso: &str,
    worker_id: &str,
    locked_until_iso: &str,
    batch: usize,
) -> Result<Vec<serde_json::Value>, String> {
    super::ensured::read_with_table("_jobs", has_active_tx(), table_exists, Vec::new, || {
        let token = format!("{}#{}", worker_id, uuid::Uuid::new_v4());
        let update = "UPDATE `_jobs` SET doc = JSON_SET(doc, \
                              '$.state', 'running', '$.locked_by', ?, '$.locked_until', ?, \
                              '$.attempts', COALESCE(JSON_EXTRACT(doc, '$.attempts'), 0) + 1) \
                          WHERE ((JSON_UNQUOTE(JSON_EXTRACT(doc, '$.state')) IN ('pending','scheduled','failed') \
                                  AND JSON_UNQUOTE(JSON_EXTRACT(doc, '$.run_at')) <= ?) \
                             OR (JSON_UNQUOTE(JSON_EXTRACT(doc, '$.state')) = 'running' \
                                 AND JSON_UNQUOTE(JSON_EXTRACT(doc, '$.locked_until')) < ?)) \
                          ORDER BY COALESCE(JSON_EXTRACT(doc, '$.priority'), 0) DESC, \
                                   JSON_UNQUOTE(JSON_EXTRACT(doc, '$.run_at')) ASC \
                          LIMIT ?";
        with_conn(|conn| {
            conn.exec_drop(
                update,
                (&token, locked_until_iso, now_iso, now_iso, batch as u64),
            )
            .map_err(|e| my_error("mysql claim_jobs", &e))?;
            let rows: Vec<String> = conn
                .exec(
                    "SELECT doc FROM `_jobs` \
                         WHERE JSON_UNQUOTE(JSON_EXTRACT(doc, '$.locked_by')) = ?",
                    (&token,),
                )
                .map_err(|e| my_error("mysql claim_jobs select", &e))?;
            rows.into_iter()
                .map(|s| {
                    serde_json::from_str(&s).map_err(|e| format!("mysql claim_jobs json: {e}"))
                })
                .collect()
        })
    })
}

/// Compare-and-swap a cron slot: merge `patch` into the `_cron_jobs` row only
/// when its stored `next_run_at` still equals `expected_next_run_at`. Returns
/// true when this process won the slot.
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
            let patch_str = patch.to_string();
            with_conn(|conn| {
                let affected = conn
                    .exec_iter(
                        "UPDATE `_cron_jobs` \
                         SET doc = JSON_MERGE_PATCH(doc, CAST(? AS JSON)) \
                         WHERE _key = ? AND JSON_UNQUOTE(JSON_EXTRACT(doc, '$.next_run_at')) = ? \
                         AND COALESCE(JSON_UNQUOTE(JSON_EXTRACT(doc, '$.enabled')), 'true') <> 'false'",
                        (&patch_str, key, expected_next_run_at),
                    )
                    .map_err(|e| my_error("mysql claim_cron_slot", &e))?
                    .affected_rows();
                Ok(affected == 1)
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
    if allowed.is_empty() {
        return Ok(false);
    }
    super::ensured::read_with_table(
        "_jobs",
        has_active_tx(),
        table_exists,
        || false,
        || {
            let marks = vec!["?"; allowed.len()].join(", ");
            let sql = format!(
                "UPDATE `_jobs` SET doc = JSON_MERGE_PATCH(doc, CAST(? AS JSON)) \
             WHERE _key = ? AND JSON_UNQUOTE(JSON_EXTRACT(doc, '$.{field}')) IN ({marks})"
            );
            let mut params: Vec<mysql::Value> = vec![patch.to_string().into(), key.into()];
            params.extend(allowed.iter().map(|s| mysql::Value::from(*s)));
            with_conn(|conn| {
                let affected = conn
                    .exec_iter(sql.as_str(), mysql::Params::Positional(params))
                    .map_err(|e| my_error("mysql update_job_if", &e))?
                    .affected_rows();
                Ok(affected == 1)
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

fn table_exists(table: &str) -> Result<bool, String> {
    with_conn(|conn| {
        let n: Option<i64> = conn
            .exec_first(
                "SELECT COUNT(*) FROM information_schema.tables \
                 WHERE table_schema = DATABASE() AND table_name = ?",
                (table,),
            )
            .map_err(|e| my_error("mysql table_exists", &e))?;
        Ok(n.unwrap_or(0) > 0)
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

#[cfg(test)]
mod integration_tests {
    use super::*;

    fn with_mysql(f: impl FnOnce()) {
        // Cross-module lock: the registry override is process-global, so all
        // override-installing test modules must serialize on the same mutex.
        let _g = crate::registry::registry_test_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let url = match crate::platform::env::var("MYSQL_URL")
            .or_else(|_| crate::platform::env::var("DATABASE_URL"))
        {
            Ok(u) if u.starts_with("mysql") => u,
            _ => {
                crate::skip_unless_required("no MYSQL_URL / mysql DATABASE_URL is set");
                return;
            }
        };
        // Probe through the same path the pool uses, so a TLS misconfiguration
        // shows up here rather than as a mystery failure inside a test body.
        if pool_opts_for(&url, "primary")
            .and_then(|b| mysql::Pool::new(b).map_err(|e| e.to_string()))
            .is_err()
        {
            crate::skip_unless_required(&format!("mysql not reachable at {url}"));
            return;
        }
        use crate::registry::{
            clear_registry_override, set_registry_for_tests, ConnectionRegistry, ConnectionSpec,
        };
        use crate::Adapter;
        use std::collections::HashMap;
        let mut connections = HashMap::new();
        connections.insert(
            "primary".into(),
            ConnectionSpec {
                name: "primary".into(),
                adapter: Adapter::Mysql,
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
        set_registry_for_tests(ConnectionRegistry {
            default: "primary".into(),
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

    #[test]
    fn crud_roundtrip_when_mysql_available() {
        with_mysql(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("mysql pool: {e}"));
                return;
            }
            let table = "soli_mysql_crud_test";
            let _ = drop_table(table);
            if let Err(e) = ensure_table(table) {
                crate::skip_unless_required(&format!("mysql ensure_table: {e}"));
                return;
            }
            let doc = serde_json::json!({"_key": "k1", "name": "Ada", "status": "up"});
            let inserted = insert(table, Some("k1"), doc).expect("insert");
            assert_eq!(inserted["name"], "Ada");
            let patched =
                update(table, "k1", serde_json::json!({"status": "late"}), true).expect("merge");
            assert_eq!(patched["status"], "late");
            assert_eq!(patched["name"], "Ada");
            delete(table, "k1").expect("delete");
            assert!(get(table, "k1").unwrap().is_none());
            let _ = drop_table(table);
        });
    }

    /// A numeric document field sorts as a number, strings keep their text
    /// order — `ORDER BY JSON_UNQUOTE(…)` used to put "10" before "9".
    #[test]
    fn raw_queries_read_every_type_when_mysql_available() {
        with_mysql(|| {
            let rows = query_raw(
                "SELECT 7 AS n, 2.5e0 AS f, CAST(19.90 AS DECIMAL(8, 2)) AS d, \
                 'abc' AS s, NULL AS nothing, DATE '2026-08-11' AS day, \
                 TIMESTAMP '2026-08-11 10:00:00' AS at",
                &[],
            )
            .expect("raw query");
            assert_eq!(
                rows,
                [serde_json::json!({
                    "n": 7, "f": 2.5, "d": 19.9, "s": "abc", "nothing": null,
                    "day": "2026-08-11", "at": "2026-08-11T10:00:00Z",
                })]
            );
        });
    }

    #[test]
    fn order_sorts_numbers_as_numbers_when_mysql_available() {
        use super::super::sql_compile::SoftDeleteMode;
        use std::collections::BTreeMap;
        with_mysql(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("mysql pool: {e}"));
                return;
            }
            let table = "soli_mysql_order_test";
            let _ = drop_table(table);
            for (key, n, name) in [("a", 9, "pear"), ("b", 10, "apple"), ("c", 2, "fig")] {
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
            assert_eq!(order("name", false), "bca");
            let _ = drop_table(table);
        });
    }

    #[test]
    fn column_mode_sorts_numbers_as_numbers_when_mysql_available() {
        with_mysql(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("mysql pool: {e}"));
                return;
            }
            assert_eq!(super::super::columns::numbers_sort_as_numbers(), Ok(()));
        });
    }

    /// A write inside a transaction must not commit it: MySQL commits before
    /// any CREATE TABLE, so the table check has to come first.
    #[test]
    fn rollback_undoes_a_write_inside_a_transaction_when_mysql_available() {
        with_mysql(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("mysql pool: {e}"));
                return;
            }
            let table = "soli_mysql_tx_test";
            let _ = drop_table(table);
            insert(table, Some("before"), serde_json::json!({"n": 1})).unwrap();
            begin_transaction(None).unwrap();
            insert(table, Some("inside"), serde_json::json!({"n": 2})).unwrap();
            rollback_transaction().unwrap();
            assert!(get(table, "before").unwrap().is_some());
            assert!(
                get(table, "inside").unwrap().is_none(),
                "the rollback kept the row"
            );
            let _ = drop_table(table);
        });
    }

    #[test]
    fn aggregate_and_bulk_when_mysql_available() {
        use super::super::sql_compile::SoftDeleteMode;
        use std::collections::BTreeMap;
        with_mysql(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("mysql pool: {e}"));
                return;
            }
            let table = "soli_mysql_agg_test";
            let _ = drop_table(table);
            if let Err(e) = ensure_table(table) {
                crate::skip_unless_required(&format!("mysql ensure_table: {e}"));
                return;
            }
            insert(
                table,
                Some("a"),
                serde_json::json!({"_key": "a", "amount": 10, "status": "open"}),
            )
            .unwrap();
            insert(
                table,
                Some("b"),
                serde_json::json!({"_key": "b", "amount": 5, "status": "open"}),
            )
            .unwrap();
            insert(
                table,
                Some("c"),
                serde_json::json!({"_key": "c", "amount": 99, "status": "closed"}),
            )
            .unwrap();
            let mut eq = BTreeMap::new();
            eq.insert("status".into(), serde_json::json!("open"));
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
                limit: None,
                offset: None,
            };
            let sum = aggregate(&q, SqlAgg::Sum, "amount").expect("sum");
            assert_eq!(sum.as_f64().unwrap_or(0.0), 15.0);
            let n = update_all(&q, serde_json::json!({"tag": "x"})).expect("update_all");
            assert_eq!(n, 2);
            let deleted = delete_all(&q).expect("delete_all");
            assert_eq!(deleted, 2);
            assert!(get(table, "c").unwrap().is_some());
            let _ = drop_table(table);
        });
    }

    /// The point of the whole TLS path: `ssl-mode=REQUIRED` must produce a
    /// connection the server itself reports as encrypted.
    ///
    /// A server built without TLS has no cipher to report, and `REQUIRED` fails
    /// there by design — that is the assertion in the other arm.
    #[test]
    fn required_mode_actually_encrypts_the_connection_when_mysql_available() {
        let Ok(url) = crate::platform::env::var("MYSQL_URL")
            .or_else(|_| crate::platform::env::var("DATABASE_URL"))
        else {
            crate::skip_unless_required("no MYSQL_URL / mysql DATABASE_URL is set");
            return;
        };
        if !url.starts_with("mysql") {
            crate::skip_unless_required("DATABASE_URL names another adapter");
            return;
        }
        // Reachability first: a refused connection is a skip, not a TLS verdict.
        let (cleartext, _) = opts_for(&url, "primary").expect("opts");
        if mysql::Conn::new(cleartext.ssl_opts(None)).is_err() {
            crate::skip_unless_required(&format!("mysql not reachable at {url}"));
            return;
        }
        let separator = if url.contains('?') { "&" } else { "?" };
        let secured = format!("{url}{separator}ssl-mode=REQUIRED");
        let (builder, mode) = opts_for(&secured, "primary").expect("opts");
        assert!(!mode.may_fall_back(), "REQUIRED must never downgrade");
        match connect_with_fallback(builder, mode) {
            Ok(mut conn) => {
                let cipher: Option<(String, String)> = conn
                    .query_first("SHOW SESSION STATUS LIKE 'Ssl_cipher'")
                    .expect("status");
                let (_, cipher) = cipher.expect("Ssl_cipher status row");
                assert!(
                    !cipher.is_empty(),
                    "REQUIRED connected but the session reports no cipher"
                );
            }
            Err(e) => {
                // Only acceptable outcome for a server with TLS switched off.
                let text = e.to_string();
                assert!(
                    text.to_lowercase().contains("ssl") || text.to_lowercase().contains("tls"),
                    "REQUIRED failed for a non-TLS reason: {text}"
                );
            }
        }
    }

    /// `prefer` is the default, so a server that refuses TLS must still be
    /// reachable — silently, in cleartext, the way the MySQL client behaves.
    #[test]
    fn prefer_still_connects_when_mysql_available() {
        with_mysql(|| {
            assert!(ensure_connected().is_ok(), "prefer must connect");
        });
    }

    #[test]
    fn migrations_when_mysql_available() {
        with_mysql(|| {
            if let Err(e) = ensure_connected() {
                crate::skip_unless_required(&format!("mysql pool: {e}"));
                return;
            }
            if let Err(e) = ensure_migrations_table() {
                crate::skip_unless_required(&format!("mysql migrations table: {e}"));
                return;
            }
            let _ = remove_migration("20990101000001");
            record_migration("20990101000001", "mysql_test").expect("record");
            let applied = list_applied_migrations().expect("list");
            assert!(applied.iter().any(|(v, _)| v == "20990101000001"));
            remove_migration("20990101000001").expect("remove");
        });
    }
}

/// Read replicas (`db::roles`) on MySQL — the twin of the Postgres test, with
/// a second database on the same server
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
            adapter: crate::Adapter::Mysql,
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
        let url = match crate::platform::env::var("MYSQL_URL")
            .or_else(|_| crate::platform::env::var("DATABASE_URL"))
        {
            Ok(u) if u.starts_with("mysql") => u,
            _ => {
                crate::skip_unless_required("no MYSQL_URL / mysql DATABASE_URL is set");
                return;
            }
        };
        let admin = pool_opts_for(&url, "primary")
            .and_then(|b| mysql::Pool::new(b).map_err(|e| e.to_string()))
            .and_then(|pool| pool.get_conn().map_err(|e| e.to_string()));
        let mut admin = match admin {
            Ok(conn) => conn,
            Err(e) => {
                crate::skip_unless_required(&format!("mysql not reachable at {url}: {e}"));
                return;
            }
        };
        let (head, tail) = url.rsplit_once('/').expect("a database in the URL");
        let (database, query) = match tail.split_once('?') {
            Some((db, q)) => (db, format!("?{q}")),
            None => (tail, String::new()),
        };
        let replica_db = format!("{database}_replica");
        let replica_url = format!("{head}/{replica_db}{query}");
        admin
            .query_drop(format!("CREATE DATABASE IF NOT EXISTS `{replica_db}`"))
            .expect("create the stand-in replica database");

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
mod rows_matched_tests {
    use super::rows_matched;

    /// What the server says of an UPDATE: matched, whether or not changed.
    #[test]
    fn reads_the_matched_count_and_nothing_else() {
        assert_eq!(
            rows_matched("Rows matched: 1  Changed: 0  Warnings: 0"),
            Some(1)
        );
        assert_eq!(
            rows_matched("Rows matched: 0  Changed: 0  Warnings: 0"),
            Some(0)
        );
        assert_eq!(
            rows_matched("Rows matched: 12  Changed: 3  Warnings: 1"),
            Some(12)
        );
        // No such line (an INSERT, an empty answer): not a count of zero.
        assert_eq!(rows_matched(""), None);
        assert_eq!(rows_matched("Records: 3  Duplicates: 0  Warnings: 0"), None);
    }
}

#[cfg(test)]
mod raw_value_tests {
    use super::raw_value;
    use mysql::Value;
    use serde_json::json;

    /// What a prepared statement answers, typed: every one but `Bytes` was
    /// read as null.
    #[test]
    fn every_kind_of_cell_has_a_value() {
        for (cell, expected) in [
            (Value::NULL, serde_json::Value::Null),
            (Value::Int(-7), json!(-7)),
            (Value::UInt(7), json!(7)),
            (Value::Float(0.1), json!(0.1)),
            (Value::Double(2.5), json!(2.5)),
            (Value::Bytes(b"abc".to_vec()), json!("abc")),
            // DECIMAL travels as text.
            (Value::Bytes(b"19.90".to_vec()), json!(19.9)),
            (Value::Bytes(vec![0, 255]), json!("<blob 2 bytes>")),
            (
                Value::Date(2026, 8, 11, 10, 0, 0, 0),
                json!("2026-08-11T10:00:00Z"),
            ),
            (
                Value::Date(2026, 8, 11, 10, 0, 0, 250_000),
                json!("2026-08-11T10:00:00.250000Z"),
            ),
            (Value::Time(true, 1, 2, 3, 4, 0), json!("-26:03:04")),
        ] {
            assert_eq!(raw_value(&cell, false), expected, "{cell:?}");
        }
        assert_eq!(
            raw_value(&Value::Date(2026, 8, 11, 0, 0, 0, 0), true),
            json!("2026-08-11")
        );
    }
}
