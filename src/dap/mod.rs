//! `soli dap`: a Debug Adapter Protocol server on stdin/stdout, so VS Code,
//! Zed, nvim-dap and Helix can set breakpoints in a Soli script, step through
//! it, and look at its frames and variables.
//!
//! One process per debugging session. The editor sends `launch` with the
//! script; the program starts at `configurationDone`, on its own thread, on
//! the tree-walker (the engine the debugger can stop). Stopping, stepping
//! and inspecting go through `crate::debug::session`; everything that reads
//! the paused program runs on the program's thread.
//!
//! The protocol owns stdout, so the program's own output is captured (fd 1
//! is pointed at a pipe) and forwarded as `output` events.

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value as Json};

use crate::debug::session::{self, Command, Event};
use crate::interpreter::executor::debugger;

mod inspector;
pub(crate) use inspector::inspector_address;
pub use inspector::start_inspector;

/// How long an inspection waits for the program's thread to answer.
const INSPECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The one thread the adapter reports: the program's.
const THREAD_ID: i64 = 1;

type Out = Arc<Mutex<Box<dyn Write + Send>>>;

/// Writes protocol messages, numbering them.
#[derive(Clone)]
struct Wire {
    out: Out,
    seq: Arc<AtomicI64>,
}

impl Wire {
    fn send(&self, mut message: Json) {
        message["seq"] = json!(self.seq.fetch_add(1, Ordering::Relaxed));
        let body = message.to_string();
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        let _ = write!(out, "Content-Length: {}\r\n\r\n{}", body.len(), body);
        let _ = out.flush();
    }

    fn event(&self, event: &str, body: Json) {
        self.send(json!({"type": "event", "event": event, "body": body}));
    }

    fn respond(&self, request: &Json, result: Result<Json, String>) {
        let command = request["command"].clone();
        let request_seq = request["seq"].clone();
        match result {
            Ok(body) => self.send(json!({
                "type": "response", "request_seq": request_seq, "success": true,
                "command": command, "body": body,
            })),
            Err(message) => self.send(json!({
                "type": "response", "request_seq": request_seq, "success": false,
                "command": command, "message": message,
                "body": {"error": {"id": 1, "format": message}},
            })),
        }
    }
}

/// The longest message, and header line, an editor may send. The largest it
/// has are an expression to evaluate and a file's breakpoints.
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_HEADER_BYTES: u64 = 8 * 1024;

/// Read one `Content-Length`-framed message. `None` ends the connection: it
/// closed, or sent something no editor does. The length is the sender's word,
/// and under `--inspect` it is read before the token: it was allocated as
/// given, and a huge one took the server down.
fn read_message(input: &mut impl BufRead) -> Option<Json> {
    let mut length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let mut header = input.by_ref().take(MAX_HEADER_BYTES);
        if header.read_line(&mut line).ok()? == 0 || !line.ends_with('\n') {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length:") {
            length = value.trim().parse().ok();
        }
    }
    let mut body = vec![0u8; length.filter(|n| *n <= MAX_MESSAGE_BYTES)?];
    input.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

/// What `launch` asked for.
#[derive(Default, Clone)]
struct Launch {
    program: String,
    stop_on_entry: bool,
    /// `"test"`: run `program` (a spec file or directory) with `soli test`.
    test: bool,
    /// `soli test --filter`.
    filter: Option<String>,
}

/// Runs specs for `launch` in test mode: `soli test` lives in the CLI, which
/// hands it over before starting the adapter. Arguments: the spec path and
/// the optional name filter.
pub type TestRunner = fn(&str, Option<&str>);

static TEST_RUNNER: std::sync::OnceLock<TestRunner> = std::sync::OnceLock::new();

/// Let `launch` with `"mode": "test"` run specs (called by the CLI).
pub fn set_test_runner(runner: TestRunner) {
    let _ = TEST_RUNNER.set(runner);
}

