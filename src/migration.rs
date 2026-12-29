//! Database migration system for Soli MVC applications.
//!
//! Migrations are stored in `db/migrations/` with naming convention:
//! `YYYYMMDDHHMMSS_name.sl`
//!
//! Each migration file should contain `up()` and `down()` functions:
//!
//! ```soli
//! fn up(db: Any) -> Any {
//!     // Create collections
//!     db.create_collection("users");
//!     db.create_collection("posts");
//!
//!     // Create indexes
//!     db.create_index("users", "idx_email", ["email"], { "unique": true });
//!     db.create_index("posts", "idx_author", ["author_id"], {});
//! }
//!
//! fn down(db: Any) -> Any {
//!     db.drop_index("posts", "idx_author");
//!     db.drop_index("users", "idx_email");
//!     db.drop_collection("posts");
//!     db.drop_collection("users");
//! }
//! ```
//!
//! ## Available helpers:
//!
//! ### Collections
//! - `db.create_collection(name, type?)` - Create a collection. `type` is optional;
//!   pass `"blob"`, `"columnar"`, `"timeseries"`, etc. The string is forwarded
//!   verbatim to SolidB. Default is a regular document collection.
//! - `db.drop_collection(name)` - Drop a collection
//! - `db.list_collections()` - List all collections
//! - `db.collection_stats(name)` - Get collection statistics
//!
//! ### Indexes
//! - `db.create_index(collection, name, fields, options)` - Create an index
//!   - `fields`: Array of field names, e.g., `["email"]` or `["first_name", "last_name"]`
//!   - `options`: Hash with `unique` and/or `sparse` booleans
//! - `db.drop_index(collection, name)` - Drop an index
//! - `db.list_indexes(collection)` - List indexes for a collection
//!
//! ### Raw queries
//! - `db.query(sdbql)` - Execute a raw SDBQL query

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::db::sql::MigrationRecord;
use crate::solidb_http::SoliDBClient;
use sha2::{Digest, Sha256};

fn migration_checksum(source: &str) -> String {
    format!("{:x}", Sha256::digest(source.as_bytes()))
}

/// Load a single .env file, setting variables that aren't already set
fn load_single_env_file(path: &Path) {
    if let Ok(content) = fs::read_to_string(path) {
        for line in content.lines() {
            let line = line.trim();
            // Skip comments and empty lines
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            if let Some((key, value)) = line.split_once('=') {
                let key = key.trim();
                let value = value.trim();
                // Remove quotes if present
                let value = value.trim_matches('"').trim_matches('\'');
                // Only set if not already set in environment
                if crate::platform::env::var(key).is_err() {
                    // TODO: Audit that the environment access only happens in single-threaded code.
                    unsafe { std::env::set_var(key, value) };
                }
            }
        }
    }
}

/// Load environment variables from .env files
///
/// Loading order:
/// 1. Load base `.env` file first
/// 2. If `APP_ENV` is set, load `.env.{APP_ENV}` to override values
///
/// This matches the convention used by Rails, Node.js, and other frameworks.
fn load_env_file(app_path: &Path) {
    // Credentials from systemd first, as `soli serve` reads them: a
    // migration run as a release step gets its secrets that way.
    crate::serve::env_loader::load_credentials();
    // Load base .env first
    let env_file = app_path.join(".env");
    if env_file.exists() {
        load_single_env_file(&env_file);
    }

    // Then load environment-specific file if APP_ENV is set
    if let Ok(app_env) = crate::platform::env::var("APP_ENV") {
        let env_specific = app_path.join(format!(".env.{}", app_env));
        if env_specific.exists() {
            load_single_env_file(&env_specific);
        }
    }
}

/// Configuration for database connection
#[derive(Clone)]
pub struct DbConfig {
    pub host: String,
    pub database: String,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl DbConfig {
    pub fn new(host: &str, database: &str) -> Self {
        Self {
            host: host.to_string(),
            database: database.to_string(),
            username: None,
            password: None,
        }
    }

    pub fn with_auth(mut self, username: &str, password: &str) -> Self {
        self.username = Some(username.to_string());
        self.password = Some(password.to_string());
        self
    }

    /// Load config from .env file and environment variables
    pub fn from_env(app_path: &Path) -> Self {
        // Load .env file first (won't override existing env vars)
        load_env_file(app_path);

        let host = crate::platform::env::var("SOLIDB_HOST")
            .unwrap_or_else(|_| "http://localhost:6745".to_string());
        // SEC-027: pass the URL through to `SoliDBClient::connect` with
        // its scheme intact. The previous strip + reconnect made TLS
        // impossible — `connect` would re-add `http://` regardless of
        // the operator's https:// configuration.
        // `soli db:migrate --tenant KEY` on a SoliDB connection with one
        // database per tenant migrates that tenant's.
        // With no tenant chosen, the runner leaves that connection's migrations
        // out, and its own table is in the main database.
        let database = crate::db::tenancy::active_solidb_database()
            .and_then(Result::ok)
            .unwrap_or_else(|| {
                crate::platform::env::var("SOLIDB_DATABASE")
                    .unwrap_or_else(|_| "default".to_string())
            });
        let username = crate::platform::env::var("SOLIDB_USERNAME").ok();
        let password = crate::platform::env::var("SOLIDB_PASSWORD").ok();

        Self {
            host,
            database,
            username,
            password,
        }
    }
}

/// Represents a single migration file
#[derive(Debug, Clone)]
pub struct Migration {
    pub version: String,
    pub name: String,
    pub path: PathBuf,
    /// Connection declared inside the file with `connection "name"`. A
    /// migration knows which database it belongs to, so `soli db:migrate up`
    /// needs no `--connection` flag to place it correctly.
    pub connection: Option<String>,
    /// Set when the file's `connection` declaration is malformed (a duplicate,
    /// or one that is not the first non-comment statement). Discovery fails
    /// the run rather than guessing a target.
    pub connection_error: Option<String>,
    pub checksum: String,
}

// Versions are digit strings of arbitrary width. Preserve their spelling as
// database keys, including leading zeroes, and break numeric ties consistently.
fn version_key(version: &str) -> (usize, &str, &str) {
    let digits = version.trim_start_matches('0');
    (digits.len(), digits, version)
}

impl Migration {
    /// Parse migration info from filename
    /// Expected format: YYYYMMDDHHMMSS_name.sl
    pub fn from_path(path: &Path) -> Option<Self> {
        let filename = path.file_stem()?.to_str()?;
        let parts: Vec<&str> = filename.splitn(2, '_').collect();

        if parts.len() != 2 {
            return None;
        }

        let version = parts[0].to_string();
        let name = parts[1].to_string();

        // Validate version is numeric
        if version.is_empty() || !version.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }

        // Read the declaration now: the runner must know the target before it
        // can look up which migrations that database has already applied.
        let mut checksum = String::new();
        let (connection, connection_error) = match fs::read_to_string(path) {
            Ok(src) => {
                checksum = migration_checksum(&src);
                match scan_connection(&src) {
                    Ok(name) => (name, None),
                    Err(e) => (None, Some(e)),
                }
            }
            Err(e) => (None, Some(format!("cannot be read: {e}"))),
        };

        Some(Self {
            version,
            name,
            path: path.to_path_buf(),
            connection,
            connection_error,
            checksum,
        })
    }

    /// Full migration name for display
    pub fn full_name(&self) -> String {
        format!("{}_{}", self.version, self.name)
    }
}

fn is_comment_line(line: &str) -> bool {
    line.starts_with('#') || line.starts_with("//")
}

/// Parse `connection "name"` / `connection("name")` on a single trimmed line.
fn parse_connection_line(line: &str) -> Option<String> {
    let rest = line.strip_prefix("connection")?;
    // `connection "x"` and `connection("x")` both read naturally.
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('(').unwrap_or(rest).trim_start();
    let rest = rest.strip_prefix('"')?;
    let (name, _) = rest.split_once('"')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    Some(name.to_string())
}

/// Find a top-level `connection "name"` declaration in a migration's source.
///
/// Only the first non-comment statement is considered. A line inside a
/// `"""…"""` / `[[…]]` string, or after `def up`, therefore cannot pick the
/// target. A second declaration is an error, not a silent first-wins.
pub fn scan_connection(source: &str) -> Result<Option<String>, String> {
    let mut found: Option<String> = None;
    for line in source.lines() {
        let line = line.trim();
        if line.is_empty() || is_comment_line(line) {
            continue;
        }
        if let Some(name) = parse_connection_line(line) {
            if found.is_some() {
                return Err(
                    "a migration may declare connection only once, as its first \
                     non-comment statement"
                        .into(),
                );
            }
            found = Some(name);
            continue;
        }
        // First real statement that is not `connection`: stop. A later
        // `connection "warehouse"` inside a string or after `def` is ignored.
        break;
    }
    Ok(found)
}

/// Comment out the `connection "name"` line before the file is executed.
///
/// The declaration is metadata for the runner, not a statement: at top level it
/// would call the model DSL's `connection` builtin with the wrong arity. The
/// line is replaced rather than removed so error messages keep their line
/// numbers. Only the first-statement declaration is stripped — the same one
/// [`scan_connection`] accepted.
pub fn strip_connection_declaration(source: &str) -> String {
    let mut out = Vec::with_capacity(source.lines().count());
    let mut seen_statement = false;
    for line in source.lines() {
        let trimmed = line.trim();
        if !seen_statement && (trimmed.is_empty() || is_comment_line(trimmed)) {
            out.push(line.to_string());
            continue;
        }
        if !seen_statement && parse_connection_line(trimmed).is_some() {
            seen_statement = true;
            out.push(format!("# {line}   (target read by the migration runner)"));
            continue;
        }
        seen_statement = true;
        out.push(line.to_string());
    }
    out.join("\n")
}

/// The application's code a migration runs over (and seeds, and `soli
/// runner`): the models, services, policies, mailers and features the server
/// loads, in the server's order ([`crate::serve::model_code_files`]), so a
/// class that loads there loads here.
pub fn collect_model_preamble_files(app_path: &Path) -> Vec<(PathBuf, String)> {
    crate::serve::model_code_files(app_path)
        .into_iter()
        .filter_map(|path| {
            let content = fs::read_to_string(&path).ok()?;
            Some((path.canonicalize().unwrap_or(path), content))
        })
        .collect()
}

/// A history row can outlive its file. A file can also be pending.
struct MigrationState {
    connection: String,
    version: String,
    name: String,
    file: Option<Migration>,
    applied: bool,
    integrity: Integrity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Integrity {
    Verified,
    Pending,
    Missing,
    Unverified,
    Renamed,
    Modified,
}

#[derive(serde::Serialize)]
pub struct MigrationCheck {
    pub connection: String,
    pub version: String,
    pub name: String,
    pub integrity: Integrity,
}

impl MigrationCheck {
    pub fn passes(&self) -> bool {
        matches!(self.integrity, Integrity::Verified | Integrity::Pending)
    }
}

/// Migration runner that handles up/down/status operations
pub struct MigrationRunner {
    config: DbConfig,
    app_path: PathBuf,
    migrations_path: PathBuf,
    /// `--connection NAME` from the CLI: restricts the run to that database.
    connection_filter: Option<String>,
    /// No per-migration lines: `soli test` migrates a fresh test database
    /// and reports one summary line instead.
    quiet: bool,
    /// The interpreter every migration of this run executes in, built on the
    /// first one (see [`crate::MigrationSession`]).
    session: std::cell::RefCell<Option<crate::MigrationSession>>,
}

impl MigrationRunner {
    pub fn new(config: DbConfig, app_path: &Path) -> Self {
        Self {
            config,
            app_path: app_path.to_path_buf(),
            migrations_path: app_path.join("db/migrations"),
            connection_filter: None,
            quiet: false,
            session: std::cell::RefCell::new(None),
        }
    }

