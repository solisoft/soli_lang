//! `step("…") do … end` and the reports `soli test --reporter=…` writes.
//!
//! A step names part of a test in a sentence ("Given an open call for funds",
//! "When the owner pays it", "Then it reads as paid"). It runs its block and
//! remembers how that went; when the test fails, the step it failed in is
//! named next to the error. With `--reporter=html|markdown|junit|json`, every
//! test the run met is written out with its suites, steps and references, for
//! people who read what the application does rather than how it is coded.
//!
//! Without `--reporter`, nothing is collected but the steps of the running
//! test, which are thrown away when the next one starts: a suite that writes
//! no step and asks for no report runs exactly as it did before.

use std::cell::RefCell;

use super::test_edges;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use crate::interpreter::value::Value;

/// How a step went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepStatus {
    Passed,
    Failed,
    /// `pending()` / `skip()` stopped it, with the reason.
    NotRun(String),
    /// Written in the test, never reached: an earlier step failed or stopped.
    NotReached,
}

#[derive(Clone, Debug)]
pub struct StepResult {
    pub text: String,
    pub status: StepStatus,
    /// The error the step failed with.
    pub message: Option<String>,
    pub millis: f64,
    /// A PNG of the browser when the step failed in a browser spec, if a
    /// report was asked for.
    pub screenshot: Option<Vec<u8>>,
    /// 0 for a step of the test itself, 1 for a step inside it, …
    pub depth: usize,
}

/// How a test went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestStatus {
    Passed,
    Failed,
    /// `pending()`, `skip()`, a skipping service check, `--known-failures`.
    NotRun(String),
}

