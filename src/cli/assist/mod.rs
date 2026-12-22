//! Local, versioned interfaces for development tools.
use serde_json::{json, Value};
use std::path::Path;
mod bisect;
mod calibration;
mod dashboard;
mod fix;
mod git;
mod history;
mod hooks;
mod impact;
mod inspect;
mod junit;
mod model;
mod mutation;
mod plan;
mod profiles;
mod reports;
mod review;
mod route;
mod sarif;
mod security;
mod symbol;
mod test_map;
mod verify;
mod watch;
pub(super) use test_map::affected_tests;

type Result<T> = std::result::Result<T, &'static str>;

// IO errors may contain absolute paths, credentials or application output.
// Keep only stable, actionable categories at the machine interface.
fn redact<E>(reason: &'static str) -> impl FnOnce(E) -> &'static str {
    move |_| reason
}

fn parse_budget_ms(text: &str) -> Result<u64> {
    let invalid = "invalid_budget";
    let (digits, scale) = [("ms", 1), ("s", 1000), ("m", 60_000), ("h", 3_600_000)]
        .into_iter()
        .find_map(|(unit, scale)| text.strip_suffix(unit).map(|d| (d, scale)))
        .ok_or(invalid)?;
    digits
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && digits.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|n| n.checked_mul(scale))
        .ok_or(invalid)
}

