#![cfg(feature = "sqlite")]

//! `app/features/`: one folder per use case (#1295). The server loads a
//! slice's files by their names — model-like files with the models, `*_job.sl`
//! with the jobs, a file calling `subscribe(…)` with the subscribers — and
//! never its `*_spec.sl`, which `soli test` runs by default.

use std::path::Path;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn write(root: &Path, path: &str, body: &str) -> TestResult {
    let file = root.join(path);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(file, body)?;
    Ok(())
}

const SLICE: &str = "app/features/billing/pay_invoice";

/// A billing slice: a value object, a model, the use case, the event, its
/// subscriber and a job, all in one folder. The controller stays in
/// `app/controllers/` and only calls the use case.
fn billing_app(root: &Path) -> TestResult {
    write(
        root,
        "config/routes.sl",
        "get(\"/up\", \"invoices#up\")\npost(\"/invoices\", \"invoices#pay\")\nget(\"/counts\", \"invoices#counts\")\n",
    )?;
    write(
        root,
        &format!("{SLICE}/amount.sl"),
        "class Amount < ValueObject\n  cents: Int\n  invariant(:cents, \"an amount is never negative\") { @cents >= 0 }\nend\n",
    )?;
    write(
        root,
        &format!("{SLICE}/invoice.sl"),
        "module Billing\n  class Invoice < Model\n    value_field :total, Amount\n\n    def mark_paid\n      @status = \"paid\"\n      @record_event(InvoicePaid.new(@number))\n    end\n  end\n\n  class Receipt < Model\n  end\nend\n",
    )?;
    write(
        root,
        &format!("{SLICE}/invoice_paid.sl"),
        "module Billing\n  class InvoicePaid < DomainEvent\n    number: String\n  end\nend\n",
    )?;
    write(
        root,
        &format!("{SLICE}/pay_invoice.sl"),
        r#"module Billing
  class PayInvoice
    static def call(number: String, cents: Int) -> Invoice
      invoice = Invoice.create({"number": number, "total": Amount.new(cents), "status": "open"})
      invoice.mark_paid
      invoice.save
      invoice
    end
  end
end
"#,
    )?;
    write(
        root,
        &format!("{SLICE}/ledger.sl"),
        "subscribe(Billing::InvoicePaid) do |event|\n  Billing::Receipt.create({\"number\": event.number, \"via\": \"block\"})\nend\n\nsubscribe(Billing::InvoicePaid, ReceiptJob)\n",
    )?;
    write(
        root,
        &format!("{SLICE}/receipt_job.sl"),
        "class ReceiptJob\n  static def perform(event)\n    Billing::Receipt.create({\"number\": event[\"number\"], \"via\": \"job\"})\n  end\nend\n",
    )?;
    // Never loaded by the server: a second `Billing::Invoice` here would
    // stop the boot as a duplicate global.
    write(
        root,
        &format!("{SLICE}/pay_invoice_spec.sl"),
        "module Billing\n  class Invoice\n  end\nend\n\ndescribe(\"Pay invoice\") do\n  test(\"an amount is never negative\") do\n    assert_raises { Amount.new(-1) }\n  end\nend\n",
    )?;
    write(
        root,
        "app/controllers/invoices_controller.sl",
        r#"class InvoicesController < Controller
  # GET /up
  def up(req)
    "ok"
  end

  # POST /invoices
  def pay(req)
    invoice = Billing::PayInvoice.call(params["number"], params["cents"])
    render_json({"number": invoice.number, "total": invoice.total.cents}, 201)
  end

  # GET /counts
  def counts(req)
    render_json({
      "block": Billing::Receipt.all.select { |r| r.via == "block" }.length,
      "job": Billing::Receipt.all.select { |r| r.via == "job" }.length
    })
  end
end
"#,
    )?;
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

fn serve(root: &Path) -> Result<Server, Box<dyn std::error::Error>> {
    let port = port_not_given_before()?;
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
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

fn call(
    server: &Server,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<(u16, String), Box<dyn std::error::Error>> {
    let request = ureq::request(method, &format!("http://127.0.0.1:{}{path}", server.1));
    let response = match body {
        Some(body) => request
            .set("Content-Type", "application/json")
            .send_string(body),
        None => request.call(),
    };
    let response = match response {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(e) => return Err(format!("{method} {path}: {e}").into()),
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

#[test]
fn a_slice_is_split_by_file_name() -> TestResult {
    let dir = tempfile::tempdir()?;
    billing_app(dir.path())?;
    let files = solilang::serve::feature_files(&dir.path().join("app"));
    let names = |paths: &[std::path::PathBuf]| -> Vec<String> {
        paths
            .iter()
            .filter_map(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .collect()
    };
    // The value objects and events first, as in `app/models/`.
    assert_eq!(
        names(&files.code),
        [
            "amount.sl",
            "invoice_paid.sl",
            "invoice.sl",
            "pay_invoice.sl"
        ]
    );
    assert_eq!(names(&files.jobs), ["receipt_job.sl"]);
    assert_eq!(names(&files.subscribers), ["ledger.sl"]);
    assert!(files.controllers.is_empty());
    assert_eq!(
        solilang::serve::feature_files(&dir.path().join("missing")),
        solilang::serve::FeatureFiles::default()
    );
    Ok(())
}

#[test]
fn a_served_app_loads_its_slices() -> TestResult {
    let dir = tempfile::tempdir()?;
    billing_app(dir.path())?;
    let server = serve(dir.path())?;

    let (status, body) = call(
        &server,
        "POST",
        "/invoices",
        Some(r#"{"number": "F-1", "cents": 3000}"#),
    )?;
    assert_eq!(status, 201, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body)?,
        serde_json::json!({"number": "F-1", "total": 3000})
    );

    // The slice's block subscriber ran after the commit, and its job, enqueued
    // by the slice's other subscription, is delivered by a worker.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let (_, body) = call(&server, "GET", "/counts", None)?;
        let counts: serde_json::Value = serde_json::from_str(&body)?;
        assert_eq!(counts["block"], 1, "{counts}");
        if counts["job"] == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the slice's job never ran: {counts}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Ok(())
}

/// With no path, `soli test` runs `tests/` and the specs of the slices,
/// preloading the slice's code as the server does; given `app/features`, it
/// runs only the `*_spec.sl` there, not the code beside them.
#[test]
fn soli_test_runs_the_specs_of_the_slices() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    write(root, ".env.test", "SOLIDB_DATABASE=slices\n")?;
    write(
        root,
        "app/features/pricing/discount/discount.sl",
        "class Discount < ValueObject\n  percent: Int\n  invariant(:percent, \"at most 100\") { @percent <= 100 }\n\n  def apply(cents: Int) -> Int\n    cents - cents * @percent / 100\n  end\nend\n",
    )?;
    write(
        root,
        "app/features/pricing/discount/discount_spec.sl",
        "describe(\"Discount\") do\n  test(\"takes its share off\") do\n    assert_eq(Discount.new(25).apply(400), 300)\n  end\nend\n",
    )?;
    write(
        root,
        "tests/plain_spec.sl",
        "describe(\"plain\") do\n  test(\"sees the slice's class\") do\n    assert_eq(Discount.new(10).percent, 10)\n  end\nend\n",
    )?;
    let run = |args: &[&str]| -> Result<String, Box<dyn std::error::Error>> {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
            .arg("test")
            .args(args)
            .arg("--no-coverage")
            .current_dir(root)
            .env("NO_COLOR", "1")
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
        if !output.status.success() {
            return Err(format!("soli test {args:?} failed:\n{text}").into());
        }
        Ok(text)
    };

    let all = run(&[])?;
    assert!(all.contains("discount_spec.sl"), "{all}");
    assert!(all.contains("plain_spec.sl"), "{all}");

    let slices = run(&["app/features"])?;
    assert!(slices.contains("discount_spec.sl"), "{slices}");
    assert!(!slices.contains("plain_spec.sl"), "{slices}");
    Ok(())
}

/// A slice's controller is keyed by its class (`Billing::PayInvoiceController`
/// → `billing/pay_invoice`), whatever the slice's folder is called: the routes
/// name it so, and its hooks are read like those of `app/controllers/`.
#[test]
fn a_slice_controller_is_routed_by_its_class() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    write(
        root,
        "config/routes.sl",
        "get(\"/up\", \"health#up\")\npost(\"/invoices/:number/pay\", \"billing/pay_invoice#create\")\n",
    )?;
    write(
        root,
        "app/controllers/health_controller.sl",
        "class HealthController < Controller\n  # GET /up\n  def up(req)\n    \"ok\"\n  end\nend\n",
    )?;
    write(
        root,
        "app/features/billing/paying/fee.sl",
        "module Billing\n  class Fee\n    static def of(number: String) -> Int\n      number.length * 100\n    end\n  end\nend\n",
    )?;
    write(
        root,
        "app/features/billing/paying/pay_invoice_controller.sl",
        r#"module Billing
  class PayInvoiceController < Controller
    static {
      this.after_action = fn(req, response) {
        response["headers"]["X-Slice"] = "billing"
        response
      }
    }

    # POST /invoices/:number/pay
    def create(req)
      render_json({"number": params["number"], "fee": Fee.of(params["number"])}, 201)
    end
  end
end
"#,
    )?;
    assert_eq!(
        solilang::serve::feature_controller_key(
            &root.join("app/features/billing/paying/pay_invoice_controller.sl")
        )?,
        "billing/pay_invoice"
    );

    let server = serve(root)?;
    let response = ureq::post(&format!("http://127.0.0.1:{}/invoices/F-12/pay", server.1))
        .set("Content-Type", "application/json")
        .send_string("{}")?;
    assert_eq!(response.status(), 201);
    assert_eq!(response.header("X-Slice"), Some("billing"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&response.into_string()?)?,
        serde_json::json!({"number": "F-12", "fee": 400})
    );
    Ok(())
}

/// #1296: a slice's views sit beside its controller. The controller is
/// keyed `billing/pay_invoice` by its class but lives in
/// `app/features/billing/paying/`: its implicit view, a bare `render`, and a
/// partial come from that folder, a view of `app/views` with the same name
/// is not used, and the layout of `app/views/layouts` sees what the view
/// captured. One view is tiny, the other loops.
#[test]
fn a_slice_renders_the_views_beside_its_controller() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    write(
        root,
        "config/routes.sl",
        "get(\"/up\", \"health#up\")\nget(\"/invoices/:number\", \"billing/pay_invoice#show\")\nget(\"/invoices/:number/lines\", \"billing/pay_invoice#lines\")\n",
    )?;
    write(
        root,
        "app/controllers/health_controller.sl",
        "class HealthController < Controller\n  # GET /up\n  def up(req)\n    \"ok\"\n  end\nend\n",
    )?;
    write(
        root,
        "app/views/layouts/application.html.slv",
        "<title><%= yield \"title\" %></title><main><%= yield %></main>",
    )?;
    write(
        root,
        "app/views/billing/pay_invoice/show.html.slv",
        "the classic view",
    )?;
    write(
        root,
        "app/features/billing/paying/pay_invoice_controller.sl",
        r#"module Billing
  class PayInvoiceController < Controller
    # GET /invoices/:number
    def show(req)
      @number = params["number"]
    end

    # GET /invoices/:number/lines
    def lines(req)
      @lines = [1, 2, 3]
      render("lines")
    end
  end
end
"#,
    )?;
    write(
        root,
        "app/features/billing/paying/show.html.slv",
        "<% content_for \"title\" do %>Invoice <%= @number %><% end %><p>slice <%= @number %></p>",
    )?;
    write(
        root,
        "app/features/billing/paying/lines.html.slv",
        "<% content_for \"title\" do %>Lines<% end %><ul><% for line in @lines %><%- partial(\"billing/pay_invoice/line\", {\"n\": line}) %><% end %></ul>",
    )?;
    write(
        root,
        "app/features/billing/paying/_line.html.slv",
        "<li><%= n * 10 %></li>",
    )?;

    let server = serve(root)?;
    let (status, body) = call(&server, "GET", "/invoices/F-7", None)?;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("<p>slice F-7</p>"), "{body}");
    assert!(body.contains("<title>Invoice F-7</title>"), "{body}");
    assert!(!body.contains("classic"), "{body}");

    let (status, body) = call(&server, "GET", "/invoices/F-7/lines", None)?;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("<ul><li>10</li><li>20</li><li>30</li></ul>"),
        "{body}"
    );
    assert!(body.contains("<title>Lines</title>"), "{body}");
    Ok(())
}

/// #1298: an `Action` declares its own route. `Billing::PayInvoice` is keyed
/// `billing/pay_invoice`, answers `POST /invoices/:id/pay` through `call`,
/// is a controller (its hook runs), gets a path helper, and `soli routes`
/// lists it.
#[test]
fn an_action_declares_its_own_route() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    write(root, "config/routes.sl", "get(\"/up\", \"health#up\")\n")?;
    write(
        root,
        "app/controllers/health_controller.sl",
        "class HealthController < Controller\n  # GET /up\n  def up(req)\n    \"ok\"\n  end\nend\n",
    )?;
    write(
        root,
        "app/features/billing/pay_invoice/pay_invoice.sl",
        r#"module Billing
  class PayInvoice < Action
    post "/invoices/:id/pay"

    static {
      this.after_action = fn(req, response) {
        response["headers"]["X-Slice"] = "billing"
        response
      }
    }

    # POST /invoices/:id/pay
    def call(req)
      render_json({"paid": params["id"], "path": billing_pay_invoice_path({"id": params["id"]})}, 201)
    end
  end
end
"#,
    )?;

    let server = serve(root)?;
    let response = ureq::post(&format!("http://127.0.0.1:{}/invoices/F-9/pay", server.1))
        .set("Content-Type", "application/json")
        .send_string("{}")?;
    assert_eq!(response.status(), 201);
    assert_eq!(response.header("X-Slice"), Some("billing"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&response.into_string()?)?,
        serde_json::json!({"paid": "F-9", "path": "/invoices/F-9/pay"})
    );
    drop(server);

    let routes = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
        .arg("routes")
        .arg(root)
        .output()?;
    let listing = String::from_utf8_lossy(&routes.stdout);
    assert!(routes.status.success(), "{listing}");
    assert!(listing.contains("/invoices/:id/pay"), "{listing}");
    assert!(listing.contains("billing/pay_invoice#call"), "{listing}");
    Ok(())
}