struct Adapter {
    wire: Wire,
    commands: Sender<Command>,
    launch: Option<Launch>,
    /// Set while the program is stopped: inspections are answered only then.
    stopped: Arc<AtomicBool>,
    started: bool,
    /// `soli serve --inspect`: the token `attach` must carry. `None` for
    /// `soli dap`, which launches its own program.
    inspector_token: Option<String>,
    /// The editor sent `attach` with the right token.
    authorized: bool,
    /// The connection is to close after this request's answer.
    closing: bool,
}

impl Adapter {
    fn new(wire: Wire, commands: Sender<Command>, stopped: Arc<AtomicBool>) -> Adapter {
        Adapter {
            wire,
            commands,
            launch: None,
            stopped,
            started: false,
            inspector_token: None,
            authorized: false,
            closing: false,
        }
    }

    fn handle(&mut self, request: &Json) -> Option<Result<Json, String>> {
        let args = &request["arguments"];
        let command = request["command"].as_str().unwrap_or_default();
        if self.inspector_token.is_some()
            && !self.authorized
            && !matches!(command, "initialize" | "attach" | "disconnect")
        {
            return Some(Err("attach first, with the dev token".into()));
        }
        let result = match command {
            "initialize" => {
                let capabilities = json!({
                    "supportsConfigurationDoneRequest": true,
                    "supportsEvaluateForHovers": true,
                    "supportsTerminateRequest": true,
                    "supportsConditionalBreakpoints": true,
                    "supportsHitConditionalBreakpoints": true,
                    "supportsLogPoints": true,
                    "supportsDelayedStackTraceLoading":true,
                });
                self.wire.respond(request, Ok(capabilities));
                self.wire.event("initialized", json!({}));
                return None;
            }
            "launch" if self.inspector_token.is_some() => {
                Err("this is a running soli serve: use attach".into())
            }
            "launch" => self.launch(args),
            "attach" => self.attach(args),
            "setBreakpoints" => Ok(set_breakpoints(args)),
            "setExceptionBreakpoints" => Ok(json!({"breakpoints": []})),
            "configurationDone" => {
                // Answer first, then start: the program can reach a
                // breakpoint before this function returns, and its `stopped`
                // event would otherwise overtake the response. An event may
                // legally come first, but a client that reads strictly in
                // order waits for a response it believes is still due.
                self.wire.respond(request, Ok(json!({})));
                if self.inspector_token.is_none() {
                    self.start();
                }
                return None;
            }
            "threads" => Ok(json!({"threads": [{"id": THREAD_ID, "name": "main"}]})),
            "stackTrace" => {
                let (start, levels) = page(args, "startFrame", "levels");
                self.inspect(move |_| Ok(debugger::stack_page(start, levels)))
            }
            "scopes" => {
                let depth = args["frameId"].as_u64().unwrap_or(0) as usize;
                self.inspect(move |_| Ok(debugger::scopes(depth)))
            }
            "variables" => {
                let reference = args["variablesReference"].as_u64().unwrap_or(0) as usize;
                let (start, count) = page(args, "start", "count");
                let indexed = match args["filter"].as_str() {
                    Some("indexed") => Some(true),
                    Some("named") => Some(false),
                    _ => None,
                };
                self.inspect(move |_| Ok(debugger::variable_page(reference, start, count, indexed)))
            }
            "evaluate" => {
                let expression = args["expression"].as_str().unwrap_or_default().to_string();
                let depth = args["frameId"].as_u64().map(|d| d as usize);
                self.inspect(move |target| target.evaluate(&expression, depth))
            }
            "continue" => self
                .resume(Command::Continue)
                .map(|_| json!({"allThreadsContinued": true})),
            "next" => self.resume(Command::Next),
            "stepIn" => self.resume(Command::StepIn),
            "stepOut" => self.resume(Command::StepOut),
            "pause" => {
                session::request_pause();
                Ok(json!({}))
            }
            "disconnect" | "terminate" if self.inspector_token.is_some() => {
                // Leaving a running server: the connection closes, the
                // server goes on.
                self.closing = true;
                Ok(json!({}))
            }
            "disconnect" | "terminate" => {
                self.wire.respond(request, Ok(json!({})));
                std::process::exit(0);
            }
            other => Err(format!("unsupported request {other}")),
        };
        Some(result)
    }

