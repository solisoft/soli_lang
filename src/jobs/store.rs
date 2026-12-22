//! Backend-agnostic persistence for job and cron rows.
//!
//! Every operation routes on `db::is_sql()`: SQL connections go through the
//! document facade (`db::sql`), SoliDB through the model CRUD helpers. Both
//! store the same JSON shape, so [`JobDoc`] is the single source of truth.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Mutex, OnceLock};

use super::{JobDoc, JobState, CRON_COLLECTION, JOBS_COLLECTION};
use crate::db;
use crate::interpreter::builtins::model::crud;
use crate::serve::error_tracker::truncate_chars;

/// Build a `ListQuery` over `table` with equality filters only — the portable
/// subset every SQL backend supports.
///
/// `filter_sdbql` must be the hash-equality form the compiler validates
/// (`doc.field == @field`, one clause per bind) or `None`; anything else is
/// rejected as raw SDBQL. It is derived from `eq_filters` so the two can't
/// drift apart.
fn list_query(
    table: &str,
    eq_filters: BTreeMap<String, serde_json::Value>,
    order_field: Option<&str>,
    limit: Option<usize>,
) -> db::ListQuery {
    let filter_sdbql = if eq_filters.is_empty() {
        None
    } else {
        Some(
            eq_filters
                .keys()
                .map(|field| format!("doc.{field} == @{field}"))
                .collect::<Vec<_>>()
                .join(" AND "),
        )
    };
    db::ListQuery {
        table: table.to_string(),
        eq_filters,
        hash_filter: None,
        filter_sdbql,
        having: None,
        exists_filters: Vec::new(),
        soft_delete: db::SqlSoftDeleteMode::WithDeleted,
        is_soft_delete_model: false,
        order_field: order_field.map(str::to_string),
        order_desc: false,
        order_more: Vec::new(),
        limit,
        offset: None,
    }
}

/// Collections whose SQL indexes this process has already ensured, keyed by
/// `connection/collection`.
fn indexed() -> &'static Mutex<HashSet<String>> {
    static INDEXED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    INDEXED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Forget which connections were indexed: a test that opens a fresh database
