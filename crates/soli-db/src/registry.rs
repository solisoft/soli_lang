//! Named database connections (`config/database.toml` + env fallback).
//!
//! See multi-database plan: default connection + per-model `connection "name"`.

use super::adapter::{parse_adapter, Adapter, AdapterConfig};
use super::error::DbError;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use soli_ctx::tenant::TenantCell;

/// One named connection after parsing / env expansion.
#[derive(Clone, Debug)]
pub struct ConnectionSpec {
    pub name: String,
    pub adapter: Adapter,
    /// SQL: DATABASE_URL-style connection string.
    pub url: Option<String>,
    /// SoliDB host (e.g. http://localhost:6745).
    pub solidb_host: Option<String>,
    /// SoliDB database name.
    pub solidb_database: Option<String>,
    pub solidb_username: Option<String>,
    pub solidb_password: Option<String>,
    pub solidb_api_key: Option<String>,
    pub pool_size: Option<usize>,
    /// Read replicas of this connection (`replicas = [...]` in
    /// `database.toml`): the URLs its reads go to under the `reading` role.
    /// Postgres and MySQL only. See [`super::roles`].
    pub replicas: Vec<String>,
    /// Seconds a client that wrote keeps reading the primary
    /// (`replica_delay`, default [`super::roles::DEFAULT_DELAY_SECS`]).
    pub replica_delay: Option<u64>,
}

impl ConnectionSpec {
    pub fn is_sql(&self) -> bool {
        self.adapter.is_sql()
    }

    pub fn label(&self) -> String {
        format!("{} ({})", self.name, self.adapter.as_str())
    }
}

/// Process-wide registry of named connections.
#[derive(Clone, Debug)]
pub struct ConnectionRegistry {
    pub default: String,
    pub connections: HashMap<String, ConnectionSpec>,
    /// True when loaded from `config/database.toml` (vs env-only primary).
    pub from_file: bool,
}

impl ConnectionRegistry {
    pub fn get(&self, name: &str) -> Option<&ConnectionSpec> {
        self.connections.get(name)
    }

    pub fn default_spec(&self) -> &ConnectionSpec {
        self.connections
            .get(&self.default)
            .expect("default connection must exist")
    }

    pub fn resolve(&self, name: Option<&str>) -> Result<&ConnectionSpec, String> {
        let key = name.unwrap_or(self.default.as_str());
        self.connections.get(key).ok_or_else(|| {
            let known: Vec<_> = self.connections.keys().cloned().collect();
            format!(
                "Unknown database connection {key:?}. Known: {}. \
                 See config/database.toml.",
                known.join(", ")
            )
        })
    }

    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<_> = self.connections.keys().cloned().collect();
        v.sort();
        v
    }
}

/// The connections the application on this thread talks to.
///
/// **Per application, and the most consequential of them.** A process serving
/// two applications shares nothing that decides *which database a query goes
/// to* — and because this used to be a `OnceLock`, the first application to
/// boot would have won permanently and silently: no error, no warning, the
/// second application simply reading and writing the first one's data with the
/// first one's credentials.
///
/// Held behind an `Arc`: `registry()` is on every query's path (adapter
/// dispatch, `is_sql`, the active spec), and handing out a clone of the whole
/// map — every spec, every URL and credential string — several times per query
/// was measurable. An `Arc` clone is a refcount bump.
static REGISTRY: TenantCell<Arc<ConnectionRegistry>> = TenantCell::new();

/// An explicitly installed registry, which wins over the lazily loaded one.
/// Also per application, or a test installing an override would redirect every
/// other application in the process.
static REGISTRY_OVERRIDE: TenantCell<Arc<ConnectionRegistry>> = TenantCell::new();

/// Install a registry for tests (or reload).
pub fn set_registry_for_tests(reg: ConnectionRegistry) {
    super::tenancy::note_registry(&reg);
    super::roles::note_registry(&reg);
    REGISTRY_OVERRIDE.set(Arc::new(reg));
}

