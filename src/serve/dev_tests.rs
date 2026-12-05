//! `/__soli/tests`, under `--dev` only: the application's features, their
//! scenarios and steps, read from `tests/**/*_spec.sl` without running them,
//! with the last result each scenario had; a diagram of each feature and the
//! edge cases its scenarios cover; and a button that replays a scenario, or a
//! whole feature, in a `soli test` subprocess on the test database, its steps
//! shown as they run.
//!
//! A replay is `soli test <file> --only "<path>" --reporter=json` run in the
//! application's folder, as a terminal would run it: the variables the server
//! read from `.env` are taken out of its environment, so `.env.test` names
//! the database, never the development one. Its report lands in
//! `tmp/test-report/runs/<id>/`, and the page reads the newest result of each
//! scenario across those and `tmp/test-report/report.json`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use hyper::{Response, StatusCode};

use crate::interpreter::builtins::test_dsl::TestSuite;
use crate::interpreter::builtins::test_report::{
    self, StepResult, StepStatus, TestRecord, TestStatus,
};

use super::dev_bar::html_escape;
use super::operator_shell::{self, Extras, Section};
use super::{full, html_ok, Bytes, ResponseBody};

const PATH_SEPARATOR: &str = crate::interpreter::builtins::test_progress::PATH_SEPARATOR;

const INTRO: &str = "What the application does, read from <code>tests/</code>, with the last \
result of each scenario. A replay runs <code>soli test --only</code> on the test database \
(<code>.env.test</code>).";

/// The replay running now, if one is: two at once would reset the same test
/// database under each other.
static RUNNING: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn is_tests_path(path: &str) -> bool {
    path == "/__soli/tests" || path.starts_with("/__soli/tests/")
}

/// Answer a `/__soli/tests` request. `dev_routes` has already checked the
/// peer, the host and, for a POST, the origin.
pub(crate) fn handle(method: &str, path: &str, query: Option<&str>) -> Response<ResponseBody> {
    let params = query
        .map(crate::interpreter::builtins::server::parse_query_string)
        .unwrap_or_default();
    let param = |name: &str| params.get(name).cloned().unwrap_or_default();
    match (method, path) {
        ("GET", "/__soli/tests") => html_ok(index_page(&app_root())),
        ("GET", "/__soli/tests/feature") => {
            html_ok(feature_page(&app_root(), &param("file"), &param("name")))
        }
        ("POST", "/__soli/tests/run") => start_run(
            &app_root(),
            &param("file"),
            &param("only"),
            param("headed") == "1",
        ),
        ("GET", _) => match path.strip_prefix("/__soli/tests/runs/") {
            Some(id) if valid_id(id) => run_page(&app_root(), id),
            _ => not_found(),
        },
        _ => not_found(),
    }
}

fn not_found() -> Response<ResponseBody> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header("Content-Type", "text/plain; charset=utf-8")
        .body(full(Bytes::from("Not found")))
        .unwrap_or_else(|_| html_ok(String::new()))
}

/// The application's folder: two up from its views.
fn app_root() -> PathBuf {
    crate::interpreter::builtins::template::get_template_cache()
        .ok()
        .and_then(|cache| Some(cache.views_dir().parent()?.parent()?.to_path_buf()))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default()
}

// --- what the specs declare ----------------------------------------------

/// A test as its file declares it.
struct Scenario {
    /// Its suites, then its name.
    path: Vec<String>,
    refs: Vec<String>,
    planned: Vec<String>,
}

impl Scenario {
    fn key(&self) -> String {
        self.path.join(PATH_SEPARATOR)
    }

    fn title(&self) -> String {
        self.path[1..].join(PATH_SEPARATOR)
    }
}

/// An outermost suite of a spec file.
struct Group {
    file: String,
    name: String,
    is_feature: bool,
    scenarios: Vec<Scenario>,
}