/// under a connection name another test already used.
#[cfg(test)]
pub fn forget_indexed() {
    indexed().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Index the queue tables on a SQL connection, once per process.
///
/// The claim query filters on `state`/`run_at` and orders by `priority`, and it
/// runs every poll tick — unindexed, that is a full scan of every job ever
/// enqueued (failed and dead rows are kept deliberately). Index creation is
/// idempotent, but the *check* costs a round trip, so it happens once.
fn ensure_sql_indexes(collection: &str, fields: &[&str]) {
    let key = format!("{}/{collection}", db::active_connection_name());
    {
        let mut seen = indexed().lock().unwrap_or_else(|e| e.into_inner());
        if !seen.insert(key) {
            return;
        }
    }
    for field in fields {
        let name = format!("idx_{collection}_{field}");
        // A failure here is a performance problem, not a correctness one: the
        // queue still works on a table scan, so warn and carry on.
        if let Err(e) = db::sql::ensure_doc_index(collection, &[(*field).to_string()], &name, false)
        {
            eprintln!("[jobs] could not index {collection}.{field}: {e}");
        }
    }
}

fn prepare_jobs() -> Result<(), String> {
    db::sql::ensure_table(JOBS_COLLECTION)?;
    ensure_sql_indexes(JOBS_COLLECTION, &["state", "run_at", "priority"]);
    Ok(())
}

/// Keep the slot due if storing the job fails. Prepare indexes before
/// beginning the transaction because MySQL DDL can commit implicitly.
pub(super) fn fire_sql_slot(
    name: &str,
    expected: &str,
    patch: serde_json::Value,
    job: &JobDoc,
) -> Result<bool, String> {
    let json = job.to_json()?;
    prepare_jobs()?;
    db::sql::begin_transaction(None)?;
    let result = db::sql::claim_cron_slot(name, expected, patch).and_then(|won| {
        if won {
            db::sql::insert(JOBS_COLLECTION, Some(&job.key), json)?;
        }
        Ok(won)
    });
    match result {
        Ok(won) => {
            db::sql::commit_transaction()?;
            if won {
                super::wake::notify();
            }
            Ok(won)
        }
        Err(error) => {
            db::sql::rollback_transaction()
                .map_err(|e| format!("{error}, rollback failed: {e}"))?;
            Err(error)
        }
    }
}

/// Insert a job row. Returns the job id.
pub fn enqueue(doc: &JobDoc) -> Result<String, String> {
    let json = doc.to_json()?;
    if db::is_sql() {
        prepare_jobs()?;
        db::sql::insert(JOBS_COLLECTION, Some(&doc.key), json)?;
    } else {
        crud::exec_insert(JOBS_COLLECTION, Some(&doc.key), json)?;
    }

    // Tell the poller directly rather than making it discover this on its next
    // sleep: an in-process enqueue is the case where push latency is most
    // visible, and it costs nothing.
    match super::parse_iso_secs(&doc.run_at) {
        Some(at) if at > super::unix_now() => super::note_future_run_at(at),
        _ => super::wake::notify(),
    }

    Ok(doc.key.clone())
}

/// Fetch one job row, or `None` when the id is unknown.
pub fn get(id: &str) -> Result<Option<JobDoc>, String> {
    // A failed read is not a missing row: `limit::acquire` would take it for
    // a holder that is gone, and run two jobs of one key side by side.
    let raw = if db::is_sql() {
        db::sql::get(JOBS_COLLECTION, id)?
    } else {
        crud::exec_find(JOBS_COLLECTION, id)?
    };
    match raw {
        Some(json) => Ok(Some(JobDoc::from_json(json)?)),
        None => Ok(None),
    }
}

/// Merge `patch` into a job row.
fn patch_job(id: &str, patch: serde_json::Value) -> Result<(), String> {
    if db::is_sql() {
        db::sql::update(JOBS_COLLECTION, id, patch, true)?;
    } else {
        crud::exec_update(JOBS_COLLECTION, id, patch, true)?;
    }
    Ok(())
}

/// Merge `patch` into a job row only while its `field` is one of `allowed`.
/// True when the row was written; false when another process changed it
/// first (claimed it, finished it, took it back after a lease ran out).
///
/// SQL: one `UPDATE … WHERE` statement. SoliDB: read, check, then a PUT with
/// `If-Match` on the revision read, so a write landing in between is refused.
fn patch_job_if(
    id: &str,
    field: &str,
    allowed: &[&str],
    patch: serde_json::Value,
) -> Result<bool, String> {
    if db::is_sql() {
        return db::sql::update_job_if(id, field, allowed, patch);
    }
    // A revision mismatch is not a refusal: any write in between (this
    // worker's own lease renewal, a claim attempt's bookkeeping) changes the
    // revision without touching `field`. Read again and decide on the field.
    for _ in 0..PATCH_IF_ATTEMPTS {
        let Some(current) = crud::exec_find(JOBS_COLLECTION, id)? else {
            return Ok(false);
        };
        let value = current.get(field).and_then(|v| v.as_str()).unwrap_or("");
        if !allowed.contains(&value) {
            return Ok(false);
        }
        let Some(rev) = current.get("_rev").and_then(|r| r.as_str()) else {
            return Err(format!("job {id} has no revision"));
        };
        // The patch itself, as the claim sends it: SoliDB merges it into the
        // stored document, and its nulls clear the lease fields. A merged copy
        // would lose them (a null removes the key) and leave them in place.
        match crud::exec_update_if_match(JOBS_COLLECTION, id, patch.clone(), rev) {
            Ok(_) => return Ok(true),
            Err(e) if crud::is_rev_mismatch_error(&e) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(format!(
        "job {id}: still changing under every write after {PATCH_IF_ATTEMPTS} attempts"
    ))
}

/// Tries of [`patch_job_if`] on SoliDB before giving up on a row that keeps
/// changing: each lost race is a write somebody else completed.
const PATCH_IF_ATTEMPTS: usize = 16;

/// Merge `patch` into a job this process claimed, only while that claim still
/// holds: the row is `running` under the claim token the job was read with.
/// A worker whose lease ran out (a stalled process) and whose job another
/// worker took back writes nothing: its late `done` or `failed` would free the
/// job, or its concurrency key, under the worker running it now.
pub fn patch_held_job(doc: &JobDoc, patch: serde_json::Value) -> Result<bool, String> {
    let Some(token) = doc.locked_by.as_deref() else {
        return Ok(false);
    };
    // The token alone suffices: every claim writes a fresh one, and every
    // way out of `running` clears it.
    patch_job_if(&doc.key, "locked_by", &[token], patch)
}

/// Rows in `queue`, newest scheduling first. Terminal rows are included so an
/// admin view can show recent history.
pub fn list(queue: Option<&str>) -> Result<Vec<serde_json::Value>, String> {
    let mut eq = BTreeMap::new();
    if let Some(q) = queue {
        eq.insert(
            "queue".to_string(),
            serde_json::Value::String(q.to_string()),
        );
    }
    if db::is_sql() {
        let q = list_query(JOBS_COLLECTION, eq, Some("run_at"), Some(500));
        return db::sql::select(&q);
    }
    let filter = match queue {
        Some(q) => format!(" FILTER doc.queue == \"{}\"", escape_sdbql(q)),
        None => String::new(),
    };
    let sdbql = format!(
        "FOR doc IN {}{} SORT doc.run_at ASC LIMIT 500 RETURN doc",
        JOBS_COLLECTION, filter
    );
    crud::exec_query(JOBS_COLLECTION, sdbql)
}

/// States a job is in until it finishes.
const OPEN_STATES: [&str; 4] = ["pending", "scheduled", "failed", "running"];
/// The open states a worker may pick up once their `run_at` is due.
const WAITING_STATES: [&str; 3] = ["pending", "scheduled", "failed"];

/// What the operator overview reads from the queue.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct QueueAttention {
    /// Rows not finished yet, oldest `run_at` first, at most the limit asked.
    pub open: Vec<serde_json::Value>,
    /// Rows that died since the time asked, newest first, at most the limit.
    pub dead: Vec<serde_json::Value>,
    /// Waiting rows whose `run_at` is due, counted by the database.
    pub due: u64,
    /// Rows dead since the time asked, counted by the database.
    pub dead_since: u64,
}

fn string_values(values: &[&str]) -> Vec<serde_json::Value> {
    values
        .iter()
        .map(|v| serde_json::Value::String((*v).to_string()))
        .collect()
}

fn cmp(field: &str, op: db::hash_filter::CmpOp, value: &str) -> db::hash_filter::HashFilter {
    db::hash_filter::HashFilter::Cmp {
        field: field.to_string(),
        op,
        value: serde_json::Value::String(value.to_string()),
    }
}

/// The overview's queries, as SQL list queries: (open rows, dead rows, due
/// count, dead count).
fn attention_queries(now_iso: &str, dead_since_iso: &str, limit: usize) -> [db::ListQuery; 4] {
    use db::hash_filter::{CmpOp, HashFilter};

    let filtered = |filter: HashFilter, order: Option<&str>, desc: bool, limit: Option<usize>| {
        let mut query = list_query(JOBS_COLLECTION, BTreeMap::new(), order, limit);
        query.hash_filter = Some(filter);
        query.order_desc = desc;
        query
    };
    let open = HashFilter::In {
        field: "state".to_string(),
        values: string_values(&OPEN_STATES),
    };
    let dead = || {
        HashFilter::And(vec![
            cmp("state", CmpOp::Eq, "dead"),
            cmp("finished_at", CmpOp::Gte, dead_since_iso),
        ])
    };
    let due = HashFilter::And(vec![
        HashFilter::In {
            field: "state".to_string(),
            values: string_values(&WAITING_STATES),
        },
        cmp("run_at", CmpOp::Lte, now_iso),
    ]);
    [
        filtered(open, Some("run_at"), false, Some(limit)),
        filtered(dead(), Some("finished_at"), true, Some(limit)),
        filtered(due, None, false, None),
        filtered(dead(), None, false, None),
    ]
}

/// What needs an operator in the queue, filtered by the database.
///
/// Not a window over [`list`]: `done` rows are kept for a week and `dead` ones
/// for good, so for any queue with some history the 500 oldest rows `list`
/// returns are all finished, and a backlog or a job that died a minute ago
/// never reached the overview. Here the open rows and the recent dead ones are
/// two queries of their own, and the totals are counted, not read.
pub fn attention(
    now_iso: &str,
    dead_since_iso: &str,
    limit: usize,
) -> Result<QueueAttention, String> {
    if db::is_sql() {
        let [open, dead, due, dead_count] = attention_queries(now_iso, dead_since_iso, limit);
        return Ok(QueueAttention {
            open: db::sql::select(&open)?,
            dead: db::sql::select(&dead)?,
            due: db::sql::count(&due)?.max(0) as u64,
            dead_since: db::sql::count(&dead_count)?.max(0) as u64,
        });
    }
    let quoted = |states: &[&str]| {
        states
            .iter()
            .map(|s| format!("\"{s}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let now = escape_sdbql(now_iso);
    let since = escape_sdbql(dead_since_iso);
    let open_filter = format!("doc.state IN [{}]", quoted(&OPEN_STATES));
    let dead_filter = format!("doc.state == \"dead\" AND doc.finished_at >= \"{since}\"");
    let due_filter = format!(
        "doc.state IN [{}] AND doc.run_at <= \"{now}\"",
        quoted(&WAITING_STATES)
    );
    let count = |filter: &str| -> Result<u64, String> {
        let sdbql = format!("RETURN LENGTH(FOR doc IN {JOBS_COLLECTION} FILTER {filter} RETURN 1)");
        let rows = crud::exec_query(JOBS_COLLECTION, sdbql)?;
        Ok(rows.first().and_then(|v| v.as_u64()).unwrap_or(0))
    };
    Ok(QueueAttention {
        open: crud::exec_query(
            JOBS_COLLECTION,
            format!(
                "FOR doc IN {JOBS_COLLECTION} FILTER {open_filter} \
                 SORT doc.run_at ASC LIMIT {limit} RETURN doc"
            ),
        )?,
        dead: crud::exec_query(
            JOBS_COLLECTION,
            format!(
                "FOR doc IN {JOBS_COLLECTION} FILTER {dead_filter} \
                 SORT doc.finished_at DESC LIMIT {limit} RETURN doc"
            ),
        )?,
        due: count(&due_filter)?,
        dead_since: count(&dead_filter)?,
    })
}

/// Distinct queue names across non-terminal rows.
///
/// Excludes terminal rows in the *query* rather than after the fact. Filtering a
/// `list(None)` window meant 500 retained `done`/`dead` rows filled it and this
/// returned `[]` — the dashboard's queue filter emptied itself as history built
/// up.
pub fn queues() -> Result<Vec<serde_json::Value>, String> {
    // Grouped, not listed: the answer is bounded by the number of distinct
    // queues (a handful), so the database must not be asked for one document
    // per pending job. On a large backlog, `SELECT doc` here loaded the whole
    // table into memory every time the dashboard rendered its queue filter.
    let rows = if db::is_sql() {
        let mut query = list_query(JOBS_COLLECTION, BTreeMap::new(), None, None);
        query.hash_filter = Some(db::hash_filter::HashFilter::In {
            field: "state".to_string(),
            values: string_values(&OPEN_STATES),
        });
        db::sql::group_by(&query, &["queue".to_string()], &[])?
    } else {
        let sdbql = format!(
            "FOR doc IN {} FILTER doc.state NOT IN [\"done\", \"dead\", \"cancelled\"] \
             COLLECT queue = doc.queue RETURN {{queue: queue}}",
            JOBS_COLLECTION
        );
        crud::exec_query(JOBS_COLLECTION, sdbql)?
    };
    let mut seen: Vec<String> = Vec::new();
    for row in rows {
        if let Some(q) = row.get("queue").and_then(|v| v.as_str()) {
            if !seen.iter().any(|s| s == q) {
                seen.push(q.to_string());
            }
        }
    }
    Ok(seen.into_iter().map(serde_json::Value::String).collect())
}

/// Cancel a not-yet-running job. Errors when it is already running or terminal
/// so a caller never believes it stopped work that is actually in flight.
///
/// Unlike a dead job, a cancelled row cannot be retried between the state
/// transition and deletion, even if cleanup fails. It is marked only while waiting,
/// then removed: a poller claiming it between our read and our write wins,
/// and the cancel says the job runs instead of answering that it stopped it.
pub fn cancel(id: &str) -> Result<bool, String> {
    let Some(doc) = get(id)? else {
        return Ok(false);
    };
    if !doc.state.is_cancellable() {
        return Err(not_now(id, doc.state, "cancelled"));
    }
    let stopped = patch_job_if(
        id,
        "state",
        &["pending", "scheduled", "failed"],
        serde_json::json!({
            "state": JobState::Cancelled.as_str(),
            "last_error": "cancelled",
            "finished_at": super::now_iso(),
        }),
    )?;
    if !stopped {
        return match get(id)? {
            Some(now) => Err(not_now(id, now.state, "cancelled")),
            None => Ok(false),
        };
    }
    if db::is_sql() {
        db::sql::delete(JOBS_COLLECTION, id)?;
    } else {
        crud::exec_delete(JOBS_COLLECTION, id)?;
    }
    Ok(true)
}

/// Why `cancel` / `retry` refuse a job in `state`.
fn not_now(id: &str, state: JobState, what: &str) -> String {
    format!("job {id} is {} and cannot be {what}", state.as_str())
}

/// Mark a job finished successfully. False when this process no longer held
/// it (see [`patch_held_job`]): the row is left to the worker that does.
pub fn complete(doc: &JobDoc) -> Result<bool, String> {
    patch_held_job(
        doc,
        serde_json::json!({
            "state": JobState::Done.as_str(),
            "finished_at": super::now_iso(),
            "locked_by": serde_json::Value::Null,
            "locked_until": serde_json::Value::Null,
            "last_error": serde_json::Value::Null,
        }),
    )
}

/// Once a `deliver_later` mail has been sent, its body leaves the job row.
///
/// The row stays for the retention window (a week), and the body of a
/// password-reset, confirmation or sign-in mail is its link — the one secret
/// the application otherwise stores only as a digest. Who it went to and its
/// subject stay, for whoever reads the job list.
pub fn forget_delivered_mail(doc: &JobDoc) -> Result<(), String> {
    if doc.handler != "__MailDelivery" {
        return Ok(());
    }
    // The whole `args`, rebuilt: what is kept, kept by name, and what goes,
    // set to null. A patch of the three keys alone means two things on two
    // stores — SoliDB replaces a top-level field with what it is given (the
    // recipient and the subject would go too), the SQL adapters merge (and
    // only a null removes a key). Written this way both end with the same
    // row.
    let mut args = match &doc.args {
        serde_json::Value::Object(map) => map.clone(),
        _ => serde_json::Map::new(),
    };
    for gone in ["html", "text", "attachments"] {
        args.insert(gone.to_string(), serde_json::Value::Null);
    }
    args.insert("body_forgotten".to_string(), serde_json::Value::Bool(true));
    patch_job(
        &doc.key,
        serde_json::json!({ "args": serde_json::Value::Object(args) }),
    )
}

/// What [`fail`] did with a job that raised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Scheduled again, after a backoff.
    Retrying,
    /// Its retries are spent: `dead`.
    Buried,
    /// This process no longer held it: another worker took it back after
    /// its lease ran out, and the outcome is that worker's to record.
    NotHeld,
}

/// Record a failure: schedule the next retry, or bury the job when its retry
/// budget is spent — while this process still holds the job.
pub fn fail(doc: &JobDoc, error: &str) -> Result<Failure, String> {
    let retryable = doc.attempts <= doc.max_retries;
    // Errors can be enormous (stack traces, HTML bodies); keep rows bounded.
    let trimmed = truncate_chars(error, 2000);
    let patch = if retryable {
        let delay = super::backoff_secs(doc.attempts, &doc.key);
        serde_json::json!({
            "state": JobState::Failed.as_str(),
            "run_at": super::iso_from_unix(super::unix_now() + delay),
            "last_error": trimmed,
            "locked_by": serde_json::Value::Null,
            "locked_until": serde_json::Value::Null,
        })
    } else {
        serde_json::json!({
            "state": JobState::Dead.as_str(),
            "finished_at": super::now_iso(),
            "last_error": trimmed,
            "locked_by": serde_json::Value::Null,
            "locked_until": serde_json::Value::Null,
        })
    };
    Ok(match (patch_held_job(doc, patch)?, retryable) {
        (false, _) => Failure::NotHeld,
        (true, true) => Failure::Retrying,
        (true, false) => Failure::Buried,
    })
}

/// Re-queue a `failed` or `dead` job so a worker will pick it up again.
///
/// Resets the lease and `finished_at` but keeps `attempts` and `last_error`
/// so the dashboard can still show why it died. Returns `false` when the id
/// is unknown.
pub fn retry(id: &str) -> Result<bool, String> {
    let Some(doc) = get(id)? else {
        return Ok(false);
    };
    if !doc.state.is_retryable() {
        return Err(not_now(id, doc.state, "retried"));
    }
    // A mail whose body was removed (delivered, or given up on) has nothing
    // left to send: retried, it would go out empty.
    if doc.args.get("body_forgotten").and_then(|v| v.as_bool()) == Some(true) {
        return Err(format!(
            "job {id} is a mail whose body was removed and cannot be retried — send it again"
        ));
    }
    // Only from the state just read: a `failed` row falls due and is claimed
    // on its own; set back to `pending` under a running worker, it would be
    // claimed a second time beside it.
    let requeued = patch_job_if(
        id,
        "state",
        &[doc.state.as_str()],
        serde_json::json!({
            "state": JobState::Pending.as_str(),
            "run_at": super::now_iso(),
            "locked_by": serde_json::Value::Null,
            "locked_until": serde_json::Value::Null,
            "finished_at": serde_json::Value::Null,
        }),
    )?;
    if !requeued {
        return match get(id)? {
            Some(now) => Err(not_now(id, now.state, "retried")),
            None => Ok(false),
        };
    }
    Ok(true)
}

/// Push the lease of an in-flight job out by `lease_secs`, so a long job is not
/// reclaimed by another poller while it is still running. `token` is the
/// claim's `locked_by`: a job another worker took back keeps that worker's
/// lease. False when the claim no longer holds.
pub fn renew_lease(id: &str, token: &str, lease_secs: i64) -> Result<bool, String> {
    patch_job_if(
        id,
        "locked_by",
        &[token],
        serde_json::json!({
            "locked_until": super::iso_from_unix(super::unix_now() + lease_secs),
        }),
    )
}

/// Delete `done` rows finished before `older_than_iso`. Returns rows removed.
pub fn prune_done(older_than_iso: &str) -> Result<usize, String> {
    // Scoped at the database, not filtered out of `list`'s 500-row window.
    // Scanning that window meant retention stopped working entirely once 500
    // retained `dead` rows accumulated — `dead` is terminal and never pruned, so
    // it filled the window permanently and no `done` row was ever seen again.
    if db::is_sql() {
        // `delete_all` reports the affected-row count itself, so there is no
        // pre-`SELECT` here: counting first would materialise every doomed
        // row's whole document just to learn how many there are, and a
        // retention tick runs against the entire backlog.
        let removed = db::sql::delete_all(&prune_query(older_than_iso))?;
        return Ok(removed as usize);
    }

    let sdbql = format!(
        "FOR doc IN {} FILTER doc.state == \"done\" AND doc.finished_at < \"{}\" \
         RETURN doc._key",
        JOBS_COLLECTION,
        escape_sdbql(older_than_iso)
    );
    let mut removed = 0usize;
    for row in crud::exec_query(JOBS_COLLECTION, sdbql)? {
        if let Some(key) = row.as_str() {
            if crud::exec_delete(JOBS_COLLECTION, key).is_ok() {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// `state == "done" AND finished_at < cutoff`, as a portable query.
fn prune_query(older_than_iso: &str) -> db::ListQuery {
    let mut query = list_query(JOBS_COLLECTION, BTreeMap::new(), None, None);
    query.hash_filter = Some(db::hash_filter::HashFilter::And(vec![
        db::hash_filter::HashFilter::Cmp {
            field: "state".to_string(),
            op: db::hash_filter::CmpOp::Eq,
            value: serde_json::Value::String("done".to_string()),
        },
        db::hash_filter::HashFilter::Cmp {
            field: "finished_at".to_string(),
            op: db::hash_filter::CmpOp::Lt,
            value: serde_json::Value::String(older_than_iso.to_string()),
        },
    ]));
    query
}

// ---------- cron rows ----------

/// Upsert a cron definition keyed by `name`. The deterministic `_key` makes
/// concurrent boot-time upserts across workers converge instead of duplicating.
pub fn upsert_cron(
    name: &str,
    expression: &str,
    handler: &str,
    args: serde_json::Value,
    next_run_at: &str,
) -> Result<String, String> {
    let existing = get_cron(name)?;
    let doc = serde_json::json!({
        "_key": name,
        "name": name,
        "cron_expression": expression,
        "handler": handler,
        "args": args,
        "enabled": true,
        // Preserve schedule position on re-declare so a redeploy doesn't
        // re-fire a schedule that already ran in this window.
        "last_run_at": existing
            .as_ref()
            .and_then(|d| d.get("last_run_at").cloned())
            .unwrap_or(serde_json::Value::Null),
        "next_run_at": next_run_at,
    });
    if existing.is_some() {
        let mut patch = serde_json::json!({
            "cron_expression": expression,
            "handler": handler,
            "args": doc["args"].clone(),
            "enabled": true,
        });
        // A new expression moves the next run; the same one keeps its position.
        let unchanged = existing
            .as_ref()
            .and_then(|d| d.get("cron_expression"))
            .is_some_and(|was| was == expression);
        if !unchanged {
            patch["next_run_at"] = doc["next_run_at"].clone();
        }
        update_cron(name, patch)?;
    } else if db::is_sql() {
        db::sql::ensure_table(CRON_COLLECTION)?;
        ensure_sql_indexes(CRON_COLLECTION, &["next_run_at", "enabled"]);
        db::sql::insert(CRON_COLLECTION, Some(name), doc)?;
    } else {
        crud::exec_insert(CRON_COLLECTION, Some(name), doc)?;
    }
    Ok(name.to_string())
}

pub fn get_cron(name: &str) -> Result<Option<serde_json::Value>, String> {
    if db::is_sql() {
        return db::sql::get(CRON_COLLECTION, name);
    }
    Ok(crud::exec_get(CRON_COLLECTION, name).ok())
}

pub fn list_crons() -> Result<Vec<serde_json::Value>, String> {
    if db::is_sql() {
        let q = list_query(CRON_COLLECTION, BTreeMap::new(), Some("name"), None);
        return db::sql::select(&q);
    }
    let sdbql = format!(
        "FOR doc IN {} SORT doc.name ASC RETURN doc",
        CRON_COLLECTION
    );
    crud::exec_query(CRON_COLLECTION, sdbql)
}

pub fn update_cron(name: &str, fields: serde_json::Value) -> Result<(), String> {
    if db::is_sql() {
        if fields.get("args").is_some_and(|v| v.is_object()) {
            // SQL merge patches recursively combine objects. Remove the old
            // payload under the row lock and replace it in the same transaction.
            db::sql::begin_transaction(None)?;
            let result = db::sql::update_row(
                CRON_COLLECTION,
                name,
                serde_json::json!({"args":null}),
                true,
            )
            .and_then(|mut row| {
                if let (Some(dst), Some(src)) = (row.as_object_mut(), fields.as_object()) {
                    dst.extend(src.clone());
                }
                db::sql::update_row(CRON_COLLECTION, name, row, false)
            });
            match result {
                Ok(_) => db::sql::commit_transaction()?,
                Err(error) => {
                    db::sql::rollback_transaction()
                        .map_err(|e| format!("{error}, rollback failed: {e}"))?;
                    return Err(error);
                }
            }
        } else {
            db::sql::update_row(CRON_COLLECTION, name, fields, true)?;
        }
    } else {
        crud::exec_update(CRON_COLLECTION, name, fields, true)?;
    }
    Ok(())
}

pub fn delete_cron(name: &str) -> Result<(), String> {
    if db::is_sql() {
        if !db::sql::delete(CRON_COLLECTION, name)? {
            return Err(format!("schedule {name:?} not found"));
        }
    } else {
        crud::exec_delete(CRON_COLLECTION, name)?;
    }
    Ok(())
}

/// Escape a value interpolated into an SDBQL string literal.
fn escape_sdbql(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdbql_escaping_neutralizes_quotes_and_backslashes() {
        assert_eq!(escape_sdbql("plain"), "plain");
        assert_eq!(escape_sdbql("a\"b"), "a\\\"b");
        assert_eq!(escape_sdbql("a\\b"), "a\\\\b");
    }

    #[test]
    fn error_truncation_is_char_safe() {
        let long = "é".repeat(3000);
        let out = truncate_chars(&long, 2000);
        assert_eq!(out.chars().count(), 2001); // 2000 + ellipsis
        assert!(out.ends_with('…'));
        // Short strings pass through untouched.
        assert_eq!(truncate_chars("boom", 2000), "boom");
    }

    #[test]
    fn list_query_carries_eq_filters_and_order() {
        let mut eq = BTreeMap::new();
        eq.insert("queue".to_string(), serde_json::json!("mail"));
        let q = list_query(JOBS_COLLECTION, eq, Some("run_at"), Some(10));
        assert_eq!(q.table, JOBS_COLLECTION);
        assert_eq!(q.eq_filters.get("queue"), Some(&serde_json::json!("mail")));
        assert_eq!(q.order_field.as_deref(), Some("run_at"));
        assert_eq!(q.limit, Some(10));
        // Jobs must never be hidden by the soft-delete scope.
        assert!(matches!(q.soft_delete, db::SqlSoftDeleteMode::WithDeleted));
    }

    /// The SQL compiler rejects any `filter_sdbql` that isn't the hash-equality
    /// shape matching its binds. An unfiltered list must therefore carry no
    /// filter at all — a placeholder string made every unfiltered read
    /// (`Job.list()`, `Job.queues()`, the cron tick, pruning) fail on SQL.
    #[test]
    fn list_query_filters_are_compiler_portable() {
        use crate::db::sql_compile::assert_portable_filter;

        let unfiltered = list_query(JOBS_COLLECTION, BTreeMap::new(), Some("run_at"), Some(500));
        assert!(
            unfiltered.filter_sdbql.is_none(),
            "no filters → no filter string"
        );
        assert_portable_filter(unfiltered.filter_sdbql.as_deref(), &unfiltered.eq_filters)
            .expect("unfiltered list must compile on SQL");

        let mut eq = BTreeMap::new();
        eq.insert("queue".to_string(), serde_json::json!("mail"));
        let filtered = list_query(JOBS_COLLECTION, eq, Some("run_at"), None);
        assert_eq!(
            filtered.filter_sdbql.as_deref(),
            Some("doc.queue == @queue"),
            "filter text must be derived from the binds"
        );
        assert_portable_filter(filtered.filter_sdbql.as_deref(), &filtered.eq_filters)
            .expect("filtered list must compile on SQL");
    }
}
