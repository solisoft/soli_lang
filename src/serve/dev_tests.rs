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
        ("GET", "/__soli/tests") => html_ok(index_page(
            &app_root(),
            &Filter::new(&param("q"), &param("status")),
        )),
        ("GET", "/__soli/tests/file") => html_ok(file_page(&app_root(), &param("file"))),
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
pub(super) fn app_root() -> PathBuf {
    crate::interpreter::builtins::template::get_template_cache()
        .ok()
        .and_then(|cache| Some(cache.views_dir().parent()?.parent()?.to_path_buf()))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default()
}

// --- what the specs declare ----------------------------------------------

/// A test as its file declares it.
#[derive(Clone)]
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
#[derive(Clone)]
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

/// What a spec file declared when it had this size and date: its suites, or
/// why it could not be read.
type Outlined = (SystemTime, u64, Result<Vec<Group>, String>);

/// Each spec file's outline, kept until the file changes: an application with
/// hundreds of spec files would otherwise parse them all for every page.
static OUTLINES: Mutex<Option<HashMap<PathBuf, Outlined>>> = Mutex::new(None);

fn outline_file(root: &Path, path: &Path) -> Result<Vec<Group>, String> {
    let file = relative(root, path);
    let source = std::fs::read_to_string(path).map_err(|error| format!("{file}: {error}"))?;
    let suites =
        crate::spec_outline(&source).map_err(|why| format!("{file}: {}", why.join("; ")))?;
    Ok(suites
        .iter()
        .map(|suite| {
            let mut scenarios = Vec::new();
            collect(suite, &[], &[], &mut scenarios);
            Group {
                file: file.clone(),
                name: suite.name.clone(),
                is_feature: suite.is_feature,
                scenarios,
            }
        })
        .collect())
}

