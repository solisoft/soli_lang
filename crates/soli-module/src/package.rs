//! Package file (soli.toml) parsing.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_VERSION: &str = env!("CARGO_PKG_VERSION", "0.2.0");

/// A Solilang package configuration.
#[derive(Debug, Clone, Default)]
pub struct Package {
    /// Package name
    pub name: String,
    /// Package version
    pub version: String,
    /// Package description
    pub description: Option<String>,
    /// Main entry point (default: app.sl)
    pub main: String,
    /// The Soli interpreter version this project needs, in one of two forms.
    ///
    /// * `"1.16.0"` — a **minimum**. An older soli refuses to start.
    /// * `"=1.16.0"` — an **exact pin**. `soli` in this project switches to
    ///   that version, fetching it if necessary (see [`Package::exact_pin`]).
    ///
    /// One field rather than two so a floor and a pin can never contradict each
    /// other, and because the manifest parser rejects unknown `[package]` keys
    /// outright — a *new* key would make `soli add` fail on every older soli,
    /// where an unrecognised `=` prefix merely degrades to "floor satisfied".
    pub soli_version: Option<String>,
    /// Dependencies: name -> path or version
    pub dependencies: HashMap<String, Dependency>,
    /// Directory containing soli.toml (set by Package::load)
    pub package_dir: Option<PathBuf>,
}

/// A package dependency.
#[derive(Debug, Clone, PartialEq)]
pub enum Dependency {
    /// Local path dependency
    Path(String),
    /// Version from registry (future)
    Version(String),
    /// Git repository dependency
    Git {
        url: String,
        tag: Option<String>,
        branch: Option<String>,
        rev: Option<String>,
    },
}

/// Errors that can occur during package parsing.
#[derive(Debug)]
pub enum PackageError {
    IoError(std::io::Error),
    ParseError(String),
    InvalidField(String),
}

impl std::fmt::Display for PackageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PackageError::IoError(e) => write!(f, "IO error: {}", e),
            PackageError::ParseError(msg) => write!(f, "Parse error: {}", msg),
            PackageError::InvalidField(field) => write!(f, "Invalid field: {}", field),
        }
    }
}

impl std::error::Error for PackageError {}

impl From<std::io::Error> for PackageError {
    fn from(e: std::io::Error) -> Self {
        PackageError::IoError(e)
    }
}

impl Package {
    /// Create a new package with default values.
    pub fn new(name: &str) -> Self {
        Package {
            name: name.to_string(),
            version: DEFAULT_VERSION.to_string(),
            description: None,
            main: "app.sl".to_string(),
            soli_version: None,
            dependencies: HashMap::new(),
            package_dir: None,
        }
    }

    /// Load a package from a soli.toml file.
    pub fn load(path: &Path) -> Result<Self, PackageError> {
        let content = fs::read_to_string(path)?;
        let mut pkg = Self::parse(&content)?;
        pkg.package_dir = path.parent().map(|p| p.to_path_buf());
        Ok(pkg)
    }

    /// Parse a soli.toml content string.
    ///
    /// Simple TOML subset parser supporting:
    /// - [package] section with name, version, description, main
    /// - [dependencies] section with name = "path" or name = { path = "..." }
    ///
    /// The other sections (`[test]`, `[contexts]`, `[eui]`, `[scripts]`…) are
    /// read by the tools they configure, and skipped here.
    pub fn parse(content: &str) -> Result<Self, PackageError> {
        let mut package = Package::default();
        let mut current_section: Option<&str> = None;

        for line in content.lines() {
            let line = strip_comment(line).trim();

            // Skip empty lines and comments
            if line.is_empty() {
                continue;
            }

            // Section header
            if line.starts_with('[') && line.ends_with(']') {
                let section = &line[1..line.len() - 1];
                current_section = Some(match section {
                    "package" => "package",
                    "dependencies" => "dependencies",
                    _ => "",
                });
                continue;
            }

            // Key = value
            if let Some((key, value)) = line.split_once('=') {
                let key = key.trim();
                let value = value.trim();

                match current_section {
                    Some("package") => {
                        let value = parse_string_value(value)?;
                        match key {
                            "name" => package.name = value,
                            "version" => package.version = value,
                            "description" => package.description = Some(value),
                            "main" => package.main = value,
                            "soli_version" => package.soli_version = Some(value),
                            _ => {
                                return Err(PackageError::InvalidField(format!("package.{}", key)))
                            }
                        }
                    }
                    Some("dependencies") => {
                        let dep = parse_dependency(value)?;
                        package.dependencies.insert(key.to_string(), dep);
                    }
                    None => {
                        return Err(PackageError::ParseError(
                            "Key-value outside of section".to_string(),
                        ))
                    }
                    _ => {}
                }
            }
        }

        // Validate required fields
        if package.name.is_empty() {
            return Err(PackageError::ParseError(
                "Missing required field: package.name".to_string(),
            ));
        }

        Ok(package)
    }

    /// Find the soli.toml in the given directory or parent directories.
    pub fn find(start_dir: &Path) -> Option<std::path::PathBuf> {
        let mut current = start_dir.to_path_buf();

        loop {
            let package_file = current.join("soli.toml");
            if package_file.exists() {
                return Some(package_file);
            }

            if !current.pop() {
                return None;
            }
        }
    }
}

// JSON string escapes are valid in single-line TOML basic strings.
// TOML also requires escaping DEL.
fn quoted(value: &str) -> String {
    serde_json::Value::String(value.to_owned())
        .to_string()
        .replace('\u{7f}', "\\u007f")
}

