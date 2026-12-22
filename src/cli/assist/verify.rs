use super::*;
use solilang::desktop::db::{self, DbOptions};
use std::{
    env, fs,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

pub(super) fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

#[cfg(unix)]
extern "C" fn interrupt(_: i32) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub(super) fn install_interrupt_handler() -> Result<()> {
    #[cfg(unix)]
    {
        use nix::sys::signal::{signal, SigHandler, Signal};
        // SAFETY: the handler only stores to a lock-free atomic in this CLI process.
        for sig in [Signal::SIGINT, Signal::SIGTERM] {
            unsafe { signal(sig, SigHandler::Handler(interrupt)) }
                .map_err(redact("signal_setup"))?;
        }
    }
    Ok(())
}

pub(super) fn database_binary() -> Result<std::path::PathBuf> {
    env::var_os("SOLI_TEST_SOLIDB")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            env::split_paths(&env::var_os("PATH")?)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(format!("solidb{}", env::consts::EXE_SUFFIX)))
                .find(|p| p.is_file())
        })
        .and_then(|p| p.canonicalize().ok())
        .ok_or("test_database_unavailable")
}

fn bounded(timeout: Duration, deadline: Option<Instant>) -> Result<Duration> {
    match deadline {
        Some(end) => end
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .map(|left| timeout.min(left))
            .ok_or("budget_exhausted"),
        None => Ok(timeout),
    }
}

fn database(root: &Path, deadline: Option<Instant>) -> Result<db::DbHandle> {
    let binary = database_binary()?;
    // SoliDB releases its port reservation before binding. Let one local
    // worker reach readiness before another reserves a port.
    static START: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = START.lock().map_err(redact("test_database_unavailable"))?;
    if interrupted() {
        return Err("interrupted");
    }
    let mut options = DbOptions::new(binary, root.join("data"), root.join("state"));
    options.ready_timeout = bounded(options.ready_timeout, deadline)?;
    db::start(&options).map_err(|error| {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            "budget_exhausted"
        } else {
            eprintln!("The test database did not start: {error}");
            "test_database_unavailable"
        }
    })
}

