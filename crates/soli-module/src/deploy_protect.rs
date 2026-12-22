//! What `soli deploy` in `mode = "local"` must not touch on a server.
//!
//! rsync runs with `--delete`, so that a file removed from the code is removed
//! from the server. The application writes in the same folder: uploads, disk
//! sessions, SQLite databases. The usual places are in
//! [`super::deploy::DEFAULT_EXCLUDES`]; an application may name others in its
//! environment files or in `config/database.toml`. Those are read here, on the
//! server too: production's `.env` is not on the developer's machine.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

const DATABASE_CONFIG: &str = "config/database.toml";

/// The variables naming a folder the running application writes to.
const STORAGE_VARIABLES: &[&str] = &[
    "SOLI_ATTACHMENTS_PATH",
    "SOLI_TUS_DIR",
    "SOLI_SESSION_PATH",
    "SOLI_MOBILE_PATH",
];

/// Written before each file by [`READ_CONFIG`]: no configuration holds one.
const RECORD: char = '\u{1e}';

/// Prints the folder's real path, then each configuration file as
/// `RECORD name RECORD content`. `$1` is the application's folder. A file that
/// exists and cannot be read is a failure: what it protects is unknown.
pub(crate) const READ_CONFIG: &str = r#"cd "$1" && pwd -P || exit 1
for f in .env .env.* config/database.toml; do
  if [ -f "$f" ]; then
    printf '\036%s\036' "$f" && cat "$f" || exit 1
  fi
done"#;

/// The configuration of one copy of the application.
#[derive(Debug, Default)]
pub(crate) struct AppConfig {
    /// The folder it runs from, under each name it is known by.
    pub roots: Vec<PathBuf>,
    /// `.env`, `.env.production`, …: name and content.
    env_files: Vec<(String, String)>,
    database_toml: Option<String>,
}

impl AppConfig {
    /// The copy being deployed.
    pub(crate) fn read_local(folder: &Path) -> Result<Self, String> {
        let root = folder
            .canonicalize()
            .map_err(|e| format!("cannot read {}: {}", folder.display(), e))?;
        let read = |path: &Path| {
            std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read {}: {}", path.display(), e))
        };
        let mut config = AppConfig::default();
        let entries = std::fs::read_dir(&root)
            .map_err(|e| format!("cannot read {}: {}", root.display(), e))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("cannot read {}: {}", root.display(), e))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if (name == ".env" || name.starts_with(".env.")) && entry.path().is_file() {
                config.env_files.push((name, read(&entry.path())?));
            }
        }
        let database = root.join(DATABASE_CONFIG);
        if database.is_file() {
            config.database_toml = Some(read(&database)?);
        }
        config.roots.push(root);
        Ok(config)
    }

    /// The copy on a server, from what [`READ_CONFIG`] printed there.
    pub(crate) fn parse_remote(folder: &str, printed: &str) -> Self {
        let mut records = printed.split(RECORD);
        let mut config = AppConfig {
            roots: vec![PathBuf::from(folder)],
            ..AppConfig::default()
        };
        // The last line: a login shell may greet before the command runs.
        if let Some(real) = records.next().and_then(|text| text.lines().next_back()) {
            config.roots.push(PathBuf::from(real));
        }
        while let (Some(name), Some(content)) = (records.next(), records.next()) {
            if name == DATABASE_CONFIG {
                config.database_toml = Some(content.to_string());
            } else {
                config
                    .env_files
                    .push((name.to_string(), content.to_string()));
            }
        }
        config
    }
}

