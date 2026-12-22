//! Exercise the real CLI and its single-document output contract.
use serde_json::Value;
use std::{fs, path::Path, process::Command};

type Test = Result<(), Box<dyn std::error::Error>>;

fn run(root: &Path, args: &[&str], status: i32) -> Result<Value, Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_soli"))
        .env("SOLI_NO_PIN", "1")
        .current_dir(root)
        .args(args)
        .arg("--json")
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    assert_eq!(
        output.status.code(),
        Some(status),
        "{text} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!text.contains("PRIVATE_MARKER"));
    let report: Value = serde_json::from_str(&text)?;
    assert_eq!(report["schema"], 1);
    assert_eq!(report["exit"], status);
    Ok(report)
}

#[test]
fn verify_tracks_index_renames_deletions_and_untracked_files() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = |args: &[&str]| -> Test {
        assert!(Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false"
            ])
            .args(args)
            .status()?
            .success());
        Ok(())
    };
    git(&["init", "-q"])?;
    fs::write(root.join("old.sl"), "x = 1\n")?;
    fs::write(root.join("gone.sl"), "x = 2\n")?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "fixture"])?;
    let args = ["verify", "--changed"];
    assert_eq!(run(root, &args, 0)?["status"], "unchanged");
    assert_eq!(
        run(root, &["verify", "--base", "unknown-revision"], 2)?["reason"],
        "missing_base"
    );
    git(&["mv", "old.sl", "new.sl"])?;
    fs::remove_file(root.join("gone.sl"))?;
    let contents = "def broken\n  x= \"PRIVATE_MARKER\"\n  missing()\nend\n";
    fs::write(root.join("fresh.sl"), contents)?;
    fs::write(root.join(".env"), "SECRET=PRIVATE_MARKER")?;
    let r = run(root, &args, 2)?;
    assert_eq!(r["steps"][3]["reason"], "no_tests");
    let changes = r["changes"].as_array().ok_or("missing scope")?;
    assert!(changes
        .iter()
        .any(|c| c["from"] == "old.sl" && c["file"] == "new.sl"));
    assert!(changes
        .iter()
        .any(|c| c["kind"] == "D" && c["file"] == "gone.sl"));
    assert!(changes
        .iter()
        .any(|c| c["area"] == "untracked" && c["file"] == "fresh.sl"));
    assert_eq!(r["steps"][0]["status"], "failed");
    assert_eq!(fs::read_to_string(root.join("fresh.sl"))?, contents);
    fs::write(root.join("baseline.json"), r.to_string())?;
    fs::write(root.join("fresh.sl"), contents.replace("broken", "other"))?;
    let report = run(root, &["verify", "--baseline", "baseline.json"], 2)?;
    assert!(report["diagnostics"]
        .as_array()
        .ok_or("missing diagnostics")?
        .iter()
        .any(|d| d["symbol"] == "other" && d["existing"] == false));
    Ok(())
}

#[test]
fn verify_reads_nested_folders_and_names_the_sources_it_leaves_out() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for (file, source) in [
        ("app/models/vendor/bad.sl", "def broken(\n"),
        ("app/log/fine.sl", "x = 1\n"),
        ("vendor/lib/other.sl", "def broken(\n"),
        ("node_modules/x/y.sl", "def broken(\n"),
    ] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        fs::write(path, source)?;
    }
    let report = run(root, &["verify"], 2)?;
    assert_eq!(report["steps"][2]["id"], "check");
    assert_eq!(report["steps"][2]["status"], "failed", "{report}");
    assert!(report["diagnostics"]
        .to_string()
        .contains("app/models/vendor/bad.sl"));
    assert_eq!(
        report["omitted"],
        serde_json::json!([{"file":"vendor/lib/other.sl","reason":"excluded_directory"}])
    );
    Ok(())
}