/// Every group of every spec file, and the files that could not be read.
fn outline(root: &Path) -> (Vec<Group>, Vec<String>) {
    let mut files = Vec::new();
    spec_files(&root.join("tests"), &mut files);
    // The specs of the feature slices, which `soli test` runs too.
    spec_files(&root.join("app").join("features"), &mut files);
    let mut groups = Vec::new();
    let mut problems = Vec::new();
    let mut cache = OUTLINES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let cache = cache.get_or_insert_with(HashMap::new);
    cache.retain(|path, _| files.contains(path));
    for path in files {
        let stamp = std::fs::metadata(&path)
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        let fresh = match (stamp, cache.get(&path)) {
            (Some((modified, len)), Some((at, size, _))) => *at == modified && *size == len,
            _ => false,
        };
        if !fresh {
            let outlined = outline_file(root, &path);
            match stamp {
                Some((modified, len)) => {
                    cache.insert(path.clone(), (modified, len, outlined));
                }
                None => {
                    // Gone or unreadable since it was listed: not kept.
                    cache.remove(&path);
                    match outlined {
                        Ok(found) => groups.extend(found),
                        Err(problem) => problems.push(problem),
                    }
                    continue;
                }
            }
        }
        if let Some((_, _, outlined)) = cache.get(&path) {
            match outlined {
                Ok(found) => groups.extend(found.iter().cloned()),
                Err(problem) => problems.push(problem.clone()),
            }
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
        assertions: 0,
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
        failure_png: None,
        observed: Vec::new(),
        feature: group.is_feature,
        index: 0,
    }
}

// --- the pages ---------------------------------------------------------------

// `.tfeat`, `.tfeat-head`, `.tscen`, `.tscen-row`, `.tsteps`, `.diagram`,
// `.mermaid` and `.edges` are styled by `operator_shell.css`; these are the
// index's themes and search.
const CSS: &str = "<style>\
.ttheme>summary{display:flex;flex-wrap:wrap;align-items:center;gap:6px 10px}\
.ttheme>summary b{font-size:14px;color:var(--ink)}\
.tcounts{display:inline-flex;flex-wrap:wrap;gap:6px}\
.tfind{display:flex;flex-wrap:wrap;gap:8px;margin:0 0 12px}\
.tfind input{flex:1 1 320px}\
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

/// What the index is asked for: words a test must hold, a result it must have.
struct Filter {
    words: Vec<String>,
    query: String,
    status: String,
}

impl Filter {
    fn new(query: &str, status: &str) -> Filter {
        let status = match status {
            "passed" | "failed" | "not-run" => status.to_string(),
            _ => String::new(),
        };
        Filter {
            words: query.split_whitespace().map(str::to_lowercase).collect(),
            query: query.trim().to_string(),
            status,
        }
    }

    fn is_empty(&self) -> bool {
        self.words.is_empty() && self.status.is_empty()
    }

    /// A test is kept when each word is in its file, its suites, its name, a
    /// step or a ref, and its last result is the one asked for.
    fn keeps(&self, group: &Group, scenario: &Scenario, record: &TestRecord) -> bool {
        if !self.status.is_empty() && status_class(&record.status).0 != self.status {
            return false;
        }
        if self.words.is_empty() {
            return true;
        }
        let mut text = format!("{} {}", group.file, scenario.key());
        for step in &record.steps {
            text.push(' ');
            text.push_str(&step.text);
        }
        for reference in &record.refs {
            text.push(' ');
            text.push_str(reference);
        }
        let text = text.to_lowercase();
        self.words.iter().all(|word| text.contains(word.as_str()))
    }
}

/// The most tests a search shows: past it, the page asks for a narrower one.
const SHOWN: usize = 200;

/// Where a spec file belongs on the index: its folder under `tests/`, or for
/// a file right in `tests/`, the first word of its name (`dossier_fees_spec.sl`
/// is with the other `dossier_` files).
fn theme_of(file: &str) -> String {
    let inner = file
        .strip_prefix("tests/")
        .or_else(|| file.strip_prefix("app/"))
        .unwrap_or(file);
    match inner.rsplit_once('/') {
        Some((folder, _)) => folder.to_string(),
        None => {
            let stem = inner.strip_suffix("_spec.sl").unwrap_or(inner);
            stem.split('_').next().unwrap_or(stem).to_string()
        }
    }
}

/// How many passed, failed, and did not run.
#[derive(Default, Clone, Copy)]
struct Counts {
    passed: usize,
    failed: usize,
    not_run: usize,
}

impl Counts {
    fn add(&mut self, record: &TestRecord) {
        match record.status {
            TestStatus::Passed => self.passed += 1,
            TestStatus::Failed => self.failed += 1,
            TestStatus::NotRun(_) => self.not_run += 1,
        }
    }

    fn total(&self) -> usize {
        self.passed + self.failed + self.not_run
    }

    fn html(&self) -> String {
        let mut out = String::from("<span class=\"tcounts\">");
        if self.failed > 0 {
            out.push_str(&format!(
                "<span class=\"tag failed\">{} failed</span>",
                self.failed
            ));
        }
        if self.passed > 0 {
            out.push_str(&format!(
                "<span class=\"tag done\">{} passed</span>",
                self.passed
            ));
        }
        if self.not_run > 0 {
            out.push_str(&format!(
                "<span class=\"tag\">{} not run</span>",
                self.not_run
            ));
        }
        out.push_str("</span>");
        out
    }
}

fn file_link(file: &str) -> String {
    format!("/__soli/tests/file?file={}", urlencoding::encode(file))
}

/// The search box, and one tab per result with its count.
fn finder_html(filter: &Filter, all: Counts) -> String {
    let option = |value: &str, label: &str| {
        format!(
            "<option value=\"{value}\"{}>{label}</option>",
            if filter.status == value {
                " selected"
            } else {
                ""
            }
        )
    };
    let mut out = format!(
        "<form class=\"tfind\" method=\"get\" action=\"/__soli/tests\">\
<input type=\"search\" name=\"q\" value=\"{}\" placeholder=\"Find a test: words of its name, a step, its file, a ref\" autofocus>\
<select name=\"status\">{}{}{}{}</select><button type=\"submit\">Find</button></form>",
        html_escape(&filter.query),
        option("", "Any result"),
        option("failed", "Failed"),
        option("passed", "Passed"),
        option("not-run", "Not run"),
    );
    let query = if filter.query.is_empty() {
        String::new()
    } else {
        format!("q={}&amp;", urlencoding::encode(&filter.query))
    };
    let tab = |status: &str, label: &str, n: usize| {
        format!(
            "<a class=\"tab{}\" href=\"/__soli/tests?{query}status={status}\">{label} <span class=\"n\">{n}</span></a>",
            if filter.status == status { " on" } else { "" }
        )
    };
    out.push_str("<div class=\"tabs\">");
    out.push_str(&tab("", "All", all.total()));
    out.push_str(&tab("failed", "Failed", all.failed));
    out.push_str(&tab("passed", "Passed", all.passed));
    out.push_str(&tab("not-run", "Not run", all.not_run));
    out.push_str("</div>");
    out
}

/// A suite of a spec file, with the scenarios given (all of them, or those a
/// search kept), their steps and their replay buttons.
fn group_html(
    group: &Group,
    shown: &[(&Scenario, &TestRecord)],
    counts: Counts,
    url: Option<&str>,
) -> String {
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
    let mut body = format!(
        "<section class=\"tfeat\"><div class=\"tfeat-head\"><h2>{name}</h2>{refs}\
<span class=\"muted\">{passed} of {total} pass · <a href=\"{file_link}\"><code>{file}</code></a></span>\
<a class=\"btn ghost\" href=\"{feature_link}\">Diagram{edges}</a>{replay}</div>",
        name = html_escape(&group.name),
        refs = refs_html(&refs, url),
        passed = counts.passed,
        total = counts.total(),
        file_link = file_link(&group.file),
        file = html_escape(&group.file),
        edges = if group.is_feature {
            " and edge cases"
        } else {
            ""
        },
        replay = replay_form(&group.file, &group.name, "Replay all", false, false),
    );
    for (scenario, record) in shown {
        let (class, mark, word) = status_class(&record.status);
        body.push_str(&format!(
            "<div class=\"tscen\"><div class=\"tscen-row\"><span class=\"st {class}\">{mark}</span>\
<h3>{title}</h3>{refs}<span class=\"muted\">{word}</span>{replay}{headed}</div>",
            title = html_escape(&scenario.title()),
            refs = refs_html(&record.refs, url),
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
    body
}

/// Every suite with the last result of each of its tests.
fn with_records(root: &Path) -> (Vec<(Group, Vec<TestRecord>)>, Vec<String>) {
    let (groups, problems) = outline(root);
    let results = last_results(root);
    let groups = groups
        .into_iter()
        .map(|group| {
            let records = group
                .scenarios
                .iter()
                .map(|s| record_of(&group, s, &results))
                .collect();
            (group, records)
        })
        .collect();
    (groups, problems)
}

fn counts_of(records: &[TestRecord]) -> Counts {
    let mut counts = Counts::default();
    for record in records {
        counts.add(record);
    }
    counts
}

/// The tests by theme and file, each file a line with its counts; or, for a
/// search or a result asked for, the tests it kept with their steps.
fn index_page(root: &Path, filter: &Filter) -> String {
    let (groups, problems) = with_records(root);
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
        return operator_shell::page(Section::Tests, "Tests", INTRO, &body);
    }
    let mut all = Counts::default();
    for (_, records) in &groups {
        for record in records {
            all.add(record);
        }
    }
    let features = groups.iter().filter(|(group, _)| group.is_feature).count();
    let mut files: Vec<&str> = groups
        .iter()
        .map(|(group, _)| group.file.as_str())
        .collect();
    files.dedup();
    body.push_str(&format!(
        "<section class=\"tiles\" style=\"margin-bottom:16px\" aria-label=\"Test summary\">\
<div class=\"tile\"><span class=\"tile-label\">Tests</span><span class=\"tile-value\">{total}</span>\
<span class=\"tile-note\">{files} file(s) · {features} feature(s)</span></div>\
<div class=\"tile\"><span class=\"tile-label\">Passed</span><span class=\"tile-value\">{passed}</span>\
<span class=\"tile-note\"><span class=\"dot green\" aria-hidden=\"true\"></span>last result green</span></div>\
<div class=\"tile\"><span class=\"tile-label\">Failed</span><span class=\"tile-value\">{failed}</span>\
<span class=\"tile-note\"><span class=\"dot {tone}\" aria-hidden=\"true\"></span>needs attention</span></div>\
<div class=\"tile\"><span class=\"tile-label\">Not run</span><span class=\"tile-value\">{not_run}</span>\
<span class=\"tile-note\"><span class=\"dot\" aria-hidden=\"true\"></span>no report yet</span></div>\
</section>",
        total = all.total(),
        files = files.len(),
        passed = all.passed,
        failed = all.failed,
        not_run = all.not_run,
        tone = if all.failed > 0 { "red" } else { "green" },
    ));
    body.push_str(&finder_html(filter, all));
    if filter.is_empty() {
        body.push_str(&themes_html(&groups));
    } else {
        body.push_str(&found_html(&groups, filter, url.as_deref()));
    }
    operator_shell::page(Section::Tests, "Tests", INTRO, &body)
}

/// A file of a theme: its path, its suites by name, how its tests did.
type FileLine = (String, Vec<String>, Counts);

/// One folded block per theme, its files in a table. A theme with a failure
/// is open; so is the only one.
fn themes_html(groups: &[(Group, Vec<TestRecord>)]) -> String {
    let mut themes: Vec<(String, Vec<FileLine>)> = Vec::new();
    for (group, records) in groups {
        let theme = theme_of(&group.file);
        let at = match themes.iter().position(|(name, _)| *name == theme) {
            Some(at) => at,
            None => {
                themes.push((theme, Vec::new()));
                themes.len() - 1
            }
        };
        let files = &mut themes[at].1;
        let line = match files.iter().position(|(file, _, _)| *file == group.file) {
            Some(line) => line,
            None => {
                files.push((group.file.clone(), Vec::new(), Counts::default()));
                files.len() - 1
            }
        };
        let (_, suites, counts) = &mut files[line];
        suites.push(group.name.clone());
        for record in records {
            counts.add(record);
        }
    }
    let only_one = themes.len() == 1;
    let mut out = String::new();
    for (theme, files) in &themes {
        let mut counts = Counts::default();
        for (_, _, c) in files {
            counts.passed += c.passed;
            counts.failed += c.failed;
            counts.not_run += c.not_run;
        }
        out.push_str(&format!(
            "<details class=\"ttheme\"{open}><summary><b>{theme}</b>\
<span class=\"muted\">{files} file{s} · {tests} test{ts}</span>{counts}</summary>\
<div class=\"table-wrap\"><table><thead><tr><th>File</th><th>Suites</th><th class=\"num\">Tests</th>\
<th>Last result</th></tr></thead><tbody>",
            open = if counts.failed > 0 || only_one {
                " open"
            } else {
                ""
            },
            theme = html_escape(theme),
            files = files.len(),
            s = if files.len() == 1 { "" } else { "s" },
            tests = counts.total(),
            ts = if counts.total() == 1 { "" } else { "s" },
            counts = counts.html(),
        ));
        for (file, suites, c) in files {
            let name = file
                .strip_prefix("tests/")
                .unwrap_or(file)
                .strip_suffix("_spec.sl")
                .unwrap_or(file);
            let mut names: Vec<String> = suites.iter().take(3).map(|n| html_escape(n)).collect();
            if suites.len() > 3 {
                names.push(format!("and {} more", suites.len() - 3));
            }
            out.push_str(&format!(
                "<tr><td><a href=\"{}\">{}</a></td><td class=\"muted\">{}</td><td class=\"num\">{}</td><td>{}</td></tr>",
                file_link(file),
                html_escape(name),
                names.join(" · "),
                c.total(),
                c.html()
            ));
        }
        out.push_str("</tbody></table></div></details>");
    }
    out
}

/// The tests a search kept, by suite, the first `SHOWN` of them.
fn found_html(groups: &[(Group, Vec<TestRecord>)], filter: &Filter, url: Option<&str>) -> String {
    let mut out = String::new();
    let mut found = 0;
    for (group, records) in groups {
        let kept: Vec<(&Scenario, &TestRecord)> = group
            .scenarios
            .iter()
            .zip(records)
            .filter(|(scenario, record)| filter.keeps(group, scenario, record))
            .collect();
        if kept.is_empty() {
            continue;
        }
        let room = SHOWN.saturating_sub(found);
        found += kept.len();
        if room > 0 {
            let shown = &kept[..kept.len().min(room)];
            out.push_str(&group_html(group, shown, counts_of(records), url));
        }
    }
    let head = match found {
        0 => "<p class=\"notice\">No test found. <a href=\"/__soli/tests\">All tests</a>.</p>"
            .to_string(),
        n if n > SHOWN => format!(
            "<p class=\"notice\">{n} tests found; the first {SHOWN} are shown: add a word to \
narrow the search.</p>"
        ),
        n => format!(
            "<p class=\"muted\">{n} test{} found. <a href=\"/__soli/tests\">All tests</a>.</p>",
            if n == 1 { "" } else { "s" }
        ),
    };
    head + &out
}

/// Every suite of one spec file, its scenarios and their steps.
fn file_page(root: &Path, file: &str) -> String {
    let (groups, _) = with_records(root);
    let url = ref_url(root);
    let mine: Vec<&(Group, Vec<TestRecord>)> = groups
        .iter()
        .filter(|(group, _)| group.file == file)
        .collect();
    if mine.is_empty() {
        return operator_shell::page(
            Section::Tests,
            "Tests",
            INTRO,
            "<p class=\"notice bad\">No spec file by that name: it may have been renamed. \
<a href=\"/__soli/tests\">Back to the tests</a>.</p>",
        );
    }
    let mut body = String::from(CSS);
    body.push_str(&running_notice());
    body.push_str(&format!(
        "<div class=\"bar\"><a class=\"btn ghost\" href=\"/__soli/tests\">← All tests</a><span class=\"grow\"></span>\
<code>{}</code></div>",
        html_escape(file)
    ));
    for (group, records) in mine {
        let shown: Vec<(&Scenario, &TestRecord)> = group.scenarios.iter().zip(records).collect();
        body.push_str(&group_html(
            group,
            &shown,
            counts_of(records),
            url.as_deref(),
        ));
    }
    let title = file
        .strip_prefix("tests/")
        .unwrap_or(file)
        .strip_suffix("_spec.sl")
        .unwrap_or(file);
    operator_shell::page(Section::Tests, title, INTRO, &body)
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
        "<div class=\"bar\"><a class=\"btn ghost\" href=\"/__soli/tests\">← All tests</a><span class=\"grow\"></span>\
<code>{}</code>{}</div>",
        html_escape(&group.file),
        replay_form(&group.file, &group.name, "Replay all", false, false)
    ));
    if let Some(slice) = slice_html(root, &group.file) {
        body.push_str(&slice);
    }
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
<div class=\"codebox\"><div class=\"codebox-head\"><span>Mermaid source</span>\
<button type=\"button\" class=\"ghost\" data-copy-target=\"#mermaid\">Copy</button></div>\
<textarea id=\"mermaid\" class=\"mermaid\" style=\"border:0;border-radius:0\" readonly>```mermaid\n{}```</textarea></div>",
        html_escape(&mermaid)
    ));
    operator_shell::page(Section::Tests, &group.name, INTRO, &body)
}