#[derive(Clone, Debug)]
pub struct TestRecord {
    /// Successful assertions observed while this test ran.
    pub assertions: u64,
    /// The spec file, as the run names it.
    pub file: String,
    /// The `describe` / `feature` names around the test, outermost first.
    pub suites: Vec<String>,
    pub name: String,
    /// `ref:` of the test and of every suite around it.
    pub refs: Vec<String>,
    pub status: TestStatus,
    pub message: Option<String>,
    pub millis: f64,
    pub steps: Vec<StepResult>,
    /// What the test observed of the edge cases it covers.
    pub observed: Vec<super::test_edges::Observation>,
    pub failure_png: Option<Vec<u8>>,
    /// The outermost suite is a `feature`: the report lists its edge cases.
    pub feature: bool,
    /// Order of the test in its file, for a report in the order it was written.
    pub index: usize,
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static RECORDS: Mutex<Vec<TestRecord>> = Mutex::new(Vec::new());

thread_local! {
    static STEPS: RefCell<Vec<StepResult>> = const { RefCell::new(Vec::new()) };
    static DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

static REQUESTED: Mutex<Option<(Vec<String>, Option<PathBuf>)>> = Mutex::new(None);

/// What `soli test --reporter=… [--report-dir=…]` asked for, set before the run.
pub fn request(formats: Vec<String>, dir: Option<PathBuf>) {
    if let Ok(mut requested) = REQUESTED.lock() {
        *requested = (!formats.is_empty()).then_some((formats, dir));
    }
}

/// The formats and directory asked for, if any.
pub fn requested() -> Option<(Vec<String>, Option<PathBuf>)> {
    REQUESTED
        .lock()
        .ok()
        .and_then(|requested| requested.clone())
}

/// `soli test --reporter=…`: keep every test's result for the report.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
    if let Ok(mut records) = RECORDS.lock() {
        records.clear();
    }
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Forget the steps of the previous test. The runner calls it before each.
pub fn begin_test() {
    STEPS.with(|steps| steps.borrow_mut().clear());
    DEPTH.with(|depth| depth.set(0));
}

/// The steps the running test went through.
pub fn take_steps() -> Vec<StepResult> {
    STEPS.with(|steps| std::mem::take(&mut *steps.borrow_mut()))
}

/// The innermost step the running test failed in, if it failed in one.
pub fn failed_step() -> Option<String> {
    STEPS.with(|steps| {
        steps
            .borrow()
            .iter()
            .rev()
            .find(|step| step.status == StepStatus::Failed)
            .map(|step| step.text.clone())
    })
}

/// An error as a reader of the report wants it: its message, without the
/// `at 12:5` position in the spec's source the console prints for a developer.
pub fn error_text(error: &crate::error::RuntimeError) -> String {
    if let crate::error::RuntimeError::Thrown { value, .. } = error {
        return crate::error::render_thrown(value);
    }
    let text = error.to_string();
    let position = format!(" at {}", error.span());
    text.strip_suffix(&position)
        .map(str::to_string)
        .unwrap_or(text)
}

/// Keep one test's result, when a report was asked for.
pub fn record(record: TestRecord) {
    if !enabled() {
        return;
    }
    if let Ok(mut records) = RECORDS.lock() {
        records.push(record);
    }
}

/// Split the evaluated arguments of `step`: its sentence and its block.
/// `None` when the call is not that shape, so the caller falls through to the
/// placeholder and its usage error.
pub(crate) fn step_args(mut args: Vec<Value>) -> Option<(String, Value)> {
    if args.len() != 2
        || !matches!(
            args[1],
            Value::Function(_) | Value::NativeFunction(_) | Value::VmClosure(_)
        )
    {
        return None;
    }
    let block = args.pop()?;
    match args.pop()? {
        Value::String(text) => Some((text.to_string(), block)),
        _ => None,
    }
}

pub(crate) const STEP_USAGE: &str =
    "step expects a sentence and a block: step(\"Given an open call for funds\") do ... end";

/// Run a step's block through the engine's `call`, and remember how it went.
/// The block's error goes on untouched: the test fails exactly as it would
/// have without the step around it.
pub(crate) fn run_step(
    text: String,
    block: Value,
    call: impl FnOnce(Value) -> Result<Value, crate::error::RuntimeError>,
) -> Result<Value, crate::error::RuntimeError> {
    let depth = DEPTH.with(|depth| depth.get());
    let slot = STEPS.with(|steps| {
        let mut steps = steps.borrow_mut();
        steps.push(StepResult {
            text,
            status: StepStatus::Passed,
            message: None,
            millis: 0.0,
            screenshot: None,
            depth,
        });
        steps.len() - 1
    });
    DEPTH.with(|d| d.set(depth + 1));
    if let Some(text) = STEPS.with(|steps| steps.borrow().get(slot).map(|s| s.text.clone())) {
        live_event(
            || serde_json::json!({"event": "step", "text": text, "depth": depth, "status": "running"}),
        );
    }
    let started = Instant::now();
    let outcome = call(block);
    let millis = started.elapsed().as_secs_f64() * 1000.0;
    DEPTH.with(|d| d.set(depth));

    let (status, message) = match &outcome {
        Ok(_) => (StepStatus::Passed, None),
        Err(_) if crate::interpreter::builtins::test_dsl::not_run_marked() => (
            StepStatus::NotRun(crate::interpreter::builtins::test_dsl::peek_not_run()),
            None,
        ),
        Err(error) => (StepStatus::Failed, Some(error_text(error))),
    };
    let screenshot = (status == StepStatus::Failed && enabled())
        .then(crate::interpreter::builtins::browser::screenshot_if_open)
        .flatten();
    live_event(|| {
        let (word, reason) = step_status_json(&status);
        serde_json::json!({
            "event": "step_end", "depth": depth, "status": word, "reason": reason,
            "message": message, "ms": (millis * 1000.0).round() / 1000.0,
        })
    });
    STEPS.with(|steps| {
        if let Some(step) = steps.borrow_mut().get_mut(slot) {
            step.status = status;
            step.message = message;
            step.millis = millis;
            step.screenshot = screenshot;
        }
    });
    outcome
}

/// `SOLI_TEST_STEP_LOG=<file>`: each test and step is appended to the file as
/// a JSON line when it starts and ends, for `/__soli/tests` to show a replay
/// as it runs. Read once; without it, nothing is written.
static STEP_LOG: std::sync::OnceLock<Option<Mutex<std::fs::File>>> = std::sync::OnceLock::new();

fn live_event(event: impl FnOnce() -> serde_json::Value) {
    let log = STEP_LOG.get_or_init(|| {
        let path = crate::platform::env::var("SOLI_TEST_STEP_LOG").ok()?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()
            .map(Mutex::new)
    });
    let Some(log) = log else {
        return;
    };
    let line = event().to_string() + "\n";
    if let Ok(mut file) = log.lock() {
        use std::io::Write as _;
        // ignored: the page that reads the log shows what reached it
        let _ = file.write_all(line.as_bytes());
    }
}

/// A test starts, for the live log.
pub fn live_test_start(suites: &[String], name: &str) {
    live_event(|| serde_json::json!({"event": "test", "suites": suites, "name": name}));
}

/// A test ended, for the live log.
pub fn live_test_end(status: &TestStatus, message: Option<&str>) {
    live_event(|| {
        let (word, reason) = match status {
            TestStatus::Passed => ("passed", None),
            TestStatus::Failed => ("failed", None),
            TestStatus::NotRun(reason) => ("not_run", Some(reason.clone())),
        };
        serde_json::json!({"event": "test_end", "status": word, "reason": reason, "message": message})
    });
}

fn step_status_json(status: &StepStatus) -> (&'static str, Option<String>) {
    match status {
        StepStatus::Passed => ("passed", None),
        StepStatus::Failed => ("failed", None),
        StepStatus::NotRun(reason) => ("not_run", Some(reason.clone())),
        StepStatus::NotReached => ("not_reached", None),
    }
}

/// The steps of a test that did not pass, followed by the ones it declares
/// but never reached (`planned`, read from its source).
pub fn with_unreached(mut steps: Vec<StepResult>, planned: &[String]) -> Vec<StepResult> {
    let reached: Vec<&str> = steps
        .iter()
        .filter(|step| step.depth == 0)
        .map(|step| step.text.as_str())
        .collect();
    // The planned steps are the test's own, in order: those after the last one
    // it reached were never run.
    let mut next = 0;
    for text in &reached {
        if let Some(found) = planned[next..].iter().position(|p| p == text) {
            next += found + 1;
        }
    }
    let unreached: Vec<StepResult> = planned[next..]
        .iter()
        .map(|text| StepResult {
            text: text.clone(),
            status: StepStatus::NotReached,
            message: None,
            millis: 0.0,
            screenshot: None,
            depth: 0,
        })
        .collect();
    steps.extend(unreached);
    steps
}

// --- the reports ---------------------------------------------------------

/// The formats `--reporter` accepts.
pub const FORMATS: &[&str] = &["html", "markdown", "junit", "json"];

/// What `--reporter` asked for.
#[derive(Clone, Debug, Default)]
pub struct ReportOptions {
    pub formats: Vec<String>,
    pub dir: PathBuf,
    /// `[test] ref_url` in `soli.toml`: `{ref}` is replaced by a test's `ref:`.
    pub ref_url: Option<String>,
    /// The application's name, for the report's title.
    pub title: String,
}

fn file_name(format: &str) -> &'static str {
    match format {
        "html" => "index.html",
        "markdown" => "report.md",
        "junit" => "junit.xml",
        _ => "report.json",
    }
}

/// Write the reports asked for; the paths written.
pub fn write_reports(options: &ReportOptions) -> Result<Vec<PathBuf>, String> {
    let mut records = RECORDS
        .lock()
        .map(|records| records.clone())
        .unwrap_or_default();
    records.sort_by(|a, b| a.file.cmp(&b.file).then(a.index.cmp(&b.index)));
    std::fs::create_dir_all(&options.dir)
        .map_err(|e| format!("cannot create {}: {}", options.dir.display(), e))?;
    let mut written = Vec::new();
    for format in &options.formats {
        let text = match format.as_str() {
            "html" => render_html(&records, options),
            "markdown" => render_markdown(&records, options),
            "junit" => render_junit(&records),
            _ => render_json(&records),
        };
        let path = options.dir.join(file_name(format));
        std::fs::write(&path, text)
            .map_err(|e| format!("cannot write {}: {}", path.display(), e))?;
        written.push(path);
    }
    Ok(written)
}

/// A feature: the outermost suite of a file, and the tests under it.
struct Feature<'a> {
    name: &'a str,
    tests: Vec<&'a TestRecord>,
}

