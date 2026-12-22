use super::*;
use solilang::desktop::db::{self, DbOptions};
use std::{
    env, fs,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
extern "C" fn interrupt(_: i32) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

fn git(args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(redact("git_unavailable"))?;
    if !out.status.success() {
        return Err("git_unavailable");
    }
    String::from_utf8(out.stdout).map_err(redact("invalid_path"))
}

fn changes(base: Option<&str>) -> Result<Vec<Value>> {
    let mut result = vec![];
    let head = git(&["rev-parse", "--verify", "HEAD"]).ok();
    let mut ranges = vec![];
    if let Some(rev) = base {
        let hash = git(&[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ])
        .map_err(redact("missing_base"))?;
        let merge = git(&["merge-base", "HEAD", hash.trim()]).map_err(redact("missing_base"))?;
        ranges.push(("base", vec![merge.trim().to_owned(), "HEAD".into()]));
    }
    let mut index = vec!["--cached".to_owned()];
    if head.is_some() {
        index.push("HEAD".into())
    }
    ranges.push(("index", index));
    ranges.push(("worktree", vec![]));
    for (area, range) in ranges {
        let mut args = vec![
            "diff",
            "--relative",
            "--name-status",
            "--no-ext-diff",
            "--find-renames",
            "-z",
        ];
        args.extend(range.iter().map(String::as_str));
        args.extend(["--", "."]);
        let diff = git(&args)?;
        let mut entries = diff.split_terminator('\0');
        while let Some(kind) = entries.next() {
            let first = entries.next().ok_or("invalid_diff")?;
            let (old, file) = if kind.starts_with(['R', 'C']) {
                (Some(first), entries.next().ok_or("invalid_diff")?)
            } else {
                (None, first)
            };
            if allowed(Path::new(file)) || old.is_some_and(|p| allowed(Path::new(p))) {
                result.push(json!({"area":area,"kind":kind,"file":file,"from":old}));
            }
        }
    }
    let untracked = git(&[
        "ls-files",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
        ".",
    ])?;
    for file in untracked
        .split_terminator('\0')
        .filter(|f| allowed(Path::new(f)))
    {
        result.push(json!({"area":"untracked","kind":"?","file":file}));
    }
    Ok(result)
}

fn database(root: &Path) -> Result<db::DbHandle> {
    let binary = env::var_os("SOLI_TEST_SOLIDB")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            env::split_paths(&env::var_os("PATH")?)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(format!("solidb{}", env::consts::EXE_SUFFIX)))
                .find(|p| p.is_file())
        })
        .and_then(|p| p.canonicalize().ok())
        .ok_or("test_database_unavailable")?;
    db::start(&DbOptions::new(
        binary,
        root.join("data"),
        root.join("state"),
    ))
    .map_err(redact("test_database_unavailable"))
}

