//! Database backend selection, multi-connection registry, and SQL adapters.
//!
//! Core implementation lives in `crates/soli-db`; this module re-exports it,
//! wires host runtime hooks (telemetry, dev mode, sticky cookies, durable
//! writes), and hosts [`import`] (which bridges `SoliDBClient` into SQL).

pub use soli_db::*;

pub mod import;
#[cfg(test)]
mod integration_tests;

/// Correlate a database span with the slow-query dashboard even when the
/// detailed query log is disabled. Only dev flamegraphs need query text.
pub(crate) fn trace_query(
    query: &str,
    dialect: crate::serve::slow_queries::Dialect,
    started: web_time::Instant,
    elapsed: web_time::Duration,
) {
    use crate::serve::{
        slow_queries::{self, Dialect},
        span_log,
    };
    if !span_log::is_enabled() {
        return;
    }
    let prefix = match dialect {
        Dialect::Sql => "sql",
        Dialect::Sdbql => "sdbql",
    };
    let fingerprint = slow_queries::fingerprint(&slow_queries::normalize_query(query, dialect));
    let key = format!("{prefix}:{fingerprint}");
    let (name, meta) = if crate::interpreter::builtins::template::is_dev_mode() {
        (query.chars().take(80).collect(), Some(key))
    } else {
        (key, None)
    };
    span_log::record(
        &name,
        span_log::SpanKind::Db,
        started,
        elapsed.as_micros() as u64,
        meta,
    );
}

/// Install `solilang`'s runtime hooks into `soli-db`. Idempotent (first call
/// wins).
pub fn install_hooks() {
    soli_db::hooks::set(soli_db::hooks::DbHooks {
        is_dev_mode: crate::interpreter::builtins::template::is_dev_mode,
        mark_durable_write: crate::interpreter::builtins::model::crud::mark_durable_write,
        set_response_cookie_with_attrs:
            crate::interpreter::builtins::session::set_response_cookie_with_attrs,
        on_query_trace: |sql, started, elapsed, rows, render_binds| {
            crate::metrics::Metrics::global().record_db_queries(elapsed);

            let ms = elapsed.as_secs_f64() * 1000.0;
            crate::serve::query_stats::record(sql, crate::serve::slow_queries::Dialect::Sql, ms);
            crate::serve::slow_queries::observe(
                sql,
                crate::serve::slow_queries::Dialect::Sql,
                ms,
                render_binds,
            );

            trace_query(
                sql,
                crate::serve::slow_queries::Dialect::Sql,
                started,
                elapsed,
            );
            if !crate::interpreter::builtins::model::query_log::is_enabled() {
                return;
            }
            crate::interpreter::builtins::model::query_log::measured(
                sql.to_string(),
                render_binds(),
                ms,
                rows.map(crate::performance::Metrics::rows)
                    .unwrap_or_default(),
            );
        },
    });
}
