//! `soli test --reporter=…`: the acceptance report, read back from what the
//! run wrote, on both engines.

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;

type TestResult = Result<(), Box<dyn Error>>;

const SPEC: &str = r#"feature("Paying a call for funds", ref: "PROJ-1") do
  scenario("An owner pays the call of the quarter", ref: ["PROJ-2", "PROJ-3"]) do
    step("Given an open call of 450 euros") do
      assert_eq(450, 450)
    end
    step("When the owner pays it") do
      assert_eq(1, 1)
    end
    step("Then it reads as paid") do
      assert_eq("paid", "paid")
    end
  end

  scenario("A payment refused by the bank leaves the call open") do
    step("Given an open call") do
      assert(true)
    end
    step("When the bank refuses the payment") do
      assert_eq("refused", "accepted")
    end
    step("Then the call is still open") do
      assert(true)
    end
  end

  scenario("Paying twice") do
    pending("bug #77")
  end

  describe("in a plain describe") do
    it("has no steps") do
      assert(true)
    end
  end
end
"#;

fn write_app(root: &Path, spec: &str, toml_extra: &str) -> TestResult {
    fs::create_dir_all(root.join("tests"))?;
    fs::write(
        root.join(".env.test"),
        "SOLIDB_HOST=http://127.0.0.1:1\nSOLIDB_DATABASE=report_test\n",
    )?;
    fs::write(
        root.join("soli.toml"),
        format!("[package]\nname = \"syndic\"\nversion = \"0.1.0\"\n{toml_extra}"),
    )?;
    fs::write(root.join("tests/payment_spec.sl"), spec)?;
    Ok(())
}

fn soli_test(root: &Path, args: &[&str]) -> Result<(i32, String), Box<dyn Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_soli"))
        .args(["test", "tests", "--no-coverage", "--no-strict"])
        .args(args)
        .current_dir(root)
        .env_remove("SOLI_TEST_STRICT")
        .env_remove("SOLI_REQUIRE_DB")
        .env_remove("SOLI_REQUIRE")
        .env_remove("SOLI_TEST_SOLIDB_HOST")
        .output()?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok((output.status.code().unwrap_or(-1), text))
}

fn steps_of<'a>(report: &'a serde_json::Value, test: &str) -> Vec<(&'a str, &'a str)> {
    report["tests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["name"] == test)
        .flat_map(|t| t["steps"].as_array().into_iter().flatten())
        .map(|s| {
            (
                s["text"].as_str().unwrap_or_default(),
                s["status"].as_str().unwrap_or_default(),
            )
        })
        .collect()
}

fn test_named<'a>(report: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    report["tests"]
        .as_array()
        .and_then(|tests| tests.iter().find(|t| t["name"] == name))
        .unwrap_or(&serde_json::Value::Null)
}

#[test]
fn the_report_lists_features_scenarios_steps_and_refs_on_both_engines() -> TestResult {
    for engine in ["tree", "vm"] {
        let dir = tempfile::tempdir()?;
        write_app(
            dir.path(),
            SPEC,
            "[test]\nref_url = \"https://tracker.example/browse/{ref}\"\n",
        )?;
        let (code, text) = soli_test(
            dir.path(),
            &["--engine", engine, "--reporter=html,markdown,junit,json"],
        )?;
        assert_eq!(code, 1, "{engine}: one scenario fails\n{text}");
        assert!(
            text.contains("in step \"When the bank refuses the payment\": "),
            "{engine}: the failing step is named\n{text}"
        );
        assert!(text.contains("Report: "), "{engine}: {text}");

        let out = dir.path().join("tmp/test-report");
        let report: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(out.join("report.json"))?)?;
        assert_eq!(
            report["summary"],
            serde_json::json!({"passed": 2, "failed": 1, "not_run": 1}),
            "{engine}"
        );
        assert_eq!(
            steps_of(&report, "An owner pays the call of the quarter"),
            vec![
                ("Given an open call of 450 euros", "passed"),
                ("When the owner pays it", "passed"),
                ("Then it reads as paid", "passed"),
            ],
            "{engine}"
        );
        assert_eq!(
            steps_of(
                &report,
                "A payment refused by the bank leaves the call open"
            ),
            vec![
                ("Given an open call", "passed"),
                ("When the bank refuses the payment", "failed"),
                ("Then the call is still open", "not_reached"),
            ],
            "{engine}"
        );
        let paid = test_named(&report, "An owner pays the call of the quarter");
        assert_eq!(
            paid["refs"],
            serde_json::json!(["PROJ-1", "PROJ-2", "PROJ-3"]),
            "{engine}: a feature's ref covers its scenarios"
        );
        assert_eq!(
            paid["suites"],
            serde_json::json!(["Paying a call for funds"])
        );
        let pending = test_named(&report, "Paying twice");
        assert_eq!(pending["status"], "not_run", "{engine}");
        assert_eq!(pending["reason"], "pending: bug #77", "{engine}");
        let plain = test_named(&report, "has no steps");
        assert_eq!(
            plain["suites"],
            serde_json::json!(["Paying a call for funds", "in a plain describe"])
        );

        let html = fs::read_to_string(out.join("index.html"))?;
        assert!(
            html.contains("<h1>syndic</h1>"),
            "{engine}: titled after the package"
        );
        assert!(html.contains("Paying a call for funds"));
        assert!(html.contains("https://tracker.example/browse/PROJ-2"));
        assert!(html.contains("When the bank refuses the payment"));
        // The scenario's mark is drawn in its summary only: on its steps too,
        // each step showed two marks over its sentence.
        assert!(html.contains(".scenario>summary .mark::before"), "{engine}");
        assert!(!html.contains(".scenario .mark::before"), "{engine}");
        assert!(
            !html.contains("assert_eq"),
            "{engine}: the report shows sentences, not code"
        );

        let markdown = fs::read_to_string(out.join("report.md"))?;
        assert!(markdown.contains("## Paying a call for funds"));
        assert!(markdown.contains("- ✗ When the bank refuses the payment _(failed)_"));
        assert!(markdown.contains("[PROJ-2](https://tracker.example/browse/PROJ-2)"));

        let junit = fs::read_to_string(out.join("junit.xml"))?;
        assert!(junit.contains("<testsuites tests=\"4\" failures=\"1\" skipped=\"1\""));
        assert!(junit.contains("<property name=\"ref\" value=\"PROJ-2\"/>"));
        assert!(junit.contains("<skipped message=\"pending: bug #77\"/>"));
    }
    Ok(())
}

