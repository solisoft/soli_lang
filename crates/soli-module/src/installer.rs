//! Package installer for git-based dependencies.
//!
//! Downloads and caches packages from GitHub/GitLab repositories using
//! their archive download APIs. No git binary required.

use std::fs;
use std::path::{Path, PathBuf};

use super::lockfile::{LockEntry, LockFile};
use super::package::{Dependency, Package};
#[cfg(not(target_arch = "wasm32"))]
use super::tar_extract;
use super::tree_hash;

/// Cache directory for downloaded packages (~/.soli/packages/).
pub(crate) fn cache_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".soli")
        .join("packages")
}

/// Supported git hosting providers.
#[derive(Debug)]
enum GitHost {
    GitHub { owner: String, repo: String },
    GitLab { owner: String, repo: String },
}

/// Parse a git URL into a GitHost using strict host and path validation.
fn parse_git_url(url: &str) -> Result<GitHost, String> {
    let trimmed = url.strip_suffix(".git").unwrap_or(url);
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{}", trimmed)
    };
    let parsed =
        url::Url::parse(&with_scheme).map_err(|e| format!("Invalid git URL '{}': {}", url, e))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| format!("Git URL is missing host: {}", url))?;
    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|seg| !seg.is_empty()).collect())
        .unwrap_or_default();
    if segments.len() < 2 {
        return Err(format!("Could not extract owner/repo from URL: {}", url));
    }
    let owner = segments[0].to_string();
    let repo = segments[1].to_string();
    match host {
        "github.com" | "www.github.com" => Ok(GitHost::GitHub { owner, repo }),
        "gitlab.com" | "www.gitlab.com" => Ok(GitHost::GitLab { owner, repo }),
        _ => Err(format!(
            "Unsupported git host: {}. Only GitHub and GitLab are supported.",
            url
        )),
    }
}

/// Resolve a git ref (tag, branch, or rev) to a full commit SHA.
#[cfg(not(target_arch = "wasm32"))]
fn resolve_ref(host: &GitHost, git_ref: &str) -> Result<String, String> {
    let encoded_ref = urlencoding::encode(git_ref);
    match host {
        GitHost::GitHub { owner, repo } => {
            let api_url = format!(
                "https://api.github.com/repos/{}/{}/commits/{}",
                urlencoding::encode(owner),
                urlencoding::encode(repo),
                encoded_ref
            );
            // CLI-only path: the URL is explicitly trusted (the developer
            // ran `soli install <package>`), and GitHub's API can redirect
            // (moved repos, archive download paths). The redirect-disabled
            // shared agent would break those flows, so use the default
            // ureq behaviour here. SSRF protection lives at the request
            // boundary inside the server, not at the developer-tool layer.
            let response = ureq::get(&api_url)
                .set("Accept", "application/vnd.github.v3+json")
                .set("User-Agent", "soli-package-manager")
                .call()
                .map_err(|e| format!("Failed to resolve ref '{}': {}", git_ref, e))?;

            let body: serde_json::Value = response
                .into_json()
                .map_err(|e| format!("Failed to parse GitHub API response: {}", e))?;

            body["sha"].as_str().map(|s| s.to_string()).ok_or_else(|| {
                format!("Could not resolve ref '{}' for {}/{}", git_ref, owner, repo)
            })
        }
        GitHost::GitLab { owner, repo } => {
            let project = format!("{}/{}", owner, repo);
            let encoded_project = urlencoding::encode(&project);
            let api_url = format!(
                "https://gitlab.com/api/v4/projects/{}/repository/commits/{}",
                encoded_project, encoded_ref
            );
            // See note above: CLI-only path, redirects allowed by design.
            let response = ureq::get(&api_url)
                .set("User-Agent", "soli-package-manager")
                .call()
                .map_err(|e| format!("Failed to resolve ref '{}': {}", git_ref, e))?;

            let body: serde_json::Value = response
                .into_json()
                .map_err(|e| format!("Failed to parse GitLab API response: {}", e))?;

            body["id"].as_str().map(|s| s.to_string()).ok_or_else(|| {
                format!("Could not resolve ref '{}' for {}/{}", git_ref, owner, repo)
            })
        }
    }
}
#[cfg(target_arch = "wasm32")]
fn resolve_ref(_host: &GitHost, _git_ref: &str) -> Result<String, String> {
    Err(soli_platform::unsupported_on_edge("resolve_ref"))
}