/// The rsync patterns, anchored at the application's folder, of everything
/// the copies of the application say they write in it. An error when a copy
/// names a place that cannot be worked out: deleting around it would be a guess.
pub(crate) fn protected_patterns(copies: &[&AppConfig]) -> Result<Vec<String>, String> {
    let roots: Vec<&Path> = copies
        .iter()
        .flat_map(|copy| copy.roots.iter().map(PathBuf::as_path))
        .collect();
    let environments = environments(copies);
    let mut patterns = Vec::new();
    let mut add = |path: &str, setting: &str, database: bool| -> Result<(), String> {
        let Some(relative) = inside(path, &roots) else {
            return Ok(());
        };
        if relative.as_os_str().is_empty() {
            return Err(format!(
                "{setting} names the application's folder itself ({path}): a deploy cannot tell \
                 its data from the code. Give the data a folder of its own."
            ));
        }
        let pattern = anchored_pattern(&relative);
        // `-wal`, `-shm`, `-journal`: a database is not whole without them.
        if database {
            patterns.push(format!("{}-*", escape_for_suffix(&pattern)));
        }
        patterns.push(pattern);
        Ok(())
    };

    for env in &environments {
        for name in STORAGE_VARIABLES {
            if let Some(path) = env.get(*name).filter(|path| !path.is_empty()) {
                add(path, name, false)?;
            }
        }
        if let Some(url) = env.get("DATABASE_URL") {
            let adapter = env.get("SOLI_DB_ADAPTER").map_or("", String::as_str);
            if let Some(path) = sqlite_path(adapter, url) {
                add(path, "DATABASE_URL", true)?;
            }
        }
    }
    for raw in copies.iter().filter_map(|copy| copy.database_toml.as_ref()) {
        for (connection, paths) in sqlite_connections(raw, &environments)? {
            let setting = format!("the connection '{connection}' of {DATABASE_CONFIG}");
            for path in paths {
                add(&path, &setting, true)?;
            }
        }
    }
    patterns.sort();
    patterns.dedup();
    Ok(patterns)
}

/// What the application may see as its environment: each copy's `.env` alone,
/// then with each `.env.<name>` over it, as `soli serve` loads them.
fn environments(copies: &[&AppConfig]) -> Vec<HashMap<String, String>> {
    let mut all = Vec::new();
    for copy in copies {
        let base: HashMap<String, String> = copy
            .env_files
            .iter()
            .filter(|(name, _)| name == ".env")
            .flat_map(|(_, content)| variables(content))
            .collect();
        for (_, content) in copy.env_files.iter().filter(|(name, _)| name != ".env") {
            let mut env = base.clone();
            env.extend(variables(content));
            all.push(env);
        }
        all.push(base);
    }
    all
}

/// The `KEY=value` lines of an environment file, read as `soli serve` reads
/// them.
fn variables(content: &str) -> Vec<(String, String)> {
    content
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| {
            let value = value.trim().trim_matches('"').trim_matches('\'');
            (key.trim().to_string(), value.to_string())
        })
        .collect()
}

/// The SQLite files of a `config/database.toml`, per connection, under every
/// environment that gives its `${VARIABLES}` a value.
fn sqlite_connections(
    raw: &str,
    environments: &[HashMap<String, String>],
) -> Result<Vec<(String, Vec<String>)>, String> {
    // name -> (paths, whether some environment settled what the connection is)
    let mut found: Vec<(String, Vec<String>, bool)> = Vec::new();
    let mut unset = String::new();
    let mut parse_error = None;
    let mut parsed_once = false;
    for env in environments {
        let (text, missing) = expand(raw, env);
        let value: toml::Value = match text.parse() {
            Ok(value) => value,
            Err(e) => {
                parse_error = Some(e.to_string());
                continue;
            }
        };
        parsed_once = true;
        if let Some(name) = missing.into_iter().next() {
            unset = name;
        }
        let Some(connections) = value.get("connections").and_then(|c| c.as_table()) else {
            continue;
        };
        for (name, connection) in connections {
            let text = |key: &str| connection.get(key).and_then(|v| v.as_str()).unwrap_or("");
            let (adapter, url) = (text("adapter"), text("url"));
            let index = match found.iter().position(|(known, ..)| known == name) {
                Some(index) => index,
                None => {
                    found.push((name.clone(), Vec::new(), false));
                    found.len() - 1
                }
            };
            let (_, paths, settled) = &mut found[index];
            let sqlite = sqlite_path(adapter, url);
            if adapter.contains(UNSET) || (url.contains(UNSET) && sqlite.is_some()) {
                continue;
            }
            *settled = true;
            if let Some(path) = sqlite {
                paths.push(path.to_string());
            }
        }
    }
    if let Some(error) = parse_error.filter(|_| !parsed_once) {
        return Err(format!("{DATABASE_CONFIG} cannot be read: {error}"));
    }
    if let Some((name, ..)) = found.iter().find(|(_, _, settled)| !settled) {
        return Err(format!(
            "the connection '{name}' of {DATABASE_CONFIG} may be a SQLite file, and {unset} is in \
             no .env file here or on the server: a deploy could delete it. Set {unset} when \
             running `soli deploy`."
        ));
    }
    Ok(found
        .into_iter()
        .map(|(name, paths, _)| (name, paths))
        .collect())
}

