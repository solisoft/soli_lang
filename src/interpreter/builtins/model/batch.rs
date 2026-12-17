//! Request-coalescing batch context for `grouped(fn() { ... })`.
//!
//! While a batch is active, terminal model reads (`.all`, `.count`, `.first`,
//! `find`, …) register their AQL plus a row→`Value` transform instead of
//! issuing an HTTP request, and return a [`Value::Deferred`] placeholder. When
//! the batch flushes, every pending query is combined into a single
//!
//! ```text
//! LET _b0 = (…) LET _b1 = (…) … RETURN [_b0, _b1, …]
//! ```
//!
//! statement and executed in one round-trip; each subquery result then feeds
//! its transform and fills the corresponding deferred cell.
//!
//! Each registered query is a complete standalone statement (a `FOR … RETURN`
//! block, or a scalar `RETURN <expr>` for `count`). When embedded as a
//! parenthesised subquery, a leading top-level `RETURN ` is stripped so the
//! body is a valid subquery expression — see [`build_combined_query`].
//!
//! D1 takes SQL, not SDBQL, so a read on a D1 connection is deferred whole
//! instead ([`defer_on_d1`]): the flush re-runs those reads under
//! [`crate::db::d1::coalesce`], which sends their statements in one `batch()`.
//!
//! A flush happens at block end (see the `grouped` interceptor in
//! `executor/calls/function.rs`) or the first time a deferred result is read
//! inside the block — the "auto-flush" behaviour. Auto-flush is driven by the
//! read sites calling [`force`] / [`flush_current`].

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use crate::interpreter::value::{DeferredCell, Value};

/// Transform a subquery's raw JSON rows into the `Value` the terminal method
/// would normally return. May fail (e.g. `find` raising `RecordNotFound` on an
/// empty result); the error surfaces when the deferred is forced.
type Transform = Box<dyn Fn(Vec<serde_json::Value>) -> Result<Value, String>>;

struct PendingQuery {
    aql: String,
    binds: HashMap<String, serde_json::Value>,
    transform: Transform,
    cell: Rc<RefCell<DeferredCell>>,
    /// The `.timeout(secs)` override that was in force when this query was
    /// registered, captured because the builder's guard drops as soon as
    /// registration returns — long before the batch flushes.
    timeout_secs: Option<f64>,
}

/// A read on a D1 connection, kept whole until the flush.
struct PendingD1Read {
    connection: String,
    run: Box<dyn Fn() -> Result<Value, String>>,
    cell: Rc<RefCell<DeferredCell>>,
}

struct BatchState {
    pending: Vec<PendingQuery>,
    d1_reads: Vec<PendingD1Read>,
    /// The cells of every read this block has run, for [`end`] to find the
    /// failures nobody was told about.
    flushed: Vec<Rc<RefCell<DeferredCell>>>,
}

crate::request_local! {
    static BATCH: RefCell<Option<BatchState>> = const { RefCell::new(None) };

    /// Nesting depth of `grouped(fn() { ... })` blocks executing on this thread.
    ///
    /// Tracked separately from [`BATCH`] because interactive `--dev` runs the
    /// block *without* a batch (see [`should_coalesce`]), so `is_active()` is
    /// false there even though the reads are inside a `grouped` block. The dev
    /// bar needs the distinction: reads the author already grouped must not be
    /// reported as coalescing opportunities.
    static GROUPED_DEPTH: Cell<usize> = const { Cell::new(0) };

    /// Set while deferred D1 reads run at flush time, so they run instead of
    /// deferring themselves again.
    static FLUSHING_D1: Cell<bool> = const { Cell::new(false) };
}

/// Whether a `grouped {}` batch is currently collecting queries.
#[inline]
pub fn is_active() -> bool {
    BATCH.with(|b| b.borrow().is_some())
}

/// Whether `grouped(fn() { ... })` should actually coalesce, given the two
/// process-level flags.
///
/// Interactive `--dev` deliberately does *not* coalesce: each read fires (and
/// logs) as its own natural statement instead of one combined
/// `LET … RETURN […]` that is hard to read in the dev query log.
///
/// The test runner is the exception. It serves the app with `--dev` (so the
/// query log is populated for `assert_query_count` and friends), but a spec has
/// to exercise the **production** shape — otherwise the whole coalescing path
/// goes untested and a query-count assertion measures dev's un-coalesced number
/// rather than the round-trips production will make. `soli test` children carry
/// the runner's token, which `main.rs` translates into the in-process flag
/// behind `is_test_runner_process`, so they coalesce despite `--dev`.
pub fn should_coalesce(dev_mode: bool, test_runner: bool) -> bool {
    !dev_mode || test_runner
}