/// Get the archive download URL for a given commit SHA.
fn archive_url(host: &GitHost, sha: &str) -> String {
    let encoded_sha = urlencoding::encode(sha);
    match host {
        GitHost::GitHub { owner, repo } => {
            format!(
                "https://github.com/{}/{}/archive/{}.tar.gz",
                urlencoding::encode(owner),
                urlencoding::encode(repo),
                encoded_sha
            )
        }
        GitHost::GitLab { owner, repo } => {
            let project = format!("{}/{}", owner, repo);
            let encoded_project = urlencoding::encode(&project);
            format!(
                "https://gitlab.com/api/v4/projects/{}/repository/archive.tar.gz?sha={}",
                encoded_project, encoded_sha
            )
        }
    }
}

/// Maximum compressed package archive download size (64 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;

/// Download and extract a package archive to the cache directory.
#[cfg(not(target_arch = "wasm32"))]
fn download_and_extract(url: &str, dest: &Path) -> Result<(), String> {
    use flate2::read::GzDecoder;
    use std::io::Read;

    // GitHub/GitLab archive URLs redirect to a CDN — the redirect-disabled
    // shared agent would fail every package install. CLI-trust context
    // (developer-driven, no request-level SSRF surface), so allow default
    // redirect behaviour here.
    let response = ureq::get(url)
        .set("User-Agent", "soli-package-manager")
        .call()
        .map_err(|e| format!("Failed to download archive: {}", e))?;

    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_DOWNLOAD_BYTES.saturating_add(1))
        .read_to_end(&mut body)
        .map_err(|e| format!("Failed to download archive: {}", e))?;
    if body.len() as u64 > MAX_DOWNLOAD_BYTES {
        return Err(format!(
            "Package archive exceeds maximum download size ({MAX_DOWNLOAD_BYTES} bytes)"
        ));
    }
    let decoder = GzDecoder::new(std::io::Cursor::new(body));
    let mut archive = tar::Archive::new(decoder);

    // Create destination directory
    fs::create_dir_all(dest).map_err(|e| format!("Failed to create cache directory: {}", e))?;

    // GitHub/GitLab archives nest contents under a top-level `repo-sha/`
    // directory; strip it during extraction. SEC-075a: the shared helper
    // also rejects `..`/absolute-root path components and link entries.
    tar_extract::extract_archive(&mut archive, dest, true)
}
#[cfg(target_arch = "wasm32")]
fn download_and_extract(_url: &str, _dest: &Path) -> Result<(), String> {
    Err(soli_platform::unsupported_on_edge("download_and_extract"))
}

/// Remove a partially or wrongly populated cache directory, best effort.
///
/// A half-extracted tree left behind would otherwise be taken for a complete
/// download on the next run ("already downloaded") and have its hash
/// recorded on trust.
fn discard_cache_dir(cache_path: &Path) {
    if cache_path.exists() {
        let _ = fs::remove_dir_all(cache_path);
    }
}

/// Check the extracted tree of `name` at `resolved_rev` against the content
/// hash recorded in the lock file, or record it when there is none yet
/// (trust on first use).
///
/// `freshly_downloaded` says whether `cache_path` was populated by this run;
/// on a mismatch such a tree is removed, while a pre-existing cache is left
/// in place for the user to inspect.
fn verify_or_record_integrity(
    name: &str,
    resolved_rev: &str,
    cache_path: &Path,
    lock: &mut LockFile,
    freshly_downloaded: bool,
) -> Result<(), String> {
    let actual = tree_hash::hash_tree(cache_path)
        .map_err(|e| format!("Integrity check failed for module '{}': {}", name, e))?;

    let expected = lock.integrity_for(name, resolved_rev).map(str::to_string);
    match expected {
        Some(expected) if expected != actual => {
            if freshly_downloaded {
                discard_cache_dir(cache_path);
            }
            let remedy = if freshly_downloaded {
                format!(
                    "The content served for this revision differs from what was locked. \
                     If you trust the new content, delete the `#@integrity {}` line from soli.lock \
                     and install again.",
                    name
                )
            } else {
                format!(
                    "The cached copy at {} was modified after it was installed. \
                     Delete that directory to download it again.",
                    cache_path.display()
                )
            };
            Err(format!(
                "Integrity check failed for module '{}' at {}: soli.lock expects {}, \
                 but the installed files hash to {}. Refusing to use it. {}",
                name, resolved_rev, expected, actual, remedy
            ))
        }
        Some(_) => Ok(()),
        None => {
            lock.set_integrity(name, resolved_rev, &actual);
            Ok(())
        }
    }
}

