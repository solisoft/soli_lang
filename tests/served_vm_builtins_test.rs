//! What an action met on the VM alone, in a served application: builtins that
//! call a block, `super.name`, constants, a global younger than the action.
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
get("/fixed", "probe#fixed")
get("/late", "probe#late")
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

  # GET /fixed
  def fixed(req)
    outcome = "reassigned"
    try
      PROBE_LIMIT = 9
    catch e
      outcome = "#{e}"
    end
    {"status": 200, "body": "#{PROBE_LIMIT} #{outcome.split(" at ").first}"}
  end

  # GET /late
  def late(req)
    probe_current = "entry"
    Pages.render
    {"status": 200, "body": probe_current}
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

/// Two functions that each assign `probe_current`, then a global of that name.
const MODELS: &str = r##"const PROBE_LIMIT = 5

class Pages
  static def render
    ["a"].map do |x|
      probe_current = "set by Pages"
      x
    end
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
fn actions_run_on_the_vm_as_on_the_tree_walker() -> TestResult {
    let dir = tempfile::tempdir()?;
    write(dir.path(), "config/routes.sl", ROUTES)?;
    write(
        dir.path(),
        "app/controllers/probe_controller.sl",
        CONTROLLER,
    )?;
    write(dir.path(), "app/models/pages.sl", MODELS)?;
    // Loaded after the controllers: a global younger than their methods.
    write(
        dir.path(),
        "config/routes.sl",
        &format!("{ROUTES}\nprobe_current = \"a global\"\n"),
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
        assert_eq!(
            get(&server, "/fixed", "text/html")?,
            "5 Type error: cannot reassign constant 'PROBE_LIMIT'"
        );
        assert_eq!(get(&server, "/late", "text/html")?, "entry");
    }

    let metrics = get(&server, "/_metrics", "text/plain")?;
    assert!(
        metrics.contains("soli_vm_handler_demotions_total 0\n"),
        "a handler left the VM:\n{metrics}"
    );
    Ok(())
}
