#![cfg(feature = "sqlite")]

//! `tests/fixtures/_billing_app`: domain-driven design, a port with its
//! adapters, and a feature slice in one app — the app of the blog post
//! "Domain-driven, hexagonal or sliced?". The port is declared in its bounded
//! context (`Billing::PaymentGateway`, #1303) and its adapters in other files
//! of the module, which name it bare. `config/adapters.sl` binds the port
//! to Stripe, `config/adapters/test.sl` and `development.sl` to the fake
//! (#1300).

use std::path::{Path, PathBuf};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A copy of the fixture in a temporary folder: the specs and the server
/// write their SQLite files there, not in the repository.
fn billing_app() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/_billing_app");
    copy_dir(&fixture, dir.path())?;
    Ok(dir)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

struct Server(std::process::Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        // ignored: the server may already have exited; the test is over.
        let _ = self.0.kill();
        // ignored: only reaps the child.
        let _ = self.0.wait();
    }
}

fn serve_command(root: &Path, port: u16) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_soli"));
    command
        .arg("serve")
        .arg(root)
        .arg("--port")
        .arg(port.to_string())
        .arg("--workers")
        .arg("1")
        .current_dir(root)
        .env("SOLI_DB_ADAPTER", "sqlite")
        .env(
            "DATABASE_URL",
            format!("sqlite://{}/app.sqlite3", root.display()),
        )
        .env("SOLI_FAIL_ON_VM_DEMOTION", "1")
        .env("APP_ENV", "development")
        .env_remove("STRIPE_SECRET_KEY");
    command
}

fn serve(root: &Path) -> Result<Server, Box<dyn std::error::Error>> {
    let port = port_not_given_before()?;
    let child = serve_command(root, port)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let mut server = Server(child, port);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if ureq::get(&format!("http://127.0.0.1:{port}/up"))
            .call()
            .is_ok()
        {
            return Ok(server);
        }
        if let Some(status) = server.0.try_wait()? {
            let mut stderr = String::new();
            if let Some(mut pipe) = server.0.stderr.take() {
                std::io::Read::read_to_string(&mut pipe, &mut stderr)?;
            }
            return Err(format!("soli serve exited ({status}): {stderr}").into());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(format!("soli serve did not answer on {port}").into())
}

fn post(
    server: &Server,
    path: &str,
    body: &str,
) -> Result<(u16, String), Box<dyn std::error::Error>> {
    let response = ureq::post(&format!("http://127.0.0.1:{}{path}", server.1))
        .set("Content-Type", "application/json")
        .send_string(body);
    let response = match response {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(e) => return Err(format!("POST {path}: {e}").into()),
    };
    Ok((response.status(), response.into_string()?))
}

/// A free port no other test of this binary was given.
fn port_not_given_before() -> Result<u16, std::io::Error> {
    static TAKEN: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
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

/// The slice's specs, the port's included, pass on both engines.
#[test]
fn its_specs_pass_on_both_engines() -> TestResult {
    let dir = billing_app()?;
    for engine in ["vm", "tree"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
            .args(["test", "--no-coverage", "--engine", engine])
            .current_dir(dir.path())
            .env("NO_COLOR", "1")
            .env_remove("STRIPE_SECRET_KEY")
            // A SQLite app: the runner must not reset a SoliDB test database,
            // which CI's SOLI_REQUIRE_DB=1 turns into a failure once no
            // SoliDB answers at the address .env.test does not name.
            .env_remove("SOLI_REQUIRE_DB")
            .env_remove("SOLI_REQUIRE")
            .env_remove("SOLI_TEST_SOLIDB_HOST")
            .output()?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.status.success(),
            "soli test --engine {engine}:\n{text}"
        );
        assert!(text.contains("5 tests"), "--engine {engine}:\n{text}");
    }
    Ok(())
}

/// Served: a declined card is the adapter's 402, a payment goes through, and
/// a second one is the aggregate's 409, before the card is charged again.
#[test]
fn a_served_payment_answers_for_each_layer() -> TestResult {
    let dir = billing_app()?;
    let server = serve(dir.path())?;
    let (status, body) = post(&server, "/invoices", r#"{"number":"F-001","cents":3000}"#)?;
    assert_eq!(status, 201, "{body}");
    let key = serde_json::from_str::<serde_json::Value>(&body)?["key"]
        .as_str()
        .ok_or("no key")?
        .to_string();
    let pay = |token: &str| {
        post(
            &server,
            &format!("/invoices/{key}/pay_by_card"),
            &format!(r#"{{"token":"{token}"}}"#),
        )
    };

    let (status, body) = pay("tok_declined")?;
    assert_eq!(status, 402, "{body}");
    assert!(body.contains("card declined"), "{body}");

    let (status, body) = pay("tok_visa")?;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#""payment":"pay_fake_3000""#), "{body}");

    let (status, body) = pay("tok_visa")?;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("invoice F-001 is already paid"), "{body}");
    Ok(())
}

/// An adapter that drifts from its port stops the boot, the port named in
/// full though the adapter names it bare.
#[test]
fn an_adapter_missing_an_argument_stops_the_boot() -> TestResult {
    let dir = billing_app()?;
    let adapter = dir.path().join("app/services/billing/fake_gateway.sl");
    let source = std::fs::read_to_string(&adapter)?.replace(
        "def charge(amount: Amount, token: String) -> String",
        "def charge(amount: Amount) -> String",
    );
    std::fs::write(&adapter, source)?;
    let port = port_not_given_before()?;
    let output = serve_command(dir.path(), port).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "class `Billing::FakeGateway` (app/services/billing/fake_gateway.sl:3) implements `Billing::PaymentGateway`, whose `charge` takes 2 arguments, but its own `charge` takes 1 argument"
        ),
        "{stderr}"
    );
    Ok(())
}

/// A port the use case asks for, bound for no environment, stops the boot
/// with the call and the files to bind it in.
#[test]
fn a_port_without_an_adapter_stops_the_boot() -> TestResult {
    let dir = billing_app()?;
    for file in ["config/adapters.sl", "config/adapters/development.sl"] {
        std::fs::remove_file(dir.path().join(file))?;
    }
    let port = port_not_given_before()?;
    let output = serve_command(dir.path(), port).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "adapter(Billing::PaymentGateway) (app/features/billing/pay_by_card/pay_by_card.sl:4) has no adapter: bind one in config/adapters.sl (or config/adapters/development.sl)"
        ),
        "{stderr}"
    );
    Ok(())
}
