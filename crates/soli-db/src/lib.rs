//! Database backend selection, multi-connection registry, and SQL adapters.
//!
//! SoliDB remains the default full-featured backend. Named connections live in
//! `config/database.toml` (or a single env-derived `primary`). Models opt into
//! a connection via class-body `connection "name"`.
//!
//! SQL backends and their client crates are Cargo features (`postgres`,
//! `mysql`, `sqlite`; all on by default). Drop them at build time for a smaller
//! binary.
//!
//! Postgres and MySQL connections are TLS-capable: the `sslmode` / `ssl-mode`
//! and `sslrootcert` / `ssl-ca` options on a connection URL are read by
//! [`tls`], which encrypts opportunistically by default. See `tls` for the
//! mode ladder.
//!
//! Design: `docs/sql-adapter-design.md`.

// Std's go nowhere in a Worker.
#[cfg(target_arch = "wasm32")]
#[macro_use(eprintln)]
extern crate soli_platform;

pub(crate) use soli_ctx::request_local;
pub(crate) use soli_platform as platform;

pub mod hooks;

/// Maximum allowed field name length in SQL document filters/compilers.
pub const MAX_FIELD_NAME_LEN: usize = 128;

pub(crate) fn now_iso() -> String {
    iso_from_unix(soli_platform::unix_now_secs() as i64)
}

