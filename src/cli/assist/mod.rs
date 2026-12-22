//! Local, versioned interfaces for development tools.
use serde_json::{json, Value};
use std::path::Path;
mod review;
mod verify;

type Result<T> = std::result::Result<T, &'static str>;

// IO errors may contain absolute paths, credentials or application output.
// Keep only stable, actionable categories at the machine interface.
fn redact<E>(reason: &'static str) -> impl FnOnce(E) -> &'static str {
    move |_| reason
}

pub fn dispatch() {
    if !matches!(
        std::env::args_os()
            .nth(1)
            .as_deref()
            .and_then(|s| s.to_str()),
        Some("verify" | "doctor" | "context" | "explain")
    ) {
        return;
    }
    let args: Vec<_> = std::env::args_os()
        .skip(1)
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let Some((cmd, rest)) = args.split_first() else {
        return;
    };
    let machine = rest.iter().any(|a| a == "--json");
    let args: Vec<_> = rest
        .iter()
        .filter(|a| *a != "--json")
        .map(String::as_str)
        .collect();
    let start = std::time::Instant::now();
    let result = match cmd.as_str() {
        "verify" => verify::run(&args, start),
        "context" => review::context(&args),
        "doctor" if args == ["--ai"] => review::doctor(),
        "explain" if machine => match args.as_slice() {
            [code] => explain(code, None),
            [code, "--file", path] => explain(code, Some(path)),
            _ => Err("expected_code"),
        },
        _ => return,
    };
    let report=result.unwrap_or_else(|reason|json!({"schema":1,"status":"incomplete","exit":2,"reason":reason,"steps":[],"diagnostics":[],"omitted":[]}));
    if machine {
        println!("{report}");
    } else {
        println!("{report:#}");
    }
    std::process::exit(report["exit"].as_i64().unwrap_or(2) as i32);
}

// The folder names count at the root only: `app/models/vendor/` is code.
fn allowed(path: &Path) -> bool {
    !path.components().enumerate().any(|(depth, c)| {
        let name = c.as_os_str().to_string_lossy().to_ascii_lowercase();
        name.starts_with('.')
            || name == "node_modules"
            || (depth == 0
                && matches!(
                    name.as_str(),
                    "target"
                        | "vendor"
                        | "coverage"
                        | "storage"
                        | "log"
                        | "logs"
                        | "tmp"
                        | "secrets"
                        | "credentials"
                        | "db-data"
                ))
            || [
                ".pem", ".key", ".log", ".sqlite", ".sqlite3", ".db", ".env", ".p12",
            ]
            .iter()
            .any(|suffix| name.ends_with(suffix))
    })
}

// The sources `snapshot` leaves out, for the report to name.
fn left_out() -> Result<Vec<Value>> {
    let root = std::env::current_dir().map_err(redact("missing_project"))?;
    let mut files = vec![];
    for item in walkdir::WalkDir::new(&root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            e.depth() == 0 || !(name.starts_with('.') || name == "node_modules")
        })
    {
        let e = item.map_err(redact("unreadable_file"))?;
        let rel = e
            .path()
            .strip_prefix(&root)
            .map_err(redact("invalid_path"))?;
        let source = matches!(
            rel.extension().and_then(|s| s.to_str()),
            Some("sl" | "slv" | "sli")
        );
        if source && e.file_type().is_file() && !allowed(rel) {
            let file = rel.to_string_lossy().replace('\\', "/");
            files.push(json!({"file":file,"reason":"excluded_directory"}));
        }
    }
    Ok(files)
}

// A fresh copy isolates normal application writes. This is not a sandbox for
// untrusted programs. Never follow links outside the project.
fn snapshot(dest: &Path, sources_only: bool) -> Result<Vec<String>> {
    let root = std::env::current_dir().map_err(redact("missing_project"))?;
    if dest.starts_with(&root) {
        return Err("temporary_directory_inside_project");
    }
    std::fs::create_dir_all(dest).map_err(redact("snapshot_failed"))?;
    let mut files = vec![];
    for item in walkdir::WalkDir::new(&root)
        .into_iter()
        .filter_entry(|e| allowed(e.path().strip_prefix(&root).unwrap_or(e.path())))
    {
        let e = item.map_err(redact("unreadable_file"))?;
        let rel = e
            .path()
            .strip_prefix(&root)
            .map_err(redact("invalid_path"))?;
        let source = matches!(
            rel.extension().and_then(|s| s.to_str()),
            Some("sl" | "slv" | "sli")
        );
        if e.file_type().is_symlink() {
            if source || e.path().is_dir() {
                return Err("linked_source");
            }
            continue;
        }
        if !e.file_type().is_file() || (sources_only && !source) {
            continue;
        }
        let to = dest.join(rel);
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir).map_err(redact("snapshot_failed"))?;
        }
        std::fs::copy(e.path(), to).map_err(redact("snapshot_failed"))?;
        if source {
            files.push(rel.to_str().ok_or("invalid_path")?.replace('\\', "/"));
        }
    }
    files.sort();
    Ok(files)
}

fn explain(query: &str, path: Option<&str>) -> Result<Value> {
    use solilang::error::codes;
    let text = codes::explain(query).map_err(redact("unknown_code"))?;
    let code = codes::lookup(query);
    let id = code.map_or(query, |c| c.code);
    let mut locations = vec![];
    if let Some(file) = path {
        let path = Path::new(file);
        if path.is_absolute() || !allowed(path) {
            return Err("invalid_file");
        }
        let tmp = tempfile::tempdir().map_err(redact("no_tempdir"))?;
        let root = tmp.path().join("source");
        let files = snapshot(&root, true)?;
        if !files.iter().any(|f| Path::new(f) == path) {
            return Err("invalid_file");
        }
        let project = solilang::check::project(std::slice::from_ref(&root));
        let target = root.join(path);
        let report = if file.ends_with(".slv") {
            solilang::check::check_view(&target, &project, None)
        } else {
            solilang::check::check_file(&target, &project, None)
        }
        .map_err(redact("check_failed"))?;
        for d in report.diagnostics() {
            let mut j = d.to_json(&report.sources);
            if j["code"] == id {
                if let Some(labels) = j["related"].as_array_mut() {
                    for label in labels {
                        if let Some(name) = label["file"].as_str() {
                            label["file"] = json!(Path::new(name)
                                .strip_prefix(&root)
                                .unwrap_or(Path::new(name)));
                        }
                    }
                }
                locations.push(json!({"file":file,"line":j["line"],"column":j["column"],"range":j["range"],"related":j["related"]}));
            }
        }
    }
    Ok(
        json!({"schema":1,"code":id,"name":code.map(|c|c.name),"title":code.map(|c|c.title),"explanation":text,"locations":locations,"status":"ok","exit":0}),
    )
}