    /// `attach` to a `soli serve --inspect`: the dev token, compared in
    /// constant time. A wrong one closes the connection.
    fn attach(&mut self, args: &Json) -> Result<Json, String> {
        let Some(token) = &self.inspector_token else {
            return Err(
                "soli dap launches a script; attach to `soli serve --dev --inspect`".into(),
            );
        };
        let given = args["token"].as_str().unwrap_or_default();
        if !inspector::constant_time_eq(given, token) {
            self.closing = true;
            return Err("wrong or missing \"token\" (the dev token soli serve printed)".into());
        }
        self.authorized = true;
        session::set_client_connected(true);
        Ok(json!({}))
    }

    fn launch(&mut self, args: &Json) -> Result<Json, String> {
        let program = args["program"]
            .as_str()
            .filter(|p| !p.is_empty())
            .ok_or("launch needs \"program\": the .sl script to run")?;
        if let Some(cwd) = args["cwd"].as_str().filter(|c| !c.is_empty()) {
            std::env::set_current_dir(cwd).map_err(|e| format!("cannot use cwd {cwd}: {e}"))?;
        }
        let program = session::normalize_path(program);
        let test = match args["mode"].as_str().unwrap_or("script") {
            "script" => false,
            "test" => true,
            other => return Err(format!("mode is \"script\" or \"test\", not \"{other}\"")),
        };
        let exists = if test {
            std::path::Path::new(&program).exists()
        } else {
            std::path::Path::new(&program).is_file()
        };
        if !exists {
            return Err(format!("{program} is not a file"));
        }
        if test && TEST_RUNNER.get().is_none() {
            return Err("this build cannot run specs under the debugger".into());
        }
        self.launch = Some(Launch {
            program,
            stop_on_entry: args["stopOnEntry"].as_bool().unwrap_or(false),
            test,
            filter: args["filter"].as_str().map(str::to_string),
        });
        // `engine: "tree"` is accepted and runs on the VM, the only engine.
        match args["engine"].as_str().unwrap_or("vm") {
            "vm" => {}
            "tree" => crate::note_tree_engine_removed("engine \"tree\""),
            other => return Err(format!("engine is \"vm\", not \"{other}\"")),
        }
        Ok(json!({}))
    }

    /// Run the launched program on its own thread.
    fn start(&mut self) {
        if self.started {
            return;
        }
        let Some(launch) = self.launch.clone() else {
            return;
        };
        self.started = true;
        let spawned = std::thread::Builder::new()
            .name("soli-debuggee".to_string())
            .stack_size(crate::serve::server_constants::worker_stack_bytes())
            .spawn(move || {
                if launch.stop_on_entry {
                    crate::interpreter::executor::debugger::stop_on_entry();
                }
                if launch.test {
                    // The runner marks its (single) worker thread as the
                    // debuggee; its own exits come back through
                    // `session::exit`.
                    if let Some(runner) = TEST_RUNNER.get() {
                        runner(&launch.program, launch.filter.as_deref());
                    }
                    let _ = std::io::stdout().flush();
                    session::send(Event::Finished { error: None });
                    return;
                }
                crate::debug::set_thread_listener(crate::debug::DEBUGGEE, true);
                let result = crate::debug_script_file(std::path::Path::new(&launch.program));
                let _ = std::io::stdout().flush();
                session::send(Event::Finished {
                    error: result.err(),
                });
            });
        if let Err(e) = spawned {
            session::send(Event::Finished {
                error: Some(format!("could not start the program: {e}")),
            });
        }
    }