pub(crate) fn iso_from_unix(unix_seconds: i64) -> String {
    use chrono::{DateTime, Utc};
    let dt = DateTime::<Utc>::from_timestamp(unix_seconds, 0).unwrap_or_else(Utc::now);
    dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

mod adapter;
mod caps;
pub mod columns;
pub mod d1;
pub mod ddl;
mod ensured;
pub mod error;
pub mod hash_filter;
pub mod hyperdrive;
pub mod introspect;
pub mod merge;
#[cfg(feature = "mysql")]
pub mod mysql;
#[cfg(any(feature = "postgres", feature = "mysql", feature = "sqlite"))]
pub mod pool;
#[cfg(feature = "postgres")]
pub mod postgres;
#[cfg(feature = "postgres")]
mod postgres_cell;
pub mod registry;
pub mod roles;
pub mod schema_dump;
pub mod sql;
pub mod sql_columns_compile;
pub mod sql_compile;
#[cfg(feature = "sqlite")]
pub mod sqlite;
#[cfg(feature = "sqlite")]
mod sqlite_writers;
pub mod tenancy;
#[cfg(any(feature = "postgres", feature = "mysql"))]
pub mod tls;
pub mod trace;

pub use adapter::{parse_adapter, Adapter, AdapterConfig};
pub use caps::BackendCaps;
pub use error::DbError;
pub use registry::{
    active_adapter, active_connection_name, active_spec, clear_registry_override,
    init_from_app_path, registry, set_registry_for_tests, with_active_spec, with_connection,
    ConnectionRegistry, ConnectionSpec,
};
pub use sql_compile::{
    ExistsFilter, GroupAgg, ListOp, ListQuery, ListQueryParts, SoftDeleteMode as SqlSoftDeleteMode,
    SqlAgg,
};

/// Skip a test that needs a live SQL server — or fail, when the environment
/// says one must be there (`SOLI_REQUIRE_DB=1`, which CI sets next to its
/// service containers). See `soli_platform::test_skip`.
#[cfg(not(target_arch = "wasm32"))]
pub fn skip_unless_required(reason: &str) {
    crate::platform::test_skip::skip("db", reason);
}

/// One cell of a raw query result, read as text and re-parsed.
///
/// A raw `SELECT` can name any expression, so there is no schema to consult:
/// numbers become numbers, everything else stays a string, and NULL is null.
pub fn raw_cell(text: Option<String>) -> serde_json::Value {
    let Some(text) = text else {
        return serde_json::Value::Null;
    };
    let trimmed = text.trim();
    if let Ok(n) = trimmed.parse::<i64>() {
        return serde_json::json!(n);
    }
    // "nan" and "infinity" parse too, and JSON has neither: they would be null.
    if let Some(f) = trimmed.parse::<f64>().ok().filter(|f| f.is_finite()) {
        return serde_json::json!(f);
    }
    serde_json::Value::String(text)
}

/// Read a counter value the database rendered as text.
///
/// A whole number can come back as `7`, `7.0`, or (on an exact-numeric cast)
/// `7.000`: it is an integer either way. `2.5` stays `2.5` — it was rounded,
/// and the record in memory disagreed with its row.
pub fn parse_counter(raw: &str) -> Option<serde_json::Number> {
    let trimmed = raw.trim();
    if let Ok(n) = trimmed.parse::<i64>() {
        return Some(n.into());
    }
    let f = trimmed.parse::<f64>().ok()?;
    if f.fract() == 0.0 && f.abs() < 9.0e15 {
        return Some((f as i64).into());
    }
    serde_json::Number::from_f64(f)
}

/// Whether this binary was built with the given SQL adapter's client code.
pub fn adapter_feature_enabled(adapter: Adapter) -> bool {
    match adapter {
        Adapter::Solidb => true,
        // The edge build reaches Postgres through the Worker's `pg` driver.
        Adapter::Postgres => cfg!(any(feature = "postgres", target_arch = "wasm32")),
        Adapter::Mysql => cfg!(feature = "mysql"),
        Adapter::Sqlite => cfg!(feature = "sqlite"),
        // No client library: the binding belongs to the Worker (edge build).
        Adapter::D1 => true,
    }
}

/// Adapter config for this application's **default** connection (compat).
///
/// Returns an owned value rather than the `&'static` it used to: it was a
/// process-wide `OnceLock` derived from `registry()`, so in a process serving
/// two applications it would have frozen the first one's adapter and database
/// URL for every application that followed. Nothing in the tree calls it today,
/// which is precisely why it is worth fixing now rather than discovering it
/// from a query that went to the wrong database.
pub fn config() -> AdapterConfig {
    let reg = registry();
    let spec = reg.default_spec();
    AdapterConfig {
        adapter: spec.adapter,
        database_url: spec.url.clone(),
        pool_size: spec.pool_size,
    }
}

/// Capabilities of the **active** (or default) connection.
pub fn caps() -> BackendCaps {
    active_adapter()
        .map(|adapter| adapter.caps())
        .unwrap_or_else(|_| BackendCaps::solidb())
}

/// True when the active connection is a SQL document backend.
pub fn is_sql() -> bool {
    active_adapter().map(|a| a.is_sql()).unwrap_or(false)
}

/// True when the active connection is PostgreSQL.
pub fn is_postgres() -> bool {
    active_adapter()
        .map(|a| a == Adapter::Postgres)
        .unwrap_or(false)
}

/// True when the active connection is MySQL.
pub fn is_mysql() -> bool {
    active_adapter()
        .map(|a| a == Adapter::Mysql)
        .unwrap_or(false)
}

/// True when the active connection is SQLite.
pub fn is_sqlite() -> bool {
    active_adapter()
        .map(|a| a == Adapter::Sqlite)
        .unwrap_or(false)
}

/// True when the active connection is SoliDB.
pub fn is_solidb() -> bool {
    !is_sql()
}

/// Ensure all SQL connections in the registry can connect (lazy solidb ok).
pub fn ensure_runtime_ready() -> Result<(), DbError> {
    let reg = registry();
    for (name, spec) in &reg.connections {
        if !spec.adapter.is_sql() {
            // Per-connection SoliDB routing is not implemented: every SoliDB
            // request builds its URL from SOLIDB_HOST/SOLIDB_DATABASE env. A
            // spec declaring a different target would validate here yet send
            // ALL of its traffic to the env default — silent cross-database
            // corruption. Refuse to boot instead.
            let env_host = crate::platform::env::var("SOLIDB_HOST")
                .unwrap_or_else(|_| "http://localhost:6745".to_string());
            let env_db = crate::platform::env::var("SOLIDB_DATABASE")
                .unwrap_or_else(|_| "default".to_string());
            let host_mismatch = spec
                .solidb_host
                .as_deref()
                .is_some_and(|h| h.trim_end_matches('/') != env_host.trim_end_matches('/'));
            // A tenant template names a database per tenant: routed per
            // request (`tenancy::active_solidb_database`), so only its host
            // has to match.
            let db_mismatch = !tenancy::is_template(spec)
                && spec.solidb_database.as_deref().is_some_and(|d| d != env_db);
            if host_mismatch || db_mismatch {
                return Err(DbError::Backend(format!(
                    "connection {name:?}: per-connection SoliDB hosts/databases are not \
                     supported yet — SoliDB requests always target SOLIDB_HOST/\
                     SOLIDB_DATABASE ({env_host}, database {env_db:?}). Point this \
                     connection at the same host and database (or configure it via env), \
                     or use a SQL adapter (postgres/mysql) for secondary connections."
                )));
            }
            continue;
        }
        if !adapter_feature_enabled(spec.adapter) {
            return Err(DbError::FeatureNotCompiled {
                adapter: spec.adapter,
            });
        }
        if spec.url.is_none() {
            return Err(DbError::MissingDatabaseUrl {
                adapter: spec.adapter,
            });
        }
        // One database per tenant: there is nothing to connect to before a
        // request chooses one.
        if tenancy::is_template(spec) {
            continue;
        }
        with_connection(name, || sql::ensure_connected().map_err(DbError::Backend))?;
    }
    Ok(())
}

/// Human one-liner for boot banners / CLI.
pub fn adapter_label() -> String {
    active_spec()
        .map(|s| s.label())
        .unwrap_or_else(|_| "primary (solidb)".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_counter_is_not_rounded() {
        assert_eq!(parse_counter("7"), Some(7.into()));
        assert_eq!(parse_counter(" 7.000 "), Some(7.into()));
        assert_eq!(parse_counter("2.5"), serde_json::Number::from_f64(2.5));
        assert_eq!(parse_counter("one"), None);
    }

    use registry::{
        clear_registry_override, set_registry_for_tests, ConnectionRegistry, ConnectionSpec,
    };
    use std::collections::HashMap;
    use std::sync::Mutex;

    fn env_lock() -> &'static Mutex<()> {
        // Shared with the postgres/mysql integration tests — the registry
        // override is process-global, so one mutex must cover every module.
        registry::registry_test_lock()
    }

    /// A registry whose single SoliDB connection points where the environment
    /// says SoliDB is.
    ///
    /// It used to hard-code `http://localhost:6745` / `default`, which are the
    /// *fallbacks* `ensure_runtime_ready` uses when `SOLIDB_HOST` and
    /// `SOLIDB_DATABASE` are unset — not the values it compares against when
    /// they are. So on any machine that actually configures SoliDB somewhere
    /// else (CI's disposable instance answers on another port), the connection
    /// read as a mismatch and `solidb_default_is_ready` failed on a matter of
    /// test setup, while `solidb_connection_pointing_elsewhere_errors` passed
    /// for the wrong reason — its *primary* connection was the mismatch, not
    /// the `analytics` one it means to test. Reading the same env with the same
    /// defaults makes both assert what they claim.
    fn solidb_primary() -> ConnectionRegistry {
        let env_host = crate::platform::env::var("SOLIDB_HOST")
            .unwrap_or_else(|_| "http://localhost:6745".to_string());
        let env_db =
            crate::platform::env::var("SOLIDB_DATABASE").unwrap_or_else(|_| "default".to_string());
        let mut connections = HashMap::new();
        connections.insert(
            "primary".into(),
            ConnectionSpec {
                name: "primary".into(),
                adapter: Adapter::Solidb,
                url: None,
                solidb_host: Some(env_host),
                solidb_database: Some(env_db),
                solidb_username: None,
                solidb_password: None,
                solidb_api_key: None,
                pool_size: None,
                replicas: Vec::new(),
                replica_delay: None,
            },
        );
        ConnectionRegistry {
            default: "primary".into(),
            connections,
            from_file: false,
        }
    }

    fn with_registry(reg: ConnectionRegistry, f: impl FnOnce()) {
        let _g = env_lock().lock().unwrap_or_else(|e| e.into_inner());
        // Clear on unwind too — a panicking test must not leak its override
        // into whichever test takes the (poison-recovered) lock next.
        struct ClearOnDrop;
        impl Drop for ClearOnDrop {
            fn drop(&mut self) {
                clear_registry_override();
            }
        }
        set_registry_for_tests(reg);
        let _clear = ClearOnDrop;
        f();
    }

    #[test]
    fn solidb_default_is_ready() {
        with_registry(solidb_primary(), || {
            assert!(ensure_runtime_ready().is_ok());
            assert!(is_solidb());
        });
    }

    #[test]
    fn solidb_connection_pointing_elsewhere_errors() {
        // A named SoliDB connection targeting a host/database other than the
        // env-configured one must fail at boot — SoliDB traffic is routed via
        // SOLIDB_HOST/SOLIDB_DATABASE, so it would silently hit the wrong DB.
        let mut reg = solidb_primary();
        reg.connections.insert(
            "analytics".into(),
            ConnectionSpec {
                name: "analytics".into(),
                adapter: Adapter::Solidb,
                url: None,
                solidb_host: Some("http://db2:6745".into()),
                solidb_database: Some("metrics".into()),
                solidb_username: None,
                solidb_password: None,
                solidb_api_key: None,
                pool_size: None,
                replicas: Vec::new(),
                replica_delay: None,
            },
        );
        with_registry(reg, || {
            let err = ensure_runtime_ready().unwrap_err();
            assert!(
                err.message().contains("per-connection SoliDB"),
                "{}",
                err.message()
            );
        });
    }

    #[test]
    fn postgres_without_url_errors() {
        let mut connections = HashMap::new();
        connections.insert(
            "primary".into(),
            ConnectionSpec {
                name: "primary".into(),
                adapter: Adapter::Postgres,
                url: None,
                solidb_host: None,
                solidb_database: None,
                solidb_username: None,
                solidb_password: None,
                solidb_api_key: None,
                pool_size: None,
                replicas: Vec::new(),
                replica_delay: None,
            },
        );
        with_registry(
            ConnectionRegistry {
                default: "primary".into(),
                connections,
                from_file: false,
            },
            || {
                let err = ensure_runtime_ready().unwrap_err();
                if cfg!(feature = "postgres") {
                    assert!(matches!(err, DbError::MissingDatabaseUrl { .. }));
                } else {
                    assert!(matches!(err, DbError::FeatureNotCompiled { .. }));
                }
            },
        );
    }

    #[test]
    fn mysql_without_url_errors() {
        let mut connections = HashMap::new();
        connections.insert(
            "primary".into(),
            ConnectionSpec {
                name: "primary".into(),
                adapter: Adapter::Mysql,
                url: None,
                solidb_host: None,
                solidb_database: None,
                solidb_username: None,
                solidb_password: None,
                solidb_api_key: None,
                pool_size: None,
                replicas: Vec::new(),
                replica_delay: None,
            },
        );
        with_registry(
            ConnectionRegistry {
                default: "primary".into(),
                connections,
                from_file: false,
            },
            || {
                let err = ensure_runtime_ready().unwrap_err();
                if cfg!(feature = "mysql") {
                    assert!(matches!(err, DbError::MissingDatabaseUrl { .. }));
                } else {
                    assert!(matches!(err, DbError::FeatureNotCompiled { .. }));
                }
            },
        );
    }

    #[test]
    fn adapter_feature_flags_match_cfg() {
        assert!(adapter_feature_enabled(Adapter::Solidb));
        assert_eq!(
            adapter_feature_enabled(Adapter::Postgres),
            cfg!(feature = "postgres")
        );
        assert_eq!(
            adapter_feature_enabled(Adapter::Mysql),
            cfg!(feature = "mysql")
        );
    }
}