/// Verify (or record) the content hash of a package the lock file already
/// satisfies, using the revision and cache path the lock entry names.
fn verify_cached_entry(name: &str, lock: &mut LockFile) -> Result<(), String> {
    let (resolved_rev, cache_path) = match lock.packages.get(name) {
        Some(entry) => (entry.resolved_rev.clone(), entry.cache_path.clone()),
        None => return Ok(()),
    };
    let root = cache_dir();
    let canon_root = fs::canonicalize(&root).map_err(|e| {
        format!(
            "Refusing to verify lockfile entry '{}': cache directory '{}' is unavailable ({})",
            name,
            root.display(),
            e
        )
    })?;
    let canon_path = fs::canonicalize(&cache_path).map_err(|e| {
        format!(
            "Refusing to verify lockfile entry '{}': cache path '{}' is unavailable ({})",
            name,
            cache_path.display(),
            e
        )
    })?;
    if !canon_path.starts_with(&canon_root) {
        return Err(format!(
            "Refusing to verify lockfile entry '{}' outside package cache: {}",
            name,
            cache_path.display()
        ));
    }
    verify_or_record_integrity(name, &resolved_rev, &cache_path, lock, false)
}

/// Refuse a name or a version that would leave the package cache once joined
/// to it. A dependency's own `soli.toml` chooses those of its dependencies.
fn check_segment(what: &str, value: &str) -> Result<(), String> {
    if super::package::is_safe_package_segment(value) {
        return Ok(());
    }
    Err(format!(
        "Invalid {what} {value:?}: only letters, digits, `_`, `-`, `.` and `+` are allowed"
    ))
}

/// The commit soli.lock settles for `dep`. A tag or a branch can be moved by
/// whoever controls the repository; the lock file says which commit was
/// reviewed, on this machine or another.
fn locked_commit(name: &str, dep: &Dependency, lock: &LockFile) -> Result<Option<String>, String> {
    if !lock.pins(name, dep) {
        return Ok(None);
    }
    let Some(entry) = lock.packages.get(name) else {
        return Ok(None);
    };
    let commit = &entry.resolved_rev;
    if commit.len() < 7 || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "soli.lock pins '{name}' to {commit:?}, which is not a commit"
        ));
    }
    Ok(Some(commit.clone()))
}

/// With `--frozen`, what the lock file does not settle stops the install:
/// `dep` must be pinned, and the content of the pinned revision recorded.
fn check_frozen(name: &str, dep: &Dependency, lock: &LockFile) -> Result<(), String> {
    let missing = match lock.packages.get(name) {
        Some(entry) if lock.pins(name, dep) => {
            if lock.integrity_for(name, &entry.resolved_rev).is_some() {
                return Ok(());
            }
            "has no content hash for it"
        }
        Some(_) => "pins another version of it",
        None => "does not have it",
    };
    Err(format!(
        "--frozen: '{name}' cannot be installed as locked, soli.lock {missing}. Run \
         `soli install` and commit soli.lock."
    ))
}

