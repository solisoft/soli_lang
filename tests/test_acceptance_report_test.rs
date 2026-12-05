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