/// Enter a `grouped` block for bookkeeping purposes. Paired with [`exit_block`],
/// and incremented in **both** modes — coalescing or not — so the query log can
/// tell a deliberately-grouped read from a stray one.
#[inline]
pub fn enter_block() {
    GROUPED_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
}

/// Leave a `grouped` block. Saturating so an unbalanced call can never wrap.
#[inline]
pub fn exit_block() {
    GROUPED_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
}

/// Whether execution is currently inside a `grouped(fn() { ... })` block,
/// regardless of whether that block is coalescing.
#[inline]
pub fn in_block() -> bool {
    GROUPED_DEPTH.with(|d| d.get() > 0)
}

/// Drop a batch and a block depth that a panic left behind. A `grouped` block
/// interrupted by a panic never ran its `end`, so the next request on the
/// worker would defer its reads into the dead request's batch.
pub fn discard_stale() {
    BATCH.with(|b| b.borrow_mut().take());
    GROUPED_DEPTH.with(|d| d.set(0));
    FLUSHING_D1.with(|f| f.set(false));
}

/// Run a `grouped` block, sharing begin/join/flush with both engines.
///
/// `run` is the block body. `on_flush_err` turns a final-flush failure into
/// the caller's error type. Nested `grouped` joins the outer batch; `--dev`
/// without the test-runner flag skips coalescing (`coalesce == false`).
///
/// The block's own value is read by its end: `grouped(fn() { Post.find_by(…) })`
/// answers the record or nil, not the pending read.
pub fn with_grouped_block<E>(
    coalesce: bool,
    run: impl FnOnce() -> Result<Value, E>,
    on_flush_err: impl FnOnce(String) -> E,
) -> Result<Value, E> {
    enter_block();
    if is_active() || !coalesce {
        let result = run();
        exit_block();
        return result;
    }
    begin();
    let outcome = match run() {
        Ok(value) => end()
            .and_then(|()| value.force_checked())
            .map_err(on_flush_err),
        Err(err) => {
            // ignored: the block's own error is raised
            let _ = end();
            Err(err)
        }
    };
    exit_block();
    outcome
}

/// Begin a batch. Returns `true` if this call started a *new* batch (the caller
/// owns it and must call [`end`]); returns `false` if a batch was already
/// active (a nested `grouped` joins the outer one and must NOT end it).
pub fn begin() -> bool {
    BATCH.with(|b| {
        let mut slot = b.borrow_mut();
        if slot.is_some() {
            false
        } else {
            *slot = Some(BatchState {
                pending: Vec::new(),
                d1_reads: Vec::new(),
                flushed: Vec::new(),
            });
            true
        }
    })
}

/// End the batch owned by this caller: flush any still-pending queries, then
/// clear the context. Returns `Err` if the final flush failed.
pub fn end() -> Result<(), String> {
    let mut res = flush_inner();
    // A read registered while that flush ran (a preload reaching another
    // store) is run too, not left unanswered: a few rounds at most.
    for _ in 0..8 {
        let more = BATCH.with(|b| {
            b.borrow()
                .as_ref()
                .is_some_and(|state| !state.pending.is_empty() || !state.d1_reads.is_empty())
        });
        if !more {
            break;
        }
        res = res.and(flush_inner());
    }
    // Still pending after that: not run, so not nil — failed.
    BATCH.with(|b| {
        if let Some(state) = b.borrow_mut().as_mut() {
            let leftover: Vec<_> = state
                .pending
                .iter()
                .map(|pq| pq.cell.clone())
                .chain(state.d1_reads.iter().map(|read| read.cell.clone()))
                .collect();
            for cell in leftover {
                cell.borrow_mut().failed =
                    Some("grouped: a read was still pending when the block ended".to_string());
                state.flushed.push(cell);
            }
        }
    });
    let flushed = BATCH.with(|b| b.borrow_mut().take().map(|state| state.flushed));
    // A read that failed and reached nobody who could raise it — never
    // read, or read where there is no error channel (a condition, a view) —
    // is raised here: the block does not finish on a nil that is a failure.
    // One that was raised to its reader has been dealt with there.
    let unheard = flushed.unwrap_or_default().into_iter().find_map(|cell| {
        let cell = cell.borrow();
        match (&cell.failed, cell.delivered) {
            (Some(error), false) => Some(error.clone()),
            // Neither answered nor failed: a read that was never run is not
            // nil either.
            (None, _) if cell.resolved.is_none() => {
                Some("grouped: a read of the block was never answered".to_string())
            }
            _ => None,
        }
    });
    match unheard {
        Some(error) => Err(error),
        None => res,
    }
}