fn spec_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            spec_files(&path, out);
        } else if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with("_spec.sl"))
        {
            out.push(path);
        }
    }
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn collect(suite: &TestSuite, outer: &[String], refs: &[String], out: &mut Vec<Scenario>) {
    let mut path = outer.to_vec();
    path.push(suite.name.clone());
    let mut suite_refs = refs.to_vec();
    for reference in &suite.refs {
        if !suite_refs.contains(reference) {
            suite_refs.push(reference.clone());
        }
    }
    for test in &suite.tests {
        let mut test_path = path.clone();
        test_path.push(test.name.clone());
        let mut test_refs = suite_refs.clone();
        for reference in &test.refs {
            if !test_refs.contains(reference) {
                test_refs.push(reference.clone());
            }
        }
        out.push(Scenario {
            path: test_path,
            refs: test_refs,
            planned: test.steps.clone(),
        });
    }
    for nested in &suite.nested_suites {
        collect(nested, &path, &suite_refs, out);
    }
}

/// Every group of every spec file, and the files that could not be read.
fn outline(root: &Path) -> (Vec<Group>, Vec<String>) {
    let mut files = Vec::new();
    spec_files(&root.join("tests"), &mut files);
    let mut groups = Vec::new();
    let mut problems = Vec::new();
    for path in files {
        let file = relative(root, &path);
        let source = match std::fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) => {
                problems.push(format!("{file}: {error}"));
                continue;
            }
        };
        match crate::spec_outline(&source) {
            Ok(suites) => {
                for suite in suites {
                    let mut scenarios = Vec::new();
                    collect(&suite, &[], &[], &mut scenarios);
                    groups.push(Group {
                        file: file.clone(),
                        name: suite.name.clone(),
                        is_feature: suite.is_feature,
                        scenarios,
                    });
                }
            }
            Err(why) => problems.push(format!("{file}: {}", why.join("; "))),
        }
    }
    (groups, problems)
}

// --- what the runs found ---------------------------------------------------

/// The newest result of each test, by file and path, across the last full
/// report and the replays.
fn last_results(root: &Path) -> HashMap<(String, String), TestRecord> {
    let reports = root.join("tmp/test-report");
    let mut sources: Vec<PathBuf> = vec![reports.join("report.json")];
    if let Ok(runs) = std::fs::read_dir(reports.join("runs")) {
        sources.extend(runs.filter_map(|e| e.ok().map(|e| e.path().join("report.json"))));
    }
    let mut newest: HashMap<(String, String), (SystemTime, TestRecord)> = HashMap::new();
    for source in sources {
        let Ok(modified) = std::fs::metadata(&source).and_then(|m| m.modified()) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&source) else {
            continue;
        };
        for record in test_report::records_from_json(&text) {
            let file = record.file.trim_start_matches("./").to_string();
            let mut path = record.suites.clone();
            path.push(record.name.clone());
            let key = (file, path.join(PATH_SEPARATOR));
            if newest.get(&key).is_none_or(|(seen, _)| *seen < modified) {
                newest.insert(key, (modified, record));
            }
        }
    }
    newest
        .into_iter()
        .map(|(key, (_, record))| (key, record))
        .collect()
}

/// A scenario as the diagram and the matrix take it: its last result, or its
/// planned steps when it never ran.
fn record_of(
    group: &Group,
    scenario: &Scenario,
    results: &HashMap<(String, String), TestRecord>,
) -> TestRecord {
    if let Some(record) = results.get(&(group.file.clone(), scenario.key())) {
        let mut record = record.clone();
        record.feature = group.is_feature;
        return record;
    }
    TestRecord {
        file: group.file.clone(),
        suites: scenario.path[..scenario.path.len() - 1].to_vec(),
        name: scenario.path.last().cloned().unwrap_or_default(),
        refs: scenario.refs.clone(),
        status: TestStatus::NotRun("not run yet".to_string()),
        message: None,
        millis: 0.0,
        steps: scenario
            .planned
            .iter()
            .map(|text| StepResult {
                text: text.clone(),
                status: StepStatus::NotReached,
                message: None,
                millis: 0.0,
                screenshot: None,
                depth: 0,
            })
            .collect(),
        observed: Vec::new(),
        feature: group.is_feature,
        index: 0,
    }
}