    /// Silence the per-migration progress lines of `migrate_up`.
    pub fn quiet(mut self, quiet: bool) -> Self {
        self.quiet = quiet;
        self
    }

    /// Restrict the run to one named connection (`db:migrate up -c legacy`).
    pub fn with_connection_filter(mut self, name: Option<&str>) -> Self {
        self.connection_filter = name.map(str::to_string);
        self
    }

    /// Which connection a migration runs on: its own declaration first, then
    /// the CLI flag, then the default connection.
    fn target_of(&self, migration: &Migration) -> Option<String> {
        migration
            .connection
            .clone()
            .or_else(|| self.connection_filter.clone())
    }

    /// True when `--connection` was given and this migration belongs elsewhere.
    fn filtered_out(&self, migration: &Migration) -> bool {
        match (&self.connection_filter, &migration.connection) {
            (Some(filter), Some(declared)) => filter != declared,
            _ => false,
        }
    }

    /// Whether `migration` belongs on the other side of the tenant line. A
    /// connection with one database per tenant (`{tenant}` in its url) is
    /// migrated tenant by tenant: with `--tenant KEY` only its migrations run,
    /// on that tenant's database, and without one they are left for such a run.
    fn other_tenancy(&self, migration: &Migration) -> bool {
        let target = self.target_of(migration);
        let per_tenant = crate::db::registry()
            .resolve(target.as_deref())
            .map(crate::db::tenancy::is_template)
            .unwrap_or(false);
        per_tenant != crate::db::tenancy::current().is_some()
    }

    /// Left out of this run, by `--connection` or by the tenant line.
    fn excluded(&self, migration: &Migration) -> bool {
        self.filtered_out(migration) || self.other_tenancy(migration)
    }

    /// Run `f` against `target`, or the ambient connection when there is none.
    fn run_on<T>(
        &self,
        target: Option<&str>,
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        match target {
            Some(name) => crate::db::with_connection(name, f),
            None => f(),
        }
    }

    /// Map aliases of the same SQLite file to a stable history owner. Keep
    /// the original connection for running the migration and for diagnostics.
    fn history_owners(&self) -> Result<std::collections::BTreeMap<String, String>, String> {
        let reg = crate::db::registry();
        let tenant = crate::db::tenancy::current().is_some();
        let mut owners = std::collections::BTreeMap::new();
        #[cfg(feature = "sqlite")]
        let mut paths = HashMap::new();
        let mut names: Vec<_> = reg.connections.keys().collect();
        names.sort();
        for name in names {
            let spec = &reg.connections[name];
            if self
                .connection_filter
                .as_ref()
                .is_some_and(|filter| filter != name)
                || crate::db::tenancy::is_template(spec) != tenant
            {
                continue;
            }
            #[cfg(feature = "sqlite")]
            if spec.adapter == crate::db::Adapter::Sqlite {
                let active = crate::db::with_connection(name, crate::db::active_spec)?;
                if let Some(crate::db::sqlite::Target::File(path)) =
                    active.url.as_deref().map(crate::db::sqlite::parse_target)
                {
                    // A first migration may precede the creation of the file.
                    let path = std::fs::canonicalize(&path)
                        .or_else(|_| std::path::absolute(&path))
                        .map_err(|e| format!("Cannot resolve {}: {e}", path.display()))?;
                    let owner = paths.entry(path).or_insert_with(|| name.clone());
                    owners.insert(name.clone(), owner.clone());
                    continue;
                }
            }
            owners.insert(name.clone(), name.clone());
        }
        Ok(owners)
    }

