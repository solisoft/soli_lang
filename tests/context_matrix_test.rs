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
//! A case is `def name # => value` … `end`, with no parameters. The test
//! reports every mismatch at once, named `context / case`.

use std::collections::BTreeMap;
use std::error::Error;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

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
    if cases.len() < 628 {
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

/// Every `context / case` whose answer is not the expected value.
fn compare(
    context: &str,
    cases: &[Case],
    got: &BTreeMap<String, String>,
    failures: &mut Vec<String>,
) {
    for case in cases {
        match got.get(&case.name) {
            Some(value) if *value == case.expected => {}
            Some(value) => failures.push(format!(
                "{} — {context}: expected {:?}, got {value:?}",
                case.name, case.expected
            )),
            None => failures.push(format!("{} — {context}: no answer", case.name)),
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

#[test]
fn every_case_gives_its_value_in_a_script() -> TestResult {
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
    let mut failures = Vec::new();
    for context in ["script", "script method", "script static", "script lambda"] {
        let empty = BTreeMap::new();
        compare(
            context,
            &cases,
            grouped.get(context).unwrap_or(&empty),
            &mut failures,
        );
    }
    report(&failures)
}

#[test]
fn every_case_gives_its_value_in_a_spec() -> TestResult {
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
    let (out, err, ok) = run(Command::new(soli())
        .current_dir(dir.path())
        .args(["test", "tests/matrix_spec.sl", "--no-coverage"])
        .env_remove("SOLI_TEST_STRICT")
        .env_remove("SOLI_REQUIRE_DB")
        .env_remove("SOLI_REQUIRE"))?;
    if !ok {
        return Err(format!("the matrix spec failed:\n{out}\n{err}").into());
    }
    let wanted = format!("{} tests", cases.len());
    if !out.contains(&wanted) {
        return Err(format!("expected `{wanted}` in the run:\n{out}").into());
    }
    Ok(())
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

fn check_served(dev: bool) -> TestResult {
    let cases = corpus()?;
    let app = tempfile::tempdir()?;
    served_app(app.path(), &cases)?;
    let server = Server::start(app.path(), dev)?;
    let mode = if dev { "serve --dev" } else { "serve" };
    let mut failures = Vec::new();
    for round in ["first request", "second request"] {
        for (route, context) in SERVED {
            let body = server.get(route)?;
            let got = parse_lines(&body);
            if got.is_empty() {
                failures.push(format!(
                    "{mode} / {context} ({round}): no answer: {}",
                    body.chars().take(400).collect::<String>()
                ));
                continue;
            }
            if *route == "/helper_view" && got.get("__t").map(String::as_str) != Some("Hello") {
                failures.push(format!(
                    "t(\"matrix.hello\") — {mode} / view ({round}): got {:?}",
                    got.get("__t")
                ));
            }
            compare(
                &format!("{mode} / {context} ({round})"),
                &cases,
                &got,
                &mut failures,
            );
        }
        check_live(&server, mode, &cases, &mut failures)?;
    }
    report(&failures)
}

#[test]
fn every_case_gives_its_value_under_serve() -> TestResult {
    check_served(false)
}

#[test]
fn every_case_gives_its_value_under_serve_dev() -> TestResult {
    check_served(true)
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

fn check_live(
    server: &Server,
    mode: &str,
    cases: &[Case],
    failures: &mut Vec<String>,
) -> TestResult {
    let (first, after_event) = match live_renders(server) {
        Ok(renders) => renders,
        Err(error) => {
            failures.push(format!("{mode} / live: {error}"));
            return Ok(());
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
                failures,
            );
        }
        let single = |context: &str, name: &str| {
            grouped
                .get(context)
                .and_then(|answers| answers.get(name))
                .cloned()
        };
        if single("live t", "hello").as_deref() != Some("Hello") {
            failures.push(format!(
                "t(\"matrix.hello\") — {mode} / live template ({round}): got {:?}",
                single("live t", "hello")
            ));
        }
        if single("live turn", "turn").as_deref() != Some(turn) {
            failures.push(format!(
                "turn — {mode} / live state ({round}): expected {turn}, got {:?}",
                single("live turn", "turn")
            ));
        }
    }
    Ok(())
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

fn check_views(dev: bool) -> TestResult {
    let views = views()?;
    let app = tempfile::tempdir()?;
    view_app(app.path(), &views)?;
    let server = Server::start(app.path(), dev)?;
    let mode = if dev { "serve --dev" } else { "serve" };
    let mut failures = Vec::new();
    for round in ["first request", "second request"] {
        for view in &views {
            for (prefix, context) in [("/view/", "view"), ("/partial/", "partial in a loop")] {
                let body = server.get(&format!("{prefix}{}", view.name))?;
                match page_text(&body) {
                    Some(text) if text == view.expected => {}
                    Some(text) => failures.push(format!(
                        "{} — {mode} / {context} ({round}): expected {:?}, got {text:?}",
                        view.name, view.expected
                    )),
                    None => failures.push(format!(
                        "{} — {mode} / {context} ({round}): {}",
                        view.name,
                        body.chars().take(300).collect::<String>()
                    )),
                }
            }
        }
    }
    report(&failures)
}

#[test]
fn every_view_renders_its_text_under_serve() -> TestResult {
    check_views(false)
}

#[test]
fn every_view_renders_its_text_under_serve_dev() -> TestResult {
    check_views(true)
}

/// Every failure, sorted so one case's contexts sit together.
fn report(failures: &[String]) -> TestResult {
    if failures.is_empty() {
        return Ok(());
    }
    let mut failures = failures.to_vec();
    failures.sort();
    Err(format!(
        "{} answer(s) differ from the corpus:\n  {}",
        failures.len(),
        failures.join("\n  ")
    )
    .into())
}
