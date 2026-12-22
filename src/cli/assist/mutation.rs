//! Re-run a passing suite against one isolated source edit at a time.
mod baseline;
mod budget;
mod cache;
mod changed;
pub(super) mod ci;
mod explain;
mod export;
mod history;
mod html;
mod resume;
mod suggest;
mod verification;
use super::*;
use solilang::{
    ast::{walk, ExprKind},
    lexer::Scanner,
    parser::Parser,
};
use std::{
    collections::BTreeMap,
    fs,
    time::{Duration, Instant},
};

const MAX_JOBS: usize = 32;
const DEFAULT_LIMIT: usize = 25;

struct Mutation {
    file: String,
    offset: usize,
    line: u32,
    column: u32,
    from: String,
    to: &'static str,
    hint: Option<Value>,
}

impl Mutation {
    fn row(&self) -> Value {
        json!({"file":self.file,"line":self.line,"column":self.column,
            "from":self.from,"to":self.to,"status":"planned"})
    }

    fn apply(&self, root: &Path) -> Result<()> {
        let path = root.join(&self.file);
        let mut source = fs::read_to_string(&path).map_err(redact("invalid_source"))?;
        let range = self.offset..self.offset + self.from.len();
        if source.get(range.clone()) != Some(self.from.as_str()) {
            return Err("mutation_mismatch");
        }
        source.replace_range(range, self.to);
        solilang::parse(&source).map_err(redact("invalid_mutant"))?;
        fs::write(path, source).map_err(redact("mutation_write_failed"))
    }
}

fn eligible(path: &str) -> bool {
    (path.starts_with("app/") || path.starts_with("lib/"))
        && path.ends_with(".sl")
        && !path.ends_with("_spec.sl")
        && !path
            .split('/')
            .any(|p| matches!(p, "tests" | "spec" | "specs"))
}

// AST operand spans exclude type parameters and unary operators. Require an
// exact scanner token as well, since lowered expressions can reuse spans.
fn candidates(file: &str, source: &str, suggest: bool) -> Result<Vec<Mutation>> {
    let tokens = Scanner::new(source)
        .scan_tokens()
        .map_err(redact("mutation_parse_failed"))?;
    let spans: Vec<_> = tokens.iter().map(|t| t.span).collect();
    let program = Parser::new(tokens)
        .parse()
        .map_err(redact("mutation_parse_failed"))?;
    let mut found = BTreeMap::new();
    walk::walk_program(&program, &mut |_| {}, &mut |expr| {
        let (start, end) = match &expr.kind {
            ExprKind::Binary { left, right, .. }
            | ExprKind::LogicalAnd { left, right }
            | ExprKind::LogicalOr { left, right } => (left.span.end, right.span.start),
            ExprKind::BoolLiteral(_) => (expr.span.start, expr.span.end),
            _ => return,
        };
        let pos = spans.partition_point(|s| s.start < start);
        let Some(span) = spans.get(pos).filter(|s| s.end <= end) else {
            return;
        };
        let Some(from) = source.get(span.start_usize()..span.end_usize()) else {
            return;
        };
        let to = match from {
            "==" => "!=",
            "!=" => "==",
            "<" => "<=",
            "<=" => "<",
            ">" => ">=",
            ">=" => ">",
            "&&" => "||",
            "||" => "&&",
            "and" => "or",
            "or" => "and",
            "true" => "false",
            "false" => "true",
            _ => return,
        };
        found.entry(span.start).or_insert_with(|| Mutation {
            file: file.into(),
            offset: span.start_usize(),
            line: span.line,
            column: span.column,
            from: from.into(),
            to,
            hint: suggest.then(|| suggest::build(&program, expr, from)),
        });
    });
    Ok(found.into_values().collect())
}

fn suite(
    frozen: &Path,
    change: Option<&Mutation>,
    timeout: Option<Duration>,
    budget: budget::Budget,
) -> Result<Value> {
    isolated_suite(frozen, change, timeout, None, budget)
}

fn isolated_suite(
    frozen: &Path,
    change: Option<&Mutation>,
    timeout: Option<Duration>,
    probe: Option<&verification::Probe<'_>>,
    budget: budget::Budget,
) -> Result<Value> {
    budget.check()?;
    if verify::interrupted() {
        return Err("interrupted");
    }
    let tmp = tempfile::tempdir().map_err(redact("no_tempdir"))?;
    let root = tmp.path().join("project");
    snapshot_from(frozen, &root, false, None)?;
    if let Some(change) = change {
        change.apply(&root)?;
    }
    let selection = probe.map(|p| p.write(&root)).transpose()?;
    verify::step(
        "test",
        tmp.path(),
        None,
        &mut Vec::new(),
        selection.as_ref(),
        verify::StepOptions {
            cases: true,
            coverage: false,
            timeout,
            deadline: budget.deadline,
        },
    )
}

