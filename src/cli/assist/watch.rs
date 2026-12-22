//! Poll the same source tree that CI snapshots. Each pass still runs its
//! checks in fresh subprocesses and gets its own project copy and database.
use super::*;
use std::{
    collections::BTreeMap,
    io::Write,
    path::PathBuf,
    time::{Duration, Instant, SystemTime},
};

pub(super) type Files = BTreeMap<PathBuf, (Option<SystemTime>, u64)>;

pub(super) fn sources() -> Result<Files> {
    let root = std::env::current_dir().map_err(redact("missing_project"))?;
    let mut files = Files::new();
    for entry in walkdir::WalkDir::new(&root)
        .into_iter()
        .filter_entry(|e| allowed(e.path().strip_prefix(&root).unwrap_or(e.path())))
    {
        let entry = entry.map_err(redact("unreadable_file"))?;
        if entry.file_type().is_dir() {
            continue;
        }
        let path = entry.path();
        if !matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("sl" | "sli" | "slv")
        ) && !matches!(
            path.file_name().and_then(|s| s.to_str()),
            Some("soli.toml" | "soli.lock")
        ) {
            continue;
        }
        // An editor can replace a file between directory listing and stat.
        if let Ok(meta) = entry.metadata() {
            files.insert(entry.into_path(), (meta.modified().ok(), meta.len()));
        }
    }
    Ok(files)
}

pub(super) struct Watcher {
    files: Files,
    pub(super) trends: Option<Value>,
    pub(super) dashboard: Option<dashboard::Dashboard>,
}

impl Watcher {
    // When --fix writes files, the corrected checkout is the input we check.
    pub(super) fn refresh(&mut self) -> Result<()> {
        self.files = sources()?;
        Ok(())
    }
}

pub(super) fn wait<T: Eq>(before: &mut T, scan: impl Fn() -> Result<T>) -> Result<()> {
    while !verify::interrupted() {
        std::thread::sleep(Duration::from_millis(350));
        let mut next = scan()?;
        if next == *before {
            continue;
        }
        // Coalesce a burst of saves and editor rename operations.
        while !verify::interrupted() {
            std::thread::sleep(Duration::from_millis(150));
            let current = scan()?;
            if current == next {
                break;
            }
            next = current;
        }
        if next != *before {
            *before = next;
            break;
        }
    }
    Ok(())
}

fn display(report: &Value) {
    println!(
        "Soli CI  {}  ({} ms)",
        report["status"].as_str().unwrap_or("incomplete"),
        report["elapsed_ms"].as_u64().unwrap_or_default()
    );
    if let Some(name) = report["profile"].as_str() {
        println!("  Profile  {name}");
    }
    if let Some(reason) = report["reason"].as_str() {
        println!("  {reason}");
    }
    for fix in report["fixes"].as_array().into_iter().flatten() {
        let path = fix["file"].as_str().unwrap_or_default().escape_debug();
        println!("  {path}  {}", fix["status"].as_str().unwrap_or_default());
    }
    for step in report["steps"].as_array().into_iter().flatten() {
        let id = step["id"].as_str().unwrap_or_default();
        let status = step["status"].as_str().unwrap_or_default();
        print!("  {id}  {status}");
        if let Some(reason) = step["reason"].as_str() {
            print!("  {reason}");
        }
        if let Some(score) = step["score"].as_f64() {
            print!(
                "  {score:.2}% ({} killed, {} survived)",
                step["killed"], step["survived"]
            );
        }
        if let Some(count) = step["counts"]["tests"].as_u64() {
            print!(
                "  ({count} tests, {} selection)",
                report["selection"].as_str().unwrap_or("full")
            );
        }
        println!();
    }
    for item in report["diagnostics"].as_array().into_iter().flatten() {
        let path = item["file"].as_str().unwrap_or_default().escape_debug();
        let code = item["code"].as_str().unwrap_or_default().escape_debug();
        let line = item["line"]
            .as_u64()
            .map(|n| format!(":{n}"))
            .unwrap_or_default();
        println!("  {path}{line}  {code}");
    }
}

pub(super) fn run(
    args: &[&str],
    machine: bool,
    report_dir: Option<&Path>,
    dashboard: bool,
) -> Result<Value> {
    let mut watcher = Watcher {
        files: sources()?,
        trends: None,
        dashboard: dashboard.then(dashboard::Dashboard::start).transpose()?,
    };
    loop {
        if let Some(board) = &watcher.dashboard {
            board.begin();
        }
        if !machine {
            eprintln!("Running Soli CI…");
        }
        let mut report = match verify::run(
            args,
            Instant::now(),
            true,
            false,
            report_dir,
            Some(&mut watcher),
        ) {
            Ok(report) => report,
            Err(
                reason @ ("invalid_manifest"
                | "invalid_ci_profile"
                | "invalid_ci_mutation"
                | "unreadable_manifest"
                | "linked_source"
                | "invalid_source"
                | "unreadable_file"
                | "snapshot_failed"),
            ) => {
                json!({"schema":1,"scope":"ci","status":"incomplete","exit":2,"reason":reason,"steps":[],"diagnostics":[],"omitted":[]})
            }
            Err(reason) => return Err(reason),
        };
        if let Some(board) = &watcher.dashboard {
            board.finish(&report, watcher.trends.take());
            if report_dir.is_none() {
                reports::strip_cases(&mut report);
            }
        }
        if let Some(dir) = report_dir {
            reports::publish(dir, &mut report)?;
        }
        if machine {
            println!("{report}");
        } else {
            display(&report);
            eprintln!("Watching for changes (Ctrl-C to stop)");
        }
        std::io::stdout().flush().map_err(redact("output_failed"))?;
        wait(&mut watcher.files, sources)?;
        if verify::interrupted() {
            std::process::exit(130);
        }
    }
}