    /// Run `f` on the paused program's thread and wait for its answer.
    fn inspect(
        &self,
        f: impl FnOnce(&mut dyn debugger::Paused) -> Result<Json, String> + Send + 'static,
    ) -> Result<Json, String> {
        if !self.stopped.load(Ordering::Acquire) {
            return Err("the program is running".into());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.commands
            .send(Command::Inspect(Box::new(move |interpreter| {
                let _ = tx.send(f(interpreter));
            })))
            .map_err(|_| "the program has ended".to_string())?;
        rx.recv_timeout(INSPECT_TIMEOUT)
            .map_err(|_| "the program did not answer".to_string())?
    }

    fn resume(&self, command: Command) -> Result<Json, String> {
        if !self.stopped.swap(false, Ordering::AcqRel) {
            return Err("the program is not stopped".into());
        }
        self.commands
            .send(command)
            .map_err(|_| "the program has ended".to_string())?;
        Ok(json!({}))
    }
}

// An omitted or zero count requests all remaining entries in DAP.
fn page(args: &Json, offset: &str, limit: &str) -> (usize, usize) {
    let number = |key: &str| args[key].as_u64().and_then(|n| usize::try_from(n).ok());
    (
        number(offset).unwrap_or(0),
        number(limit).filter(|&n| n > 0).unwrap_or(usize::MAX),
    )
}

fn set_breakpoints(args: &Json) -> Json {
    let path = args["source"]["path"].as_str().unwrap_or_default();
    let text = |b: &Json, key: &str| {
        b[key]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    };
    let mut specs = Vec::new();
    let mut breakpoints = Vec::new();
    for b in args["breakpoints"].as_array().into_iter().flatten() {
        let Some(line) = b["line"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0)
        else {
            breakpoints.push(json!({"verified":false,"message":"Expected a positive line number"}));
            continue;
        };
        let spec = session::Breakpoint {
            line,
            condition: text(b, "condition"),
            hit_condition: text(b, "hitCondition"),
            log_message: text(b, "logMessage"),
        };
        let error = if path.is_empty() {
            Some("Missing source path")
        } else if spec
            .hit_condition
            .as_deref()
            .is_some_and(|s| session::parse_hit_condition(s).is_none())
        {
            Some("Invalid hit count. Use N, == N, >= N, > N or % N with a nonzero divisor")
        } else if spec.condition.as_deref().is_some_and(|source| {
            crate::lexer::Scanner::new(source)
                .scan_tokens()
                .ok()
                .and_then(|tokens| crate::parser::Parser::new(tokens).parse().ok())
                .is_none_or(|program| program.statements.is_empty())
        }) {
            Some("Invalid Soli breakpoint condition")
        } else if specs
            .iter()
            .any(|other: &session::Breakpoint| other.line == line)
        {
            Some("Only one breakpoint per line is supported")
        } else {
            None
        };
        if let Some(message) = error {
            breakpoints.push(json!({"line":line,"verified":false,"message":message}));
        } else {
            specs.push(spec);
            breakpoints.push(json!({"verified":true,"line":line}));
        }
    }
    session::set_breakpoint_specs(path, specs);
    json!({"breakpoints": breakpoints})
}

/// Forward what the program's thread reports as protocol events.
fn pump_events(wire: Wire, events: std::sync::mpsc::Receiver<Event>, stopped: Arc<AtomicBool>) {
    for event in events {
        match event {
            Event::Stopped {
                reason,
                description,
            } => {
                stopped.store(true, Ordering::Release);
                send_stopped(&wire, reason, &description);
            }
            Event::Finished { error } => {
                // Let the output pump deliver what the program printed last.
                std::thread::sleep(Duration::from_millis(150));
                if let Some(message) = &error {
                    wire.event(
                        "output",
                        json!({"category": "stderr", "output": format!("{message}\n")}),
                    );
                }
                let code = i64::from(error.is_some());
                wire.event("exited", json!({"exitCode": code}));
                wire.event("terminated", json!({}));
            }
            Event::Output { text } => {
                wire.event("output", json!({"category": "console", "output": text}));
            }
        }
    }
}

fn send_stopped(wire: &Wire, reason: &str, description: &str) {
    wire.event(
        "stopped",
        json!({
            "reason": reason, "description": description,
            "threadId": THREAD_ID, "allThreadsStopped": true,
        }),
    );
}

/// Keep the real stdout for the protocol and route fd 1 into a pipe whose
/// lines become `output` events.
#[cfg(unix)]
fn capture_stdout(wire_out: &mut Option<Out>) -> Result<std::fs::File, String> {
    use std::os::unix::io::FromRawFd;
    let _ = std::io::stdout().flush();
    let protocol = unsafe { libc::dup(1) };
    if protocol < 0 {
        return Err("could not duplicate stdout".into());
    }
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err("could not create a pipe for the program's output".into());
    }
    if unsafe { libc::dup2(fds[1], 1) } < 0 {
        return Err("could not redirect stdout".into());
    }
    unsafe { libc::close(fds[1]) };
    *wire_out = Some(Arc::new(Mutex::new(Box::new(unsafe {
        std::fs::File::from_raw_fd(protocol)
    }))));
    Ok(unsafe { std::fs::File::from_raw_fd(fds[0]) })
}