/// Stands for a variable with no value in an expanded configuration.
const UNSET: &str = "__soli_unset__";

/// `${VAR}` and `${VAR:-default}`, as `config/database.toml` is read, from
/// `env`, then from the environment of this command. Also returns the
/// variables that have no value.
fn expand(text: &str, env: &HashMap<String, String>) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut missing = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("${") {
        let Some(len) = rest[at + 2..].find('}') else {
            break;
        };
        let body = &rest[at + 2..at + 2 + len];
        let (name, default) = match body.split_once(":-") {
            Some((name, default)) => (name, Some(default.to_string())),
            None => (body, None),
        };
        let value = env
            .get(name)
            .cloned()
            .or_else(|| soli_platform::env::var(name).ok())
            .or(default)
            .unwrap_or_else(|| {
                missing.push(name.to_string());
                UNSET.to_string()
            });
        out.push_str(&rest[..at]);
        out.push_str(&value);
        rest = &rest[at + 2 + len + 1..];
    }
    out.push_str(rest);
    (out, missing)
}

/// The file of a SQLite connection (`sqlite://db/app.db`, `sqlite:app.db`, or
/// a bare path when the adapter says SQLite); `None` for any other database.
fn sqlite_path<'a>(adapter: &str, url: &'a str) -> Option<&'a str> {
    let url = url.trim();
    let scheme = ["sqlite3://", "sqlite://", "sqlite3:", "sqlite:"]
        .iter()
        .find_map(|scheme| url.strip_prefix(scheme));
    let adapter = adapter.trim().to_ascii_lowercase();
    let path = match scheme {
        Some(path) => path,
        None if adapter == "sqlite" || adapter == "sqlite3" => url,
        None => return None,
    };
    let path = path.split('?').next().unwrap_or("").trim();
    let memory =
        matches!(path, "" | ":memory:" | "/:memory:") || path.eq_ignore_ascii_case("memory");
    (!memory).then_some(path)
}

/// `path`, read from the application's folder, as a path inside it. `None`
/// when it is elsewhere, where a deploy never goes.
fn inside(path: &str, roots: &[&Path]) -> Option<PathBuf> {
    roots.iter().find_map(|root| {
        let root = lexical(root);
        lexical(&root.join(path))
            .strip_prefix(&root)
            .ok()
            .map(Path::to_path_buf)
    })
}