fn features(records: &[TestRecord]) -> Vec<Feature<'_>> {
    let mut features: Vec<Feature> = Vec::new();
    for record in records {
        let name = record.suites.first().map(String::as_str).unwrap_or("");
        match features.last_mut() {
            Some(feature)
                if feature.name == name
                    && feature.tests.first().is_some_and(|t| t.file == record.file) =>
            {
                feature.tests.push(record)
            }
            _ => features.push(Feature {
                name,
                tests: vec![record],
            }),
        }
    }
    features
}

impl Feature<'_> {
    /// The edge-case matrix of a group declared with `feature`; `None` for a
    /// plain `describe`, whose tests are not meant to cover them.
    fn edge_cases(&self) -> Option<Vec<test_edges::Coverage>> {
        if !self.tests.first().is_some_and(|t| t.feature) {
            return None;
        }
        let titles: Vec<String> = self.tests.iter().map(|t| scenario_title(t)).collect();
        Some(test_edges::matrix(self.tests.iter().zip(&titles).map(
            |(test, title)| {
                (
                    title.as_str(),
                    test.status == TestStatus::Passed,
                    test.observed.as_slice(),
                )
            },
        )))
    }
}

fn edge_mark(state: &str) -> &'static str {
    match state {
        "covered" => "✓",
        "missing" => "!",
        _ => "?",
    }
}

/// A Mermaid label: in quotes, with what would end it escaped.
fn mermaid_label(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("#quot;"),
            '\n' | '\r' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// The feature as a Mermaid flowchart: the feature, its scenarios coloured by
/// their result, each one's steps in a chain, and its edge cases. GitHub and
/// GitLab draw it in an issue, a merge request or a wiki page.
pub fn feature_mermaid(name: &str, tests: &[&TestRecord]) -> String {
    let mut out = String::from("flowchart LR\n");
    let refs: Vec<&str> = tests
        .iter()
        .flat_map(|t| t.refs.iter().map(String::as_str))
        .fold(Vec::new(), |mut seen, r| {
            if !seen.contains(&r) {
                seen.push(r);
            }
            seen
        });
    let title = if refs.is_empty() {
        name.to_string()
    } else {
        format!("{name} · {}", refs.join(", "))
    };
    out.push_str(&format!("  F[{}]\n", mermaid_label(&title)));
    let class = |status: &TestStatus| match status {
        TestStatus::Passed => "ok",
        TestStatus::Failed => "ko",
        TestStatus::NotRun(_) => "na",
    };
    let step_class = |status: &StepStatus| match status {
        StepStatus::Passed => "ok",
        StepStatus::Failed => "ko",
        _ => "na",
    };
    for (i, test) in tests.iter().enumerate() {
        let mark = match test.status {
            TestStatus::Passed => "✓",
            TestStatus::Failed => "✗",
            TestStatus::NotRun(_) => "–",
        };
        out.push_str(&format!(
            "  F --> S{i}[{}]:::{}\n",
            mermaid_label(&format!("{mark} {}", scenario_title(test))),
            class(&test.status)
        ));
        let mut previous = format!("S{i}");
        for (j, step) in test.steps.iter().filter(|s| s.depth == 0).enumerate() {
            let (mark, _) = step_mark(&step.status);
            let id = format!("S{i}_{j}");
            let arrow = if matches!(step.status, StepStatus::NotReached | StepStatus::NotRun(_)) {
                "-.->"
            } else {
                "-->"
            };
            out.push_str(&format!(
                "  {previous} {arrow} {id}[{}]:::{}\n",
                mermaid_label(&format!("{mark} {}", step.text)),
                step_class(&step.status)
            ));
            previous = id;
        }
    }
    let feature = Feature {
        name,
        tests: tests.to_vec(),
    };
    if let Some(rows) = feature.edge_cases() {
        out.push_str("  subgraph E[\"Edge cases\"]\n");
        for (k, row) in rows.iter().enumerate() {
            let state = row.state();
            let detail = match state {
                "covered" => row.clues.join(", "),
                _ => row.edge.hint().to_string(),
            };
            let class = match state {
                "covered" => "ok",
                "missing" => "ko",
                _ => "na",
            };
            out.push_str(&format!(
                "    E{k}[{}]:::{class}\n",
                mermaid_label(&format!(
                    "{} {}: {detail}",
                    edge_mark(state),
                    row.edge.title()
                ))
            ));
        }
        out.push_str("  end\n  F -.- E\n");
    }
    out.push_str(
        "  classDef ok fill:#dcfce7,stroke:#15803d,color:#0f172a\n\
  classDef ko fill:#fee2e2,stroke:#b91c1c,color:#0f172a\n\
  classDef na fill:#f3f4f6,stroke:#6b7280,color:#0f172a,stroke-dasharray:4 4\n",
    );
    out
}

/// The scenario's title: the inner suites, then the test.
fn scenario_title(record: &TestRecord) -> String {
    let mut parts: Vec<&str> = record.suites.iter().skip(1).map(String::as_str).collect();
    parts.push(&record.name);
    parts.join(" › ")
}

struct Counts {
    passed: usize,
    failed: usize,
    not_run: usize,
}

fn counts<'a>(records: impl IntoIterator<Item = &'a TestRecord>) -> Counts {
    let mut counts = Counts {
        passed: 0,
        failed: 0,
        not_run: 0,
    };
    for record in records {
        match record.status {
            TestStatus::Passed => counts.passed += 1,
            TestStatus::Failed => counts.failed += 1,
            TestStatus::NotRun(_) => counts.not_run += 1,
        }
    }
    counts
}

fn ref_link(reference: &str, options: &ReportOptions) -> Option<String> {
    options
        .ref_url
        .as_ref()
        .map(|url| url.replace("{ref}", &url_component(reference)))
}

fn url_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("")
}

fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn now_utc() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H:%M UTC").to_string()
}