/// `name = …` for `[dependencies]`.
fn dependency_line(name: &str, dep: &Dependency) -> String {
    match dep {
        Dependency::Path(p) => format!("{name} = {{ path = {} }}\n", quoted(p)),
        Dependency::Version(v) => format!("{name} = {}\n", quoted(v)),
        Dependency::Git {
            url,
            tag,
            branch,
            rev,
        } => {
            let mut parts = vec![format!("git = {}", quoted(url))];
            for (key, value) in [("tag", tag), ("branch", branch), ("rev", rev)] {
                if let Some(value) = value {
                    parts.push(format!("{key} = {}", quoted(value)));
                }
            }
            format!("{name} = {{ {} }}\n", parts.join(", "))
        }
    }
}

/// A line without its comment: everything from the first `#` that is not
/// inside a quoted string. `soli_version = "=2.35.1"  # pinned for the audit`
/// used to keep the comment in the value, which then was no version at all:
/// the pin was silently ignored.
fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (at, c) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quote == Some('"') && c == '\\' {
            escaped = true;
            continue;
        }
        match (quote, c) {
            (None, '#') => return &line[..at],
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), _) if c == open => quote = None,
            _ => {}
        }
    }
    line
}

/// Parse a TOML string value (with or without quotes).
fn parse_string_value(value: &str) -> Result<String, PackageError> {
    let value = value.trim();

    if value.starts_with(['"', '\'']) {
        #[derive(serde::Deserialize)]
        struct Quoted {
            text: String,
        }
        toml::from_str::<Quoted>(&format!("text = {value}"))
            .map(|field| field.text)
            .map_err(|error| PackageError::ParseError(error.to_string()))
    } else {
        // Preserve legacy unquoted package fields.
        Ok(value.to_string())
    }
}

/// Parse a dependency value.
fn parse_dependency(value: &str) -> Result<Dependency, PackageError> {
    let value = value.trim();

    // Simple string: "path/to/dep"
    if value.starts_with(['"', '\'']) {
        let path = parse_string_value(value)?;
        if path.starts_with('.') || path.starts_with('/') || path.contains('/') {
            return Ok(Dependency::Path(path));
        } else {
            return Ok(Dependency::Version(path));
        }
    }

    // Inline table: { path = "..." } or { git = "...", tag = "v1.0" }
    if value.starts_with('{') && value.ends_with('}') {
        let inner = value[1..value.len() - 1].trim();
        let pairs = parse_inline_table_pairs(inner)?;

        if pairs.contains_key("git") {
            return Ok(Dependency::Git {
                url: pairs.get("git").cloned().unwrap_or_default(),
                tag: pairs.get("tag").cloned(),
                branch: pairs.get("branch").cloned(),
                rev: pairs.get("rev").cloned(),
            });
        }

        if let Some(path) = pairs.get("path") {
            return Ok(Dependency::Path(path.clone()));
        }

        if let Some(version) = pairs.get("version") {
            return Ok(Dependency::Version(version.clone()));
        }

        return Err(PackageError::ParseError(format!(
            "Inline table must contain 'path', 'version', or 'git' key: {}",
            value
        )));
    }

    Err(PackageError::ParseError(format!(
        "Invalid dependency value: {}",
        value
    )))
}

/// Parse comma-separated key=value pairs from an inline table, respecting quoted values.
fn parse_inline_table_pairs(inner: &str) -> Result<HashMap<String, String>, PackageError> {
    // Delegate escaped strings to TOML. Keep accepting legacy bare values.
    if inner.contains('\\') {
        #[derive(serde::Deserialize)]
        struct Inline {
            dep: HashMap<String, String>,
        }
        return toml::from_str::<Inline>(&format!("dep = {{ {inner} }}"))
            .map(|table| table.dep)
            .map_err(|e| PackageError::ParseError(e.to_string()));
    }
    let mut pairs = HashMap::new();
    let mut remaining = inner;

    while !remaining.is_empty() {
        // Find key = value
        let eq_pos = remaining.find('=').ok_or_else(|| {
            PackageError::ParseError(format!("Expected key = value in inline table: {}", inner))
        })?;

        let key = remaining[..eq_pos].trim();
        remaining = remaining[eq_pos + 1..].trim_start();

        // Parse the value (quoted string)
        let (val, rest) = if let Some(stripped) = remaining.strip_prefix('"') {
            // Find closing quote
            let end = stripped.find('"').ok_or_else(|| {
                PackageError::ParseError(format!("Unterminated string in inline table: {}", inner))
            })?;
            let val = &stripped[..end];
            let rest = stripped[end + 1..].trim_start();
            // Skip comma if present
            let rest = rest.strip_prefix(',').unwrap_or(rest).trim_start();
            (val.to_string(), rest)
        } else if let Some(stripped) = remaining.strip_prefix('\'') {
            let end = stripped.find('\'').ok_or_else(|| {
                PackageError::ParseError(format!("Unterminated string in inline table: {}", inner))
            })?;
            let val = &stripped[..end];
            let rest = stripped[end + 1..].trim_start();
            let rest = rest.strip_prefix(',').unwrap_or(rest).trim_start();
            (val.to_string(), rest)
        } else {
            // Unquoted value - read until comma or end
            if let Some(comma) = remaining.find(',') {
                let val = remaining[..comma].trim();
                (val.to_string(), remaining[comma + 1..].trim_start())
            } else {
                (remaining.trim().to_string(), "")
            }
        };

        pairs.insert(key.to_string(), val);
        remaining = rest;
    }

    Ok(pairs)
}

