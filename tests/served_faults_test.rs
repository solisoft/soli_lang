//! A served app whose services fail: the visitor gets a 5xx, the error is in
//! the log, and the worker serves the next request. A 200 with an empty list,
//! or a visitor served as signed out, hides the failure from everybody.
mod faults;

use std::error::Error;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use faults::{Fault, FaultServer};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const ROUTES: &str = r#"
get("/plain", "pages#plain")
get("/items", "pages#items")
get("/page", "pages#page")
get("/create", "pages#create")
get("/session_read", "pages#session_read")
get("/session_write", "pages#session_write")
get("/signed_out", "pages#signed_out")
get("/flashed", "pages#flashed")
get("/form", "pages#form")
get("/cache", "pages#cache")
get("/fragment", "pages#fragment")
get("/written", "pages#written")
"#;

const CONTROLLER: &str = r#"class PagesController < Controller
  # GET /plain
  def plain
    render_text("plain")
  end

  # GET /items
  def items
    render_json(Item.all)
  end

  # GET /page
  def page
    @items = Item.where({ "name": "a" })
    render("pages/page")
  end

  # GET /create
  def create
    Item.create({ "name": "a" })
    render_text("created")
  end

  # GET /session_read
  def session_read
    render_text("user " + str(session_get("user_id")))
  end

  # GET /session_write
  def session_write
    session_set("user_id", 1)
    render_text("signed in")
  end

  # GET /signed_out
  def signed_out
    session_destroy()
    render_text("signed out")
  end

  # GET /flashed
  def flashed
    flash("notice", "saved")
    render_text("flashed")
  end

  # GET /form
  def form
    render_text(csrf_token())
  end

  # GET /cache
  def cache
    render_text(str(Cache.fetch("k", 60, fn() { 1 })))
  end

  # GET /fragment
  def fragment
    Cache.set("k", 1)
    render_text("set")
  end

  # GET /written
  def written
    File.write("/dev/full", "x")
    render_text("written")
  end
end
"#;

const PAGE: &str =
    "<ul>\n<% for item in @items %>\n  <li><%= item.name %></li>\n<% end %>\n</ul>\n";

fn write(root: &Path, path: &str, body: &str) -> TestResult {
    let file = root.join(path);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    Ok(std::fs::write(file, body)?)
}

fn app() -> TestResult<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    write(dir.path(), "config/routes.sl", ROUTES)?;
    write(
        dir.path(),
        "app/models/item.sl",
        "class Item < Model\nend\n",
    )?;
    write(
        dir.path(),
        "app/controllers/pages_controller.sl",
        CONTROLLER,
    )?;
    write(dir.path(), "app/views/pages/page.html.slv", PAGE)?;
    Ok(dir)
}

struct Server {
    child: Child,
    port: u16,
    log: Arc<Mutex<String>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        // ignored: it may have stopped by itself
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A free port no other test of this binary was given.
fn port_not_given_before() -> TestResult<u16> {
    static TAKEN: Mutex<Vec<u16>> = Mutex::new(Vec::new());
    loop {
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let mut taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
        if !taken.contains(&port) {
            taken.push(port);
            return Ok(port);
        }
    }
}

fn collect(mut pipe: impl Read + Send + 'static, log: Arc<Mutex<String>>) {
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n) = pipe.read(&mut chunk) {
            if n == 0 {
                break;
            }
            log.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_str(&String::from_utf8_lossy(&chunk[..n]));
        }
    });
}

fn serve(root: &Path, env: &[(&str, String)]) -> TestResult<Server> {
    let port = port_not_given_before()?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_soli"));
    command
        .arg("serve")
        .arg(root)
        .args(["--port", &port.to_string(), "--workers", "1"])
        .current_dir(root);
    for name in [
        "SOLIDB_API_KEY",
        "SOLI_DB_ADAPTER",
        "DATABASE_URL",
        "SOLIKV_TOKEN",
        "SOLI_SESSION_DRIVER",
    ] {
        command.env_remove(name);
    }
    command
        .env("SOLIDB_HOST", "http://127.0.0.1:1")
        .env("SOLIDB_DATABASE", "faults")
        .env("SOLIDB_USERNAME", "nobody")
        .env("SOLIDB_PASSWORD", "nothing")
        .env("SOLIKV_RESP_HOST", "127.0.0.1")
        .env("SOLIKV_RESP_PORT", "1")
        .env("SOLI_JOB_WORKERS", "0");
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let log = Arc::new(Mutex::new(String::new()));
    if let Some(out) = child.stdout.take() {
        collect(out, log.clone());
    }
    if let Some(err) = child.stderr.take() {
        collect(err, log.clone());
    }
    let server = Server { child, port, log };
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if let Ok((200, _)) = server.get("/plain", None) {
            return Ok(server);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("soli serve did not answer: {}", server.log()).into())
}