fn identities(counts: &Value) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    for case in counts["cases"].as_array().ok_or("invalid_test_report")? {
        if !matches!(case["status"].as_str(), Some("passed" | "failed")) {
            return Err("incomplete_test_run");
        }
        ids.push(json!([case["file"], case["class"], case["name"]]).to_string());
    }
    if ids.is_empty() || counts["tests"].as_u64() != Some(ids.len() as u64) {
        return Err("incomplete_case_inventory");
    }
    ids.sort();
    Ok(ids)
}

fn classify(step: &Value, expected: &[String]) -> Result<&'static str> {
    let counts = &step["counts"];
    if step["status"] == "incomplete" {
        return Err("incomplete_test_run");
    }
    if identities(counts)? != expected {
        return Err("different_test_cases");
    }
    if step["status"] == "passed" {
        return Ok("survived");
    }
    if counts["cases"]
        .as_array()
        .is_some_and(|cases| cases.iter().any(|c| c["status"] == "failed"))
    {
        return Ok("killed");
    }
    Err("inconclusive_failure")
}

fn parse_score(value: &str) -> Result<f64> {
    value
        .parse()
        .ok()
        .filter(|n| (0.0..=100.0).contains(n))
        .ok_or("invalid_threshold")
}

fn parse_jobs(value: &str) -> Result<usize> {
    value
        .parse()
        .ok()
        .filter(|n| (1..=MAX_JOBS).contains(n))
        .ok_or("invalid_jobs")
}

#[derive(Clone, Copy, Default)]
struct Checks {
    regression: bool,
    new_survivors: bool,
}

impl Checks {
    fn enabled(self) -> bool {
        self.regression || self.new_survivors
    }

    // Keep both verdicts visible. An absolute minimum has priority over the
    // score delta, which in turn has priority over individual lost detections.
    fn apply(
        self,
        report: &mut Value,
        previous_score: Option<f64>,
        regression: bool,
        lost: usize,
        at: Option<&str>,
    ) -> bool {
        let mut blocked = false;
        for (enabled, key, failed, reason) in [
            (
                self.regression,
                "regression_check",
                regression,
                "mutation_score_regression",
            ),
            (
                self.new_survivors,
                "new_survivors_check",
                lost > 0,
                "mutation_new_survivors",
            ),
        ] {
            if !enabled {
                continue;
            }
            let status = if previous_score.is_none() {
                "no_baseline"
            } else if failed {
                "failed"
            } else {
                "passed"
            };
            let mut check = json!({"status":status,"baseline_score":previous_score});
            if let Some(revision) = report["git_baseline"].get("revision") {
                check["revision"] = revision.clone();
            } else {
                check["baseline_at"] = json!(at);
            }
            if key == "new_survivors_check" {
                check["new_survivors"] = json!(previous_score.map(|_| lost));
            }
            report[key] = check;
            if status == "failed" {
                blocked = true;
                if report["exit"] == 0 {
                    report["status"] = json!("failed");
                    report["exit"] = json!(1);
                    report["reason"] = json!(reason);
                }
            }
        }
        blocked
    }
}

#[derive(Clone, Copy)]
struct Options<'a> {
    frozen: Option<(&'a Path, &'a [String])>,
    dry: bool,
    budget: budget::Budget,
    suggest: bool,
    verify_suggestions: bool,
    export_suggestions: bool,
    apply_suggestions: bool,
    verify_improvement: bool,
    optimize: bool,
    target: Option<f64>,
    explain: bool,
    changed: bool,
    base: Option<&'a str>,
    baseline: Option<&'a str>,
    file: Option<&'a str>,
    limit: usize,
    jobs: usize,
    cache: bool,
    resume: Option<&'a resume::Checkpoint>,
    record: bool,
    checks: Checks,
    minimum: Option<f64>,
}