/// Serializes tests that install a registry override. The override is
/// process-global, so module-local mutexes cannot exclude each other — a
/// postgres integration test would see another module's solidb "primary"
/// mid-flight. Every `set_registry_for_tests` caller must hold THIS lock
/// (poison-tolerantly) for the whole override window.
pub fn registry_test_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub fn clear_registry_override() {
    REGISTRY_OVERRIDE.clear();
}

/// This application's registry: test override, else loaded from env/file on
/// first use. A shared handle, not a copy — see `REGISTRY`.
pub fn registry() -> Arc<ConnectionRegistry> {
    if let Some(r) = REGISTRY_OVERRIDE.get() {
        return r;
    }
    REGISTRY.get_or_init(|| {
        let reg = load_registry(None).unwrap_or_else(|e| {
            eprintln!("[WARN] database config: {}", e.message());
            env_only_primary().expect("solidb default always works")
        });
        super::tenancy::note_registry(&reg);
        super::roles::note_registry(&reg);
        Arc::new(reg)
    })
}

/// Force-load registry from an app path (e.g. serve boot). Safe to call once.
pub fn init_from_app_path(app: &Path) -> Result<ConnectionRegistry, DbError> {
    let reg = load_registry(Some(app))?;
    super::tenancy::note_registry(&reg);
    super::roles::note_registry(&reg);
    // Prefer filling the empty slot; fall back to the override when something
    // already loaded a registry for this application (a test, or an early
    // access before boot).
    let shared = Arc::new(reg.clone());
    if !REGISTRY.set_once(Arc::clone(&shared)) {
        REGISTRY_OVERRIDE.set(shared);
    }
    Ok(reg)
}

/// Load from `app/config/database.toml` if present, else env-only `primary`.
pub fn load_registry(app: Option<&Path>) -> Result<ConnectionRegistry, DbError> {
    let toml_path = app.map(|a| a.join("config/database.toml"));
    if let Some(path) = toml_path {
        if crate::platform::fs::is_file(&path) {
            return load_from_toml(&path);
        }
    }
    // Also try CWD when no app path.
    if app.is_none() {
        let cwd = PathBuf::from("config/database.toml");
        if cwd.is_file() {
            return load_from_toml(&cwd);
        }
    }
    env_only_primary()
}

/// The URL an adapter can do without: a D1 connection names the Worker's
/// binding, and `DB` is the one `wrangler d1 create` suggests. On the edge
/// build, Postgres defaults to the `HYPERDRIVE` binding.
fn default_url(adapter: Adapter) -> Option<String> {
    match adapter {
        Adapter::D1 => Some("d1://DB".to_string()),
        Adapter::Postgres if cfg!(target_arch = "wasm32") => {
            Some(super::hyperdrive::DEFAULT_URL.to_string())
        }
        _ => None,
    }
}

fn env_only_primary() -> Result<ConnectionRegistry, DbError> {
    let cfg = AdapterConfig::from_env()?;
    let mut connections = HashMap::new();
    let mut spec = ConnectionSpec {
        name: "primary".into(),
        adapter: cfg.adapter,
        url: cfg
            .database_url
            .clone()
            .or_else(|| default_url(cfg.adapter)),
        solidb_host: crate::platform::env::var("SOLIDB_HOST").ok(),
        solidb_database: crate::platform::env::var("SOLIDB_DATABASE").ok(),
        solidb_username: crate::platform::env::var("SOLIDB_USERNAME").ok(),
        solidb_password: crate::platform::env::var("SOLIDB_PASSWORD").ok(),
        solidb_api_key: crate::platform::env::var("SOLIDB_API_KEY").ok(),
        pool_size: cfg.pool_size,
        replicas: Vec::new(),
        replica_delay: None,
    };
    if spec.adapter.is_sql() && spec.url.is_none() {
        return Err(DbError::MissingDatabaseUrl {
            adapter: spec.adapter,
        });
    }
    // Normalize solidb defaults for label/boot.
    if !spec.adapter.is_sql() {
        if spec.solidb_host.is_none() {
            spec.solidb_host = Some("http://localhost:6745".into());
        }
        if spec.solidb_database.is_none() {
            spec.solidb_database = Some("default".into());
        }
    }
    connections.insert("primary".into(), spec);
    Ok(ConnectionRegistry {
        default: "primary".into(),
        connections,
        from_file: false,
    })
}