/// #1298: a route an `Action` declares and `config/routes.sl` declares too
/// stops the boot, naming both; so does a route line outside an `Action`.
#[test]
fn a_route_declared_twice_or_outside_an_action_stops_the_boot() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    write(
        root,
        "config/routes.sl",
        "get(\"/up\", \"health#up\")\npost(\"/invoices/:id/pay\", \"health#up\")\n",
    )?;
    write(
        root,
        "app/controllers/health_controller.sl",
        "class HealthController < Controller\n  # GET /up\n  def up(req)\n    \"ok\"\n  end\nend\n",
    )?;
    write(
        root,
        "app/features/billing/pay_invoice/pay_invoice.sl",
        "module Billing\n  class PayInvoice < Action\n    post \"/invoices/:id/pay\"\n\n    # POST /invoices/:id/pay\n    def call(req)\n      \"paid\"\n    end\n  end\nend\n",
    )?;
    let message = match serve(root) {
        Ok(_) => return Err("the server booted with a route declared twice".into()),
        Err(e) => e.to_string(),
    };
    assert!(
        message.contains("POST /invoices/:id/pay is declared twice"),
        "{message}"
    );
    assert!(message.contains("Billing::PayInvoice"), "{message}");

    write(root, "config/routes.sl", "get(\"/up\", \"health#up\")\n")?;
    write(
        root,
        "app/features/billing/pay_invoice/pay_invoice.sl",
        "module Billing\n  class PayInvoice\n    post \"/invoices/:id/pay\"\n  end\nend\n",
    )?;
    let message = match serve(root) {
        Ok(_) => return Err("a route line outside an Action was accepted".into()),
        Err(e) => e.to_string(),
    };
    assert!(message.contains("declares an Action's route"), "{message}");
    Ok(())
}

/// A slice's controller without a `…Controller` class has no route key: the
/// server refuses to boot and says which file.
#[test]
fn a_slice_controller_without_a_class_stops_the_boot() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    write(root, "config/routes.sl", "get(\"/up\", \"health#up\")\n")?;
    write(
        root,
        "app/controllers/health_controller.sl",
        "class HealthController < Controller\n  # GET /up\n  def up(req)\n    \"ok\"\n  end\nend\n",
    )?;
    write(
        root,
        "app/features/billing/paying/pay_controller.sl",
        "def create(req)\n  \"paid\"\nend\n",
    )?;
    let Err(error) = serve(root) else {
        return Err("the server booted".into());
    };
    let error = error.to_string();
    assert!(error.contains("pay_controller.sl"), "{error}");
    assert!(error.contains("`…Controller`"), "{error}");
    Ok(())
}
