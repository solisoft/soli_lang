//! `soli dap` driven over stdio, as an editor drives it: launch a script,
//! stop at a breakpoint, read the stack, scopes and variables, evaluate in
//! the paused frame, step, stop at `debug()`, and run to the end.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use serde_json::{json, Value};

const PROGRAM: &str = r#"def add(a, b)
  total = a + b
  total * 2
end

user = {"name": "Ada", "tags": ["x", "y"]}
print("start")
result = add(2, 3)
print("result #{result}")
debug()
print("after debug")
"#;

struct Client {
    child: Child,
    stdin: ChildStdin,
    messages: Receiver<Value>,
    seq: i64,
    output: String,
    /// Events read while a response was awaited, oldest first. An adapter may
    /// send an event before the response to the request that caused it;
    /// dropping it there made `wait_event` wait for one that had come and
    /// gone (the VM reaches its breakpoint fast enough to do this).
    pending: std::collections::VecDeque<Value>,
}

fn reader(stdout: ChildStdout) -> Receiver<Value> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut input = BufReader::new(stdout);
        loop {
            let mut length = None;
            loop {
                let mut line = String::new();
                if input.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                if let Some(value) = line.strip_prefix("Content-Length:") {
                    length = value.trim().parse::<usize>().ok();
                }
            }
            let mut body = vec![0u8; length.expect("a Content-Length header")];
            input.read_exact(&mut body).unwrap();
            if tx.send(serde_json::from_slice(&body).unwrap()).is_err() {
                return;
            }
        }
    });
    rx
}