/// Install a single git dependency.
fn install_git_dep(
    name: &str,
    url: &str,
    tag: &Option<String>,
    branch: &Option<String>,
    rev: &Option<String>,
    lock: &mut LockFile,
    frozen: bool,
) -> Result<(), String> {
    check_segment("package name", name)?;
    // Check if already satisfied
    let dep = Dependency::Git {
        url: url.to_string(),
        tag: tag.clone(),
        branch: branch.clone(),
        rev: rev.clone(),
    };
    if frozen {
        check_frozen(name, &dep, lock)?;
    }
    if lock.is_satisfied(name, &dep) {
        verify_cached_entry(name, lock)?;
        println!("  {} (cached)", name);
        return Ok(());
    }

    let host = parse_git_url(url)?;

    // Determine the git ref to resolve
    let git_ref = if let Some(r) = rev {
        r.clone()
    } else if let Some(t) = tag {
        t.clone()
    } else if let Some(b) = branch {
        b.clone()
    } else {
        "HEAD".to_string()
    };

    let ref_spec = tag.as_ref().or(branch.as_ref()).cloned();

    // The locked commit, else what the ref names today, as a full SHA.
    let sha = match locked_commit(name, &dep, lock)? {
        Some(commit) => commit,
        None => {
            println!("  {} (resolving {}...)", name, git_ref);
            resolve_ref(&host, &git_ref)?
        }
    };
    let short_sha = &sha[..12.min(sha.len())];

    // Check if we already have this exact SHA cached
    let cache_path = cache_dir().join(format!("{}-{}", name, short_sha));
    let freshly_downloaded = !cache_path.exists();
    if !freshly_downloaded {
        println!("  {} (already downloaded at {})", name, short_sha);
    } else {
        println!("  {} (downloading {}...)", name, short_sha);
        let url = archive_url(&host, &sha);
        if let Err(e) = download_and_extract(&url, &cache_path) {
            discard_cache_dir(&cache_path);
            return Err(e);
        }
    }
    verify_or_record_integrity(name, &sha, &cache_path, lock, freshly_downloaded)?;
    if freshly_downloaded {
        println!("  {} (installed)", name);
    }

    // Update lock entry
    lock.packages.insert(
        name.to_string(),
        LockEntry {
            name: name.to_string(),
            url: url.to_string(),
            resolved_rev: sha,
            cache_path: cache_path.clone(),
            ref_spec,
        },
    );

    // Check for transitive dependencies
    let dep_toml = cache_path.join("soli.toml");
    if dep_toml.exists() {
        let sub_pkg = Package::load(&dep_toml)
            .map_err(|e| format!("Failed to parse soli.toml in '{}': {}", name, e))?;
        for (sub_name, sub_dep) in &sub_pkg.dependencies {
            if let Dependency::Git {
                url: sub_url,
                tag: sub_tag,
                branch: sub_branch,
                rev: sub_rev,
            } = sub_dep
            {
                install_git_dep(
                    sub_name, sub_url, sub_tag, sub_branch, sub_rev, lock, frozen,
                )?;
            }
        }
    }

    Ok(())
}

/// Install a single version-based dependency from the registry.
fn install_version_dep(
    name: &str,
    version: &str,
    lock: &mut LockFile,
    frozen: bool,
) -> Result<(), String> {
    use super::registry;

    check_segment("package name", name)?;
    check_segment("version", version)?;
    let dep = Dependency::Version(version.to_string());
    if frozen {
        check_frozen(name, &dep, lock)?;
    }
    if lock.is_satisfied(name, &dep) {
        verify_cached_entry(name, lock)?;
        println!("  {} (cached)", name);
        return Ok(());
    }

    let registry_url = registry::DEFAULT_REGISTRY;

    println!("  {} (resolving {}@{}...)", name, name, version);

    let info = registry::resolve_version(registry_url, name, version)?;

    let cache_path = cache_dir().join(format!("{}-{}", name, version));
    let freshly_downloaded = !cache_path.exists();
    if !freshly_downloaded {
        println!("  {} (already downloaded at {})", name, version);
    } else {
        println!("  {} (downloading {}...)", name, version);
        if let Err(e) = registry::download_package(registry_url, &info.download_url, &cache_path) {
            discard_cache_dir(&cache_path);
            return Err(e);
        }
    }
    verify_or_record_integrity(name, version, &cache_path, lock, freshly_downloaded)?;
    if freshly_downloaded {
        println!("  {} (installed)", name);
    }

    lock.packages.insert(
        name.to_string(),
        LockEntry {
            name: name.to_string(),
            url: registry_url.to_string(),
            resolved_rev: version.to_string(),
            cache_path: cache_path.clone(),
            ref_spec: Some(version.to_string()),
        },
    );

    // Check for transitive dependencies
    let dep_toml = cache_path.join("soli.toml");
    if dep_toml.exists() {
        let sub_pkg = Package::load(&dep_toml)
            .map_err(|e| format!("Failed to parse soli.toml in '{}': {}", name, e))?;
        for (sub_name, sub_dep) in &sub_pkg.dependencies {
            match sub_dep {
                Dependency::Git {
                    url: sub_url,
                    tag: sub_tag,
                    branch: sub_branch,
                    rev: sub_rev,
                } => {
                    install_git_dep(
                        sub_name, sub_url, sub_tag, sub_branch, sub_rev, lock, frozen,
                    )?;
                }
                Dependency::Version(sub_ver) => {
                    install_version_dep(sub_name, sub_ver, lock, frozen)?;
                }
                _ => {}
            }
        }
    }

    Ok(())
}