// --- the pages ---------------------------------------------------------------

const CSS: &str = "<style>\
.tfeat{border:1px solid var(--line);border-radius:10px;background:var(--panel);padding:16px 18px;margin:0 0 16px}\
.tfeat .row{display:flex;flex-wrap:wrap;align-items:center;gap:8px 12px}\
.tfeat .row h2{flex:1 1 auto}\
.tscen{border-top:1px solid var(--line);margin-top:12px;padding-top:12px}\
.tscen .row h3{all:unset;flex:1 1 280px;font-weight:600}\
.st{font-weight:700;width:1.2em;display:inline-block}\
.st.running{color:var(--blue)}.st.passed{color:var(--green)}.st.failed{color:var(--red)}.st.not-run,.st.not-reached{color:var(--muted)}\
.tsteps{list-style:none;margin:8px 0 0;padding:0 0 0 24px;display:grid;gap:2px}\
.tsteps li.failed{color:var(--red)}.tsteps li.not-reached,.tsteps li.not-run{color:var(--muted)}\
.why{white-space:pre-wrap;font:12px var(--mono);background:var(--sunken);border:1px solid var(--line);border-radius:6px;padding:8px;margin:6px 0 0}\
.diagram{overflow-x:auto;border:1px solid var(--line);border-radius:10px;background:#fff;margin:0 0 16px}\
.diagram svg{display:block}\
.mermaid{width:100%;height:220px;padding:10px;font:12px var(--mono)}\
.edges td:first-child{width:2em;font-weight:700}\
.edges .covered td:first-child{color:var(--green)}.edges .missing td:first-child,.edges .missing td:last-child{color:var(--red)}.edges .to-check{color:var(--muted)}\
</style>";

fn status_class(status: &TestStatus) -> (&'static str, &'static str, &'static str) {
    match status {
        TestStatus::Passed => ("passed", "✓", "passed"),
        TestStatus::Failed => ("failed", "✗", "failed"),
        TestStatus::NotRun(_) => ("not-run", "–", "not run"),
    }
}

fn step_class(status: &StepStatus) -> (&'static str, &'static str) {
    match status {
        StepStatus::Passed => ("passed", "✓"),
        StepStatus::Failed => ("failed", "✗"),
        StepStatus::NotRun(_) => ("not-run", "–"),
        StepStatus::NotReached => ("not-reached", "·"),
    }
}

fn ref_url(root: &Path) -> Option<String> {
    std::fs::read_to_string(root.join("soli.toml"))
        .ok()?
        .parse::<toml::Value>()
        .ok()?
        .get("test")?
        .get("ref_url")?
        .as_str()
        .map(str::to_string)
}