impl Package {
    /// Serialize the package back to TOML format.
    pub fn to_toml(&self) -> String {
        self.header_toml() + &self.dependencies_toml()
    }

    /// `manifest` (the text of a `soli.toml`) with this package's
    /// dependencies. The rest of it stays as written: the other sections, the
    /// comments, the order.
    pub fn write_dependencies(&self, manifest: &str) -> String {
        let is_header = |line: &str| {
            let line = strip_comment(line).trim();
            line.starts_with('[') && line.ends_with(']')
        };
        let mut kept = String::new();
        let mut written: Vec<String> = Vec::new();
        let mut in_dependencies = false;
        for line in manifest.lines() {
            if is_header(line) {
                if in_dependencies {
                    self.push_missing_dependencies(&mut kept, &mut written);
                }
                in_dependencies = strip_comment(line).trim() == "[dependencies]";
            } else if in_dependencies {
                let code = strip_comment(line);
                if let Some((name, value)) = code.split_once('=') {
                    let name = name.trim();
                    let Some(wanted) = self.dependencies.get(name) else {
                        continue;
                    };
                    written.push(name.to_string());
                    if !parse_dependency(value).is_ok_and(|dep| dep == *wanted) {
                        kept.push_str(&dependency_line(name, wanted));
                        continue;
                    }
                }
            }
            kept.push_str(line);
            kept.push('\n');
        }
        if in_dependencies {
            self.push_missing_dependencies(&mut kept, &mut written);
        } else if self.dependencies.keys().any(|name| !written.contains(name)) {
            kept.push_str("\n[dependencies]\n");
            self.push_missing_dependencies(&mut kept, &mut written);
        }
        kept
    }

    /// Write the dependencies `written` does not name at the end of the
    /// `[dependencies]` section, before the blank lines that close it.
    fn push_missing_dependencies(&self, text: &mut String, written: &mut Vec<String>) {
        let mut names: Vec<&String> = self
            .dependencies
            .keys()
            .filter(|name| !written.contains(*name))
            .collect();
        if names.is_empty() {
            return;
        }
        names.sort();
        let end = text.trim_end().len();
        let blank = text.split_off(end);
        text.push('\n');
        for name in names {
            text.push_str(&dependency_line(name, &self.dependencies[name]));
            written.push(name.clone());
        }
        text.push_str(blank.strip_prefix('\n').unwrap_or(&blank));
    }

    fn header_toml(&self) -> String {
        let mut out = String::new();

        out.push_str("[package]\n");
        out.push_str(&format!("name = {}\n", quoted(&self.name)));
        out.push_str(&format!("version = {}\n", quoted(&self.version)));
        if let Some(ref v) = self.soli_version {
            out.push_str(&format!("soli_version = {}\n", quoted(v)));
        }
        if let Some(ref desc) = self.description {
            out.push_str(&format!("description = {}\n", quoted(desc)));
        }
        if self.main != "app.sl" {
            out.push_str(&format!("main = {}\n", quoted(&self.main)));
        }

        out
    }

    fn dependencies_toml(&self) -> String {
        if self.dependencies.is_empty() {
            return String::new();
        }
        let mut out = String::from("\n[dependencies]\n");
        // Sort dependencies for deterministic output
        let mut deps: Vec<_> = self.dependencies.iter().collect();
        deps.sort_by_key(|(k, _)| (*k).clone());
        for (name, dep) in deps {
            out.push_str(&dependency_line(name, dep));
        }
        out
    }

    /// The exact version this manifest pins, when `soli_version` uses the `=`
    /// form. `None` for the plain minimum form, and `None` for a pin whose
    /// version string is not safe to use as a path or URL component.
    ///
    /// Validating here rather than at the use site matters: a `soli.toml` is
    /// author-controlled content in any cloned repository, and the pin becomes
    /// both a cache path and a download URL.
    pub fn exact_pin(&self) -> Option<&str> {
        let raw = self.soli_version.as_deref()?;
        let pinned = raw.strip_prefix('=')?.trim();
        is_valid_version(pinned).then_some(pinned)
    }

    /// Check the running Soli version against this manifest's `soli_version`.
    ///
    /// For the minimum form, `Ok` when `running` is at least the required
    /// version. For the exact form, `Ok` only when `running` *is* that version.
    ///
    /// This is the backstop for when the version switch did not happen — the
    /// command bypassed it, `SOLI_NO_PIN` was set, or the switch is not
    /// implemented on this platform. In the ordinary case the process has
    /// already become the pinned version by the time this runs, and it passes.
    pub fn check_soli_version(&self, running: &str) -> Result<(), String> {
        let Some(req) = &self.soli_version else {
            return Ok(());
        };

        if let Some(pin) = self.exact_pin() {
            // String equality, deliberately not `compare_versions`: that
            // comparator ignores pre-release suffixes, so it calls
            // `2.1.0-rc1` and `2.1.0` equal. Fine for a floor, wrong for a
            // reproducibility pin — an rc must not satisfy `=2.1.0`.
            if running.trim_start_matches('v') == pin {
                return Ok(());
            }
            return Err(format!(
                "Error: this project pins soli {pin},\n\
                 but you are running soli {running}.\n\
                 Run soli from the project directory to switch automatically \
                 (and check SOLI_NO_PIN is unset), or edit soli_version."
            ));
        }

        // A malformed pin (`"=../../evil"`) reaches here as a minimum, where
        // `compare_versions` reads its leading non-digits as 0 and the check
        // passes. That is the intended degradation: an unusable pin is ignored
        // rather than blocking the project.
        let floor = floor_of(req);
        if compare_versions(running, floor) == std::cmp::Ordering::Less {
            return Err(format!(
                "Error: this project requires soli >= {floor},\n\
                 but you are running soli {running}.\n\
                 Upgrade with: soli update"
            ));
        }

        // The language itself changes with a major version (from 3.0 on): the
        // same file runs, with other results. An app says it was migrated.
        if let (Some(written), Some(major)) = (major_of(req), major_of(running)) {
            if major >= 3 && written < major {
                let stay = match written {
                    2 => format!(
                        "\nTo stay on soli 2 until then, pin its version: soli_version = \"={LAST_2}\""
                    ),
                    _ => String::new(),
                };
                return Err(format!(
                    "Error: this project is written for soli {written} (soli_version = \"{req}\"),\n\
                     but you are running soli {running}, where the language changed.\n\
                     Read https://soli.solisoft.net/docs/getting-started/upgrading, migrate the project,\n\
                     then set soli_version = \"{major}.0.0\" in soli.toml.{stay}"
                ));
            }
        }
        Ok(())
    }
}