/// `path` without `.` and `..`, the file system not consulted: it may be the
/// server's.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::Normal(_))) =>
            {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// `path` as a pattern rsync matches from the application's folder only. No
/// slash at the end: a folder mounted through a symbolic link is protected
/// too. `{tenant}` in a database's path stands for every tenant.
fn anchored_pattern(path: &Path) -> String {
    let path = path.to_string_lossy();
    let mut pattern = String::from("/");
    let mut wildcard = false;
    let mut rest = &*path;
    while let Some(c) = rest.chars().next() {
        if c == '{' {
            if let Some(end) = rest.find('}') {
                pattern.push('*');
                wildcard = true;
                rest = &rest[end + 1..];
                continue;
            }
        }
        if matches!(c, '*' | '?' | '[' | '\\') {
            pattern.push('\\');
            wildcard |= c != '\\';
        }
        pattern.push(c);
        rest = &rest[c.len_utf8()..];
    }
    if wildcard {
        pattern
    } else {
        // Without a wildcard rsync compares the text as it is, `\` included.
        format!("/{path}")
    }
}

/// A pattern about to gain a `*`: from then on rsync reads `\` as an escape.
fn escape_for_suffix(pattern: &str) -> String {
    if pattern.contains(['*', '?', '[']) {
        pattern.to_string()
    } else {
        pattern.replace('\\', "\\\\")
    }
}

/// The folders above each pattern. One that is a symbolic link on the server
/// (`shared -> /mnt/shared`) would be deleted for not being in the code, and
/// the data with it as far as the application can see.
pub(crate) fn parents(patterns: &[String]) -> Vec<String> {
    let mut all: Vec<String> = patterns
        .iter()
        .flat_map(|pattern| {
            pattern
                .match_indices('/')
                .map(|(at, _)| pattern[..at].to_string())
                .filter(|parent| !parent.is_empty())
                .collect::<Vec<_>>()
        })
        .collect();
    all.sort();
    all.dedup();
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(root: &str, files: &[(&str, &str)]) -> AppConfig {
        let mut printed = format!("Welcome\n{root}\n");
        for (name, content) in files {
            printed.push_str(&format!("{RECORD}{name}{RECORD}{content}"));
        }
        AppConfig::parse_remote(root, &printed)
    }

    #[test]
    fn storage_folders_and_sqlite_files_are_found_in_every_environment() {
        let app = copy(
            "/srv/app",
            &[
                (".env", "SOLI_ATTACHMENTS_PATH=\"./media\"\n# SOLI_TUS_DIR=no\n"),
                (
                    ".env.production",
                    "DATABASE_URL=sqlite:///srv/app/data/prod.data?mode=rw\nSOLI_TUS_DIR=/var/tus\n",
                ),
            ],
        );
        assert_eq!(
            protected_patterns(&[&app]),
            Ok(vec![
                "/data/prod.data".to_string(),
                "/data/prod.data-*".to_string(),
                "/media".to_string(),
            ])
        );
    }

    #[test]
    fn named_connections_expand_their_variables() {
        let toml = "[connections.primary]\nadapter = \"postgres\"\nurl = \"${PG}\"\n\
                    [connections.sites]\nadapter = \"sqlite\"\n\
                    url = \"sqlite://${DATA:-files}/{tenant}.data\"\n\
                    [connections.cache]\nadapter = \"sqlite\"\nurl = \":memory:\"\n";
        let app = copy(
            "/srv/app",
            &[(".env", "DATA=tenants\n"), ("config/database.toml", toml)],
        );
        assert_eq!(
            protected_patterns(&[&app]),
            Ok(vec![
                "/tenants/*.data".to_string(),
                "/tenants/*.data-*".to_string()
            ])
        );
        let app = copy("/srv/app", &[("config/database.toml", toml)]);
        assert_eq!(
            protected_patterns(&[&app]),
            Ok(vec![
                "/files/*.data".to_string(),
                "/files/*.data-*".to_string()
            ])
        );
    }

    #[test]
    fn a_place_that_cannot_be_known_stops_the_deploy() {
        let toml = "[connections.primary]\nadapter = \"sqlite\"\nurl = \"${SOLI_TEST_NOWHERE}\"\n";
        let server = copy("/srv/app", &[("config/database.toml", toml)]);
        let error = protected_patterns(&[&server]).err().unwrap_or_default();
        assert!(error.contains("SOLI_TEST_NOWHERE"), "{error}");
        // The other copy's environment settles it.
        let local = copy("/home/dev/app", &[(".env", "SOLI_TEST_NOWHERE=x/y.data")]);
        assert_eq!(
            protected_patterns(&[&local, &server]),
            Ok(vec!["/x/y.data".to_string(), "/x/y.data-*".to_string()])
        );
        let root = copy("/srv/app", &[(".env", "SOLI_ATTACHMENTS_PATH=.")]);
        let error = protected_patterns(&[&root]).err().unwrap_or_default();
        assert!(error.contains("SOLI_ATTACHMENTS_PATH"), "{error}");
    }

    #[test]
    fn paths_are_resolved_without_the_file_system() {
        let roots = [Path::new("/srv/app"), Path::new("/mnt/app")];
        for (path, expected) in [
            ("./a/../b", Some("b")),
            ("../app/c", Some("c")),
            ("/mnt/app/d/", Some("d")),
            ("../other", None),
            ("/srv/application/x", None),
        ] {
            assert_eq!(inside(path, &roots), expected.map(PathBuf::from), "{path}");
        }
        assert_eq!(anchored_pattern(Path::new("a[1]/b")), "/a\\[1]/b");
        assert_eq!(anchored_pattern(Path::new("a\\b")), "/a\\b");
        assert_eq!(
            parents(&["/a/b/c".to_string(), "/a/d".to_string(), "/e".to_string()]),
            ["/a", "/a/b"]
        );
    }
}