impl Server {
    fn log(&self) -> String {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn get(&self, path: &str, session: Option<&str>) -> TestResult<(u16, String)> {
        let mut request = ureq::get(&format!("http://127.0.0.1:{}{path}", self.port))
            .timeout(Duration::from_secs(60));
        if let Some(id) = session {
            request = request.set("Cookie", &format!("session_id={id}"));
        }
        let response = match request.call() {
            Ok(r) | Err(ureq::Error::Status(_, r)) => r,
            Err(e) => return Err(format!("GET {path}: {e}").into()),
        };
        Ok((response.status(), response.into_string()?))
    }

    /// What is wrong with `path` while a service fails: anything but a 5xx,
    /// nothing in the log, or a worker that does not serve the next request.
    fn failures(&self, path: &str, session: Option<&str>) -> TestResult<Vec<String>> {
        let mut wrong = Vec::new();
        let before = self.log().len();
        let (status, body) = self.get(path, session)?;
        if status < 500 {
            let body: String = body.chars().take(80).collect();
            wrong.push(format!("{path} answered {status} {body:?}"));
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.log().len() == before && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if self.log().len() == before {
            wrong.push(format!("{path} failed without a word in the log"));
        }
        let (status, _) = self.get("/plain", None)?;
        if status != 200 {
            wrong.push(format!("after {path}, /plain answered {status}"));
        }
        Ok(wrong)
    }
}

const SESSION: &str = "0f0d7a52-5b0e-4d0c-8a53-2f3f6f6a1c11";

const DATABASE_PATHS: &[&str] = &["/items", "/page", "/create"];
const SESSION_PATHS: &[&str] = &[
    "/session_read",
    "/session_write",
    "/signed_out",
    "/flashed",
    "/form",
];
const KV_PATHS: &[&str] = &["/cache", "/fragment"];

/// Each path fails out loud with each fault, for a visitor with a session.
fn every_path_fails(
    faults: &[Fault],
    paths: &[&str],
    env: impl Fn(u16) -> Vec<(&'static str, String)>,
) -> TestResult {
    let mut wrong = Vec::new();
    for fault in faults {
        let service = FaultServer::start(*fault)?;
        let root = app()?;
        let server = serve(root.path(), &env(service.port))?;
        let before = service.connections();
        for path in paths {
            for failure in server.failures(path, Some(SESSION))? {
                wrong.push(format!("{fault:?}: {failure}"));
            }
        }
        if service.connections() < before + paths.len() {
            wrong.push(format!("{fault:?}: the service was hardly asked"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

const HTTP_FAULTS: &[Fault] = &[
    Fault::Reset,
    Fault::Close,
    Fault::Garbage,
    Fault::Status500,
    Fault::Html503,
    Fault::Cut,
    Fault::HalfJson,
    Fault::Html200,
    Fault::Empty,
];

#[test]
fn a_page_on_a_failing_solidb_is_a_5xx() -> TestResult {
    every_path_fails(HTTP_FAULTS, DATABASE_PATHS, |port| {
        vec![("SOLIDB_HOST", format!("http://127.0.0.1:{port}"))]
    })
}

#[test]
fn a_session_in_a_failing_solidb_is_a_5xx() -> TestResult {
    every_path_fails(HTTP_FAULTS, SESSION_PATHS, |port| {
        vec![
            ("SOLI_SOLIDB_HOST", format!("http://127.0.0.1:{port}")),
            ("SOLI_SESSION_DRIVER", "solidb".to_string()),
        ]
    })
}

#[test]
fn a_session_in_a_failing_solikv_is_a_5xx() -> TestResult {
    every_path_fails(
        &[Fault::Reset, Fault::Close, Fault::Garbage, Fault::Status500],
        SESSION_PATHS,
        |port| {
            vec![
                ("SOLI_SOLIKV_HOST", "127.0.0.1".to_string()),
                ("SOLI_SOLIKV_PORT", port.to_string()),
                ("SOLI_SESSION_DRIVER", "solikv".to_string()),
            ]
        },
    )
}

#[test]
fn a_page_on_a_failing_solikv_is_a_5xx() -> TestResult {
    every_path_fails(
        &[Fault::Reset, Fault::Close, Fault::Garbage, Fault::Status500],
        KV_PATHS,
        |port| vec![("SOLIKV_RESP_PORT", port.to_string())],
    )
}

/// A database that takes the connection and says nothing holds the worker for
/// the query's time, not for good.
#[test]
fn a_database_that_hangs_gives_the_worker_back() -> TestResult {
    let service = FaultServer::start(Fault::Hang)?;
    let root = app()?;
    let server = serve(
        root.path(),
        &[("SOLIDB_HOST", format!("http://127.0.0.1:{}", service.port))],
    )?;
    let started = Instant::now();
    let wrong = server.failures("/items", None)?;
    assert!(wrong.is_empty(), "{wrong:?}");
    assert!(
        started.elapsed() < Duration::from_secs(40),
        "{:?}",
        started.elapsed()
    );
    Ok(())
}

/// The session directory is gone, and a file has its name: the disk is full,
/// the volume is not mounted.
#[test]
fn a_session_that_cannot_be_written_to_disk_is_a_5xx() -> TestResult {
    let root = app()?;
    let sessions = root.path().join("sessions");
    let server = serve(
        root.path(),
        &[
            ("SOLI_SESSION_DRIVER", "disk".to_string()),
            ("SOLI_SESSION_PATH", sessions.display().to_string()),
        ],
    )?;
    let (status, body) = server.get("/session_write", None)?;
    assert_eq!((status, body.as_str()), (200, "signed in"));
    std::fs::remove_dir_all(&sessions)?;
    std::fs::write(&sessions, "not a directory")?;
    let mut wrong = Vec::new();
    for path in SESSION_PATHS {
        wrong.extend(server.failures(path, Some(SESSION))?);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

fn sqlite(root: &Path) -> Vec<(&'static str, String)> {
    vec![
        ("SOLI_DB_ADAPTER", "sqlite".to_string()),
        (
            "DATABASE_URL",
            format!("sqlite://{}/app.sqlite3", root.display()),
        ),
        ("SOLI_JOB_WORKERS", "1".to_string()),
        ("SOLI_JOBS_POLL_MS", "100".to_string()),
        ("SOLI_JOBS_LEASE_SECS", "5".to_string()),
    ]
}

fn jobs_app() -> TestResult<tempfile::TempDir> {
    let dir = app()?;
    write(
        dir.path(),
        "config/routes.sl",
        &format!(
            "{ROUTES}get(\"/enqueue/:name\", \"jobs#enqueue\")\nget(\"/jobs\", \"jobs#index\")\n"
        ),
    )?;
    write(
        dir.path(),
        "app/controllers/jobs_controller.sl",
        r#"class JobsController < Controller
  # GET /enqueue/:name
  def enqueue
    Job.enqueue(params["name"], {}, { "max_retries": int(params["retries"]) })
    render_text("queued")
  end

  # GET /jobs
  def index
    render_json(Job.list())
  end
end
"#,
    )?;
    write(
        dir.path(),
        "app/jobs/failing_job.sl",
        "class FailingJob\n  static def perform(args)\n    File.append(\"runs.log\", \"x\")\n    throw \"the job failed\"\n  end\nend\n",
    )?;
    write(
        dir.path(),
        "app/jobs/slow_job.sl",
        "class SlowJob\n  static def perform(args)\n    File.append(\"slow.log\", \"x\")\n    if File.read(\"slow.log\").length == 1\n      sleep(60)\n    end\n  end\nend\n",
    )?;
    Ok(dir)
}

/// Wait for the only job to be as `wanted` says.
fn job_becomes(
    server: &Server,
    wanted: impl Fn(&serde_json::Value) -> bool,
) -> TestResult<serde_json::Value> {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let (status, body) = server.get("/jobs", None)?;
        if status != 200 {
            return Err(format!("/jobs answered {status}: {body}\n{}", server.log()).into());
        }
        let job: serde_json::Value = serde_json::from_str(&body)?;
        if wanted(&job[0]) {
            return Ok(job[0].clone());
        }
        if Instant::now() > deadline {
            return Err(format!("the job is still {body}\n{}", server.log()).into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A job that fails is tried again, then kept as dead with its error: it does
/// not vanish, and it is not done.
#[test]
fn a_failing_job_is_retried_then_dead_with_its_error() -> TestResult {
    let root = jobs_app()?;
    let server = serve(root.path(), &sqlite(root.path()))?;
    let (status, body) = server.get("/enqueue/FailingJob?retries=1", None)?;
    assert_eq!((status, body.as_str()), (200, "queued"), "{}", server.log());
    let failed = job_becomes(&server, |job| job["state"] == "failed")?;
    assert_eq!(failed["attempts"], 1, "{failed}");
    let dead = job_becomes(&server, |job| job["state"] == "dead")?;
    assert_eq!(dead["attempts"], 2, "{dead}");
    assert!(
        dead["last_error"].to_string().contains("the job failed"),
        "{dead}"
    );
    assert!(server.log().contains("the job failed"), "{}", server.log());
    assert_eq!(std::fs::read_to_string(root.path().join("runs.log"))?, "xx");
    Ok(())
}

/// The process dies under a job: the next one takes it over.
#[test]
fn a_job_whose_process_died_is_run_by_the_next() -> TestResult {
    let root = jobs_app()?;
    let env = sqlite(root.path());
    let server = serve(root.path(), &env)?;
    let (status, body) = server.get("/enqueue/SlowJob?retries=3", None)?;
    assert_eq!((status, body.as_str()), (200, "queued"), "{}", server.log());
    job_becomes(&server, |job| job["state"] == "running")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !root.path().join("slow.log").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(server);
    let server = serve(root.path(), &env)?;
    let done = job_becomes(&server, |job| job["state"] == "done")?;
    assert_eq!(done["attempts"], 2, "{done}");
    assert_eq!(std::fs::read_to_string(root.path().join("slow.log"))?, "xx");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn a_file_the_disk_has_no_room_for_is_a_5xx() -> TestResult {
    let root = app()?;
    let server = serve(root.path(), &[])?;
    let wrong = server.failures("/written", None)?;
    assert!(wrong.is_empty(), "{wrong:?}");
    Ok(())
}
