//! `/__soli/tests` on a served app: the scenarios of `tests/` listed without
//! running them, one replayed alone with its steps, the diagram of its
//! feature; and nothing at all without `--dev` (#1255).

use std::path::Path;
use std::time::{Duration, Instant};

type Outcome = Result<(), Box<dyn std::error::Error>>;

fn write(root: &Path, path: &str, body: &str) -> Outcome {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().ok_or("no parent")?)?;
    std::fs::write(file, body)?;
    Ok(())
}

const SPEC: &str = r#"feature("Paying", ref: "PROJ-9") do
  scenario("Paying") do
    step("Given a call of 450") do
      assert_eq(450, 450)
    end
    step("Then it reads as paid") do
      assert_eq("paid", "paid")
    end
  end

  scenario("Paying twice") do
    step("Given a paid call") do
      assert(true)
    end
  end
end
"#;

fn app(root: &Path) -> Outcome {
    write(root, "config/routes.sl", "get(\"/up\", \"up#up\")\n")?;
    write(
        root,
        "app/controllers/up_controller.sl",
        "class UpController < Controller\n  # GET /up\n  def up\n    render_text(\"ok\")\n  end\nend\n",
    )?;
    write(root, "tests/payment_spec.sl", SPEC)?;
    write(
        root,
        ".env.test",
        "SOLIDB_HOST=http://127.0.0.1:1\nSOLIDB_DATABASE=page_test\n",
    )?;
    write(
        root,
        "soli.toml",
        "[package]\nname = \"page\"\nversion = \"0.1.0\"\n\n[test]\nref_url = \"https://tracker.example/{ref}\"\n",
    )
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

fn serve(root: &Path, dev: bool) -> Result<Server, Box<dyn std::error::Error>> {
    let port = port_not_given_before()?;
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
        )
        .env_remove("SOLI_REQUIRE_DB")
        .env_remove("SOLI_REQUIRE")
        .env_remove("SOLI_TEST_STRICT")
        .env_remove("SOLI_TEST_SOLIDB_HOST")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if dev {
        command.arg("--dev");
    }
    let server = Server(command.spawn()?, port);
    until(|| Ok(get(&server, "/up")?.0 == 200))?;
    Ok(server)
}

fn until(mut done: impl FnMut() -> Result<bool, Box<dyn std::error::Error>>) -> Outcome {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if done().unwrap_or(false) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err("it did not happen in 60 s".into())
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(10))
        .build()
}

fn get(server: &Server, path: &str) -> Result<(u16, String), Box<dyn std::error::Error>> {
    let url = format!("http://127.0.0.1:{}{path}", server.1);
    let answer = match agent().get(&url).call() {
        Ok(answer) | Err(ureq::Error::Status(_, answer)) => answer,
        Err(e) => return Err(e.into()),
    };
    Ok((answer.status(), answer.into_string()?))
}

/// The replay's page, from the `Location` the start answered.
fn replay(server: &Server, file: &str, only: &str) -> Result<String, Box<dyn std::error::Error>> {
    let url = format!(
        "http://127.0.0.1:{}/__soli/tests/run?file={}&only={}",
        server.1,
        urlencoding::encode(file),
        urlencoding::encode(only)
    );
    let answer = match agent()
        .post(&url)
        .set("Origin", &format!("http://127.0.0.1:{}", server.1))
        .call()
    {
        Ok(answer) | Err(ureq::Error::Status(_, answer)) => answer,
        Err(e) => return Err(e.into()),
    };
    assert_eq!(answer.status(), 303, "a replay redirects to its page");
    Ok(answer.header("Location").ok_or("no Location")?.to_string())
}

#[test]
fn a_scenario_is_listed_replayed_alone_and_drawn() -> Outcome {
    let dir = tempfile::tempdir()?;
    app(dir.path())?;
    let server = serve(dir.path(), true)?;

    let (status, index) = get(&server, "/__soli/tests")?;
    assert_eq!(status, 200, "{index}");
    assert!(
        index.contains("<b>payment</b>"),
        "a theme, from the file name: {index}"
    );
    assert!(
        index.contains("href=\"/__soli/tests/file?file=tests%2Fpayment_spec.sl\""),
        "{index}"
    );
    assert!(index.contains("2 not run"), "never run yet: {index}");
    assert!(
        !index.contains("Given a call of 450"),
        "the index lists files, not steps: {index}"
    );
    assert!(
        index.contains("soli test --reporter=json"),
        "where the last results come from: {index}"
    );

    let (status, file) = get(&server, "/__soli/tests/file?file=tests%2Fpayment_spec.sl")?;
    assert_eq!(status, 200, "{file}");
    assert!(file.contains("Paying twice"), "{file}");
    assert!(
        file.contains("Given a call of 450"),
        "planned steps: {file}"
    );
    assert!(file.contains("https://tracker.example/PROJ-9"), "{file}");

    let (_, found) = get(&server, "/__soli/tests?q=paid+twice")?;
    assert!(found.contains("1 test found"), "{found}");
    assert!(found.contains("Given a paid call"), "{found}");
    assert!(
        !found.contains("Given a call of 450"),
        "only what the search kept: {found}"
    );

    let page = replay(&server, "tests/payment_spec.sl", "Paying › Paying")?;
    assert!(page.starts_with("/__soli/tests/runs/"), "{page}");
    let mut body = String::new();
    until(|| {
        body = get(&server, &page)?.1;
        Ok(body.contains("tag done") || body.contains("tag failed"))
    })?;
    assert!(body.contains("tag done\">passed"), "{body}");
    assert!(body.contains("Paying › Paying<"), "{body}");
    assert!(
        body.contains("<span class=\"st passed\">✓</span>Then it reads as paid"),
        "{body}"
    );
    assert!(
        !body.contains("Paying twice"),
        "--only ran that scenario alone: {body}"
    );

    let (_, index) = get(&server, "/__soli/tests")?;
    assert!(index.contains("1 passed"), "{index}");
    let (_, passed) = get(&server, "/__soli/tests?status=passed")?;
    let paying = passed
        .split("<div class=\"tscen\">")
        .find(|part| part.contains("<h3>Paying</h3>"))
        .ok_or("no Paying scenario")?;
    assert!(paying.contains("st passed"), "its last result: {paying}");
    assert!(
        !passed.contains("Paying twice<"),
        "only the passed ones: {passed}"
    );

    let (status, feature) = get(
        &server,
        "/__soli/tests/feature?file=tests%2Fpayment_spec.sl&name=Paying",
    )?;
    assert_eq!(status, 200, "{feature}");
    assert!(feature.contains("<svg"), "{feature}");
    assert!(feature.contains("```mermaid\nflowchart LR"), "{feature}");
    assert!(feature.contains("<table class=\"edges\">"), "{feature}");
    Ok(())
}

#[test]
fn without_dev_the_page_does_not_exist() -> Outcome {
    let dir = tempfile::tempdir()?;
    app(dir.path())?;
    let server = serve(dir.path(), false)?;
    let (status, _) = get(&server, "/__soli/tests")?;
    assert_eq!(status, 404);
    let (status, _) = get(
        &server,
        "/__soli/tests/feature?file=tests%2Fpayment_spec.sl&name=Paying",
    )?;
    assert_eq!(status, 404);
    Ok(())
}