/// Register a query for coalescing and return its `Value::Deferred` placeholder.
/// Must only be called while [`is_active`]; callers gate on it.
pub fn register(
    aql: String,
    binds: HashMap<String, serde_json::Value>,
    transform: Transform,
) -> Value {
    let cell = Rc::new(RefCell::new(DeferredCell::default()));
    BATCH.with(|b| {
        if let Some(state) = b.borrow_mut().as_mut() {
            state.pending.push(PendingQuery {
                aql,
                binds,
                transform,
                cell: cell.clone(),
                timeout_secs: super::crud::current_db_timeout().map(|d| d.as_secs_f64()),
            });
        }
    });
    Value::Deferred(cell)
}

/// Defer `run`, a read, when a batch is collecting and `connection` (the
/// active one when `None`) is on D1; `None` means run it now. The read runs at
/// flush time on that connection, together with the block's other D1 reads.
pub fn defer_on_d1(
    connection: Option<&str>,
    run: impl Fn() -> Result<Value, String> + 'static,
) -> Option<Value> {
    if !is_active() || FLUSHING_D1.with(Cell::get) {
        return None;
    }
    let connection = connection
        .map(str::to_string)
        .unwrap_or_else(crate::db::active_connection_name);
    let adapter = crate::db::with_connection(&connection, crate::db::active_adapter);
    if adapter != Ok(crate::db::Adapter::D1) {
        return None;
    }
    let cell = Rc::new(RefCell::new(DeferredCell::default()));
    BATCH.with(|b| {
        if let Some(state) = b.borrow_mut().as_mut() {
            state.d1_reads.push(PendingD1Read {
                connection,
                run: Box::new(run),
                cell: cell.clone(),
            });
        }
    });
    Some(Value::Deferred(cell))
}

/// Resolve a deferred cell, flushing the pending batch first if needed.
/// Propagates a flush/transform error (e.g. `find`'s `RecordNotFound`).
pub fn force(cell: &Rc<RefCell<DeferredCell>>) -> Result<Value, String> {
    if cell.borrow().resolved.is_none() && cell.borrow().failed.is_none() {
        // What failed is written on the cells it failed for: this reader
        // answers for its own (ignored: read on the next line).
        let _ = flush_inner();
    }
    let failed = cell.borrow().failed.clone();
    if let Some(error) = failed {
        cell.borrow_mut().delivered = true;
        return Err(error);
    }
    Ok(cell.borrow().resolved.clone().unwrap_or(Value::Null))
}

/// Run the reads collected so far, now. A no-op outside a batch or with
/// nothing pending. Used before the tenant changes: a deferred read belongs to
/// the tenant it was made under.
pub fn flush() -> Result<(), String> {
    // The reads this flush is about to run.
    let mine: Vec<Rc<RefCell<DeferredCell>>> = BATCH.with(|b| match b.borrow().as_ref() {
        Some(state) => state
            .pending
            .iter()
            .map(|pq| pq.cell.clone())
            .chain(state.d1_reads.iter().map(|read| read.cell.clone()))
            .collect(),
        None => Vec::new(),
    });
    let result = flush_inner();
    if let Err(error) = &result {
        // Raised to this caller (a tenant or role switch): delivered — the
        // failure it is told about, on the reads it ran. Rescued there, the
        // block's end does not raise it again. Another failure of the same
        // flush, or an older one nobody heard, still is.
        for cell in &mine {
            let mut cell = cell.borrow_mut();
            if cell.failed.as_ref() == Some(error) {
                cell.delivered = true;
            }
        }
    }
    result
}

