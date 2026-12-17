//! Database backend selection, multi-connection registry, and SQL adapters.
//!
//! Core implementation lives in `crates/soli-db`; this module re-exports it,
//! wires host runtime hooks (telemetry, dev mode, sticky cookies, durable
//! writes), and hosts [`import`] (which bridges `SoliDBClient` into SQL).

pub use soli_db::*;

pub mod import;
#[cfg(test)]
mod integration_tests;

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

            if !crate::interpreter::builtins::model::query_log::is_enabled() {
                return;
            }
            let span_name: String = sql.chars().take(80).collect();
            crate::serve::span_log::record(
                &span_name,
                crate::serve::span_log::SpanKind::Db,
                started,
                (ms * 1000.0).max(0.0) as u64,
                None,
            );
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
