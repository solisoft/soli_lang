//! `soli publish`: what of a project goes into a package, and to whom.
//!
//! A published version cannot be taken back, so a file is left out when in
//! doubt, and what goes and what stays is printed.

use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};

use solilang::module::credentials::{load_credentials, Credentials};
use solilang::module::registry::{self, DEFAULT_REGISTRY};
use solilang::module::{is_safe_package_segment, Package};

pub fn run_publish(registry: Option<&str>) {
    if let Err(e) = publish(registry) {
        eprintln!("  \x1b[31mError:\x1b[0m {}", e);
        process::exit(1);
    }
}

fn publish(registry: Option<&str>) -> Result<(), String> {
    let toml_path = Package::find(Path::new("."))
        .ok_or("No soli.toml found. Run 'soli init' first.".to_string())?;
    let pkg = Package::load(&toml_path).map_err(|e| format!("Failed to load soli.toml: {e}"))?;
    for (field, value) in [("name", &pkg.name), ("version", &pkg.version)] {
        if value.is_empty() {
            return Err(format!("package.{field} is required in soli.toml"));
        }
        if !is_safe_package_segment(value) {
            return Err(format!(
                "package.{field} {value:?} in soli.toml: only letters, digits, `_`, `-`, `.` and \
                 `+` are allowed"
            ));
        }
    }

    let creds = load_credentials().ok_or("Not logged in. Run 'soli login' first.".to_string())?;
    let creds = Credentials {
        url: if creds.url.is_empty() {
            DEFAULT_REGISTRY.to_string()
        } else {
            creds.url
        },
        token: creds.token,
    };
    let registry_url = registry.unwrap_or(&creds.url).trim_end_matches('/');
    let token = creds.token_for(registry_url)?;

    let project_dir = match toml_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };

    println!();
    println!("  \x1b[1mPackaging {}@{}...\x1b[0m", pkg.name, pkg.version);
    let contents = Contents::of(project_dir)?;
    for file in &contents.files {
        println!("    {}", file.display());
    }
    for (file, reason) in &contents.left_out {
        println!("    \x1b[33mleft out\x1b[0m {} ({reason})", file.display());
    }

    // A folder of our own: the name of the archive can be guessed.
    let folder = tempfile::Builder::new()
        .prefix("soli-publish-")
        .tempdir()
        .map_err(|e| format!("Failed to create tarball: {e}"))?;
    let tarball = folder
        .path()
        .join(format!("{}-{}.tar.gz", pkg.name, pkg.version));
    contents.write_tarball(project_dir, &tarball)?;

    println!("  \x1b[1mPublishing to {}...\x1b[0m", registry_url);
    registry::publish_package(
        registry_url,
        token,
        &pkg.name,
        &pkg.version,
        pkg.description.as_deref().unwrap_or(""),
        &tarball,
    )?;

    println!();
    println!(
        "  \x1b[32m\x1b[1m✓\x1b[0m Published {}@{}",
        pkg.name, pkg.version
    );
    println!();
    Ok(())
}

/// Paths from the project's folder.
#[derive(Debug, Default)]
struct Contents {
    files: Vec<PathBuf>,
    left_out: Vec<(PathBuf, &'static str)>,
}

impl Contents {
    fn of(project_dir: &Path) -> Result<Self, String> {
        let mut contents = Contents::default();
        for file in candidates(project_dir)? {
            let path = project_dir.join(&file);
            let kind = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata.file_type(),
                // Removed from the folder, not yet from git's index.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
            };
            match refusal(&file, kind) {
                Some(reason) => contents.left_out.push((file, reason)),
                None => contents.files.push(file),
            }
        }
        contents.files.sort();
        contents.left_out.sort();
        if !contents.files.iter().any(|f| f == Path::new("soli.toml")) {
            return Err(
                "soli.toml would not be in the package: is this folder ignored by git?".to_string(),
            );
        }
        Ok(contents)
    }

    fn write_tarball(&self, project_dir: &Path, dest: &Path) -> Result<(), String> {
        use flate2::{write::GzEncoder, Compression};

        let failed = |e: std::io::Error| format!("Failed to create tarball: {e}");
        let file = std::fs::File::create(dest).map_err(failed)?;
        let mut archive = tar::Builder::new(GzEncoder::new(file, Compression::default()));
        archive.follow_symlinks(false);
        for file in &self.files {
            archive
                .append_path_with_name(project_dir.join(file), file)
                .map_err(|e| format!("Failed to add {} to the tarball: {e}", file.display()))?;
        }
        archive
            .into_inner()
            .and_then(|encoder| encoder.finish())
            .map_err(failed)?;
        Ok(())
    }
}