/// Best-effort flush used by the `Value` formatting/comparison helpers, which
/// have no error channel. Errors are swallowed here — the real read sites use
/// [`force`], which surfaces them.
pub fn flush_current() {
    // A failure is written on the cells it failed for, and stays
    // undelivered (ignored: [`end`] raises it).
    let _ = flush_inner();
}

/// Combine all currently-pending queries into one statement, execute it in a
/// single round-trip, run each transform, and fill the deferred cells. No-op
/// when nothing is pending. Leaves the batch active (with an empty queue) so
/// queries registered after an auto-flush coalesce into a fresh batch.
/// The timeout a coalesced batch runs under: the largest `.timeout(secs)` any
/// query in it asked for, or `None` when none did.
///
/// The batch is a single HTTP request, so taking the minimum would time out the
/// very query that asked for more room, and ignoring the overrides entirely
/// would silently cap a grouped block at the client default.
fn batch_timeout(pending: &[PendingQuery]) -> Option<f64> {
    pending
        .iter()
        .filter_map(|pq| pq.timeout_secs)
        .fold(None, |acc, s| Some(acc.map_or(s, |a: f64| a.max(s))))
}

fn flush_inner() -> Result<(), String> {
    let (pending, d1_reads) = BATCH.with(|b| match b.borrow_mut().as_mut() {
        Some(state) => (
            std::mem::take(&mut state.pending),
            std::mem::take(&mut state.d1_reads),
        ),
        None => (Vec::new(), Vec::new()),
    });
    BATCH.with(|b| {
        if let Some(state) = b.borrow_mut().as_mut() {
            state
                .flushed
                .extend(pending.iter().map(|pq| pq.cell.clone()));
            state
                .flushed
                .extend(d1_reads.iter().map(|read| read.cell.clone()));
        }
    });
    let d1 = flush_d1(d1_reads);
    let result = flush_solidb(pending).and(d1);
    // Only the failures are worth keeping: a block that reads in a loop
    // would otherwise hold every row set it ever loaded until its end.
    BATCH.with(|b| {
        if let Some(state) = b.borrow_mut().as_mut() {
            // (One not answered yet stays too: it belongs to a flush still
            // running, and may fail.)
            state.flushed.retain(|cell| {
                let cell = cell.borrow();
                cell.failed.is_some() || cell.resolved.is_none()
            });
        }
    });
    result
}