fn execute(mut cmd: Command, timeout: Duration) -> Result<(bool, String)> {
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
        if interrupted || start.elapsed() > timeout {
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

#[derive(Default)]
pub(super) struct StepOptions {
    pub cases: bool,
    pub coverage: bool,
    pub timeout: Option<Duration>,
    pub deadline: Option<Instant>,
}

pub(super) fn step(
    id: &str,
    root: &Path,
    min: Option<f64>,
    diagnostics: &mut Vec<Value>,
    plan: Option<&Value>,
    options: StepOptions,
) -> Result<Value> {
    let StepOptions {
        cases: junit,
        coverage: measure_coverage,
        timeout,
        deadline,
    } = options;
    let work = root.join("project");
    let mut cmd = Command::new(env::current_exe().map_err(redact("missing_binary"))?);
    cmd.current_dir(&work)
        .env_clear()
        .env("HOME", root)
        // Keep worker logs and scratch files in this run's disposable directory.
        .env("TMPDIR", root)
        .env("TMP", root)
        .env("TEMP", root)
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
            if let Some(plan) = plan {
                let paths = plan["test_files"].as_array().ok_or("invalid_test_plan")?;
                if paths.is_empty() {
                    return Err(if plan["summary"]["browser_specs_skipped"] != 0 {
                        "browser_tests_skipped"
                    } else {
                        "no_tests"
                    });
                }
                let manifest = root.join("selection.json");
                fs::write(&manifest, plan["test_files"].to_string())
                    .map_err(redact("test_config_failed"))?;
                cmd.env("SOLI_VERIFY_SELECTION", manifest);
            }
            if junit {
                cmd.env("SOLI_VERIFY_JUNIT", "1");
            }
            let handle = database(root, deadline)?;
            fs::write(work.join(".env.test"), "SOLIDB_DATABASE=verify_spec_test\n")
                .map_err(redact("test_config_failed"))?;
            cmd.args(["--strict","--require-assertions","--jobs","1"])
                .arg(if min.is_some() || measure_coverage {"--coverage"}else{"--no-coverage"})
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
    let timeout = bounded(timeout.unwrap_or(Duration::from_secs(300)), deadline)?;
    let (ok, text) = execute(cmd, timeout).map_err(|reason| {
        if reason == "timeout" && deadline.is_some_and(|end| Instant::now() >= end) {
            "budget_exhausted"
        } else {
            reason
        }
    })?;
    drop(server);
    let mut result = json!({"status":if ok{"passed"}else{"failed"}});
    if id == "test" {
        let raw =
            fs::read(work.join(".soli-verify-summary")).map_err(redact("test_report_missing"))?;
        let summary: Value = serde_json::from_slice(&raw).map_err(redact("invalid_test_report"))?;
        let count = summary["tests"].as_u64().ok_or("invalid_test_report")?;
        if junit
            && summary["cases"]
                .as_array()
                .is_none_or(|cases| count > 0 && cases.is_empty())
        {
            return Err("invalid_test_report");
        }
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
        result["counts"] = summary;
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

pub fn run(
    mut args: &[&str],
    start: Instant,
    ci: bool,
    junit: bool,
    report_dir: Option<&Path>,
    mut watcher: Option<&mut watch::Watcher>,
) -> Result<Value> {
    let mut record = false;
    let mut planning = false;
    let mut explain_plan = false;
    let mut estimate = false;
    let mut recommend = false;
    let mut adaptive = false;
    let mut fallback = None;
    let mut budget = None;
    let mut compare = None;
    let mut profile_arg = None;
    let mut fix_requested = false;
    let mut only = None;
    let mut dry_run = false;
    let mut diff = false;
    let mut staged = false;
    let (mut changed, mut base, mut baseline, mut min) = (false, None, None, None);
    while !args.is_empty() {
        match args {
            ["--compare", left, right, tail @ ..]
                if ci && compare.is_none() && !left.starts_with('-') && !right.starts_with('-') =>
            {
                compare = Some((*left, *right));
                args = tail;
            }
            ["--adaptive", tail @ ..] if ci && !adaptive => {
                adaptive = true;
                args = tail;
            }
            ["--fallback", value, tail @ ..] if ci && fallback.is_none() => {
                fallback = Some(*value);
                args = tail;
            }
            [flag, tail @ ..] if ci && fallback.is_none() && flag.starts_with("--fallback=") => {
                fallback = Some(&flag["--fallback=".len()..]);
                args = tail;
            }
            ["--recommend", tail @ ..] if ci && !recommend => {
                recommend = true;
                args = tail;
            }
            ["--budget", value, tail @ ..] if ci && budget.is_none() => {
                budget = Some(parse_budget_ms(value)?);
                args = tail;
            }
            [flag, tail @ ..] if ci && budget.is_none() && flag.starts_with("--budget=") => {
                budget = Some(parse_budget_ms(&flag["--budget=".len()..])?);
                args = tail;
            }
            ["--estimate", tail @ ..] if ci && !estimate => {
                estimate = true;
                args = tail;
            }
            ["--explain", tail @ ..] if ci && !explain_plan => {
                explain_plan = true;
                args = tail;
            }
            ["--plan", tail @ ..] if ci && !planning => {
                planning = true;
                args = tail;
            }
            ["--profile", name, tail @ ..] if ci && profile_arg.is_none() => {
                profile_arg = Some(*name);
                args = tail;
            }
            [flag, tail @ ..] if ci && profile_arg.is_none() && flag.starts_with("--profile=") => {
                profile_arg = Some(&flag["--profile=".len()..]);
                args = tail;
            }
            ["--record", tail @ ..] if ci && !record => {
                record = true;
                args = tail;
            }
            ["--fix", tail @ ..] if ci && !fix_requested => {
                fix_requested = true;
                args = tail;
            }
            ["--only", rule, tail @ ..] if ci && only.is_none() && !rule.starts_with('-') => {
                only = Some(fix::Rule::parse(rule)?);
                args = tail;
            }
            ["--diff", tail @ ..] if ci && !diff => {
                diff = true;
                args = tail;
            }
            ["--dry-run", tail @ ..] if ci && !dry_run => {
                dry_run = true;
                args = tail;
            }
            ["--staged", tail @ ..] if ci && !staged => {
                staged = true;
                args = tail;
            }
            ["--changed", tail @ ..] if !ci || !changed => {
                changed = true;
                args = tail;
            }
            ["--base", rev, tail @ ..]
                if base.is_none() && !rev.is_empty() && !rev.starts_with('-') =>
            {
                base = Some(*rev);
                changed |= !ci;
                args = tail;
            }
            ["--baseline", path, tail @ ..] if !path.starts_with('-') => {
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
    dry_run |= diff;
    if (recommend || adaptive) != budget.is_some()
        || (adaptive && (recommend || compare.is_some() || profile_arg.is_some() || fix_requested))
        || (fallback.is_some() && !adaptive)
        || (recommend && compare.is_some())
        || ((compare.is_some() || recommend) && (!planning || profile_arg.is_some()))
        || ((explain_plan || estimate) && !planning)
        || (planning && (record || fix_requested))
        || (record && dry_run)
        || (staged && changed)
        || ((dry_run || only.is_some() || staged || (ci && changed)) && !fix_requested)
    {
        return Err("invalid_arguments");
    }
    install_interrupt_handler()?;
    let config = if Path::new("soli.toml").is_file() {
        fs::read_to_string("soli.toml")
            .map_err(redact("unreadable_manifest"))?
            .parse::<toml::Value>()
            .map_err(redact("invalid_manifest"))?
    } else {
        toml::Value::Table(Default::default())
    };
    let resolve = |name| profiles::Profile::resolve(&config, name, base.is_some());
    let mut profile = (ci && !recommend)
        .then(|| resolve(compare.map(|pair| pair.0).or(profile_arg)))
        .transpose()?;
    let other = compare.map(|(_, right)| resolve(Some(right))).transpose()?;
    let cli_min = min;
    let project_min = if let Some(value) = config.get("test").and_then(|t| t.get("coverage_min")) {
        let threshold = value
            .as_float()
            .or_else(|| value.as_integer().map(|n| n as f64))
            .filter(|n| (0.0..=100.0).contains(n))
            .ok_or("invalid_threshold")?;
        Some(threshold)
    } else {
        None
    };
    let coverage = |profile: Option<&profiles::Profile>| {
        let floors = [cli_min, profile.and_then(|p| p.coverage), project_min];
        (floors.into_iter().flatten().reduce(f64::max), floors)
    };
    let changes = if changed {
        git::changes(base)?.1
    } else {
        vec![]
    };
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
    if let Some(dir) = report_dir {
        reports::validate(dir)?;
    }
    let dashboard = watcher.as_ref().is_some_and(|w| w.dashboard.is_some());
    if record && !adaptive {
        history::preflight()?;
    }
    let keep_cases = junit || report_dir.is_some() || dashboard;
    let mut fingerprint = String::new();
    // Validate options, manifest and baseline before any edit. Recompute the
    // Git selection after fixes so it includes files changed by the formatter.
    let (fixes, patch) = if fix_requested {
        let mode = if diff {
            fix::Mode::Diff
        } else if dry_run {
            fix::Mode::Preview
        } else {
            fix::Mode::Apply
        };
        let scope = if staged {
            fix::Scope::Staged
        } else if changed {
            fix::Scope::Changed(&changes)
        } else {
            fix::Scope::All
        };
        fix::run(mode, only, scope, &INTERRUPTED)?
    } else {
        (Vec::new(), None)
    };
    if dry_run {
        if INTERRUPTED.load(Ordering::Relaxed) {
            return Err("interrupted");
        }
        let mut report = json!({
            "schema":1,"scope":"ci","status":"preview","dry_run":true,"exit":0,
            "elapsed_ms":start.elapsed().as_millis(),"fixes":fixes,
            "steps":[],"diagnostics":[],"omitted":[],"selection":"none","test_plan":null
        });
        if let Some(profile) = &profile {
            profile.annotate(&mut report);
        }
        if changed || staged {
            report["fix_scope"] = json!(if staged { "staged" } else { "changed" });
        }
        if let Some(patch) = patch {
            report["diff"] = Value::String(patch);
        }
        return Ok(report);
    }
    if !fixes.is_empty() {
        if let Some(watcher) = watcher.as_deref_mut() {
            watcher.refresh()?;
        }
    }
    // Plan in the checkout, before creating the disposable copy. The copy
    // intentionally excludes .git, local credentials and generated files.
    let mut decision = None;
    let mut selected_tests = None;
    if planning || adaptive {
        let history = (estimate || recommend || adaptive)
            .then(history::load)
            .transpose()?;
        let preview = |profile: &profiles::Profile| -> Result<Value> {
            let (threshold, inputs) = coverage(Some(profile));
            let tests = plan::tests(threshold, base, profile.name == "strict")?;
            let mut report = plan::build(
                profile,
                threshold,
                base,
                tests,
                explain_plan.then_some((&config, inputs)),
            )?;
            if let Some(history) = &history {
                history.estimate(&mut report, profile.mutation.as_ref())?;
            }
            Ok(report)
        };
        if let Some(limit) = budget {
            let plans = profiles::NAMES
                .into_iter()
                .map(|name| preview(&resolve(Some(name))?))
                .collect::<Result<Vec<_>>>()?;
            let mut recommendation = plan::recommend(plans, limit);
            if adaptive {
                let project = profile.as_ref().ok_or("invalid_arguments")?;
                let policy = plan::fallback(&config, fallback)?;
                let choice = plan::choose(&mut recommendation, project, policy)?;
                if planning {
                    recommendation["adaptive"] = choice;
                    return Ok(recommendation);
                }
                let Some(name) = choice["selected_profile"].as_str() else {
                    return Ok(
                        json!({"schema":1,"scope":"ci","status":"incomplete","exit":2,
                        "reason":choice["reason"],"adaptive":choice,"steps":[],"diagnostics":[],"omitted":[],"selection":"none","test_plan":null}),
                    );
                };
                let selected = recommendation["candidates"]
                    .as_array_mut()
                    .and_then(|rows| rows.iter_mut().find(|row| row["profile"] == name))
                    .ok_or("invalid_ci_profile")?;
                selected_tests = Some(selected["plan"]["test_plan"].take());
                profile = Some(resolve(Some(name))?);
                decision = Some(choice);
            } else {
                return Ok(recommendation);
            }
        } else {
            let left = preview(profile.as_ref().ok_or("invalid_arguments")?)?;
            return match other {
                Some(right) => Ok(plan::compare(left, preview(&right)?)),
                None => Ok(left),
            };
        }
    }
    let (min, _) = coverage(profile.as_ref());
    let mutation = profile.as_ref().and_then(|p| p.mutation.as_ref());
    let full = profile.as_ref().is_some_and(|p| p.name == "strict");
    let plan = if let Some(tests) = selected_tests {
        (!tests.is_null()).then_some(tests)
    } else if ci {
        plan::tests(min, base, full)?
    } else {
        None
    };
    let mut steps = vec![];
    let mut diagnostics = vec![];
    let mut omitted = vec![];
    let mut exit = if fixes.iter().any(|f| f["status"] == "write_failed") {
        2
    } else {
        0
    };
    // A clean Git selection limits edits only. CI still checks the project.
    let clean = !ci && changed && changes.is_empty();
    if !clean {
        let tmp = tempfile::tempdir().map_err(redact("no_tempdir"))?;
        let work = tmp.path().join("project");
        let files = snapshot(&work, false)?;
        // Tests can write fixtures. Keep a clean copy of the exact checked inputs.
        let frozen = tmp.path().join("mutation");
        if mutation.is_some() {
            snapshot_from(&work, &frozen, false, None)?;
        }
        if record {
            fingerprint = history::fingerprint(&work, &files)?;
        }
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
        for id in plan::CHECKS {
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
                step(
                    id,
                    tmp.path(),
                    min,
                    &mut diagnostics,
                    plan.as_ref(),
                    StepOptions {
                        cases: keep_cases || record,
                        coverage: dashboard || record,
                        timeout: None,
                        deadline: None,
                    },
                )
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
        if let Some(config) = mutation {
            let then = Instant::now();
            let mut item = if interrupted() {
                json!({"status":"incomplete","reason":"interrupted","exit":2})
            } else if steps.last().is_some_and(|test| test["status"] != "passed") {
                json!({"status":"skipped","reason":"tests_not_passing","exit":0})
            } else {
                config.check(&frozen, &files, base).unwrap_or_else(
                    |reason| json!({"status":"incomplete","reason":reason,"exit":2}),
                )
            };
            item["id"] = json!("mutation");
            item["required"] = json!(item["status"] != "skipped");
            item["elapsed_ms"] = json!(then.elapsed().as_millis());
            exit = exit.max(item["exit"].as_i64().unwrap_or(2));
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
    let mut report = json!({"schema":1,"exit":exit,"status":match exit{2=>"incomplete",1=>"failed",_ if clean=>"unchanged",_=>"verified"},
        "build":{"version":env!("CARGO_PKG_VERSION"),"commit":env!("SOLI_REVISION"),"tree":env!("SOLI_TREE"),"sha256":env!("SOLI_SOURCE_SHA256")},
        "elapsed_ms":start.elapsed().as_millis(),"steps":steps,"diagnostics":diagnostics,"omitted":omitted});
    if let Some(profile) = &profile {
        profile.annotate(&mut report);
        report["scope"] = json!("ci");
        if let Some(choice) = decision {
            report["adaptive"] = choice;
            report["profile_source"] = json!("adaptive");
            report["adaptive"]["elapsed_ms"] = report["elapsed_ms"].clone();
            report["adaptive"]["over_budget"] =
                json!(report["elapsed_ms"].as_u64() > report["adaptive"]["budget_ms"].as_u64());
        }
        if fix_requested {
            if fixes.iter().any(|f| f["status"] == "write_failed") {
                report["reason"] = json!("fix_write_failed");
            }
            report["fixes"] = json!(fixes);
            if changed || staged {
                report["fix_scope"] = json!(if staged { "staged" } else { "changed" });
            }
        }
        report["selection"] = plan.as_ref().map_or(json!("none"), |p| p["mode"].clone());
        report["test_plan"] = json!(plan);
    } else {
        report["scope"] = json!(if changed { "changed" } else { "all" });
        report["selection"] = json!(if clean { "none" } else { "full" });
        report["changes"] = json!(changes);
    }
    if record {
        let history = history::save(&report, fingerprint, mutation)?;
        if let Some(watcher) = watcher.filter(|_| dashboard) {
            watcher.trends = Some(history::trends(&history));
        }
        if !keep_cases {
            reports::strip_cases(&mut report);
        }
    }
    Ok(report)
}