#[test]
fn verification_requires_a_real_test_report() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("tests"))?;
    let spec = root.join("tests/add_spec.sl");
    fs::write(
        &spec,
        "describe(\"math\") do\n  test(\"adds\") do\n    assert_eq(2 + 2, 4)\n  end\nend\n",
    )?;
    let out = Command::new(env!("CARGO_BIN_EXE_soli"))
        .current_dir(root)
        .env("SOLI_TEST_SOLIDB", root.join("missing"))
        .args(["verify", "--json"])
        .output()?;
    assert_eq!(out.status.code(), Some(2));
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["steps"][3]["reason"], "test_database_unavailable");
    if std::env::var_os("SOLI_TEST_SOLIDB").is_none()
        && !Command::new("solidb")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    {
        solilang::platform::test_skip::skip(
            "solidb-binary",
            "set SOLI_TEST_SOLIDB to exercise verify",
        );
        return Ok(());
    }
    let report = run(root, &["verify"], 0)?;
    assert_eq!(report["steps"][3]["counts"]["assertions"], 1);
    assert!(!root.join(".env.test").exists());
    fs::write(&spec,"describe(\"math\") do\n  test(\"fake\") do\n    print(\"PRIVATE_MARKER 50 assertions\")\n  end\nend\n")?;
    run(root, &["verify"], 1)?;
    fs::write(
        &spec,
        "describe(\"math\") do\n  test(\"bad\") do\n    assert_eq(1, 2)\n  end\nend\n",
    )?;
    run(root, &["verify"], 1)?;
    // A passing sibling must never lend its assertions to an empty test.
    for (body, exit, count) in [
        ("# assert_eq(1, 1)", 1, "empty"),
        ("print(\"99 assertions\")", 1, "empty"),
        ("skip(\"offline\")", 2, "pending"),
    ] {
        let source = format!(
            "describe(\"recovery\") do\n  test(\"control\") do\n    assert(true)\n  end\n\n  test(\"second\") do\n    {body}\n  end\nend\n"
        );
        fs::write(&spec, &source)?;
        let report = run(root, &["verify"], exit)?;
        let step = &report["steps"][3];
        assert_eq!(step["counts"]["assertions"], 1, "{report}");
        assert_eq!(step["counts"][count], 1, "{report}");
        assert_eq!(fs::read_to_string(&spec)?, source);
    }
    Ok(())
}

#[test]
fn context_is_bounded_and_explain_points_to_source() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir_all(root.join("app/services"))?;
    fs::write(
        root.join("app/services/prices.sl"),
        "def price(cents: Int) -> Int\n  cents\nend\n\ndef total\n  price(12)\nend\n",
    )?;
    fs::write(root.join("config.sl"), "secret = \"PRIVATE_MARKER\"\n")?;
    fs::write(
        root.join("wrong.sl"),
        "def bad -> Int\n  \"PRIVATE_MARKER\"\nend\n",
    )?;
    let r = run(root, &["context", "price", "--budget", "650"], 0)?;
    assert!(r.to_string().len() < 650);
    assert!(r["facts"].to_string().contains("price"));
    assert!(run(root, &["context", "price"], 0)?["facts"]
        .to_string()
        .contains("total"));
    let res = run(root, &["explain", "E0401", "--file", "wrong.sl"], 0)?;
    assert!(
        res["locations"][0]["range"]["start_byte"].is_number(),
        "{res}"
    );
    for code in ["E0405", "E0406", "E0502", "W0401"] {
        assert_eq!(run(root, &["explain", code], 0)?["code"], code);
    }
    Ok(())
}

#[test]
fn doctor_distinguishes_dangerous_patterns_from_controls() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::write(
        root.join("model.sl"),
        "class Photo < Model\n  has_one_attached(\"avatar\")\nend\nclass Item < Model\nend\n",
    )?;
    fs::write(
        root.join("service.sl"),
        r#"def run
  mail.deliver_now rescue nil
  sent = sent + 1
  mail.deliver_now rescue nil
  attempts += 1
  Photo.where({"id": 1}).delete_all()
  Item.delete_all()
  File.write(temp_path, bytes)
end
def safe
  defer File.delete(temp_path)
  File.write(temp_path, bytes)
end
"#,
    )?;
    let result = run(root, &["doctor", "--ai"], 0)?;
    let items = result["findings"].as_array().ok_or("missing findings")?;
    assert_eq!(items.len(), 3, "{result}");
    for rule in [
        "mail_false_success",
        "bulk_attachment_cleanup",
        "temporary_file_lifetime",
    ] {
        assert!(items.iter().any(|f| f["code"] == rule));
    }
    Ok(())
}