/// Run the deferred D1 reads, their statements coalesced, and fill their
/// cells. Every read gets its value; the first error is returned.
fn flush_d1(reads: Vec<PendingD1Read>) -> Result<(), String> {
    if reads.is_empty() {
        return Ok(());
    }
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            FLUSHING_D1.with(|f| f.set(false));
        }
    }
    FLUSHING_D1.with(|f| f.set(true));
    let _done = Done;
    let results: Vec<Result<Value, String>> = crate::db::d1::coalesce(|| {
        reads
            .iter()
            .map(|read| crate::db::with_connection(&read.connection, || (read.run)()))
            .collect()
    });
    let mut first_error = None;
    for (read, result) in reads.iter().zip(results) {
        match result {
            Ok(value) => read.cell.borrow_mut().resolved = Some(value),
            Err(e) => {
                read.cell.borrow_mut().failed = Some(e.clone());
                first_error.get_or_insert(e);
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn flush_solidb(pending: Vec<PendingQuery>) -> Result<(), String> {
    if pending.is_empty() {
        return Ok(());
    }

    let _db_timeout = super::crud::scoped_db_timeout(batch_timeout(&pending));

    // Single query: skip the LET/RETURN wrapper — run it directly so the dev
    // query log shows the natural statement and there's no array unwrapping.
    if pending.len() == 1 {
        let pq = pending.into_iter().next().unwrap();
        let binds = if pq.binds.is_empty() {
            None
        } else {
            Some(pq.binds)
        };
        let outcome = super::crud::exec_async_query_with_binds(pq.aql, binds)
            .and_then(|rows| (pq.transform)(rows));
        return match outcome {
            Ok(value) => {
                pq.cell.borrow_mut().resolved = Some(value);
                Ok(())
            }
            Err(error) => {
                pq.cell.borrow_mut().failed = Some(error.clone());
                Err(error)
            }
        };
    }

    let (combined, merged_binds) = build_combined_query(&pending);
    let binds_opt = if merged_binds.is_empty() {
        None
    } else {
        Some(merged_binds)
    };
    let result = match super::crud::exec_async_query_with_binds(combined, binds_opt) {
        Ok(result) => result,
        Err(error) => {
            // One statement: it failed for every read in it.
            for pq in &pending {
                pq.cell.borrow_mut().failed = Some(error.clone());
            }
            return Err(error);
        }
    };

    // The top-level `RETURN [_b0, _b1, …]` yields a single row that is the
    // array of subquery results.
    let row = result.into_iter().next().unwrap_or(serde_json::Value::Null);
    let subresults: Vec<serde_json::Value> = match row {
        serde_json::Value::Array(a) => a,
        serde_json::Value::Null => Vec::new(),
        other => vec![other],
    };

    // One sub-result per read, or the answer is not the one that was asked
    // for: a read left without its own would be read as "no rows".
    if subresults.len() != pending.len() {
        let error = format!(
            "grouped: {} reads were sent and {} answers came back",
            pending.len(),
            subresults.len()
        );
        for pq in &pending {
            pq.cell.borrow_mut().failed = Some(error.clone());
        }
        return Err(error);
    }
    if super::query_log::is_enabled() {
        let count = subresults
            .iter()
            .map(|value| match value {
                serde_json::Value::Array(a) => a.len() as u64,
                serde_json::Value::Null => 0,
                _ => 1,
            })
            .sum();
        super::query_log::grouped_rows(count);
    }
    let mut first_error = None;
    for (i, pq) in pending.into_iter().enumerate() {
        // Each subquery is wrapped in `(…)`, so its result is an array of the
        // subquery's RETURN rows.
        let rows: Vec<serde_json::Value> = match subresults.get(i).cloned() {
            Some(serde_json::Value::Array(a)) => a,
            Some(serde_json::Value::Null) | None => Vec::new(),
            Some(other) => vec![other],
        };
        // Each read answers for itself: one whose transform refuses (a
        // `find` that missed) does not take the reads after it with it.
        match (pq.transform)(rows) {
            Ok(value) => pq.cell.borrow_mut().resolved = Some(value),
            Err(error) => {
                pq.cell.borrow_mut().failed = Some(error.clone());
                first_error.get_or_insert(error);
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Build the combined `LET … RETURN […]` statement and the merged bind map.
/// Each subquery's binds are prefixed with `b{i}__` to avoid collisions
/// between subqueries that happen to use the same bind name (`@val`, `@active`).
/// A leading top-level `RETURN ` is stripped from each query so scalar reads
/// (`count`, registered as `RETURN <expr>`) become a valid parenthesised
/// subquery `(<expr>)` rather than the invalid `(RETURN <expr>)`.
fn build_combined_query(pending: &[PendingQuery]) -> (String, HashMap<String, serde_json::Value>) {
    let mut lets = String::new();
    let mut merged: HashMap<String, serde_json::Value> = HashMap::new();
    let mut return_items = Vec::with_capacity(pending.len());
    for (i, pq) in pending.iter().enumerate() {
        let prefix = format!("b{}__", i);
        let rewritten = rewrite_binds(&pq.aql, &pq.binds, &prefix);
        for (k, v) in &pq.binds {
            merged.insert(format!("{}{}", prefix, k), v.clone());
        }
        let var = format!("_b{}", i);
        // A parenthesised subquery must be an expression or a `FOR…RETURN`
        // block, never a bare top-level `RETURN`. Scalar reads (`count`)
        // register their standalone form `RETURN <expr>` (valid when run
        // alone); strip the leading `RETURN ` so the subquery is just
        // `<expr>`, which evaluates to the scalar and lands in `_bi`. Only the
        // leading prefix is removed — an inner `RETURN` (e.g. inside a
        // `LENGTH(FOR … RETURN 1)` count) is untouched.
        let body = rewritten
            .strip_prefix("RETURN ")
            .unwrap_or(rewritten.as_str());
        lets.push_str("LET ");
        lets.push_str(&var);
        lets.push_str(" = (");
        lets.push_str(body);
        lets.push_str(")\n");
        return_items.push(var);
    }
    let combined = format!("{}RETURN [{}]", lets, return_items.join(", "));
    (combined, merged)
}

/// Rewrite every `@name` bind reference in `aql` whose `name` is a key of
/// `binds` to `@{prefix}{name}`. Identifier-boundary aware so `@val` is not
/// matched inside `@validate`. Generated model queries inline collection names
/// (no `@@coll` collection binds), so only single-`@` references occur.
fn rewrite_binds(aql: &str, binds: &HashMap<String, serde_json::Value>, prefix: &str) -> String {
    if binds.is_empty() {
        return aql.to_string();
    }
    let bytes = aql.as_bytes();
    let mut out = String::with_capacity(aql.len() + binds.len() * prefix.len());
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == '@' {
            // Collect the identifier following '@'.
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && is_ident_char(bytes[j] as char) {
                j += 1;
            }
            let name = &aql[start..j];
            if !name.is_empty() && binds.contains_key(name) {
                out.push('@');
                out.push_str(prefix);
                out.push_str(name);
            } else {
                // Not one of our binds (or a `@@` collection bind / lone `@`):
                // copy the `@` and the identifier verbatim.
                out.push('@');
                out.push_str(name);
            }
            i = if name.is_empty() { i + 1 } else { j };
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

#[inline]
fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binds(keys: &[&str]) -> HashMap<String, serde_json::Value> {
        keys.iter()
            .map(|k| (k.to_string(), serde_json::Value::Bool(true)))
            .collect()
    }

    #[test]
    fn coalescing_policy_covers_all_four_modes() {
        // Production: always coalesce.
        assert!(should_coalesce(false, false));
        // Interactive `--dev`: skip, so the query log stays one row per read.
        assert!(!should_coalesce(true, false));
        // Test runner: coalesce *despite* `--dev`, so a spec exercises the
        // production path and query counts reflect real round-trips.
        assert!(should_coalesce(true, true));
        // Runner without dev mode is still production-shaped.
        assert!(should_coalesce(false, true));
    }

    #[test]
    fn grouped_depth_tracks_nesting_and_never_underflows() {
        assert!(!in_block());
        enter_block();
        assert!(in_block());
        enter_block();
        assert!(in_block(), "still inside after a nested enter");
        exit_block();
        assert!(in_block(), "outer block is still open");
        exit_block();
        assert!(!in_block());
        // An unbalanced exit must saturate rather than wrap to usize::MAX,
        // which would mark every later read in the request as grouped.
        exit_block();
        assert!(!in_block());
    }

    #[test]
    fn rewrites_only_matching_bind_names() {
        let aql = "FOR doc IN users FILTER doc.age >= @val RETURN doc";
        let out = rewrite_binds(aql, &binds(&["val"]), "b0__");
        assert_eq!(
            out,
            "FOR doc IN users FILTER doc.age >= @b0__val RETURN doc"
        );
    }

    #[test]
    fn respects_identifier_boundaries() {
        // `@validate` must NOT be rewritten when only `val` is a bind, and
        // `@val` standing alone must be.
        let aql = "FILTER doc.a == @val AND doc.b == @validate";
        let out = rewrite_binds(aql, &binds(&["val"]), "b3__");
        assert_eq!(out, "FILTER doc.a == @b3__val AND doc.b == @validate");
    }

    #[test]
    fn rewrites_multiple_distinct_binds() {
        let aql = "FILTER doc.x == @active AND doc.y IN @ids";
        let out = rewrite_binds(aql, &binds(&["active", "ids"]), "b1__");
        assert_eq!(out, "FILTER doc.x == @b1__active AND doc.y IN @b1__ids");
    }

    #[test]
    fn leaves_query_untouched_when_no_binds() {
        let aql = "FOR doc IN posts RETURN doc";
        let out = rewrite_binds(aql, &HashMap::new(), "b0__");
        assert_eq!(out, aql);
    }

    #[test]
    fn build_combined_prefixes_colliding_binds() {
        // Two subqueries both using `@val` must not collide in the merged map.
        let pending = vec![
            PendingQuery {
                aql: "FOR d IN a FILTER d.k == @val RETURN d".to_string(),
                binds: {
                    let mut m = HashMap::new();
                    m.insert("val".to_string(), serde_json::json!("x"));
                    m
                },
                transform: Box::new(|_| Ok(Value::Null)),
                cell: Rc::new(RefCell::new(DeferredCell::default())),
                timeout_secs: None,
            },
            PendingQuery {
                aql: "FOR d IN b FILTER d.k == @val RETURN d".to_string(),
                binds: {
                    let mut m = HashMap::new();
                    m.insert("val".to_string(), serde_json::json!("y"));
                    m
                },
                transform: Box::new(|_| Ok(Value::Null)),
                cell: Rc::new(RefCell::new(DeferredCell::default())),
                timeout_secs: None,
            },
        ];
        let (combined, merged) = build_combined_query(&pending);
        assert!(combined.contains("LET _b0 = (FOR d IN a FILTER d.k == @b0__val RETURN d)"));
        assert!(combined.contains("LET _b1 = (FOR d IN b FILTER d.k == @b1__val RETURN d)"));
        assert!(combined.trim_end().ends_with("RETURN [_b0, _b1]"));
        assert_eq!(merged.get("b0__val"), Some(&serde_json::json!("x")));
        assert_eq!(merged.get("b1__val"), Some(&serde_json::json!("y")));
    }

    fn pending_with_timeout(secs: Option<f64>) -> PendingQuery {
        PendingQuery {
            aql: "RETURN 1".to_string(),
            binds: HashMap::new(),
            transform: Box::new(|_| Ok(Value::Null)),
            cell: Rc::new(RefCell::new(DeferredCell::default())),
            timeout_secs: secs,
        }
    }

    #[test]
    fn batch_timeout_is_none_when_no_query_asked() {
        let pending = vec![pending_with_timeout(None), pending_with_timeout(None)];
        assert_eq!(batch_timeout(&pending), None);
    }

    #[test]
    fn batch_timeout_takes_the_most_patient_query() {
        // One slow report inside a grouped block must not be capped by the
        // faster reads sharing its request.
        let pending = vec![
            pending_with_timeout(None),
            pending_with_timeout(Some(30.0)),
            pending_with_timeout(Some(120.0)),
            pending_with_timeout(Some(15.0)),
        ];
        assert_eq!(batch_timeout(&pending), Some(120.0));
    }

    #[test]
    fn batch_timeout_ignores_queries_without_an_override() {
        let pending = vec![pending_with_timeout(Some(90.0)), pending_with_timeout(None)];
        assert_eq!(batch_timeout(&pending), Some(90.0));
    }

    #[test]
    fn batch_timeout_of_an_empty_batch_is_none() {
        assert_eq!(batch_timeout(&[]), None);
    }

    fn pending(aql: &str, binds: HashMap<String, serde_json::Value>) -> PendingQuery {
        PendingQuery {
            aql: aql.to_string(),
            binds,
            transform: Box::new(|_| Ok(Value::Null)),
            cell: Rc::new(RefCell::new(DeferredCell::default())),
            timeout_secs: None,
        }
    }

    #[test]
    fn build_combined_unwraps_leading_return_for_scalar_queries() {
        // A scalar `count` read registers `RETURN COLLECTION_COUNT(...)`. When
        // embedded as a parenthesised subquery the bare leading RETURN is
        // invalid AQL, so it must be stripped to the expression. A `FOR…RETURN`
        // read alongside it is wrapped verbatim.
        let plist = vec![
            pending("RETURN COLLECTION_COUNT(\"orders\")", HashMap::new()),
            pending("FOR doc IN orders RETURN doc", HashMap::new()),
        ];
        let (combined, _) = build_combined_query(&plist);
        assert!(combined.contains("LET _b0 = (COLLECTION_COUNT(\"orders\"))"));
        assert!(combined.contains("LET _b1 = (FOR doc IN orders RETURN doc)"));
        // No subquery may begin with a bare RETURN.
        assert!(!combined.contains("(RETURN"));
        assert!(combined.trim_end().ends_with("RETURN [_b0, _b1]"));
    }

    #[test]
    fn build_combined_strips_only_leading_return() {
        // A filtered count is `RETURN LENGTH(FOR … RETURN 1)`. Only the leading
        // RETURN is stripped; the inner `RETURN 1` of the FOR subquery survives.
        let mut binds = HashMap::new();
        binds.insert("val".to_string(), serde_json::json!(1));
        let plist = vec![pending(
            "RETURN LENGTH(FOR doc IN orders FILTER doc.x == @val RETURN 1)",
            binds,
        )];
        let (combined, _) = build_combined_query(&plist);
        assert!(combined
            .contains("LET _b0 = (LENGTH(FOR doc IN orders FILTER doc.x == @b0__val RETURN 1))"));
        assert!(!combined.contains("(RETURN"));
    }
}