pub(super) fn run(mut args: &[&str], machine: bool) -> Result<Value> {
    let (mut enabled, mut dry, mut file, mut limit, mut minimum) = (false, false, None, None, None);
    let mut budget = budget::Budget::default();
    let mut jobs = None;
    let mut cache = false;
    let mut resume = false;
    let mut html = false;
    let mut explain = false;
    let mut verify_suggestions = false;
    let mut export_suggestions = false;
    let mut apply_suggestions = false;
    let mut verify_improvement = false;
    let mut optimize = false;
    let mut target = None;
    let mut checks = Checks::default();
    let mut baseline = None;
    let (mut record, mut history) = (false, false);
    let (mut watching, mut dashboard) = (false, false);
    let (mut suggest, mut changed, mut base) = (false, false, None);
    while !args.is_empty() {
        match args {
            ["--mutation", tail @ ..] if !enabled => {
                enabled = true;
                args = tail;
            }
            ["--report", "html", tail @ ..] | ["--report=html", tail @ ..] if !html => {
                html = true;
                args = tail;
            }
            ["--watch", tail @ ..] if !watching => {
                watching = true;
                args = tail;
            }
            ["--dashboard", tail @ ..] if !dashboard => {
                dashboard = true;
                args = tail;
            }
            ["--fail-on-regression", tail @ ..] if !checks.regression => {
                checks.regression = true;
                args = tail;
            }
            ["--fail-on-new-survivors", tail @ ..] if !checks.new_survivors => {
                checks.new_survivors = true;
                args = tail;
            }
            ["--record", tail @ ..] if !record => {
                record = true;
                args = tail;
            }
            ["--history", tail @ ..] if !history => {
                history = true;
                args = tail;
            }
            ["--resume", tail @ ..] if !resume => {
                resume = true;
                args = tail;
            }
            ["--cache", tail @ ..] if !cache => {
                cache = true;
                args = tail;
            }
            ["--changed", tail @ ..] if !changed => {
                changed = true;
                args = tail;
            }
            ["--baseline", rev, tail @ ..]
                if baseline.is_none() && !rev.starts_with('-') && !rev.is_empty() =>
            {
                baseline = Some(*rev);
                args = tail;
            }
            ["--base", rev, tail @ ..]
                if base.is_none() && !rev.starts_with('-') && !rev.is_empty() =>
            {
                base = Some(*rev);
                args = tail;
            }
            ["--explain", tail @ ..] if !explain => {
                explain = true;
                args = tail;
            }
            ["--optimize-suggestions", tail @ ..] if !optimize => {
                optimize = true;
                args = tail;
            }
            ["--verify-improvement", tail @ ..] if !verify_improvement => {
                verify_improvement = true;
                args = tail;
            }
            ["--apply-suggestions", tail @ ..] if !apply_suggestions => {
                apply_suggestions = true;
                args = tail;
            }
            ["--export-suggestions", tail @ ..] if !export_suggestions => {
                export_suggestions = true;
                args = tail;
            }
            ["--verify-suggestions", tail @ ..] if !verify_suggestions => {
                verify_suggestions = true;
                args = tail;
            }
            ["--suggest", tail @ ..] if !suggest => {
                suggest = true;
                args = tail;
            }
            ["--dry-run", tail @ ..] if !dry => {
                dry = true;
                args = tail;
            }
            ["--file", path, tail @ ..] if file.is_none() => {
                file = Some(source_path(path)?);
                args = tail;
            }
            ["--jobs", n, tail @ ..] if jobs.is_none() => {
                jobs = Some(parse_jobs(n)?);
                args = tail;
            }
            [flag, tail @ ..] if flag.starts_with("--jobs=") && jobs.is_none() => {
                jobs = Some(parse_jobs(&flag["--jobs=".len()..])?);
                args = tail;
            }
            ["--budget", n, tail @ ..] if budget.limit.is_none() => {
                budget = budget::parse(n)?;
                args = tail;
            }
            [flag, tail @ ..] if budget.limit.is_none() && flag.starts_with("--budget=") => {
                budget = budget::parse(&flag["--budget=".len()..])?;
                args = tail;
            }
            ["--limit", n, tail @ ..] if limit.is_none() => {
                limit = Some(
                    n.parse::<usize>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("invalid_limit")?,
                );
                args = tail;
            }
            ["--min-score", n, tail @ ..] if minimum.is_none() => {
                minimum = Some(parse_score(n)?);
                args = tail;
            }
            ["--target-score", n, tail @ ..] if target.is_none() => {
                target = Some(parse_score(n)?);
                args = tail;
            }
            [flag, tail @ ..] if target.is_none() && flag.starts_with("--target-score=") => {
                target = Some(parse_score(&flag["--target-score=".len()..])?);
                args = tail;
            }
            _ => return Err("invalid_arguments"),
        }
    }
    if resume && dry {
        return Err("invalid_arguments");
    }
    cache |= resume;
    let checkpoint = resume.then(resume::Checkpoint::default);
    if apply_suggestions && (export_suggestions || watching || (dry && (cache || html || record))) {
        return Err("invalid_arguments");
    }
    verify_improvement |= target.is_some() || optimize;
    verify_suggestions |= export_suggestions || apply_suggestions || verify_improvement;
    if history {
        if watching
            || dashboard
            || cache
            || record
            || checks.enabled()
            || changed
            || baseline.is_some()
            || base.is_some()
            || file.is_some()
            || budget.limit.is_some()
            || jobs.is_some()
            || limit.is_some()
            || minimum.is_some()
            || suggest
            || verify_suggestions
            || explain
            || dry
        {
            return Err("invalid_arguments");
        }
        let mut report = history::read()?;
        if html {
            publish(&mut report);
        }
        return Ok(report);
    }
    if (dashboard && !watching)
        || (dry
            && !apply_suggestions
            && (budget.limit.is_some()
                || suggest
                || verify_suggestions
                || explain
                || record
                || checks.enabled()))
        || (base.is_some() && !changed)
    {
        return Err("invalid_arguments");
    }
    if html {
        html::validate()?;
        suggest |= !dry;
    }
    if record || ((checks.enabled() || explain) && baseline.is_none()) {
        history::preflight()?;
    }
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    let jobs = jobs.unwrap_or(1);
    verify::install_interrupt_handler()?;
    let options = Options {
        frozen: None,
        dry,
        budget,
        suggest: suggest || verify_suggestions || explain || (dashboard && !dry),
        verify_suggestions,
        export_suggestions,
        apply_suggestions,
        verify_improvement,
        optimize,
        target,
        explain,
        changed,
        base,
        baseline,
        file,
        limit,
        jobs,
        cache,
        resume: checkpoint.as_ref(),
        record,
        checks,
        minimum,
    };
    if !watching {
        let mut report = pass(options)?;
        if html {
            publish(&mut report);
        }
        return Ok(report);
    }
    follow(options, html, dashboard, machine)
}

