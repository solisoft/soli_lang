//! `soli zeus suggest` from a terminal, with a profile and as JSON, and under
//! `soli serve --dev`, which adds the time of the requests: `/__soli/zeus` and
//! the `zeus_suggest` tool of `soli agent`.

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

type Outcome = Result<(), Box<dyn std::error::Error>>;

const SUMS: &str = r#"class Sums
  static def weigh(text: String)
    total = 0
    for i in 0...text.length
      for k in 0...40
        total += text[i].ord * k % 11
      end
    end
    total
  end

  static def total(numbers: Array<Int>)
    sum = 0
    for number in numbers
      sum += number
    end
    sum
  end

  static def double(numbers: Int[]) -> Int
    sum = 0
    for number in numbers
      sum += number * 2
    end
    sum
  end

  static def shout(texts: Array<String>)
    texts.map { |text| text + DateTime.utc.to_iso }
  end
end
"#;

const CONTROLLER: &str = r#"class WorkController < Controller
  # GET /work
  def index
    render_text(Sums.weigh("soli " * 40).to_s + Sums.shout(["a"]).first)
  end
end
"#;

fn app(root: &Path) -> Outcome {
    for (path, body) in [
        ("config/routes.sl", "get(\"/work\", \"work#index\")\n"),
        ("app/controllers/work_controller.sl", CONTROLLER),
        ("app/services/sums.sl", SUMS),
    ] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().ok_or("no parent")?)?;
        std::fs::write(file, body)?;
    }
    Ok(())
}

fn soli(root: &Path, args: &[&str]) -> Result<Output, std::io::Error> {
    Command::new(env!("CARGO_BIN_EXE_soli"))
        .args(args)
        .current_dir(root)
        .output()
}

#[test]
fn the_terminal_says_what_to_write_in_zeus() -> Outcome {
    let dir = tempfile::tempdir()?;
    app(dir.path())?;
    let output = soli(dir.path(), &["zeus", "suggest"])?;
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{said}");
    assert!(said.contains("Worth writing in Zeus"), "{said}");
    assert!(said.contains("app/services/sums.sl:2"), "{said}");
    assert!(said.contains("def weigh(text: String) -> Int"), "{said}");
    assert!(said.contains("5 functions read"), "{said}");
    assert!(!said.contains("Sums.shout"), "nothing measured it: {said}");

    // The type that is missing is marked, not the one that is there.
    assert!(said.contains("Soli compiles them without Zeus"), "{said}");
    let marked = "static def total(numbers: Int[]) \x1b[0;1;33m-> Int";
    assert!(said.contains(marked), "{said}");

    let output = soli(dir.path(), &["zeus", "suggest", "--all"])?;
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(
        said.contains("Compiled by Soli, thanks to their types"),
        "{said}"
    );
    assert!(
        said.contains("static def double(numbers: Int[]) -> Int"),
        "{said}"
    );
    assert!(said.contains("calls `DateTime.utc`"), "{said}");
    assert!(!said.contains("has no loop"), "{said}");
    Ok(())
}

#[test]
fn a_profile_says_where_the_time_goes() -> Outcome {
    let dir = tempfile::tempdir()?;
    app(dir.path())?;
    std::fs::write(
        dir.path().join("run.folded"),
        "index (app/controllers/work_controller.sl:3);Sums.weigh (app/services/sums.sl:2) 70\n\
         index (app/controllers/work_controller.sl:3);Sums.shout (app/services/sums.sl:28) 30\n",
    )?;
    let args = ["zeus", "suggest", "--json", "--profile", "run.folded"];
    let output = soli(dir.path(), &args)?;
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["advice"][0]["name"], "Sums.weigh");
    assert_eq!(report["advice"][0]["strength"], "strong");
    assert_eq!(report["advice"][0]["time"]["share"], 0.7);
    assert_eq!(report["stays"][0]["name"], "Sums.shout");
    assert_eq!(report["stays"][0]["why"], "calls `DateTime.utc`");
    Ok(())
}