/// The files git tracks or would track; without a repository, every file.
fn candidates(project_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let absolute = project_dir
        .canonicalize()
        .map_err(|e| format!("cannot read {}: {e}", project_dir.display()))?;
    if absolute.ancestors().any(|dir| dir.join(".git").exists()) {
        return git_files(project_dir);
    }
    walkdir::WalkDir::new(&absolute)
        .into_iter()
        .filter_entry(|entry| {
            let name = entry.file_name();
            entry.depth() == 0
                || !entry.file_type().is_dir()
                || !(name == "node_modules" || name == "target" || is_hidden(name))
        })
        .filter(|entry| !matches!(entry, Ok(entry) if entry.file_type().is_dir()))
        .map(|entry| {
            let entry = entry.map_err(|e| format!("Failed to walk directory: {e}"))?;
            entry
                .path()
                .strip_prefix(&absolute)
                .map(Path::to_path_buf)
                .map_err(|e| format!("Failed to compute relative path: {e}"))
        })
        .collect()
}

/// `.gitignore` is where a project says which files are nobody else's. When git
/// cannot answer, nothing is published: a guess could upload them.
fn git_files(project_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(project_dir)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("this project uses git, and `git` cannot be run: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git cannot list the files of this project: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| "a file name of this project is not UTF-8".to_string())?;
    let mut files: Vec<PathBuf> = text.split_terminator('\0').map(PathBuf::from).collect();
    // A file in conflict is listed once per side.
    files.sort();
    files.dedup();
    Ok(files)
}

fn is_hidden(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

/// Why a file is left out, whatever git says: a key committed by mistake is
/// still a key.
fn refusal(file: &Path, kind: std::fs::FileType) -> Option<&'static str> {
    if file.iter().any(is_hidden) {
        return Some("hidden file");
    }
    if file
        .iter()
        .any(|name| name == "node_modules" || name == "target")
    {
        return Some("build output");
    }
    if kind.is_symlink() {
        return Some("symbolic link");
    }
    if !kind.is_file() {
        return Some("not a regular file");
    }
    // `credentials.sl` is code.
    if matches!(
        file.extension().and_then(|e| e.to_str()),
        Some("sl" | "slv" | "sli")
    ) {
        return None;
    }
    let name = file.file_name()?.to_string_lossy();
    if solilang::bundle::is_secret_bearing_name(&name) {
        return Some("may hold a secret");
    }
    let name = name.to_ascii_lowercase();
    let database = [".db", ".sqlite", ".sqlite3"]
        .iter()
        .any(|end| name.ends_with(end) || name.contains(&format!("{end}-")));
    if database {
        return Some("database");
    }
    let root = file.iter().next()?.to_str()?;
    let runtime = solilang::bundle::BUNDLE_EXCLUDED_ROOT_DIRS.contains(&root);
    (runtime && file.components().count() > 1).then_some("written by a running application")
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn write(root: &Path, files: &[&str]) -> std::io::Result<()> {
        for file in files {
            let path = root.join(file);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, "x")?;
        }
        Ok(())
    }

    fn packed(root: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let out = tempfile::tempdir()?;
        let tarball = out.path().join("p.tar.gz");
        Contents::of(root)?.write_tarball(root, &tarball)?;
        let file = std::fs::File::open(tarball)?;
        let mut names = Vec::new();
        for entry in tar::Archive::new(flate2::read::GzDecoder::new(file)).entries()? {
            names.push(entry?.path()?.to_string_lossy().replace('\\', "/"));
        }
        Ok(names)
    }

    const PRIVATE: &[&str] = &[
        ".env",
        ".env.production",
        ".ssh/id_rsa",
        "config/server.pem",
        "config/eui_publisher.pkcs8",
        "credentials.json",
        "db/app.sqlite3",
        "db/app.sqlite3-wal",
        "deploy.toml",
        "node_modules/x/index.js",
        "storage/attachments/1",
    ];
    const PUBLIC: &[&str] = &[
        "README.md",
        "log/writer.sl",
        "soli.toml",
        "src/credentials.sl",
        "src/main.sl",
    ];

    #[test]
    fn secrets_and_data_stay_out_of_a_package() -> TestResult {
        let app = tempfile::tempdir()?;
        write(app.path(), PRIVATE)?;
        write(app.path(), PUBLIC)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hostname", app.path().join("src/link"))?;
        assert_eq!(packed(app.path())?, PUBLIC);
        Ok(())
    }

    #[test]
    fn gitignore_is_followed_and_a_committed_key_still_left_out() -> TestResult {
        let app = tempfile::tempdir()?;
        let git = |args: &[&str]| -> TestResult {
            let done = Command::new("git")
                .arg("-C")
                .arg(app.path())
                .args(args)
                .status()?;
            assert!(done.success(), "git {args:?}");
            Ok(())
        };
        git(&["init", "-q"])?;
        write(app.path(), PRIVATE)?;
        write(app.path(), PUBLIC)?;
        write(app.path(), &["notes/private.txt", "removed.sl"])?;
        git(&["add", "-f", "config/server.pem", "removed.sl"])?;
        std::fs::remove_file(app.path().join("removed.sl"))?;
        std::fs::write(app.path().join(".gitignore"), "/notes/\n")?;
        assert_eq!(packed(app.path())?, PUBLIC);

        std::fs::write(app.path().join(".gitignore"), "*\n")?;
        let error = Contents::of(app.path()).err().unwrap_or_default();
        assert!(error.contains("soli.toml"), "{error}");
        Ok(())
    }
}
