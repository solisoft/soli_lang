//! Cloudflare D1 backend: the SQLite document model, through a Worker's binding.
//!
//! D1 is SQLite, so the SQL is the SQLite adapter's: the same `sql_compile`
//! generators in [`Dialect::Sqlite`], the same `_key` + JSON `doc` tables. What
//! differs is the connection. There is none to open: each statement goes to the
//! Worker's D1 binding (`env.DB.prepare(sql).bind(...).all()`), and every one is
//! a network round trip — so writes use `RETURNING doc` instead of reading the
//! row back, one statement instead of two.
//!
//! Statements reach D1 through a [`D1Executor`]. On the edge build it is the
//! host's `soli_d1` import, which the stack suspends on like any `fetch`
//! (`platform::jspi`). Natively there is no binding to call; tests install an
//! executor backed by a real SQLite, so the SQL sent to D1 is SQL that ran.
//!
//! D1 has no interactive transactions (only batches), so `transaction` is
//! refused, and neither the job engine's row claims nor column-aware tables
//! are supported yet.
//!
//! The same adapter reaches the SQLite storage of a Durable Object: a url
//! `do://SITES/acme` names the Durable Object binding and the object, and the
//! host sends each statement to that object (the runtime's `SoliSqlObject`)
//! instead of to a D1 binding. The SQL is the same SQLite; what changes is
//! that an object is created by naming it, so `do://SITES/{tenant}` gives
//! every tenant a database of its own with nothing to declare per tenant.

use super::introspect::TableSchema;
use super::registry::active_spec;
use super::sql_columns_compile as cols;
use super::sql_compile::{
    compile_aggregate_d, compile_count_d, compile_delete_all_d, compile_exists_d,
    compile_extreme_d, compile_group_by_d, compile_insert_many_d, compile_select_by_keys_d,
    compile_select_d, compile_select_json_text_in_d, compile_update_all_d, create_table_sql_d,
    drop_table_sql_d, migrations_table_sql_d, Dialect, GroupAgg, ListQuery, SqlAgg, SqlBind,
};
use std::sync::{Arc, RwLock};

/// What one statement returned: D1's `.all()`, flattened to positional rows.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct D1Rows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<serde_json::Value>>,
    /// Rows written (D1's `meta.changes`).
    pub changes: u64,
}

/// One statement of a batch, as [`D1Executor::run`] takes it.
#[derive(Debug, Clone, PartialEq)]
pub struct D1Statement {
    pub sql: String,
    pub params: Vec<serde_json::Value>,
}

/// How a statement reaches D1. `params` are what D1's `bind()` takes: strings,
/// numbers and null.
pub trait D1Executor: Send + Sync {
    fn run(&self, binding: &str, sql: &str, params: &[serde_json::Value])
        -> Result<D1Rows, String>;

    /// Run `statements` in one round trip — D1's `batch()` — with one result
    /// each, in order. D1 runs a batch as one transaction, so a statement that
    /// fails fails the batch: that is the `Err`. The default runs them one by
    /// one, which is what an executor without batches can do.
    fn batch(&self, binding: &str, statements: &[D1Statement]) -> Result<Vec<D1Rows>, String> {
        statements
            .iter()
            .map(|s| self.run(binding, &s.sql, &s.params))
            .collect()
    }
}

static EXECUTOR: RwLock<Option<Arc<dyn D1Executor>>> = RwLock::new(None);

/// Route D1 statements through `executor` (tests; a native D1 client later).
pub fn set_executor(executor: Arc<dyn D1Executor>) {
    *EXECUTOR.write().unwrap_or_else(|e| e.into_inner()) = Some(executor);
}

fn executor() -> Result<Arc<dyn D1Executor>, String> {
    if let Some(executor) = EXECUTOR.read().unwrap_or_else(|e| e.into_inner()).clone() {
        return Ok(executor);
    }
    #[cfg(target_arch = "wasm32")]
    {
        Ok(Arc::new(host::Binding))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Err(
            "a D1 database is reached through a Cloudflare Worker's binding: \
             run the app with `soli edge build` and `wrangler`"
                .to_string(),
        )
    }
}

/// What the active connection's statements go to, as the host reads it: a D1
/// binding (`d1://DB`, or plain `DB`, comes back as `DB`) or a Durable Object
/// (`do://SITES/acme` comes back whole).
fn binding() -> Result<String, String> {
    let spec = active_spec()?;
    let url = spec.url.as_deref().unwrap_or("d1://DB");
    let is_binding = |name: &str| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    if let Some(target) = url.strip_prefix("do://") {
        // The object's name reaches `idFromName`: held to what a tenant key
        // may be, so a url filled from a request cannot name anything odd.
        let object_ok = |name: &str| {
            !name.is_empty()
                && name.len() <= 128
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        };
        return match target.trim_end_matches('/').split_once('/') {
            Some((binding, object)) if is_binding(binding) && object_ok(object) => {
                Ok(format!("do://{binding}/{object}"))
            }
            _ => Err(format!(
                "connection {:?}: a Durable Object url names the binding and the object, \
                 like do://SITES/acme or do://SITES/{{tenant}} (got {url:?})",
                spec.name
            )),
        };
    }
    let name = url.strip_prefix("d1://").unwrap_or(url).trim_matches('/');
    if !is_binding(name) {
        return Err(format!(
            "connection {:?}: a D1 url names the Worker binding, like d1://DB (got {url:?})",
            spec.name
        ));
    }
    Ok(name.to_string())
}

