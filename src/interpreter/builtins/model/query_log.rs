//! Per-request database log shared by the dev bar, test client and N+1 checks.
//! Coroutine switches swap the log, counters and weak array references together.

use crate::interpreter::Value;
use crate::performance::{Limits, Metrics};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone)]
pub struct LoggedQuery {
    pub metrics: Metrics,
    pub source: Option<String>,
    pub hydrated: u64,
    pub in_memory: Vec<&'static str>,
    pub document_op: bool,
    pub query: String,
    pub bind_vars: Option<HashMap<String, serde_json::Value>>,
    pub duration_ms: f64,
    /// Whether this query was issued inside a `grouped(fn() { ... })` block.
    ///
    /// Stamped even when the block is not coalescing (interactive `--dev`), so
    /// the dev bar can tell reads the author already grouped from ones that are
    /// still paying a round-trip each. See `batch::in_block`.
    pub grouped: bool,
    /// Whether this query ran on a read replica (`db::roles`). Always
    /// `false` for an app without replicas.
    pub replica: bool,
    /// The `across_tenants("…")` reason this query ran under, when it read a
    /// `tenant_owned` model across tenants (`tenant_guard`).
    pub tenant_bypass: Option<String>,
}

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Most entries a per-request log (queries, HTTP calls, KV commands) keeps.
///
/// These logs are emptied when a request, socket event or job begins; code
/// that runs outside those (a long-lived loop, a job issuing a query per row)
/// would otherwise grow them without bound. Past the cap an entry is counted
/// in `dropped()` instead of stored.
pub const MAX_LOGGED_PER_REQUEST: usize = 10_000;

#[derive(Clone, Copy)]
pub(crate) struct Totals {
    pub returned: Option<u64>,
    pub scanned: Option<u64>,
    pub bytes: Option<u64>,
    pub instantiated: u64,
    pub ms: f64,
}

const ZERO: Totals = Totals {
    returned: Some(0),
    scanned: Some(0),
    bytes: Some(0),
    instantiated: 0,
    ms: 0.,
};

type Origins = HashMap<*const RefCell<Vec<Value>>, (Weak<RefCell<Vec<Value>>>, usize)>;