pub(super) fn live_page() -> String {
    include_str!("mutation/report.html")
        .replace(
            "script-src 'unsafe-inline'",
            "script-src 'self'; connect-src 'self'",
        )
        .replace("{{SCRIPTS}}", r#"<script src="dashboard.js"></script>"#)
}

fn publish(report: &mut Value) {
    match html::publish(report) {
        Ok(path) => report["html_report"] = json!(path),
        Err(reason) => {
            report["exit"] = json!(2);
            report["status"] = json!("incomplete");
            report["reason"] = json!(reason);
        }
    }
}

fn follow(options: Options<'_>, html: bool, dashboard: bool, machine: bool) -> Result<Value> {
    use std::io::Write;
    // Capture inputs before each pass so edits during slow suites aren't lost.
    let scan = || {
        let revision =
            // ignored: a revision that does not resolve compares as absent
            |name: &str| git::git(&["rev-parse", "--verify", "--end-of-options", name]).ok();
        Ok((
            watch::sources()?,
            options.changed.then(|| revision("HEAD")),
            options.base.and_then(revision),
            options.baseline.and_then(revision),
        ))
    };
    let mut inputs = scan()?;
    let board = dashboard
        .then(dashboard::Dashboard::mutations)
        .transpose()?;
    let mut number = 0u64;
    loop {
        number += 1;
        if let Some(board) = &board {
            board.begin();
        }
        if !machine {
            eprintln!("Running mutation analysis #{number}…");
        }
        let start = Instant::now();
        let mut report = match pass(options) {
            Ok(report) => report,
            Err(
                reason @ ("mutation_parse_failed"
                | "linked_source"
                | "invalid_source"
                | "invalid_mutation_target"
                | "unreadable_file"
                | "snapshot_failed"
                | "unmerged_index"
                | "missing_revision"
                | "missing_base"),
            ) => {
                json!({"schema":1,"scope":"mutation","status":"incomplete","exit":2,"reason":reason,
                    "changed":options.changed,"dry_run":options.dry,"candidates":0,"selected":0,
                    "score":null,"mutations":[],"killed":0,"survived":0,"inconclusive":0,"workers":0})
            }
            Err(_) if verify::interrupted() => std::process::exit(130),
            Err(reason) => return Err(reason),
        };
        if verify::interrupted() {
            std::process::exit(130);
        }
        report["run"] = json!(number);
        report["elapsed_ms"] = json!(start.elapsed().as_millis());
        if html {
            publish(&mut report);
        }
        if let Some(board) = &board {
            board.finish(&report, None);
        }
        if machine {
            println!("{report}");
        } else {
            display(&report);
            eprintln!("Watching for changes (Ctrl-C to stop)");
        }
        std::io::stdout().flush().map_err(redact("output_failed"))?;
        watch::wait(&mut inputs, scan)?;
        if verify::interrupted() {
            std::process::exit(130);
        }
    }
}

fn pass(mut options: Options<'_>) -> Result<Value> {
    let start = Instant::now();
    options.budget.start(start)?;
    let _guard = options
        .resume
        .map(|session| {
            session.reset()?;
            resume::lock()
        })
        .transpose()?;
    let mut report = run_pass(options)?;
    options.budget.annotate(&mut report, start);
    if let Some(session) = options.resume {
        report["resume"] = session.summary()?;
        report["resume"]["mutations"] = report["cache"]["hits"].clone();
    }
    Ok(report)
}

fn run_pass(options: Options<'_>) -> Result<Value> {
    let Options {
        frozen,
        dry,
        budget,
        suggest,
        verify_suggestions,
        export_suggestions,
        apply_suggestions,
        verify_improvement,
        optimize: _,
        target,
        explain,
        changed,
        base,
        baseline,
        file,
        limit,
        jobs,
        cache,
        resume: _,
        record,
        checks,
        minimum,
    } = options;
    let revision = baseline.map(git::resolve).transpose()?;
    let plan_only = dry && !apply_suggestions;
    let owned;
    let (root, files) = if let Some(snapshot) = frozen {
        snapshot
    } else {
        let dir = tempfile::tempdir().map_err(redact("no_tempdir"))?;
        let files = snapshot(dir.path(), plan_only)?;
        owned = (dir, files);
        (owned.0.path(), owned.1.as_slice())
    };
    let scope = changed
        .then(|| changed::Scope::load(base, file))
        .transpose()?;
    let mut plan = Vec::new();
    let mut total = 0;
    let mut matched = false;
    for path in files {
        if !eligible(path) || file.is_some_and(|f| f != path) {
            continue;
        }
        if verify::interrupted() {
            return Err("interrupted");
        }
        matched = true;
        let ranges = match &scope {
            Some(scope) => scope.lines(path, root)?,
            None => None,
        };
        if ranges.as_ref().is_some_and(Vec::is_empty) {
            continue;
        }
        let source = fs::read_to_string(root.join(path)).map_err(redact("invalid_source"))?;
        let mut changes = candidates(path, &source, suggest && plan.len() < limit)?;
        if let Some(ranges) = ranges {
            changes.retain(|m| {
                ranges
                    .get(ranges.partition_point(|r| *r.end() < m.line))
                    .is_some_and(|r| r.contains(&m.line))
            });
        }
        total += changes.len();
        plan.extend(changes.into_iter().take(limit - plan.len()));
    }
    if file.is_some() && !matched {
        return Err("invalid_mutation_target");
    }
    let mut evidence = explain::Evidence::default();
    let mut rows: Vec<_> = plan.iter().map(Mutation::row).collect();
    let mut report = json!({"schema":1,"scope":"mutation","status":"incomplete","exit":2,
        "dry_run":dry,"candidates":total,"selected":plan.len(),"limit":limit,"minimum":minimum,"jobs":jobs,"workers":0,
        "score":null,"killed":0,"survived":0,"inconclusive":0});
    if cache {
        report["cache"] = json!({"hits":0,"misses":0});
    }
    if let Some(scope) = scope {
        report["changed"] = json!(true);
        report["revision"] = json!(scope.revision);
    }
    if let Some(id) = &revision {
        report["git_baseline"] = json!({"revision":id,"status":"planned","score":null});
    }
    let mut inventory = Vec::new();
    if plan_only {
        report["status"] = json!("preview");
        report["exit"] = json!(0);
    } else if plan.is_empty() {
        report["reason"] = json!("no_mutations");
    } else if !files.iter().any(|p| {
        (p.starts_with("tests/") && p.ends_with(".sl"))
            || (p.starts_with("app/features/") && p.ends_with("_spec.sl"))
    }) {
        report["reason"] = json!("no_tests");
    } else {
        match evaluate(root, &plan, &mut rows, options, &mut evidence, &mut report) {
            Ok(ids) => inventory = ids,
            Err(reason) => report["reason"] = json!(reason),
        }
    }
    if budget.expired() {
        report["mutations"] = Value::Array(rows);
        return Ok(budget::exhausted(report));
    }
    if suggest {
        suggest::attach(root, &mut plan, &mut rows);
    }
    let already_met = target
        .zip(report["score"].as_f64())
        .is_some_and(|(goal, score)| score >= goal);
    if verify_suggestions && report["score"].is_number() && !already_met {
        let timeout =
            Duration::from_millis(report["timeout_ms"].as_u64().ok_or("missing_timeout")?);
        report["verification"] = verification::run(root, &plan, &mut rows, timeout, options)?;
    }
    report["mutations"] = Value::Array(rows);
    if budget.expired() {
        return Ok(budget::exhausted(report));
    }
    if report["score"].is_number() && !verify::interrupted() {
        if let Some(id) = revision {
            let comparison = baseline::compare(root, &id, &plan, options, &evidence, &mut report);
            let blocked = match comparison {
                Ok(blocked) => blocked,
                Err(reason) => {
                    report["git_baseline"]["status"] = json!("incomplete");
                    report["git_baseline"]["reason"] = json!(reason);
                    report["status"] = json!("incomplete");
                    report["reason"] = json!(if budget.expired() {
                        "budget_exhausted"
                    } else {
                        "git_baseline_incomplete"
                    });
                    report["exit"] = json!(2);
                    return Ok(report);
                }
            };
            if record && !blocked {
                history::compare(
                    root,
                    &plan,
                    &mut report,
                    true,
                    Checks::default(),
                    explain.then_some(&evidence),
                )?;
            }
        } else if record || checks.enabled() || explain {
            history::compare(
                root,
                &plan,
                &mut report,
                record,
                checks,
                explain.then_some(&evidence),
            )?;
        }
    }
    if budget.expired() {
        return Ok(budget::exhausted(report));
    }
    if (apply_suggestions || export_suggestions || verify_improvement)
        && report["score"].is_number()
        && !verify::interrupted()
    {
        if let Err(reason) = export::finish(root, &mut report, inventory, &plan, options) {
            report["exit"] = json!(2);
            report["status"] = json!("incomplete");
            report["reason"] = json!(reason);
        }
    }
    Ok(report)
}

// Only taking a task requires the lock. Each worker owns a distinct report
// row, so results stay in source order even when suites finish out of order.
fn run_workers(
    root: &Path,
    plan: &[Mutation],
    rows: &mut [Value],
    expected: &[String],
    timeout: Duration,
    options: Options<'_>,
    evidence: &mut explain::Evidence,
) -> Result<usize> {
    let inventory = &evidence.inventory;
    evidence.failures.resize_with(plan.len(), Vec::new);
    let tasks = plan
        .iter()
        .zip(rows.iter_mut())
        .zip(evidence.failures.iter_mut())
        .filter(|((_, row), _)| row["status"] == "planned")
        .collect();
    parallel(tasks, options, |((change, row), failed)| {
        let started = Instant::now();
        match suite(root, Some(change), Some(timeout), options.budget).and_then(|step| {
            let status = classify(&step, expected)?;
            if status == "killed" && !inventory.is_empty() {
                *failed = explain::failed(&step["counts"], inventory);
            }
            Ok(status)
        }) {
            Ok(status) => row["status"] = json!(status),
            Err(reason) => {
                row["status"] = json!("inconclusive");
                row["reason"] = json!(reason);
            }
        }
        row["ms"] = json!(started.elapsed().as_millis());
    })
}

fn parallel<T: Send>(
    tasks: Vec<T>,
    options: Options<'_>,
    process: impl Fn(T) + Sync,
) -> Result<usize> {
    let pending = tasks.len();
    if pending == 0 {
        return Ok(0);
    }
    let queue = std::sync::Mutex::new(tasks.into_iter());
    let work = || -> Result<()> {
        while !verify::interrupted() && !options.budget.expired() {
            let Some(task) = queue
                .lock()
                .map_err(redact("mutation_worker_failed"))?
                .next()
            else {
                break;
            };
            process(task);
        }
        Ok(())
    };
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        // Keep the caller as one worker even if the OS limits extra threads.
        for _ in 1..options.jobs.min(pending) {
            match std::thread::Builder::new().spawn_scoped(scope, work) {
                Ok(handle) => handles.push(handle),
                // ignored: fewer workers run the same mutants
                Err(_) => break,
            }
        }
        let workers = handles.len() + 1;
        let mut result = work();
        for handle in handles {
            result = result.and(handle.join().unwrap_or(Err("mutation_worker_failed")));
        }
        result.map(|()| workers)
    })
}

