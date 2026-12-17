//! Host runtime hooks installed by `solilang` so `soli-db` can report query
//! telemetry, durable writes, dev-mode checks, and read-your-writes sticky
//! cookies without depending on the interpreter, metrics, or HTTP server.

use std::collections::HashMap;
use std::sync::OnceLock;
use web_time::{Duration, Instant};

/// Builds the bind variables of a traced query, only when a trace is kept.
pub type BindsFn<'a> = &'a dyn Fn() -> Option<HashMap<String, serde_json::Value>>;

/// Callbacks supplied by the host runtime (`solilang`).
#[derive(Clone, Copy)]
pub struct DbHooks {
    pub is_dev_mode: fn() -> bool,
    pub mark_durable_write: fn(),
    pub set_response_cookie_with_attrs: fn(&str, &str, &str),
    pub on_query_trace: fn(&str, Instant, Duration, Option<usize>, BindsFn<'_>),
}

static HOOKS: OnceLock<DbHooks> = OnceLock::new();

/// Install host runtime hooks. First call wins.
pub fn set(hooks: DbHooks) {
    let _ = HOOKS.set(hooks);
}

#[inline]
#[cfg_attr(
    not(any(feature = "postgres", feature = "mysql", feature = "sqlite")),
    allow(dead_code)
)]
pub(crate) fn is_dev_mode() -> bool {
    HOOKS.get().is_some_and(|h| (h.is_dev_mode)())
}

/// Every write of the SQL facade comes through here. The rest of the request
/// reads the primary (`roles` lives in this crate, so this does not wait for
/// the host's hook: without it a write did not pin anything in a run that
/// installs no hooks, such as this crate's own replica tests). The host's
/// hook marks the write durable, and notes it again — `note_write` is a flag.
#[inline]
pub(crate) fn mark_durable_write() {
    crate::roles::note_write();
    if let Some(h) = HOOKS.get() {
        (h.mark_durable_write)();
    }
}

#[inline]
pub(crate) fn set_response_cookie_with_attrs(name: &str, value: &str, attrs: &str) {
    if let Some(h) = HOOKS.get() {
        (h.set_response_cookie_with_attrs)(name, value, attrs);
    }
}

#[inline]
pub(crate) fn on_query_trace(
    sql: &str,
    started: Instant,
    elapsed: Duration,
    rows: Option<usize>,
    render_binds: &dyn Fn() -> Option<HashMap<String, serde_json::Value>>,
) {
    if let Some(h) = HOOKS.get() {
        (h.on_query_trace)(sql, started, elapsed, rows, render_binds);
    }
}