crate::request_local! {
    static TOTALS: Cell<Totals> = const {Cell::new(ZERO)};
    static ENDPOINT: RefCell<(String,Option<Limits>)> = const {RefCell::new((String::new(),None))};
    static PENDING: Cell<Option<usize>> = const {Cell::new(None)};
    static ORIGINS: RefCell<Origins> = RefCell::new(HashMap::new());
    static LOG: RefCell<Vec<LoggedQuery>> = const { RefCell::new(Vec::new()) };
    static DROPPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

#[inline]
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn clear() {
    LOG.with(|l| l.borrow_mut().clear());
    TOTALS.set(ZERO);
    PENDING.set(None);
    ENDPOINT.set((String::new(), None));
    ORIGINS.with(|origins| origins.borrow_mut().clear());
    DROPPED.with(|d| d.set(0));
}

/// Queries not stored since the last `clear()` because the log was full.
pub fn dropped() -> usize {
    DROPPED.with(|d| d.get())
}

pub fn record(
    query: String,
    bind_vars: Option<HashMap<String, serde_json::Value>>,
    duration_ms: f64,
) {
    measured(query, bind_vars, duration_ms, Metrics::default());
}

pub(crate) fn measured(
    query: String,
    bind_vars: Option<HashMap<String, serde_json::Value>>,
    duration_ms: f64,
    metrics: Metrics,
) {
    // A partial sum is a false assurance, especially on mixed connections.
    fn add(a: Option<u64>, b: Option<u64>) -> Option<u64> {
        a?.checked_add(b?)
    }
    let mut t = TOTALS.get();
    t.returned = add(t.returned, metrics.documents_returned);
    t.scanned = add(t.scanned, metrics.documents_scanned);
    t.bytes = add(t.bytes, metrics.db_bytes);
    t.ms += duration_ms;
    TOTALS.set(t);
    // Note: the matching `span_log::record(SpanKind::Db, …)` is emitted
    // at the actual call site in `crud.rs::exec_async_query_*`, where
    // the original `Instant` is in scope. Recording it here too would
    // produce two db spans per query (one accurate, one back-dated).

    let grouped = super::batch::in_block();
    let replica = crate::db::roles::on_replica();
    let tenant_bypass = super::tenant_guard::active_reason();
    LOG.with(|l| {
        let mut log = l.borrow_mut();
        if log.len() >= MAX_LOGGED_PER_REQUEST {
            DROPPED.with(|d| d.set(d.get() + 1));
            return;
        }
        if !pending() {
            PENDING.set(Some(log.len()));
        }
        log.push(LoggedQuery {
            document_op: matches!(
                query.split_ascii_whitespace().next(),
                Some("GET" | "POST" | "PUT" | "DELETE" | "PATCH")
            ) && query.split_ascii_whitespace().count() == 2,
            source: None,
            hydrated: 0,
            in_memory: Vec::new(),
            metrics,
            query,
            bind_vars,
            duration_ms,
            grouped,
            replica,
            tenant_bypass,
        })
    });
}

pub(crate) fn endpoint(route: String, overrides: Option<Limits>) {
    ENDPOINT.set((route, overrides));
}

pub(crate) fn context() -> (String, Option<Limits>, Totals) {
    let (route, overrides) = ENDPOINT.with(|e| e.borrow().clone());
    (route, overrides, TOTALS.get())
}

/// A grouped read returns a single wrapper array. Account for the actual
/// subquery results once the batch has checked its envelope.
pub(super) fn grouped_rows(rows: u64) {
    let mut t = TOTALS.get();
    t.returned = t.returned.and_then(|n| n.checked_sub(1)?.checked_add(rows));
    TOTALS.set(t);
    if dropped() == 0 {
        LOG.with(|log| {
            if let Some(q) = log.borrow_mut().last_mut() {
                q.metrics.documents_returned = Some(rows);
            }
        });
    }
}

pub(crate) fn instantiated() {
    if !is_enabled() {
        return;
    }
    let mut t = TOTALS.get();
    t.instantiated += 1;
    TOTALS.set(t);
    if dropped() == 0 {
        LOG.with(|log| {
            if let Some(q) = log.borrow_mut().last_mut() {
                q.hydrated += 1;
            }
        });
    }
}

#[inline]
pub(crate) fn pending() -> bool {
    PENDING.get().is_some()
}

/// The VM calls this before fetching the next instruction. Only a statement
/// that did I/O pays for file and frame resolution. No stack values are copied.
pub(crate) fn attribute(source: Option<String>, result: Option<&Value>) {
    let Some(first) = PENDING.get() else {
        return;
    };
    PENDING.set(None);
    LOG.with(|log| {
        let mut log = log.borrow_mut();
        for (index, q) in log.iter_mut().enumerate().skip(first) {
            q.source = source.clone();
            if let Some(Value::Array(rows)) = result {
                if q.metrics.documents_returned.is_some_and(|n| n > 0)
                    && !q
                        .query
                        .split_ascii_whitespace()
                        .any(|w| w.eq_ignore_ascii_case("limit"))
                {
                    ORIGINS.with(|origins| {
                        origins
                            .borrow_mut()
                            .insert(Rc::as_ptr(rows), (Rc::downgrade(rows), index));
                    });
                }
            }
        }
    });
}

/// Track identity only. A weak reference neither pins rows nor mistakes a
/// later allocation for the original collection.
pub(crate) fn array_method(receiver: &Value, name: &str) {
    let Value::Array(rows) = receiver else {
        return;
    };
    let code = match name {
        "filter" | "select" | "reject" => "in-memory-filter",
        "sort" | "sort_by" | "reverse" => "in-memory-sort",
        "take" | "drop" | "slice" | "first" | "last" => "in-memory-pagination",
        _ => return,
    };
    ORIGINS.with(|origins| {
        if let Some((weak, index)) = origins.borrow().get(&Rc::as_ptr(rows)) {
            if weak.strong_count() > 0 {
                LOG.with(|log| {
                    if let Some(q) = log.borrow_mut().get_mut(*index) {
                        if !q.in_memory.contains(&code) {
                            q.in_memory.push(code);
                        }
                    }
                });
            }
        }
    });
}

/// Borrow while projecting the test header. Cloning the log would also copy
/// every bind, including large input documents.
pub(crate) fn with_queries<T>(read: impl FnOnce(&[LoggedQuery]) -> T) -> T {
    LOG.with(|log| read(&log.borrow()))
}

pub fn snapshot() -> Vec<LoggedQuery> {
    LOG.with(|l| l.borrow().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Something that queries outside a request never has its log emptied;
    /// past the cap an entry is counted, not stored.
    #[test]
    fn the_log_stops_at_its_cap() {
        clear();
        for _ in 0..=MAX_LOGGED_PER_REQUEST {
            record("RETURN 1".to_string(), None, 0.0);
        }
        assert_eq!(snapshot().len(), MAX_LOGGED_PER_REQUEST);
        assert_eq!(dropped(), 1);
        clear();
        assert_eq!(dropped(), 0);
        assert!(snapshot().is_empty());
    }
}
