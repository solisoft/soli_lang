//! A controller's guard runs, or the page is closed: never an action without
//! its `before_action` (Bonfire #993).

use std::path::Path;
use std::time::{Duration, Instant};

type Outcome = Result<(), Box<dyn std::error::Error>>;

fn write(root: &Path, path: &str, body: &str) -> Outcome {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().ok_or("no parent")?)?;
    std::fs::write(file, body)?;
    Ok(())
}

fn page(static_block: &str, text: &str) -> String {
    format!(
        "class PagesController < Controller\n{static_block}\n  # GET /page\n  def page\n    \
         render_text(\"{text}\")\n  end\nend\n"
    )
}

/// The apostrophe hid the whole hook from the scan that read it as text.
const GUARD: &str = "  static {\n    this.before_action(:page) = fn(req) {\n      \
                     # a visitor isn't an admin\n      throw Missing.new(\"nothing here\")\n    }\n  }\n";

fn app(root: &Path) -> Outcome {
    write(
        root,
        "config/routes.sl",
        "get(\"/up\", \"up#up\")\nget(\"/page\", \"pages#page\")\n",
    )?;
    write(
        root,
        "app/services/missing.sl",
        "class Missing < DomainError\n  static http_status = 404\nend\n",
    )?;
    write(
        root,
        "app/controllers/up_controller.sl",
        "class UpController < Controller\n  # GET /up\n  def up\n    render_text(\"ok\")\n  end\nend\n",
    )?;
    write(
        root,
        "app/controllers/pages_controller.sl",
        &page("", "open"),
    )
}

struct Server(std::process::Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn command(root: &Path, port: u16, dev: bool) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_soli"));
    command
        .arg("serve")
        .arg(root)
        .args(["--port", &port.to_string(), "--workers", "1"])
        .current_dir(root)
        .env("SOLI_DB_ADAPTER", "sqlite")
        .env(
            "DATABASE_URL",
            format!("sqlite://{}/app.sqlite3", root.display()),
        );
    if dev {
        command.arg("--dev");
    }
    command
}

fn serve(root: &Path, dev: bool) -> Result<Server, Box<dyn std::error::Error>> {
    let port = port_not_given_before()?;
    let child = command(root, port, dev)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let server = Server(child, port);
    until(|| Ok(get(&server, "/up")?.0 == 200))?;
    Ok(server)
}

/// A port is never given twice: the next test could get it before the first
/// server binds it.
fn port_not_given_before() -> Result<u16, Box<dyn std::error::Error>> {
    use std::sync::Mutex;
    static GIVEN: Mutex<Vec<u16>> = Mutex::new(Vec::new());
    loop {
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let mut given = GIVEN.lock().map_err(|e| e.to_string())?;
        if !given.contains(&port) {
            given.push(port);
            return Ok(port);
        }
    }
}

fn until(mut done: impl FnMut() -> Result<bool, Box<dyn std::error::Error>>) -> Outcome {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if done().unwrap_or(false) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("it did not happen in 30 s".into())
}

fn get(server: &Server, path: &str) -> Result<(u16, String), Box<dyn std::error::Error>> {
    let url = format!("http://127.0.0.1:{}{path}", server.1);
    let answer = match ureq::get(&url).timeout(Duration::from_secs(10)).call() {
        Ok(answer) | Err(ureq::Error::Status(_, answer)) => answer,
        Err(e) => return Err(e.into()),
    };
    Ok((answer.status(), answer.into_string()?))
}

/// The one worker has answered before the guard is added: it remembered that
/// the controller had none, and went on without it.
#[test]
fn a_guard_added_by_a_reload_runs_on_a_worker_that_has_answered() -> Outcome {
    let dir = tempfile::tempdir()?;
    app(dir.path())?;
    let server = serve(dir.path(), true)?;
    assert_eq!(get(&server, "/page")?, (200, "open".to_string()));

    write(
        dir.path(),
        "app/controllers/pages_controller.sl",
        &page(GUARD, "reloaded"),
    )?;
    until(|| Ok(get(&server, "/page")?.1 != "open"))?;
    let (status, body) = get(&server, "/page")?;
    assert_eq!(status, 404, "{body}");

    // One that cannot be read closes the page, and says so.
    let unread = "  static {\n    this.before_action = guard\n  }\n";
    write(
        dir.path(),
        "app/controllers/pages_controller.sl",
        &page(unread, "open again"),
    )?;
    until(|| Ok(get(&server, "/page")?.0 != 404))?;
    let (status, body) = get(&server, "/page")?;
    assert_eq!(status, 500, "{body}");
    assert!(body.contains("is not a function"), "{body}");
    Ok(())
}

/// The error a guard raises is the response it stands for, on both engines.
#[test]
fn a_domain_error_in_a_guard_is_its_error_page() -> Outcome {
    for dev in [true, false] {
        let dir = tempfile::tempdir()?;
        app(dir.path())?;
        write(
            dir.path(),
            "app/controllers/pages_controller.sl",
            &page(GUARD, "open"),
        )?;
        let server = serve(dir.path(), dev)?;
        let (status, body) = get(&server, "/page")?;
        assert_eq!(status, 404, "dev {dev}: {body}");
        assert!(body.contains("<html"), "dev {dev}: {body}");
    }
    Ok(())
}

#[test]
fn a_guard_that_cannot_be_read_stops_the_boot() -> Outcome {
    let dir = tempfile::tempdir()?;
    app(dir.path())?;
    let unread = "  static {\n    this.before_action = guard\n  }\n";
    write(
        dir.path(),
        "app/controllers/pages_controller.sl",
        &page(unread, "open"),
    )?;
    let mut child = command(dir.path(), port_not_given_before()?, false)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let stopped = until(|| Ok(child.try_wait()?.is_some()));
    if stopped.is_err() {
        let _ = child.kill();
    }
    let output = child.wait_with_output()?;
    stopped?;
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{said}");
    assert!(
        said.contains("pages_controller.sl: line 3: the handler of"),
        "{said}"
    );
    Ok(())
}