/// Install all dependencies from a package, writing the lock file.
pub fn install_all(pkg: &Package, lock: &mut LockFile, lock_path: &Path) -> Result<(), String> {
    if install_dependencies(pkg, lock, false)? {
        lock.save(lock_path)?;
    }
    Ok(())
}

/// Install exactly what the lock file says, or fail: `soli install --frozen`.
/// The lock file is not written.
pub fn install_frozen(pkg: &Package, lock: &mut LockFile) -> Result<(), String> {
    install_dependencies(pkg, lock, true).map(|_| ())
}

/// Whether there was anything to install.
fn install_dependencies(pkg: &Package, lock: &mut LockFile, frozen: bool) -> Result<bool, String> {
    let mut any_installed = false;

    for (name, dep) in &pkg.dependencies {
        match dep {
            Dependency::Git {
                url,
                tag,
                branch,
                rev,
            } => {
                install_git_dep(name, url, tag, branch, rev, lock, frozen)?;
                any_installed = true;
            }
            Dependency::Path(_) => {
                // Path dependencies don't need installation
            }
            Dependency::Version(ver) => {
                install_version_dep(name, ver, lock, frozen)?;
                any_installed = true;
            }
        }
    }

    Ok(any_installed)
}

/// Update a specific package (re-resolve, ignoring lock).
pub fn update_package(
    name: &str,
    pkg: &Package,
    lock: &mut LockFile,
    lock_path: &Path,
) -> Result<(), String> {
    let dep = pkg
        .dependencies
        .get(name)
        .ok_or_else(|| format!("Package '{}' not found in dependencies", name))?;

    match dep {
        Dependency::Git {
            url,
            tag,
            branch,
            rev,
        } => {
            // Remove existing lock entry to force re-resolve
            lock.packages.remove(name);
            install_git_dep(name, url, tag, branch, rev, lock, false)?;
            lock.save(lock_path)?;
        }
        Dependency::Path(_) => {
            println!("  {} is a path dependency, nothing to update", name);
        }
        Dependency::Version(ver) => {
            lock.packages.remove(name);
            install_version_dep(name, ver, lock, false)?;
            lock.save(lock_path)?;
        }
    }

    Ok(())
}

/// Update all packages (re-resolve everything, ignoring lock).
pub fn update_all(pkg: &Package, lock: &mut LockFile, lock_path: &Path) -> Result<(), String> {
    // Clear all lock entries to force re-resolve
    let remote_deps: Vec<String> = pkg
        .dependencies
        .iter()
        .filter(|(_, d)| matches!(d, Dependency::Git { .. } | Dependency::Version(_)))
        .map(|(n, _)| n.clone())
        .collect();

    for name in &remote_deps {
        lock.packages.remove(name);
    }

    install_all(pkg, lock, lock_path)
}

/// Add a dependency to a package and save.
pub fn add_dependency(pkg: &mut Package, name: &str, dep: Dependency) {
    pkg.dependencies.insert(name.to_string(), dep);
}

/// Remove a dependency from a package.
pub fn remove_dependency(pkg: &mut Package, name: &str, lock: &mut LockFile) {
    pkg.dependencies.remove(name);
    lock.packages.remove(name);
}

