//! Builtins that call a block, in a served application, on the VM.
//!
//! `respond_to` and `Factory` were known to the tree-walker alone: every
//! action that used one failed on the VM, was re-run on the interpreter and
//! stayed there. The server runs with `SOLI_FAIL_ON_VM_DEMOTION=1`, so a
//! handler that leaves the VM stops it.

use std::error::Error;
use std::path::Path;

type TestResult = Result<(), Box<dyn Error>>;

const ROUTES: &str = r#"get("/up", "probe#up")
get("/formats", "probe#formats")
get("/block", "probe#block")
get("/listed", "probe#listed")
get("/label", "probe#label")
"#;

const CONTROLLER: &str = r##"class BaseController < Controller
  def label_of
    "base"
  end
end

class ProbeController < BaseController
  # GET /up
  def up(req)
    {"status": 200, "body": "up"}
  end

  # GET /formats
  def formats(req)
    respond_to(req, fn(format) {
      format.html(fn() { {"status": 200, "body": "page"} })
      format.json(fn() { render_json({"as": "json"}) })
    })
  end

  # GET /block
  def block(req)
    respond_to(req) do |format|
      format.html(fn() { {"status": 200, "body": "page"} })
      format.json(fn() { render_json({"as": "json"}) })
    end
  end

  # GET /listed
  def listed(req)
    rows = [{"x": 1}, {"x": 2}]
    render_json([row["x"] for row in rows])
  end

  # GET /label
  def label(req)
    {"status": 200, "body": label_of}
  end

  def label_of
    "probe+" + super.label_of
  end
end
"##;

struct Server(std::process::Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write(root: &Path, path: &str, body: &str) -> TestResult {
    let file = root.join(path);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(std::fs::write(file, body)?)
}

fn serve(root: &Path) -> Result<Server, Box<dyn Error>> {
    // The only server of this test binary.
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
        .arg("serve")
        .arg(root)
        .args(["--port", &port.to_string(), "--workers", "1"])
        .current_dir(root)
        .env("SOLI_FAIL_ON_VM_DEMOTION", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let server = Server(child, port);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if ureq::get(&format!("http://127.0.0.1:{port}/up"))
            .call()
            .is_ok()
        {
            return Ok(server);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(format!("soli serve did not answer on {port}").into())
}

fn get(server: &Server, path: &str, accept: &str) -> Result<String, Box<dyn Error>> {
    let response = ureq::get(&format!("http://127.0.0.1:{}{path}", server.1))
        .set("Accept", accept)
        .call()
        .map_err(|e| format!("GET {path}: {e} — did the server stop on an engine divergence?"))?;
    Ok(response.into_string()?)
}

#[test]
fn builtins_that_call_a_block_run_on_the_vm() -> TestResult {
    let dir = tempfile::tempdir()?;
    write(dir.path(), "config/routes.sl", ROUTES)?;
    write(
        dir.path(),
        "app/controllers/probe_controller.sl",
        CONTROLLER,
    )?;
    let server = serve(dir.path())?;

    // Twice: the second round runs what the first compiled.
    for _ in 0..2 {
        for path in ["/formats", "/block"] {
            assert_eq!(get(&server, path, "text/html")?, "page", "{path}");
            assert_eq!(
                get(&server, path, "application/json")?,
                r#"{"as":"json"}"#,
                "{path}"
            );
        }
        assert_eq!(get(&server, "/listed", "application/json")?, "[1,2]");
        assert_eq!(get(&server, "/label", "text/html")?, "probe+base");
    }

    let metrics = get(&server, "/_metrics", "text/plain")?;
    assert!(
        metrics.contains("soli_vm_handler_demotions_total 0\n"),
        "a handler left the VM:\n{metrics}"
    );
    Ok(())
}