fn execute(mut cmd: Command) -> Result<(bool, String)> {
    if INTERRUPTED.load(Ordering::Relaxed) {
        return Err("interrupted");
    }
    let mut out = tempfile::tempfile().map_err(redact("capture_failed"))?;
    cmd.stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(out.try_clone().map_err(redact("capture_failed"))?);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd.spawn().map_err(redact("tool_unavailable"))?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(redact("wait_failed"))? {
            if !matches!(status.code(), Some(0 | 1)) {
                return Err("tool_failed");
            }
            use std::io::{Read, Seek};
            out.rewind().map_err(redact("capture_failed"))?;
            let mut s = String::new();
            out.take(16777217)
                .read_to_string(&mut s)
                .map_err(redact("capture_failed"))?;
            if s.len() > 16777216 {
                return Err("output_limit");
            }
            return Ok((status.success(), s));
        }
        let interrupted = INTERRUPTED.load(Ordering::Relaxed);
        if interrupted || start.elapsed() > Duration::from_secs(300) {
            #[cfg(unix)]
            {
                use nix::{
                    sys::signal::{killpg, Signal},
                    unistd::Pid,
                };
                // ignored: the group may already have exited
                let _ = killpg(Pid::from_raw(child.id() as i32), Signal::SIGKILL);
            }
            let _ = child.kill(); // ignored: may have exited
            let _ = child.wait(); // ignored: best effort reap before reporting interruption
            return Err(if interrupted {
                "interrupted"
            } else {
                "timeout"
            });
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn step(id: &str, root: &Path, min: Option<f64>, diagnostics: &mut Vec<Value>) -> Result<Value> {
    let work = root.join("project");
    let mut cmd = Command::new(env::current_exe().map_err(redact("missing_binary"))?);
    cmd.current_dir(&work)
        .env_clear()
        .env("HOME", root)
        .env("SOLI_NO_PIN", "1")
        .env("NO_COLOR", "1");
    for key in ["PATH", "SystemRoot", "WINDIR", "LANG"] {
        if let Some(v) = env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd.arg(id);
    let mut server = None;
    match id {
        "test" => {
            let handle = database(root)?;
            fs::write(work.join(".env.test"), "SOLIDB_DATABASE=verify_spec_test\n")
                .map_err(redact("test_config_failed"))?;
            cmd.args(["--strict","--require-assertions","--jobs","1"])
                .arg(if min.is_some(){"--coverage"}else{"--no-coverage"})
                .env("SOLI_VERIFY_RUN","1").env("SOLI_REQUIRE_DB","1")
                .env("SOLI_TEST_SOLIDB_HOST",handle.host_url()).env("SOLIDB_HOST",handle.host_url())
                .env("SOLIDB_USERNAME",&handle.credentials.username).env("SOLIDB_PASSWORD",&handle.credentials.password)
                .env("SOLIDB_DATABASE","verify_spec_test").env("SOLI_DB_ADAPTER","solidb")
                .env("SOLI_PROTECT_ENV","SOLIDB_HOST,SOLIDB_DATABASE,SOLIDB_USERNAME,SOLIDB_PASSWORD,SOLI_TEST_SOLIDB_HOST,SOLI_DB_ADAPTER");
            server = Some(handle);
        }
        "fmt" => {
            cmd.args(["--check", "."]);
        }
        _ => {
            cmd.args(["--format", "json", "."]);
        }
    }
    let (ok, text) = execute(cmd)?;
    drop(server);
    let mut result = json!({"status":if ok{"passed"}else{"failed"}});
    if id == "test" {
        let raw =
            fs::read(work.join(".soli-verify-summary")).map_err(redact("test_report_missing"))?;
        let summary: Value = serde_json::from_slice(&raw).map_err(redact("invalid_test_report"))?;
        let count = summary["tests"].as_u64().ok_or("invalid_test_report")?;
        result["counts"] = summary.clone();
        result["coverage_min"] = json!(min);
        if summary["db_errors"] != 0
            || summary["pending"] != 0
            || summary["browser_skipped"] != 0
            || (count == 0 && summary["failed"] == 0)
        {
            result["status"] = json!("incomplete");
            result["reason"] = json!(if summary["db_errors"] != 0 {
                "database_error"
            } else if summary["browser_skipped"] != 0 {
                "browser_tests_skipped"
            } else if count == 0 {
                "no_tests"
            } else {
                "pending_tests"
            });
        } else if summary["empty"] != 0 || summary["assertions"] == 0 || summary["failed"] != 0 {
            result["status"] = json!("failed");
        } else if let Some(n) = min {
            match summary["coverage"].as_f64() {
                None => {
                    result["status"] = json!("incomplete");
                    result["reason"] = json!("coverage_unavailable");
                }
                Some(p) if p < n => {
                    result["status"] = json!("failed");
                    result["reason"] = json!("coverage_below_minimum");
                }
                _ => {}
            }
        }
    } else if id == "fmt" {
        for file in text
            .lines()
            .filter_map(|l| l.strip_prefix("would reformat: "))
        {
            diagnostics.push(json!({"code":"format","file":file.trim_start_matches("./")}));
        }
    } else {
        let data: Value = serde_json::from_str(&text).map_err(redact("invalid_tool_report"))?;
        let key = if id == "lint" {
            "files_linted"
        } else {
            "files_checked"
        };
        result["files"] = data[key].clone();
        if data[key].as_u64().unwrap_or_default() == 0 {
            result["status"] = json!("incomplete");
            result["reason"] = json!("no_sources");
        }
        for d in data["diagnostics"]
            .as_array()
            .ok_or("invalid_tool_report")?
        {
            let file = d["file"].as_str().unwrap_or("").trim_start_matches("./");
            let line = d["line"].as_u64().unwrap_or_default();
            let symbol = fs::read_to_string(work.join(file)).ok().and_then(|s| {
                s.lines()
                    .take(line as usize)
                    .filter_map(|l| {
                        l.trim()
                            .strip_prefix("def ")
                            .or_else(|| l.trim().strip_prefix("class "))
                    })
                    .filter_map(|s| s.split([' ', '(']).next())
                    .last()
                    .map(str::to_owned)
            });
            diagnostics.push(json!({"file":file,"line":line,"column":d["column"],"range":d["range"],"related":d["related"],"code":d["code"],"severity":d["severity"],"symbol":symbol}));
        }
    }
    Ok(result)
}

pub fn run(mut args: &[&str], start: Instant) -> Result<Value> {
    let (mut changed, mut base, mut baseline, mut min) = (false, None, None, None);
    while !args.is_empty() {
        match args {
            ["--changed", tail @ ..] => {
                changed = true;
                args = tail;
            }
            ["--base", rev, tail @ ..] => {
                base = Some(*rev);
                changed = true;
                args = tail;
            }
            ["--baseline", path, tail @ ..] => {
                baseline = Some(*path);
                args = tail;
            }
            ["--coverage-min", n, tail @ ..] => {
                min = Some(
                    n.parse::<f64>()
                        .ok()
                        .filter(|n| (0.0..=100.0).contains(n))
                        .ok_or("invalid_threshold")?,
                );
                args = tail;
            }
            _ => return Err("invalid_arguments"),
        }
    }
    #[cfg(unix)]
    {
        use nix::sys::signal::{signal, SigHandler, Signal};
        // SAFETY: the handler only stores to a lock-free atomic in this CLI process.
        for sig in [Signal::SIGINT, Signal::SIGTERM] {
            unsafe { signal(sig, SigHandler::Handler(interrupt)) }
                .map_err(redact("signal_setup"))?;
        }
    }
    if Path::new("soli.toml").is_file() {
        let config = fs::read_to_string("soli.toml")
            .map_err(redact("unreadable_manifest"))?
            .parse::<toml::Value>()
            .map_err(redact("invalid_manifest"))?;
        if let Some(value) = config.get("test").and_then(|t| t.get("coverage_min")) {
            let threshold = value
                .as_float()
                .or_else(|| value.as_integer().map(|n| n as f64))
                .filter(|n| (0.0..=100.0).contains(n))
                .ok_or("invalid_threshold")?;
            min = Some(threshold.max(min.unwrap_or_default()));
        }
    }
    let changes = if changed { changes(base)? } else { vec![] };
    let mut known = if let Some(path) = baseline {
        let old: Value =
            serde_json::from_slice(&fs::read(path).map_err(redact("missing_baseline"))?)
                .map_err(redact("invalid_baseline"))?;
        if old["schema"] != 1 {
            return Err("invalid_baseline");
        }
        old["diagnostics"]
            .as_array()
            .ok_or("invalid_baseline")?
            .clone()
    } else {
        vec![]
    };
    let mut steps = vec![];
    let mut diagnostics = vec![];
    let mut omitted = vec![];
    let mut exit = 0;
    let clean = changed && changes.is_empty();
    if !clean {
        let tmp = tempfile::tempdir().map_err(redact("no_tempdir"))?;
        let work = tmp.path().join("project");
        let files = snapshot(&work, false)?;
        omitted.extend(left_out()?);
        for file in &files {
            let source = fs::read_to_string(work.join(file)).map_err(redact("invalid_source"))?;
            for (i, line) in source.lines().enumerate() {
                if line.contains("soli: off")
                    || line.contains("lint:disable")
                    || line.contains("coverage: off")
                {
                    omitted.push(json!({"file":file,"line":i+1,"reason":"suppression"}));
                }
            }
        }
        for id in ["fmt", "lint", "check", "test"] {
            let then = Instant::now();
            let mut item = if INTERRUPTED.load(Ordering::Relaxed) {
                json!({"status":"incomplete","reason":"interrupted"})
            } else if id == "test"
                && !files.iter().any(|f| {
                    (f.starts_with("tests/") && f.ends_with(".sl"))
                        || (f.starts_with("app/features/") && f.ends_with("_spec.sl"))
                })
            {
                json!({"status":"incomplete","reason":"no_tests"})
            } else {
                step(id, tmp.path(), min, &mut diagnostics)
                    .unwrap_or_else(|e| json!({"status":"incomplete","reason":e}))
            };
            item["id"] = json!(id);
            item["required"] = json!(true);
            item["elapsed_ms"] = json!(then.elapsed().as_millis());
            if item["status"] == "incomplete" {
                exit = 2
            } else if item["status"] == "failed" {
                exit = exit.max(1)
            }
            steps.push(item);
        }
    }
    for d in &mut diagnostics {
        let hit = known.iter().position(|k| {
            ["file", "code", "symbol"]
                .iter()
                .all(|key| k[*key] == d[*key])
        });
        if let Some(i) = hit {
            known.swap_remove(i);
        }
        d["existing"] = json!(hit.is_some());
    }
    Ok(
        json!({"schema":1,"exit":exit,"status":match exit{2=>"incomplete",1=>"failed",_ if clean=>"unchanged",_=>"verified"},
        "scope":if changed{"changed"}else{"all"},"selection":if clean{"none"}else{"full"},"changes":changes,
        "build":{"version":env!("CARGO_PKG_VERSION"),"commit":env!("SOLI_REVISION"),"tree":env!("SOLI_TREE"),"sha256":env!("SOLI_SOURCE_SHA256")},
        "elapsed_ms":start.elapsed().as_millis(),"steps":steps,"diagnostics":diagnostics,"omitted":omitted}),
    )
}