/// D1 refuses a statement with more than 100 bound parameters, where SQLite
/// takes 32,766: multi-row writes and key lists go in chunks under it.
const MAX_PARAMS: usize = 100;

fn bind_value(bind: &SqlBind) -> serde_json::Value {
    match bind {
        SqlBind::Text(s) => serde_json::Value::String(s.clone()),
        SqlBind::I64(n) => serde_json::json!(n),
        SqlBind::F64(f) => serde_json::json!(f),
        // SQLite has no boolean type; 0/1 is the documented representation.
        SqlBind::Bool(b) => serde_json::json!(i64::from(*b)),
        SqlBind::Json(j) => serde_json::Value::String(j.to_string()),
    }
}

/// Run one statement on the active connection's binding — or, while reads are
/// being coalesced, note it or answer it from the batch (see [`coalesce`]).
fn exec(context: &str, sql: &str, params: &[SqlBind]) -> Result<D1Rows, String> {
    let bound: Vec<serde_json::Value> = params.iter().map(bind_value).collect();
    let binding = binding()?;
    if let Some(rows) = COALESCING.with(|c| c.borrow_mut().answer(&binding, sql, &bound)) {
        return Ok(rows);
    }
    let _trace = super::trace::start(sql, params);
    executor()?
        .run(&binding, sql, &bound)
        .map_err(|e| format!("d1 {context}: {e}"))
}

// ---------- coalesced reads ----------

/// Where [`coalesce`] is: noting the statements reads send, or answering them
/// from the batch that ran them.
enum Coalescing {
    Off,
    Record(Vec<(String, D1Statement)>),
    Replay(Vec<(String, D1Statement, D1Rows)>),
}

impl Coalescing {
    /// What `exec` answers instead of asking D1, if anything. Recording notes a
    /// SELECT and answers empty, and answers anything else without running it:
    /// that pass's results are thrown away. Replaying hands out each batched
    /// result once; a statement the batch did not run goes to D1.
    fn answer(&mut self, binding: &str, sql: &str, params: &[serde_json::Value]) -> Option<D1Rows> {
        match self {
            Coalescing::Off => None,
            Coalescing::Record(seen) => {
                let is_read = sql
                    .trim_start()
                    .get(..6)
                    .is_some_and(|word| word.eq_ignore_ascii_case("select"));
                if is_read {
                    seen.push((
                        binding.to_string(),
                        D1Statement {
                            sql: sql.to_string(),
                            params: params.to_vec(),
                        },
                    ));
                }
                Some(D1Rows::default())
            }
            Coalescing::Replay(answers) => answers
                .iter()
                .position(|(b, s, _)| b == binding && s.sql == sql && s.params == params)
                .map(|i| answers.remove(i).2),
        }
    }
}

crate::request_local! {
    static COALESCING: std::cell::RefCell<Coalescing> = const { std::cell::RefCell::new(Coalescing::Off) };
}

/// Back to sending each statement, however `coalesce` left.
struct CoalescingOff;

impl Drop for CoalescingOff {
    fn drop(&mut self) {
        COALESCING.with(|c| *c.borrow_mut() = Coalescing::Off);
    }
}

/// Run `reads` with their statements sent to D1 together: one round trip for
/// a `grouped` block instead of one per read.
///
/// `reads` runs twice. The first pass only notes the SELECTs it would send
/// (each answered empty, the results discarded); those go to D1 in one
/// `batch()` per binding; the second pass runs for real and each statement is
/// answered from the batch. Anything the batch did not run — a read that
/// depends on another's rows, a table check on a cold isolate — goes to D1 as
/// it would have, so the results are the ones the reads would get alone. A
/// batch D1 refuses runs nothing: every statement then goes on its own and
/// reports its own error.
pub fn coalesce<T>(reads: impl Fn() -> T) -> T {
    let _off = CoalescingOff;
    COALESCING.with(|c| *c.borrow_mut() = Coalescing::Record(Vec::new()));
    let _ = reads();
    let recorded =
        COALESCING.with(
            |c| match std::mem::replace(&mut *c.borrow_mut(), Coalescing::Off) {
                Coalescing::Record(seen) => seen,
                _ => Vec::new(),
            },
        );
    let answers = run_batched(recorded);
    COALESCING.with(|c| *c.borrow_mut() = Coalescing::Replay(answers));
    reads()
}

