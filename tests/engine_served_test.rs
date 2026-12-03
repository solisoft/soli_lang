//! A mounted engine is served under its path, with its guards, its models and
//! its views, and leaves the application its own routes (Bonfire #1224).

use std::path::Path;
use std::time::{Duration, Instant};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn write(root: &Path, path: &str, body: &str) -> Outcome {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().ok_or("no parent")?)?;
    std::fs::write(file, body)?;
    Ok(())
}

/// An application with the engine `soli engine create shop` writes, plus a
/// guarded controller that reads an engine model.
fn app(root: &Path) -> Outcome {
    write(
        root,
        "config/routes.sl",
        "get(\"/up\", \"home#up\")\nget(\"/\", \"home#index\")\nnamespace(\"admin\", -> {\n  get(\"/\", \"home#index\")\n})\n",
    )?;
    write(
        root,
        "app/controllers/home_controller.sl",
        "class HomeController < Controller\n  # GET /up\n  def up\n    render_text(\"ok\")\n  end\n\n  \
         # GET /\n  def index\n    render_text(\"the app's home\")\n  end\nend\n",
    )?;
    write(
        root,
        "app/views/layouts/application.html.slv",
        "<body><%= yield %></body>\n",
    )?;
    let created = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
        .args(["engine", "create", "shop"])
        .current_dir(root)
        .output()?;
    assert!(created.status.success(), "{created:?}");
    write(
        root,
        "config/engines.sl",
        "# Engines\nmount \"shop\", at: \"/shop\"\n",
    )?;
    write(
        root,
        "engines/shop/config/routes.sl",
        "get(\"/\", \"shop#index\")\nget(\"/basket\", \"basket#index\")\n\
         get(\"/basket/:id\", \"basket#show\")\nresources(\"lines\")\n",
    )?;
    write(
        root,
        "engines/shop/app/models/price.sl",
        "class Price\n  static def label(n)\n    \"#{n} EUR\"\n  end\nend\n",
    )?;
    write(
        root,
        "engines/shop/app/controllers/lines_controller.sl",
        "class LinesController < Controller\n  # GET /shop/lines\n  def index\n    \
         render_text(lines_path())\n  end\nend\n",
    )?;
    write(
        root,
        "engines/shop/app/controllers/basket_controller.sl",
        &basket("no entry"),
    )
}

fn basket(refusal: &str) -> String {
    format!(
        "class BasketController < Controller\n  static {{\n    this.before_action(:index) = fn(req) {{\n      \
         halt(403, \"{refusal}\")\n    }}\n  }}\n\n  # GET /shop/basket\n  def index\n    \
         render_text(\"open\")\n  end\n\n  # GET /shop/basket/:id\n  def show\n    \
         render_text(Price.label(params[\"id\"]))\n  end\nend\n"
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

fn serve(root: &Path, dev: bool) -> Outcome<Server> {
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
fn port_not_given_before() -> Outcome<u16> {
    static GIVEN: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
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

fn until(mut done: impl FnMut() -> Outcome<bool>) -> Outcome {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if done().unwrap_or(false) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("it did not happen in 30 s".into())
}

fn get(server: &Server, path: &str) -> Outcome<(u16, String)> {
    let url = format!("http://127.0.0.1:{}{path}", server.1);
    let answer = match ureq::get(&url).timeout(Duration::from_secs(10)).call() {
        Ok(answer) | Err(ureq::Error::Status(_, answer)) => answer,
        Err(e) => return Err(e.into()),
    };
    Ok((answer.status(), answer.into_string()?))
}

#[test]
fn an_engine_is_served_under_its_path() -> Outcome {
    for dev in [true, false] {
        let dir = tempfile::tempdir()?;
        app(dir.path())?;
        let server = serve(dir.path(), dev)?;
        for (path, status, body) in [
            ("/", 200, "the app's home"),
            ("/shop", 200, "<h1>shop Engine</h1>"),
            ("/shop/", 200, "<div class=\"engine-content\">"),
            ("/shop/basket", 403, "no entry"),
            ("/shop/basket/7", 200, "7 EUR"),
            ("/shop/lines", 200, "/shop/lines"),
            ("/admin", 200, "the app's home"),
            ("/admin/", 200, "the app's home"),
            ("/basket", 404, ""),
            ("/lines", 404, ""),
        ] {
            let (got, text) = get(&server, path)?;
            assert_eq!(got, status, "{path}, dev {dev}: {text}");
            assert!(text.contains(body), "{path}, dev {dev}: {text}");
        }
    }
    Ok(())
}

#[test]
fn an_engine_is_reloaded_under_dev() -> Outcome {
    let dir = tempfile::tempdir()?;
    app(dir.path())?;
    let server = serve(dir.path(), true)?;
    assert_eq!(get(&server, "/shop/basket")?.1, "no entry");
    write(
        dir.path(),
        "engines/shop/app/controllers/basket_controller.sl",
        &basket("still no entry"),
    )?;
    until(|| Ok(get(&server, "/shop/basket")? == (403, "still no entry".to_string())))?;
    // The application's routes, run again, leave the engine mounted.
    write(
        dir.path(),
        "config/routes.sl",
        "get(\"/up\", \"home#up\")\nget(\"/home\", \"home#index\")\n",
    )?;
    until(|| Ok(get(&server, "/home")?.0 == 200))?;
    assert_eq!(get(&server, "/shop/basket")?.0, 403);
    Ok(())
}

/// One class for two files: the hooks of one, the actions of the other.
#[test]
fn an_engine_and_the_application_do_not_share_a_controller() -> Outcome {
    let dir = tempfile::tempdir()?;
    app(dir.path())?;
    write(
        dir.path(),
        "app/controllers/basket_controller.sl",
        &basket("the app's"),
    )?;
    let output = command(dir.path(), port_not_given_before()?, false).output()?;
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{said}");
    assert!(said.contains("the controller `basket` is also"), "{said}");
    Ok(())
}