#[test]
fn without_a_reporter_nothing_is_written_and_nothing_is_said() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(
        dir.path(),
        "describe(\"x\") do\n  test(\"t\") do\n    assert_eq(1, 1)\n  end\nend\n",
        "",
    )?;
    let (code, text) = soli_test(dir.path(), &[])?;
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains("Report"), "{text}");
    assert!(!dir.path().join("tmp/test-report").exists());
    Ok(())
}

#[test]
fn a_local_named_step_hides_the_function() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(
        dir.path(),
        "def step(n)\n  n * 2\nend\n\ndescribe(\"x\") do\n  test(\"an app's own step is called\") do\n    assert_eq(step(3), 6)\n  end\n  test(\"a local named step\") do\n    step = 5\n    assert_eq(step + 1, 6)\n  end\nend\n",
        "",
    )?;
    for engine in ["tree", "vm"] {
        let (code, text) = soli_test(dir.path(), &["--engine", engine])?;
        assert_eq!(code, 0, "{engine}\n{text}");
    }
    Ok(())
}

#[test]
fn an_unknown_reporter_is_refused() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), "describe(\"x\") do\nend\n", "")?;
    let (code, text) = soli_test(dir.path(), &["--reporter=pdf"])?;
    assert_eq!(code, 64, "{text}");
    assert!(text.contains("Unknown --reporter format 'pdf'"), "{text}");
    Ok(())
}

const ONLY_SPEC: &str = r#"feature("Paying") do
  scenario("Paying") do
    assert(true)
  end
  scenario("Paying twice") do
    assert(true)
  end
  describe("by card") do
    scenario("Paying") do
      assert(true)
    end
  end
end

feature("Refunds") do
  scenario("Paying") do
    assert(true)
  end
end
"#;

fn names_run(report: &serde_json::Value) -> Vec<String> {
    report["tests"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            let mut path: Vec<String> = t["suites"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect();
            path.push(t["name"].as_str().unwrap_or_default().to_string());
            path.join(" › ")
        })
        .collect()
}

#[test]
fn only_runs_the_test_or_the_suite_at_that_exact_path() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), ONLY_SPEC, "")?;
    let cases: [(&[&str], &[&str]); 3] = [
        (&["--only", "Paying › Paying"], &["Paying › Paying"]),
        (
            &["--only", "Paying › by card"],
            &["Paying › by card › Paying"],
        ),
        (
            &["--only", "Refunds", "--only", "Paying › Paying twice"],
            &["Paying › Paying twice", "Refunds › Paying"],
        ),
    ];
    for engine in ["tree", "vm"] {
        for (only, expected) in cases {
            let mut args = vec!["--engine", engine, "--reporter=json"];
            args.extend_from_slice(only);
            let (code, text) = soli_test(dir.path(), &args)?;
            assert_eq!(code, 0, "{engine} {only:?}\n{text}");
            let report: serde_json::Value = serde_json::from_str(&fs::read_to_string(
                dir.path().join("tmp/test-report/report.json"),
            )?)?;
            let mut run = names_run(&report);
            run.sort();
            assert_eq!(run, expected, "{engine} {only:?}");
        }
    }
    Ok(())
}

const EDGE_ROUTES: &str = r#"get("/calls/:id", "calls#show")
post("/calls/:id/pay", "calls#pay")
get("/calls/:id/close", "calls#close")
get("/login", "calls#login")
"#;

const EDGE_CONTROLLER: &str = r#"class CallsController < Controller
  # GET /calls/:id
  def show
    halt(404, "No such call") if params["id"] != "q1"

    render_text("call q1")
  end

  # POST /calls/:id/pay
  def pay
    halt(422, "Invalid amount") if float(params["amount"] ?? "0") <= 0

    render_text("paid")
  end

  # GET /calls/:id/close
  def close
    halt(403, "Owners only") if params["as"] == "tenant"

    if params["as"] == "guest"
      redirect("/login")
    else
      render_text("closed")
    end
  end

  # GET /login
  def login
    render_text("sign in")
  end