/// A spec of `app/features/`: its slice's files and the routes to the
/// slice's controller (read from `config/routes.sl` by the controller's
/// key). `None` for a spec of `tests/`.
fn slice_html(root: &Path, spec: &str) -> Option<String> {
    let folder = Path::new(spec).parent()?;
    if !folder.starts_with("app/features") {
        return None;
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(root.join(folder))
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    let mut keys = Vec::new();
    let mut items = String::new();
    for path in &files {
        let name = path.file_name()?.to_string_lossy().to_string();
        let role = if name.ends_with("_spec.sl") {
            "spec"
        } else if name.ends_with("_controller.sl") {
            if let Ok(key) = crate::serve::feature_controller_key(path) {
                keys.push(key);
            }
            "controller"
        } else if name.ends_with("_job.sl") {
            "job"
        } else if name.ends_with(".sl") {
            "code"
        } else {
            "file"
        };
        items.push_str(&format!(
            "<li><code>{}</code> <span class=\"muted\">{role}</span></li>",
            html_escape(&name)
        ));
    }
    let routes: Vec<String> = std::fs::read_to_string(root.join("config/routes.sl"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.starts_with('#') && keys.iter().any(|key| line.contains(&format!("\"{key}#")))
        })
        .map(|line| format!("<li><code>{}</code></li>", html_escape(line)))
        .collect();
    let routes = if routes.is_empty() {
        "<p class=\"muted\">No route in <code>config/routes.sl</code> names its controller.</p>"
            .to_string()
    } else {
        format!("<ul>{}</ul>", routes.join(""))
    };
    Some(format!(
        "<h3>Slice <code>{}</code></h3><ul>{items}</ul><h3>Routes</h3>{routes}",
        html_escape(&folder.to_string_lossy().replace('\\', "/"))
    ))
}

// --- replays -------------------------------------------------------------

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn run_dir(root: &Path, id: &str) -> PathBuf {
    root.join("tmp/test-report/runs").join(id)
}

/// How many replays keep their report. Each is read again on every load of
/// the page, for the newest result of each test.
const KEPT_RUNS: usize = 50;

/// Delete the oldest replays past [`KEPT_RUNS`]. Their id is the instant they
/// started, in hex. Called with none running.
fn prune_runs(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root.join("tmp/test-report/runs")) else {
        return; // none yet
    };
    let mut runs: Vec<(u128, PathBuf)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let id = entry.file_name().into_string().ok()?;
            let started = u128::from_str_radix(&id, 16).ok()?;
            Some((started, entry.path()))
        })
        .collect();
    runs.sort_unstable();
    let old = runs.len().saturating_sub(KEPT_RUNS);
    for (_, dir) in runs.drain(..old) {
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            eprintln!("[tests] could not delete {}: {e}", dir.display());
        }
    }
}