/// Find installed packages summary for display.
pub fn installed_summary(lock: &LockFile) -> Vec<(String, String, String)> {
    let mut entries: Vec<_> = lock
        .packages
        .values()
        .map(|e| {
            let short_rev = &e.resolved_rev[..12.min(e.resolved_rev.len())];
            let ref_info = e
                .ref_spec
                .as_ref()
                .map(|r| format!(" ({})", r))
                .unwrap_or_default();
            (
                e.name.clone(),
                format!("{}{}", short_rev, ref_info),
                e.url.clone(),
            )
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tagged(tag: &str) -> Dependency {
        Dependency::Git {
            url: "https://github.com/user/math".to_string(),
            tag: Some(tag.to_string()),
            branch: None,
            rev: None,
        }
    }

    /// A lock file written on another machine: its cache path is not here.
    fn foreign_lock(rev: &str) -> LockFile {
        let mut lock = LockFile::default();
        lock.packages.insert(
            "math".to_string(),
            LockEntry {
                name: "math".to_string(),
                url: "https://github.com/user/math".to_string(),
                resolved_rev: rev.to_string(),
                cache_path: PathBuf::from("/nowhere/.soli/packages/math-0123456789ab"),
                ref_spec: Some("v1".to_string()),
            },
        );
        lock
    }

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_tag_locked_on_another_machine_keeps_its_commit() {
        let lock = foreign_lock(COMMIT);
        assert_eq!(
            locked_commit("math", &tagged("v1"), &lock),
            Ok(Some(COMMIT.to_string()))
        );
        // Another tag than the locked one is resolved again.
        assert_eq!(locked_commit("math", &tagged("v2"), &lock), Ok(None));
        // The revision becomes part of a path and of a URL.
        assert!(locked_commit("math", &tagged("v1"), &foreign_lock("../../x")).is_err());
    }

    #[test]
    fn frozen_refuses_what_the_lock_file_does_not_settle() {
        let mut lock = foreign_lock(COMMIT);
        let refusal = |lock: &LockFile, tag: &str| {
            check_frozen("math", &tagged(tag), lock)
                .err()
                .unwrap_or_default()
        };
        assert!(refusal(&lock, "v1").contains("no content hash"));
        assert!(refusal(&lock, "v2").contains("another version"));
        assert!(refusal(&LockFile::default(), "v1").contains("does not have it"));
        lock.set_integrity("math", COMMIT, "sha256-00");
        assert_eq!(check_frozen("math", &tagged("v1"), &lock), Ok(()));
    }

    #[test]
    fn a_name_or_a_version_cannot_leave_the_cache() {
        let mut lock = LockFile::default();
        for bad in ["../evil", "a/b", "..", "", ".hidden", "a\\b", "a?b", "-rf"] {
            for result in [
                install_git_dep(
                    bad,
                    "https://github.com/user/math",
                    &None,
                    &None,
                    &None,
                    &mut lock,
                    false,
                ),
                install_version_dep(bad, "1.0.0", &mut lock, false),
                install_version_dep("math", bad, &mut lock, false),
            ] {
                let error = result.err().unwrap_or_default();
                assert!(error.starts_with("Invalid "), "{bad:?}: {error}");
            }
        }
        for good in ["math", "soli-math_2", "1.0.0-rc1+build", "Maths.é"] {
            assert_eq!(check_segment("package name", good), Ok(()));
        }
    }

    #[test]
    fn test_parse_github_url() {
        let host = parse_git_url("https://github.com/user/soli-math").unwrap();
        match host {
            GitHost::GitHub { owner, repo } => {
                assert_eq!(owner, "user");
                assert_eq!(repo, "soli-math");
            }
            _ => panic!("Expected GitHub host"),
        }
    }

    #[test]
    fn test_parse_github_url_with_git_suffix() {
        let host = parse_git_url("https://github.com/user/soli-math.git").unwrap();
        match host {
            GitHost::GitHub { owner, repo } => {
                assert_eq!(owner, "user");
                assert_eq!(repo, "soli-math");
            }
            _ => panic!("Expected GitHub host"),
        }
    }

    #[test]
    fn test_parse_gitlab_url() {
        let host = parse_git_url("https://gitlab.com/group/project").unwrap();
        match host {
            GitHost::GitLab { owner, repo } => {
                assert_eq!(owner, "group");
                assert_eq!(repo, "project");
            }
            _ => panic!("Expected GitLab host"),
        }
    }

    #[test]
    fn test_unsupported_host() {
        let result = parse_git_url("https://bitbucket.org/user/repo");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Unsupported git host"));
    }

    #[test]
    fn test_archive_url_github() {
        let host = GitHost::GitHub {
            owner: "user".to_string(),
            repo: "repo".to_string(),
        };
        let url = archive_url(&host, "abc123");
        assert_eq!(url, "https://github.com/user/repo/archive/abc123.tar.gz");
    }

    fn package_tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("soli.toml"), "[package]\nname = \"m\"\n").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/lib.sl"), "def f { 1 }\n").unwrap();
        dir
    }

    #[test]
    fn integrity_is_recorded_on_first_use() {
        let tree = package_tree();
        let mut lock = LockFile::default();
        verify_or_record_integrity("math", "abc123", tree.path(), &mut lock, true).unwrap();
        let recorded = lock.integrity_for("math", "abc123").unwrap().to_string();
        assert_eq!(recorded, tree_hash::hash_tree(tree.path()).unwrap());
        // A second pass against the recorded hash succeeds.
        verify_or_record_integrity("math", "abc123", tree.path(), &mut lock, false).unwrap();
    }

    #[test]
    fn integrity_mismatch_on_cached_tree_is_refused_and_kept() {
        let tree = package_tree();
        let mut lock = LockFile::default();
        verify_or_record_integrity("math", "abc123", tree.path(), &mut lock, false).unwrap();
        let expected = lock.integrity_for("math", "abc123").unwrap().to_string();

        fs::write(tree.path().join("src/lib.sl"), "def f { 2 }\n").unwrap();
        let actual = tree_hash::hash_tree(tree.path()).unwrap();
        let err = verify_or_record_integrity("math", "abc123", tree.path(), &mut lock, false)
            .unwrap_err();
        assert!(err.contains("'math'"), "{}", err);
        assert!(err.contains(&expected), "{}", err);
        assert!(err.contains(&actual), "{}", err);
        assert!(tree.path().exists(), "a pre-existing cache is not deleted");
        // The recorded hash is not overwritten by the mismatching one.
        assert_eq!(
            lock.integrity_for("math", "abc123"),
            Some(expected.as_str())
        );
    }

    #[test]
    fn integrity_mismatch_on_fresh_download_discards_it() {
        let parent = tempfile::tempdir().unwrap();
        let cache_path = parent.path().join("math-abc123");
        fs::create_dir_all(&cache_path).unwrap();
        fs::write(cache_path.join("lib.sl"), "tampered").unwrap();

        let mut lock = LockFile::default();
        lock.set_integrity(
            "math",
            "abc123",
            "sha256-0000000000000000000000000000000000000000000000000000000000000000",
        );
        let err =
            verify_or_record_integrity("math", "abc123", &cache_path, &mut lock, true).unwrap_err();
        assert!(
            err.contains("Integrity check failed for module 'math'"),
            "{}",
            err
        );
        assert!(
            !cache_path.exists(),
            "a mismatching fresh download is removed"
        );
    }

    #[test]
    fn integrity_for_another_revision_does_not_apply() {
        let tree = package_tree();
        let mut lock = LockFile::default();
        lock.set_integrity(
            "math",
            "oldrev",
            "sha256-0000000000000000000000000000000000000000000000000000000000000000",
        );
        verify_or_record_integrity("math", "newrev", tree.path(), &mut lock, false).unwrap();
        assert_eq!(
            lock.integrity_for("math", "newrev").map(str::to_string),
            Some(tree_hash::hash_tree(tree.path()).unwrap())
        );
    }

    #[test]
    fn test_cache_dir() {
        let dir = cache_dir();
        // Compare components, not a `/`-joined string: the separator is `\` on Windows.
        assert!(dir.ends_with(Path::new(".soli").join("packages")));
    }
}