#[test]
fn a_wrong_call_is_refused() -> Outcome {
    let dir = tempfile::tempdir()?;
    app(dir.path())?;
    for (args, code, said) in [
        (vec!["zeus", "suggest", "--al"], 64, "unknown option --al"),
        (vec!["zeus", "suggest", "app", "lib"], 64, "takes one path"),
        (vec!["zeus", "suggest", "--profile"], 64, "takes a file"),
        (
            vec!["zeus", "suggest", "gone"],
            66,
            "no such file or folder",
        ),
        (
            vec!["zeus", "suggest", "--profile=app/services/sums.sl"],
            66,
            "cannot read the profile",
        ),
    ] {
        let output = soli(dir.path(), &args)?;
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{args:?}: {error}");
        assert!(error.contains(said), "{args:?}: {error}");
    }
    let help = soli(dir.path(), &["zeus", "suggest", "--help"])?;
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).starts_with("Usage: soli zeus suggest"));
    Ok(())
}

struct Server(std::process::Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        // ignored: the server may already be gone
        let _ = self.0.kill();
        // ignored: as above
        let _ = self.0.wait();
    }
}

fn get(server: &Server, path: &str) -> Result<(u16, String), Box<dyn std::error::Error>> {
    let url = format!("http://127.0.0.1:{}{path}", server.1);
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .build();
    let answer = match agent.get(&url).set("X-Soli-Console", "1").call() {
        Ok(answer) | Err(ureq::Error::Status(_, answer)) => answer,
        Err(e) => return Err(e.into()),
    };
    Ok((answer.status(), answer.into_string()?))
}

/// What the tool answers to a coding agent started in the application.
fn ask(root: &Path, arguments: serde_json::Value) -> Result<serde_json::Value, String> {
    use std::io::Write;
    let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "zeus_suggest", "arguments": arguments}});
    let mut agent = Command::new(env!("CARGO_BIN_EXE_soli"))
        .arg("agent")
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut input = agent.stdin.take().ok_or("no input")?;
    writeln!(input, "{call}").map_err(|e| e.to_string())?;
    // It stops at the end of its input.
    drop(input);
    let output = agent.wait_with_output().map_err(|e| e.to_string())?;
    let reply: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
    let text = reply["result"]["content"][0]["text"].as_str();
    serde_json::from_str(text.ok_or(reply.to_string())?).map_err(|e| e.to_string())
}

#[test]
fn the_console_adds_the_time_of_the_requests() -> Outcome {
    let dir = tempfile::tempdir()?;
    app(dir.path())?;
    // The only server of this file: its port cannot be given to another.
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let server = Server(
        Command::new(env!("CARGO_BIN_EXE_soli"))
            .arg("serve")
            .arg(dir.path())
            .args(["--port", &port.to_string(), "--workers", "1", "--dev"])
            .current_dir(dir.path())
            .env("SOLIDB_HOST", "http://127.0.0.1:1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
        port,
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    while get(&server, "/work").map(|(status, _)| status).ok() != Some(200) {
        assert!(Instant::now() < deadline, "no answer in 60 s");
        std::thread::sleep(Duration::from_millis(150));
    }

    let (status, page) = get(&server, "/__soli/zeus")?;
    assert_eq!(status, 200);
    assert!(page.contains("Functions worth compiling"), "{page}");

    let (_, data) = get(&server, "/__soli/zeus?data")?;
    let data: serde_json::Value = serde_json::from_str(&data)?;
    assert!(data["requests"].as_u64() >= Some(1), "{data}");
    let first = &data["report"]["advice"][0];
    assert_eq!(first["name"], "Sums.weigh", "{data}");
    assert!(first["time"]["ms"].as_f64() > Some(0.0), "{data}");
    assert!(first["time"]["calls"].as_u64() >= Some(1), "{data}");
    let stays = data["report"]["stays"].as_array().ok_or("no list")?;
    assert!(
        stays.iter().any(|stay| stay["name"] == "Sums.shout"),
        "{data}"
    );

    // The same for a coding agent, with how to apply it.
    let found = ask(dir.path(), serde_json::json!({"limit": 1}))?;
    let first = &found["report"]["advice"][0];
    assert_eq!(first["name"], "Sums.weigh", "{found}");
    assert!(first["time"]["ms"].as_f64() > Some(0.0), "{found}");
    assert_eq!(found["more"], 1, "{found}");
    assert!(found["next"].to_string().contains("@zeus{"), "{found}");

    let of = |file: &str| ask(dir.path(), serde_json::json!({ "file": file }));
    let found = of("app/services/sums.sl")?;
    assert_eq!(found["report"]["advice"][1]["to_write"][0], "-> Int");
    assert_eq!(found["report"]["kernels"][0]["name"], "Sums.double");
    let found = of("app/controllers")?;
    assert_eq!(found["report"]["advice"], serde_json::json!([]), "{found}");
    Ok(())
}
