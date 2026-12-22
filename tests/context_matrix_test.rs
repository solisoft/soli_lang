//! The context matrix: every case of `tests/_context_matrix/cases*.sl` run in
//! each place Soli code can live, and compared with the value written next to
//! it.
//!
//! The specs under `tests/language/` run in one place, the script `soli test`
//! compiles. `soli serve` compiles the same code through other entry points: a
//! view helper (`compile_view_helper`), a view (`compile_template`), a class of
//! the app (`compile_app_file`, then `compile_method_standalone` on first
//! call). A construct can work in one and not in another: `next` in a helper's
//! block skipped nothing under `soli serve` from 3.2.0 to 3.3.0 while every
//! spec passed. Here each case runs:
//!
//! - as a script function (`soli script.sl`), and as instance and static
//!   methods of a class in that script;
//! - in a spec (`soli test`);
//! - under `soli serve`, and again under `soli serve --dev`: as a view helper
//!   called from a view and from a partial rendered in a loop, pasted into a
//!   view as a lambda (alone and inside a loop), as a controller's private
//!   instance method and static method, as a lambda in an action, as an
//!   instance and a static method of an `app/services` class, and as a method
//!   of a component its view calls through `this`.
//!
//! Each served page is asked for twice: the second answer comes from code the
//! worker already compiled.
//!
//! A case is `def name # => value` … `end`, with no parameters.
//!
//! The file has its own harness (`harness = false`, `libtest-mimic`): every
//! case is one test per place, `script::name`, `spec::name`, `serve::name`,
//! `serve_dev::name`, and every view `views::serve::name`,
//! `views::serve_dev::name`, so the run lists each by name and
//! `cargo test --test context_matrix_test next_ending` runs only those. A
//! place's script, spec or server is run once, by the first of its tests, and
//! only when one of them is selected. What a place says about no single case
//! (a route answering nothing, `t` or the live state wrong) is its `_run`
//! test.
//!
//! **A new construct of the language gets a case here.** The `syntax::` tests
//! read the list of constructs from the language's own source: every variant
//! of the AST's expression, statement, operator, pattern, argument and
//! interpolation enums, every keyword of the lexer, and every template node.
//! Each must appear in a case of the corpus (`cases_*.sl`, `fixtures.sl`,
//! `views/`), or be listed in `tests/_context_matrix/uncovered.txt` with the
//! reason it cannot. Adding a variant or a keyword without either fails the
//! run; a listed construct that a case now uses fails it too, until its line
//! goes. A new template node does not compile here until `template_node`
//! names it.

use libtest_mimic::{Arguments, Failed, Trial};
use std::collections::BTreeMap;
use std::error::Error;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// What one place said: the mismatches of each case (or view), by name, and
/// what concerns none in particular.
#[derive(Default)]
struct Outcome {
    by_name: BTreeMap<String, Vec<String>>,
    run: Vec<String>,
}

impl Outcome {
    fn case(&mut self, name: &str, message: String) {
        self.by_name
            .entry(name.to_string())
            .or_default()
            .push(message);
    }

    /// The test of one case: passed when the place said nothing against it.
    fn verdict(&self, name: &str) -> Result<(), Failed> {
        match self.by_name.get(name) {
            Some(messages) if !messages.is_empty() => Err(messages.join("\n").into()),
            _ => Ok(()),
        }
    }

    fn run_verdict(&self) -> Result<(), Failed> {
        if self.run.is_empty() {
            Ok(())
        } else {
            Err(self.run.join("\n").into())
        }
    }
}

/// A place's outcome, computed once, by whichever of its tests comes first.
type Shared = OnceLock<Result<Outcome, String>>;

fn shared(
    lock: &'static Shared,
    compute: fn() -> TestResult<Outcome>,
) -> Result<&'static Outcome, Failed> {
    lock.get_or_init(|| compute().map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| Failed::from(error.as_str()))
}

/// One case of the corpus.
struct Case {
    name: String,
    expected: String,
    /// The lines between `def` and `end`, as written.
    body: String,
}

fn matrix_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/_context_matrix")
}

/// Every case of `tests/_context_matrix/cases*.sl`, file by file.
fn corpus() -> TestResult<Vec<Case>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(matrix_dir())?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("cases") && name.ends_with(".sl"))
        })
        .collect();
    files.sort();
    let mut cases = Vec::new();
    for file in &files {
        cases.extend(corpus_file(file)?);
    }
    let mut names = std::collections::BTreeSet::new();
    for case in &cases {
        if !names.insert(case.name.as_str()) {
            return Err(format!("two cases are named `{}`", case.name).into());
        }
    }
    if cases.len() < 631 {
        return Err(format!("only {} cases read from the corpus", cases.len()).into());
    }
    Ok(cases)
}

/// The classes and modules every case may use (`fixtures.sl`): pasted above
/// the script and the spec, and served as an `app/services` file.
fn fixtures() -> TestResult<String> {
    Ok(std::fs::read_to_string(matrix_dir().join("fixtures.sl"))?)
}

fn corpus_file(path: &Path) -> TestResult<Vec<Case>> {
    let source = std::fs::read_to_string(path)?;
    let mut cases = Vec::new();
    let mut current: Option<Case> = None;
    for line in source.lines() {
        if let Some(case) = current.as_mut() {
            if line == "end" {
                cases.extend(current.take());
            } else {
                case.body.push_str(line);
                case.body.push('\n');
            }
            continue;
        }
        let Some(head) = line.strip_prefix("def ") else {
            continue;
        };
        let (name, expected) = head
            .split_once(" # => ")
            .ok_or_else(|| format!("a case without `# =>`: {line}"))?;
        current = Some(Case {
            name: name.trim().to_string(),
            expected: expected.trim().to_string(),
            body: String::new(),
        });
    }
    if let Some(case) = current {
        return Err(format!("case `{}` has no `end`", case.name).into());
    }
    Ok(cases)
}