/// The last release before 3.0, which a project not migrated yet can pin.
const LAST_2: &str = "2.46.0";

/// The version of a minimum, without the operator some write: `2.34.0` for
/// `>=2.34.0`. A malformed pin (`=../../evil`) keeps its `=`.
fn floor_of(req: &str) -> &str {
    let req = req.trim();
    ["^", "~", ">="]
        .iter()
        .find_map(|operator| req.strip_prefix(operator))
        .unwrap_or(req)
        .trim_start()
        .trim_start_matches('v')
}

/// `2` for `2.26.0` or `>=2.26.0`. `None` for a text that is not a version.
fn major_of(version: &str) -> Option<u64> {
    let version = floor_of(version);
    let end = version
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(version.len());
    version[..end].parse().ok()
}

/// Is this version string safe to interpolate into a filesystem path and a URL?
///
/// This is a security control, not a nicety. A `soli.toml` is author-controlled
/// content in any repository you clone, and the pinned version becomes both a
/// cache directory name and a release URL component. Without this,
/// `soli_version = "=../../../../tmp/evil"` escapes the cache root and the
/// release prefix.
///
/// Requires: starts with a digit (which alone rejects `..`), ASCII
/// alphanumerics plus `.` and `-` only, and a bounded length.
pub fn is_valid_version(v: &str) -> bool {
    const MAX_LEN: usize = 32;

    if v.is_empty() || v.len() > MAX_LEN {
        return false;
    }
    if !v.starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    v.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// Whether a package name, or the version a dependency asks for, may name a
/// directory of the package cache and a segment of the registry's URLs.
///
/// Both come from a dependency's own `soli.toml` too: without this a package
/// named `../../elsewhere` is extracted outside `~/.soli/packages`.
pub fn is_safe_package_segment(segment: &str) -> bool {
    const MAX_LEN: usize = 128;

    !segment.is_empty()
        && segment.len() <= MAX_LEN
        && !segment.starts_with(['.', '-'])
        && segment
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
}

/// Compare two dotted version strings (e.g. "1.9.0", "1.10.0-rc1") numerically,
/// component by component. Each component's leading digits are parsed as a
/// number, so `1.10.0` correctly sorts *after* `1.9.0` (a plain string compare
/// would get this backwards). Pre-release / build suffixes are ignored for
/// ordering — good enough for "is the running version at least the required
/// one?" gates.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    fn parts(v: &str) -> Vec<u64> {
        v.trim_start_matches('v')
            .split('.')
            .map(|component| {
                component
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect()
    }
    let (pa, pb) = (parts(a), parts(b));
    for i in 0..pa.len().max(pb.len()) {
        let x = pa.get(i).copied().unwrap_or(0);
        let y = pb.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            std::cmp::Ordering::Equal => continue,
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}

/// Walk up from `start_dir` for a `soli.toml` and return the exact version it
/// pins, with the manifest's path for use in messages.
///
/// `None` when there is no manifest, no `soli_version`, a minimum-only
/// `soli_version`, or a pin that fails [`is_valid_version`]. A manifest this
/// soli cannot read otherwise still pins (see [`declared`]).
///
/// **`start_dir` must be absolute.** [`Package::find`] walks by `PathBuf::pop`,
/// which on a relative `"."` pops once and stops, so a relative argument only
/// ever examines its own directory.
pub fn pinned_soli_version(start_dir: &Path) -> Option<(String, PathBuf)> {
    let (package, manifest) = requirement_from(start_dir)?;
    let pin = package.exact_pin()?.to_string();
    Some((pin, manifest))
}

/// Walk up from `start_dir` for a `soli.toml` and enforce its `soli_version`.
///
/// `Ok(())` without a manifest or a `soli_version`. A manifest with something
/// this soli does not know is not a reason to skip the check: it is what a
/// project written for a newer soli looks like.
pub fn enforce_min_soli_version(start_dir: &Path) -> Result<(), String> {
    match requirement_from(start_dir) {
        Some((package, _)) => package.check_soli_version(crate::hooks::soli_version()),
        None => Ok(()),
    }
}

/// The `soli_version` of the project `start_dir` is in, alone in a package,
/// and the manifest it was read from.
fn requirement_from(start_dir: &Path) -> Option<(Package, PathBuf)> {
    let manifest = Package::find(start_dir)?;
    let content = fs::read_to_string(&manifest).ok()?;
    let package = Package {
        soli_version: declared(&content, "soli_version"),
        ..Package::default()
    };
    Some((package, manifest))
}

/// The `name` a manifest declares, whatever else it holds.
pub fn declared_name(manifest: &Path) -> Option<String> {
    declared(&fs::read_to_string(manifest).ok()?, "name")
}

/// A text of `[package]`, whatever the rest of the manifest holds.
///
/// Not through [`Package::parse`], which refuses a key it does not know: that
/// turned the pin off in the one case it is for, an older soli meeting the
/// manifest of a newer project. A text that is not TOML (the parser also takes
/// `name = app`) is read line by line.
fn declared(content: &str, key: &str) -> Option<String> {
    let manifest = content.parse::<toml::Table>().unwrap_or_default();
    let value = manifest.get("package").and_then(|p| p.get(key));
    if let Some(text) = value.and_then(|v| v.as_str()) {
        return Some(text.to_string());
    }
    let mut in_package = false;
    for line in content.lines().map(|line| strip_comment(line).trim()) {
        if line.starts_with('[') && line.ends_with(']') {
            in_package = line == "[package]";
        } else if let Some((found, value)) = line.split_once('=').filter(|_| in_package) {
            if found.trim() == key {
                return parse_string_value(value).ok();
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_strings_follow_toml_rules() {
        for quote in ["\"", "'", "\"unfinished"] {
            assert!(Package::parse(&format!("[package]\nname = {quote}")).is_err());
            assert!(Package::parse(&format!(
                "[package]\nname = app\n[dependencies]\nx = {quote}"
            ))
            .is_err());
        }
        let package = Package::parse(
            r#"[package]
name = app
description = "a \"quoted\" # title"
[dependencies]
x = "..\u002fshared"
y = '../raw\path'
"#,
        )
        .unwrap();
        assert_eq!(package.description.as_deref(), Some("a \"quoted\" # title"));
        assert_eq!(
            package.dependencies["x"],
            Dependency::Path("../shared".into())
        );
        assert_eq!(
            package.dependencies["y"],
            Dependency::Path(r"../raw\path".into())
        );
    }

    #[test]
    fn package_header_survives_serialization() {
        let mut pkg = Package::parse("[package]\nname = app").unwrap();
        pkg.description = Some("a \"quoted\" title\nline two".into());
        pkg.main = r"app\main.sl".into();
        let text = pkg.to_toml();
        let parsed = Package::parse(&text).unwrap();
        assert_eq!(parsed.description, pkg.description);
        assert_eq!(parsed.main, pkg.main);
    }

    #[test]
    fn dependency_strings_round_trip_through_toml_and_soli() {
        let manifest = "[package]\nname = \"app\"\n";
        let mut pkg = Package::parse(manifest).unwrap();
        for path in [r#"../my "shared" #1, folder"#, r"../network\utils", "a\nb"] {
            pkg.dependencies
                .insert("utils".into(), Dependency::Path(path.into()));
            let text = pkg.write_dependencies(manifest);
            assert_eq!(
                text.parse::<toml::Table>().unwrap()["dependencies"]["utils"]["path"].as_str(),
                Some(path)
            );
            assert_eq!(
                Package::parse(&text).unwrap().dependencies,
                pkg.dependencies
            );
            assert_eq!(pkg.write_dependencies(&text), text);
        }
    }

    #[test]
    fn test_parse_simple_package() {
        let content = r#"
[package]
name = "my-app"
version = "1.0.0"
main = "app.sl"
"#;

        let pkg = Package::parse(content).unwrap();
        assert_eq!(pkg.name, "my-app");
        assert_eq!(pkg.version, "1.0.0");
        assert_eq!(pkg.main, "app.sl");
    }

    #[test]
    fn test_parse_with_dependencies() {
        let content = r#"
[package]
name = "my-app"
version = "0.2.0"

[dependencies]
utils = "./lib/utils"
http = { path = "../http-lib" }
"#;

        let pkg = Package::parse(content).unwrap();
        assert_eq!(pkg.name, "my-app");
        assert_eq!(pkg.dependencies.len(), 2);

        match &pkg.dependencies["utils"] {
            Dependency::Path(p) => assert_eq!(p, "./lib/utils"),
            _ => panic!("Expected path dependency"),
        }

        match &pkg.dependencies["http"] {
            Dependency::Path(p) => assert_eq!(p, "../http-lib"),
            _ => panic!("Expected path dependency"),
        }
    }

    #[test]
    fn test_parse_git_dependency() {
        let content = r#"
[package]
name = "my-app"
version = "1.0.0"

[dependencies]
math = { git = "https://github.com/user/soli-math", tag = "v1.0.0" }
utils = { git = "https://github.com/user/soli-utils", branch = "main" }
core = { git = "https://github.com/user/soli-core", rev = "abc123" }
"#;

        let pkg = Package::parse(content).unwrap();
        assert_eq!(pkg.dependencies.len(), 3);

        match &pkg.dependencies["math"] {
            Dependency::Git {
                url,
                tag,
                branch,
                rev,
            } => {
                assert_eq!(url, "https://github.com/user/soli-math");
                assert_eq!(tag.as_deref(), Some("v1.0.0"));
                assert!(branch.is_none());
                assert!(rev.is_none());
            }
            _ => panic!("Expected git dependency"),
        }

        match &pkg.dependencies["utils"] {
            Dependency::Git {
                url,
                tag,
                branch,
                rev,
            } => {
                assert_eq!(url, "https://github.com/user/soli-utils");
                assert!(tag.is_none());
                assert_eq!(branch.as_deref(), Some("main"));
                assert!(rev.is_none());
            }
            _ => panic!("Expected git dependency"),
        }

        match &pkg.dependencies["core"] {
            Dependency::Git {
                url,
                tag,
                branch,
                rev,
            } => {
                assert_eq!(url, "https://github.com/user/soli-core");
                assert!(tag.is_none());
                assert!(branch.is_none());
                assert_eq!(rev.as_deref(), Some("abc123"));
            }
            _ => panic!("Expected git dependency"),
        }
    }

    #[test]
    fn test_to_toml_roundtrip() {
        let content = r#"
[package]
name = "my-app"
version = "1.0.0"

[dependencies]
math = { git = "https://github.com/user/soli-math", tag = "v1.0.0" }
utils = { path = "../utils" }
"#;

        let pkg = Package::parse(content).unwrap();
        let toml_str = pkg.to_toml();
        let pkg2 = Package::parse(&toml_str).unwrap();

        assert_eq!(pkg2.name, "my-app");
        assert_eq!(pkg2.version, "1.0.0");
        assert_eq!(pkg2.dependencies.len(), 2);

        match &pkg2.dependencies["math"] {
            Dependency::Git { url, tag, .. } => {
                assert_eq!(url, "https://github.com/user/soli-math");
                assert_eq!(tag.as_deref(), Some("v1.0.0"));
            }
            _ => panic!("Expected git dependency"),
        }
    }

    #[test]
    fn a_comment_after_a_value_is_not_part_of_it() {
        let content = r#"
[package] # the app
name = "my-app" # its name
version = "1.0.0"
description = "tracks #hashtags"  # a `#` inside quotes stays
soli_version = "=2.35.1" # pinned until the audit is done
"#;

        let pkg = Package::parse(content).unwrap();
        assert_eq!(pkg.name, "my-app");
        assert_eq!(pkg.description.as_deref(), Some("tracks #hashtags"));
        assert_eq!(pkg.soli_version.as_deref(), Some("=2.35.1"));
        assert_eq!(pkg.exact_pin(), Some("2.35.1"));
    }

    /// A manifest from a newer soli still says which soli runs it.
    #[test]
    fn the_required_version_is_read_from_a_manifest_soli_cannot_load() {
        let pinned = "name = \"a\"\nsoli_version = \"=3.3.1\"";
        for manifest in [
            format!("[package]\n{pinned}"),
            format!("[package]\n{pinned}\n\n[later]\nx = true"),
            format!("[package]\nlicense = \"MIT\"\n{pinned}"),
            format!("[package]\nauthors = [\n  \"x\",\n]\n{pinned}"),
            format!("[package]\n{pinned}\n[dependencies]\nx = {{ registry = \"y\" }}"),
            format!("edition = 4\n[package]\n{pinned}"),
            "[package]\nsoli_version = '=3.3.1'".to_string(),
            // Not TOML: a bare value, which the parser takes.
            "[package]\nname = a\nsoli_version = \"=3.3.1\" # audit".to_string(),
            "[package]\nname = a\nsoli_version = =3.3.1".to_string(),
        ] {
            assert_eq!(
                declared(&manifest, "soli_version").as_deref(),
                Some("=3.3.1"),
                "{manifest}"
            );
        }
        for manifest in [
            "",
            "[package]\nname = \"a\"",
            "[tool]\nsoli_version = \"=3.3.1\"",
            "[tool]\nname = a\nsoli_version = \"=3.3.1\"",
            "soli_version = \"=3.3.1\"",
        ] {
            assert_eq!(declared(manifest, "soli_version"), None, "{manifest}");
        }
    }

    #[test]
    fn an_unknown_key_turns_neither_the_pin_nor_the_minimum_off() -> Result<(), String> {
        let project = tempfile::tempdir().map_err(|e| e.to_string())?;
        let manifest = project.path().join("soli.toml");
        let declare = |version: &str| {
            let text = format!(
                "[package]\nname = \"a\"\nlicense = \"MIT\"\nsoli_version = \"{version}\"\n"
            );
            fs::write(&manifest, text).map_err(|e| e.to_string())
        };
        declare("=3.3.1")?;
        assert_eq!(
            pinned_soli_version(project.path()),
            Some(("3.3.1".to_string(), manifest.clone()))
        );
        assert_eq!(declared_name(&manifest).as_deref(), Some("a"));
        declare("999.0.0")?;
        assert_eq!(pinned_soli_version(project.path()), None);
        assert!(enforce_min_soli_version(project.path()).is_err());
        declare("=../../evil")?;
        assert_eq!(pinned_soli_version(project.path()), None);
        Ok(())
    }

    #[test]
    fn test_parse_soli_version() {
        let content = r#"
[package]
name = "my-app"
version = "1.0.0"
soli_version = "1.16.0"
"#;

        let pkg = Package::parse(content).unwrap();
        assert_eq!(pkg.soli_version.as_deref(), Some("1.16.0"));
    }

    #[test]
    fn test_soli_version_roundtrips_through_to_toml() {
        // `soli add`/`remove` rewrite the manifest via to_toml — the minimum
        // version must survive that round-trip or it would be silently dropped.
        let content = r#"
[package]
name = "my-app"
version = "1.0.0"
soli_version = "1.16.0"

[dependencies]
utils = { path = "../utils" }
"#;

        let pkg = Package::parse(content).unwrap();
        let reparsed = Package::parse(&pkg.to_toml()).unwrap();
        assert_eq!(reparsed.soli_version.as_deref(), Some("1.16.0"));
    }

    #[test]
    fn test_check_soli_version_gate() {
        let mut pkg = Package::new("my-app");

        // No minimum declared → always Ok.
        assert!(pkg.check_soli_version("0.1.0").is_ok());

        pkg.soli_version = Some("1.16.0".to_string());

        // Running older than required → Err (numeric compare, not lexicographic).
        assert!(pkg.check_soli_version("1.15.9").is_err());
        assert!(pkg.check_soli_version("1.9.0").is_err());

        // Running equal or newer → Ok.
        assert!(pkg.check_soli_version("1.16.0").is_ok());
        assert!(pkg.check_soli_version("1.20.0").is_ok());
        assert!(pkg.check_soli_version("2.0.0").is_ok());
    }

    /// The same file runs on 3.0 with other results: a project that names an
    /// earlier major is refused until it says it was migrated.
    #[test]
    fn a_project_written_for_an_earlier_major_is_refused() {
        for (declared, running, accepted) in [
            ("2.26.0", "3.0.0", false),
            ("2.46.0", "3.1.4", false),
            ("2", "3.0.0", false),
            ("1.16.0", "3.0.0", false),
            ("0.9.0", "v3.0.0", false),
            (">=2.34.0", "3.0.0", false),
            (">= 2.34.0", "3.0.0", false),
            ("^2.34", "3.0.0", false),
            ("2.26.0", "3.0.0-rc1", false),
            ("3.0.0", "4.0.0", false),
            ("3.0.0", "3.0.0", true),
            ("3.0.0", "3.4.1", true),
            (">=3.0.0", "3.4.1", true),
            ("2.26.0", "2.46.0", true),
            ("1.16.0", "2.46.0", true),
            // Not a version, and an unusable pin: ignored, as before.
            ("latest", "3.0.0", true),
            ("=../../evil", "3.0.0", true),
        ] {
            let mut pkg = Package::new("my-app");
            pkg.soli_version = Some(declared.to_string());
            let answer = pkg.check_soli_version(running);
            assert_eq!(
                answer.is_ok(),
                accepted,
                "{declared} on {running}: {answer:?}"
            );
            if let Err(message) = answer {
                assert!(message.contains("/upgrading"), "{message}");
                assert!(message.contains(declared), "{message}");
            }
        }
        // Naming no version accepts any.
        assert!(Package::new("my-app").check_soli_version("3.0.0").is_ok());
        // A pin is for that version, whatever its major.
        assert!(pinned("=2.46.0").check_soli_version("2.46.0").is_ok());
        assert!(pinned("=2.46.0").check_soli_version("3.0.0").is_err());
    }

    /// `soli new` writes a `[test]` section; a package that names one used to
    /// be unreadable: no `soli add`, and its `soli_version` ignored.
    #[test]
    fn the_sections_of_other_tools_are_skipped() {
        let manifest = "[package]\nname = \"app\"\nsoli_version = \"2.26.0\"\n\n\
                        [test]\nstrict = true\n\n[contexts]\nBilling = [\n  \"Shipping\",\n]\n\n\
                        [dependencies]\nmath = \"1.0.0\"\n";
        let pkg = Package::parse(manifest).unwrap();
        assert_eq!(pkg.soli_version.as_deref(), Some("2.26.0"));
        assert_eq!(pkg.dependencies.len(), 1);
        assert!(pkg.check_soli_version("3.0.0").is_err());
    }

    /// `soli add` and `soli remove` change the dependencies and nothing else.
    #[test]
    fn writing_the_dependencies_keeps_the_rest_of_the_manifest() {
        let manifest = "# the shop\n[package]\nname = \"app\"\nsoli_version = \"2.46.0\" # why\n\n\
                        [dependencies]\n# arithmetic\nmath = \"1.0.0\" # keep\nold = { path = \"../old\" }\n\n\
                        [test]\nstrict = true\n";
        let mut pkg = Package::parse(manifest).unwrap();
        assert_eq!(pkg.write_dependencies(manifest), manifest);

        pkg.dependencies.remove("old");
        pkg.dependencies.insert(
            "utils".to_string(),
            Dependency::Path("../utils".to_string()),
        );
        assert_eq!(
            pkg.write_dependencies(manifest),
            "# the shop\n[package]\nname = \"app\"\nsoli_version = \"2.46.0\" # why\n\n\
             [dependencies]\n# arithmetic\nmath = \"1.0.0\" # keep\nutils = { path = \"../utils\" }\n\n\
             [test]\nstrict = true\n"
        );

        pkg.dependencies
            .insert("math".to_string(), Dependency::Version("2.0.0".to_string()));
        let changed = pkg.write_dependencies(manifest);
        assert!(changed.contains("math = \"2.0.0\"\n"), "{changed}");
        assert!(!changed.contains("1.0.0"), "{changed}");

        // No section yet: one is added at the end.
        let bare = "[package]\nname = \"app\"\n\n[test]\nstrict = true\n";
        assert_eq!(
            pkg.write_dependencies(bare),
            "[package]\nname = \"app\"\n\n[test]\nstrict = true\n\n\
             [dependencies]\nmath = \"2.0.0\"\nutils = { path = \"../utils\" }\n"
        );
    }

    /// `>=2.34.0` used to compare as 0: any soli satisfied it.
    #[test]
    fn a_minimum_may_be_written_with_its_operator() {
        assert!(pinned(">=2.34.0").check_soli_version("2.33.9").is_err());
        assert!(pinned(">=2.34.0").check_soli_version("2.34.0").is_ok());
    }

    // ---- exact version pins (`soli_version = "=X.Y.Z"`) --------------------

    fn pinned(spec: &str) -> Package {
        let mut pkg = Package::new("my-app");
        pkg.soli_version = Some(spec.to_string());
        pkg
    }

    #[test]
    fn exact_pin_recognises_the_equals_prefix() {
        assert_eq!(pinned("=2.1.0").exact_pin(), Some("2.1.0"));
        // Whitespace after the operator is a natural thing to type.
        assert_eq!(pinned("= 2.1.0").exact_pin(), Some("2.1.0"));
    }

    #[test]
    fn a_plain_minimum_is_not_a_pin() {
        assert_eq!(pinned("1.16.0").exact_pin(), None);
        assert_eq!(Package::new("my-app").exact_pin(), None);
    }

    #[test]
    fn an_exact_pin_accepts_only_that_version() {
        let pkg = pinned("=2.1.0");

        assert!(pkg.check_soli_version("2.1.0").is_ok());
        // A leading `v` on the running version is tolerated, as elsewhere.
        assert!(pkg.check_soli_version("v2.1.0").is_ok());

        // Both directions are a mismatch — a pin is not a floor.
        assert!(pkg.check_soli_version("2.1.1").is_err());
        assert!(pkg.check_soli_version("2.0.9").is_err());
    }

    /// The reason exact pins compare by string equality rather than through
    /// `compare_versions`: that comparator deliberately ignores pre-release
    /// suffixes, so it calls `2.1.0-rc1` and `2.1.0` equal. Fine for a floor,
    /// wrong for a reproducibility pin.
    #[test]
    fn a_prerelease_does_not_satisfy_an_exact_pin() {
        assert_eq!(
            compare_versions("2.1.0-rc1", "2.1.0"),
            std::cmp::Ordering::Equal,
            "guard: this test exists because compare_versions says they are equal"
        );
        assert!(pinned("=2.1.0").check_soli_version("2.1.0-rc1").is_err());
        assert!(pinned("=2.1.0-rc1").check_soli_version("2.1.0").is_err());
        // But an rc can be pinned exactly.
        assert!(pinned("=2.1.0-rc1").check_soli_version("2.1.0-rc1").is_ok());
    }

    /// Pinning an *older* soli is the point of a pin, so the message must not
    /// be the "upgrade with: soli update" one, which would be wrong advice.
    #[test]
    fn pinning_an_older_version_is_a_mismatch_not_an_upgrade_prompt() {
        let err = pinned("=1.22.0")
            .check_soli_version("2.0.5")
            .expect_err("a newer running soli does not satisfy an exact pin");

        assert!(err.contains("pins soli 1.22.0"), "{err}");
        assert!(!err.contains("soli update"), "{err}");
        // The message must not assume SOLI_NO_PIN is why the switch did not
        // happen — the usual reason is being outside the project directory.
        assert!(err.contains("project directory"), "{err}");
    }

    #[test]
    fn is_valid_version_rejects_path_traversal_and_urls() {
        for bad in [
            "",
            "..",
            "../../etc",
            "2.1.0/../..",
            "/etc/passwd",
            "https://evil.example",
            "v2.1.0", // must start with a digit
            "2.1.0 ", // no whitespace
            "2.1.0;rm -rf /",
            "2.1.0%2f..",
        ] {
            assert!(!is_valid_version(bad), "{bad:?} should be rejected");
        }
        // 33 characters, one past the cap.
        assert!(!is_valid_version(&"1".repeat(33)));

        for good in ["2.1.0", "2.1.0-rc1", "10.0.0", "0.1.0", "2"] {
            assert!(is_valid_version(good), "{good:?} should be accepted");
        }
    }

    /// A pin that could escape the cache directory or the release URL is
    /// ignored rather than acted on — and, because it then falls through to the
    /// minimum path where `compare_versions` reads its leading non-digits as
    /// zero, it does not block the project either.
    #[test]
    fn a_malformed_pin_is_ignored_rather_than_obeyed() {
        let pkg = pinned("=../../../../tmp/evil");

        assert_eq!(pkg.exact_pin(), None);
        assert!(pkg.check_soli_version("2.0.5").is_ok());
    }

    #[test]
    fn to_toml_round_trips_an_exact_pin() {
        let pkg = pinned("=2.1.0");
        let reparsed = Package::parse(&pkg.to_toml()).unwrap();

        assert_eq!(reparsed.soli_version.as_deref(), Some("=2.1.0"));
        assert_eq!(reparsed.exact_pin(), Some("2.1.0"));
    }

    /// The upward walk is the whole point: you run `soli` from `app/models/`,
    /// and the manifest is three levels up.
    #[test]
    fn pinned_version_is_found_from_a_nested_subdirectory() {
        let root = tempfile::tempdir().expect("tempdir");
        let nested = root.path().join("app").join("models").join("deep");
        std::fs::create_dir_all(&nested).expect("mkdir");
        std::fs::write(
            root.path().join("soli.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nsoli_version = \"=2.1.0\"\n",
        )
        .expect("write manifest");

        let (pin, manifest) =
            pinned_soli_version(&nested).expect("the walk must reach the grandparent manifest");

        assert_eq!(pin, "2.1.0");
        assert_eq!(manifest, root.path().join("soli.toml"));
    }

    #[test]
    fn pinned_version_is_none_without_a_manifest_or_without_a_pin() {
        let empty = tempfile::tempdir().expect("tempdir");
        assert!(pinned_soli_version(empty.path()).is_none());

        let floor_only = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            floor_only.path().join("soli.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nsoli_version = \"1.16.0\"\n",
        )
        .expect("write manifest");
        assert!(pinned_soli_version(floor_only.path()).is_none());
    }
}