fn refs_html(refs: &[String], url: Option<&str>) -> String {
    refs.iter()
        .map(|reference| match url {
            Some(url) => format!(
                "<a class=\"tag\" href=\"{}\">{}</a>",
                html_escape(&url.replace("{ref}", &urlencoding::encode(reference))),
                html_escape(reference)
            ),
            None => format!("<span class=\"tag\">{}</span>", html_escape(reference)),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn replay_form(file: &str, only: &str, label: &str, ghost: bool, headed: bool) -> String {
    format!(
        "<form method=\"post\" action=\"/__soli/tests/run?file={}&amp;only={}{}\">\
<button{} type=\"submit\">{}</button></form>",
        urlencoding::encode(file),
        urlencoding::encode(only),
        if headed { "&amp;headed=1" } else { "" },
        if ghost { " class=\"ghost\"" } else { "" },
        html_escape(label)
    )
}

fn is_browser_spec(file: &str) -> bool {
    file.split('/').any(|part| part == "browser")
}

fn running_notice() -> String {
    match RUNNING.lock().ok().and_then(|running| running.clone()) {
        Some(id) => format!(
            "<p class=\"notice\">A replay is running: <a href=\"/__soli/tests/runs/{id}\">follow it</a>.</p>"
        ),
        None => String::new(),
    }
}

fn index_page(root: &Path) -> String {
    let (groups, problems) = outline(root);
    let results = last_results(root);
    let url = ref_url(root);
    let mut body = String::from(CSS);
    body.push_str(&running_notice());
    if !groups.is_empty() && !root.join("tmp/test-report/report.json").exists() {
        body.push_str(
            "<p class=\"notice\">No last result for the scenarios not replayed here: \
<code>soli test --reporter=json</code> writes <code>tmp/test-report/report.json</code>, which \
this page reads.</p>",
        );
    }
    for problem in &problems {
        body.push_str(&format!(
            "<p class=\"notice bad\">{}</p>",
            html_escape(problem)
        ));
    }
    if groups.is_empty() {
        body.push_str(
            "<div class=\"empty\"><b>No spec in tests/</b><span>Write one with \
<code>feature</code>, <code>scenario</code> and <code>step</code>: \
<a href=\"https://solilang.com/docs/testing-acceptance\">Acceptance Specs</a>.</span></div>",
        );
    }
    for group in &groups {
        let records: Vec<TestRecord> = group
            .scenarios
            .iter()
            .map(|s| record_of(group, s, &results))
            .collect();
        let passed = records
            .iter()
            .filter(|r| r.status == TestStatus::Passed)
            .count();
        let mut refs: Vec<String> = Vec::new();
        for reference in group.scenarios.iter().flat_map(|s| &s.refs) {
            if !refs.contains(reference) {
                refs.push(reference.clone());
            }
        }
        let feature_link = format!(
            "/__soli/tests/feature?file={}&amp;name={}",
            urlencoding::encode(&group.file),
            urlencoding::encode(&group.name)
        );
        body.push_str(&format!(
            "<section class=\"tfeat\"><div class=\"row\"><h2>{name}</h2>{refs}\
<span class=\"muted\">{passed} of {total} pass · <code>{file}</code></span>\
<a class=\"btn ghost\" href=\"{feature_link}\">Diagram{edges}</a>{replay}</div>",
            name = html_escape(&group.name),
            refs = refs_html(&refs, url.as_deref()),
            total = records.len(),
            file = html_escape(&group.file),
            edges = if group.is_feature {
                " and edge cases"
            } else {
                ""
            },
            replay = replay_form(&group.file, &group.name, "Replay all", false, false),
        ));
        for (scenario, record) in group.scenarios.iter().zip(&records) {
            let (class, mark, word) = status_class(&record.status);
            body.push_str(&format!(
                "<div class=\"tscen\"><div class=\"row\"><span class=\"st {class}\">{mark}</span>\
<h3>{title}</h3>{refs}<span class=\"muted\">{word}</span>{replay}{headed}</div>",
                title = html_escape(&scenario.title()),
                refs = refs_html(&record.refs, url.as_deref()),
                replay = replay_form(&group.file, &scenario.key(), "Replay", true, false),
                headed = if is_browser_spec(&group.file) {
                    replay_form(
                        &group.file,
                        &scenario.key(),
                        "Replay, browser shown",
                        true,
                        true,
                    )
                } else {
                    String::new()
                },
            ));
            body.push_str(&steps_html(record));
            body.push_str("</div>");
        }
        body.push_str("</section>");
    }
    operator_shell::page(Section::Tests, "Tests", INTRO, &body)
}

fn steps_html(record: &TestRecord) -> String {
    let mut out = String::new();
    if !record.steps.is_empty() {
        out.push_str("<ol class=\"tsteps\">");
        for step in &record.steps {
            let (class, mark) = step_class(&step.status);
            out.push_str(&format!(
                "<li class=\"{class}\" style=\"margin-left:{}em\"><span class=\"st {class}\">{mark}</span>{}",
                step.depth * 2,
                html_escape(&step.text)
            ));
            if let Some(message) = &step.message {
                out.push_str(&format!(
                    "<pre class=\"why\">{}</pre>",
                    html_escape(message)
                ));
            }
            out.push_str("</li>");
        }
        out.push_str("</ol>");
    }
    let step_failed = record.steps.iter().any(|s| s.status == StepStatus::Failed);
    match (&record.status, &record.message) {
        (TestStatus::Failed, Some(message)) if !step_failed => {
            out.push_str(&format!(
                "<pre class=\"why\">{}</pre>",
                html_escape(message)
            ));
        }
        (TestStatus::NotRun(reason), _) if reason != "not run yet" => {
            out.push_str(&format!("<p class=\"muted\">{}</p>", html_escape(reason)));
        }
        _ => {}
    }
    out
}

fn feature_page(root: &Path, file: &str, name: &str) -> String {
    let (groups, _) = outline(root);
    let Some(group) = groups.iter().find(|g| g.file == file && g.name == name) else {
        return operator_shell::page(
            Section::Tests,
            "Tests",
            INTRO,
            "<p class=\"notice bad\">No such feature: it may have been renamed. \
<a href=\"/__soli/tests\">Back to the tests</a>.</p>",
        );
    };
    let results = last_results(root);
    let records: Vec<TestRecord> = group
        .scenarios
        .iter()
        .map(|s| record_of(group, s, &results))
        .collect();
    let refs: Vec<&TestRecord> = records.iter().collect();
    let mut body = String::from(CSS);
    body.push_str(&format!(
        "<div class=\"bar\"><a href=\"/__soli/tests\">← All tests</a><span class=\"grow\"></span>\
<code>{}</code>{}</div>",
        html_escape(&group.file),
        replay_form(&group.file, &group.name, "Replay all", false, false)
    ));
    body.push_str("<div class=\"diagram\">");
    body.push_str(&test_report::feature_svg(&group.name, &refs));
    body.push_str("</div>");
    if let Some(rows) = test_report::edge_matrix(&group.name, &refs) {
        body.push_str(
            "<h3>Edge cases</h3><p class=\"muted\">Deduced from what the passing scenarios \
observed in their last run: the answers they received, the errors they caught.</p>\
<div class=\"table-wrap\"><table class=\"edges\"><thead><tr><th></th><th>Case</th>\
<th>Covered by</th><th>Seen</th></tr></thead><tbody>",
        );
        for row in &rows {
            let state = row.state();
            let (mark, by, seen) = match state {
                "covered" => ("✓", row.by.join(" · "), row.clues.join(", ")),
                "missing" => ("!", String::new(), row.edge.hint().to_string()),
                _ => ("?", String::new(), row.edge.hint().to_string()),
            };
            body.push_str(&format!(
                "<tr class=\"{}\"><td>{mark}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                state.replace('_', "-"),
                row.edge.title(),
                html_escape(&by),
                html_escape(&seen)
            ));
        }
        body.push_str("</tbody></table></div>");
    }
    let mermaid = test_report::feature_mermaid(&group.name, &refs);
    body.push_str(&format!(
        "<h3 style=\"margin-top:20px\">Mermaid</h3><p class=\"muted\">The same diagram, for an issue, a \
merge request or a wiki page: GitHub and GitLab draw a <code>```mermaid</code> block.</p>\
<textarea id=\"mermaid\" class=\"mermaid\" readonly>```mermaid\n{}```</textarea>\
<p><button type=\"button\" onclick=\"navigator.clipboard.writeText(document.getElementById('mermaid').value).then(()=>this.textContent='Copied')\">Copy</button></p>",
        html_escape(&mermaid)
    ));
    operator_shell::page(Section::Tests, &group.name, INTRO, &body)
}

// --- replays -------------------------------------------------------------

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn run_dir(root: &Path, id: &str) -> PathBuf {
    root.join("tmp/test-report/runs").join(id)
}

/// The names `.env` sets: the server read them into its environment, and a
/// replay must start without them, as `soli test` in a terminal would.
fn dotenv_keys(root: &Path) -> Vec<String> {
    std::fs::read_to_string(root.join(".env"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let line = line.strip_prefix("export ").unwrap_or(line);
            if line.starts_with('#') {
                return None;
            }
            let (key, _) = line.split_once('=')?;
            let key = key.trim();
            (!key.is_empty()).then(|| key.to_string())
        })
        .collect()
}

fn redirect(to: &str) -> Response<ResponseBody> {
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header("Location", to)
        .body(full(Bytes::new()))
        .unwrap_or_else(|_| html_ok(String::new()))
}

fn start_run(root: &Path, file: &str, only: &str, headed: bool) -> Response<ResponseBody> {
    let (groups, _) = outline(root);
    let known = groups
        .iter()
        .any(|g| g.file == file && (g.name == only || g.scenarios.iter().any(|s| s.key() == only)));
    if !known {
        return html_ok(operator_shell::page(
            Section::Tests,
            "Tests",
            INTRO,
            "<p class=\"notice bad\">No such scenario in that file: it may have been renamed. \
<a href=\"/__soli/tests\">Back to the tests</a>.</p>",
        ));
    }
    let Ok(mut running) = RUNNING.lock() else {
        return redirect("/__soli/tests");
    };
    if let Some(id) = running.as_ref() {
        return redirect(&format!("/__soli/tests/runs/{id}"));
    }
    let id = format!(
        "{:x}",
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or_default()
    );
    let dir = run_dir(root, &id);
    let started = (|| -> Result<std::process::Child, String> {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let meta = serde_json::json!({"file": file, "only": only, "headed": headed});
        std::fs::write(dir.join("meta.json"), meta.to_string()).map_err(|e| e.to_string())?;
        let log = std::fs::File::create(dir.join("output.log")).map_err(|e| e.to_string())?;
        let log_err = log.try_clone().map_err(|e| e.to_string())?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut command = std::process::Command::new(exe);
        command
            .current_dir(root)
            .args([
                "test",
                file,
                "--only",
                only,
                "--reporter=json",
                "--no-coverage",
            ])
            .arg(format!("--report-dir={}", dir.display()))
            .env("SOLI_TEST_STEP_LOG", dir.join("steps.jsonl"))
            .env_remove("SOLI_PROTECT_ENV")
            .env_remove("APP_ENV")
            .stdin(std::process::Stdio::null())
            .stdout(log)
            .stderr(log_err);
        for key in dotenv_keys(root) {
            command.env_remove(key);
        }
        if is_browser_spec(file) {
            command.arg("--browser");
        }
        if headed {
            command.arg("--headed");
        }
        command.spawn().map_err(|e| e.to_string())
    })();
    match started {
        Ok(mut child) => {
            *running = Some(id.clone());
            let exit_file = dir.join("exit");
            let spawned = std::thread::Builder::new()
                .name("soli-test-replay".into())
                .spawn(move || {
                    let code = child
                        .wait()
                        .ok()
                        .and_then(|status| status.code())
                        .unwrap_or(-1);
                    // ignored: the run page then shows the replay as still running,
                    // and its output says how it ended
                    let _ = std::fs::write(exit_file, code.to_string());
                    if let Ok(mut running) = RUNNING.lock() {
                        *running = None;
                    }
                });
            if spawned.is_err() {
                *running = None;
            }
            redirect(&format!("/__soli/tests/runs/{id}"))
        }
        Err(error) => html_ok(operator_shell::page(
            Section::Tests,
            "Tests",
            INTRO,
            &format!(
                "<p class=\"notice bad\">The replay could not start: {}</p>",
                html_escape(&error)
            ),
        )),
    }
}

/// `soli test`'s output without its colours.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// The tests and steps of a replay's live log, as far as it got.
fn live_html(log: &str) -> String {
    let mut out = String::new();
    let mut open_steps = false;
    let mut step_failed = false;
    let mut pending: Vec<(String, usize)> = Vec::new();
    let close = |out: &mut String, open: &mut bool| {
        if *open {
            out.push_str("</ol>");
            *open = false;
        }
    };
    for line in log.lines() {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match event["event"].as_str() {
            Some("test") => {
                close(&mut out, &mut open_steps);
                step_failed = false;
                let mut path: Vec<String> = event["suites"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|s| s.as_str().map(str::to_string))
                    .collect();
                path.push(event["name"].as_str().unwrap_or_default().to_string());
                out.push_str(&format!(
                    "<div class=\"tscen\"><div class=\"row\"><h3>{}</h3>",
                    html_escape(&path.join(PATH_SEPARATOR))
                ));
                out.push_str("<span class=\"muted\" data-test-state>running…</span></div>");
            }
            Some("test_end") => {
                close(&mut out, &mut open_steps);
                let status = event["status"].as_str().unwrap_or_default();
                let (class, mark) = match status {
                    "passed" => ("passed", "✓ passed"),
                    "failed" => ("failed", "✗ failed"),
                    _ => ("not-run", "– not run"),
                };
                // The heading said "running…": the end replaces it.
                if let Some(at) = out.rfind("<span class=\"muted\" data-test-state>running…</span>")
                {
                    out.replace_range(
                        at..at + "<span class=\"muted\" data-test-state>running…</span>".len(),
                        &format!("<span class=\"st {class}\" style=\"width:auto\">{mark}</span>"),
                    );
                }
                if let (false, "failed", Some(message)) =
                    (step_failed, status, event["message"].as_str())
                {
                    out.push_str(&format!(
                        "<pre class=\"why\">{}</pre>",
                        html_escape(message)
                    ));
                }
                out.push_str("</div>");
            }
            Some("step") => {
                if !open_steps {
                    out.push_str("<ol class=\"tsteps\">");
                    open_steps = true;
                }
                let text = event["text"].as_str().unwrap_or_default().to_string();
                let depth = event["depth"].as_u64().unwrap_or(0) as usize;
                out.push_str(&format!(
                    "<li data-step style=\"margin-left:{}em\"><span class=\"st running\">…</span>{}</li>",
                    depth * 2,
                    html_escape(&text)
                ));
                pending.push((text, depth));
            }
            Some("step_end") => {
                let status = event["status"].as_str().unwrap_or_default();
                step_failed |= status == "failed";
                let (class, mark) = match status {
                    "passed" => ("passed", "✓"),
                    "failed" => ("failed", "✗"),
                    _ => ("not-run", "–"),
                };
                if let Some((text, depth)) = pending.pop() {
                    let running = format!(
                        "<li data-step style=\"margin-left:{}em\"><span class=\"st running\">…</span>{}</li>",
                        depth * 2,
                        html_escape(&text)
                    );
                    let mut done = format!(
                        "<li class=\"{class}\" style=\"margin-left:{}em\"><span class=\"st {class}\">{mark}</span>{}",
                        depth * 2,
                        html_escape(&text)
                    );
                    if let Some(message) = event["message"].as_str() {
                        done.push_str(&format!(
                            "<pre class=\"why\">{}</pre>",
                            html_escape(message)
                        ));
                    }
                    done.push_str("</li>");
                    if let Some(at) = out.rfind(&running) {
                        out.replace_range(at..at + running.len(), &done);
                    }
                }
            }
            _ => {}
        }
    }
    close(&mut out, &mut open_steps);
    out
}

fn run_page(root: &Path, id: &str) -> Response<ResponseBody> {
    let dir = run_dir(root, id);
    let Ok(meta) = std::fs::read_to_string(dir.join("meta.json")) else {
        return not_found();
    };
    let meta: serde_json::Value = serde_json::from_str(&meta).unwrap_or_default();
    let file = meta["file"].as_str().unwrap_or_default();
    let only = meta["only"].as_str().unwrap_or_default();
    let exit = std::fs::read_to_string(dir.join("exit")).ok();
    let log = std::fs::read_to_string(dir.join("steps.jsonl")).unwrap_or_default();
    let mut body = String::from(CSS);
    let state = match exit.as_deref().map(str::trim) {
        None => "<span class=\"tag running\">running on the test database…</span>".to_string(),
        Some("0") => "<span class=\"tag done\">passed</span>".to_string(),
        Some(code) => format!(
            "<span class=\"tag failed\">failed (exit {})</span>",
            html_escape(code)
        ),
    };
    let feature = only.split(PATH_SEPARATOR).next().unwrap_or_default();
    body.push_str(&format!(
        "<div class=\"bar\"><a href=\"/__soli/tests\">← All tests</a>\
<a href=\"/__soli/tests/feature?file={}&amp;name={}\">The feature</a><span class=\"grow\"></span>{state}</div>\
<p class=\"mono muted\">soli test {} --only \"{}\"</p>",
        urlencoding::encode(file),
        urlencoding::encode(feature),
        html_escape(file),
        html_escape(only)
    ));
    let live = live_html(&log);
    if live.is_empty() {
        body.push_str(
            "<p class=\"muted\">Starting: the runner resets the test database first.</p>",
        );
    } else {
        body.push_str(&format!("<section class=\"tfeat\">{live}</section>"));
    }
    if exit.is_some() {
        let output =
            strip_ansi(&std::fs::read_to_string(dir.join("output.log")).unwrap_or_default());
        body.push_str(&format!(
            "<details{}><summary class=\"muted\">Output of soli test</summary><pre class=\"why\">{}</pre></details>",
            if live.is_empty() { " open" } else { "" },
            html_escape(&output)
        ));
    }
    let refresh = if exit.is_none() {
        "<meta http-equiv=\"refresh\" content=\"1\">"
    } else {
        ""
    };
    html_ok(operator_shell::render(
        Section::Tests,
        "Replay",
        INTRO,
        &body,
        &Extras {
            head: refresh,
            aside: "",
        },
        true,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replay_starts_without_what_the_server_read_from_dot_env() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        std::fs::write(
            dir.path().join(".env"),
            "# dev\nSOLIDB_DATABASE=shop_dev\nexport SOLIDB_HOST=http://db:6745\n\nBAD LINE\n",
        )
        .map_err(|e| e.to_string())?;
        assert_eq!(
            dotenv_keys(dir.path()),
            vec!["SOLIDB_DATABASE", "SOLIDB_HOST"]
        );
        Ok(())
    }

    #[test]
    fn the_live_log_marks_each_step_as_it_ends() {
        let log = [
            r#"{"event":"test","suites":["Paying"],"name":"twice"}"#,
            r#"{"event":"step","text":"Given a call","depth":0,"status":"running"}"#,
            r#"{"event":"step_end","depth":0,"status":"passed"}"#,
            r#"{"event":"step","text":"When it is paid twice","depth":0,"status":"running"}"#,
        ]
        .join("\n");
        let html = live_html(&log);
        assert!(html.contains("Paying › twice"));
        assert!(html.contains("<span class=\"st passed\">✓</span>Given a call"));
        assert!(html.contains("<span class=\"st running\">…</span>When it is paid twice"));
        assert!(html.contains("running…"));

        let ended = format!(
            "{log}\n{}\n{}",
            r#"{"event":"step_end","depth":0,"status":"failed","message":"expected 1, got 2"}"#,
            r#"{"event":"test_end","status":"failed","message":"in step: expected 1, got 2"}"#
        );
        let html = live_html(&ended);
        assert!(html.contains("<span class=\"st failed\">✗</span>When it is paid twice"));
        assert!(html.contains("expected 1, got 2"));
        assert!(html.contains("✗ failed"));
        assert!(!html.contains("running…"));
    }

    #[test]
    fn ansi_colours_are_taken_out_of_the_output() {
        assert_eq!(
            strip_ansi("\u{1b}[31m\u{1b}[1m✗\u{1b}[0m 1 failed"),
            "✗ 1 failed"
        );
    }

    #[test]
    fn only_a_hex_id_names_a_replay() {
        assert!(valid_id("19ae2f0c1a2"));
        assert!(!valid_id("../etc"));
        assert!(!valid_id(""));
    }
}