fn status_word(status: &TestStatus) -> &'static str {
    match status {
        TestStatus::Passed => "passed",
        TestStatus::Failed => "failed",
        TestStatus::NotRun(_) => "not run",
    }
}

fn step_mark(status: &StepStatus) -> (&'static str, &'static str) {
    match status {
        StepStatus::Passed => ("✓", "passed"),
        StepStatus::Failed => ("✗", "failed"),
        StepStatus::NotRun(_) => ("–", "not run"),
        StepStatus::NotReached => ("·", "not reached"),
    }
}

fn render_html(records: &[TestRecord], options: &ReportOptions) -> String {
    let total = counts(records);
    let mut out = String::new();
    let title = html_escape(&options.title);
    out.push_str(&format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<title>{title} — what the application does</title>\n<style>{CSS}</style>\n</head>\n<body>\n\
<header><h1>{title}</h1><p class=\"sub\">What the application does, checked on {date}</p>\n\
<p class=\"totals\"><span class=\"pill passed\">{p} passed</span> \
<span class=\"pill failed\">{f} failed</span> <span class=\"pill not-run\">{n} not run</span></p>\
</header>\n<main>\n",
        date = now_utc(),
        p = total.passed,
        f = total.failed,
        n = total.not_run,
    ));
    for feature in features(records) {
        let c = counts(feature.tests.iter().copied());
        let state = if c.failed > 0 { "failed" } else { "passed" };
        out.push_str(&format!(
            "<section class=\"feature {state}\">\n<h2>{name}</h2>\n<p class=\"meta\">{p} of {t} \
scenario(s) pass · <code>{file}</code></p>\n",
            name = html_escape(feature.name),
            p = c.passed,
            t = feature.tests.len(),
            file = html_escape(&feature.tests[0].file),
        ));
        for record in &feature.tests {
            let class = match record.status {
                TestStatus::Passed => "passed",
                TestStatus::Failed => "failed",
                TestStatus::NotRun(_) => "not-run",
            };
            let open = if record.status == TestStatus::Failed {
                " open"
            } else {
                ""
            };
            out.push_str(&format!(
                "<details class=\"scenario {class}\"{open}>\n<summary><span class=\"mark\"></span>\
<span class=\"title\">{title}</span>",
                title = html_escape(&scenario_title(record)),
            ));
            for reference in &record.refs {
                match ref_link(reference, options) {
                    Some(url) => {
                        out.push_str(&format!(
                            " <a class=\"ref\" href=\"{}\">{}</a>",
                            html_escape(&url),
                            html_escape(reference)
                        ));
                    }
                    None => {
                        out.push_str(&format!(
                            " <span class=\"ref\">{}</span>",
                            html_escape(reference)
                        ));
                    }
                }
            }
            out.push_str(&format!(
                " <span class=\"status\">{}</span></summary>\n",
                status_word(&record.status)
            ));
            if !record.steps.is_empty() {
                out.push_str("<ol class=\"steps\">\n");
                for step in &record.steps {
                    let (mark, word) = step_mark(&step.status);
                    out.push_str(&format!("<li class=\"step {cls}\" style=\"margin-left:{indent}em\" title=\"{word}\">\
<span class=\"mark\">{mark}</span><span>{text}</span>",
                        cls = word.replace(' ', "-"),
                        indent = step.depth * 2,
                        text = html_escape(&step.text),
                    ));
                    if let Some(message) = &step.message {
                        out.push_str(&format!(
                            "<pre class=\"why\">{}</pre>",
                            html_escape(message)
                        ));
                    }
                    if let Some(png) = &step.screenshot {
                        out.push_str(&format!(
                            "<img class=\"shot\" alt=\"The page when this step failed\" \
src=\"data:image/png;base64,{}\">",
                            base64(png)
                        ));
                    }
                    out.push_str("</li>\n");
                }
                out.push_str("</ol>\n");
            }
            let step_failed = record
                .steps
                .iter()
                .any(|step| step.status == StepStatus::Failed);
            match (&record.status, &record.message) {
                (TestStatus::NotRun(reason), _) => {
                    out.push_str(&format!(
                        "<p class=\"why-not\">{}</p>\n",
                        html_escape(reason)
                    ));
                }
                (TestStatus::Failed, Some(message)) if !step_failed => {
                    out.push_str(&format!(
                        "<pre class=\"why\">{}</pre>\n",
                        html_escape(message)
                    ));
                }
                _ => {}
            }
            if !step_failed {
                if let Some(png) = &record.failure_png {
                    out.push_str(&format!(r#"<img class="shot" alt="Browser at failure" src="data:image/png;base64,{}">"#,base64(png)));
                }
            }
            out.push_str("</details>\n");
        }
        if let Some(rows) = feature.edge_cases() {
            out.push_str(
                "<h3>Edge cases</h3>\n<p class=\"meta\">Deduced from what the passing scenarios \
observed: the answers they received, the errors they caught.</p>\n<table class=\"edges\">\n",
            );
            for row in &rows {
                let state = row.state();
                let (by, clue) = match state {
                    "covered" => (row.by.join(" · "), row.clues.join(", ")),
                    _ => (String::new(), row.edge.hint().to_string()),
                };
                out.push_str(&format!(
                    "<tr class=\"{cls}\"><td class=\"mark\">{mark}</td><th scope=\"row\">{title}</th>\
<td>{by}</td><td class=\"clue\">{clue}</td></tr>\n",
                    cls = state.replace('_', "-"),
                    mark = edge_mark(state),
                    title = row.edge.title(),
                    by = html_escape(&by),
                    clue = html_escape(&clue),
                ));
            }
            out.push_str("</table>\n");
        }
        out.push_str("</section>\n");
    }
    out.push_str(include_str!("test_report_controls.html"));
    out.push_str("</main>\n</body>\n</html>\n");
    out
}

const CSS: &str = "
:root{--ok:#15803d;--ko:#b91c1c;--na:#6b7280;--bg:#f8fafc;--card:#fff;--line:#e2e8f0;--text:#0f172a}
@media (prefers-color-scheme:dark){:root{--ok:#4ade80;--ko:#f87171;--na:#9ca3af;--bg:#0b1120;--card:#111827;--line:#1f2937;--text:#e5e7eb}}
*{box-sizing:border-box}body{margin:0;font:16px/1.5 system-ui,-apple-system,Segoe UI,Roboto,sans-serif;background:var(--bg);color:var(--text)}
header,main{max-width:60rem;margin:0 auto;padding:1.5rem}header h1{margin:0;font-size:1.75rem}.sub{margin:.25rem 0 1rem;color:var(--na)}
.pill{display:inline-block;padding:.15rem .6rem;border-radius:999px;font-size:.875rem;font-weight:600;border:1px solid currentColor}
.pill.passed{color:var(--ok)}.pill.failed{color:var(--ko)}.pill.not-run{color:var(--na)}
.feature{background:var(--card);border:1px solid var(--line);border-left:4px solid var(--ok);border-radius:.5rem;padding:1rem 1.25rem;margin:0 0 1rem}
.feature.failed{border-left-color:var(--ko)}.feature h2{margin:0;font-size:1.25rem}.meta{margin:.25rem 0 .75rem;color:var(--na);font-size:.875rem}
.scenario{border-top:1px solid var(--line);padding:.5rem 0}.scenario summary{cursor:pointer;list-style:none;display:flex;gap:.5rem;align-items:baseline;flex-wrap:wrap}
.scenario summary::-webkit-details-marker{display:none}.scenario .title{font-weight:600;flex:1}
.scenario>summary .mark::before{content:'✓';color:var(--ok);font-weight:700}.scenario.failed>summary .mark::before{content:'✗';color:var(--ko)}.scenario.not-run>summary .mark::before{content:'–';color:var(--na)}
.status{font-size:.8rem;color:var(--na)}.ref{font-size:.8rem;padding:0 .4rem;border:1px solid var(--line);border-radius:.25rem;color:inherit;text-decoration:none}
.steps{list-style:none;margin:.5rem 0 0;padding:0 0 0 1.5rem}.step{padding:.15rem 0;display:flex;gap:.5rem;flex-wrap:wrap}.step .mark{flex:none;width:1.1em;font-weight:700}.step .why,.step .shot{flex-basis:100%}
.step.passed .mark{color:var(--ok)}.step.failed{color:var(--ko)}.step.not-run,.step.not-reached{color:var(--na)}
.why{white-space:pre-wrap;font-size:.8rem;background:var(--bg);border:1px solid var(--line);border-radius:.25rem;padding:.5rem;margin:.35rem 0;color:var(--text)}
.why-not{color:var(--na);font-size:.875rem;margin:.35rem 0 0 1.5rem}.shot{display:block;max-width:100%;margin:.5rem 0;border:1px solid var(--line);border-radius:.25rem}
code{font-size:.8rem}
h3{font-size:1rem;margin:1.25rem 0 0}.edges{width:100%;border-collapse:collapse;font-size:.875rem}
.edges td,.edges th{text-align:left;padding:.35rem .5rem .35rem 0;border-top:1px solid var(--line);vertical-align:top}.edges th{font-weight:600;white-space:nowrap}
.edges .mark{width:1.5em;font-weight:700}.edges .covered .mark{color:var(--ok)}.edges .missing .mark,.edges .missing .clue{color:var(--ko)}.edges .to-check{color:var(--na)}
.edges .clue{font-family:ui-monospace,monospace;font-size:.8rem}
";

fn render_markdown(records: &[TestRecord], options: &ReportOptions) -> String {
    let total = counts(records);
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", options.title));
    out.push_str(&format!(
        "What the application does, checked on {}: **{} passed**, **{} failed**, {} not run.\n\n",
        now_utc(),
        total.passed,
        total.failed,
        total.not_run
    ));
    for feature in features(records) {
        let c = counts(feature.tests.iter().copied());
        out.push_str(&format!("## {}\n\n", feature.name));
        out.push_str(&format!(
            "{} of {} scenario(s) pass · `{}`\n\n",
            c.passed,
            feature.tests.len(),
            feature.tests[0].file
        ));
        for record in &feature.tests {
            let mark = match record.status {
                TestStatus::Passed => "✅",
                TestStatus::Failed => "❌",
                TestStatus::NotRun(_) => "⏸️",
            };
            let mut refs = String::new();
            for reference in &record.refs {
                match ref_link(reference, options) {
                    Some(url) => {
                        refs.push_str(&format!(" [{reference}]({url})"));
                    }
                    None => {
                        refs.push_str(&format!(" `{reference}`"));
                    }
                }
            }
            out.push_str(&format!("### {mark} {}{refs}\n\n", scenario_title(record)));
            for step in &record.steps {
                let (mark, word) = step_mark(&step.status);
                let indent = "  ".repeat(step.depth);
                let text = match step.status {
                    StepStatus::Passed => step.text.clone(),
                    _ => format!("{} _({word})_", step.text),
                };
                out.push_str(&format!("{indent}- {mark} {text}\n"));
                if let Some(message) = &step.message {
                    out.push_str(&format!("{indent}  > {}\n", first_line(message)));
                }
            }
            if !record.steps.is_empty() {
                out.push('\n');
            }
            let step_failed = record
                .steps
                .iter()
                .any(|step| step.status == StepStatus::Failed);
            match (&record.status, &record.message) {
                (TestStatus::NotRun(reason), _) => {
                    out.push_str(&format!("_Not run: {reason}_\n\n"));
                }
                (TestStatus::Failed, Some(message)) if !step_failed => {
                    out.push_str(&format!("> {}\n\n", first_line(message)));
                }
                _ => {}
            }
        }
        if let Some(rows) = feature.edge_cases() {
            out.push_str("#### Edge cases\n\n| | Case | Covered by | Seen |\n|---|---|---|---|\n");
            for row in &rows {
                let state = row.state();
                let (by, clue) = match state {
                    "covered" => (row.by.join(" · "), row.clues.join(", ")),
                    _ => (String::new(), row.edge.hint().to_string()),
                };
                out.push_str(&format!(
                    "| {} | {} | {} | {} |\n",
                    edge_mark(state),
                    row.edge.title(),
                    by.replace('|', "\\|"),
                    clue.replace('|', "\\|")
                ));
            }
            out.push('\n');
        }
        out.push_str(&format!(
            "```mermaid\n{}```\n\n",
            feature_mermaid(feature.name, &feature.tests)
        ));
    }
    out
}

/// Pass only test identities and outcomes to the CI parent. Failure messages,
/// step text and skip reasons may include private application data.
pub fn ci_cases() -> Vec<serde_json::Value> {
    let Ok(mut records) = RECORDS.lock() else {
        return Vec::new();
    };
    records.sort_by(|a, b| a.file.cmp(&b.file).then(a.index.cmp(&b.index)));
    records
        .iter()
        .map(|record| {
            let status = match record.status {
                TestStatus::Passed => "passed",
                TestStatus::Failed => "failed",
                TestStatus::NotRun(_) => "skipped",
            };
            serde_json::json!({"file":record.file,"class":record.suites.join(" › "),
            "name":record.name,"status":status,"ms":record.millis,"assertions":record.assertions})
        })
        .collect()
}

pub fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Not allowed in XML 1.0 at all.
            '\u{fffe}' | '\u{ffff}' => {}
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

/// JUnit XML: what GitLab's merge request widget, GitHub Actions test
/// reporters, Jenkins and Jira test-management imports read.
fn render_junit(records: &[TestRecord]) -> String {
    let total = counts(records);
    let total_seconds: f64 = records.iter().map(|r| r.millis).sum::<f64>() / 1000.0;
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(&format!(
        "<testsuites tests=\"{}\" failures=\"{}\" skipped=\"{}\" time=\"{:.3}\">\n",
        records.len(),
        total.failed,
        total.not_run,
        total_seconds
    ));
    let mut files: Vec<&str> = records.iter().map(|r| r.file.as_str()).collect();
    files.dedup();
    for file in files {
        let tests: Vec<&TestRecord> = records.iter().filter(|r| r.file == file).collect();
        let c = counts(tests.iter().copied());
        let seconds: f64 = tests.iter().map(|r| r.millis).sum::<f64>() / 1000.0;
        out.push_str(&format!("  <testsuite name=\"{}\" tests=\"{}\" failures=\"{}\" skipped=\"{}\" time=\"{:.3}\">\n",
            xml_escape(file),
            tests.len(),
            c.failed,
            c.not_run,
            seconds
        ));
        for record in tests {
            out.push_str(&format!(
                "    <testcase classname=\"{}\" name=\"{}\" file=\"{}\" time=\"{:.3}\">",
                xml_escape(&record.suites.join(" › ")),
                xml_escape(&record.name),
                xml_escape(&record.file),
                record.millis / 1000.0
            ));
            if !record.refs.is_empty() {
                out.push_str("\n      <properties>");
                for reference in &record.refs {
                    out.push_str(&format!(
                        "\n        <property name=\"ref\" value=\"{}\"/>",
                        xml_escape(reference)
                    ));
                }
                out.push_str("\n      </properties>");
            }
            match (&record.status, &record.message) {
                (TestStatus::Failed, message) => {
                    let message = message.as_deref().unwrap_or("failed");
                    out.push_str(&format!(
                        "\n      <failure message=\"{}\">{}</failure>",
                        xml_escape(first_line(message)),
                        xml_escape(message)
                    ));
                }
                (TestStatus::NotRun(reason), _) => {
                    out.push_str(&format!(
                        "\n      <skipped message=\"{}\"/>",
                        xml_escape(reason)
                    ));
                }
                _ => {}
            }
            if !record.steps.is_empty() {
                let mut lines = String::new();
                for step in &record.steps {
                    let (mark, _) = step_mark(&step.status);
                    lines.push_str(&format!(
                        "{}{mark} {}\n",
                        "  ".repeat(step.depth),
                        step.text
                    ));
                }
                out.push_str(&format!(
                    "\n      <system-out>{}</system-out>",
                    xml_escape(&lines)
                ));
            }
            out.push_str("\n    </testcase>\n");
        }
        out.push_str("  </testsuite>\n");
    }
    out.push_str("</testsuites>\n");
    out
}

fn render_json(records: &[TestRecord]) -> String {
    let tests: Vec<serde_json::Value> = records
        .iter()
        .map(|record| {
            let (status, reason) = match &record.status {
                TestStatus::Passed => ("passed", None),
                TestStatus::Failed => ("failed", None),
                TestStatus::NotRun(reason) => ("not_run", Some(reason.clone())),
            };
            serde_json::json!({
                "file": record.file,
                "suites": record.suites,
                "name": record.name,
                "refs": record.refs,
                "status": status,
                "reason": reason,
                "message": record.message,
                "assertions": record.assertions,
                "ms": (record.millis * 1000.0).round() / 1000.0,
                "feature": record.feature,
                "edges": record.observed.iter().map(|o| serde_json::json!({
                    "case": o.edge.key(),
                    "clue": o.clue,
                })).collect::<Vec<_>>(),
                "steps": record.steps.iter().map(|step| {
                    let (status, reason) = step_status_json(&step.status);
                    serde_json::json!({
                        "text": step.text,
                        "status": status,
                        "reason": reason,
                        "message": step.message,
                        "depth": step.depth,
                        "ms": (step.millis * 1000.0).round() / 1000.0,
                    })
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    // Per feature, the cases its passing scenarios covered and the ones none
    // did: what an agent, or a person, writes the next scenarios from.
    let features: Vec<serde_json::Value> = features(records)
        .iter()
        .filter_map(|feature| {
            let rows = feature.edge_cases()?;
            let mut refs: Vec<&str> = Vec::new();
            for reference in feature.tests.iter().flat_map(|t| &t.refs) {
                if !refs.contains(&reference.as_str()) {
                    refs.push(reference);
                }
            }
            Some(serde_json::json!({
                "name": feature.name,
                "file": feature.tests[0].file,
                "refs": refs,
                "edge_cases": rows.iter().map(|row| serde_json::json!({
                    "case": row.edge.key(),
                    "title": row.edge.title(),
                    "state": row.state(),
                    "by": row.by,
                    "clues": row.clues,
                    "hint": (row.state() != "covered").then(|| row.edge.hint()),
                })).collect::<Vec<_>>(),
            }))
        })
        .collect();
    let c = counts(records);
    let report = serde_json::json!({
        "summary": { "passed": c.passed, "failed": c.failed, "not_run": c.not_run },
        "features": features,
        "tests": tests,
    });
    serde_json::to_string_pretty(&report).unwrap_or_default() + "\n"
}

/// The edge-case matrix of a feature's tests, `None` unless it is a `feature`.
pub fn edge_matrix(name: &str, tests: &[&TestRecord]) -> Option<Vec<test_edges::Coverage>> {
    Feature {
        name,
        tests: tests.to_vec(),
    }
    .edge_cases()
}

/// The tests of a `report.json`, as the run recorded them (screenshots aside).
pub fn records_from_json(text: &str) -> Vec<TestRecord> {
    let Ok(report) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let strings = |value: &serde_json::Value| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    };
    let text_of = |value: &serde_json::Value| value.as_str().map(str::to_string);
    report["tests"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, test)| {
            let reason = text_of(&test["reason"]).unwrap_or_default();
            TestRecord {
                file: text_of(&test["file"]).unwrap_or_default(),
                suites: strings(&test["suites"]),
                name: text_of(&test["name"]).unwrap_or_default(),
                refs: strings(&test["refs"]),
                status: match test["status"].as_str() {
                    Some("passed") => TestStatus::Passed,
                    Some("failed") => TestStatus::Failed,
                    _ => TestStatus::NotRun(reason),
                },
                message: text_of(&test["message"]),
                assertions: test["assertions"].as_u64().unwrap_or_default(),
                millis: test["ms"].as_f64().unwrap_or(0.0),
                steps: test["steps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|step| StepResult {
                        text: text_of(&step["text"]).unwrap_or_default(),
                        status: match step["status"].as_str() {
                            Some("passed") => StepStatus::Passed,
                            Some("failed") => StepStatus::Failed,
                            Some("not_run") => {
                                StepStatus::NotRun(text_of(&step["reason"]).unwrap_or_default())
                            }
                            _ => StepStatus::NotReached,
                        },
                        message: text_of(&step["message"]),
                        millis: step["ms"].as_f64().unwrap_or(0.0),
                        screenshot: None,
                        depth: step["depth"].as_u64().unwrap_or(0) as usize,
                    })
                    .collect(),
                failure_png: None,
                observed: test["edges"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|edge| {
                        Some(test_edges::Observation {
                            edge: test_edges::Edge::from_key(edge["case"].as_str()?)?,
                            clue: text_of(&edge["clue"])?,
                        })
                    })
                    .collect(),
                feature: test["feature"].as_bool().unwrap_or(false),
                index,
            }
        })
        .collect()
}

/// `text` in at most `lines` lines of `width` characters, the last one cut
/// with an ellipsis when it does not all fit.
fn wrap(text: &str, width: usize, lines: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let fits = current.chars().count() + 1 + word.chars().count() <= width;
        if current.is_empty() || fits {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(word);
        } else {
            out.push(std::mem::take(&mut current));
            current.push_str(word);
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    if out.len() > lines {
        out.truncate(lines);
        if let Some(last) = out.last_mut() {
            let kept: String = last.chars().take(width.saturating_sub(1)).collect();
            *last = kept + "…";
        }
    }
    for line in &mut out {
        if line.chars().count() > width {
            *line = line
                .chars()
                .take(width.saturating_sub(1))
                .collect::<String>()
                + "…";
        }
    }
    out
}

/// One box of the diagram: its frame, its lines of text, its full text as a
/// tooltip.
fn svg_box(x: i64, y: i64, w: i64, h: i64, class: &str, text: &str, width: usize) -> String {
    let lines = wrap(text, width, 2);
    let mut out = format!(
        "<g class=\"{class}\"><title>{}</title><rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"8\"/>",
        xml_escape(text)
    );
    let first = y + h / 2 - (lines.len() as i64 - 1) * 8 + 4;
    for (i, line) in lines.iter().enumerate() {
        out.push_str(&format!(
            "<text x=\"{}\" y=\"{}\">{}</text>",
            x + 10,
            first + i as i64 * 16,
            xml_escape(line)
        ));
    }
    out.push_str("</g>");
    out
}

/// The feature as an SVG drawing: the same content as [`feature_mermaid`]
/// (the feature, its scenarios coloured by their result, each one's steps in
/// a chain, its edge cases), laid out by Soli so the page needs no script.
pub fn feature_svg(name: &str, tests: &[&TestRecord]) -> String {
    const ROW: i64 = 56;
    const GAP: i64 = 16;
    const STEP_W: i64 = 196;
    let class = |status: &TestStatus| match status {
        TestStatus::Passed => "ok",
        TestStatus::Failed => "ko",
        TestStatus::NotRun(_) => "na",
    };
    let step_class = |status: &StepStatus| match status {
        StepStatus::Passed => "ok",
        StepStatus::Failed => "ko",
        _ => "na",
    };
    let max_steps = tests
        .iter()
        .map(|t| t.steps.iter().filter(|s| s.depth == 0).count())
        .max()
        .unwrap_or(0) as i64;
    let rows = tests.len().max(1) as i64;
    let top = 16;
    let scenarios_h = rows * ROW + (rows - 1) * GAP;
    let matrix = edge_matrix(name, tests);
    let edges_h = matrix
        .as_ref()
        .map_or(0, |rows| 40 + (rows.len() as i64 + 2) / 3 * (44 + 12));
    let width = (560 + max_steps * (STEP_W + 32)).max(16 + 3 * 272);
    let height = top + scenarios_h + 16 + edges_h + 16;
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" class=\"feature-diagram\" viewBox=\"0 0 {width} {height}\" width=\"{width}\" height=\"{height}\" role=\"img\" aria-label=\"{label}\">\
<style>text{{font:13px system-ui,sans-serif;fill:#0f172a}}rect{{stroke-width:2}}.ok rect{{fill:#dcfce7;stroke:#15803d}}.ko rect{{fill:#fee2e2;stroke:#b91c1c}}.na rect{{fill:#f3f4f6;stroke:#6b7280;stroke-dasharray:5 4}}.feature rect{{fill:#e2e8f0;stroke:#0f172a}}.feature text{{font-weight:600}}path{{fill:none;stroke:#64748b;stroke-width:1.5}}path.dashed{{stroke-dasharray:5 4}}.heading{{font-weight:600}}</style>\
<rect x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\" fill=\"#ffffff\"/>",
        label = xml_escape(&format!("Diagram of the feature {name}")),
    );
    let feature_y = top + scenarios_h / 2 - 32;
    let mut refs: Vec<&str> = Vec::new();
    for reference in tests.iter().flat_map(|t| &t.refs) {
        if !refs.contains(&reference.as_str()) {
            refs.push(reference);
        }
    }
    let title = if refs.is_empty() {
        name.to_string()
    } else {
        format!("{name} · {}", refs.join(", "))
    };
    let mut lines = String::new();
    let mut boxes = svg_box(16, feature_y, 220, 64, "feature", &title, 30);
    for (i, test) in tests.iter().enumerate() {
        let y = top + i as i64 * (ROW + GAP);
        let mid = y + ROW / 2;
        lines.push_str(&format!(
            "<path d=\"M236 {} H258 V{mid} H280\"/>",
            feature_y + 32
        ));
        let mark = match test.status {
            TestStatus::Passed => "✓",
            TestStatus::Failed => "✗",
            TestStatus::NotRun(_) => "–",
        };
        boxes.push_str(&svg_box(
            280,
            y,
            248,
            ROW,
            class(&test.status),
            &format!("{mark} {}", scenario_title(test)),
            34,
        ));
        let mut x = 528;
        for step in test.steps.iter().filter(|s| s.depth == 0) {
            let dashed = if matches!(step.status, StepStatus::NotReached | StepStatus::NotRun(_)) {
                " class=\"dashed\""
            } else {
                ""
            };
            lines.push_str(&format!("<path{dashed} d=\"M{x} {mid} H{}\"/>", x + 32));
            let (mark, _) = step_mark(&step.status);
            boxes.push_str(&svg_box(
                x + 32,
                y,
                STEP_W,
                ROW,
                step_class(&step.status),
                &format!("{mark} {}", step.text),
                27,
            ));
            x += 32 + STEP_W;
        }
    }
    if let Some(rows) = matrix {
        let y0 = top + scenarios_h + 16;
        boxes.push_str(&format!(
            "<text class=\"heading\" x=\"16\" y=\"{}\">Edge cases</text>",
            y0 + 20
        ));
        for (k, row) in rows.iter().enumerate() {
            let state = row.state();
            let x = 16 + (k as i64 % 3) * 272;
            let y = y0 + 36 + (k as i64 / 3) * 56;
            let detail = match state {
                "covered" => row.clues.join(", "),
                _ => row.edge.hint().to_string(),
            };
            let class = match state {
                "covered" => "ok",
                "missing" => "ko",
                _ => "na",
            };
            boxes.push_str(&svg_box(
                x,
                y,
                256,
                44,
                class,
                &format!("{} {}: {detail}", edge_mark(state), row.edge.title()),
                35,
            ));
        }
    }
    out.push_str(&lines);
    out.push_str(&boxes);
    out.push_str("</svg>");
    out
}

/// The path a report names a spec file by: relative to the working directory.
pub fn display_file(file: &Path) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|dir| file.strip_prefix(dir).ok().map(Path::to_path_buf))
        .unwrap_or_else(|| file.to_path_buf())
        .display()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(text: &str, status: StepStatus) -> StepResult {
        StepResult {
            text: text.into(),
            status,
            message: None,
            millis: 0.0,
            screenshot: None,
            depth: 0,
        }
    }

    #[test]
    fn steps_after_the_last_one_reached_are_listed_as_not_reached() {
        let planned = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let steps = with_unreached(
            vec![step("a", StepStatus::Passed), step("b", StepStatus::Failed)],
            &planned,
        );
        let shown: Vec<(&str, &StepStatus)> =
            steps.iter().map(|s| (s.text.as_str(), &s.status)).collect();
        assert_eq!(
            shown,
            vec![
                ("a", &StepStatus::Passed),
                ("b", &StepStatus::Failed),
                ("c", &StepStatus::NotReached)
            ]
        );
    }

    #[test]
    fn a_step_run_twice_or_out_of_plan_adds_nothing_unreached() {
        let planned = vec!["a".to_string()];
        let steps = with_unreached(
            vec![step("a", StepStatus::Passed), step("z", StepStatus::Passed)],
            &planned,
        );
        assert_eq!(steps.len(), 2);
        assert!(steps.iter().all(|s| s.status == StepStatus::Passed));
    }

    #[test]
    fn a_reference_is_put_in_the_url_encoded() {
        let options = ReportOptions {
            ref_url: Some("https://tracker.example/browse/{ref}".into()),
            ..ReportOptions::default()
        };
        assert_eq!(
            ref_link("PROJ-42", &options).as_deref(),
            Some("https://tracker.example/browse/PROJ-42")
        );
        assert_eq!(
            ref_link("#12 a", &options).as_deref(),
            Some("https://tracker.example/browse/%2312%20a")
        );
        assert_eq!(ref_link("PROJ-42", &ReportOptions::default()), None);
    }

    #[test]
    fn a_message_loses_its_own_position_and_nothing_else() {
        let span = crate::span::Span::new(0, 1, 26, 7);
        let error = crate::error::RuntimeError::General {
            message: "expected the meeting at 10:30".into(),
            span,
        };
        assert_eq!(error_text(&error), "expected the meeting at 10:30");
    }

    #[test]
    fn junit_escapes_and_drops_what_xml_cannot_hold() {
        assert_eq!(xml_escape("a<b & \"c\"\u{1}"), "a&lt;b &amp; &quot;c&quot;");
    }
}