/// Send the noted statements, one `batch()` per binding. One statement alone
/// is not worth a batch: it runs on its own in the second pass.
fn run_batched(recorded: Vec<(String, D1Statement)>) -> Vec<(String, D1Statement, D1Rows)> {
    if recorded.len() < 2 {
        return Vec::new();
    }
    let Ok(executor) = executor() else {
        return Vec::new();
    };
    let mut by_binding: Vec<(String, Vec<D1Statement>)> = Vec::new();
    for (binding, statement) in recorded {
        match by_binding.iter_mut().find(|(b, _)| *b == binding) {
            Some((_, statements)) => statements.push(statement),
            None => by_binding.push((binding, vec![statement])),
        }
    }
    let mut answers = Vec::new();
    for (binding, statements) in by_binding {
        let listing = statements
            .iter()
            .map(|s| s.sql.as_str())
            .collect::<Vec<_>>()
            .join(";\n");
        let _trace = super::trace::start_plain(&listing);
        if let Ok(results) = executor.batch(&binding, &statements) {
            answers.extend(
                statements
                    .into_iter()
                    .zip(results)
                    .map(|(statement, rows)| (binding.clone(), statement, rows)),
            );
        }
    }
    answers
}

/// Run a script statement by statement: `prepare` takes one at a time, and
/// D1's `exec` wants each on a single line, which compiled DDL is not.
fn exec_script(context: &str, script: &str) -> Result<(), String> {
    for statement in split_statements(script) {
        exec(context, &statement, &[])?;
    }
    Ok(())
}

/// Split on `;` outside quotes, identifiers and comments.
fn split_statements(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = script.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                current.push(c);
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '\'' | '"' | '`' => {
                    quote = Some(c);
                    current.push(c);
                }
                '-' if chars.peek() == Some(&'-') => {
                    for c in chars.by_ref() {
                        if c == '\n' {
                            break;
                        }
                    }
                    current.push('\n');
                }
                ';' => {
                    if !current.trim().is_empty() {
                        out.push(current.trim().to_string());
                    }
                    current.clear();
                }
                _ => current.push(c),
            },
        }
    }
    if !current.trim().is_empty() {
        out.push(current.trim().to_string());
    }
    out
}

fn first_cell(rows: &D1Rows) -> Option<&serde_json::Value> {
    rows.rows.first().and_then(|row| row.first())
}

fn as_i64(value: &serde_json::Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|f| f as i64))
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

/// Documents from a `SELECT doc …`.
fn docs(context: &str, rows: D1Rows) -> Result<Vec<serde_json::Value>, String> {
    rows.rows
        .into_iter()
        .filter_map(|row| row.into_iter().next())
        .map(|cell| match cell {
            serde_json::Value::String(text) => {
                serde_json::from_str(&text).map_err(|e| format!("d1 {context} json: {e}"))
            }
            serde_json::Value::Null => Ok(serde_json::Value::Null),
            other => Ok(other),
        })
        .collect()
}

fn one_doc(context: &str, rows: D1Rows) -> Result<Option<serde_json::Value>, String> {
    Ok(docs(context, rows)?.into_iter().next())
}

fn unsupported(what: &str) -> String {
    format!("{what} is not supported on Cloudflare D1")
}

fn table_exists(table: &str) -> Result<bool, String> {
    let rows = exec(
        "table_exists",
        "SELECT 1 FROM sqlite_master WHERE type IN ('table','view') AND name = ?",
        &[SqlBind::Text(table.to_string())],
    )?;
    Ok(!rows.rows.is_empty())
}

