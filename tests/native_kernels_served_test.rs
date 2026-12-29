//! Native kernels in a served application: a typed function or `static def` of
//! any of its files runs as machine code, compiled once for all the workers, and
//! a request whose kernel does not end stops with its budget.

#![cfg(feature = "native")]

use std::error::Error;
use std::path::Path;
use std::time::{Duration, Instant};

type TestResult = Result<(), Box<dyn Error>>;

const ROUTES: &str = r#"get("/up", "probe#up")
get("/turns", "probe#turns")
get("/static", "probe#from_static")
get("/spin", "probe#spin")
"#;

/// Fifty million turns: a fraction of a second for a kernel, many seconds for
/// the bytecode, which the two-second budget stops.
const CONTROLLER: &str = r##"class ProbeController < Controller
  # GET /up
  def up(req)
    {"status": 200, "body": "up"}
  end

  # GET /turns
  def turns(req)
    {"status": 200, "body": "#{turns_of(50_000_000)}"}
  end

  # GET /static
  def from_static(req)
    {"status": 200, "body": "#{Turns.of([1, 2, 3], 50_000_000)}"}
  end

  # GET /spin
  def spin(req)
    {"status": 200, "body": "#{Turns.forever(1)}"}
  end
end
"##;

const SERVICE: &str = r##"def turns_of(n: Int) -> Int
  t = 0
  for i in 0...n
    t = (t + i) % 1000003
  end
  t
end

class Turns
  static def of(cells: Int[], n: Int) -> Int
    for i in 0...n
      cells[i % 3] = (cells[i % 3] + i) % 1000003
    end
    Turns.sum(cells)
  end

  static def sum(cells: Int[]) -> Int
    t = 0
    cells.each { |c| t += c }
    t
  end

  static def forever(n: Int) -> Int
    while n > 0
      n = n % 5 + 1
    end
    n
  end
end
"##;

struct Server(std::process::Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill(); // ignored: already stopped
        let _ = self.0.wait(); // ignored: reaped either way
    }
}

fn write(root: &Path, path: &str, body: &str) -> TestResult {
    let file = root.join(path);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(std::fs::write(file, body)?)
}

fn serve(root: &Path, log: &Path, extra: &[&str]) -> Result<Server, Box<dyn Error>> {
    // The servers of this binary run one after the other, in one test.
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
        .arg("serve")
        .arg(root)
        .args(["--port", &port.to_string(), "--workers", "2"])
        .args(extra)
        .current_dir(root)
        .env("SOLI_HANDLER_TIMEOUT_SECS", "2")
        .env("SOLI_NATIVE_LOG", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(log)?)
        .spawn()?;
    let server = Server(child, port);
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if get(&server, "/up").is_ok() {
            return Ok(server);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("soli serve did not answer on {port}").into())
}

/// The status and the body of `GET path`.
fn get(server: &Server, path: &str) -> Result<(u16, String), Box<dyn Error>> {
    let url = format!("http://127.0.0.1:{}{path}", server.1);
    match ureq::get(&url).timeout(Duration::from_secs(60)).call() {
        Ok(response) => Ok((response.status(), response.into_string()?)),
        Err(ureq::Error::Status(status, response)) => Ok((status, response.into_string()?)),
        Err(error) => Err(error.into()),
    }
}

#[test]
fn a_served_application_runs_its_kernels() -> TestResult {
    let dir = tempfile::tempdir()?;
    write(dir.path(), "config/routes.sl", ROUTES)?;
    write(
        dir.path(),
        "app/controllers/probe_controller.sl",
        CONTROLLER,
    )?;
    write(dir.path(), "app/services/turns.sl", SERVICE)?;
    let log = dir.path().join("server.log");

    for extra in [&[][..], &["--dev"][..]] {
        let server = serve(dir.path(), &log, extra)?;
        // Several times: the requests go to both workers, and the later ones
        // find the arrays and the kernels as the first left them.
        for _ in 0..4 {
            assert_eq!(get(&server, "/turns")?, (200, "11325".to_string()));
            assert_eq!(get(&server, "/static")?, (200, "1011334".to_string()));
        }

        let started = Instant::now();
        let (status, _) = get(&server, "/spin")?;
        assert_eq!(status, 500);
        let took = started.elapsed();
        assert!(took < Duration::from_secs(20), "stopped after {took:?}");
        // Neither worker is still at it.
        for _ in 0..4 {
            assert_eq!(get(&server, "/up")?.0, 200);
        }

        let log = std::fs::read_to_string(&log)?;
        for name in [
            "turns_of(Int)",
            "Turns.of(Int[], Int)",
            "Turns.forever(Int)",
        ] {
            let line = format!("native: {name} -> Int compiled");
            assert_eq!(log.matches(&line).count(), 1, "{name}, in:\n{log}");
        }
        assert!(
            log.contains("native: Turns.forever declined (the request's time is up)"),
            "{log}"
        );
    }
    Ok(())
}