fn load_from_toml(path: &Path) -> Result<ConnectionRegistry, DbError> {
    let raw = crate::platform::fs::read_to_string(path)
        .map_err(|e| DbError::Backend(format!("read {}: {e}", path.display())))?;
    let expanded = expand_env(&raw);
    let value: toml::Value = expanded
        .parse()
        .map_err(|e| DbError::Backend(format!("parse {}: {e}", path.display())))?;

    let default = value
        .get("default")
        .and_then(|v| v.as_str())
        .unwrap_or("primary")
        .to_string();

    let conns_tbl = value
        .get("connections")
        .and_then(|v| v.as_table())
        .ok_or_else(|| {
            DbError::Backend(format!(
                "{}: missing [connections.*] tables",
                path.display()
            ))
        })?;

    let mut connections = HashMap::new();
    for (name, node) in conns_tbl {
        let table = node.as_table().ok_or_else(|| {
            DbError::Backend(format!(
                "{}: connections.{} must be a table",
                path.display(),
                name
            ))
        })?;
        let adapter_raw = table
            .get("adapter")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                DbError::Backend(format!(
                    "{}: connections.{} missing adapter",
                    path.display(),
                    name
                ))
            })?;
        let adapter = parse_adapter(Some(adapter_raw))?;
        let url = table
            .get("url")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| default_url(adapter));
        let pool_size = table
            .get("pool")
            .and_then(|v| v.as_integer())
            .map(|n| n as usize)
            .filter(|&n| n > 0);
        let solidb_host = table
            .get("host")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let solidb_database = table
            .get("database")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let solidb_username = table
            .get("username")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());
        let solidb_password = table
            .get("password")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());
        let solidb_api_key = table
            .get("api_key")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());

        if adapter.is_sql() && url.is_none() {
            return Err(DbError::Backend(format!(
                "{}: connections.{} (adapter={}) requires url = \"…\"",
                path.display(),
                name,
                adapter.as_str()
            )));
        }
        let replicas = parse_replicas(table, adapter).map_err(|e| {
            DbError::Backend(format!("{}: connections.{name}: {e}", path.display()))
        })?;
        let replica_delay = match table.get("replica_delay") {
            None => None,
            Some(v) => Some(
                v.as_integer()
                    .filter(|n| *n >= 0)
                    .map(|n| n as u64)
                    .ok_or_else(|| {
                        DbError::Backend(format!(
                            "{}: connections.{name}: replica_delay must be a whole number of \
                             seconds (0 or more)",
                            path.display()
                        ))
                    })?,
            ),
        };

        connections.insert(
            name.clone(),
            ConnectionSpec {
                name: name.clone(),
                adapter,
                url,
                solidb_host,
                solidb_database,
                solidb_username,
                solidb_password,
                solidb_api_key,
                pool_size,
                replicas,
                replica_delay,
            },
        );
    }

    if connections.is_empty() {
        return Err(DbError::Backend(format!(
            "{}: no connections defined",
            path.display()
        )));
    }
    if !connections.contains_key(&default) {
        return Err(DbError::Backend(format!(
            "{}: default connection {:?} not found in [connections]",
            path.display(),
            default
        )));
    }

    Ok(ConnectionRegistry {
        default,
        connections,
        from_file: true,
    })
}

/// `replica = "…"` or `replicas = ["…", …]`: the read replicas of a
/// connection. Refused on the adapters that have none to offer — SQLite and D1
/// are one file or one binding, SoliDB routes its own reads — and on the edge
/// build, where they are untested.
fn parse_replicas(table: &toml::value::Table, adapter: Adapter) -> Result<Vec<String>, String> {
    let mut replicas = Vec::new();
    if let Some(one) = table.get("replica") {
        let url = one
            .as_str()
            .ok_or("replica must be a URL string (or use replicas = [\"…\"])")?;
        replicas.push(url.trim().to_string());
    }
    if let Some(many) = table.get("replicas") {
        let list = many
            .as_array()
            .ok_or("replicas must be an array of URL strings")?;
        for item in list {
            let url = item
                .as_str()
                .ok_or("replicas must be an array of URL strings")?;
            replicas.push(url.trim().to_string());
        }
    }
    // `${REPLICA_URL:-}` left empty means "no replica in this environment".
    replicas.retain(|url| !url.is_empty());
    if replicas.is_empty() {
        return Ok(replicas);
    }
    if !matches!(adapter, Adapter::Postgres | Adapter::Mysql) {
        return Err(format!(
            "read replicas are supported on postgres and mysql connections, not {}",
            adapter.as_str()
        ));
    }
    if cfg!(target_arch = "wasm32") {
        return Err(
            "read replicas are not available on the edge (Cloudflare Workers) build".to_string(),
        );
    }
    Ok(replicas)
}