/// `body` indented by `by` spaces, line by line.
fn indent(body: &str, by: usize) -> String {
    let pad = " ".repeat(by);
    body.lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("{pad}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Each case as a top-level `def` named `prefix + name`.
fn defs(cases: &[Case], prefix: &str, keyword: &str, by: usize) -> String {
    cases
        .iter()
        .map(|case| {
            format!(
                "{pad}{keyword} {prefix}{name}\n{body}\n{pad}end\n",
                pad = " ".repeat(by),
                name = case.name,
                body = indent(&case.body, 2),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The answers `~~name=value` found in `text`, wherever a line holds one: a
/// page served with `--dev` carries the dev bar's markup around them.
fn parse_lines(text: &str) -> BTreeMap<String, String> {
    text.split(MARK)
        .skip(1)
        .filter_map(|piece| piece.lines().next()?.split_once('='))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

/// What every answer starts with.
const MARK: &str = "~~";

/// Every case whose answer in `context` is not the expected value.
fn compare(context: &str, cases: &[Case], got: &BTreeMap<String, String>, outcome: &mut Outcome) {
    for case in cases {
        match got.get(&case.name) {
            Some(value) if *value == case.expected => {}
            Some(value) => outcome.case(
                &case.name,
                format!("{context}: expected {:?}, got {value:?}", case.expected),
            ),
            None => outcome.case(&case.name, format!("{context}: no answer")),
        }
    }
}

fn soli() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_soli"))
}

fn write(root: &Path, rel: &str, body: &str) -> TestResult {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, body)?;
    Ok(())
}

/// `out` and `err` of a finished command, the failure kept in the message.
fn run(command: &mut Command) -> TestResult<(String, String, bool)> {
    let output = command.output()?;
    Ok((
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    ))
}

// --- script and spec ------------------------------------------------------

fn script_source(cases: &[Case], fixtures: &str) -> String {
    let mut source = format!("{fixtures}\n");
    source.push_str(&defs(cases, "", "def", 0));
    source.push_str("\nclass MatrixScriptCases\n");
    source.push_str(&defs(cases, "i_", "def", 2));
    source.push('\n');
    source.push_str(&defs(cases, "s_", "static def", 2));
    source.push_str("end\n\nmatrix_object = MatrixScriptCases.new\n");
    for case in cases {
        let name = &case.name;
        source.push_str(&format!("print(\"~~script/{name}=#{{{name}()}}\")\n"));
        source.push_str(&format!(
            "print(\"~~script method/{name}=#{{matrix_object.i_{name}()}}\")\n"
        ));
        source.push_str(&format!(
            "print(\"~~script static/{name}=#{{MatrixScriptCases.s_{name}()}}\")\n"
        ));
        source.push_str(&format!(
            "matrix_lambda_{name} = fn() {{\n{}\n}}\nprint(\"~~script lambda/{name}=#{{matrix_lambda_{name}()}}\")\n",
            indent(&case.body, 2)
        ));
    }
    source
}

/// Answers grouped by context: `script/name=value` → {"script": {name: value}}.
fn by_context(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut grouped: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (key, value) in parse_lines(text) {
        if let Some((context, name)) = key.rsplit_once('/') {
            grouped
                .entry(context.to_string())
                .or_default()
                .insert(name.to_string(), value);
        }
    }
    grouped
}

fn script_outcome() -> TestResult<Outcome> {
    let cases = corpus()?;
    let dir = tempfile::tempdir()?;
    write(
        dir.path(),
        "matrix.sl",
        &script_source(&cases, &fixtures()?),
    )?;
    let (out, err, ok) = run(Command::new(soli()).arg(dir.path().join("matrix.sl")))?;
    if !ok {
        return Err(format!("the script failed:\n{err}").into());
    }
    let grouped = by_context(&out);
    let mut outcome = Outcome::default();
    for context in ["script", "script method", "script static", "script lambda"] {
        let empty = BTreeMap::new();
        compare(
            context,
            &cases,
            grouped.get(context).unwrap_or(&empty),
            &mut outcome,
        );
    }
    Ok(outcome)
}

fn spec_outcome() -> TestResult<Outcome> {
    let cases = corpus()?;
    let dir = tempfile::tempdir()?;
    let mut spec = format!("{}\n", fixtures()?);
    spec.push_str(&defs(&cases, "", "def", 0));
    spec.push_str("\ndescribe(\"the context matrix\") do\n");
    for case in &cases {
        spec.push_str(&format!(
            "  test(\"{name}\") do\n    assert_eq(\"#{{{name}()}}\", {expected:?})\n  end\n",
            name = case.name,
            expected = case.expected,
        ));
    }
    spec.push_str("end\n");
    write(dir.path(), "tests/matrix_spec.sl", &spec)?;
    write(dir.path(), ".env.test", "")?;
    // The matrix needs no database: CI's SOLI_REQUIRE_DB would turn the
    // runner's failed reset of the default test database into a failure.
    let report_dir = dir.path().join("report");
    let (out, err, ok) = run(Command::new(soli())
        .current_dir(dir.path())
        .args([
            "test",
            "tests/matrix_spec.sl",
            "--no-coverage",
            "--reporter=json",
        ])
        .arg(format!("--report-dir={}", report_dir.display()))
        .env_remove("SOLI_TEST_STRICT")
        .env_remove("SOLI_REQUIRE_DB")
        .env_remove("SOLI_REQUIRE"))?;
    let report = std::fs::read_to_string(report_dir.join("report.json"))
        .map_err(|e| format!("no JSON report ({e}); the run said:\n{out}\n{err}"))?;
    let report: serde_json::Value = serde_json::from_str(&report)?;
    let mut results = BTreeMap::new();
    for test in report["tests"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let name = test["name"].as_str().unwrap_or("").to_string();
        let status = test["status"].as_str().unwrap_or("").to_string();
        let message = test["message"].as_str().unwrap_or("").to_string();
        results.insert(name, (status, message));
    }
    let mut outcome = Outcome::default();
    for case in &cases {
        match results.get(&case.name) {
            Some((status, _)) if status == "passed" => {}
            Some((status, message)) => {
                outcome.case(&case.name, format!("spec: {status}: {message}"))
            }
            None => outcome.case(&case.name, "spec: not in the report".to_string()),
        }
    }
    if !ok && outcome.by_name.is_empty() {
        outcome.run.push(format!(
            "every spec passed, yet the run failed:\n{out}\n{err}"
        ));
    }
    Ok(outcome)
}

// --- soli serve -----------------------------------------------------------

/// Served contexts: the route, and the name the report gives it.
const SERVED: &[(&str, &str)] = &[
    ("/helper_view", "view helper"),
    ("/looped_partial", "view helper in a looped partial"),
    ("/inline", "view lambda"),
    ("/inline_loop", "view lambda in a loop"),
    ("/instance_method", "controller method"),
    ("/class_method", "controller static method"),
    ("/action_lambda", "controller lambda"),
    ("/service_method", "service method"),
    ("/service_class_method", "service static method"),
    ("/component_view", "component method"),
];

fn served_app(root: &Path, cases: &[Case]) -> TestResult {
    let mut routes =
        String::from("get(\"/ping\", \"matrix#ping\")\nrouter_live(\"matrix\", \"live#matrix\")\n");
    live_files(root, cases)?;
    for (route, _) in SERVED {
        let action = route.trim_start_matches('/');
        routes.push_str(&format!("get(\"{route}\", \"matrix#{action}\")\n"));
    }
    write(root, "config/routes.sl", &routes)?;

    write(
        root,
        "app/helpers/matrix_helper.sl",
        &defs(cases, "", "def", 0),
    )?;
    write(root, "app/services/matrix_fixtures.sl", &fixtures()?)?;

    let names: Vec<&str> = cases.iter().map(|case| case.name.as_str()).collect();
    let helper_calls: String = names
        .iter()
        .map(|name| format!("~~{name}=<%- \"#{{{name}()}}\" %>\n"))
        .collect();
    write(
        root,
        "app/views/matrix/helper.html.slv",
        &format!("{MARK}__t=<%- t(\"matrix.hello\") %>\n{helper_calls}"),
    )?;
    write(root, "app/views/matrix/_calls.html.slv", &helper_calls)?;
    write(
        root,
        "app/views/matrix/partial.html.slv",
        "<% for _turn in [1] %><%- partial(\"matrix/calls\", {}) %><% end %>",
    )?;
    let inline: String = cases
        .iter()
        .map(|case| {
            format!(
                "<% view_{name} = fn() {{\n{body}\n}} %>~~{name}=<%- \"#{{view_{name}()}}\" %>\n",
                name = case.name,
                body = indent(&case.body, 2),
            )
        })
        .collect();
    write(root, "app/views/matrix/inline.html.slv", &inline)?;
    write(
        root,
        "app/views/matrix/inline_loop.html.slv",
        &format!("<% for _turn in [1] %>{inline}<% end %>"),
    )?;
    write(
        root,
        "app/views/layouts/application.html.slv",
        "<%- yield %>",
    )?;

    let lines = |call: &dyn Fn(&str) -> String| -> String {
        names
            .iter()
            .map(|name| format!("    lines.push(\"~~{name}=#{{{}}}\")\n", call(name)))
            .collect()
    };
    let lambdas: String = cases
        .iter()
        .map(|case| {
            format!(
                "    action_{name} = fn() {{\n{body}\n    }}\n    lines.push(\"~~{name}=#{{action_{name}()}}\")\n",
                name = case.name,
                body = indent(&case.body, 6),
            )
        })
        .collect();
    let text = |body: String| -> String {
        format!("    lines = []\n{body}    {{\"status\": 200, \"body\": lines.join(\"\\n\")}}\n")
    };
    let controller = format!(
        "class MatrixController < Controller\n\
         \x20 # GET /ping\n  def ping\n    {{\"status\": 200, \"body\": \"pong\"}}\n  end\n\n\
         \x20 # GET /helper_view\n  def helper_view\n    render(\"matrix/helper\")\n  end\n\n\
         \x20 # GET /looped_partial\n  def looped_partial\n    render(\"matrix/partial\")\n  end\n\n\
         \x20 # GET /inline\n  def inline\n    render(\"matrix/inline\")\n  end\n\n\
         \x20 # GET /inline_loop\n  def inline_loop\n    render(\"matrix/inline_loop\")\n  end\n\n\
         \x20 # GET /component_view\n  def component_view\n    render(\"matrix/component\")\n  end\n\n\
         \x20 # GET /instance_method\n  def instance_method\n{instance}  end\n\n\
         \x20 # GET /class_method\n  def class_method\n{statics}  end\n\n\
         \x20 # GET /action_lambda\n  def action_lambda\n{lambdas}  end\n\n\
         \x20 # GET /service_method\n  def service_method\n    matrix_service = MatrixService.new\n{service}  end\n\n\
         \x20 # GET /service_class_method\n  def service_class_method\n{service_static}  end\n\n\
         {static_defs}\n\
         \x20 private\n\n\
         {private_defs}\
         end\n",
        instance = text(lines(&|name| format!("@_{name}()"))),
        statics = text(lines(&|name| format!("MatrixController.s_{name}()"))),
        lambdas = text(lambdas),
        service = text(lines(&|name| format!("matrix_service.{name}()"))),
        service_static = text(lines(&|name| format!("MatrixService.s_{name}()"))),
        static_defs = defs(cases, "s_", "static def", 2),
        private_defs = defs(cases, "_", "def", 2),
    );
    write(root, "app/controllers/matrix_controller.sl", &controller)?;

    write(
        root,
        "app/services/matrix_service.sl",
        &format!(
            "class MatrixService\n{}\n{}end\n",
            defs(cases, "", "def", 2),
            defs(cases, "s_", "static def", 2)
        ),
    )?;

    write(
        root,
        "app/components/matrix_component.sl",
        &format!(
            "class MatrixComponent < Component\n{}end\n",
            defs(cases, "", "def", 2)
        ),
    )?;
    let component_calls: String = names
        .iter()
        .map(|name| format!("~~{name}=<%- \"#{{this.{name}()}}\" %>\n"))
        .collect();
    write(
        root,
        "app/views/components/matrix.html.slv",
        &component_calls,
    )?;
    write(
        root,
        "app/views/matrix/component.html.slv",
        "<%- component(\"matrix\", {}) %>",
    )?;
    Ok(())
}

fn pick_port() -> u16 {
    static FALLBACK: AtomicU16 = AtomicU16::new(29300);
    // Never a port another test of this binary was given.
    static TAKEN: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
    loop {
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .map(|addr| addr.port())
            .unwrap_or_else(|_| FALLBACK.fetch_add(1, Ordering::SeqCst));
        let mut taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
        if !taken.contains(&port) {
            taken.push(port);
            return port;
        }
    }
}

struct Server {
    child: Child,
    port: u16,
    log: std::path::PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        // ignored: the server may already be gone
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(root: &Path, dev: bool) -> TestResult<Self> {
        let port = pick_port();
        let mut command = Command::new(soli());
        command
            .arg("serve")
            .arg(root)
            .args(["--port", &port.to_string(), "--workers", "1"])
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(Self::log_path(root))?);
        if dev {
            command.arg("--dev");
        }
        let server = Server {
            child: command.spawn()?,
            port,
            log: Self::log_path(root),
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            if ureq::get(&server.url("/ping")).call().is_ok() {
                return Ok(server);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(format!(
            "soli serve did not answer /ping within 60 s; its last lines:\n{}",
            server.log_tail()
        )
        .into())
    }

    /// The last lines the server wrote to stderr.
    fn log_tail(&self) -> String {
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        let tail: Vec<&str> = log.lines().rev().take(30).collect();
        tail.into_iter().rev().collect::<Vec<_>>().join("\n")
    }

    /// Where the server's stderr goes: next to the app, not inside it (the
    /// `--dev` watcher would see it change).
    fn log_path(root: &Path) -> std::path::PathBuf {
        root.with_extension("serve.log")
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// The page's body, whatever its status: a 500 page names the error.
    fn get(&self, path: &str) -> TestResult<String> {
        match ureq::get(&self.url(path)).call() {
            Ok(response) => Ok(response.into_string()?),
            Err(ureq::Error::Status(status, response)) => {
                let body = response.into_string().unwrap_or_default();
                Ok(format!("HTTP {status}\n{}", first_error_line(&body)))
            }
            Err(error) => Err(error.into()),
        }
    }
}

/// What a 500 page says went wrong, in one line.
fn first_error_line(body: &str) -> String {
    body.lines()
        .map(str::trim)
        .find(|line| line.contains("error") || line.contains("Error"))
        .unwrap_or("")
        .chars()
        .take(300)
        .collect()
}

fn served_outcome(dev: bool) -> TestResult<Outcome> {
    let cases = corpus()?;
    let app = tempfile::tempdir()?;
    served_app(app.path(), &cases)?;
    let server = Server::start(app.path(), dev)?;
    let mode = if dev { "serve --dev" } else { "serve" };
    let mut outcome = Outcome::default();
    for round in ["first request", "second request"] {
        for (route, context) in SERVED {
            let body = server.get(route)?;
            let got = parse_lines(&body);
            if got.is_empty() {
                outcome.run.push(format!(
                    "{mode} / {context} ({round}): no answer: {}",
                    body.chars().take(400).collect::<String>()
                ));
            }
            if *route == "/helper_view" && got.get("__t").map(String::as_str) != Some("Hello") {
                outcome.run.push(format!(
                    "t(\"matrix.hello\") — {mode} / view ({round}): got {:?}",
                    got.get("__t")
                ));
            }
            compare(
                &format!("{mode} / {context} ({round})"),
                &cases,
                &got,
                &mut outcome,
            );
        }
        check_live(&server, mode, &cases, &mut outcome);
    }
    Ok(outcome)
}

// --- LiveView -------------------------------------------------------------

/// The LiveView files of the served app: a handler that computes every case
/// (a top-level `def` of a controller file, as handlers are), and a template
/// that prints the handler's answers, calls every case as a view helper and
/// as a lambda written in the template, and translates a key with `t`.
fn live_files(root: &Path, cases: &[Case]) -> TestResult {
    let answers: String = cases
        .iter()
        .map(|case| {
            format!(
                "    \"h_{name}\": \"#{{lc_{name}()}}\",\n",
                name = case.name
            )
        })
        .collect();
    write(
        root,
        "app/controllers/live_controller.sl",
        &format!(
            "def matrix(event_data)\n  \
               turn = (event_data[\"state\"] ?? {{}})[\"turn\"] ?? 0\n  \
               {{\n    \"turn\": turn + 1,\n{answers}  }}\n\
             end\n\n{}",
            defs(cases, "lc_", "def", 0)
        ),
    )?;
    let template: String = cases
        .iter()
        .map(|case| {
            format!(
                "{MARK}live handler/{name}=<%- h_{name} %>\n\
                 {MARK}live helper/{name}=<%- \"#{{{name}()}}\" %>\n\
                 <% live_{name} = fn() {{\n{body}\n}} %>{MARK}live lambda/{name}=<%- \"#{{live_{name}()}}\" %>\n",
                name = case.name,
                body = indent(&case.body, 2),
            )
        })
        .collect();
    write(
        root,
        "app/views/live/matrix.html.slv",
        &format!(
            "<div>{MARK}live turn/turn=<%- turn %>\n{MARK}live t/hello=<%- t(\"matrix.hello\") %>\n{template}</div>\n"
        ),
    )?;
    write(
        root,
        "config/locales/en.yml",
        "en:\n  matrix:\n    hello: \"Hello\"\n",
    )?;
    Ok(())
}

/// A LiveView socket of the served app.
struct LiveSocket {
    socket: tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>,
}

impl LiveSocket {
    fn open(server: &Server, component: &str) -> TestResult<Self> {
        let url = format!("ws://127.0.0.1:{}/live/socket/{component}", server.port);
        let (socket, _) = tungstenite::connect(url)?;
        if let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_ref() {
            stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        }
        Ok(LiveSocket { socket })
    }

    fn send(&mut self, message: serde_json::Value) -> TestResult {
        self.socket
            .send(tungstenite::Message::text(message.to_string()))?;
        Ok(())
    }

    /// The next message of type `kind` (`render`, `patch`), skipping others;
    /// an `error` message, or none in time, ends the wait with what came.
    fn next(&mut self, kind: &str) -> TestResult<serde_json::Value> {
        let mut seen = Vec::new();
        loop {
            let message = match self.socket.read() {
                Ok(message) => message,
                Err(error) => {
                    return Err(format!(
                        "waiting for a `{kind}` message: {error}; received before: {seen:?}"
                    )
                    .into())
                }
            };
            let text = message.to_text().unwrap_or("").to_string();
            let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&text) else {
                seen.push(text.chars().take(200).collect::<String>());
                continue;
            };
            let found = parsed["type"].as_str().unwrap_or("").to_lowercase();
            if found == kind {
                return Ok(parsed);
            }
            if found == "error" {
                return Err(format!("the live view answered an error: {text}").into());
            }
            seen.push(text.chars().take(200).collect::<String>());
        }
    }
}

/// The page the live view renders on connect, and the one it renders after
/// an event (asked again whole with `resync`).
fn live_renders(server: &Server) -> TestResult<(String, String)> {
    let mut socket = LiveSocket::open(server, "matrix")?;
    // A placeholder render comes first; the one after `connect` carries the
    // handler's state.
    let mut first = socket.next("render")?;
    while !first["html"]
        .as_str()
        .unwrap_or("")
        .contains(&format!("{MARK}live turn/turn=1"))
    {
        first = socket.next("render")?;
    }
    let id = first["liveview_id"].clone();
    let first_html = first["html"].as_str().unwrap_or("").to_string();
    socket.send(serde_json::json!({
        "type": "event", "event": "bump", "liveview_id": id, "params": {}
    }))?;
    socket.next("patch")?;
    socket.send(serde_json::json!({"type": "resync", "liveview_id": id}))?;
    let again = socket.next("render")?;
    Ok((first_html, again["html"].as_str().unwrap_or("").to_string()))
}

fn check_live(server: &Server, mode: &str, cases: &[Case], outcome: &mut Outcome) {
    let (first, after_event) = match live_renders(server) {
        Ok(renders) => renders,
        Err(error) => {
            // Every case then has no answer: its test fails too.
            outcome.run.push(format!("{mode} / live: {error}"));
            (String::new(), String::new())
        }
    };
    for (html, round, turn) in [
        (first, "connect", "1"),
        (after_event, "after an event", "2"),
    ] {
        let grouped = by_context(&html);
        let empty = BTreeMap::new();
        for context in ["live handler", "live helper", "live lambda"] {
            compare(
                &format!("{mode} / {context} ({round})"),
                cases,
                grouped.get(context).unwrap_or(&empty),
                outcome,
            );
        }
        let single = |context: &str, name: &str| {
            grouped
                .get(context)
                .and_then(|answers| answers.get(name))
                .cloned()
        };
        if single("live t", "hello").as_deref() != Some("Hello") {
            outcome.run.push(format!(
                "t(\"matrix.hello\") — {mode} / live template ({round}): got {:?}",
                single("live t", "hello")
            ));
        }
        if single("live turn", "turn").as_deref() != Some(turn) {
            outcome.run.push(format!(
                "turn — {mode} / live state ({round}): expected {turn}, got {:?}",
                single("live turn", "turn")
            ));
        }
    }
}

// --- views ---------------------------------------------------------------

/// One view of `tests/_context_matrix/views/`: `name.html.slv` and the text it
/// must render, `name.out`. Whitespace runs compare as one space.
struct View {
    name: String,
    source: String,
    expected: String,
}

fn views() -> TestResult<Vec<View>> {
    let dir = matrix_dir().join("views");
    let mut views = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        let Some(name) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".html.slv"))
        else {
            continue;
        };
        let expected = std::fs::read_to_string(dir.join(format!("{name}.out")))
            .map_err(|e| format!("views/{name}.out: {e}"))?;
        views.push(View {
            name: name.to_string(),
            source: std::fs::read_to_string(&path)?,
            expected: squeeze(&expected),
        });
    }
    views.sort_by(|a, b| a.name.cmp(&b.name));
    if views.len() < 10 {
        return Err(format!("only {} views read", views.len()).into());
    }
    Ok(views)
}

/// `text` with each run of whitespace one space, trimmed.
fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What the layout wraps the page in, whatever the dev bar adds around it.
const BEGIN: &str = "~~BEGIN~~";
const END: &str = "~~END~~";

/// The data every view gets, as `@ivars` and, through the looped partial, as
/// locals of the same names.
const VIEW_DATA: &str = "    @title = \"Shop\"
    @items = [{\"name\": \"pen\", \"price\": 2}, {\"name\": \"ink\", \"price\": 5}, {\"name\": \"pad\", \"price\": 3}]
    @user = {\"name\": \"Al\", \"admin\": false}
    @count = 3
    @empty = []
    @missing = nil
    @html = \"<b>bold</b>\"
";

fn view_app(root: &Path, views: &[View]) -> TestResult {
    write(
        root,
        "config/routes.sl",
        "get(\"/ping\", \"views#ping\")\nget(\"/view/:name\", \"views#show\")\nget(\"/partial/:name\", \"views#looped\")\n",
    )?;
    write(root, "app/services/matrix_fixtures.sl", &fixtures()?)?;
    write(
        root,
        "app/controllers/views_controller.sl",
        &format!(
            "class ViewsController < Controller
  # GET /ping
  def ping
    {{\"status\": 200, \"body\": \"pong\"}}
  end

  # GET /view/:name
  def show
{VIEW_DATA}    render(\"matrix_views/\" + params[\"name\"])
  end

  # GET /partial/:name
  def looped
{VIEW_DATA}    @view_name = params[\"name\"]
    render(\"matrix_views/looped\")
  end
end
"
        ),
    )?;
    write(
        root,
        "app/views/layouts/application.html.slv",
        &format!("{BEGIN}<%- yield %>{END}"),
    )?;
    write(
        root,
        "app/views/matrix_views/looped.html.slv",
        "<% for _turn in [1] %><%- partial(\"matrix_views/\" + @view_name, {\"title\": @title, \"items\": @items, \"user\": @user, \"count\": @count, \"empty\": @empty, \"missing\": @missing, \"html\": @html}) %><% end %>",
    )?;
    for view in views {
        let source = &view.source;
        write(
            root,
            &format!("app/views/matrix_views/{}.html.slv", view.name),
            source,
        )?;
        write(
            root,
            &format!("app/views/matrix_views/_{}.html.slv", view.name),
            source,
        )?;
    }
    Ok(())
}

/// `html` without the `<!--solidev:…-->` comments `--dev` puts around each
/// view and partial.
fn strip_dev_comments(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find("<!--solidev:") {
        out.push_str(&rest[..at]);
        match rest[at..].find("-->") {
            Some(close) => rest = &rest[at + close + 3..],
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// The page between `BEGIN` and `END`, squeezed.
fn page_text(body: &str) -> Option<String> {
    let start = body.find(BEGIN)? + BEGIN.len();
    let end = body[start..].find(END)? + start;
    Some(squeeze(&strip_dev_comments(&body[start..end])))
}

fn views_outcome(dev: bool) -> TestResult<Outcome> {
    let views = views()?;
    let app = tempfile::tempdir()?;
    view_app(app.path(), &views)?;
    let server = Server::start(app.path(), dev)?;
    let mode = if dev { "serve --dev" } else { "serve" };
    let mut outcome = Outcome::default();
    for round in ["first request", "second request"] {
        for view in &views {
            for (prefix, context) in [("/view/", "view"), ("/partial/", "partial in a loop")] {
                let body = server.get(&format!("{prefix}{}", view.name))?;
                match page_text(&body) {
                    Some(text) if text == view.expected => {}
                    Some(text) => outcome.case(
                        &view.name,
                        format!(
                            "{mode} / {context} ({round}): expected {:?}, got {text:?}",
                            view.expected
                        ),
                    ),
                    None => outcome.case(
                        &view.name,
                        format!(
                            "{mode} / {context} ({round}): {}",
                            body.chars().take(300).collect::<String>()
                        ),
                    ),
                }
            }
        }
    }
    Ok(outcome)
}

// --- syntax coverage -------------------------------------------------------

/// The language's own source files the construct lists are read from.
const AST_EXPR: &str = "crates/soli-syntax/src/ast/expr.rs";
const AST_STMT: &str = "crates/soli-syntax/src/ast/stmt.rs";
const LEXER_TOKENS: &str = "crates/soli-syntax/src/lexer/token.rs";
const TEMPLATE_PARSER: &str = "crates/soli-template-parser/src/parser.rs";

/// The enums whose every variant a case must use, and where they are written.
const COVERED_ENUMS: &[(&str, &str)] = &[
    (AST_EXPR, "ExprKind"),
    (AST_EXPR, "BinaryOp"),
    (AST_EXPR, "UnaryOp"),
    (AST_EXPR, "CompoundOp"),
    (AST_EXPR, "MatchPattern"),
    (AST_EXPR, "InterpolatedPart"),
    (AST_EXPR, "Argument"),
    (AST_STMT, "StmtKind"),
    (TEMPLATE_PARSER, "TemplateNode"),
];

fn source_file(rel: &str) -> TestResult<String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path).map_err(|e| format!("{rel}: {e}").into())
}

/// The variants of `pub enum name { … }` in `source`: the lines indented by
/// four spaces that start with a capital.
fn enum_variants(source: &str, name: &str) -> TestResult<Vec<String>> {
    let head = format!("pub enum {name} {{");
    let start = source
        .find(&head)
        .ok_or_else(|| format!("`{head}` not found"))?;
    let body = &source[start + head.len()..];
    let end = body
        .find("\n}")
        .ok_or_else(|| format!("{name} has no end"))?;
    let variants: Vec<String> = body[..end]
        .lines()
        .filter_map(|line| line.strip_prefix("    "))
        .filter(|line| line.starts_with(|c: char| c.is_ascii_uppercase()))
        .map(|line| {
            line.chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect()
        })
        .collect();
    if variants.is_empty() {
        return Err(format!("no variant read from {name}").into());
    }
    Ok(variants)
}

/// The words `TokenKind::keyword` recognises, from its source.
fn keywords(source: &str) -> TestResult<Vec<String>> {
    let start = source
        .find("pub fn keyword(")
        .ok_or("`pub fn keyword(` not found")?;
    let body = &source[start..];
    let end = body
        .find("_ => None")
        .ok_or("keyword() has no `_ => None`")?;
    let words: Vec<String> = body[..end]
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect();
    if words.len() < 20 {
        return Err(format!("only {} keywords read", words.len()).into());
    }
    Ok(words)
}

/// Every construct a case must use: `ExprKind::Match`, `keyword::unless`…
fn required_constructs() -> TestResult<Vec<String>> {
    let mut required = Vec::new();
    for (file, name) in COVERED_ENUMS {
        for variant in enum_variants(&source_file(file)?, name)? {
            required.push(format!("{name}::{variant}"));
        }
    }
    // The two kinds of output tag are two constructs.
    required.retain(|item| item != "TemplateNode::CoreOutput");
    required.push("TemplateNode::CoreOutput(escaped)".to_string());
    required.push("TemplateNode::CoreOutput(raw)".to_string());
    for word in keywords(&source_file(LEXER_TOKENS)?)? {
        required.push(format!("keyword::{word}"));
    }
    Ok(required)
}

/// The variant a serialized enum value names: `"Null"` or `{"Match": …}`.
fn variant_name(value: &serde_json::Value) -> Option<&str> {
    match value {
        serde_json::Value::String(name) => Some(name),
        serde_json::Value::Object(map) if map.len() == 1 => map.keys().next().map(String::as_str),
        _ => None,
    }
}

type Seen = std::cell::RefCell<std::collections::BTreeSet<String>>;

fn see_pattern(pattern: &serde_json::Value, seen: &Seen) {
    let Some(name) = variant_name(pattern) else {
        return;
    };
    seen.borrow_mut().insert(format!("MatchPattern::{name}"));
    let inner = &pattern[name];
    let nested: Vec<&serde_json::Value> = match name {
        "Array" => inner["elements"].as_array().into_iter().flatten().collect(),
        "Hash" => inner["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|field| &field[1])
            .collect(),
        "EnumVariant" => inner["bindings"].as_array().into_iter().flatten().collect(),
        _ => Vec::new(),
    };
    for pattern in nested {
        see_pattern(pattern, seen);
    }
}

/// The constructs one expression is, with its operator, arguments,
/// interpolated parts and match patterns.
fn see_expr(expr: &soli_syntax::ast::expr::Expr, seen: &Seen) {
    let Ok(value) = serde_json::to_value(&expr.kind) else {
        return;
    };
    let Some(name) = variant_name(&value) else {
        return;
    };
    let mut seen_now = seen.borrow_mut();
    seen_now.insert(format!("ExprKind::{name}"));
    let inner = &value[name];
    let mut each = |key: &str, enum_name: &str| {
        for item in inner[key].as_array().into_iter().flatten() {
            if let Some(variant) = variant_name(item) {
                seen_now.insert(format!("{enum_name}::{variant}"));
            }
        }
    };
    match name {
        "Call" => each("arguments", "Argument"),
        "New" => each("arguments", "Argument"),
        _ => {}
    }
    let operator = |enum_name: &str| {
        variant_name(&inner["operator"]).map(|variant| format!("{enum_name}::{variant}"))
    };
    let extra = match name {
        "Binary" => operator("BinaryOp"),
        "Unary" => operator("UnaryOp"),
        "CompoundAssign" => operator("CompoundOp"),
        _ => None,
    };
    seen_now.extend(extra);
    if name == "InterpolatedString" {
        for part in inner.as_array().into_iter().flatten() {
            if let Some(variant) = variant_name(part) {
                seen_now.insert(format!("InterpolatedPart::{variant}"));
            }
        }
    }
    drop(seen_now);
    if name == "Match" {
        for arm in inner["arms"].as_array().into_iter().flatten() {
            see_pattern(&arm["pattern"], seen);
        }
    }
}

fn see_stmts(stmts: &[soli_syntax::ast::stmt::Stmt], seen: &Seen) {
    soli_syntax::ast::walk::walk_stmts(
        stmts,
        &mut |stmt| {
            if let Some(name) = serde_json::to_value(&stmt.kind)
                .ok()
                .as_ref()
                .and_then(variant_name)
            {
                seen.borrow_mut().insert(format!("StmtKind::{name}"));
            }
        },
        &mut |expr| see_expr(expr, seen),
    );
}

fn see_expr_tree(expr: &soli_syntax::ast::expr::Expr, seen: &Seen) {
    soli_syntax::ast::walk::walk_expr(
        expr,
        &mut |stmt| {
            if let Some(name) = serde_json::to_value(&stmt.kind)
                .ok()
                .as_ref()
                .and_then(variant_name)
            {
                seen.borrow_mut().insert(format!("StmtKind::{name}"));
            }
        },
        &mut |expr| see_expr(expr, seen),
    );
}

/// The name of a template node, and the nodes and code inside it. Every
/// variant is named: a new one does not compile until it is added here, and
/// to the corpus.
fn template_node(node: &soli_template_parser::parser::TemplateNode, seen: &Seen) {
    use soli_template_parser::parser::TemplateNode;
    let (name, bodies): (&str, Vec<&[TemplateNode]>) = match node {
        TemplateNode::Literal(_) => ("Literal", Vec::new()),
        TemplateNode::If {
            condition,
            body,
            else_body,
            ..
        } => {
            see_expr_tree(condition, seen);
            let mut bodies = vec![body.as_slice()];
            bodies.extend(else_body.as_deref());
            ("If", bodies)
        }
        TemplateNode::For { iterable, body, .. } => {
            see_expr_tree(iterable, seen);
            ("For", vec![body.as_slice()])
        }
        TemplateNode::Yield(_) => ("Yield", Vec::new()),
        TemplateNode::ContentFor { body, .. } => ("ContentFor", vec![body.as_slice()]),
        TemplateNode::FormWith { body, .. } => ("FormWith", vec![body.as_slice()]),
        TemplateNode::Component { body, .. } => ("Component", vec![body.as_slice()]),
        TemplateNode::Partial { context, .. } => {
            if let Some(context) = context {
                see_expr_tree(context, seen);
            }
            ("Partial", Vec::new())
        }
        TemplateNode::CoreCodeBlock { stmts, .. } => {
            see_stmts(stmts, seen);
            ("CoreCodeBlock", Vec::new())
        }
        TemplateNode::CoreOutput { expr, escaped, .. } => {
            see_expr_tree(expr, seen);
            if *escaped {
                ("CoreOutput(escaped)", Vec::new())
            } else {
                ("CoreOutput(raw)", Vec::new())
            }
        }
    };
    seen.borrow_mut().insert(format!("TemplateNode::{name}"));
    for body in bodies {
        for node in body {
            template_node(node, seen);
        }
    }
}

/// Every construct the corpus uses: its `.sl` files parsed and walked, their
/// keywords read from the lexer's tokens, and its views parsed as templates.
fn seen_constructs() -> TestResult<std::collections::BTreeSet<String>> {
    let seen = Seen::default();
    let mut sources = vec![matrix_dir().join("fixtures.sl")];
    for entry in std::fs::read_dir(matrix_dir())? {
        let path = entry?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("cases") && name.ends_with(".sl") {
            sources.push(path);
        }
    }
    for path in &sources {
        let source = std::fs::read_to_string(path)?;
        let tokens = soli_syntax::lexer::Scanner::new(&source)
            .scan_tokens()
            .map_err(|e| format!("{}: {e:?}", path.display()))?;
        for token in &tokens {
            let lexeme = source
                .get(token.span.start as usize..token.span.end as usize)
                .unwrap_or("");
            if soli_syntax::lexer::TokenKind::keyword(lexeme).is_some() {
                seen.borrow_mut().insert(format!("keyword::{lexeme}"));
            }
        }
        let program = soli_syntax::parser::Parser::new(tokens)
            .parse()
            .map_err(|e| format!("{}: {e:?}", path.display()))?;
        see_stmts(&program.statements, &seen);
    }
    for view in views()? {
        let nodes = soli_template_parser::parser::parse_template(&view.source)
            .map_err(|e| format!("views/{}: {e}", view.name))?;
        for node in &nodes {
            template_node(node, &seen);
        }
    }
    Ok(seen.into_inner())
}

/// `tests/_context_matrix/uncovered.txt`: `Construct — why no case can use it`.
fn uncovered_list() -> TestResult<BTreeMap<String, String>> {
    let text = std::fs::read_to_string(matrix_dir().join("uncovered.txt"))?;
    let mut listed = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, reason) = line.split_once(" — ").unwrap_or((line, ""));
        listed.insert(name.trim().to_string(), reason.trim().to_string());
    }
    Ok(listed)
}

static SYNTAX: OnceLock<Result<std::collections::BTreeSet<String>, String>> = OnceLock::new();

fn seen_shared() -> Result<&'static std::collections::BTreeSet<String>, Failed> {
    SYNTAX
        .get_or_init(|| seen_constructs().map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| Failed::from(error.as_str()))
}

/// One test per construct, and one that keeps `uncovered.txt` honest.
fn syntax_trials() -> TestResult<Vec<Trial>> {
    let required = required_constructs()?;
    let listed = uncovered_list()?;
    let mut trials = Vec::new();
    for item in &required {
        let name = format!("syntax::{item}");
        if listed.contains_key(item) {
            trials.push(Trial::test(name, || Ok(())).with_ignored_flag(true));
            continue;
        }
        let item = item.clone();
        trials.push(Trial::test(name, move || {
            if seen_shared()?.contains(&item) {
                Ok(())
            } else {
                Err(format!(
                    "no case of tests/_context_matrix uses {item}: add one to a \
                     cases_*.sl file (or views/ for a template construct), or list \
                     it in tests/_context_matrix/uncovered.txt with the reason"
                )
                .into())
            }
        }));
    }
    trials.push(Trial::test("syntax::_uncovered_list", move || {
        let seen = seen_shared()?;
        let mut wrong = Vec::new();
        for (item, reason) in &listed {
            if !required.contains(item) {
                wrong.push(format!("{item}: no such construct (renamed or removed?)"));
            } else if seen.contains(item) {
                wrong.push(format!("{item}: a case uses it now; remove its line"));
            } else if reason.is_empty() {
                wrong.push(format!("{item}: say why, after ` — `"));
            }
        }
        if wrong.is_empty() {
            Ok(())
        } else {
            Err(format!("uncovered.txt:\n  {}", wrong.join("\n  ")).into())
        }
    }));
    Ok(trials)
}

// --- the harness -----------------------------------------------------------

static SCRIPT: Shared = OnceLock::new();
static SPEC: Shared = OnceLock::new();
static SERVE: Shared = OnceLock::new();
static SERVE_DEV: Shared = OnceLock::new();
static VIEWS: Shared = OnceLock::new();
static VIEWS_DEV: Shared = OnceLock::new();

/// The places: the prefix of their tests, their outcome, how it is computed.
type Place = (&'static str, &'static Shared, fn() -> TestResult<Outcome>);

static CASE_PLACES: &[Place] = &[
    ("script", &SCRIPT, script_outcome),
    ("spec", &SPEC, spec_outcome),
    ("serve", &SERVE, || served_outcome(false)),
    ("serve_dev", &SERVE_DEV, || served_outcome(true)),
];

static VIEW_PLACES: &[Place] = &[
    ("views::serve", &VIEWS, || views_outcome(false)),
    ("views::serve_dev", &VIEWS_DEV, || views_outcome(true)),
];

fn trials() -> TestResult<Vec<Trial>> {
    let cases = corpus()?;
    let views = views()?;
    let mut trials = syntax_trials()?;
    for (places, names) in [
        (
            CASE_PLACES,
            cases
                .iter()
                .map(|case| case.name.clone())
                .collect::<Vec<_>>(),
        ),
        (
            VIEW_PLACES,
            views.iter().map(|view| view.name.clone()).collect(),
        ),
    ] {
        for &(prefix, lock, compute) in places {
            trials.push(Trial::test(format!("{prefix}::_run"), move || {
                shared(lock, compute)?.run_verdict()
            }));
            for name in &names {
                let name = name.clone();
                trials.push(Trial::test(format!("{prefix}::{name}"), move || {
                    shared(lock, compute)?.verdict(&name)
                }));
            }
        }
    }
    Ok(trials)
}

fn main() {
    let arguments = Arguments::from_args();
    let trials = trials().unwrap_or_else(|error| {
        let message = error.to_string();
        vec![Trial::test("corpus", move || Err(message.as_str().into()))]
    });
    libtest_mimic::run(&arguments, trials).exit();
}