fn evaluate(
    root: &Path,
    plan: &[Mutation],
    rows: &mut [Value],
    options: Options<'_>,
    evidence: &mut explain::Evidence,
    report: &mut Value,
) -> Result<Vec<String>> {
    let Options {
        minimum,
        cache,
        explain,
        ..
    } = options;
    let start = Instant::now();
    let baseline = suite(root, None, None, options.budget)?;
    let elapsed = start.elapsed();
    let counts = &baseline["counts"];
    report["baseline"] = json!({"status":baseline["status"],"tests":counts["tests"],"failed":counts["failed"],"ms":elapsed.as_millis()});
    if baseline["status"] != "passed" {
        return Err("baseline_not_passing");
    }
    let expected = identities(counts)?;
    if explain {
        evidence.collect(root, counts);
    }
    let timeout = (elapsed * 5).clamp(Duration::from_secs(5), Duration::from_secs(300));
    report["timeout_ms"] = json!(timeout.as_millis());
    let cache = if cache {
        let cache = cache::Cache::load(root, &expected, plan)?;
        if let Some(session) = options.resume {
            session.load(cache.snapshot(), plan)?;
        }
        let hits = cache.restore(rows, explain);
        report["cache"] = json!({"hits":hits,"misses":plan.len()-hits});
        Some(cache)
    } else {
        None
    };
    report["workers"] = json!(run_workers(
        root, plan, rows, &expected, timeout, options, evidence
    )?);
    let count = |status: &str| rows.iter().filter(|r| r["status"] == status).count();
    let killed = count("killed");
    let survived = count("survived");
    let errors = count("inconclusive");
    report["killed"] = json!(killed);
    report["survived"] = json!(survived);
    report["inconclusive"] = json!(errors);
    if let Some(cache) = cache {
        cache.save(rows)?;
    }
    if verify::interrupted() {
        return Err("interrupted");
    }
    if count("planned") > 0 || errors > 0 && options.budget.expired() {
        return Err("budget_exhausted");
    }
    if errors > 0 {
        return Err("inconclusive_mutations");
    }
    let score = killed as f64 * 100.0 / plan.len() as f64;
    report["score"] = json!(score);
    if minimum.is_some_and(|n| score < n) {
        report["status"] = json!("failed");
        report["exit"] = json!(1);
        report["reason"] = json!("mutation_score_below_minimum");
    } else {
        report["status"] = json!("completed");
        report["exit"] = json!(0);
    }
    Ok(expected)
}