    /// One history per resolved connection, shared by explicit and implicit targets.
    fn is_applied(
        &self,
        cache: &mut HashMap<String, HashMap<String, MigrationRecord>>,
        migration: &Migration,
    ) -> Result<bool, String> {
        let connection = self.connection_of(migration);
        let history = match cache.entry(connection.clone()) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let rows = self.run_on(Some(&connection), || {
                    self.ensure_adapter()?;
                    self.history(false)
                })?;
                e.insert(rows.into_iter().map(|r| (r.version.clone(), r)).collect())
            }
        };
        let Some(record) = history.get(&migration.version) else {
            return Ok(false);
        };
        Self::verify_record(migration, &connection, record)?;
        Ok(true)
    }

    fn connection_of(&self, migration: &Migration) -> String {
        self.target_of(migration)
            .unwrap_or_else(crate::db::active_connection_name)
    }

    fn verify_record(
        migration: &Migration,
        connection: &str,
        record: &MigrationRecord,
    ) -> Result<(), String> {
        let name = record.name.as_str();
        if migration.name != name {
            return Err(format!(
                "Migration {} on {connection} was recorded as {name}, but the file is {}. Restore {}_{name}.sl.",
                migration.version, migration.full_name(), migration.version
            ));
        }
        if record
            .checksum
            .as_ref()
            .is_some_and(|sum| sum != &migration.checksum)
        {
            return Err(format!("Migration {} on {connection} has a checksum mismatch. Restore {}.sl from the applied revision and create a new migration for changes.", migration.full_name(),migration.full_name()));
        }
        Ok(())
    }

    /// Ensure the selected adapter is ready (SoliDB default, or SQL pool).
    fn ensure_adapter(&self) -> Result<(), String> {
        crate::db::ensure_runtime_ready().map_err(|e| e.message())
    }

    // The CLI constructs the runner before selecting each file's connection.
    // Resolve inside run_on so the helper and the ledger share the tenant DB.
    fn solidb_config(&self) -> Result<DbConfig, String> {
        let mut config = self.config.clone();
        if let Some(database) = crate::db::tenancy::active_solidb_database() {
            config.database = database?;
        }
        Ok(config)
    }

    /// Ensure the configured database exists, creating it if absent. Lets
    /// `db:migrate up` bootstrap a brand-new database
    /// instead of failing with a 404 when no one has created it yet — the
    /// database-level analogue of the `_migrations` collection bootstrap.
    fn ensure_database(&self) -> Result<(), String> {
        self.ensure_adapter()?;
        if crate::db::is_sql() {
            // DATABASE_URL already names the target database; ensure version table.
            return crate::db::sql::ensure_migration_checksums();
        }
        let config = self.solidb_config()?;
        let mut client =
            SoliDBClient::connect(&config.host).map_err(|e| format!("Failed to connect: {}", e))?;
        if let (Some(username), Some(password)) = (&config.username, &config.password) {
            client = client.with_basic_auth(username, password);
        }
        let databases = client
            .list_databases()
            .map_err(|e| format!("Failed to list databases: {}", e))?;
        if !databases.iter().any(|d| d == &config.database) {
            client
                .create_database(&config.database)
                .map_err(|e| format!("Failed to create database '{}': {}", config.database, e))?;
            println!("  \x1b[32mCreated database\x1b[0m {}", config.database);
        }
        Ok(())
    }

    /// Get all migration files sorted by version
    pub fn get_migrations(&self) -> Result<Vec<Migration>, String> {
        if !self.migrations_path.exists() {
            return Ok(vec![]);
        }

        let mut migrations: Vec<Migration> = Vec::new();
        for entry in fs::read_dir(&self.migrations_path)
            .map_err(|e| format!("Failed to read migrations directory: {}", e))?
        {
            let entry = entry.map_err(|e| format!("Failed to read migrations directory: {}", e))?;
            if entry.path().extension().and_then(|e| e.to_str()) != Some("sl") {
                continue;
            }
            let Some(migration) = Migration::from_path(&entry.path()) else {
                eprintln!(
                    "{}: skipped, a migration is named <version>_<name>.sl",
                    entry.path().display()
                );
                continue;
            };
            if let Some(err) = &migration.connection_error {
                return Err(format!("{}: {err}", migration.path.display()));
            }
            // Resolve an in-file `connection "name"` against the registry, the
            // way `--connection` already is. Left unchecked, an unknown name
            // made `active_spec()` error, `db::is_sql()` swallow it to `false`,
            // and every step take its SoliDB branch — so a typo'd
            // `connection "legcy"` printed "Applied" while creating collections
            // in the default SoliDB database and recording the version there.
            if let Some(name) = &migration.connection {
                let reg = crate::db::registry();
                if !reg.connections.contains_key(name) {
                    let mut known: Vec<_> = reg.connections.keys().cloned().collect();
                    known.sort();
                    return Err(format!(
                        "{}: unknown database connection {name:?}. Known: {}. \
                         See config/database.toml.",
                        migration.path.display(),
                        if known.is_empty() {
                            "(none — no database.toml?)".to_string()
                        } else {
                            known.join(", ")
                        }
                    ));
                }
            }
            migrations.push(migration);
        }

        migrations.sort_by(|a, b| version_key(&a.version).cmp(&version_key(&b.version)));

        // An implicit target and an explicit connection can refer to the
        // same version table. Equal versions on other connections are legal.
        let owners = self.history_owners()?;
        let mut seen = HashMap::new();
        for migration in &migrations {
            let target = self.connection_of(migration);
            let target = owners.get(&target).cloned().unwrap_or(target);
            if let Some(first) = seen.insert((target, &migration.version), &migration.path) {
                return Err(format!(
                    "two migrations share the version {}: {} and {}. Rename one of them (a later number keeps the order).",
                    migration.version, first.display(), migration.path.display()
                ));
            }
        }

        Ok(migrations)
    }

    /// Get list of applied migrations from database
    pub fn get_applied_migrations(&self) -> Result<Vec<String>, String> {
        Ok(self
            .history(true)?
            .into_iter()
            .map(|row| row.version)
            .collect())
    }

    fn history(&self, bootstrap: bool) -> Result<Vec<MigrationRecord>, String> {
        if crate::db::is_sql() {
            return crate::db::sql::migration_history();
        }
        let config = self.solidb_config()?;

        let mut client =
            SoliDBClient::connect(&config.host).map_err(|e| format!("Failed to connect: {}", e))?;

        if let (Some(username), Some(password)) = (&config.username, &config.password) {
            client = client.with_basic_auth(username, password);
        }
        if !bootstrap
            && !client
                .list_databases()
                .map_err(|e| format!("Failed to list databases: {e}"))?
                .contains(&config.database)
        {
            return Ok(Vec::new());
        }
        client.set_database(&config.database);

        // Create _migrations collection if it doesn't exist
        let collections = client
            .list_collections()
            .map_err(|e| format!("Failed to list collections: {}", e))?;
        if !collections
            .iter()
            .any(|c| c.get("name").and_then(|n| n.as_str()) == Some("_migrations"))
        {
            if !bootstrap {
                return Ok(Vec::new());
            }
            client
                .create_collection("_migrations", None)
                .map_err(|e| format!("Failed to create _migrations collection: {}", e))?;
        }

        Self::solidb_history(&client)
    }

    fn solidb_history(client: &SoliDBClient) -> Result<Vec<MigrationRecord>, String> {
        let query = "FOR m IN _migrations SORT m.version ASC RETURN m";
        let results = client
            .query(query, None)
            .map_err(|e| format!("Failed to read applied migrations: {e}"))?;

        results
            .into_iter()
            .map(|item| {
                let version = item
                    .get("version")
                    .and_then(|v| v.as_str())
                    .ok_or("Invalid migration history: missing version")?;
                let name = item.get("name").and_then(|v| v.as_str()).ok_or_else(|| {
                    format!("Invalid migration history: missing name for {version}")
                })?;
                let checksum = match item.get("checksum") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(serde_json::Value::String(value)) => Some(value.clone()),
                    _ => return Err(format!("Invalid migration checksum for {version}")),
                };
                Ok(MigrationRecord {
                    version: version.into(),
                    name: name.into(),
                    checksum,
                })
            })
            .collect()
    }

    /// Finish reading migration metadata before running any user code. A
    /// failed batch query after `up` would leave its changes unrecorded.
    fn apply_migration(&self, migration: &Migration) -> Result<(), String> {
        if crate::db::is_sql() {
            crate::db::sql::check_migration_state(&migration.version, None)?;
            self.execute_migration(migration, "up")?;
            return crate::db::sql::record_checked_migration(
                &migration.version,
                &migration.name,
                &migration.checksum,
            );
        }
        let config = self.solidb_config()?;
        let version = migration.version.clone();
        let name = migration.name.clone();

        let mut client =
            SoliDBClient::connect(&config.host).map_err(|e| format!("Failed to connect: {}", e))?;

        if let (Some(username), Some(password)) = (&config.username, &config.password) {
            client = client.with_basic_auth(username, password);
        }
        client.set_database(&config.database);

        // Create _migrations collection if it doesn't exist
        let collections = client
            .list_collections()
            .map_err(|e| format!("Failed to list collections: {}", e))?;
        if !collections
            .iter()
            .any(|c| c.get("name").and_then(|n| n.as_str()) == Some("_migrations"))
        {
            client
                .create_collection("_migrations", None)
                .map_err(|e| format!("Failed to create _migrations collection: {}", e))?;
        }

        // Get the next batch number (SDBQL/AQL syntax)
        let batch_query =
            "FOR m IN _migrations COLLECT AGGREGATE max_batch = MAX(m.batch) RETURN { max_batch }";
        let batch_result = client
            .query(batch_query, None)
            .map_err(|e| format!("Failed to read migration batch: {e}"))?;

        let batch: i64 = batch_result
            .first()
            .and_then(|r| r.get("max_batch"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            + 1;

        self.execute_migration(migration, "up")?;
        let doc = serde_json::json!({
            "version": version,
            "name": name,
            "batch": batch,
            "checksum":migration.checksum,
            "executed_at": chrono::Utc::now().to_rfc3339()
        });

        client
            .insert("_migrations", Some(&version), doc)
            .map_err(|e| format!("Failed to record migration: {}", e))?;

        Ok(())
    }

    /// Remove a migration record
    fn remove_migration_record(&self, migration: &Migration) -> Result<(), String> {
        if crate::db::is_sql() {
            return crate::db::sql::remove_migration(&migration.version);
        }
        let config = self.solidb_config()?;
        let version = migration.version.clone();

        let mut client =
            SoliDBClient::connect(&config.host).map_err(|e| format!("Failed to connect: {}", e))?;

        if let (Some(username), Some(password)) = (&config.username, &config.password) {
            client = client.with_basic_auth(username, password);
        }
        client.set_database(&config.database);

        client
            .delete("_migrations", &version)
            .map_err(|e| format!("Failed to remove migration record: {}", e))?;

        Ok(())
    }

    /// Execute a migration's up() or down() function
    fn execute_migration(&self, migration: &Migration, direction: &str) -> Result<(), String> {
        // Read migration file. The connection declaration was already read at
        // discovery time; neutralize it so it is not executed as a statement.
        let source = fs::read_to_string(&migration.path)
            .map_err(|e| format!("Failed to read migration file: {}", e))?;
        if migration_checksum(&source) != migration.checksum {
            return Err(format!(
                "Migration {} changed after discovery. Retry the command.",
                migration.full_name()
            ));
        }
        let source = strip_connection_declaration(&source);

        if crate::db::is_sql() {
            return self.execute_migration_sql(&source, direction);
        }

        // Create interpreter with db connection
        let config = self.solidb_config()?;

        // Surface the configured credentials to the migration script.
        // Without this the inline Solidb instance below has no auth, so
        // every operation that touches an authenticated endpoint (i.e.
        // every real DB call) gets a 401 from SoliDB. Prior to the
        // exec_db_sync error-propagation fix these 401s were silently
        // converted into Value::String("Error: HTTP 401 ..."), letting
        // the migration runner stamp "Applied" while the DB had no
        // actual change applied.
        let auth_username = config.username.as_deref().unwrap_or("");
        let auth_password = config.password.as_deref().unwrap_or("");
        let auth_snippet = if !auth_username.is_empty() {
            format!("_db.auth({:?}, {:?});\n", auth_username, auth_password)
        } else {
            String::new()
        };

        // Execute the migration using the interpreter
        let full_source = format!(
            r#"
{}

// Create db connection helper with collection and index management
let _db_host = "{}";
let _db_name = "{}";
let _db = Solidb(_db_host, _db_name);
{}
class MigrationDb {{
    // Run a raw SDBQL query, optionally with bind variables
    fn query(sdbql: String, bind_vars: Any = null) -> Any {{
        if bind_vars == null {{
            return _db.query(sdbql);
        }}
        return _db.query(sdbql, bind_vars);
    }}

    // Collection management. `collection_type` is optional — pass a
    // SolidB-recognized type ("edge", "timeseries", "blob") to create a
    // typed collection. NOTE: "columnar" is NOT a document-collection type —
    // passing it here used to silently create a mislabeled document
    // collection; use create_columnar(name, columns) instead.
    fn create_collection(name: String, collection_type: String = "") -> Any {{
        if (collection_type == "columnar") {{
            throw "columnar stores are not document collections - use db.create_columnar(name, columns)";
        }}
        if (collection_type == "") {{
            return solidb_create_collection(_db, name);
        }}
        return solidb_create_collection(_db, name, collection_type);
    }}

    // Columnar store management. `columns` is an array of
    // {{ "name": ..., "type": ..., "nullable": bool?, "indexed": bool? }}
    // hashes; options accepts {{ "compression": "lz4"|"none" }}.
    fn create_columnar(name: String, columns: Any, options: Any = null) -> Any {{
        if (options == null) {{
            return solidb_create_columnar(_db, name, columns);
        }}
        return solidb_create_columnar(_db, name, columns, options);
    }}

    fn drop_columnar(name: String) -> Any {{
        return solidb_drop_columnar(_db, name);
    }}

    fn drop_collection(name: String) -> Any {{
        return solidb_drop_collection(_db, name);
    }}

    // Timeseries retention: delete documents older than the RFC3339 cutoff.
    // Returns the number of deleted documents.
    fn prune_collection(name: String, older_than: String) -> Any {{
        return solidb_prune_collection(_db, name, older_than);
    }}

    fn list_collections() -> Any {{
        return solidb_list_collections(_db);
    }}

    fn collection_stats(name: String) -> Any {{
        return solidb_collection_stats(_db, name);
    }}

    // Index management
    fn create_index(collection: String, name: String, fields: Any, options: Any) -> Any {{
        return solidb_create_index(_db, collection, name, fields, options);
    }}

    fn drop_index(collection: String, name: String) -> Any {{
        return solidb_drop_index(_db, collection, name);
    }}

    fn list_indexes(collection: String) -> Any {{
        return solidb_list_indexes(_db, collection);
    }}

    // Counter fields: the database numbers a field on insert
    fn create_counter(collection: String, field: String, options: Any = null) -> Any {{
        return solidb_create_counter(_db, collection, field, options);
    }}

    fn drop_counter(collection: String, field: String) -> Any {{
        return solidb_drop_counter(_db, collection, field);
    }}

    fn list_counters(collection: String) -> Any {{
        return solidb_list_counters(_db, collection);
    }}

    fn set_counter_next(collection: String, field: String, next: Int) -> Any {{
        return solidb_set_counter_next(_db, collection, field, next);
    }}

    // Field rules: what the collection asks of a field of its documents
    fn set_field_rules(collection: String, rules: Any) -> Any {{
        return solidb_set_field_rules(_db, collection, rules);
    }}

    fn list_field_rules(collection: String) -> Any {{
        return solidb_list_field_rules(_db, collection);
    }}

    // Foreign keys: a field holds the key of a document of another collection
    fn add_foreign_key(collection: String, field: String, references: String, options: Any = null) -> Any {{
        return solidb_create_foreign_key(_db, collection, field, references, options);
    }}

    fn remove_foreign_key(collection: String, name: String) -> Any {{
        return solidb_drop_foreign_key(_db, collection, name);
    }}

    fn list_foreign_keys(collection: String) -> Any {{
        return solidb_list_foreign_keys(_db, collection);
    }}

    // Vector index management
    fn create_vector_index(collection: String, name: String, field: String, dimension: Int, options: Any = "cosine") -> Any {{
        return solidb_create_vector_index(_db, collection, name, field, dimension, options);
    }}

    fn drop_vector_index(collection: String, name: String) -> Any {{
        return solidb_drop_vector_index(_db, collection, name);
    }}
}}

let db = MigrationDb();

// Run the migration
{}(db);
"#,
            source, config.host, config.database, auth_snippet, direction
        );

        // Cache SOLIDB_* so the Model ORM can reach SoliDB (same bootstrap as
        // `db:seed`). JWT is acquired lazily on first authenticated call.
        crate::interpreter::builtins::model::init_db_config();

        self.run_in_session(&full_source, Some(&migration.path))
            .map_err(|e| format!("Migration {} failed: {}", direction, e))
    }

    /// Run a migration's full source in this runner's [`MigrationSession`],
    /// loading the application's classes into it on first use — once
    /// per run, not once per migration — so migrations can call
    /// `User.create(...)`, run data backfills through the Model API, etc.
    /// without explicit imports, as seeds and the test runner do.
    ///
    /// A failed migration drops the session: whatever it left behind (a
    /// half-unwound call stack, a model class it reopened) does not reach
    /// the next run's migrations.
    fn run_in_session(&self, source: &str, path: Option<&Path>) -> Result<(), String> {
        let mut slot = self.session.borrow_mut();
        if slot.is_none() {
            let preamble = collect_model_preamble_files(&self.app_path);
            *slot = Some(crate::MigrationSession::new(&preamble).map_err(|e| e.to_string())?);
        }
        let Some(session) = slot.as_mut() else {
            return Err("migration session unavailable".to_string());
        };
        let result = session.run(source, path).map_err(|e| e.to_string());
        if result.is_err() {
            *slot = None;
        }
        result
    }

    /// SQL migration runner (Postgres / MySQL / SQLite): create_table / drop_table.
    fn execute_migration_sql(&self, source: &str, direction: &str) -> Result<(), String> {
        let full_source = format!(
            r#"
{source}

class MigrationDb {{
    # No column hash -> a document table (_key + doc). With one -> real columns.
    fn create_table(name: String, columns: Any = null) -> Any {{
        if (columns == null) {{
            return __soli_sql_create_table(name);
        }}
        return __soli_sql_create_columns(name, columns);
    }}

    fn drop_table(name: String) -> Any {{
        return __soli_sql_drop_table(name);
    }}

    fn add_column(table: String, name: String, column_type: Any) -> Any {{
        return __soli_sql_add_column(table, name, column_type);
    }}

    fn drop_column(table: String, name: String) -> Any {{
        return __soli_sql_drop_column(table, name);
    }}

    # `from` is a reserved word in Soli, hence the explicit parameter names.
    fn rename_column(table: String, old_name: String, new_name: String) -> Any {{
        return __soli_sql_rename_column(table, old_name, new_name);
    }}

    fn rename_table(old_name: String, new_name: String) -> Any {{
        return __soli_sql_rename_table(old_name, new_name);
    }}

    fn add_index(table: String, columns: Any, options: Any = null) -> Any {{
        return __soli_sql_add_index(table, columns, options);
    }}

    fn drop_index(table: String, name: String) -> Any {{
        return __soli_sql_drop_index(table, name);
    }}

    # The indexes of a table, as [{{"name": …}}] — SoliDB's shape, so the
    # `down` of a shared migration keeps working on SQL.
    fn list_indexes(table: String) -> Any {{
        return __soli_sql_list_indexes(table);
    }}

    # SoliDB-shaped index call, so a shared migration keeps working on SQL.
    fn create_index(table: String, name: String, fields: Any, options: Any = null) -> Any {{
        let opts = {{ "name": name }};
        for key in (options ?? {{}}).keys {{
            if (!["unique", "type", "sparse"].contains(key)) {{
                throw "create_index() has no option \"" + str(key) + "\" (options: unique, type, sparse)";
            }}
        }}
        if (options != null && options["unique"] == true) {{
            opts["unique"] = true;
        }}
        return __soli_sql_add_index(table, fields, opts);
    }}

    # Anything the portable DSL cannot express. Engine-specific by definition.
    fn execute(sql: String) -> Any {{
        return __soli_sql_execute(sql);
    }}

    # Document-collection alias — same as create_table on SQL adapters.
    fn create_collection(name: String, collection_type: String = "") -> Any {{
        if (collection_type != "" && collection_type != "document") {{
            throw "SQL migrations only support document tables (create_table / create_collection without type). Typed collections (edge/timeseries/blob) are SoliDB-only.";
        }}
        return __soli_sql_create_table(name);
    }}

    fn drop_collection(name: String) -> Any {{
        return __soli_sql_drop_table(name);
    }}

    fn query(sdbql: String, bind_vars: Any = null) -> Any {{
        throw "Raw SDBQL db.query is SoliDB-only. On SQL adapters use create_table / drop_table.";
    }}

    fn create_columnar(name: String, columns: Any, options: Any = null) -> Any {{
        throw "create_columnar is SoliDB-only.";
    }}

    fn create_vector_index(collection: String, name: String, field: String, dimension: Int, options: Any = "cosine") -> Any {{
        throw "create_vector_index is SoliDB-only.";
    }}

    fn create_counter(collection: String, field: String, options: Any = null) -> Any {{
        throw "create_counter is SoliDB-only.";
    }}

    fn drop_counter(collection: String, field: String) -> Any {{
        throw "drop_counter is SoliDB-only.";
    }}

    fn list_counters(collection: String) -> Any {{
        throw "list_counters is SoliDB-only.";
    }}

    fn set_counter_next(collection: String, field: String, next: Int) -> Any {{
        throw "set_counter_next is SoliDB-only.";
    }}

    fn set_field_rules(collection: String, rules: Any) -> Any {{
        throw "set_field_rules is SoliDB-only.";
    }}

    fn list_field_rules(collection: String) -> Any {{
        throw "list_field_rules is SoliDB-only.";
    }}

    fn add_foreign_key(collection: String, field: String, references: String, options: Any = null) -> Any {{
        throw "add_foreign_key is SoliDB-only.";
    }}

    fn remove_foreign_key(collection: String, name: String) -> Any {{
        throw "remove_foreign_key is SoliDB-only.";
    }}

    fn list_foreign_keys(collection: String) -> Any {{
        throw "list_foreign_keys is SoliDB-only.";
    }}
}}

let db = MigrationDb();
{direction}(db);
"#
        );

        // The application's classes are loaded once per run, same as the
        // SoliDB path, so a data migration can use the Model API without an
        // explicit `import`.
        self.run_in_session(&full_source, None)
            .map_err(|e| format!("Migration {direction} failed: {e}"))
    }

    /// Run all pending migrations
    pub fn migrate_up(&self) -> Result<MigrationResult, String> {
        let migrations = self.get_migrations()?;
        let mut cache = HashMap::new();
        let mut applied_migrations = Vec::new();
        let mut skipped = 0usize;
        let mut other_tenancy = 0usize;
        let mut pending = Vec::new();

        for migration in &migrations {
            if self.filtered_out(migration) {
                skipped += 1;
                continue;
            }
            if self.other_tenancy(migration) {
                other_tenancy += 1;
                continue;
            }
            if !self.is_applied(&mut cache, migration)? {
                pending.push(migration);
            }
        }

        // Check all selected histories before running even an earlier pending file.
        let mut ready = std::collections::HashSet::new();
        for migration in pending {
            let target = self.connection_of(migration);
            if ready.insert(target.clone()) {
                self.run_on(Some(&target), || self.ensure_database())?;
            }
            if !self.quiet {
                match &migration.connection {
                    Some(name) => println!(
                        "  \x1b[33mMigrating\x1b[0m {} \x1b[90m[{}]\x1b[0m",
                        migration.full_name(),
                        name
                    ),
                    None => println!("  \x1b[33mMigrating\x1b[0m {}", migration.full_name()),
                }
            }

            self.run_on(Some(&target), || {
                crate::db::sql::run_migration(|| self.apply_migration(migration))
            })?;

            if !self.quiet {
                println!("  \x1b[32m   Applied\x1b[0m {}", migration.full_name());
            }
            applied_migrations.push(migration.full_name());
        }

        if applied_migrations.is_empty() {
            return Ok(MigrationResult {
                applied: vec![],
                message: tenancy_note(&skip_note("No pending migrations", skipped), other_tenancy),
            });
        }

        Ok(MigrationResult {
            message: tenancy_note(
                &skip_note(
                    &format!("Applied {} migration(s)", applied_migrations.len()),
                    skipped,
                ),
                other_tenancy,
            ),
            applied: applied_migrations,
        })
    }

    /// Join files with history in both directions. Read each database
    /// once, even when the last file targeting it has been removed.
    fn inventory(&self) -> Result<Vec<MigrationState>, String> {
        self.read_inventory(true)
    }

    /// Audit every selected version, including discrepancies after the first.
    pub fn verify(&self) -> Result<Vec<MigrationCheck>, String> {
        Ok(self
            .read_inventory(false)?
            .into_iter()
            .map(|row| MigrationCheck {
                connection: row.connection,
                version: row.version,
                name: row.name,
                integrity: row.integrity,
            })
            .collect())
    }

    fn read_inventory(&self, strict: bool) -> Result<Vec<MigrationState>, String> {
        let migrations = self.get_migrations()?;
        self.ensure_adapter()?;
        let owners = self.history_owners()?;
        let mut files = HashMap::new();
        for m in migrations {
            if !self.excluded(&m) {
                let target = self.connection_of(&m);
                let owner = owners
                    .get(&target)
                    .ok_or_else(|| format!("Unknown connection {target}"))?;
                files.insert((owner.clone(), m.version.clone()), m);
            }
        }
        let mut rows = Vec::new();
        for (connection, owner) in &owners {
            if connection != owner {
                continue;
            }
            let history = self
                .run_on(Some(connection), || self.history(false))
                .map_err(|e| format!("Cannot read migration history on {connection}: {e}"))?;
            for record in history {
                let version = record.version.clone();
                let file = files.remove(&(connection.clone(), version.clone()));
                let connection = file
                    .as_ref()
                    .map(|m| self.connection_of(m))
                    .unwrap_or_else(|| connection.clone());
                let integrity = match &file {
                    None => Integrity::Missing,
                    Some(m) => match Self::verify_record(m, &connection, &record) {
                        Err(e) if strict => return Err(e),
                        Err(_) if m.name != record.name => Integrity::Renamed,
                        // ignored: the status is what the error says
                        Err(_) => Integrity::Modified,
                        Ok(()) if record.checksum.is_none() => Integrity::Unverified,
                        Ok(()) => Integrity::Verified,
                    },
                };
                rows.push(MigrationState {
                    connection,
                    version,
                    name: record.name,
                    file,
                    integrity,
                    applied: true,
                });
            }
        }
        rows.extend(files.into_values().map(|m| MigrationState {
            connection: self.connection_of(&m),
            version: m.version.clone(),
            name: m.name.clone(),
            file: Some(m),
            applied: false,
            integrity: Integrity::Pending,
        }));
        rows.sort_by(|a, b| {
            version_key(&a.version)
                .cmp(&version_key(&b.version))
                .then(b.connection.cmp(&a.connection))
        });
        Ok(rows)
    }

    fn rollback_plan(
        &self,
        steps: Option<usize>,
        to: Option<&str>,
    ) -> Result<Vec<Migration>, String> {
        let rows = self.inventory()?;
        if let Some(boundary) = to {
            let mut targets = rows.iter().filter(|row| row.version == boundary).peekable();
            if targets.peek().is_none() {
                return Err(format!("Unknown migration version {boundary}"));
            }
            for target in targets {
                if !target.applied || target.file.is_none() {
                    return Err(format!("Migration {boundary} on {} must have both an applied record and a file before rollback", target.connection));
                }
            }
        }
        let mut plan = Vec::new();
        for row in rows
            .into_iter()
            .rev()
            .filter(|row| {
                row.applied && to.is_none_or(|v| version_key(&row.version) > version_key(v))
            })
            .take(steps.unwrap_or(usize::MAX))
        {
            let Some(m) = row.file else {
                return Err(format!(
                    "Cannot roll back: migration {} is recorded as applied on {} \
                     but its file is missing from {}. Restore {}_{}.sl before rolling back.",
                    row.version,
                    row.connection,
                    self.migrations_path.display(),
                    row.version,
                    row.name
                ));
            };
            plan.push(m);
        }
        Ok(plan)
    }

    /// Check the full history before undoing anything, then replay exactly
    /// the selected file. Pending migrations belong to `up` and `reset`.
    pub fn migrate_redo(&self) -> Result<MigrationResult, String> {
        let Some(m) = self.rollback_plan(None, None)?.into_iter().next() else {
            return Ok(MigrationResult {
                message: "No migrations to redo".into(),
                applied: vec![],
            });
        };
        let target = self.connection_of(&m);
        self.run_on(Some(&target), || {
            if crate::db::is_sql() {
                crate::db::sql::ensure_migration_checksums()?;
            }
            crate::db::sql::run_migration(|| {
                crate::db::sql::check_migration_checksum(
                    &m.version,
                    Some(&m.name),
                    Some(&m.checksum),
                )?;
                self.execute_migration(&m, "down")?;
                self.remove_migration_record(&m)?;
                self.apply_migration(&m)
            })
        })?;
        Ok(MigrationResult {
            message: format!("Redid {} on {target}", m.full_name()),
            applied: vec![m.full_name()],
        })
    }

    fn revert(&self, migration: &Migration) -> Result<(), String> {
        match &migration.connection {
            Some(name) => println!(
                "  \x1b[33mRolling back\x1b[0m {} \x1b[90m[{}]\x1b[0m",
                migration.full_name(),
                name
            ),
            None => println!("  \x1b[33mRolling back\x1b[0m {}", migration.full_name()),
        }

        let target = self.target_of(migration);
        self.run_on(target.as_deref(), || {
            crate::db::sql::run_migration(|| {
                crate::db::sql::check_migration_checksum(
                    &migration.version,
                    Some(&migration.name),
                    Some(&migration.checksum),
                )?;
                self.execute_migration(migration, "down")?;
                self.remove_migration_record(migration)
            })
        })?;

        println!("  \x1b[32m   Reverted\x1b[0m {}", migration.full_name());

        Ok(())
    }

    pub fn migrate_down(&self) -> Result<MigrationResult, String> {
        let mut result = self.migrate_down_steps(Some(1))?;
        if let Some(name) = result.applied.first() {
            result.message = format!("Rolled back {name}");
        }
        Ok(result)
    }

    /// Roll back up to `steps` migrations, newest first. None reverts all.
    pub fn migrate_down_steps(&self, steps: Option<usize>) -> Result<MigrationResult, String> {
        self.rollback(steps, None)
    }

    fn rollback(&self, steps: Option<usize>, to: Option<&str>) -> Result<MigrationResult, String> {
        let mut reverted = Vec::new();
        for migration in self.rollback_plan(steps, to)? {
            self.revert(&migration)?;
            reverted.push(migration.full_name());
        }
        let message = if reverted.is_empty() {
            "No migrations to rollback".to_string()
        } else {
            format!("Rolled back {} migration(s)", reverted.len())
        };
        Ok(MigrationResult {
            message,
            applied: reverted,
        })
    }

    /// Roll back every applied migration newer than `version` (which stays
    /// applied), so `--to 20240101000000` lands the schema at that version.
    pub fn migrate_down_to(&self, version: &str) -> Result<MigrationResult, String> {
        self.rollback(None, Some(version))
    }

    /// Show migration status
    pub fn status(&self) -> Result<MigrationStatus, String> {
        let statuses: Vec<_> = self
            .inventory()?
            .into_iter()
            .map(|row| {
                let missing = row.file.is_none();
                MigrationStatusEntry {
                    version: row.version,
                    name: row.name,
                    applied: row.applied,
                    missing,
                    verified: row.integrity == Integrity::Verified,
                    connection: match row.file {
                        Some(m) => m.connection,
                        None => Some(row.connection),
                    },
                }
            })
            .collect();

        let pending_count = statuses.iter().filter(|s| !s.applied).count();
        let applied_count = statuses.iter().filter(|s| s.applied).count();

        Ok(MigrationStatus {
            entries: statuses,
            pending_count,
            applied_count,
        })
    }
}

/// Result of a migration operation
pub struct MigrationResult {
    pub message: String,
    pub applied: Vec<String>,
}

/// Status of all migrations
pub struct MigrationStatus {
    pub entries: Vec<MigrationStatusEntry>,
    pub pending_count: usize,
    pub applied_count: usize,
}

/// Status of a single migration
pub struct MigrationStatusEntry {
    pub version: String,
    pub name: String,
    pub applied: bool,
    pub missing: bool,
    pub verified: bool,
    /// Connection declared in the file, when it declares one.
    pub connection: Option<String>,
}

/// Append "(N skipped …)" when `--connection` held migrations back.
fn skip_note(message: &str, skipped: usize) -> String {
    if skipped == 0 {
        return message.to_string();
    }
    format!("{message} ({skipped} skipped — declared another connection)")
}

/// Append what the tenant line held back: tenant migrations on a plain run,
/// main-database ones on a `--tenant` run.
fn tenancy_note(message: &str, held_back: usize) -> String {
    if held_back == 0 {
        return message.to_string();
    }
    if crate::db::tenancy::current().is_some() {
        format!("{message} ({held_back} skipped — main database; run without --tenant)")
    } else {
        format!("{message} ({held_back} skipped — one database per tenant; run with --tenant KEY)")
    }
}

/// Generate a new migration file
pub fn generate_migration(app_path: &Path, name: &str) -> Result<PathBuf, String> {
    let migrations_path = app_path.join("db/migrations");

    // Create migrations directory if it doesn't exist
    fs::create_dir_all(&migrations_path)
        .map_err(|e| format!("Failed to create migrations directory: {}", e))?;

    // The version: now, or the first later second no migration has. Two
    // generated in the same second would share one, and a version identifies
    // a migration.
    let taken: Vec<String> = fs::read_dir(&migrations_path)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let mut moment = chrono::Local::now();
    let mut timestamp = moment.format("%Y%m%d%H%M%S").to_string();
    while taken
        .iter()
        .any(|file| file.starts_with(&format!("{timestamp}_")))
    {
        moment += chrono::Duration::seconds(1);
        timestamp = moment.format("%Y%m%d%H%M%S").to_string();
    }

    // Sanitize name
    let safe_name: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();

    let filename = format!("{}_{}.sl", timestamp, safe_name);
    let filepath = migrations_path.join(&filename);

    // Generate migration template
    let template = format!(
        r#"# Migration: {}
# Created: {}
#
# Runs on the default connection. To target another one, uncomment this —
# then `soli db:migrate up` places it correctly with no --connection flag:
#
# connection "legacy"

fn up(db: Any) -> Any {{
    # SoliDB collection helpers:
    #   db.create_collection("users")
    #   db.drop_collection("users")
    #   db.create_index("users", "idx_email", ["email"], {{ "unique": true }})
    #   db.query("FOR doc IN users RETURN doc")
    #
    # SQL adapters (postgres / mysql / sqlite) — a document table:
    #   db.create_table("users")
    #
    # SQL adapters — a table with real columns, portable across all three:
    #   db.create_table("users", {{
    #     "id":         "pk",
    #     "email":      {{ "type": "string", "limit": 255, "null": false }},
    #     "age":        "integer",
    #     "balance":    "decimal(10,2)",
    #     "active":     {{ "type": "boolean", "default": true }},
    #     "settings":   "json",
    #     "team_id":    {{ "type": "bigint", "references": "teams" }},
    #     "timestamps": true
    #   }})
    #   db.add_index("users", ["email"], {{ "unique": true }})
    #   db.add_column("users", "nickname", "string")
    #   db.rename_column("users", "nickname", "handle")
    #   db.drop_column("users", "handle")
    #   db.execute("…")   # engine-specific escape hatch
}}

fn down(db: Any) -> Any {{
    # Rollback the changes made in up()
}}
"#,
        name,
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    );

    fs::write(&filepath, template).map_err(|e| format!("Failed to write migration file: {}", e))?;

    Ok(filepath)
}

/// Print migration status in a nice format
pub fn print_status(status: &MigrationStatus) {
    println!();
    println!("  \x1b[1mDatabase Migrations\x1b[0m");
    println!();

    if status.entries.is_empty() {
        println!("  No migrations found.");
        println!();
        println!("  Create one with: \x1b[36msoli db:migrate generate <name>\x1b[0m");
        println!();
        return;
    }

    // Only show the connection column when a migration actually declares one,
    // so single-database apps see the same table as before.
    let show_connection = status.entries.iter().any(|e| e.connection.is_some());

    if show_connection {
        println!(
            "  {:14}  {:30}  {:12}  {:10}",
            "Version", "Name", "Connection", "Status"
        );
        println!("  {:-<14}  {:-<30}  {:-<12}  {:-<10}", "", "", "", "");
    } else {
        println!("  {:14}  {:30}  {:10}", "Version", "Name", "Status");
        println!("  {:-<14}  {:-<30}  {:-<10}", "", "", "");
    }

    for entry in &status.entries {
        let status_str = if entry.missing {
            "\x1b[31mup (missing file)\x1b[0m"
        } else if entry.applied && !entry.verified {
            "\x1b[33mup (unverified)\x1b[0m"
        } else if entry.applied {
            "\x1b[32m   up   \x1b[0m"
        } else {
            "\x1b[33m  down  \x1b[0m"
        };

        if show_connection {
            println!(
                "  {:14}  {:30}  {:12}  {}",
                entry.version,
                entry.name,
                entry.connection.as_deref().unwrap_or("(default)"),
                status_str
            );
        } else {
            println!("  {:14}  {:30}  {}", entry.version, entry.name, status_str);
        }
    }

    println!();
    println!(
        "  \x1b[32m{}\x1b[0m applied, \x1b[33m{}\x1b[0m pending",
        status.applied_count, status.pending_count
    );
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_history_query_is_not_an_empty_database() -> Result<(), String> {
        // A client without a selected database fails before issuing any HTTP request.
        let client = SoliDBClient::connect("localhost").map_err(|e| e.to_string())?;
        assert!(MigrationRunner::solidb_history(&client)
            .is_err_and(|e| e.contains("Failed to read applied migrations")));
        Ok(())
    }

    #[test]
    fn scans_a_declared_connection() {
        assert_eq!(
            scan_connection("connection \"legacy\"\n\ndef up(db)\nend\n")
                .unwrap()
                .as_deref(),
            Some("legacy")
        );
        // Both spellings read naturally.
        assert_eq!(
            scan_connection("connection(\"warehouse\")")
                .unwrap()
                .as_deref(),
            Some("warehouse")
        );
        // Leading comments and blank lines do not hide it.
        assert_eq!(
            scan_connection("# Migration: create orders\n\nconnection \"analytics\"\n")
                .unwrap()
                .as_deref(),
            Some("analytics")
        );
    }

    #[test]
    fn a_file_without_a_declaration_targets_the_default() {
        assert_eq!(
            scan_connection("def up(db)\n  db.create_table(\"posts\")\nend").unwrap(),
            None
        );
        // A commented-out declaration must not count.
        assert_eq!(
            scan_connection("# connection \"legacy\"\ndef up(db)\nend").unwrap(),
            None
        );
        assert_eq!(scan_connection("// connection \"legacy\"").unwrap(), None);
        // Neither does a mention inside other code.
        assert_eq!(
            scan_connection("def up(db)\n  print(\"connection \\\"legacy\\\"\")\nend").unwrap(),
            None
        );
        assert_eq!(scan_connection("connection \"\"").unwrap(), None);
    }

    #[test]
    fn connection_inside_a_string_or_after_def_does_not_count() {
        // The first non-comment statement is the triple-quoted string, so the
        // `connection` line inside it is not a declaration.
        let source = "\"\"\"\nTo run against warehouse:\nconnection \"warehouse\"\n\"\"\"\n\ndef up(db)\nend\n";
        assert_eq!(scan_connection(source).unwrap(), None);
        // After `def` is too late.
        assert_eq!(
            scan_connection("def up(db)\nconnection \"legacy\"\nend").unwrap(),
            None
        );
    }

    #[test]
    fn a_second_connection_declaration_is_an_error() {
        let err = scan_connection("connection \"legacy\"\nconnection \"warehouse\"\n").unwrap_err();
        assert!(err.contains("only once"), "{err}");
    }

    #[test]
    fn the_declaration_is_neutralized_before_execution() {
        let source = "connection \"analytics\"\n\ndef up(db)\n  db.create_table(\"events\")\nend\n";
        let stripped = strip_connection_declaration(source);
        // Commented out, so it is not executed as a call…
        assert!(stripped.lines().next().unwrap().starts_with("# connection"));
        // …with the line count preserved, so error line numbers still match.
        assert_eq!(stripped.lines().count(), source.trim_end().lines().count());
        assert!(stripped.contains("db.create_table(\"events\")"));
        // A file without a declaration is untouched.
        let plain = "def up(db)\nend";
        assert_eq!(strip_connection_declaration(plain), plain);
        // A connection line inside a string is not the declaration — leave it.
        let quoted = "\"\"\"\nconnection \"warehouse\"\n\"\"\"\ndef up(db)\nend";
        assert_eq!(strip_connection_declaration(quoted), quoted);
    }

    #[test]
    fn the_cli_flag_is_a_filter_not_an_override() {
        let migration = |connection: Option<&str>| Migration {
            version: "20260812000001".into(),
            name: "create_orders".into(),
            path: PathBuf::from("db/migrations/20260812000001_create_orders.sl"),
            connection: connection.map(str::to_string),
            connection_error: None,
            checksum: String::new(),
        };
        let runner = |filter: Option<&str>| {
            MigrationRunner::new(
                DbConfig::new("http://localhost:6745", "test"),
                Path::new("."),
            )
            .with_connection_filter(filter)
        };

        // No flag: the file's own declaration decides, else the default.
        assert_eq!(
            runner(None)
                .target_of(&migration(Some("legacy")))
                .as_deref(),
            Some("legacy")
        );
        assert_eq!(runner(None).target_of(&migration(None)), None);

        // With a flag: undeclared migrations follow it…
        assert_eq!(
            runner(Some("legacy"))
                .target_of(&migration(None))
                .as_deref(),
            Some("legacy")
        );
        // …a declared migration keeps its own target…
        assert_eq!(
            runner(Some("legacy"))
                .target_of(&migration(Some("legacy")))
                .as_deref(),
            Some("legacy")
        );
        // …and one belonging to another database is held back rather than
        // being run against the wrong schema.
        assert!(runner(Some("legacy")).filtered_out(&migration(Some("warehouse"))));
        assert!(!runner(Some("legacy")).filtered_out(&migration(Some("legacy"))));
        assert!(!runner(None).filtered_out(&migration(Some("warehouse"))));
    }

    #[test]
    fn skip_note_only_appears_when_something_was_skipped() {
        assert_eq!(
            skip_note("Applied 2 migration(s)", 0),
            "Applied 2 migration(s)"
        );
        assert!(skip_note("No pending migrations", 3).contains("3 skipped"));
    }

    #[cfg(all(test, feature = "sqlite"))]
    mod sqlite_tests {
        use super::*;

        /// Private SQLite file(s) + registry override. Same lock as the adapter
        /// tests so we never race another module's override.
        fn with_sqlite_app(names: &[&str], f: impl FnOnce(&Path)) {
            use crate::db::registry::{
                clear_registry_override, registry_test_lock, set_registry_for_tests,
                ConnectionRegistry, ConnectionSpec,
            };
            use crate::db::Adapter;
            use std::collections::HashMap;

            let _lock = registry_test_lock()
                .lock()
                .unwrap_or_else(|e| e.into_inner());

            let root = std::env::temp_dir().join(format!(
                "soli-mig-e2e-{}-{}",
                std::process::id(),
                names.join("-")
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("db/migrations")).expect("app dir");

            let mut connections = HashMap::new();
            for name in names {
                let db_path = root.join(format!("{name}.sqlite3"));
                connections.insert(
                    (*name).to_string(),
                    ConnectionSpec {
                        name: (*name).to_string(),
                        adapter: Adapter::Sqlite,
                        url: Some(format!("sqlite://{}", db_path.display())),
                        solidb_host: None,
                        solidb_database: None,
                        solidb_username: None,
                        solidb_password: None,
                        solidb_api_key: None,
                        pool_size: Some(2),
                        replicas: Vec::new(),
                        replica_delay: None,
                    },
                );
            }
            set_registry_for_tests(ConnectionRegistry {
                default: names[0].to_string(),
                connections,
                from_file: false,
            });

            struct Cleanup(PathBuf);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    crate::interpreter::builtins::model::clear_all_model_registries();
                    crate::db::introspect::clear_schema_cache();
                    clear_registry_override();
                    let _ = fs::remove_dir_all(&self.0);
                }
            }
            let _cleanup = Cleanup(root.clone());
            f(&root);
        }

        fn write_migration(app: &Path, filename: &str, source: &str) {
            fs::write(app.join("db/migrations").join(filename), source).expect("write migration");
        }

        fn runner(app: &Path) -> MigrationRunner {
            MigrationRunner::new(DbConfig::new("unused", "unused"), app)
        }

        #[test]
        fn migrate_up_and_down_create_and_drop_a_column_table() {
            with_sqlite_app(&["primary"], |app| {
                write_migration(
                    app,
                    "20260813000001_create_invoices.sl",
                    r#"
def up(db)
  db.create_table("invoices", {
    "id": "pk",
    "code": { "type": "string", "limit": 32, "null": false },
    "total": "decimal(10,2)",
    "timestamps": true
  })
  db.add_index("invoices", ["code"], { "unique": true })
end

def down(db)
  db.drop_table("invoices")
end
"#,
                );

                let up = runner(app).migrate_up().expect("up");
                assert_eq!(up.applied, vec!["20260813000001_create_invoices"]);
                crate::db::introspect::get_schema("invoices").expect("table exists after up");

                let again = runner(app).migrate_up().expect("second up");
                assert!(
                    again.applied.is_empty(),
                    "a second up must be a no-op: {}",
                    again.message
                );

                let down = runner(app).migrate_down().expect("down");
                assert_eq!(down.applied, vec!["20260813000001_create_invoices"]);
                crate::db::introspect::clear_schema_cache();
                assert!(
                    crate::db::introspect::get_schema("invoices").is_err(),
                    "table must be gone after down"
                );
            });
        }

        #[test]
        fn run_migration_source_executes_create_table_and_execute() {
            with_sqlite_app(&["interp"], |app| {
                write_migration(
                    app,
                    "20260813000002_notes.sl",
                    r#"
def up(db)
  db.create_table("notes", {
    "id": "pk",
    "body": "text"
  })
  db.add_column("notes", "author", "string")
  db.execute("CREATE INDEX IF NOT EXISTS idx_notes_body ON notes (body)")
end

def down(db)
  db.drop_table("notes")
end
"#,
                );
                runner(app).migrate_up().expect("up");
                let raw = crate::db::sqlite::introspect_table("notes").expect("introspect");
                let names: Vec<&str> = raw.columns.iter().map(|(name, ..)| name.as_str()).collect();
                assert!(names.contains(&"body"), "{names:?}");
                assert!(
                    names.contains(&"author"),
                    "add_column must have run: {names:?}"
                );
            });
        }

        #[test]
        fn migrations_share_the_preamble_but_not_each_others_scope() {
            // One `MigrationSession` per run: every migration sees the models it
            // loaded once, and none sees what an earlier migration declared.
            with_sqlite_app(&["session"], |app| {
                let models = app.join("app/models");
                fs::create_dir_all(&models).expect("app/models");
                fs::write(models.join("note.sl"), "class Note < Model\nend\n").expect("model");

                write_migration(
                    app,
                    "20260813000005_first.sl",
                    r#"
def helper_from_first
  "first"
end

def up(db)
  db.create_table("notes", { "id": "pk", "body": "text" })
  assert(Note != null)
end

def down(db)
end
"#,
                );
                write_migration(
                    app,
                    "20260813000006_second.sl",
                    r#"
def up(db)
  assert(Note != null)
  db.create_table("tags", { "id": "pk" })
end

def down(db)
end
"#,
                );
                let up = runner(app).migrate_up().expect("both migrations see Note");
                assert_eq!(up.applied.len(), 2, "{:?}", up.applied);

                write_migration(
                    app,
                    "20260813000007_third.sl",
                    r#"
def up(db)
  helper_from_first()
end

def down(db)
end
"#,
                );
                // Declare the helper in this runner's session first, the way the
                // first migration did: the third one, in the same session, must
                // still not see it.
                let runner = runner(app);
                runner
                    .run_in_session("def helper_from_first\n  \"first\"\nend\n", None)
                    .expect("declare in a scope of its own");
                let err = match runner.migrate_up() {
                    Ok(ok) => panic!("the third migration must fail, applied {:?}", ok.applied),
                    Err(err) => err,
                };
                assert!(err.contains("helper_from_first"), "{err}");
            });
        }

        #[test]
        fn a_sql_migration_sees_auto_loaded_models() {
            // The SQL path runs through the same `MigrationSession` as the SoliDB
            // path — it needs the model preamble or a data migration on
            // Postgres/MySQL/SQLite raises "Undefined variable".
            with_sqlite_app(&["models"], |app| {
                let models = app.join("app/models");
                fs::create_dir_all(&models).expect("app/models");
                fs::write(
                    models.join("note.sl"),
                    r#"
class Note < Model
end
"#,
                )
                .expect("write model");

                write_migration(
                    app,
                    "20260813000004_uses_model.sl",
                    r#"
def up(db)
  db.create_table("notes", { "id": "pk", "body": "text" })
  # Would raise "Undefined variable: Note" if models were not preloaded.
  assert(Note != null)
end

def down(db)
  db.drop_table("notes")
end
"#,
                );
                runner(app)
                    .migrate_up()
                    .expect("model class must be in scope");
            });
        }

        /// A model's custom validation that calls a class of `app/services/`,
        /// saved from a migration. The validation runs on a VM the builtin
        /// borrows, which saw only the builtins: `Undefined variable
        /// 'EmailRule'` on 3.2.0, though the migration itself could call it.
        #[test]
        fn a_validation_saved_from_a_migration_sees_the_services() {
            with_sqlite_app(&["services"], |app| {
                let result = (|| -> Result<(), String> {
                    let models = app.join("app/models");
                    let services = app.join("app/services");
                    fs::create_dir_all(&models).map_err(|e| e.to_string())?;
                    fs::create_dir_all(&services).map_err(|e| e.to_string())?;
                    fs::write(
                        services.join("email_rule.sl"),
                        "class EmailRule\n  static def valid?(email)\n    email.to_s.includes?(\"@\")\n  end\nend\n",
                    )
                    .map_err(|e| e.to_string())?;
                    fs::write(
                        models.join("member.sl"),
                        "class Member < Model\n  validates(\"email\", {\"custom\": \"_check_email\"})\n\n  def _check_email\n    return true if EmailRule.valid?(@email)\n\n    @_errors.push({\"field\": \"email\", \"message\": \"is not an address\"})\n    false\n  end\nend\n",
                    )
                    .map_err(|e| e.to_string())?;
                    write_migration(
                        app,
                        "20260813000005_seeds_a_member.sl",
                        r#"
def up(db)
  db.create_table("members")
  refused = Member.create({ "email": "nobody" })
  throw "the rule did not run" if refused._errors.blank?

  member = Member.create({ "email": "root@example.com" })
  throw "a valid member was refused: #{member._errors}" if member._errors.present?
end

def down(db)
  db.drop_table("members")
end
"#,
                    );
                    runner(app).migrate_up().map(|_| ())
                })();
                assert!(result.is_ok(), "{result:?}");
            });
        }

        /// `config/adapters.sl` binding an interface that lives in
        /// `app/features/`: `Undefined variable 'Billing' at 1:7` stopped every
        /// migration of an app the server loads (#1409).
        #[test]
        fn an_adapter_of_a_feature_does_not_stop_the_migrations() {
            with_sqlite_app(&["features"], |app| {
                let result = (|| -> Result<(), String> {
                    let feature = app.join("app/features/billing");
                    fs::create_dir_all(&feature).map_err(|e| e.to_string())?;
                    fs::create_dir_all(app.join("config")).map_err(|e| e.to_string())?;
                    fs::write(
                        feature.join("billing.sl"),
                        "module Billing\n  interface Gateway\n    def charge(cents: Int) -> Int\n  end\n\n  class Free implements Gateway\n    def charge(cents: Int) -> Int\n      0\n    end\n  end\nend\n",
                    )
                    .map_err(|e| e.to_string())?;
                    fs::write(
                        app.join("config/adapters.sl"),
                        "adapt(Billing::Gateway) { Billing::Free.new }\n",
                    )
                    .map_err(|e| e.to_string())?;
                    write_migration(
                        app,
                        "20260813000006_charges.sl",
                        r#"
def up(db)
  throw "another adapter" if adapter(Billing::Gateway).charge(5) != 0
end

def down(db)
end
"#,
                    );
                    runner(app).migrate_up().map(|_| ())
                })();
                assert!(result.is_ok(), "{result:?}");
            });
        }

        #[test]
        fn a_reserved_table_name_fails_the_migration() {
            with_sqlite_app(&["reserved"], |app| {
                write_migration(
                    app,
                    "20260813000003_drop_jobs.sl",
                    r#"
def up(db)
  db.create_table("_jobs", { "id": "pk" })
end

def down(db)
end
"#,
                );
                let err = match runner(app).migrate_up() {
                    Ok(ok) => panic!(
                        "reserved create_table should fail, applied {:?}",
                        ok.applied
                    ),
                    Err(e) => e,
                };
                assert!(err.contains("reserved") || err.contains("_jobs"), "{err}");
            });
        }

        #[test]
        fn a_duplicate_connection_declaration_fails_discovery() {
            with_sqlite_app(&["dup"], |app| {
                write_migration(
                    app,
                    "20260813000004_dup.sl",
                    "connection \"legacy\"\nconnection \"warehouse\"\ndef up(db)\nend\n",
                );
                let err = runner(app).get_migrations().unwrap_err();
                assert!(err.contains("only once"), "{err}");
            });
        }

        #[test]
        fn two_migrations_with_one_version_fail_discovery() {
            with_sqlite_app(&["twins"], |app| {
                write_migration(app, "20260813000005_create_users.sl", "def up(db)\nend\n");
                write_migration(app, "20260813000005_create_posts.sl", "def up(db)\nend\n");
                let err = runner(app).get_migrations().unwrap_err();
                assert!(err.contains("share the version 20260813000005"), "{err}");
                assert!(
                    err.contains("create_users") && err.contains("create_posts"),
                    "{err}"
                );
            });
        }

        #[test]
        fn duplicate_versions_use_the_resolved_connection() {
            with_sqlite_app(&["main", "other"], |app| {
                write_migration(app, "001_a.sl", "def up(db)\nend\n");
                write_migration(app, "001_b.sl", "connection \"other\"\n");
                assert!(runner(app).get_migrations().is_ok());
                assert!(runner(app)
                    .with_connection_filter(Some("other"))
                    .get_migrations()
                    .is_err());
                write_migration(app, "001_c.sl", "connection \"main\"\n");
                assert!(runner(app).get_migrations().is_err());
            });
        }

        #[test]
        fn rollback_requires_the_file_on_the_selected_connection() {
            with_sqlite_app(&["main", "other"], |app| {
                let body = "def up(db)\nend\ndef down(db)\nend\n";
                write_migration(app, "001_a.sl", body);
                write_migration(app, "002_b.sl", body);
                let r = runner(app).with_connection_filter(Some("main"));
                assert!(r.migrate_up().is_ok());
                write_migration(app, "002_b.sl", &format!("connection \"other\"\n{body}"));
                assert!(r.migrate_down().is_err_and(|e| e.contains("002")));
                assert!(r
                    .status()
                    .is_ok_and(|s| s.applied_count == 2
                        && s.entries.iter().any(|e| e.missing && e.applied)));
            });
        }

        #[test]
        fn versions_sort_numerically_in_both_directions() {
            with_sqlite_app(&["ordered"], |app| {
                for file in ["10_b.sl", "9_a.sl", "100_c.sl"] {
                    write_migration(app, file, "def up(db)\nend\ndef down(db)\nend\n");
                }
                let r = runner(app);
                assert!(r
                    .migrate_up()
                    .is_ok_and(|m| m.applied == ["9_a", "10_b", "100_c"]));
                assert!(r
                    .migrate_down_to("9")
                    .is_ok_and(|m| m.applied == ["100_c", "10_b"]));
            });
        }

        const EMPTY_MIGRATION: &str = "def up(db)\nend\ndef down(db)\nend\n";

        #[test]
        fn checksum_drift_blocks_pending_work_and_rollback() {
            with_sqlite_app(&["drift"], |app| {
                write_migration(app, "2_base.sl", EMPTY_MIGRATION);
                let r = runner(app);
                r.migrate_up().expect("apply original");
                let record = crate::db::sql::migration_history()
                    .expect("ledger")
                    .remove(0);
                assert_eq!(record.checksum, Some(migration_checksum(EMPTY_MIGRATION)));
                assert!(r.status().is_ok_and(|s| s.entries[0].verified));
                write_migration(app, "1_pending.sl", EMPTY_MIGRATION);
                write_migration(app, "2_base.sl", &format!("{EMPTY_MIGRATION}# comment\n"));
                for outcome in [
                    r.migrate_up(),
                    r.migrate_down(),
                    r.migrate_redo(),
                    r.migrate_down_steps(None),
                ] {
                    assert!(
                        outcome.is_err_and(
                            |e| e.contains("checksum mismatch") && e.contains("2_base.sl")
                        )
                    );
                }
                assert!(r.status().is_err_and(|e| e.contains("checksum mismatch")));
                assert!(r.get_applied_migrations().is_ok_and(|v| v == ["2"]));
                write_migration(app, "2_base.sl", EMPTY_MIGRATION);
                assert!(r.migrate_up().is_ok_and(|r| r.applied == ["1_pending"]));
            });
        }

        #[test]
        fn legacy_ledgers_stay_unverified_until_reapplied() {
            with_sqlite_app(&["legacy_history"], |app| {
                let r = runner(app);
                write_migration(app, "01_old.sl", EMPTY_MIGRATION);
                crate::db::sql::execute_raw("CREATE TABLE _migrations (version TEXT PRIMARY KEY, name TEXT NOT NULL); INSERT INTO _migrations VALUES ('01','old')").expect("old ledger");
                assert!(r.status().is_ok_and(|s| !s.entries[0].verified));
                assert!(
                    crate::db::sql::query_raw("SELECT checksum FROM _migrations", &[]).is_err()
                );
                write_migration(app, "2_new.sl", EMPTY_MIGRATION);
                assert!(r.migrate_up().is_ok_and(|r| r.applied == ["2_new"]));
                let history = crate::db::sql::migration_history().expect("upgraded ledger");
                assert_eq!(history[0].checksum, None);
                assert_eq!(
                    history[1].checksum,
                    Some(migration_checksum(EMPTY_MIGRATION))
                );
                r.migrate_down().expect("remove new");
                r.migrate_redo().expect("reapply legacy");
                assert!(r.status().is_ok_and(|s| s.entries[0].verified));
            });
        }

        #[test]
        fn stale_checksum_is_rechecked_under_lock() {
            with_sqlite_app(&["stale_sum"], |app| {
                write_migration(app, "1_original.sl", EMPTY_MIGRATION);
                let r = runner(app);
                r.migrate_up().expect("apply");
                let m = r.rollback_plan(None, None).expect("plan").remove(0);
                crate::db::sql::execute_raw("UPDATE _migrations SET checksum = 'changed'")
                    .expect("replace record");
                assert!(r
                    .revert(&m)
                    .is_err_and(|e| e.contains("changed concurrently")));
                assert!(r.get_applied_migrations().is_ok_and(|v| v == ["1"]));
            });
        }

        #[test]
        fn changes_after_discovery_are_rejected() {
            with_sqlite_app(&["stale_file"], |app| {
                let r = runner(app);
                write_migration(app, "1_changed.sl", EMPTY_MIGRATION);
                let m = r.get_migrations().expect("discover").remove(0);
                write_migration(
                    app,
                    "1_changed.sl",
                    "def up(db)\n  throw \"unexpected\"\nend\n",
                );
                assert!(r
                    .execute_migration(&m, "up")
                    .is_err_and(|e| e.contains("changed after discovery")));
            });
        }

        #[test]
        fn redo_runs_only_the_last_applied_file() {
            with_sqlite_app(&["redo"], |app| {
                write_migration(app, "1_base.sl", EMPTY_MIGRATION);
                let r = runner(app);
                assert!(r.migrate_redo().is_ok_and(|r| r.applied.is_empty()));
                assert!(r.migrate_up().is_ok());
                write_migration(app, "2_pending.sl", EMPTY_MIGRATION);
                assert!(r.migrate_redo().is_ok_and(|r| r.applied == ["1_base"]));
                assert!(r.get_applied_migrations().is_ok_and(|v| v == ["1"]));
            });
        }

        #[test]
        fn redo_validates_older_history_before_running_down() {
            with_sqlite_app(&["redo_check"], |app| {
                write_migration(app, "1_base.sl", EMPTY_MIGRATION);
                write_migration(app, "2_last.sl", EMPTY_MIGRATION);
                let r = runner(app);
                assert!(r.migrate_up().is_ok());
                assert!(fs::rename(
                    app.join("db/migrations/1_base.sl"),
                    app.join("db/migrations/1_new.sl")
                )
                .is_ok());
                assert!(r.migrate_redo().is_err_and(|e| e.contains("1_base.sl")));
                assert!(r.get_applied_migrations().is_ok_and(|v| v == ["1", "2"]));
            });
        }

        #[test]
        fn stale_plans_cannot_repeat_sqlite_migration_code() {
            with_sqlite_app(&["stale"], |app| {
                let r = runner(app);
                write_migration(app, "1_probe.sl", "def up(db)\n  throw \"unexpected up\"\nend\ndef down(db)\n  throw \"unexpected down\"\nend\n");
                let migrations = r.get_migrations().expect("discover");
                let m = &migrations[0];
                crate::db::sql::ensure_migrations_table().expect("history");
                crate::db::sql::record_migration(&m.version, &m.name).expect("record");
                assert!(crate::db::sql::run_migration(|| r.apply_migration(m))
                    .is_err_and(|e| e.contains("changed concurrently")));
                crate::db::sql::remove_migration(&m.version).expect("remove");
                assert!(r
                    .revert(m)
                    .is_err_and(|e| e.contains("changed concurrently")));
            });
        }

        #[test]
        fn failed_sqlite_migrations_restore_schema_and_history() {
            with_sqlite_app(&["atomic"], |app| {
                let r = runner(app);
                let source = r#"def up(db)
  db.execute("CREATE TABLE probe (id INTEGER)")
  throw "stop"
end
def down(db)
  db.execute("DROP TABLE probe")
end
"#;
                write_migration(app, "1_probe.sl", source);
                assert!(r.migrate_up().is_err_and(|e| e.contains("stop")));
                assert!(r.get_applied_migrations().is_ok_and(|v| v.is_empty()));
                write_migration(app, "1_probe.sl", &source.replace("throw \"stop\"", ""));
                assert!(r.migrate_up().is_ok());
                // Fail the re-insert without changing the already applied file.
                assert!(crate::db::sql::execute_raw("CREATE TRIGGER reject_insert BEFORE INSERT ON _migrations BEGIN SELECT RAISE(ABORT, 'stop'); END").is_ok());
                assert!(r.migrate_redo().is_err_and(|e| e.contains("stop")));
                assert!(r.get_applied_migrations().is_ok_and(|v| v == ["1"]));
                assert!(crate::db::sql::execute_raw("INSERT INTO probe VALUES (1)").is_ok());
                assert!(crate::db::sql::execute_raw("CREATE TRIGGER reject_delete BEFORE DELETE ON _migrations BEGIN SELECT RAISE(ABORT, 'keep'); END").is_ok());
                assert!(r.migrate_down().is_err_and(|e| e.contains("keep")));
                assert!(crate::db::sql::execute_raw("INSERT INTO probe VALUES (2)").is_ok());
                assert!(r.get_applied_migrations().is_ok_and(|v| v == ["1"]));
            });
        }

        #[test]
        fn history_table_name_follows_sqlite_case_rules() {
            with_sqlite_app(&["case_history"], |app| {
                write_migration(app, "1_base.sl", EMPTY_MIGRATION);
                let r = runner(app);
                assert!(r.migrate_up().is_ok());
                assert!(crate::db::sql::execute_raw("ALTER TABLE _migrations RENAME TO tmp_history; ALTER TABLE tmp_history RENAME TO _MIGRATIONS").is_ok());
                assert!(r.migrate_up().is_ok_and(|r| r.applied.is_empty()));
                assert!(r.migrate_down().is_ok_and(|r| r.applied == ["1_base"]));
            });
        }

        #[test]
        fn rollback_to_pending_version_leaves_applied_rows_alone() {
            with_sqlite_app(&["pending_boundary"], |app| {
                write_migration(app, "1_base.sl", EMPTY_MIGRATION);
                write_migration(app, "3_last.sl", EMPTY_MIGRATION);
                let r = runner(app);
                assert!(r.migrate_up().is_ok());
                write_migration(app, "2_pending.sl", EMPTY_MIGRATION);
                assert!(r.migrate_down_to("2").is_err_and(|e| e.contains("applied")));
                assert!(r.get_applied_migrations().is_ok_and(|v| v == ["1", "3"]));
            });
        }

        #[test]
        fn sqlite_aliases_share_history_but_execute_on_the_declared_connection() {
            with_sqlite_app(&["primary", "alias"], |app| {
                let mut reg = (*crate::db::registry()).clone();
                let url = reg.connections["primary"].url.clone();
                let Some(alias) = reg.connections.get_mut("alias") else {
                    panic!("no alias")
                };
                alias.url = url;
                crate::db::set_registry_for_tests(reg);
                write_migration(app, "1_base.sl", EMPTY_MIGRATION);
                write_migration(
                    app,
                    "2_extra.sl",
                    &format!("connection \"alias\"\n{EMPTY_MIGRATION}"),
                );
                let r = runner(app);
                assert!(r.migrate_up().is_ok());
                assert!(r
                    .status()
                    .is_ok_and(|s| s.applied_count == 2 && s.entries.len() == 2));
                assert!(r
                    .migrate_down_steps(None)
                    .is_ok_and(|r| r.applied == ["2_extra", "1_base"]));
                write_migration(
                    app,
                    "1_duplicate.sl",
                    &format!("connection \"alias\"\n{EMPTY_MIGRATION}"),
                );
                assert!(r.get_migrations().is_err());
            });
        }

        #[test]
        fn global_rollback_checks_connections_whose_last_file_is_gone() {
            with_sqlite_app(&["main", "extra"], |app| {
                write_migration(app, "1_old.sl", EMPTY_MIGRATION);
                write_migration(
                    app,
                    "2_new.sl",
                    &format!("connection \"extra\"\n{EMPTY_MIGRATION}"),
                );
                let r = runner(app);
                assert!(r.migrate_up().is_ok());
                assert!(fs::remove_file(app.join("db/migrations/2_new.sl")).is_ok());
                assert!(r.migrate_down().is_err_and(|e| e.contains("2_new.sl")));
                assert!(r
                    .status()
                    .is_ok_and(|s| s.applied_count == 2
                        && s.entries.iter().any(|e| e.missing && e.applied)));
                assert!(r
                    .with_connection_filter(Some("main"))
                    .migrate_down()
                    .is_ok_and(|r| r.applied == ["1_old"]));
            });
        }

        #[test]
        fn rollback_to_checks_every_file_before_reverting_anything() {
            with_sqlite_app(&["boundary"], |app| {
                for file in ["1_first.sl", "2_middle.sl", "3_last.sl"] {
                    write_migration(app, file, EMPTY_MIGRATION);
                }
                let r = runner(app);
                assert!(r.migrate_up().is_ok());
                assert!(fs::remove_file(app.join("db/migrations/2_middle.sl")).is_ok());
                assert!(r
                    .migrate_down_to("1")
                    .is_err_and(|e| e.contains("2_middle.sl")));
                assert!(r.get_applied_migrations().is_ok_and(|v| v.len() == 3));
            });
        }

        #[test]
        fn a_replacement_file_cannot_revert_another_migration() {
            with_sqlite_app(&["renamed"], |app| {
                write_migration(app, "1_original.sl", EMPTY_MIGRATION);
                let r = runner(app);
                assert!(r.migrate_up().is_ok());
                assert!(fs::rename(
                    app.join("db/migrations/1_original.sl"),
                    app.join("db/migrations/1_replacement.sl")
                )
                .is_ok());
                assert!(r.migrate_down().is_err_and(|e| e.contains("1_original.sl")));
                assert!(r.migrate_up().is_err());
                assert!(r.status().is_err());
                assert!(r.get_applied_migrations().is_ok_and(|v| v == ["1"]));
            });
        }

        #[test]
        fn tenant_rollback_does_not_consult_the_main_history() {
            with_sqlite_app(&["main", "site"], |app| {
                let mut reg = (*crate::db::registry()).clone();
                let Some(site) = reg.connections.get_mut("site") else {
                    panic!("no site")
                };
                site.url = Some(format!("sqlite://{}/site_{{tenant}}.db", app.display()));
                crate::db::set_registry_for_tests(reg);
                write_migration(app, "9_main.sl", EMPTY_MIGRATION);
                write_migration(
                    app,
                    "1_site.sl",
                    &format!("connection \"site\"\n{EMPTY_MIGRATION}"),
                );
                let r = runner(app);
                assert!(r.migrate_up().is_ok_and(|r| r.applied == ["9_main"]));
                let Ok(t) = crate::db::tenancy::Tenant::new("alpha") else {
                    panic!("bad tenant")
                };
                crate::db::tenancy::scoped(Some(t), || {
                    assert!(r.migrate_up().is_ok_and(|r| r.applied == ["1_site"]));
                    assert!(r.migrate_down().is_ok_and(|r| r.applied == ["1_site"]));
                });
                assert!(r.status().is_ok_and(|s| s.applied_count == 1));
            });
        }

        #[test]
        fn solidb_database_is_resolved_after_selecting_the_migration_connection() {
            with_sqlite_app(&["main", "site"], |app| {
                let mut reg = (*crate::db::registry()).clone();
                let Some(site) = reg.connections.get_mut("site") else {
                    panic!("no site")
                };
                site.adapter = crate::db::Adapter::Solidb;
                site.url = None;
                site.solidb_database = Some("site_{tenant}".into());
                crate::db::set_registry_for_tests(reg);
                let r = runner(app);
                for key in ["alpha", "beta"] {
                    let Ok(t) = crate::db::tenancy::Tenant::new(key) else {
                        panic!("bad tenant")
                    };
                    let db = crate::db::tenancy::scoped(Some(t), || {
                        r.run_on(Some("site"), || r.solidb_config())
                    });
                    assert!(db.is_ok_and(|c| c.database == format!("site_{key}")));
                }
                assert!(r.run_on(Some("site"), || r.solidb_config()).is_err());
            });
        }

        /// The migration every scaffold writes — SoliDB's shape — on a SQL
        /// database: the index is on the document's field, not on a column of
        /// that name (which SQLite read as a string constant, so a UNIQUE index
        /// refused the table's second row), and `down` can list what to drop.
        #[test]
        fn a_shared_migration_indexes_document_fields_and_rolls_back() {
            with_sqlite_app(&["shared"], |app| {
                write_migration(
                    app,
                    "20260813000006_create_members.sl",
                    r#"
def up(db)
  db.create_collection("members")
  db.create_index("members", "idx_members_email", ["email"], { "unique": true })
  db.create_index("members", "idx_members_team_role", ["team", "role"], {})
end

def down(db)
  db.list_indexes("members").each do |idx|
    db.drop_index("members", idx["name"])
  end
  db.drop_collection("members")
end
"#,
                );
                runner(app).migrate_up().expect("up");

                let mut names = crate::db::sql::list_index_names("members").expect("indexes");
                names.retain(|name| !name.starts_with("sqlite_autoindex_"));
                names.sort();
                assert_eq!(names, ["idx_members_email", "idx_members_team_role"]);

                let insert = |key: &str, email: &str| {
                    crate::db::sql::execute_raw(&format!(
                    "INSERT INTO members (_key, doc) VALUES ('{key}', '{{\"email\":\"{email}\"}}')"
                ))
                };
                insert("a", "ada@example.com").expect("first row");
                insert("b", "grace@example.com").expect("a second row with another email");
                let duplicate = insert("c", "ada@example.com").unwrap_err();
                assert!(duplicate.to_lowercase().contains("unique"), "{duplicate}");

                runner(app).migrate_down().expect("down");
                crate::db::introspect::clear_schema_cache();
                assert!(crate::db::introspect::get_schema("members").is_err());
            });
        }

        #[test]
        fn connection_filter_skips_a_file_that_declared_another_database() {
            with_sqlite_app(&["primary", "warehouse"], |app| {
                write_migration(
                    app,
                    "20260813000005_warehouse_events.sl",
                    r#"
connection "warehouse"

def up(db)
  db.create_table("wh_events", { "id": "pk", "name": "string" })
end

def down(db)
  db.drop_table("wh_events")
end
"#,
                );
                write_migration(
                    app,
                    "20260813000006_default_posts.sl",
                    r#"
def up(db)
  db.create_table("def_posts", { "id": "pk", "title": "string" })
end

def down(db)
  db.drop_table("def_posts")
end
"#,
                );

                let result = runner(app)
                    .with_connection_filter(Some("primary"))
                    .migrate_up()
                    .expect("filtered up");
                assert!(
                    result.message.contains("skipped") || result.applied.len() == 1,
                    "{}",
                    result.message
                );
                assert_eq!(result.applied, vec!["20260813000006_default_posts"]);

                crate::db::introspect::get_schema("def_posts").expect("default table");
                crate::db::with_connection("warehouse", || {
                    crate::db::introspect::clear_schema_cache();
                    assert!(
                        crate::db::introspect::get_schema("wh_events").is_err(),
                        "warehouse migration must not have run"
                    );
                });
            });
        }

        #[test]
        fn a_migration_then_the_soli_column_model_spec() {
            with_sqlite_app(&["spec"], |app| {
                write_migration(
                    app,
                    "20260813000007_sql_invoices.sl",
                    r#"
def up(db)
  db.create_table("sql_invoices", {
    "id": "pk",
    "code": { "type": "string", "limit": 32, "null": false },
    "qty": "integer",
    "paid": { "type": "boolean", "default": false },
    "timestamps": true
  })
  db.create_table("sql_people", {
    "id": "pk",
    "name": { "type": "string", "limit": 64, "null": false },
    "ssn": "string",
    "type": "string",
    "timestamps": true
  })
end

def down(db)
  db.drop_table("sql_people")
  db.drop_table("sql_invoices")
end
"#,
                );
                runner(app).migrate_up().expect("up");
                std::env::set_var("SOLI_ENCRYPTION_KEY", "unit-test-key-please-rotate");

                let spec = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/builtins/sql_column_model_spec.sl");
                let source = fs::read_to_string(&spec).expect("read spec");
                let (assertions, result) = crate::run_with_path_and_coverage(
                    &source,
                    Some(&spec),
                    false,
                    None,
                    Some(&spec),
                    &[],
                );
                result.unwrap_or_else(|e| panic!("sql_column_model_spec.sl failed: {e}"));
                assert!(
                    assertions >= 8,
                    "the spec must have run its assertions, got {assertions}"
                );
            });
        }
    }
}