#[cfg(not(unix))]
fn capture_stdout(_wire_out: &mut Option<Out>) -> Result<std::fs::File, String> {
    Err("soli dap captures the program's output on Unix only".into())
}

/// Run the adapter until the editor disconnects. Returns the exit code.
pub fn run() -> i32 {
    let mut out: Option<Out> = None;
    let program_output = match capture_stdout(&mut out) {
        Ok(reader) => Some(reader),
        Err(e) => {
            eprintln!("soli dap: {e}; the program's output may disturb the protocol");
            None
        }
    };
    let out = out.unwrap_or_else(|| Arc::new(Mutex::new(Box::new(std::io::stdout()))));
    let wire = Wire {
        out,
        seq: Arc::new(AtomicI64::new(1)),
    };
    if let Some(reader) = program_output {
        let wire = wire.clone();
        std::thread::spawn(move || {
            let mut lines = BufReader::new(reader);
            loop {
                let mut line = String::new();
                match lines.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => wire.event("output", json!({"category": "stdout", "output": line})),
                }
            }
        });
    }

    let (commands, events) = match session::open() {
        Ok(channels) => channels,
        Err(e) => {
            eprintln!("soli dap: {e}");
            return 1;
        }
    };
    // The editor that started this process is the client.
    session::set_client_connected(true);
    let stopped = Arc::new(AtomicBool::new(false));
    {
        let wire = wire.clone();
        let stopped = stopped.clone();
        std::thread::spawn(move || pump_events(wire, events, stopped));
    }

    let mut adapter = Adapter::new(wire.clone(), commands, stopped);
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    while let Some(request) = read_message(&mut input) {
        if request["type"] != "request" {
            continue;
        }
        if let Some(result) = adapter.handle(&request) {
            wire.respond(&request, result);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_framed_message_is_read_whole() {
        let body = r#"{"seq":1,"type":"request","command":"threads"}"#;
        let framed = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        let mut input = std::io::Cursor::new(framed.into_bytes());
        let message = read_message(&mut input).unwrap();
        assert_eq!(message["command"], "threads");
        assert!(read_message(&mut input).is_none());
    }

    #[test]
    fn breakpoints_answer_verified_lines() {
        let _ = session::open();
        let answer = set_breakpoints(&json!({
            "source": {"path": "/tmp/dap_spec.sl"},
            "breakpoints": [{"line": 3}, {"line": 7}],
        }));
        assert_eq!(
            answer["breakpoints"][1],
            json!({"verified": true, "line": 7})
        );
    }
}