/// The names `.env` sets: the server read them into its environment, and a
/// replay must start without them, as `soli test` in a terminal would.
pub(super) fn dotenv_keys(root: &Path) -> Vec<String> {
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
        prune_runs(root);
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
                    "<div class=\"tscen\"><div class=\"tscen-row\"><h3>{}</h3>",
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
        "<div class=\"bar\"><a class=\"btn ghost\" href=\"/__soli/tests\">← All tests</a>\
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
    fn the_newest_replays_are_kept() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let runs = dir.path().join("tmp/test-report/runs");
        // Ids are instants in hex: `ff0` is older than `1000`, which sorts
        // before it as text.
        let started = 0xff0..0xff0 + KEPT_RUNS as u32 + 20;
        for at in started.clone() {
            std::fs::create_dir_all(runs.join(format!("{at:x}"))).map_err(|e| e.to_string())?;
        }
        std::fs::create_dir_all(runs.join("not-a-run")).map_err(|e| e.to_string())?;
        prune_runs(dir.path());
        for (n, at) in started.enumerate() {
            assert_eq!(runs.join(format!("{at:x}")).exists(), n >= 20, "{at:x}");
        }
        assert!(runs.join("not-a-run").exists());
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
    fn a_file_belongs_to_its_folder_or_to_the_first_word_of_its_name() {
        assert_eq!(theme_of("tests/dossier_fees_spec.sl"), "dossier");
        assert_eq!(theme_of("tests/owner_spec.sl"), "owner");
        assert_eq!(theme_of("tests/browser/login_spec.sl"), "browser");
        assert_eq!(theme_of("tests/models/admin/role_spec.sl"), "models/admin");
        assert_eq!(
            theme_of("app/features/billing/pay_invoice/pay_invoice_spec.sl"),
            "features/billing/pay_invoice"
        );
    }

    /// A spec of a slice shows the slice's files and the route to its
    /// controller, found by the controller's class; a spec of `tests/` none.
    #[test]
    fn a_slice_spec_shows_its_files_and_route() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let slice = root.join("app/features/billing/pay_invoice");
        std::fs::create_dir_all(&slice)?;
        std::fs::create_dir_all(root.join("config"))?;
        std::fs::write(
            slice.join("pay_invoice.sl"),
            "module Billing\n  class PayInvoice\n  end\nend\n",
        )?;
        std::fs::write(
            slice.join("pay_invoice_controller.sl"),
            "module Billing\n  class PayInvoiceController < Controller\n  end\nend\n",
        )?;
        std::fs::write(
            slice.join("pay_invoice_spec.sl"),
            "feature(\"Pay\") do\nend\n",
        )?;
        std::fs::write(
            root.join("config/routes.sl"),
            "get(\"/\", \"home#index\")\n# billing/pay_invoice#create\npost(\"/billing/pay_invoice\", \"billing/pay_invoice#create\")\n",
        )?;
        let html = slice_html(root, "app/features/billing/pay_invoice/pay_invoice_spec.sl")
            .ok_or("no slice section")?;
        assert!(
            html.contains(
                "<code>pay_invoice_controller.sl</code> <span class=\"muted\">controller</span>"
            ),
            "{html}"
        );
        assert!(
            html.contains("<code>pay_invoice.sl</code> <span class=\"muted\">code</span>"),
            "{html}"
        );
        assert!(
            html.contains("post(&quot;/billing/pay_invoice&quot;"),
            "{html}"
        );
        assert!(!html.contains("home#index"), "{html}");
        assert!(!html.contains("# billing"), "{html}");
        assert!(slice_html(root, "tests/home_spec.sl").is_none());
        Ok(())
    }

    #[test]
    fn a_search_keeps_a_test_holding_every_word_with_the_result_asked_for() {
        let group = Group {
            file: "tests/payment_spec.sl".to_string(),
            name: "Paying".to_string(),
            is_feature: true,
            scenarios: vec![Scenario {
                path: vec!["Paying".to_string(), "twice".to_string()],
                refs: vec!["PROJ-9".to_string()],
                planned: vec!["Given a paid call".to_string()],
            }],
        };
        let scenario = &group.scenarios[0];
        let record = record_of(&group, scenario, &HashMap::new());
        let keeps = |q: &str, status: &str| Filter::new(q, status).keeps(&group, scenario, &record);
        assert!(keeps("TWICE paid", ""), "name and step, any case");
        assert!(keeps("payment proj-9", ""), "file and ref");
        assert!(!keeps("twice refund", ""), "every word");
        assert!(keeps("", "not-run"));
        assert!(!keeps("twice", "failed"));
        assert!(Filter::new("", "bogus").is_empty());
    }

    #[test]
    fn only_a_hex_id_names_a_replay() {
        assert!(valid_id("19ae2f0c1a2"));
        assert!(!valid_id("../etc"));
        assert!(!valid_id(""));
    }
}