/// Expand `${VAR}` and `${VAR:-default}` in config text.
pub fn expand_env(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(end) = input[i + 2..].find('}') {
                let body = &input[i + 2..i + 2 + end];
                let (var, default) = if let Some((v, d)) = body.split_once(":-") {
                    (v, Some(d))
                } else {
                    (body, None)
                };
                let val = crate::platform::env::var(var)
                    .unwrap_or_else(|_| default.unwrap_or("").to_string());
                out.push_str(&val);
                i = i + 2 + end + 1;
                continue;
            }
        }
        // Step by whole characters: `bytes[i] as char` reinterprets each UTF-8
        // byte as a codepoint, so a password containing `é` came back as `Ã©`.
        let ch = input[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

// ---------- active connection (thread-local) ----------

crate::request_local! {
    static ACTIVE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Restores the previously active connection on drop.
///
/// A plain post-call restore is not enough: a panic inside the adapter unwinds
/// straight past it, and `serve::run_caught` catches the panic and keeps the
/// worker alive. The override then leaked for the rest of that worker's life,
/// so every later request on it read *and wrote* the secondary database.
struct ActiveGuard(Option<String>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        ACTIVE.with(|c| *c.borrow_mut() = prev);
    }
}

/// Run `f` with the given connection name as the active SQL/SoliDB target.
pub fn with_connection<T>(name: &str, f: impl FnOnce() -> T) -> T {
    let prev = ACTIVE.with(|c| c.replace(Some(name.to_string())));
    let _guard = ActiveGuard(prev);
    f()
}

/// Active connection name, or registry default.
pub fn active_connection_name() -> String {
    ACTIVE.with(|c| {
        c.borrow()
            .clone()
            .unwrap_or_else(|| registry().default.clone())
    })
}

/// Spec for the active (or default) connection.
///
/// Returns an owned copy. On a per-query path prefer [`with_active_spec`] or
/// [`active_adapter`], which borrow the spec instead of cloning its strings.
pub fn active_spec() -> Result<ConnectionSpec, String> {
    with_active_spec(ConnectionSpec::clone)
}

/// Run `f` against the active (or default) connection's spec, without copying
/// it. Resolves exactly as `active_spec` does. A connection with one database
/// per tenant resolves to the current tenant's (see [`super::tenancy`]), and
/// fails when no tenant is chosen.
pub fn with_active_spec<R>(f: impl FnOnce(&ConnectionSpec) -> R) -> Result<R, String> {
    soli_ctx::render_reads::note_outside();
    let reg = registry();
    // The thread-local borrow ends before `f` runs, so `f` may itself switch
    // connections with `with_connection`.
    let spec = ACTIVE.with(|c| reg.resolve(c.borrow().as_deref()))?;
    // A read under the `reading` role goes to a replica (see `roles`); one
    // `is_empty` test for every connection that has none.
    if !spec.replicas.is_empty() {
        if let Some(replica) = super::roles::replica_for(spec)? {
            return Ok(f(&replica));
        }
    }
    if super::tenancy::is_template(spec) {
        let resolved = super::tenancy::resolve(spec)?;
        return Ok(f(&resolved));
    }
    Ok(f(spec))
}

/// [`with_active_spec`] without resolving a tenant template: the connection
/// as `database.toml` declares it, `{tenant}` and all.
pub fn with_template_spec<R>(f: impl FnOnce(&ConnectionSpec) -> R) -> Result<R, String> {
    soli_ctx::render_reads::note_outside();
    let reg = registry();
    let spec = ACTIVE.with(|c| reg.resolve(c.borrow().as_deref()))?;
    Ok(f(spec))
}

/// Adapter of the active (or default) connection — the cheap question most
/// per-query dispatch (`is_sql`, `route_sql!`) actually asks. Answered from
/// the declaration, so a tenant connection is still known to be SQL (or
/// SoliDB) before a tenant is chosen, and its queries fail with the reason
/// rather than going to another backend.
pub fn active_adapter() -> Result<Adapter, String> {
    with_template_spec(|spec| spec.adapter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn expand_env_default_and_set() {
        std::env::set_var("SOLI_TEST_EXPAND_A", "hello");
        assert_eq!(expand_env("x=${SOLI_TEST_EXPAND_A}y"), "x=helloy");
        assert_eq!(
            expand_env("x=${SOLI_TEST_EXPAND_MISSING:-fallback}y"),
            "x=fallbacky"
        );
        std::env::remove_var("SOLI_TEST_EXPAND_A");
    }

    #[test]
    fn parse_toml_multi() {
        let dir = tempfile_dir();
        let path = dir.join("database.toml");
        let mut f = std::fs::File::create(&path).unwrap();
        write!(
            f,
            r#"
default = "primary"
[connections.primary]
adapter = "solidb"
host = "http://localhost:6745"
database = "app"
[connections.legacy]
adapter = "postgres"
url = "postgres://u:p@localhost/legacy"
pool = 4
"#
        )
        .unwrap();
        let reg = load_from_toml(&path).unwrap();
        assert_eq!(reg.default, "primary");
        assert!(reg.from_file);
        assert_eq!(reg.get("primary").unwrap().adapter, Adapter::Solidb);
        assert_eq!(reg.get("legacy").unwrap().adapter, Adapter::Postgres);
        assert_eq!(
            reg.get("legacy").unwrap().url.as_deref(),
            Some("postgres://u:p@localhost/legacy")
        );
        assert_eq!(reg.get("legacy").unwrap().pool_size, Some(4));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_default_errors() {
        let dir = tempfile_dir();
        let path = dir.join("database.toml");
        let mut f = std::fs::File::create(&path).unwrap();
        write!(
            f,
            r#"
default = "nope"
[connections.primary]
adapter = "solidb"
"#
        )
        .unwrap();
        let err = load_from_toml(&path).unwrap_err();
        assert!(err.message().contains("default"), "{}", err.message());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replicas_parse_on_postgres_and_are_refused_on_sqlite() {
        let dir = tempfile_dir();
        let path = dir.join("database.toml");
        std::fs::write(
            &path,
            r#"
[connections.primary]
adapter = "postgres"
url = "postgres://u@primary/app"
replicas = ["postgres://u@r1/app", "postgres://u@r2/app", ""]
replica_delay = 5
[connections.reports]
adapter = "mysql"
url = "mysql://u@primary/reports"
replica = "mysql://u@replica/reports"
"#,
        )
        .unwrap();
        let reg = load_from_toml(&path).unwrap();
        let primary = reg.get("primary").unwrap();
        assert_eq!(
            primary.replicas,
            vec!["postgres://u@r1/app", "postgres://u@r2/app"],
            "an empty entry (an unset ${{VAR:-}}) is no replica"
        );
        assert_eq!(primary.replica_delay, Some(5));
        assert_eq!(
            reg.get("reports").unwrap().replicas,
            vec!["mysql://u@replica/reports"]
        );

        std::fs::write(
            &path,
            r#"
[connections.primary]
adapter = "sqlite"
url = "sqlite://db/app.sqlite3"
replicas = ["sqlite://db/copy.sqlite3"]
"#,
        )
        .unwrap();
        let err = load_from_toml(&path).unwrap_err();
        assert!(
            err.message().contains("postgres and mysql"),
            "{}",
            err.message()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn tempfile_dir() -> PathBuf {
        let mut d = std::env::temp_dir();
        d.push(format!("soli_db_reg_{}", std::process::id()));
        d.push(format!("{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }
}