pub(super) fn display(report: &Value) {
    if let Some(path) = report["html_report"].as_str() {
        println!("HTML report  {path}");
    }
    if report["scope"] == "mutation_history" {
        history::display(report);
        return;
    }
    if let Some(r) = report.get("resume") {
        println!("Reused  {} mutations, {} suggestion checks, {} replay verdicts ({} complete proposals)",r["mutations"],r["verifications"],r["replays"],r["proposals"]);
    }
    if let Some(b) = report.get("budget") {
        println!(
            "Budget  {} / {} ms  ({} of {} mutations resolved)",
            b["elapsed_ms"], b["limit_ms"], b["completed"], report["selected"]
        );
    }
    if let Some(goal) = report.get("target_score") {
        println!(
            "Target {}%  {}  ({} assertions selected)",
            goal["percent"],
            goal["status"].as_str().unwrap_or_default(),
            goal["assertions"]
        );
    }
    if let Some(opt) = report.get("optimization") {
        println!(
            "Suggestion optimization  {} → {} assertions ({} removal trials)",
            opt["before"], opt["after"], opt["trials"]
        );
    }
    if let Some(check) = report.get("improvement") {
        if let (Some(before), Some(after), Some(delta)) = (
            check["before"].as_f64(),
            check["after"].as_f64(),
            check["score_delta_pp"].as_f64(),
        ) {
            println!("With proposed tests  {before:.2}% → {after:.2}% ({delta:+.2} pp)  {} gained, {} lost",check["new_kills"],check["new_survivors"]);
        } else {
            println!(
                "Improvement check  {}",
                check["status"].as_str().unwrap_or_default()
            );
        }
    }
    if let Some(apply) = report.get("suggestion_apply") {
        if let Some(path) = apply["path"].as_str() {
            println!(
                "{}  {path}  ({} new tests, {} passed in total)",
                if apply["status"] == "preview" {
                    "Would create"
                } else {
                    "Created"
                },
                apply["count"],
                apply["tests"]
            );
            if let Some(source) = apply["source"].as_str() {
                print!("{source}");
            }
            println!("Mutation score reflects the original suite");
        } else {
            println!(
                "{}",
                if report["target_score"]["status"] == "already_met" {
                    "Target already met. No tests added."
                } else if apply["status"] == "blocked" {
                    "Application blocked by improvement check"
                } else {
                    "No verified suggestions to apply"
                }
            );
        }
    }
    if let Some(export) = report.get("suggestion_export") {
        if let Some(path) = export["path"].as_str() {
            println!(
                "Verified suggestions for review ({})  {path}",
                export["count"]
            );
        } else {
            println!("No suggestions exported");
        }
    }
    let reference = &report["git_baseline"];
    if let Some(id) = reference["revision"].as_str() {
        print!("Git baseline  {id}  ");
        if let Some(score) = reference["score"].as_f64() {
            println!(
                "{score:.2}%  ({:+.2} pp)  {} new survivors",
                reference["score_delta_pp"].as_f64().unwrap_or_default(),
                reference["new_survivors"]
            );
        } else {
            println!(
                "{}",
                reference["reason"]
                    .as_str()
                    .or_else(|| reference["status"].as_str())
                    .unwrap_or_default()
            );
        }
    }
    if let Some(status) = report["regression_check"]["status"].as_str() {
        match report["regression_check"]["baseline_score"].as_f64() {
            Some(score) => println!("Regression check  {status}  (previous score {score:.2}%)"),
            None => {
                println!("Regression check skipped  No comparable score. Use --record to save one.")
            }
        }
    }
    if let Some(status) = report["new_survivors_check"]["status"].as_str() {
        match report["new_survivors_check"]["new_survivors"].as_u64() {
            Some(count) => println!("New survivors check  {status}  ({count} previously killed)"),
            None => println!(
                "New survivors check skipped  No comparable run. Use --record to save one."
            ),
        }
    }
    if let Some(latest) = report["history"].get("latest") {
        println!("Mutation history  {}", history::comparison(latest));
    }
    if let Some(hits) = report["cache"]["hits"].as_u64() {
        println!(
            "Mutation cache  {hits} hits, {} misses",
            report["cache"]["misses"]
        );
    }
    if report["jobs"].as_u64().is_some_and(|n| n > 1) {
        println!(
            "Mutation workers {} (limit {})",
            report["workers"], report["jobs"]
        );
    }
    if report["changed"] == true {
        println!(
            "Changed lines since {}",
            report["revision"].as_str().unwrap_or("the initial tree")
        );
    }
    for row in report["mutations"].as_array().into_iter().flatten() {
        println!(
            "{:12} {}:{}:{}  {} → {}  {}",
            row["status"].as_str().unwrap_or_default(),
            row["file"],
            row["line"],
            row["column"],
            row["from"].as_str().unwrap_or_default(),
            row["to"].as_str().unwrap_or_default(),
            if row["cached"] == true {
                "(cached)"
            } else {
                row["reason"].as_str().unwrap_or_default()
            }
        );
        if let Some(after) = row["with_suggestions"].as_str() {
            if after != row["status"] {
                println!("  With proposed tests  {after}");
            }
        }
        if row["new_survivor"] == true {
            println!("  Previously killed");
        }
        explain::display(row);
        let hint = &row["suggestion"];
        if let Some(message) = hint["message"].as_str() {
            println!(
                "  {}{message}",
                hint["symbol"]
                    .as_str()
                    .map(|name| format!("{name}  "))
                    .unwrap_or_default()
            );
            if let Some(example) = hint["assertion"].as_str() {
                let mark = if hint["removed_by_optimization"] == true {
                    "  (removed by optimization)"
                } else if hint["selected_for_target"] == true {
                    "  (selected for target)"
                } else {
                    ""
                };
                println!("    {example}{mark}");
            }
            if let Some(status) = hint["verification"]["status"].as_str() {
                let reason = hint["verification"]["reason"]
                    .as_str()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                println!("    Suggestion {status}{reason}");
            }
            for site in hint["test_sites"].as_array().into_iter().flatten() {
                println!("    Test call at {}:{}", site["file"], site["line"]);
            }
        }
    }
    println!(
        "{} of {} mutations selected",
        report["selected"], report["candidates"]
    );
    if let Some(score) = report["score"].as_f64() {
        println!(
            "Mutation score {score:.2}%  ({} killed, {} survived)",
            report["killed"], report["survived"]
        );
    }
    if let Some(reason) = report["reason"].as_str() {
        eprintln!("{reason}");
    }
}