fn resolve_key(key: Option<&str>, document: &serde_json::Value) -> String {
    key.map(str::to_string)
        .or_else(|| {
            document
                .get("_key")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        // Never an `id` field of the document: see `resolve_key` in
        // `postgres.rs` — a client-sent `id` replaced another row.
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
}

// ---------- connection and transactions ----------

pub fn ensure_connected() -> Result<(), String> {
    exec("connect", "SELECT 1", &[]).map(|_| ())
}

pub fn has_active_tx() -> bool {
    false
}

pub fn begin_transaction(_isolation_level: Option<&str>) -> Result<String, String> {
    Err(
        "Cloudflare D1 has no interactive transactions (it only runs batches): \
         `transaction` is not available on a D1 connection"
            .to_string(),
    )
}

pub fn commit_transaction() -> Result<(), String> {
    Err("no transaction is open (Cloudflare D1 has none)".to_string())
}

pub fn rollback_transaction() -> Result<(), String> {
    Err("no transaction is open (Cloudflare D1 has none)".to_string())
}

pub fn clear_transaction() {}

pub fn claim_jobs(
    _now_iso: &str,
    _worker_id: &str,
    _locked_until_iso: &str,
    _batch: usize,
) -> Result<Vec<serde_json::Value>, String> {
    Err(unsupported("the job queue"))
}

pub fn claim_cron_slot(
    _key: &str,
    _expected_next_run_at: &str,
    _patch: serde_json::Value,
) -> Result<bool, String> {
    Err(unsupported("cron"))
}

pub fn update_job_if(
    _key: &str,
    _field: &str,
    _allowed: &[&str],
    _patch: serde_json::Value,
) -> Result<bool, String> {
    Err(unsupported("the job queue"))
}

// ---------- CRUD ----------

pub fn insert(
    table: &str,
    key: Option<&str>,
    document: serde_json::Value,
) -> Result<serde_json::Value, String> {
    super::ensured::write_with_table(table, false, ensure_table, |_| {
        upsert(table, key, document.clone(), false, "insert")
    })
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
    super::ensured::write_with_table(table, false, ensure_table, |_| {
        if must_exist {
            update_present(table, key, document.clone(), merge)
        } else {
            upsert(table, Some(key), document.clone(), merge, "update")
        }
    })
}

/// The statement of [`update_present`]: `?1` the key, `?2` the document.
fn update_present_sql(table_q: &str, merge: bool) -> String {
    let set = if merge {
        "doc = json_patch(COALESCE(doc, '{}'), json(?2))"
    } else {
        "doc = json(?2)"
    };
    format!("UPDATE {table_q} SET {set} WHERE _key = ?1 RETURNING doc")
}

/// Update the row of `key`, which must be there: the same merge as
/// [`upsert`], and no insert.
fn update_present(
    table: &str,
    key: &str,
    mut document: serde_json::Value,
    merge: bool,
) -> Result<serde_json::Value, String> {
    if let Some(obj) = document.as_object_mut() {
        obj.insert("_key".to_string(), serde_json::json!(key));
    }
    let table_q = Dialect::Sqlite.quote_ident(table)?;
    let sql = update_present_sql(&table_q, merge);
    let rows = exec(
        "update",
        &sql,
        &[
            SqlBind::Text(key.to_string()),
            SqlBind::Text(document.to_string()),
        ],
    )?;
    one_doc("update", rows)?.ok_or_else(|| super::sql::row_not_found(table, key))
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
    let table_q = Dialect::Sqlite.quote_ident(table)?;
    let sql = format!(
        "UPDATE {table_q} SET doc = json(?) \
         WHERE _key = ? AND COALESCE(json_extract(doc, '$.lock_version'), 0) = ? RETURNING _key"
    );
    let rows = exec(
        "update (locked)",
        &sql,
        &[
            SqlBind::Text(document.to_string()),
            SqlBind::Text(key.to_string()),
            SqlBind::I64(expected),
        ],
    )?;
    Ok(!rows.rows.is_empty())
}

/// `insert` that refuses a key already taken instead of replacing that row
/// — what `Model.create(data, {"key": k})` promises.
pub fn insert_new(
    table: &str,
    key: &str,
    mut document: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if let Some(obj) = document.as_object_mut() {
        obj.insert("_key".to_string(), serde_json::json!(key));
    }
    super::ensured::write_with_table(table, false, ensure_table, |_| {
        let table_q = Dialect::Sqlite.quote_ident(table)?;
        let sql = format!("INSERT INTO {table_q} (_key, doc) VALUES (?, json(?)) RETURNING doc");
        let rows = exec(
            "insert",
            &sql,
            &[
                SqlBind::Text(key.to_string()),
                SqlBind::Text(document.to_string()),
            ],
        )?;
        one_doc("insert", rows)?.ok_or_else(|| "d1 insert: row missing after write".to_string())
    })
}

/// One `INSERT … ON CONFLICT … RETURNING doc`: an insert, a replace, or (with
/// `merge`) an RFC 7396 patch via `json_patch`, as in the SQLite adapter.
fn upsert(
    table: &str,
    key: Option<&str>,
    mut document: serde_json::Value,
    merge: bool,
    context: &str,
) -> Result<serde_json::Value, String> {
    let key = resolve_key(key, &document);
    if let Some(obj) = document.as_object_mut() {
        obj.insert("_key".to_string(), serde_json::json!(key));
    }
    let table_q = Dialect::Sqlite.quote_ident(table)?;
    let set = if merge {
        "doc = json_patch(COALESCE(doc, '{}'), excluded.doc)"
    } else {
        "doc = excluded.doc"
    };
    let sql = format!(
        "INSERT INTO {table_q} (_key, doc) VALUES (?, json(?)) \
         ON CONFLICT(_key) DO UPDATE SET {set} RETURNING doc"
    );
    let rows = exec(
        context,
        &sql,
        &[SqlBind::Text(key), SqlBind::Text(document.to_string())],
    )?;
    one_doc(context, rows)?.ok_or_else(|| format!("d1 {context}: row missing after write"))
}

pub fn insert_many(table: &str, rows: &[(String, serde_json::Value)]) -> Result<u64, String> {
    super::ensured::write_with_table(table, false, ensure_table, |_| {
        // Two parameters a row (`_key`, `doc`).
        let mut written = 0;
        for chunk in rows.chunks(MAX_PARAMS / 2) {
            let compiled = compile_insert_many_d(Dialect::Sqlite, table, chunk)?;
            written += exec("insert_many", &compiled.sql, &compiled.params)?.changes;
        }
        Ok(written)
    })
}

pub fn get(table: &str, key: &str) -> Result<Option<serde_json::Value>, String> {
    super::ensured::read_with_table(
        table,
        false,
        table_exists,
        || None,
        || {
            let table_q = Dialect::Sqlite.quote_ident(table)?;
            let sql = format!("SELECT doc FROM {table_q} WHERE _key = ?");
            let rows = exec("get", &sql, &[SqlBind::Text(key.to_string())])?;
            one_doc("get", rows)
        },
    )
}

pub fn delete(table: &str, key: &str) -> Result<bool, String> {
    super::ensured::read_with_table(
        table,
        false,
        table_exists,
        || false,
        || {
            let table_q = Dialect::Sqlite.quote_ident(table)?;
            let sql = format!("DELETE FROM {table_q} WHERE _key = ?");
            exec("delete", &sql, &[SqlBind::Text(key.to_string())]).map(|rows| rows.changes > 0)
        },
    )
}

pub fn select(q: &ListQuery) -> Result<Vec<serde_json::Value>, String> {
    super::ensured::read_with_table(&q.table, false, table_exists, Vec::new, || {
        let compiled = compile_select_d(Dialect::Sqlite, q)?;
        docs("select", exec("select", &compiled.sql, &compiled.params)?)
    })
}

pub fn select_by_keys(table: &str, keys: &[String]) -> Result<Vec<serde_json::Value>, String> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    super::ensured::read_with_table(table, false, table_exists, Vec::new, || {
        let mut out = Vec::with_capacity(keys.len());
        for chunk in keys.chunks(MAX_PARAMS) {
            let compiled = compile_select_by_keys_d(Dialect::Sqlite, table, chunk)?;
            out.extend(docs(
                "select",
                exec("select", &compiled.sql, &compiled.params)?,
            )?);
        }
        Ok(out)
    })
}

pub fn relation_counts(
    spec: &super::sql_compile::RelationCount<'_>,
    keys: &[String],
) -> Result<Vec<serde_json::Value>, String> {
    let mut groups = Vec::new();
    for chunk in keys.chunks(MAX_PARAMS - usize::from(spec.type_guard.is_some())) {
        groups.extend(spec.read(Dialect::Sqlite, chunk, false, table_exists, |q| {
            docs("select", exec("select", &q.sql, &q.params)?)
        })?);
    }
    Ok(groups)
}

pub fn select_json_text_in(
    table: &str,
    field: &str,
    values: &[String],
) -> Result<Vec<serde_json::Value>, String> {
    if values.is_empty() {
        return Ok(Vec::new());
    }
    super::ensured::read_with_table(table, false, table_exists, Vec::new, || {
        let mut out = Vec::new();
        for chunk in values.chunks(MAX_PARAMS) {
            let compiled = compile_select_json_text_in_d(Dialect::Sqlite, table, field, chunk)?;
            out.extend(docs(
                "select",
                exec("select", &compiled.sql, &compiled.params)?,
            )?);
        }
        Ok(out)
    })
}

pub fn group_by(
    q: &ListQuery,
    group_fields: &[String],
    aggs: &[GroupAgg],
) -> Result<Vec<serde_json::Value>, String> {
    super::ensured::read_with_table(&q.table, false, table_exists, Vec::new, || {
        let compiled = compile_group_by_d(Dialect::Sqlite, q, group_fields, aggs)?;
        // Column order: group fields, then agg aliases (or "n" when there are none).
        let mut names: Vec<String> = group_fields.to_vec();
        if aggs.is_empty() {
            names.push("n".into());
        } else {
            names.extend(aggs.iter().map(|a| a.alias.clone()));
        }
        let rows = exec("group_by", &compiled.sql, &compiled.params)?;
        rows.rows
            .into_iter()
            .map(|row| {
                let mut map = serde_json::Map::new();
                for (i, (name, value)) in names.iter().cloned().zip(row).enumerate() {
                    let value = if i < group_fields.len() {
                        super::sql_compile::decode_sqlite_group_key(&name, value)?
                    } else {
                        value
                    };
                    map.insert(name, value);
                }
                Ok(serde_json::Value::Object(map))
            })
            .collect()
    })
}

pub fn count(q: &ListQuery) -> Result<i64, String> {
    super::ensured::read_with_table(
        &q.table,
        false,
        table_exists,
        || 0,
        || {
            let compiled = compile_count_d(Dialect::Sqlite, q)?;
            let rows = exec("count", &compiled.sql, &compiled.params)?;
            Ok(first_cell(&rows).and_then(as_i64).unwrap_or(0))
        },
    )
}

pub fn exists(q: &ListQuery) -> Result<bool, String> {
    super::ensured::read_with_table(
        &q.table,
        false,
        table_exists,
        || false,
        || {
            let compiled = compile_exists_d(Dialect::Sqlite, q)?;
            Ok(!exec("exists", &compiled.sql, &compiled.params)?
                .rows
                .is_empty())
        },
    )
}

pub fn aggregate(q: &ListQuery, func: SqlAgg, field: &str) -> Result<serde_json::Value, String> {
    super::ensured::read_with_table(
        &q.table,
        false,
        table_exists,
        || serde_json::Value::Null,
        || {
            if matches!(func, SqlAgg::Min | SqlAgg::Max) {
                let compiled = compile_extreme_d(Dialect::Sqlite, q, func, field)?;
                return Ok(docs(
                    "aggregate",
                    exec("aggregate", &compiled.sql, &compiled.params)?,
                )?
                .into_iter()
                .next()
                .unwrap_or(serde_json::Value::Null));
            }
            let compiled = compile_aggregate_d(Dialect::Sqlite, q, func, field)?;
            let rows = exec("aggregate", &compiled.sql, &compiled.params)?;
            // COUNT of nothing is 0; SUM of nothing is null.
            Ok(match first_cell(&rows) {
                None if matches!(func, SqlAgg::Count) => serde_json::json!(0),
                None => serde_json::Value::Null,
                Some(v) => v.clone(),
            })
        },
    )
}

pub fn delete_all(q: &ListQuery) -> Result<u64, String> {
    super::ensured::read_with_table(
        &q.table,
        false,
        table_exists,
        || 0,
        || {
            let compiled = compile_delete_all_d(Dialect::Sqlite, q)?;
            Ok(exec("delete_all", &compiled.sql, &compiled.params)?.changes)
        },
    )
}

pub fn update_all(q: &ListQuery, patch: serde_json::Value) -> Result<u64, String> {
    super::ensured::read_with_table(
        &q.table,
        false,
        table_exists,
        || 0,
        || {
            let compiled = compile_update_all_d(Dialect::Sqlite, q, &patch)?;
            Ok(exec("update_all", &compiled.sql, &compiled.params)?.changes)
        },
    )
}

/// Add `delta` to a numeric JSON field in one statement, returning the new value.
pub fn increment_field(
    table: &str,
    key: &str,
    field: &str,
    delta: i64,
) -> Result<Option<serde_json::Number>, String> {
    super::ensured::read_with_table(
        table,
        false,
        table_exists,
        || None,
        || {
            Dialect::Sqlite.quote_ident(field)?;
            let table_q = Dialect::Sqlite.quote_ident(table)?;
            let sql = format!(
                "UPDATE {table_q} SET doc = json_set(doc, '$.{field}', \
                 COALESCE(doc ->> '$.{field}', 0) + ?1) \
             WHERE _key = ?2 AND {} RETURNING CAST((doc ->> '$.{field}') AS TEXT)",
                Dialect::Sqlite.json_is_countable(field)
            );
            let rows = exec(
                "increment",
                &sql,
                &[SqlBind::I64(delta), SqlBind::Text(key.to_string())],
            )?;
            Ok(first_cell(&rows)
                .and_then(|v| v.as_str())
                .and_then(super::parse_counter))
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
        false,
        table_exists,
        || None,
        || {
            Dialect::Sqlite.quote_ident(field)?;
            let table_q = Dialect::Sqlite.quote_ident(table)?;
            let sql = Dialect::Sqlite.list_op_sql(&table_q, field, op);
            let rows = exec(
                "list update",
                &sql,
                &[
                    SqlBind::Text(value.to_string()),
                    SqlBind::Text(key.to_string()),
                ],
            )?;
            list_cell(first_cell(&rows))
        },
    )
}

/// A list cell: JSON text, or the list itself when the driver parsed it.
fn list_cell(cell: Option<&serde_json::Value>) -> Result<Option<serde_json::Value>, String> {
    match cell {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(text)) => serde_json::from_str(text)
            .map(Some)
            .map_err(|e| format!("list read back: {e}")),
        Some(other) => Ok(Some(other.clone())),
    }
}

/// `db.query(sql, params)` on a SQL connection.
pub fn query_raw(sql: &str, params: &[SqlBind]) -> Result<Vec<serde_json::Value>, String> {
    let rows = exec("raw query", sql, params)?;
    if rows.columns.len() == 1 && rows.columns[0] == "doc" {
        return docs("raw query", rows);
    }
    let columns = rows.columns;
    Ok(rows
        .rows
        .into_iter()
        .map(|row| serde_json::Value::Object(columns.iter().cloned().zip(row).collect()))
        .collect())
}

// ---------- schema and migrations ----------

pub fn ensure_table(table: &str) -> Result<(), String> {
    exec_script("ensure_table", &create_table_sql_d(Dialect::Sqlite, table)?)
}

pub fn drop_table(table: &str) -> Result<(), String> {
    // Tables may be gone after this: stop skipping their `ensure_table`.
    super::ensured::forget_all();
    exec_script("drop_table", &drop_table_sql_d(Dialect::Sqlite, table)?)
}

pub fn ensure_migrations_table() -> Result<(), String> {
    exec_script("migrations table", migrations_table_sql_d(Dialect::Sqlite))
}

pub fn list_applied_migrations() -> Result<Vec<(String, String)>, String> {
    // Rollback scans configured connections even when they have no files.
    // Reading their history must not install a migrations table.
    if !table_exists("_migrations")? {
        return Ok(Vec::new());
    }
    let rows = exec(
        "list migrations",
        "SELECT version, name FROM \"_migrations\" ORDER BY version",
        &[],
    )?;
    Ok(rows
        .rows
        .into_iter()
        .map(|row| {
            let text = |i: usize| {
                row.get(i)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            (text(0), text(1))
        })
        .collect())
}

pub fn record_migration(version: &str, name: &str) -> Result<(), String> {
    ensure_migrations_table()?;
    exec(
        "record migration",
        "INSERT OR IGNORE INTO \"_migrations\" (version, name) VALUES (?, ?)",
        &[SqlBind::Text(version.into()), SqlBind::Text(name.into())],
    )
    .map(|_| ())
}

pub fn remove_migration(version: &str) -> Result<(), String> {
    ensure_migrations_table()?;
    exec(
        "remove migration",
        "DELETE FROM \"_migrations\" WHERE version = ?",
        &[SqlBind::Text(version.into())],
    )
    .map(|_| ())
}

pub fn create_or_drop_database(_drop: bool) -> Result<String, String> {
    Err("a D1 database is created and deleted with Wrangler: \
         `npx wrangler d1 create <name>` / `npx wrangler d1 delete <name>`"
        .to_string())
}

pub fn list_index_names(table: &str) -> Result<Vec<String>, String> {
    let rows = exec(
        "list indexes",
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = ?",
        &[SqlBind::Text(table.to_string())],
    )?;
    Ok(rows
        .rows
        .into_iter()
        .filter_map(|row| row.into_iter().next())
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect())
}

pub fn ensure_doc_index(
    table: &str,
    fields: &[String],
    name: &str,
    unique: bool,
) -> Result<bool, String> {
    if list_index_names(table)?.iter().any(|n| n == name) {
        return Ok(false);
    }
    for sql in super::ddl::doc_index_sql(Dialect::Sqlite, table, fields, name, unique)? {
        execute_ddl(&sql)?;
    }
    Ok(true)
}

/// `CREATE` text for the app's tables and indexes (D1's own `_cf_*` excluded).
pub fn dump_schema() -> Result<String, String> {
    let versions = list_applied_migrations().unwrap_or_default();
    let rows = exec(
        "dump",
        "SELECT sql FROM sqlite_master \
         WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '\\_cf\\_%' ESCAPE '\\' \
         ORDER BY CASE type WHEN 'table' THEN 0 ELSE 1 END, name",
        &[],
    )?;
    let stmts: Vec<String> = rows
        .rows
        .into_iter()
        .filter_map(|row| row.into_iter().next())
        .filter_map(|v| v.as_str().map(str::to_string))
        .filter(|sql| !sql.trim().is_empty())
        .collect();
    Ok(super::schema_dump::format_dump("d1", &versions, &stmts))
}

/// Run compiled DDL (migrations).
pub fn execute_ddl(sql: &str) -> Result<(), String> {
    super::ensured::forget_all();
    exec_script("ddl", sql)
}

/// `db.execute(sql)`.
pub fn execute_raw(sql: &str) -> Result<(), String> {
    super::ensured::forget_all();
    exec_script("execute", sql)
}

// ---------- column-aware models: not yet ----------

fn no_column_tables() -> String {
    unsupported("a column-aware model (one that declares its columns)")
}

pub fn col_get(
    _schema: &Arc<TableSchema>,
    _pk: &serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    Err(no_column_tables())
}

pub fn col_insert(
    _schema: &Arc<TableSchema>,
    _doc: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    Err(no_column_tables())
}

pub fn col_update(
    _schema: &Arc<TableSchema>,
    _pk: &serde_json::Value,
    _patch: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    Err(no_column_tables())
}

pub fn col_delete(_schema: &Arc<TableSchema>, _pk: &serde_json::Value) -> Result<bool, String> {
    Err(no_column_tables())
}

pub fn col_increment(
    _schema: &Arc<TableSchema>,
    _pk: &serde_json::Value,
    _column: &str,
    _delta: i64,
) -> Result<Option<serde_json::Number>, String> {
    Err(no_column_tables())
}

pub fn col_group_by(
    _q: &cols::ColumnQuery,
    _group_fields: &[String],
    _aggs: &[GroupAgg],
) -> Result<Vec<serde_json::Value>, String> {
    Err(no_column_tables())
}

pub fn col_delete_all(_q: &cols::ColumnQuery) -> Result<u64, String> {
    Err(no_column_tables())
}

pub fn col_update_all(_q: &cols::ColumnQuery, _patch: &serde_json::Value) -> Result<u64, String> {
    Err(no_column_tables())
}

pub fn col_select(_q: &cols::ColumnQuery) -> Result<Vec<serde_json::Value>, String> {
    Err(no_column_tables())
}

pub fn col_count(_q: &cols::ColumnQuery) -> Result<i64, String> {
    Err(no_column_tables())
}

pub fn col_exists(_q: &cols::ColumnQuery) -> Result<bool, String> {
    Err(no_column_tables())
}

pub fn col_aggregate(
    _q: &cols::ColumnQuery,
    _func: SqlAgg,
    _field: &str,
) -> Result<serde_json::Value, String> {
    Err(no_column_tables())
}

/// The edge build's executor: the host's `soli_d1` import (`edge/js/jspi.js`),
/// wrapped in `WebAssembly.Suspending` — the stack suspends until D1 answers.
#[cfg(target_arch = "wasm32")]
mod host {
    use super::{D1Executor, D1Rows};

    #[link(wasm_import_module = "./jspi.js")]
    extern "C" {
        /// Takes the JSON request at `ptr`/`len`; returns a buffer the host
        /// allocated with `soli_alloc`: a little-endian `u32` length, then that
        /// many bytes of JSON response. Ownership passes back to Rust.
        fn soli_d1(ptr: *const u8, len: usize) -> *mut u8;
        /// The same for `{binding, statements: [{sql, params}]}`, answered
        /// `{ok, results: [{columns, rows, changes}]}` from D1's `batch()`.
        fn soli_d1_batch(ptr: *const u8, len: usize) -> *mut u8;
    }

    pub(super) struct Binding;

    /// Hand `request` to a host import; its JSON answer, `ok` checked.
    fn call(
        import: unsafe extern "C" fn(*const u8, usize) -> *mut u8,
        request: &str,
    ) -> Result<serde_json::Value, String> {
        // SAFETY: the host reads `len` bytes at `ptr` and returns a buffer
        // from `soli_alloc(4 + n)`, whose first 4 bytes are `n`.
        let response = unsafe {
            let out = import(request.as_ptr(), request.len());
            if out.is_null() {
                return Err("the host returned no response".to_string());
            }
            let mut len = [0u8; 4];
            std::ptr::copy_nonoverlapping(out, len.as_mut_ptr(), 4);
            let total = 4 + u32::from_le_bytes(len) as usize;
            let buffer = Vec::from_raw_parts(out, total, total);
            buffer[4..].to_vec()
        };
        let json: serde_json::Value = serde_json::from_slice(&response)
            .map_err(|e| format!("malformed response from the host: {e}"))?;
        if json["ok"].as_bool() != Some(true) {
            return Err(json["error"]
                .as_str()
                .unwrap_or("unknown D1 error")
                .to_string());
        }
        Ok(json)
    }

    fn rows_of(json: &serde_json::Value) -> D1Rows {
        D1Rows {
            columns: serde_json::from_value(json["columns"].clone()).unwrap_or_default(),
            rows: serde_json::from_value(json["rows"].clone()).unwrap_or_default(),
            changes: json["changes"].as_u64().unwrap_or(0),
        }
    }

    impl D1Executor for Binding {
        fn run(
            &self,
            binding: &str,
            sql: &str,
            params: &[serde_json::Value],
        ) -> Result<D1Rows, String> {
            let request =
                serde_json::json!({ "binding": binding, "sql": sql, "params": params }).to_string();
            Ok(rows_of(&call(soli_d1, &request)?))
        }

        fn batch(
            &self,
            binding: &str,
            statements: &[super::D1Statement],
        ) -> Result<Vec<D1Rows>, String> {
            let statements: Vec<serde_json::Value> = statements
                .iter()
                .map(|s| serde_json::json!({ "sql": s.sql, "params": s.params }))
                .collect();
            let request =
                serde_json::json!({ "binding": binding, "statements": statements }).to_string();
            let json = call(soli_d1_batch, &request)?;
            let results = json["results"].as_array().cloned().unwrap_or_default();
            if results.len() != statements.len() {
                return Err(format!(
                    "the host answered {} results for {} statements",
                    results.len(),
                    statements.len()
                ));
            }
            Ok(results.iter().map(rows_of).collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_a_script_into_statements() {
        let script = "CREATE TABLE \"a;b\" (x TEXT DEFAULT ';');\n-- a comment; here\nCREATE INDEX i ON t (x);  ";
        assert_eq!(
            split_statements(script),
            vec![
                "CREATE TABLE \"a;b\" (x TEXT DEFAULT ';')".to_string(),
                "CREATE INDEX i ON t (x)".to_string(),
            ]
        );
    }

    #[test]
    fn binds_what_d1_accepts() {
        assert_eq!(bind_value(&SqlBind::Bool(true)), serde_json::json!(1));
        assert_eq!(
            bind_value(&SqlBind::Json(serde_json::json!({"a": 1}))),
            serde_json::json!("{\"a\":1}")
        );
        assert_eq!(bind_value(&SqlBind::I64(7)), serde_json::json!(7));
    }

    /// The statement an update of a row that must be there sends to D1, run
    /// on an SQLite of this machine — the same dialect: it merges into a row
    /// that is there, replaces one, and touches nothing (and inserts
    /// nothing) for a key that names no row.
    #[cfg(feature = "sqlite")]
    #[test]
    fn the_update_of_a_present_row_never_inserts() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE t (_key TEXT PRIMARY KEY, doc TEXT NOT NULL);
             INSERT INTO t VALUES ('k', json('{\"owner\":\"ada\",\"uses\":1}'));",
        )
        .unwrap();
        let run = |merge: bool, key: &str, doc: &str| -> Vec<String> {
            let mut stmt = conn.prepare(&update_present_sql("\"t\"", merge)).unwrap();
            let rows = stmt
                .query_map(rusqlite::params![key, doc], |row| row.get::<_, String>(0))
                .unwrap();
            rows.map(|row| row.unwrap()).collect()
        };
        let count = || -> i64 {
            conn.query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0))
                .unwrap()
        };

        let merged = run(true, "k", r#"{"uses":2}"#);
        assert_eq!(merged, [r#"{"owner":"ada","uses":2}"#]);
        // A merge that changes nothing is still a row that is there.
        assert_eq!(run(true, "k", r#"{"uses":2}"#).len(), 1);
        let replaced = run(false, "k", r#"{"owner":"grace"}"#);
        assert_eq!(replaced, [r#"{"owner":"grace"}"#]);

        for merge in [true, false] {
            assert!(run(merge, "gone", r#"{"owner":"eve"}"#).is_empty());
        }
        assert_eq!(count(), 1, "a row was inserted for a key that named none");
    }
}