impl Client {
    fn start() -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_soli"))
            .arg("dap")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("soli dap starts");
        let stdin = child.stdin.take().unwrap();
        let messages = reader(child.stdout.take().unwrap());
        Client {
            child,
            stdin,
            messages,
            seq: 0,
            output: String::new(),
            pending: std::collections::VecDeque::new(),
        }
    }

    fn next_message(&mut self) -> Value {
        let message = self
            .messages
            .recv_timeout(Duration::from_secs(20))
            .expect("the adapter answers in time");
        if message["event"] == "output" {
            self.output
                .push_str(message["body"]["output"].as_str().unwrap_or_default());
        }
        message
    }

    fn request(&mut self, command: &str, arguments: Value) -> Value {
        self.seq += 1;
        let body =
            json!({"seq": self.seq, "type": "request", "command": command, "arguments": arguments})
                .to_string();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
        self.stdin.flush().unwrap();
        let seq = self.seq;
        loop {
            let message = self.next_message();
            if message["type"] == "response" && message["request_seq"] == seq {
                assert_eq!(message["success"], true, "{command}: {message}");
                return message["body"].clone();
            }
            if message["type"] == "event" {
                self.pending.push_back(message);
            }
        }
    }

    fn wait_event(&mut self, event: &str) -> Value {
        loop {
            let message = match self.pending.pop_front() {
                Some(message) => message,
                None => self.next_message(),
            };
            if message["type"] == "event" && message["event"] == event {
                return message["body"].clone();
            }
        }
    }

    fn top_frames(&mut self) -> Vec<(String, i64)> {
        self.request("stackTrace", json!({"threadId": 1}))["stackFrames"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                (
                    f["name"].as_str().unwrap().to_string(),
                    f["line"].as_i64().unwrap(),
                )
            })
            .collect()
    }

    fn variables(&mut self, reference: &Value) -> Vec<(String, String)> {
        self.request("variables", json!({"variablesReference": reference}))["variables"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| {
                (
                    v["name"].as_str().unwrap().to_string(),
                    v["value"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// A script stops, steps and shows its variables on the VM, which a debugger
/// stops through the statement markers it compiles in.
#[test]
fn a_script_stops_steps_and_shows_its_variables() {
    script_scenario("vm");
}

/// `engine: "tree"` (the tree-walker is gone) runs on the VM all the same.
#[test]
fn the_tree_engine_name_runs_on_the_vm() {
    script_scenario("tree");
}

fn script_scenario(engine: &str) {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("prog.sl");
    std::fs::write(&program, PROGRAM).unwrap();
    let program = program.to_string_lossy().to_string();

    let mut client = Client::start();
    let capabilities = client.request("initialize", json!({"adapterID": "soli"}));
    assert_eq!(capabilities["supportsConfigurationDoneRequest"], true);
    client.wait_event("initialized");
    client.request("launch", json!({"program": program, "engine": engine}));
    let set = client.request(
        "setBreakpoints",
        json!({"source": {"path": program}, "breakpoints": [{"line": 2}]}),
    );
    assert_eq!(set["breakpoints"][0]["verified"], true);
    client.request("configurationDone", json!({}));

    let stopped = client.wait_event("stopped");
    assert_eq!(stopped["reason"], "breakpoint");
    assert_eq!(
        client.top_frames(),
        [("add".to_string(), 2), ("<main>".to_string(), 8)]
    );

    let scopes = client.request("scopes", json!({"frameId": 1}));
    let locals = client.variables(&scopes["scopes"][0]["variablesReference"]);
    assert_eq!(
        locals,
        [
            ("a".to_string(), "2".to_string()),
            ("b".to_string(), "3".to_string())
        ]
    );
    let globals = client.variables(&scopes["scopes"][1]["variablesReference"]);
    let names: Vec<&str> = globals.iter().map(|(n, _)| n.as_str()).collect();
    // The VM keeps a script's top-level variables in the `<main>` frame's
    // slots: `user` is a local of that frame.
    assert_eq!(names, ["add"], "builtins stay out of Globals");
    let main = client.request("scopes", json!({"frameId": 0}));
    let user_scope = main["scopes"][0]["variablesReference"].clone();

    // Expand the hash.
    let globals_raw = client.request("variables", json!({"variablesReference": user_scope}));
    let user = globals_raw["variables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "user")
        .unwrap()["variablesReference"]
        .clone();
    let fields = client.variables(&user);
    assert_eq!(fields[0], ("name".to_string(), "\"Ada\"".to_string()));
    assert_eq!(fields[1], ("tags".to_string(), "Array(2)".to_string()));

    let evaluated = client.request("evaluate", json!({"expression": "a * 10", "frameId": 1}));
    assert_eq!(evaluated["result"], "20");

    client.request("next", json!({"threadId": 1}));
    client.wait_event("stopped");
    assert_eq!(client.top_frames()[0], ("add".to_string(), 3));

    client.request("stepOut", json!({"threadId": 1}));
    client.wait_event("stopped");
    assert_eq!(client.top_frames(), [("<main>".to_string(), 9)]);

    client.request("continue", json!({"threadId": 1}));
    let at_debug = client.wait_event("stopped");
    assert!(
        at_debug["description"]
            .as_str()
            .unwrap()
            .starts_with("debug() at"),
        "{at_debug}"
    );

    client.request("continue", json!({"threadId": 1}));
    let exited = client.wait_event("exited");
    assert_eq!(exited["exitCode"], 0);
    client.wait_event("terminated");
    assert!(
        client.output.contains("start\n") && client.output.contains("after debug\n"),
        "the program's output comes back as output events: {:?}",
        client.output
    );
}

#[test]
fn an_uncaught_error_is_reported_and_ends_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("boom.sl");
    std::fs::write(&program, "x = 1\nprint(nope)\n").unwrap();
    let program = program.to_string_lossy().to_string();

    let mut client = Client::start();
    client.request("initialize", json!({}));
    client.request("launch", json!({"program": program, "stopOnEntry": true}));
    client.request("configurationDone", json!({}));
    let stopped = client.wait_event("stopped");
    assert_eq!(
        stopped["reason"], "step",
        "stopOnEntry stops at the first line"
    );
    assert_eq!(client.top_frames(), [("<main>".to_string(), 1)]);
    client.request("continue", json!({"threadId": 1}));
    let exited = client.wait_event("exited");
    assert_eq!(exited["exitCode"], 1);
    assert!(
        client.output.contains("Undefined variable 'nope'"),
        "{}",
        client.output
    );
}

#[test]
fn launch_refuses_a_missing_program() {
    let mut client = Client::start();
    client.request("initialize", json!({}));
    client.seq += 1;
    let body = json!({"seq": client.seq, "type": "request", "command": "launch",
        "arguments": {"program": "/nonexistent/x.sl"}})
    .to_string();
    write!(
        client.stdin,
        "Content-Length: {}\r\n\r\n{}",
        body.len(),
        body
    )
    .unwrap();
    client.stdin.flush().unwrap();
    loop {
        let message = client.next_message();
        if message["type"] == "response" && message["command"] == "launch" {
            assert_eq!(message["success"], false);
            assert!(message["message"]
                .as_str()
                .unwrap()
                .contains("is not a file"));
            break;
        }
    }
}

/// `"mode": "test"`: the specs run under `soli test` (one worker), the
/// debugger stops in a helper a test calls, and the runner's failing exit
/// comes back as the session's exit code instead of killing the adapter.
#[test]
fn specs_run_under_the_debugger() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".env.test"), "SOLIDB_DATABASE=dap_spec\n").unwrap();
    std::fs::create_dir_all(dir.path().join("specs")).unwrap();
    let spec = dir.path().join("specs/math_spec.sl");
    std::fs::write(
        &spec,
        r#"def double(x)
  y = x * 2
  y
end

describe("math") do
  test("doubles") do
    value = double(4)
    assert_eq(value, 8)
  end

  test("fails") do
    assert_eq(double(1), 3)
  end
end
"#,
    )
    .unwrap();
    let spec = spec.to_string_lossy().to_string();

    let mut client = Client::start();
    client.request("initialize", json!({}));
    client.request(
        "launch",
        json!({"program": spec, "mode": "test", "cwd": dir.path().to_string_lossy()}),
    );
    client.request(
        "setBreakpoints",
        json!({"source": {"path": spec}, "breakpoints": [{"line": 2}]}),
    );
    client.request("configurationDone", json!({}));
    client.wait_event("stopped");
    let frames = client.top_frames();
    assert_eq!(frames[0], ("double".to_string(), 2));
    assert_eq!(frames.last().unwrap().0, "<main>");
    let scopes = client.request("scopes", json!({"frameId": frames.len() - 1}));
    let locals = client.variables(&scopes["scopes"][0]["variablesReference"]);
    assert_eq!(locals, [("x".to_string(), "4".to_string())]);

    client.request(
        "setBreakpoints",
        json!({"source": {"path": spec}, "breakpoints": []}),
    );
    client.request("continue", json!({"threadId": 1}));
    let exited = client.wait_event("exited");
    assert_eq!(exited["exitCode"], 1, "one spec fails");
    client.wait_event("terminated");
    assert!(
        client.output.contains("2 tests, 1 failed"),
        "{}",
        client.output
    );
}

const LOOP: &str = r#"total = 0
i = 0
while i < 10
  total = total + i
  i = i + 1
end
print("total #{total}")
"#;

/// Conditions, hit counts and logpoints, on both engines: `i == 7` stops
/// once, at i = 7; `== 3` stops on the third pass; a logpoint prints each
/// pass with its `{i}` and never stops.
#[test]
fn conditional_breakpoints_hit_counts_and_logpoints() {
    {
        let engine = "vm";
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("loop.sl");
        std::fs::write(&program, LOOP).unwrap();
        let program = program.to_string_lossy().to_string();

        let mut client = Client::start();
        let capabilities = client.request("initialize", json!({}));
        assert_eq!(capabilities["supportsConditionalBreakpoints"], true);
        assert_eq!(capabilities["supportsLogPoints"], true);
        client.request("launch", json!({"program": program, "engine": engine}));
        client.request(
            "setBreakpoints",
            json!({"source": {"path": program}, "breakpoints": [
                {"line": 4, "condition": "i == 7"},
                {"line": 5, "logMessage": "i was {i}, total {total}"},
            ]}),
        );
        client.request("configurationDone", json!({}));

        client.wait_event("stopped");
        let i = client.request("evaluate", json!({"expression": "i"}));
        assert_eq!(i["result"], "7", "{engine}: the condition held at i = 7");

        // Now stop on the second pass of line 4 from here on (hits are
        // counted again from when the breakpoints are set).
        client.request(
            "setBreakpoints",
            json!({"source": {"path": program}, "breakpoints": [
                {"line": 4, "hitCondition": "== 2"},
            ]}),
        );
        client.request("continue", json!({"threadId": 1}));
        client.wait_event("stopped");
        let i = client.request("evaluate", json!({"expression": "i"}));
        // Counted from the reset: the first pass is i = 8, the second i = 9.
        assert_eq!(i["result"], "9", "{engine}: second pass after the reset");

        client.request(
            "setBreakpoints",
            json!({"source": {"path": program}, "breakpoints": []}),
        );
        client.request("continue", json!({"threadId": 1}));
        client.wait_event("terminated");
        for pass in 0..7 {
            assert!(
                client
                    .output
                    .contains(&format!("i was {pass}, total {}", (0..=pass).sum::<i32>())),
                "{engine}: logpoint pass {pass}: {}",
                client.output
            );
        }
        assert!(
            client.output.contains("total 45"),
            "{engine}: {}",
            client.output
        );
    }
}

#[test]
fn dap_captured_values_drive_conditions_watches_and_logpoints() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("capture.sl");
    std::fs::write(
        &file,
        r#"def make(base, password)
  return fn(x) {
    total = base + x
    print(password == "")
    return total
  }
end
add = make(40, "private")
print(add(1))
print(add(2))
"#,
    )
    .unwrap();
    let mut client = Client::start();
    let caps = client.request("initialize", json!({}));
    assert_eq!(caps["supportsDelayedStackTraceLoading"], true);
    client.request("launch", json!({"program":file}));
    let set = client.request(
        "setBreakpoints",
        json!({"source":{"path":file},"breakpoints":[
            {"line":3,"condition":"base + x == 42"},
            {"line":4,"logMessage":"base was {base}"},
            {"line":5,"hitCondition":"% 0"},
            {"line":8,"condition":"x +"},
            {"line":0}
        ]}),
    );
    assert_eq!(set["breakpoints"].as_array().unwrap().len(), 5);
    for i in 0..5 {
        assert_eq!(set["breakpoints"][i]["verified"], i < 2, "{set}");
    }
    client.request("configurationDone", json!({}));
    client.wait_event("stopped");
    assert!(client.output.contains("base was 40"), "{}", client.output);
    let stack = client.request("stackTrace", json!({"startFrame":1,"levels":1}));
    assert_eq!(stack["totalFrames"], 2);
    assert_eq!(stack["stackFrames"].as_array().unwrap().len(), 1);
    assert_eq!(stack["stackFrames"][0]["id"], 0);
    assert_eq!(stack["stackFrames"][0]["line"], 10);
    let scopes = client.request("scopes", json!({"frameId":1}));
    let captured = &scopes["scopes"][1];
    assert_eq!(captured["name"], "Captured");
    assert_eq!(captured["namedVariables"], 2);
    let values = client.variables(&captured["variablesReference"]);
    assert_eq!(values[0], ("base".into(), "40".into()));
    assert!(values[1].1.contains("REDACTED"));
    let watch = client.request("evaluate", json!({"expression":"base + x","frameId":1}));
    assert_eq!(watch["result"], "42");
    let array = client.request("evaluate", json!({"expression":"[base, x, {\"a\": 1}, 4]"}));
    assert_eq!(array["indexedVariables"], 4);
    let page=client.request("variables",json!({"variablesReference":array["variablesReference"],"start":1,"count":2,"filter":"indexed"}));
    assert_eq!(page["variables"].as_array().unwrap().len(), 2);
    assert_eq!(page["variables"][0]["name"], "[1]");
    assert_eq!(page["variables"][0]["value"], "2");
    assert_eq!(page["variables"][1]["namedVariables"], 1);
    let empty = client.request(
        "variables",
        json!({"variablesReference":array["variablesReference"],"filter":"named"}),
    );
    assert_eq!(empty["variables"], json!([]));
    client.request("next", json!({"threadId":1}));
    client.wait_event("stopped");
    client.request("scopes", json!({"frameId":1}));
    assert!(client.variables(&captured["variablesReference"]).is_empty());
    client.request("continue", json!({"threadId":1}));
    client.wait_event("terminated");
}