pub fn dispatch() {
    if !matches!(
        std::env::args_os()
            .nth(1)
            .as_deref()
            .and_then(|s| s.to_str()),
        Some(
            "test"
                | "ci"
                | "hooks"
                | "inspect"
                | "impact"
                | "verify"
                | "doctor"
                | "context"
                | "explain"
        )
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
    if cmd == "test" && !rest.iter().any(|a| a == "--mutation") {
        return;
    }
    let mut machine = rest.iter().any(|a| a == "--json");
    let mut args: Vec<_> = rest
        .iter()
        .filter(|a| *a != "--json")
        .map(String::as_str)
        .collect();
    let mut sarif_output = false;
    let mut junit_output = false;
    let mut bad_format = false;
    if cmd == "ci" {
        if let Some(i) = args
            .iter()
            .position(|a| *a == "--format" || a.starts_with("--format="))
        {
            let flag = args.remove(i);
            let format = flag
                .strip_prefix("--format=")
                .or_else(|| (i < args.len()).then(|| args.remove(i)));
            match format {
                Some("junit") if !machine => junit_output = true,
                Some("sarif") if !machine => sarif_output = true,
                Some("json") => machine = true,
                _ => bad_format = true,
            }
        }
    }
    let mut report_dir = None;
    if cmd == "ci" {
        if let Some(i) = args
            .iter()
            .position(|a| *a == "--report-dir" || a.starts_with("--report-dir="))
        {
            let flag = args.remove(i);
            let dir = flag
                .strip_prefix("--report-dir=")
                .or_else(|| (i < args.len()).then(|| args.remove(i)));
            match dir {
                Some(path) if !path.is_empty() && !path.starts_with('-') => {
                    report_dir = Some(Path::new(path))
                }
                _ => bad_format = true,
            }
        }
    }
    let watching = cmd == "ci" && args.contains(&"--watch");
    let planning = cmd == "ci" && args.contains(&"--plan");
    let diff = cmd == "ci" && args.contains(&"--diff");
    let start = std::time::Instant::now();
    let result = match cmd.as_str() {
        "test" => mutation::run(&args, machine),
        "ci" if bad_format
            || ((sarif_output || junit_output || report_dir.is_some())
                && (planning || diff || args.contains(&"--dry-run"))) =>
        {
            Err("invalid_format")
        }
        "ci" if args.contains(&"--calibrate") => {
            if sarif_output || junit_output || report_dir.is_some() {
                Err("invalid_format")
            } else {
                calibration::run(&args, machine, start)
            }
        }
        "ci" if planning
            && (watching || args.contains(&"--bisect") || args.contains(&"--replay")) =>
        {
            Err("invalid_arguments")
        }
        "ci" if args.contains(&"--replay") => {
            if sarif_output || junit_output || report_dir.is_some() {
                Err("invalid_arguments")
            } else {
                bisect::replay::run(&args)
            }
        }
        "ci" if args.contains(&"--bisect") => {
            if sarif_output || junit_output || report_dir.is_some() {
                Err("invalid_format")
            } else {
                bisect::run(&args)
            }
        }
        "ci" if args.contains(&"--history") => {
            if args != ["--history"] || sarif_output || junit_output || report_dir.is_some() {
                Err("invalid_arguments")
            } else {
                history::read()
            }
        }
        "ci" if watching
            && (sarif_output || junit_output || diff || args.contains(&"--dry-run")) =>
        {
            Err("invalid_format")
        }
        "ci" if watching => {
            if let Some(index) = args.iter().position(|a| *a == "--watch") {
                args.remove(index);
            }
            let dashboard = args.iter().position(|a| *a == "--dashboard");
            if let Some(index) = dashboard {
                args.remove(index);
            }
            watch::run(&args, machine, report_dir, dashboard.is_some())
        }
        "ci" | "verify" => verify::run(&args, start, cmd == "ci", junit_output, report_dir, None),
        "hooks" => hooks::run(&args),
        "inspect" => inspect::run(&args),
        "impact" => impact::run(&args),
        "context" => review::context(&args),
        "doctor" if args == ["--ai"] => review::doctor(),
        "explain" if machine => match args.as_slice() {
            [code] => explain(code, None),
            [code, "--file", path] => explain(code, Some(path)),
            _ => Err("expected_code"),
        },
        _ => return,
    };
    let mut report=result.unwrap_or_else(|reason|json!({"schema":1,"status":"incomplete","exit":2,"reason":reason,"steps":[],"diagnostics":[],"omitted":[]}));
    let mut xml = None;
    if let Some(dir) = report_dir.filter(|_| report["scope"] == "ci") {
        match reports::publish(dir, &mut report) {
            Ok(text) => xml = Some(text),
            Err(reason) => {
                report["status"] = json!("incomplete");
                report["exit"] = json!(2);
                report["reason"] = json!(reason);
            }
        }
    }
    if junit_output {
        print!("{}", xml.unwrap_or_else(|| junit::render(&report)));
    } else if sarif_output {
        println!("{}", sarif::render(&report));
    } else if matches!(
        report["scope"].as_str(),
        Some("ci_plan" | "ci_plan_comparison" | "ci_plan_recommendation")
    ) {
        if let Err(error) = plan::display(&report, machine) {
            if error.kind() != std::io::ErrorKind::BrokenPipe {
                eprintln!("Failed to write CI plan");
                std::process::exit(2);
            }
        }
    } else if machine {
        println!("{report}");
    } else if matches!(report["scope"].as_str(), Some("ci_bisect" | "ci_replay")) {
        bisect::display(&report);
    } else if matches!(
        report["scope"].as_str(),
        Some("mutation" | "mutation_history")
    ) {
        mutation::display(&report);
    } else if report["scope"] == "ci_calibration" {
        calibration::display(&report);
    } else if report["scope"] == "ci_history" {
        history::display(&report);
    } else if diff {
        if let Some(patch) = report["diff"].as_str() {
            print!("{patch}");
        } else {
            eprintln!("{report:#}");
        }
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
    snapshot_selected(dest, sources_only, None)
}

fn snapshot_selected(
    dest: &Path,
    sources_only: bool,
    selected: Option<&std::collections::HashSet<&Path>>,
) -> Result<Vec<String>> {
    let root = std::env::current_dir().map_err(redact("missing_project"))?;
    snapshot_from(&root, dest, sources_only, selected)
}

fn snapshot_from(
    root: &Path,
    dest: &Path,
    sources_only: bool,
    selected: Option<&std::collections::HashSet<&Path>>,
) -> Result<Vec<String>> {
    snapshot_where(root, dest, sources_only, |path| {
        selected.is_none_or(|paths| paths.contains(path))
    })
}

fn snapshot_where(
    root: &Path,
    dest: &Path,
    sources_only: bool,
    include: impl Fn(&Path) -> bool,
) -> Result<Vec<String>> {
    if dest.starts_with(root) {
        return Err("temporary_directory_inside_project");
    }
    std::fs::create_dir_all(dest).map_err(redact("snapshot_failed"))?;
    let mut files = vec![];
    for item in walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| allowed(e.path().strip_prefix(root).unwrap_or(e.path())))
    {
        let e = item.map_err(redact("unreadable_file"))?;
        let rel = e
            .path()
            .strip_prefix(root)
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
        if !include(rel) {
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

fn source_path(file: &str) -> Result<&str> {
    let file = file.strip_prefix("./").unwrap_or(file);
    if file.is_empty()
        || file.starts_with('-')
        || Path::new(file).is_absolute()
        || !allowed(Path::new(file))
    {
        return Err("invalid_path");
    }
    Ok(file)
}

fn current_graph(required: Option<&str>) -> Result<(solilang::graph::ProjectGraph, Vec<String>)> {
    graph_with_programs(required, &mut |_, _, _| {})
}

fn graph_with_programs(
    required: Option<&str>,
    on_program: &mut dyn FnMut(&str, &str, &solilang::ast::Program),
) -> Result<(solilang::graph::ProjectGraph, Vec<String>)> {
    local_graph(required, on_program, &mut |_, _| {})
}

fn local_graph(
    required: Option<&str>,
    on_program: &mut dyn FnMut(&str, &str, &solilang::ast::Program),
    on_route: &mut dyn FnMut(&solilang::graph::RouteRef, usize),
) -> Result<(solilang::graph::ProjectGraph, Vec<String>)> {
    let root = std::env::current_dir().map_err(redact("missing_project"))?;
    graph_at(&root, required, on_program, on_route)
}

fn graph_at(
    root: &Path,
    required: Option<&str>,
    on_program: &mut dyn FnMut(&str, &str, &solilang::ast::Program),
    on_route: &mut dyn FnMut(&solilang::graph::RouteRef, usize),
) -> Result<(solilang::graph::ProjectGraph, Vec<String>)> {
    let mut files = Vec::new();
    let mut links = Vec::new();
    let mut router = String::new();
    let mut found = required.is_none();
    for item in walkdir::WalkDir::new(root).into_iter().filter_entry(|e| {
        let path = e.path().strip_prefix(root).unwrap_or(e.path());
        allowed(path)
            && (e.depth() != 1 || matches!(path.to_str(), Some("app" | "lib" | "config")))
            && !(e.file_type().is_dir()
                && e.depth() > 1
                && e.file_name().to_string_lossy().starts_with('_'))
    }) {
        let entry = item.map_err(redact("unreadable_file"))?;
        let relative = entry
            .path()
            .strip_prefix(root)
            .map_err(redact("invalid_path"))?;
        let path = relative.to_str().ok_or("invalid_path")?;
        #[cfg(windows)]
        let path = &*path.replace('\\', "/");
        if entry.file_type().is_symlink() {
            links.push(path.to_owned());
        } else if entry.file_type().is_file() && impact::source(path) {
            found |= required == Some(path);
            if path == "config/routes.sl" {
                router = std::fs::read_to_string(entry.path()).map_err(redact("invalid_source"))?;
            }
            files.push(entry.into_path());
        }
    }
    if !found {
        return Err("source_not_found");
    }
    links.sort();
    let graph = solilang::graph::builder::build_graph_from_files(
        root,
        files,
        &review::routes_with_lines(&router, on_route)?,
        on_program,
    )
    .map_err(redact("graph_failed"))?;
    Ok((graph, links))
}

fn build_graph(root: &Path) -> Result<solilang::graph::ProjectGraph> {
    let router = root.join("config/routes.sl");
    let source = if router.is_file() {
        std::fs::read_to_string(router).map_err(redact("invalid_source"))?
    } else {
        String::new()
    };
    solilang::graph::build_graph_with_routes(root, &review::routes(&source)?, &mut |_, _| {})
        .map_err(redact("graph_failed"))
}