end
"#;

const EDGE_SPEC: &str = r#"feature("Paying a call", ref: "PROJ-7") do
  scenario("A negative amount is refused and nothing is kept") do
    before = 3
    response = post("/calls/q1/pay", { "amount": "-5" })
    assert_eq(res_status(response), 422)
    assert_eq(3, before)
  end

  scenario("A tenant may not close the call") do
    assert_eq(res_status(get("/calls/q1/close?as=tenant")), 403)
  end

  scenario("A guest is sent to sign in") do
    assert_eq(res_status(get("/calls/q1/close?as=guest")), 302)
  end

  scenario("An unknown call does not exist") do
    assert_eq(res_status(get("/calls/z9")), 404)
  end

  scenario("A failing scenario proves nothing") do
    assert_eq(res_status(get("/calls/z9")), 200)
  end
end

feature("Amounts") do
  scenario("Parsing nonsense raises") do
    assert_raises("cannot") do
      throw "cannot read the amount"
    end
  end

  scenario("A status checked is not a count") do
    response = post("/calls/q1/pay", { "amount": "-5" })
    assert_eq(res_status(response), 422)
  end
end

describe("a plain describe") do
  test("has no edge-case matrix") do
    assert_eq(res_status(get("/calls/z9")), 404)
  end
end
"#;

fn edge_rows(report: &serde_json::Value, feature: &str) -> Vec<(String, String)> {
    report["features"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["name"] == feature)
        .flat_map(|f| f["edge_cases"].as_array().into_iter().flatten())
        .map(|row| {
            (
                row["case"].as_str().unwrap_or_default().to_string(),
                row["state"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

#[test]
fn edge_cases_are_deduced_from_what_passing_scenarios_observed() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), EDGE_SPEC, "")?;
    fs::create_dir_all(dir.path().join("config"))?;
    fs::create_dir_all(dir.path().join("app/controllers"))?;
    fs::write(dir.path().join("config/routes.sl"), EDGE_ROUTES)?;
    fs::write(
        dir.path().join("app/controllers/calls_controller.sl"),
        EDGE_CONTROLLER,
    )?;
    for engine in ["tree", "vm"] {
        let (code, text) = soli_test(
            dir.path(),
            &["--engine", engine, "--reporter=json,markdown,html"],
        )?;
        assert_eq!(code, 1, "{engine}: one scenario fails\n{text}");
        let out = dir.path().join("tmp/test-report");
        let report: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(out.join("report.json"))?)?;
        let want = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(c, s)| (c.to_string(), s.to_string()))
                .collect()
        };
        assert_eq!(
            edge_rows(&report, "Paying a call"),
            want(&[
                ("invalid_input", "covered"),
                ("forbidden", "covered"),
                ("not_found", "covered"),
                ("raises", "missing"),
                ("leftovers", "covered"),
                ("boundary", "to_check"),
            ]),
            "{engine}"
        );
        assert_eq!(
            edge_rows(&report, "Amounts"),
            want(&[
                ("invalid_input", "covered"),
                ("forbidden", "missing"),
                ("not_found", "missing"),
                ("raises", "covered"),
                ("leftovers", "missing"),
                ("boundary", "to_check"),
            ]),
            "{engine}: a status checked after a refusal is not a count"
        );
        assert!(
            edge_rows(&report, "a plain describe").is_empty(),
            "{engine}: only a feature gets a matrix"
        );
        let forbidden = &report["features"][0]["edge_cases"][1];
        assert_eq!(
            forbidden["by"],
            serde_json::json!([
                "A tenant may not close the call",
                "A guest is sent to sign in"
            ]),
            "{engine}"
        );
        assert_eq!(
            forbidden["clues"],
            serde_json::json!([
                "GET /calls/q1/close → 403",
                "GET /calls/q1/close → 302 to /login"
            ]),
            "{engine}"
        );
        assert_eq!(
            report["features"][0]["edge_cases"][4]["clues"],
            serde_json::json!(["3 unchanged after POST /calls/q1/pay → 422"]),
            "{engine}"
        );
        assert_eq!(report["features"][0]["refs"], serde_json::json!(["PROJ-7"]));

        let markdown = fs::read_to_string(out.join("report.md"))?;
        assert!(markdown.contains("| ✓ | Not allowed | A tenant may not close the call · A guest is sent to sign in |"), "{engine}\n{markdown}");
        assert!(
            markdown.contains("| ! | Raises an error |  | no assert_raises |"),
            "{engine}\n{markdown}"
        );
        assert!(
            markdown.contains("```mermaid\nflowchart LR\n  F[\"Paying a call · PROJ-7\"]\n"),
            "{engine}\n{markdown}"
        );
        let html = fs::read_to_string(out.join("index.html"))?;
        assert!(html.contains("<table class=\"edges\">"), "{engine}");
    }
    Ok(())
}
