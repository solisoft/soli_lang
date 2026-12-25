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

fn git_in(root: &Path) -> impl Fn(&[&str]) -> Test + '_ {
    move |args: &[&str]| -> Test {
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
    }
}

#[test]
fn verify_tracks_index_renames_deletions_and_untracked_files() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = git_in(root);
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

#[test]
fn impact_traces_only_dependent_actions_without_running_routes() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for dir in ["app/models", "app/controllers", "config"] {
        fs::create_dir_all(root.join(dir))?;
    }
    fs::write(
        root.join("app/models/user.sl"),
        "class User < Model\n  has_many \"posts\"\nend\n",
    )?;
    fs::write(
        root.join("app/models/post.sl"),
        "class Post < Model\n  belongs_to \"user\"\nend\n",
    )?;
    fs::write(
        root.join("app/controllers/sessions_controller.sl"),
        "def create(req: Any) -> Any { return new User(); }\ndef index() { return 1; }\n",
    )?;
    fs::write(root.join("config/routes.sl"),
        "print(\"PRIVATE_MARKER\")\npost(\"/login/*provider\", \"sessions#create\")\nget(\"/other\", \"sessions#index\")\n")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(root, root.join("app/loop"))?;
    let args = ["impact", "./app/models/user.sl"];
    let report = run(root, &args, 0)?;
    #[cfg(unix)]
    assert_eq!(report["skipped_links"][0], "app/loop");
    assert_eq!(report, run(root, &args, 0)?);
    let deps = report["dependents"]
        .as_array()
        .ok_or("missing dependents")?;
    assert_eq!(deps.len(), 3, "{report}");
    assert!(deps
        .iter()
        .any(|d| d["symbol"] == "Post" && d["depth"] == 1));
    assert!(deps.iter().any(|d| d["name"] == "POST /login/*provider"
        && d["depth"] == 2
        && d["via"]["kind"] == "routes_to"));
    assert_eq!(
        run(root, &["impact", "../user.sl"], 2)?["reason"],
        "invalid_path"
    );
    assert_eq!(
        run(root, &["impact", "lib/missing.sl"], 2)?["reason"],
        "source_not_found"
    );
    fs::write(root.join("app/models/post.sl"), "class (")?;
    assert_eq!(
        run(root, &args, 2)?["parse_failures"][0],
        "app/models/post.sl"
    );
    Ok(())
}

#[test]
#[cfg(unix)]
fn impact_mcp_keeps_partial_results_when_parser_warns() -> Test {
    use std::{io::Write, process::Stdio};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("lib"))?;
    fs::write(root.join("lib/broken.sl"), "class (")?;
    fs::write(
        root.join("lib/customer.sl"),
        "class Customer < Model\nend\n",
    )?;
    fs::create_dir_all(root.join("app/controllers"))?;
    fs::create_dir(root.join("config"))?;
    fs::write(
        root.join("config/routes.sl"),
        r#"get("/customers", "customers#index")"#,
    )?;
    fs::write(
        root.join("app/controllers/customers_controller.sl"),
        "def index\n  Customer.first()\nend\n",
    )?;
    git_in(root)(&["init", "-q"])?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_soli"))
        .env("SOLI_NO_PIN", "1")
        .current_dir(root)
        .args(["agent", "--port", "1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let request = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"impact","arguments":{"file":"lib/broken.sl"}}});
    let changed = serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
        "params":{"name":"impact","arguments":{"changed":true}}});
    let inspect = serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
        "params":{"name":"inspect_app","arguments":{}}});
    let model = serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call",
        "params":{"name":"inspect_model","arguments":{"name":"Customer"}}});
    let route = serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call",
        "params":{"name":"inspect_route","arguments":{"method":"GET","path":"/customers"}}});
    let security = serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call",
        "params":{"name":"inspect_security","arguments":{}}});
    fs::create_dir_all(root.join("tests"))?;
    fs::write(
        root.join("tests/plan_spec.sl"),
        "print(\"PRIVATE_MARKER\")\n",
    )?;
    let plan = serde_json::json!({"jsonrpc":"2.0","id":8,"method":"tools/call",
        "params":{"name":"test_plan","arguments":{"explain":true,"base":"missing-ref"}}});
    let tests = serde_json::json!({"jsonrpc":"2.0","id":7,"method":"tools/call",
        "params":{"name":"inspect_tests","arguments":{}}});
    writeln!(
        child.stdin.take().ok_or("missing stdin")?,
        "{request}\n{changed}\n{inspect}\n{model}\n{route}\n{security}\n{tests}\n{plan}"
    )?;
    let output = child.wait_with_output()?;
    assert!(output.status.success());
    let replies = serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(replies.len(), 8);
    let plan: Value = serde_json::from_str(
        replies[7]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("missing test plan")?,
    )?;
    assert_eq!(plan["scope"], "test_plan");
    assert_eq!(plan["fallback_reason"], "missing_base");
    assert_eq!(plan["mode"], "full");
    assert_eq!(plan["test_files"][0], "tests/plan_spec.sl");
    let tests: Value = serde_json::from_str(
        replies[6]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("missing tests")?,
    )?;
    assert_eq!(tests["scope"], "tests");
    assert_eq!(tests["parse_failures"][0], "lib/broken.sl");
    assert!(tests.get("routes").is_none());
    let security: Value = serde_json::from_str(
        replies[5]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("missing security report")?,
    )?;
    assert_eq!(security["scope"], "security");
    assert_eq!(security["parse_failures"][0], "lib/broken.sl");
    assert!(security.get("routes").is_none());
    let route: Value = serde_json::from_str(
        replies[4]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("missing route report")?,
    )?;
    assert_eq!(route["route"]["handler"], "customers#index", "{route}");
    assert_eq!(route["parse_failures"][0], "lib/broken.sl");
    let model: Value = serde_json::from_str(
        replies[3]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("missing model report")?,
    )?;
    assert_eq!(model["model"]["name"], "Customer", "{model}");
    assert_eq!(model["parse_failures"][0], "lib/broken.sl");
    let inspection: Value = serde_json::from_str(
        replies[2]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("missing inspection")?,
    )?;
    assert_eq!(inspection["scope"], "summary");
    assert_eq!(inspection["parse_failures"][0], "lib/broken.sl");
    let changed: Value = serde_json::from_str(
        replies[1]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("missing changed report")?,
    )?;
    assert_eq!(changed["current"]["parse_failures"][0], "lib/broken.sl");
    let reply = &replies[0];
    let result = &reply["result"];
    assert_eq!(result["isError"], true, "{reply}");
    let report: Value = serde_json::from_str(
        result["content"][0]["text"]
            .as_str()
            .ok_or("missing text")?,
    )?;
    assert_eq!(report["parse_failures"][0], "lib/broken.sl");
    Ok(())
}

#[test]
fn impact_changed_recovers_deleted_dependencies_and_handles_base() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = git_in(root);
    git(&["init", "-q"])?;
    let args = ["impact", "--changed"];
    fs::create_dir_all(root.join("app/controllers"))?;
    fs::create_dir_all(root.join("app/models"))?;
    fs::create_dir(root.join("config"))?;
    fs::write(root.join("app/models/user.sl"), "class User < Model\nend\n")?;
    fs::write(
        root.join("app/controllers/sessions_controller.sl"),
        "def create(req: Any) -> Any { return new User(); }\n",
    )?;
    fs::write(
        root.join("config/routes.sl"),
        "post(\"/login\", \"sessions#create\")\n",
    )?;
    let initial = run(root, &args, 0)?;
    assert!(initial["previous"].is_null());
    assert_eq!(initial["current"]["routes"][0], "POST /login");
    git(&["add", "."])?;
    git(&["commit", "-qm", "initial"])?;
    assert_eq!(run(root, &args, 0)?["status"], "unchanged");
    git(&["mv", "app/models/user.sl", "app/models/user record.sl"])?;
    let rename = run(root, &args, 0)?;
    assert_eq!(rename["previous"]["sources"][0], "app/models/user.sl");
    assert_eq!(rename["current"]["sources"][0], "app/models/user record.sl");
    assert_eq!(rename["current"]["routes"][0], "POST /login");
    git(&["commit", "-qm", "rename"])?;
    fs::remove_file(root.join("app/models/user record.sl"))?;
    let deleted = run(root, &args, 0)?;
    assert_eq!(deleted["previous"]["routes"][0], "POST /login");
    assert_eq!(deleted["current"]["routes"], serde_json::json!([]));
    git(&["commit", "-qam", "remove"])?;
    let base = run(root, &["impact", "--changed", "--base", "HEAD~1"], 0)?;
    assert_eq!(base["previous"], deleted["previous"]);
    assert_eq!(base["changes"][0]["area"], "base");
    assert_eq!(
        run(root, &["impact", "--changed", "--base", "missing"], 2)?["reason"],
        "missing_base"
    );
    Ok(())
}

#[test]
fn impact_changed_follows_view_arguments_only_when_forwarded_to_render() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = git_in(root);
    git(&["init", "-q"])?;
    for dir in ["app/controllers", "app/views/docs", "config"] {
        fs::create_dir_all(root.join(dir))?;
    }
    fs::write(
        root.join("app/controllers/docs_controller.sl"),
        r#"
def show
  page("docs/guide", "Guide")
end
def other
  fixed("docs/guide")
end
def page(view, title)
  render(view, {"title": title})
end
def fixed(view)
  render("docs/other")
end
"#,
    )?;
    fs::write(
        root.join("config/routes.sl"),
        "get(\"/guide\", \"docs#show\")\nget(\"/other\", \"docs#other\")\n",
    )?;
    let view = root.join("app/views/docs/guide.html.slv");
    fs::write(&view, r#"<%- wrap(component("docs/entry", {})) %>"#)?;
    let entry = root.join("app/views/docs/entry.html.slv");
    fs::write(&entry, "before")?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "fixture"])?;
    fs::write(&entry, "after")?;
    let r = run(root, &["impact", "--changed"], 0)?;
    for key in ["previous", "current"] {
        assert_eq!(r[key]["routes"], serde_json::json!(["GET /guide"]), "{r}");
    }
    Ok(())
}

#[test]
fn inspect_app_maps_symbols_and_keeps_file_edges_self_contained() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    assert_eq!(
        run(root, &["inspect", "app"], 2)?["reason"],
        "no_project_sources"
    );
    for dir in [
        "app/controllers",
        "app/views/users",
        "app/models",
        "config",
        "lib",
    ] {
        fs::create_dir_all(root.join(dir))?;
    }
    fs::write(
        root.join("app/controllers/users_controller.sl"),
        r#"
def show
  let user = new User()
  render("users/show", {"user":user})
end
"#,
    )?;
    fs::write(
        root.join("app/models/user.sl"),
        "# PRIVATE_MARKER\nclass User < Model\nend\n",
    )?;
    fs::write(root.join("app/views/users/show.html.slv"), "PRIVATE_MARKER")?;
    fs::write(root.join("lib/unrelated.sl"), "def unrelated\n  42\nend\n")?;
    fs::write(
        root.join("config/routes.sl"),
        "print(\"PRIVATE_MARKER\")\nget(\"/users/:id\", \"users#show\")\n",
    )?;
    let app = run(root, &["inspect", "app"], 0)?;
    let isolated = Command::new(env!("CARGO_BIN_EXE_soli"))
        .env("SOLI_NO_PIN", "1")
        .env("TMPDIR", root.join("missing"))
        .current_dir(root)
        .args(["inspect", "app", "--json"])
        .output()?;
    assert!(isolated.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&isolated.stdout)?, app);
    assert_eq!(app, run(root, &["inspect", "app"], 0)?);
    let summary = run(root, &["inspect", "app", "--summary"], 0)?;
    assert!(summary.get("nodes").is_none());
    assert_eq!(app["summary"], summary["summary"]);
    assert_eq!(app["summary"]["files"], 5);
    for kind in ["model", "view", "route", "collection"] {
        assert_eq!(app["summary"]["nodes_by_kind"][kind], 1, "{app}");
    }
    for role in ["model", "controller", "view"] {
        assert_eq!(app["summary"]["files_by_role"][role], 1);
    }
    let file = run(
        root,
        &[
            "inspect",
            "app",
            "--file",
            "./app/controllers/users_controller.sl",
        ],
        0,
    )?;
    let nodes = file["nodes"].as_array().ok_or("missing nodes")?;
    let edges = file["edges"].as_array().ok_or("missing edges")?;
    assert!(!nodes.iter().any(|n| n["file"] == "lib/unrelated.sl"));
    assert!(nodes
        .iter()
        .any(|n| n["name"] == "GET /users/:id" && n["qualified_name"] == "users#show"));
    for kind in ["routes_to", "renders", "instantiates"] {
        assert!(edges.iter().any(|e| e["edge_kind"] == kind), "{file}");
    }
    for edge in edges {
        for end in ["from", "to"] {
            assert!(nodes.iter().any(|n| n["key"] == edge[end]));
        }
    }
    assert_eq!(
        run(root, &["inspect", "app", "--file", "../user.sl"], 2)?["reason"],
        "invalid_path"
    );
    fs::write(root.join("lib/broken.sl"), "class (")?;
    let partial = run(root, &["inspect", "app"], 2)?;
    assert_eq!(partial["parse_failures"][0], "lib/broken.sl");
    assert_eq!(partial["summary"]["nodes_by_kind"]["route"], 1);
    Ok(())
}

#[test]
fn inspect_model_separates_declared_and_inferred_fields_and_scopes_routes() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for dir in ["app/controllers", "app/models", "config"] {
        fs::create_dir_all(root.join(dir))?;
    }
    fs::write(
        root.join("app/models/account.sl"),
        r#"
class User < Model
  email: String = "PRIVATE_MARKER"
  validates("email", {"presence": true, "format": "PRIVATE_MARKER"})
  validates(:slug, uniqueness: true)
  belongs_to("author", {"class_name":"Person","foreign_key":"author_id"})
  has_many(:posts)
  belongs_to("subject", polymorphic: true)
  before_save(:normalize)
  def normalize
    this.role = "PRIVATE_MARKER"
  end
  def sync(other)
    this.update({"token": "PRIVATE_MARKER"})
    this.save({"synced": true})
    other.update({"unrelated": "PRIVATE_MARKER"})
  end
end
class Person < Model
end
class Unrelated
end
"#,
    )?;
    fs::write(
        root.join("app/controllers/users_controller.sl"),
        r#"
def show
  new User()
end
def other
  new Unrelated()
end
"#,
    )?;
    fs::write(
        root.join("config/routes.sl"),
        "get(\"/user\", \"users#show\")\nget(\"/other\", \"users#other\")\n",
    )?;
    let args = ["inspect", "model", "User"];
    let result = run(root, &args, 0)?;
    assert_eq!(result, run(root, &args, 0)?);
    let model = &result["model"];
    assert_eq!(model["collection"], "users", "{result}");
    assert_eq!(model["attributes"]["email"]["type"], "String");
    assert_eq!(model["attributes"]["slug"]["evidence"], "validated");
    assert_eq!(model["attributes"]["role"]["evidence"], "assigned");
    assert_eq!(model["attributes"]["token"]["evidence"], "assigned");
    assert_eq!(model["attributes"]["synced"]["evidence"], "assigned");
    assert!(model["attributes"].get("unrelated").is_none());
    assert_eq!(
        model["validations"][0]["rules"],
        serde_json::json!(["format", "presence"])
    );
    assert_eq!(model["validations"][1]["rules"][0], "uniqueness");
    assert_eq!(model["callbacks"][0]["method"], "normalize");
    assert_eq!(model["associations"][0]["target"], "Person");
    assert_eq!(model["associations"][1]["target"], "Post");
    assert!(model["associations"][2]["target"].is_null());
    assert_eq!(result["routes"], serde_json::json!(["GET /user"]));
    assert!(result["dependencies"]
        .as_array()
        .ok_or("dependencies")?
        .iter()
        .any(|e| e["kind"] == "relates" && e["target"] == "Person"));
    assert_eq!(
        run(root, &["inspect", "model", "Unrelated"], 2)?["reason"],
        "not_a_model"
    );
    assert_eq!(
        run(root, &["inspect", "model", "Unknown"], 2)?["reason"],
        "model_not_found"
    );
    fs::write(
        root.join("app/models/duplicate.sl"),
        "class User < Model\nend\n",
    )?;
    assert_eq!(run(root, &args, 2)?["reason"], "ambiguous_model");
    Ok(())
}

#[test]
fn inspect_route_follows_calls_and_stops_at_redirects() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for dir in ["app/controllers", "app/views/users", "app/models", "config"] {
        fs::create_dir_all(root.join(dir))?;
    }
    fs::write(
        root.join("app/models/user.sl"),
        r#"
class User < Model
  has_many(:posts)
  static def fetch
    User.find("PRIVATE_MARKER")
  end
end
class Post < Model
end
"#,
    )?;
    fs::write(
        root.join("app/controllers/users_controller.sl"),
        r#"
def show
  User.fetch()
  render("users/show")
end
def remove
  User.delete("PRIVATE_MARKER")
  redirect("/posts")
end
def posts
  Post.first()
end
"#,
    )?;
    fs::write(
        root.join("app/views/users/show.html.slv"),
        r#"<%- partial("users/card") %>"#,
    )?;
    fs::write(
        root.join("app/views/users/_card.html.slv"),
        "PRIVATE_MARKER",
    )?;
    let routes = root.join("config/routes.sl");
    fs::write(
        &routes,
        r#"print("PRIVATE_MARKER")
get("/users/:id", "users#show")
delete("/users/:id", "users#remove")
get("/posts", "users#posts")
get("/broken", "users#missing")
"#,
    )?;
    let args = ["inspect", "route", "get", "/users/:id"];
    let show = run(root, &args, 0)?;
    assert_eq!(show, run(root, &args, 0)?);
    assert_eq!(show["route"]["line"], 2);
    assert_eq!(show["action"]["symbol"], "users#show");
    assert_eq!(show["models"], serde_json::json!(["User"]), "{show}");
    assert_eq!(
        show["views"],
        serde_json::json!(["users/_card", "users/show"])
    );
    assert_eq!(show["reads"], serde_json::json!(["users"]));
    assert_eq!(show["writes"], serde_json::json!([]));
    let delete = run(root, &["inspect", "route", "DELETE", "/users/:id"], 0)?;
    assert_eq!(delete["writes"], serde_json::json!(["users"]));
    assert_eq!(delete["reads"], serde_json::json!([]));
    assert_eq!(delete["redirects"], serde_json::json!(["GET /posts"]));
    assert_eq!(
        run(root, &["inspect", "route", "GET", "/broken"], 2)?["reason"],
        "unresolved_action"
    );
    assert_eq!(
        run(root, &["inspect", "route", "GET", "/users/1"], 2)?["reason"],
        "route_not_found"
    );
    fs::write(
        routes,
        "get(\"/users/:id\", \"users#show\")\nget(\"/users/:id\", \"users#posts\")\n",
    )?;
    assert_eq!(run(root, &args, 2)?["reason"], "ambiguous_route");
    Ok(())
}

#[test]
fn inspect_route_supports_controller_class_keys_in_nested_directories() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir_all(root.join("app/controllers/api"))?;
    fs::create_dir(root.join("config"))?;
    fs::write(
        root.join("app/controllers/api/wiki_controller.sl"),
        "class ApiWikiController < ApiBaseController\n  def index\n    42\n  end\nend\n",
    )?;
    fs::write(
        root.join("app/controllers/api/base_controller.sl"),
        "class ApiBaseController < Controller\n  def inherited\n    42\n  end\nend\n",
    )?;
    fs::write(
        root.join("app/controllers/api/plain_controller.sl"),
        "def index\n  42\nend\n",
    )?;
    fs::write(
        root.join("config/routes.sl"),
        r#"get("/wiki", "api_wiki#index")
get("/api/wiki", "api/wiki#index")
get("/inherited", "api_wiki#inherited")
get("/plain", "api_plain#index")"#,
    )?;
    let parent = run(root, &["inspect", "route", "GET", "/inherited"], 0)?;
    assert_eq!(parent["action"]["symbol"], "ApiBaseController#inherited");
    for path in ["/wiki", "/api/wiki"] {
        let report = run(root, &["inspect", "route", "GET", path], 0)?;
        assert_eq!(report["action"]["symbol"], "ApiWikiController#index");
    }
    assert_eq!(
        run(root, &["inspect", "route", "GET", "/plain"], 2)?["reason"],
        "unresolved_action"
    );
    Ok(())
}

#[test]
fn inspect_security_collects_declarations_without_executing_application_code() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for dir in [
        "app/controllers",
        "app/models",
        "app/policies",
        "app/middleware",
        "config",
    ] {
        fs::create_dir_all(root.join(dir))?;
    }
    fs::write(
        root.join("config/routes.sl"),
        r#"print("PRIVATE_MARKER")
middleware("authenticate", -> {
  middleware(["audit"], -> {
    get("/invoices/:id", "invoices#show")
  })
})
get("/public", "invoices#public_page")
"#,
    )?;
    fs::write(
        root.join("app/middleware/session.sl"),
        r#"# scope_only: true
def authenticate(req)
  req
end
# global_only: true
def load_current_user(req)
  req
end
"#,
    )?;
    fs::write(
        root.join("app/policies/invoice_policy.sl"),
        r#"class InvoicePolicy < Policy
  def show?
    true
  end
end
"#,
    )?;
    fs::write(
        root.join("app/models/invoice.sl"),
        r#"class Invoice < Model
  encrypts(:iban, "tax_code")
  static def audit_redacted
    ["note"]
  end
end
"#,
    )?;
    fs::write(
        root.join("app/controllers/invoices_controller.sl"),
        r#"class InvoicesController < Controller
  static {
    this.before_action = fn(req) { req }
    this.before_action(:show) = fn(req) {
      forbidden("PRIVATE_MARKER") unless signed_in?()
      req
    }
  }
  def show
    invoice = Invoice.find("PRIVATE_MARKER")
    authorize(invoice)
    invoice
  end
  def public_page
    # authorize(record)
    "authorize(PRIVATE_MARKER)"
  end
end
"#,
    )?;
    let args = ["inspect", "security"];
    let result = run(root, &args, 0)?;
    assert_eq!(result, run(root, &args, 0)?);
    let summary = run(root, &["inspect", "security", "--summary"], 0)?;
    assert_eq!(summary["summary"], result["summary"]);
    assert!(summary.get("routes").is_none());
    assert_eq!(result["middleware"][0]["scope_only"], true);
    assert_eq!(result["middleware"][1]["global_only"], true);
    assert_eq!(result["policies"][0]["predicates"][0], "show?");
    assert_eq!(
        result["before_actions"][0]["actions"],
        serde_json::json!([]),
        "{result}"
    );
    assert_eq!(result["before_actions"][1]["actions"][0], "show");
    assert_eq!(
        result["before_actions"][1]["helper_calls"]
            .as_array()
            .ok_or("missing calls")?
            .len(),
        2
    );
    let fields = &result["model_protections"]["Invoice"];
    assert_eq!(fields["encrypts"], serde_json::json!(["iban", "tax_code"]));
    assert_eq!(fields["audit_redacted"][0], "note");
    let show = &result["routes"][0];
    assert_eq!(
        show["scoped_middleware"],
        serde_json::json!(["audit", "authenticate"]),
        "{result}"
    );
    assert_eq!(show["helper_calls"][0]["helper"], "authorize");
    assert_eq!(show["protected_collection_reads"][0], "invoices");
    assert_eq!(result["routes"][1]["helper_calls"], serde_json::json!([]));
    assert_eq!(
        result["routes"][1]["scoped_middleware"],
        serde_json::json!([])
    );
    assert_eq!(result["summary"]["helper_calls"], 3);
    assert_eq!(show["action_resolved"], true);
    fs::write(
        root.join("config/routes.sl"),
        r#"get("/repeat","invoices#show")
get("/repeat","invoices#public_page")
middleware(dynamic_name(), -> {
  get("/third","invoices#public_page")
})
"#,
    )?;
    let duplicate = run(root, &args, 2)?;
    assert_eq!(duplicate["ambiguous_routes"][0], "GET /repeat");
    assert_eq!(duplicate["dynamic_middleware_lines"][0], 3);
    assert_eq!(
        duplicate["routes"]
            .as_array()
            .ok_or("missing routes")?
            .len(),
        1
    );
    assert_eq!(duplicate["routes"][0]["route"], "GET /third");
    Ok(())
}

#[test]
fn inspect_tests_maps_static_references_and_changes() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for dir in [
        "app/features/shop",
        "app/controllers",
        "app/models",
        "tests",
        "config",
    ] {
        fs::create_dir_all(root.join(dir))?;
    }
    fs::write(
        root.join("config/routes.sl"),
        r#"get("/orders/:id","orders#show")
post("/orders","orders#create")
get("/orders/new","orders#form")
"#,
    )?;
    fs::write(
        root.join("app/controllers/orders_controller.sl"),
        "def show(req)\n  req\nend\n",
    )?;
    fs::write(
        root.join("app/models/order.sl"),
        "class Order < Model\nend\n",
    )?;
    fs::write(
        root.join("tests/orders.sl"),
        r#"test("PRIVATE_MARKER") do
  get("/orders/123?token=PRIVATE_MARKER")
  get("/orders/new")
  get(url)
  get("/orders/" + order.id)
  get("/orders/prefix-" + order.id)
  Order.find("PRIVATE_MARKER")
  # post("/orders")
end
"#,
    )?;
    fs::write(root.join("app/features/shop/shop_spec.sl"), "Order.all()\n")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink("orders.sl", root.join("tests/link.sl"))?;
    let args = ["inspect", "tests"];
    let result = run(root, &args, 0)?;
    assert_eq!(result, run(root, &args, 0)?);
    #[cfg(unix)]
    assert_eq!(result["skipped_links"][0], "tests/link.sl");
    assert_eq!(result["summary"]["test_files"], 2);
    assert_eq!(result["summary"]["ambiguous_requests"], 1);
    assert_eq!(result["summary"]["dynamic_requests"], 3);
    assert_eq!(result["summary"]["inferred_requests"], 1);
    assert_eq!(
        result["routes"]["GET /orders/:id"][1]["kind"],
        "inferred_path"
    );
    assert_eq!(result["summary"]["routes_without_match"], 2);
    assert_eq!(result["routes"]["GET /orders/:id"][0]["line"], 2);
    let files = serde_json::json!(["app/features/shop/shop_spec.sl", "tests/orders.sl"]);
    assert_eq!(
        run(root, &["inspect", "tests", "model", "Order"], 0)?["test_files"],
        files
    );
    assert_eq!(
        run(
            root,
            &["inspect", "tests", "route", "get", "/orders/:id"],
            0
        )?["test_files"],
        serde_json::json!(["tests/orders.sl"])
    );
    assert_eq!(
        run(
            root,
            &["inspect", "tests", "--file", "app/models/order.sl"],
            0
        )?["test_files"],
        files
    );
    let git = git_in(root);
    git(&["init", "-q"])?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "fixture"])?;
    fs::write(
        root.join("app/models/order.sl"),
        "class Order < Model\nend\n# changed\n",
    )?;
    assert_eq!(
        run(root, &["inspect", "tests", "--changed"], 0)?["test_files"],
        files
    );
    fs::write(root.join("tests/new.sl"), "assert(true)\n")?;
    assert_eq!(
        run(root, &["inspect", "tests", "--changed"], 0)?["test_files"][1],
        "tests/new.sl"
    );
    fs::write(root.join("tests/broken.sl"), "def (")?;
    assert_eq!(run(root, &args, 2)?["parse_failures"][0], "tests/broken.sl");
    Ok(())
}

#[test]
fn affected_executes_selected_specs_and_falls_back_for_partial_changes() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir_all(root.join("tests"))?;
    fs::create_dir_all(root.join("app/models"))?;
    fs::create_dir_all(root.join("lib"))?;
    fs::write(
        root.join(".env.test"),
        "SOLIDB_HOST=http://127.0.0.1:1\nSOLIDB_DATABASE=affected_test\n",
    )?;
    let model = root.join("app/models/order.sl");
    let source = "class Order < Model\n  static def price\n    42\n  end\nend\n";
    fs::write(&model, source)?;
    fs::write(
        root.join("tests/price_spec.sl"),
        "describe(\"orders\") do\n  test(\"price\") do\n    assert_eq(Order.price, 42)\n  end\nend\n",
    )?;
    fs::write(
        root.join("tests/other_spec.sl"),
        "describe(\"orders\") do\n  test(\"unrelated\") do\n    assert_eq(1, 2)\n  end\nend\n",
    )?;
    let check = |args: &[&str], code: i32, expected: &str| -> Test {
        let output = Command::new(env!("CARGO_BIN_EXE_soli"))
            .current_dir(root)
            .env("SOLI_NO_PIN", "1")
            .env_remove("SOLI_TEST_SOLIDB_HOST")
            .env_remove("SOLI_REQUIRE_DB")
            .env_remove("SOLI_REQUIRE")
            .env(
                "GIT_CEILING_DIRECTORIES",
                root.parent().ok_or("missing parent")?,
            )
            .args(["test", "--affected", "--no-coverage", "--jobs", "1"])
            .args(args)
            .output()?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.status.code(), Some(code), "{text}");
        assert!(text.contains(expected), "{text}");
        Ok(())
    };
    check(&["tests"], 64, "--affected cannot")?;
    check(&[], 1, "full suite (git_unavailable)")?;
    let git = git_in(root);
    git(&["init", "-q"])?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "fixture"])?;
    check(&[], 1, "full suite (no_changes)")?;
    fs::write(&model, format!("{source}# changed\n"))?;
    git(&["add", "app/models/order.sl"])?;
    check(&["--strict"], 0, "selected 1 of 2")?;
    check(
        &["--explain"],
        0,
        "app/models/order.sl -> model Order -> tests/price_spec.sl:3 (model_member)",
    )?;
    fs::write(&model, source.replace("42", "43"))?;
    check(&[], 1, "selected 1 of 2")?;
    fs::write(&model, format!("{source}# changed\n"))?;
    fs::write(root.join("lib/unmapped.sl"), "def unmapped\n  1\nend\n")?;
    check(&[], 1, "full suite (unmatched_source)")?;
    check(&["--explain"], 1, "unmatched_source in lib/unmapped.sl")?;
    fs::remove_file(root.join("lib/unmapped.sl"))?;
    fs::write(
        root.join("tests/new_spec.sl"),
        "describe(\"orders\") do\n  test(\"added\") do\n    assert(true)\n  end\nend\n",
    )?;
    check(&[], 0, "selected 2 of 3")?;
    check(&["--explain"], 0, "tests/new_spec.sl (changed spec)")?;
    fs::remove_file(root.join("tests/price_spec.sl"))?;
    check(&[], 1, "full suite (unsupported_git_change)")?;
    Ok(())
}

#[test]
fn affected_explains_the_path_from_service_to_request_spec() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for dir in [
        "app/controllers",
        "app/views",
        "app/services",
        "tests",
        "config",
    ] {
        fs::create_dir_all(root.join(dir))?;
    }
    fs::write(root.join(".env.test"),"SOLI_DB_ADAPTER=sqlite\nDATABASE_URL=sqlite://test.sqlite3\nSOLIDB_HOST=http://127.0.0.1:1\nSOLIDB_DATABASE=affected_test\n")?;
    fs::write(
        root.join("soli.toml"),
        "[package]\nname = \"example\"\nversion = \"0.1.0\"\n",
    )?;
    fs::write(
        root.join("config/routes.sl"),
        "get(\"/\", \"home#index\")\n",
    )?;
    fs::write(
        root.join("app/controllers/home_controller.sl"),
        r#"class HomeController < Controller
  # GET /
  def index
    render_json({"ok": greeting()})
  end
end
"#,
    )?;
    let helper = root.join("app/services/greeting.sl");
    fs::write(&helper, "def greeting\n  false\nend\n")?;
    fs::write(
        root.join("tests/home_spec.sl"),
        r#"describe("home") do
  test("opens") do
    assert_eq(res_status(get("/")), 200)
  end
end
"#,
    )?;
    let git = git_in(root);
    git(&["init", "-q"])?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "fixture"])?;
    fs::write(&helper, "def greeting\n  true\nend\n")?;
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_soli"))
            .current_dir(root)
            .env("SOLI_NO_PIN", "1")
            .env_remove("SOLI_TEST_SOLIDB_HOST")
            .env_remove("SOLI_REQUIRE_DB")
            .env_remove("SOLI_REQUIRE")
            .args(["test", "--no-coverage", "--explain"])
            .args(args)
            .output()
    };
    assert_eq!(invoke(&[])?.status.code(), Some(64));
    let out = invoke(&["--affected", "--strict"])?;
    let err = String::from_utf8(out.stderr)?;
    assert!(
        out.status.success(),
        "{err} {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let chain="app/services/greeting.sl:1 (greeting) -> app/controllers/home_controller.sl:3 (HomeController#index) -> GET / -> tests/home_spec.sl:3 (literal_path)";
    assert!(err.contains(chain), "{err}");
    assert!(!String::from_utf8(out.stdout)?.contains(chain));
    Ok(())
}

/// A route or a model that matched one spec used to hide the others: the ones
/// that call the changed code themselves, or whose path is not a literal.
#[test]
fn affected_keeps_every_spec_that_can_reach_the_change() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for dir in ["app/controllers", "lib", "tests/support", "config"] {
        fs::create_dir_all(root.join(dir))?;
    }
    let routes = "get(\"/\", \"home#index\")\nmiddleware(\"auth\", -> {\n  \
                  get(\"/about\", \"home#about\", name: \"about\")\n})\n";
    fs::write(root.join("config/routes.sl"), routes)?;
    fs::write(
        root.join("app/controllers/home_controller.sl"),
        "class HomeController < Controller\n  # GET /\n  def index\n    \
         render_json({\"total\": Pricing.new.total})\n  end\n\n  # GET /about\n  \
         def about\n    render_json({})\n  end\nend\n",
    )?;
    let pricing = root.join("lib/pricing.sl");
    let source = "class Pricing\n  def total\n    42\n  end\nend\n";
    fs::write(&pricing, source)?;
    let spec = |name: &str, body: &str| {
        fs::write(
            root.join(format!("tests/{name}_spec.sl")),
            format!("describe(\"{name}\") do\n  test(\"works\") do\n    {body}\n  end\nend\n"),
        )
    };
    spec("home", "get(\"/\")")?;
    spec("direct", "assert_eq(Pricing.new.total, 42)")?;
    spec("named", "get(about_path())")?;
    spec("built", "get(\"/#{section}\")")?;
    spec("verb", "request(\"GET\", \"/\")")?;
    spec("about", "get(\"/about\")")?;
    spec("other", "assert(true)")?;
    let git = git_in(root);
    git(&["init", "-q"])?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "fixture"])?;
    fs::write(&pricing, source.replace("42", "43"))?;
    let args = ["test", "--affected", "--dry-run", "--explain"];
    let plan = run(root, &args, 0)?;
    assert_eq!(
        plan["test_files"],
        serde_json::json!([
            "tests/built_spec.sl",
            "tests/direct_spec.sl",
            "tests/home_spec.sl",
            "tests/named_spec.sl",
            "tests/verb_spec.sl"
        ]),
        "{plan:#}"
    );
    assert_eq!(
        plan["reasons"]["tests/direct_spec.sl"][0],
        "lib/pricing.sl -> Pricing -> tests/direct_spec.sl:3 (name_reference)"
    );
    assert_eq!(
        plan["reasons"]["tests/named_spec.sl"][0],
        "lib/pricing.sl -> a request -> tests/named_spec.sl:3 (unresolved_path)"
    );

    // Which specs a support file serves is not known.
    let support = root.join("tests/support/prices.sl");
    fs::write(&support, "def a_price\n  Pricing.new.total\nend\n")?;
    git(&["add", "tests/support"])?;
    git(&["commit", "-qm", "support"])?;
    let plan = run(root, &args, 0)?;
    assert_eq!(plan["fallback_reason"], "test_support_file", "{plan:#}");
    fs::remove_file(&support)?;
    git(&["add", "tests/support"])?;
    git(&["commit", "-qm", "no support"])?;

    // Routes the graph does not have: any spec may reach the change by one.
    for more in [
        "resources(\"posts\")\n",
        "namespace(\"api\", -> {\n  get(\"/total\", \"home#index\")\n})\n",
        "for path in [\"/a\"]\n  get(path, \"home#index\")\nend\n",
    ] {
        fs::write(root.join("config/routes.sl"), format!("{routes}{more}"))?;
        git(&["add", "config"])?;
        git(&["commit", "-qm", "routes"])?;
        let plan = run(root, &args, 0)?;
        assert_eq!(
            plan["fallback_reason"], "incomplete_routes",
            "{more}{plan:#}"
        );
        assert_eq!(plan["summary"]["selected_files"], 7);
    }
    Ok(())
}

#[test]
fn affected_dry_run_previews_without_project_boot_or_test_execution() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let args = ["test", "--affected", "--dry-run", "--explain"];
    assert_eq!(run(root, &args, 2)?["reason"], "missing_test_path");
    for dir in ["tests/browser", "app/models", "app/features/shop"] {
        fs::create_dir_all(root.join(dir))?;
    }
    let spec="describe(\"PRIVATE_MARKER\") do\n  test(\"price\") do\n    assert_eq(Order.price, 42)\n  end\nend\n";
    fs::write(root.join("tests/order_spec.sl"), spec)?;
    fs::write(
        root.join("tests/browser/page_spec.sl"),
        "print(\"PRIVATE_MARKER\")\n",
    )?;
    fs::write(
        root.join("app/features/shop/other_spec.sl"),
        "File.write(\"EXECUTED\", \"PRIVATE_MARKER\")\n",
    )?;
    let model = root.join("app/models/order.sl");
    fs::write(&model, "class Order < Model\nend\n")?;
    let git = git_in(root);
    git(&["init", "-q"])?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "fixture"])?;
    let full = run(root, &args, 0)?;
    assert_eq!(full["mode"], "full");
    assert_eq!(full["fallback_reason"], "no_changes");
    assert_eq!(
        full["test_files"],
        serde_json::json!(["app/features/shop/other_spec.sl", "tests/order_spec.sl"])
    );
    assert_eq!(full["summary"]["browser_specs_skipped"], 1);
    fs::write(&model, "class Order < Model\nend\n# changed\n")?;
    let plan = run(root, &args, 0)?;
    assert_eq!(plan, run(root, &args, 0)?);
    assert_eq!(plan["mode"], "affected");
    assert_eq!(plan["dry_run"], true);
    assert_eq!(
        plan["test_files"],
        serde_json::json!(["tests/order_spec.sl"])
    );
    assert_eq!(
        plan["reasons"]["tests/order_spec.sl"][0],
        "app/models/order.sl -> model Order -> tests/order_spec.sl:3 (model_member)"
    );
    let coverage = run(
        root,
        &["test", "--affected", "--dry-run", "--coverage-min", "70"],
        0,
    )?;
    assert_eq!(coverage["fallback_reason"], "coverage_min");
    fs::write(root.join("tests/browser/page_spec.sl"), spec)?;
    assert_eq!(
        run(root, &args, 0)?["fallback_reason"],
        "selection_unavailable"
    );
    let browser = run(root, &["test", "--dry-run", "--affected", "--browser"], 0)?;
    assert_eq!(browser["mode"], "affected");
    assert_eq!(browser["summary"]["selected_files"], 2);
    assert_eq!(browser["reasons"], serde_json::json!({}));
    assert!(!root.join("EXECUTED").exists());
    assert!(!root.join(".env.test").exists());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root, root.join("tests/loop"))?;
        assert_eq!(run(root, &args, 2)?["reason"], "linked_test_path");
    }
    Ok(())
}

#[test]
fn affected_base_combines_branch_and_local_changes_from_the_merge_base() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = git_in(root);
    git(&["init", "-q", "-b", "main"])?;
    fs::create_dir_all(root.join("tests"))?;
    fs::create_dir_all(root.join("app/models"))?;
    fs::write(
        root.join(".env.test"),
        "SOLIDB_HOST=http://127.0.0.1:1\nSOLIDB_DATABASE=affected_test\n",
    )?;
    let model = root.join("app/models/order.sl");
    fs::write(
        &model,
        "class Order < Model\n  static def price\n    41\n  end\nend\n",
    )?;
    fs::write(root.join("tests/order_spec.sl"),"describe(\"orders\") do\n  test(\"price\") do\n    assert_eq(Order.price, 42)\n  end\nend\n")?;
    let passing = "describe(\"orders\") do\n  test(\"added\") do\n    assert(true)\n  end\nend\n";
    for file in ["staged", "unstaged"] {
        fs::write(root.join(format!("tests/{file}_spec.sl")), passing)?;
    }
    fs::write(
        root.join("tests/other_spec.sl"),
        "describe(\"orders\") do\n  test(\"unrelated\") do\n    assert_eq(1, 2)\n  end\nend\n",
    )?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "common"])?;
    let common = String::from_utf8(
        Command::new("git")
            .current_dir(root)
            .args(["rev-parse", "HEAD"])
            .output()?
            .stdout,
    )?;
    git(&["branch", "topic"])?;
    fs::write(root.join("main_only.txt"), "unrelated")?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "advance main"])?;
    git(&["checkout", "-q", "topic"])?;
    fs::write(
        &model,
        "class Order < Model\n  static def price\n    42\n  end\nend\n",
    )?;
    git(&["commit", "-qam", "change price"])?;
    let args = [
        "test",
        "--affected",
        "--base",
        "main",
        "--dry-run",
        "--explain",
    ];
    let plan = run(root, &args, 0)?;
    assert_eq!(plan["base"], "main");
    assert_eq!(plan["revision"], common.trim());
    assert_eq!(
        plan["test_files"],
        serde_json::json!(["tests/order_spec.sl"])
    );
    assert_eq!(
        run(root, &["test", "--affected", "--dry-run"], 0)?["fallback_reason"],
        "no_changes"
    );
    let inspect = run(
        root,
        &["inspect", "tests", "--changed", "--base", "main"],
        0,
    )?;
    assert_eq!(inspect["test_files"], plan["test_files"]);
    assert_eq!(inspect["revision"], plan["revision"]);
    fs::write(
        root.join("tests/staged_spec.sl"),
        format!("{passing}# staged\n"),
    )?;
    git(&["add", "tests/staged_spec.sl"])?;
    fs::write(
        root.join("tests/unstaged_spec.sl"),
        format!("{passing}# unstaged\n"),
    )?;
    fs::write(root.join("tests/new_spec.sl"), passing)?;
    let combined = run(root, &args, 0)?;
    assert_eq!(
        combined["test_files"],
        serde_json::json!([
            "tests/new_spec.sl",
            "tests/order_spec.sl",
            "tests/staged_spec.sl",
            "tests/unstaged_spec.sl"
        ])
    );
    let missing = run(
        root,
        &["test", "--affected", "--base=missing-ref", "--dry-run"],
        0,
    )?;
    assert_eq!(missing["fallback_reason"], "missing_base");
    assert_eq!(missing["summary"]["selected_files"], 5);
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_soli"))
            .current_dir(root)
            .env("SOLI_NO_PIN", "1")
            .env_remove("SOLI_TEST_SOLIDB_HOST")
            .env_remove("SOLI_REQUIRE_DB")
            .env_remove("SOLI_REQUIRE")
            .args(["test", "--no-coverage", "--jobs", "1"])
            .args(args)
            .output()
    };
    for invalid in [
        vec!["--base", "main"],
        vec!["--affected", "--base"],
        vec!["--affected", "--base", "--json"],
        vec!["--affected", "--base=main", "--base", "topic"],
    ] {
        assert_eq!(invoke(&invalid)?.status.code(), Some(64));
    }
    let out = invoke(&["--affected", "--base=main", "--explain", "--strict"])?;
    let err = String::from_utf8(out.stderr)?;
    assert!(
        out.status.success(),
        "{err} {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        err.contains("selected 4 of 5") && err.contains(common.trim()),
        "{err}"
    );
    Ok(())
}

#[test]
fn ci_runs_all_checks_and_only_the_planned_specs_in_a_disposable_copy() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = git_in(root);
    git(&["init", "-q", "-b", "main"])?;
    fs::create_dir_all(root.join("tests/unit"))?;
    let selected = root.join("tests/unit/add_spec.sl");
    let other = root.join("tests/other_spec.sl");
    let passing =
        "describe(\"math\") do\n  test(\"adds\") do\n    assert_eq(2 + 2, 4)\n  end\nend\n";
    fs::write(&selected, passing)?;
    fs::write(
        &other,
        "describe(\"other\") do\n  test(\"fails\") do\n    assert_eq(1, 2)\n  end\nend\n",
    )?;
    fs::write(root.join(".env.test"), "SECRET=PRIVATE_MARKER\n")?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "fixture"])?;
    git(&["checkout", "-qb", "topic"])?;
    fs::write(&selected, passing.replace("2 + 2, 4", "2 + 3, 5"))?;
    git(&["commit", "-qam", "update addition"])?;
    let args = ["ci", "--base", "main"];
    let out = Command::new(env!("CARGO_BIN_EXE_soli"))
        .current_dir(root)
        .env("SOLI_NO_PIN", "1")
        .env("SOLI_TEST_SOLIDB", root.join("missing"))
        .args(args)
        .arg("--json")
        .output()?;
    assert_eq!(out.status.code(), Some(2));
    let missing: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(missing["steps"][3]["reason"], "test_database_unavailable");
    assert_eq!(missing["selection"], "affected");
    assert_eq!(
        missing["test_plan"]["test_files"],
        serde_json::json!(["tests/unit/add_spec.sl"])
    );
    assert_eq!(
        run(root, &["ci", "--base", "--changed"], 2)?["reason"],
        "invalid_arguments"
    );
    if std::env::var_os("SOLI_TEST_SOLIDB").is_none()
        && !Command::new("solidb")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    {
        solilang::platform::test_skip::skip("solidb-binary", "set SOLI_TEST_SOLIDB to exercise ci");
        return Ok(());
    }
    let report = run(root, &["ci", "--base", "main", "--report-dir", "tmp/ci"], 0)?;
    let cases = fs::read_to_string(root.join("tmp/ci/junit.xml"))?;
    assert!(cases.contains("adds") && !cases.contains("fails"));
    assert!(report["steps"][3]["counts"].get("cases").is_none());
    assert_eq!(report["scope"], "ci");
    assert_eq!(report["status"], "verified");
    for (i, id) in ["fmt", "lint", "check", "test"].iter().enumerate() {
        assert_eq!(report["steps"][i]["id"], *id);
        assert_eq!(report["steps"][i]["status"], "passed");
    }
    assert_eq!(report["steps"][3]["counts"]["assertions"], 1);
    let all = run(root, &["ci"], 1)?;
    assert_eq!(all["test_plan"]["fallback_reason"], "no_changes");
    assert_eq!(all["steps"][3]["status"], "failed");
    assert_eq!(all["steps"][3]["counts"]["tests"], 2);
    fs::write(
        &other,
        "describe(\"other\") do\n  test(\"ok\") do\n    assert_eq(1,1)\n  end\nend\n",
    )?;
    let bad_format = run(root, &args, 1)?;
    assert_eq!(bad_format["steps"][0]["status"], "failed");
    assert_eq!(bad_format["steps"][3]["status"], "passed");
    assert!(fs::read_to_string(other)?.contains("1,1"));
    assert_eq!(
        fs::read_to_string(root.join(".env.test"))?,
        "SECRET=PRIVATE_MARKER\n"
    );
    assert!(!root.join(".soli-verify-summary").exists());
    Ok(())
}

fn junit(root: &Path, args: &[&str], code: i32) -> Result<String, Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_soli"))
        .current_dir(root)
        .env("SOLI_NO_PIN", "1")
        .arg("ci")
        .args(args)
        .output()?;
    let xml = String::from_utf8(output.stdout)?;
    assert_eq!(output.status.code(), Some(code), "{xml}");
    assert!(
        xml.starts_with("<?xml") && xml.ends_with("</testsuites>\n"),
        "{xml}"
    );
    assert!(!xml.contains("PRIVATE_MARKER"));
    assert!(!xml.contains(&*root.to_string_lossy()));
    let mut reader = quick_xml::Reader::from_str(&xml);
    while !matches!(reader.read_event()?, quick_xml::events::Event::Eof) {}
    Ok(xml)
}

struct StopWatcher(std::process::Child);
impl Drop for StopWatcher {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn ci_runs_watch_dashboard_serves_read_only_session_history() -> Test {
    dashboard_history(false)?;
    dashboard_history(true)
}

fn dashboard_history(record: bool) -> Test {
    use std::{
        io::{BufRead, BufReader},
        process::Stdio,
        time::Duration,
    };
    let tmp = tempfile::tempdir()?;
    let file = tmp.path().join("example.sl");
    fs::write(&file, "x=1 # PRIVATE_MARKER\n")?;
    let mut child = StopWatcher(
        Command::new(env!("CARGO_BIN_EXE_soli"))
            .env("SOLI_NO_PIN", "1")
            .current_dir(tmp.path())
            .args(["ci", "--watch", "--dashboard", "--json"])
            .args(record.then_some("--record"))
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let mut lines = BufReader::new(child.0.stdout.take().ok_or("stdout")?).lines();
    let mut errors = BufReader::new(child.0.stderr.take().ok_or("stderr")?).lines();
    let url_line = errors.next().ok_or("missing dashboard URL")??;
    let url = url_line.split_whitespace().last().ok_or("missing URL")?;
    assert!(url.starts_with("http://127.0.0.1:"));
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?;
    let get = |path: &str| client.get(format!("{url}{path}")).send();
    let first: Value = serde_json::from_str(&lines.next().ok_or("first run")??)?;
    assert_eq!(first["steps"][0]["status"], "failed");
    assert!(get("")?.text()?.contains("Run history"));
    assert!(get("dashboard.js")?.status().is_success());
    let origin = url.split('/').nth(2).ok_or("missing host")?;
    assert_eq!(
        client
            .get(format!("http://{origin}/state"))
            .send()?
            .status(),
        404
    );
    assert_eq!(client.post(format!("{url}state")).send()?.status(), 405);
    assert_eq!(get("example.sl")?.status(), 404);
    assert_eq!(get("trends")?.status(), if record { 200 } else { 404 });
    let text = get("run/1")?.text()?;
    assert!(!text.contains("PRIVATE_MARKER"));
    assert!(text.contains("example.sl"));
    fs::write(&file, "x = 1\n")?;
    let second: Value = serde_json::from_str(&lines.next().ok_or("second run")??)?;
    assert_eq!(second["steps"][0]["status"], "passed");
    let state: Value = serde_json::from_str(&get("state")?.text()?)?;
    assert_eq!(state["history"][0]["id"], 2);
    assert_eq!(state["history"][1]["id"], 1);
    assert_eq!(state["trends"], record);
    if record {
        let snapshot = get("trends")?.text()?;
        assert!(!snapshot.contains("PRIVATE_MARKER"));
        let trends: Value = serde_json::from_str(&snapshot)?;
        assert_eq!(trends["recorded"], 2);
        assert_eq!(trends["runs"], serde_json::json!([]));
    }
    assert_eq!(state["running"], false);
    assert_eq!(get("run/1")?.text()?, text);
    Ok(())
}

#[test]
fn ci_runs_watch_rechecks_edits_and_deletions_without_report_loops() -> Test {
    use std::{
        io::{BufRead, BufReader},
        process::Stdio,
        sync::mpsc,
        time::Duration,
    };
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let source = root.join("example.sl");
    fs::write(&source, "x=1\n")?;
    fs::write(root.join("later.sl"), "y = 1\n")?;
    let mut child = StopWatcher(
        Command::new(env!("CARGO_BIN_EXE_soli"))
            .env("SOLI_NO_PIN", "1")
            .current_dir(root)
            .args(["ci", "--watch", "--json", "--report-dir", "tmp/ci"])
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let output = child.0.stdout.take().ok_or("missing stdout")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let next = || -> Result<Value, Box<dyn std::error::Error>> {
        let line = rx.recv_timeout(Duration::from_secs(15))?;
        let report: Value = serde_json::from_str(&line)?;
        assert_eq!(report["schema"], 1);
        assert_eq!(
            report,
            serde_json::from_slice::<Value>(&fs::read(root.join("tmp/ci/report.json"))?)?
        );
        Ok(report)
    };
    assert_eq!(next()?["steps"][0]["status"], "failed");
    fs::write(root.join("tmp/ignored.sl"), "ignored=1\n")?;
    fs::write(root.join("README.md"), "unrelated")?;
    assert!(matches!(
        rx.recv_timeout(Duration::from_millis(1000)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    fs::remove_file(&source)?;
    assert_eq!(next()?["steps"][0]["status"], "passed");
    fs::write(&source, "x=2\n")?;
    assert_eq!(next()?["steps"][0]["status"], "failed");
    fs::write(&source, "x = 2\n")?;
    assert_eq!(next()?["steps"][0]["status"], "passed");
    fs::write(root.join("soli.toml"), "[invalid")?;
    assert_eq!(next()?["reason"], "invalid_manifest");
    fs::write(root.join("soli.toml"), "[ci]\nmutation = []\n")?;
    assert_eq!(next()?["reason"], "invalid_ci_mutation");
    fs::write(root.join("soli.toml"), "[test]\nstrict = true\n")?;
    assert_eq!(next()?["steps"][3]["reason"], "no_tests");
    Ok(())
}

#[test]
fn ci_runs_watch_rejects_previews_and_duplicate_flags() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for flags in [
        &["ci", "--watch", "--watch"][..],
        &["ci", "--dashboard"],
        &["ci", "--watch", "--dashboard", "--dashboard"],
        &["ci", "--watch", "--fix", "--dry-run"],
        &["ci", "--watch", "--fix", "--diff"],
        &["verify", "--watch"],
    ] {
        run(root, flags, 2)?;
    }
    let xml = junit(root, &["--watch", "--format=junit"], 2)?;
    assert!(xml.contains("invalid_format"));
    Ok(())
}

#[test]
fn ci_runs_report_dir_writes_all_formats_and_checks_paths_first() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let file = root.join("example.sl");
    fs::write(&file, "x=1\n")?;
    for flags in [
        &["ci", "--report-dir="][..],
        &["ci", "--report-dir"],
        &["ci", "--report-dir", "out", "--report-dir=other"],
        &["ci", "--fix", "--dry-run", "--report-dir", "out"],
        &["ci", "--fix", "--diff", "--report-dir", "out"],
        &["verify", "--report-dir", "out"],
    ] {
        run(root, flags, 2)?;
        assert!(!root.join("out").exists());
    }
    let dir = root.join("tmp/build reports");
    let args = ["ci", "--report-dir", "tmp/build reports"];
    let result = run(root, &args, 2)?;
    assert_eq!(result["steps"][3]["reason"], "no_tests");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(dir.join("report.json"))?)?,
        result
    );
    assert!(result["steps"][0].get("counts").is_none());
    let sarif: Value = serde_json::from_slice(&fs::read(dir.join("soli.sarif"))?)?;
    assert_eq!(sarif["runs"][0]["invocations"][0]["exitCode"], 2);
    assert!(fs::read_to_string(dir.join("junit.xml"))?.contains("no_tests"));
    fs::write(dir.join("keep.txt"), "unrelated")?;
    let xml = junit(
        root,
        &["--format=junit", "--report-dir=tmp/build reports"],
        2,
    )?;
    assert_eq!(fs::read_to_string(dir.join("junit.xml"))?, xml);
    assert_eq!(fs::read_to_string(dir.join("keep.txt"))?, "unrelated");
    fs::create_dir_all(root.join("out/junit.xml"))?;
    let bad = run(root, &["ci", "--fix", "--report-dir", "out"], 2)?;
    assert_eq!(bad["reason"], "invalid_report_dir");
    assert_eq!(fs::read_to_string(&file)?, "x=1\n");
    assert!(!root.join("out/report.json").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn ci_runs_report_dir_rejects_linked_destinations() -> Test {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let outside = tempfile::tempdir()?;
    symlink(outside.path(), root.join("linked"))?;
    fs::create_dir(root.join("out"))?;
    symlink(
        outside.path().join("report.json"),
        root.join("out/report.json"),
    )?;
    for dir in ["linked/nested", "out"] {
        let result = run(root, &["ci", "--report-dir", dir], 2)?;
        assert_eq!(result["reason"], "invalid_report_dir");
    }
    assert!(fs::read_dir(outside.path())?.next().is_none());
    Ok(())
}

#[test]
fn ci_runs_junit_for_incomplete_checks_and_rejects_preview() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::write(root.join("example.sl"), "x=1\n")?;
    let xml = junit(root, &["--format=junit"], 2)?;
    assert!(xml.contains("name=\"fmt\"") && xml.contains("<failure "));
    assert!(xml.contains("<error message=\"no_tests\">no_tests</error>"));
    let invalid = junit(root, &["--format", "junit", "--coverage-min", "101"], 2)?;
    assert!(invalid.contains("invalid_threshold"));
    let preview = junit(root, &["--fix", "--dry-run", "--format=junit"], 2)?;
    assert!(preview.contains("invalid_format"));
    assert_eq!(fs::read_to_string(root.join("example.sl"))?, "x=1\n");
    Ok(())
}

#[test]
fn ci_runs_junit_with_redacted_results_and_skips() -> Test {
    if std::env::var_os("SOLI_TEST_SOLIDB").is_none()
        && !Command::new("solidb")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    {
        solilang::platform::test_skip::skip("solidb-binary", "set SOLI_TEST_SOLIDB to exercise ci");
        return Ok(());
    }
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("tests"))?;
    let spec = root.join("tests/example_spec.sl");
    let source = r#"describe("a & b") do
  test("one < two") do
    assert_eq(1, 1)
  end
end
"#;
    let args = ["--format", "junit"];
    fs::write(&spec, source)?;
    let passed = junit(root, &args, 0)?;
    assert!(
        passed.contains("name=\"one &lt; two\"") && passed.contains("a &amp; b"),
        "{passed}"
    );
    assert!(passed.contains("tests=\"1\" failures=\"0\" errors=\"0\" skipped=\"0\""));
    fs::write(
        &spec,
        source.replace("1, 1", r#""PRIVATE_MARKER", "other""#),
    )?;
    let failed = junit(root, &args, 1)?;
    assert!(
        failed.contains("tests=\"1\" failures=\"1\" errors=\"0\""),
        "{failed}"
    );
    fs::write(
        &spec,
        source.replace("assert_eq(1, 1)", r#"pending("PRIVATE_MARKER")"#),
    )?;
    let pending = junit(root, &args, 2)?;
    assert!(
        pending.contains("<skipped ") && pending.contains("<error "),
        "{pending}"
    );
    assert!(!root.join(".soli-verify-summary").exists());
    Ok(())
}

#[test]
fn ci_runs_sarif_with_encoded_locations_and_preserves_exit_status() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("lib"))?;
    let file = root.join("lib/été #1.sl");
    fs::write(
        &file,
        "def broken\n  x= \"PRIVATE_MARKER\"\n  missing()\n  missing_again()\nend\n",
    )?;
    let baseline = run(root, &["ci"], 2)?;
    fs::write(root.join("previous.json"), serde_json::to_vec(&baseline)?)?;
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_soli"))
            .current_dir(root)
            .env("SOLI_NO_PIN", "1")
            .arg("ci")
            .args(args)
            .output()
    };
    let out = invoke(&["--format", "sarif", "--baseline", "previous.json"])?;
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8(out.stdout)?;
    assert!(!text.contains("PRIVATE_MARKER"));
    assert!(!text.contains(&*root.to_string_lossy()));
    let log: Value = serde_json::from_str(&text)?;
    assert_eq!(log["version"], "2.1.0");
    let run = &log["runs"][0];
    let invocation = &run["invocations"][0];
    assert_eq!(invocation["exitCode"], 2);
    assert_eq!(invocation["executionSuccessful"], false);
    assert!(invocation["toolExecutionNotifications"]
        .to_string()
        .contains("no_tests"));
    let rules = run["tool"]["driver"]["rules"].as_array().ok_or("rules")?;
    assert_eq!(rules.iter().filter(|r| r["id"] == "E0301").count(), 1);
    let results = run["results"].as_array().ok_or("results")?;
    let diagnostic = results
        .iter()
        .find(|r| r["ruleId"] == "E0301")
        .ok_or("missing error")?;
    assert_eq!(diagnostic["level"], "error");
    assert_eq!(diagnostic["properties"]["existing"], true);
    let location = &diagnostic["locations"][0]["physicalLocation"];
    assert_eq!(
        location["artifactLocation"]["uri"],
        "lib/%C3%A9t%C3%A9%20%231.sl"
    );
    assert_eq!(location["region"]["startLine"], 3);
    assert_eq!(location["region"]["startColumn"], 3);
    assert!(results.iter().any(|r| r["ruleId"] == "format"));
    let bad = invoke(&["--format=sarif", "--coverage-min", "101"])?;
    assert_eq!(bad.status.code(), Some(2));
    let log: Value = serde_json::from_slice(&bad.stdout)?;
    assert!(
        log["runs"][0]["invocations"][0]["toolExecutionNotifications"]
            .to_string()
            .contains("invalid_threshold")
    );
    for flags in [["--format", "xml"], ["--json", "--format=sarif"]] {
        let out = invoke(&flags)?;
        assert_eq!(out.status.code(), Some(2));
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout)?["reason"],
            "invalid_format"
        );
    }
    Ok(())
}

#[test]
fn init_ci_creates_workflow_and_preserves_user_files() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let init = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_soli"))
            .env("SOLI_NO_PIN", "1")
            .current_dir(root)
            .arg("init")
            .args(args)
            .output()
    };
    let workflow = root.join(".github/workflows/soli.yml");
    let manifest = root.join("soli.toml");
    assert_eq!(init(&["--ci", "--ci"])?.status.code(), Some(64));
    assert!(!manifest.exists());
    assert!(init(&["--ci"])?.status.success());
    assert!(manifest.is_file());
    let text = fs::read_to_string(&workflow)?;
    assert!(text.contains(env!("CARGO_PKG_VERSION")));
    assert!(!text.contains("__SOLI_VERSION__"));
    let yaml = soli_yaml::parse(&text)?;
    assert_eq!(yaml["permissions"]["contents"], "read");
    assert!(text.contains("soli ci ") && text.contains("--format sarif"));
    assert!(text.contains("soli verify --json"));
    assert!(text.contains("actions/upload-artifact@"));
    // Applications get the SoliDB that Soli's own CI tests against.
    let ours = include_str!("../scripts/ci/start_solidb.sh");
    for name in ["version=", "sha256="] {
        let pin = ours.lines().find_map(|line| line.strip_prefix(name));
        let pin = pin.ok_or("start_solidb.sh no longer pins SoliDB this way")?;
        assert!(
            text.contains(pin),
            "ci-install.sh fetches another SoliDB than {name}{pin}"
        );
    }
    assert!(init(&["--ci"])?.status.success());
    assert!(!init(&[])?.status.success());
    fs::remove_file(&workflow)?;
    fs::write(&manifest, "# preserve my manifest\n")?;
    assert!(init(&["--ci"])?.status.success());
    assert_eq!(fs::read_to_string(&manifest)?, "# preserve my manifest\n");
    fs::remove_file(&manifest)?;
    fs::write(&workflow, "# custom workflow\n")?;
    assert_eq!(init(&["--ci"])?.status.code(), Some(1));
    assert_eq!(fs::read_to_string(&workflow)?, "# custom workflow\n");
    assert!(!manifest.exists());
    fs::remove_file(&workflow)?;
    assert!(init(&[])?.status.success());
    assert!(!workflow.exists());
    Ok(())
}

#[test]
fn init_ci_gitlab_selects_one_provider_and_preserves_existing_files() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let init = |provider: &str| {
        Command::new(env!("CARGO_BIN_EXE_soli"))
            .env("SOLI_NO_PIN", "1")
            .current_dir(root)
            .args(["init", "--ci", provider])
            .output()
    };
    let gitlab = root.join(".gitlab-ci.yml");
    let github = root.join(".github/workflows/soli.yml");
    let manifest = root.join("soli.toml");
    assert_eq!(init("unknown")?.status.code(), Some(64));
    assert!(!manifest.exists());
    assert!(init("gitlab")?.status.success());
    assert!(manifest.is_file());
    assert!(!root.join(".github").exists());
    let text = fs::read_to_string(&gitlab)?;
    let yaml = soli_yaml::parse(&text)?;
    let job = &yaml["soli-checks"];
    assert_eq!(job["variables"]["SOLI_VERSION"], env!("CARGO_PKG_VERSION"));
    assert_eq!(job["artifacts"]["when"], "always");
    assert_eq!(job["artifacts"]["paths"][0], "soli.sarif");
    let script = job["script"][0].as_str().ok_or("missing job script")?;
    for token in [
        "CI_MERGE_REQUEST_DIFF_BASE_SHA",
        "sha256sum",
        "soli install",
        "soli ci ",
        "--format sarif",
        "soli verify --json",
    ] {
        assert!(script.contains(token), "{token}");
    }
    fs::write(&manifest, "# preserve\n")?;
    assert!(init("gitlab")?.status.success());
    assert!(init("github")?.status.success());
    assert!(github.is_file());
    assert_eq!(fs::read_to_string(&gitlab)?, text);
    assert_eq!(fs::read_to_string(&manifest)?, "# preserve\n");
    fs::remove_file(&manifest)?;
    fs::write(&gitlab, "# custom pipeline\n")?;
    assert_eq!(init("gitlab")?.status.code(), Some(1));
    assert_eq!(fs::read_to_string(&gitlab)?, "# custom pipeline\n");
    assert!(!manifest.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn init_ci_rejects_linked_workflow_directories() -> Test {
    let tmp = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    std::os::unix::fs::symlink(outside.path(), tmp.path().join(".github"))?;
    let output = Command::new(env!("CARGO_BIN_EXE_soli"))
        .env("SOLI_NO_PIN", "1")
        .current_dir(tmp.path())
        .args(["init", "--ci"])
        .output()?;
    assert_eq!(output.status.code(), Some(1));
    assert!(!tmp.path().join("soli.toml").exists());
    assert!(!outside.path().join("workflows").exists());
    let dest = outside.path().join("pipeline");
    std::os::unix::fs::symlink(&dest, tmp.path().join(".gitlab-ci.yml"))?;
    let output = Command::new(env!("CARGO_BIN_EXE_soli"))
        .env("SOLI_NO_PIN", "1")
        .current_dir(tmp.path())
        .args(["init", "--ci", "gitlab"])
        .output()?;
    assert_eq!(output.status.code(), Some(1));
    assert!(!tmp.path().join("soli.toml").exists());
    assert!(!dest.exists());
    Ok(())
}

#[test]
fn hooks_manage_repository_without_overwriting_other_scripts() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = git_in(root);
    git(&["init", "-q"])?;
    git(&["config", "core.hooksPath", ".githooks"])?;
    let dir = root.join(".githooks");
    let commit = dir.join("pre-commit");
    let push = dir.join("pre-push");
    let status = ["hooks", "status"];
    let install = ["hooks", "install"];
    let remove = ["hooks", "uninstall"];
    assert_eq!(run(root, &status, 0)?["hooks"]["pre-push"], "missing");
    assert!(!dir.exists());
    fs::create_dir(&dir)?;
    fs::write(&push, "custom\n")?;
    assert_eq!(run(root, &install, 2)?["reason"], "hook_conflict");
    assert!(!commit.exists());
    assert_eq!(fs::read_to_string(&push)?, "custom\n");
    run(root, &["hooks", "install", "--pre-commit"], 0)?;
    assert!(commit.is_file());
    assert_eq!(run(root, &remove, 2)?["reason"], "hook_conflict");
    assert!(commit.is_file());
    fs::remove_file(&push)?;
    let both = run(root, &install, 0)?;
    assert_eq!(
        both["hooks"],
        serde_json::json!({"pre-commit":"installed","pre-push":"installed"})
    );
    assert_eq!(run(root, &install, 0)?, both);
    assert_eq!(run(root, &status, 0)?["hooks"], both["hooks"]);
    fs::write(&commit, "# custom changes\n")?;
    run(root, &remove, 2)?;
    assert_eq!(fs::read_to_string(&commit)?, "# custom changes\n");
    run(root, &["hooks", "uninstall", "--pre-push"], 0)?;
    assert!(!push.exists());
    fs::remove_file(commit)?;
    run(root, &remove, 0)?;
    git(&["config", "core.hooksPath", "../external"])?;
    assert_eq!(run(root, &install, 2)?["reason"], "external_hooks_path");
    Ok(())
}

#[cfg(unix)]
#[test]
fn hooks_execute_checks_and_propagate_failures() -> Test {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = git_in(root);
    git(&["init", "-q"])?;
    let dir = root.join(".git/hooks");
    let commit = dir.join("pre-commit");
    let push = dir.join("pre-push");
    symlink("missing", &push)?;
    run(root, &["hooks", "install"], 2)?;
    assert!(!commit.exists());
    fs::remove_file(&push)?;
    run(root, &["hooks", "install"], 0)?;
    let soli = root.join("soli");
    fs::write(
        &soli,
        r#"#!/bin/sh
case "$*" in
  "ci --fix --staged --diff") printf '%s' "$PATCH" ;;
  "verify") ;;
  *) exit 99 ;;
esac
exit "$RESULT"
"#,
    )?;
    fs::set_permissions(&soli, fs::Permissions::from_mode(0o755))?;
    let path = std::env::join_paths(std::iter::once(root.to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))?;
    for (hook, patch, result, expected) in [
        (&commit, "", 0, 0),
        (&commit, "PRIVATE_MARKER", 0, 1),
        (&commit, "", 2, 2),
        (&push, "", 0, 0),
        (&push, "", 1, 1),
        (&push, "", 2, 2),
    ] {
        let out = Command::new(hook)
            .current_dir(root)
            .env("PATH", &path)
            .env("PATCH", patch)
            .env("RESULT", result.to_string())
            .output()?;
        assert_eq!(out.status.code(), Some(expected), "{out:?}");
        assert!(out.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("PRIVATE_MARKER"));
    }
    run(root, &["hooks", "uninstall"], 0)?;
    assert!(!commit.exists() && !push.exists());
    Ok(())
}

#[test]
fn ci_runs_fix_staged_reads_index_and_preserves_partial_edits() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = git_in(root);
    git(&["init", "-q"])?;
    let first = root.join("a.sl");
    let last = root.join("z partial.sl");
    let other = root.join("other.sl");
    fs::write(&first, "a=1\n")?;
    fs::write(&last, "b=2\n")?;
    git(&["add", "."])?;
    fs::write(&last, "b=3 # PRIVATE_MARKER\n")?;
    fs::write(&other, "c=4\n")?;
    for args in [
        &["ci", "--staged"][..],
        &["ci", "--fix", "--changed", "--staged"],
        &["ci", "--fix", "--staged", "--staged"],
        &["verify", "--staged"],
    ] {
        assert_eq!(run(root, args, 2)?["reason"], "invalid_arguments");
    }
    let patch = run(
        root,
        &["ci", "--fix", "--staged", "--diff", "--only", "format"],
        0,
    )?;
    assert_eq!(patch["fix_scope"], "staged");
    assert_eq!(patch["fixes"].as_array().ok_or("missing fixes")?.len(), 2);
    let diff = patch["diff"].as_str().ok_or("missing patch")?;
    assert!(diff.contains("-b=2") && diff.contains("+b = 2"));
    assert!(!diff.contains("other.sl"));
    let args = ["ci", "--fix", "--staged"];
    assert_eq!(run(root, &args, 2)?["reason"], "unstaged_changes");
    assert_eq!(fs::read_to_string(&first)?, "a=1\n");
    assert_eq!(fs::read_to_string(&last)?, "b=3 # PRIVATE_MARKER\n");
    fs::write(&last, "b=2\n")?;
    let result = run(root, &args, 2)?;
    assert_eq!(result["fix_scope"], "staged");
    assert_eq!(result["steps"][3]["reason"], "no_tests");
    assert_eq!(fs::read_to_string(&first)?, "a = 1\n");
    assert_eq!(fs::read_to_string(&last)?, "b = 2\n");
    assert_eq!(fs::read_to_string(&other)?, "c=4\n");
    let preview = ["ci", "--staged", "--fix", "--dry-run"];
    assert_eq!(run(root, &preview, 0)?["fixes"], patch["fixes"]);
    git(&["commit", "-qm", "original index"])?;
    assert_eq!(run(root, &preview, 0)?["fixes"], serde_json::json!([]));
    git(&["mv", "a.sl", "renamed.sl"])?;
    git(&["rm", "--cached", "z partial.sl"])?;
    let renamed = run(root, &preview, 0)?;
    assert_eq!(renamed["fixes"][0]["file"], "renamed.sl");
    assert_eq!(renamed["fixes"].as_array().ok_or("missing fixes")?.len(), 1);
    Ok(())
}

#[test]
fn ci_runs_fix_changed_limits_edits_without_skipping_checks() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = git_in(root);
    git(&["init", "-q"])?;
    let source = "x=1\n";
    for file in ["clean.sl", "old.sl", "gone.sl", "work.sl", "branch.sl"] {
        fs::write(root.join(file), source)?;
    }
    fs::write(root.join(".gitignore"), "ignored.sl\n")?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "fixture"])?;
    let args = ["ci", "--fix", "--changed"];
    let clean = run(root, &args, 2)?;
    assert_eq!(clean["fixes"], serde_json::json!([]));
    assert_eq!(clean["steps"][0]["status"], "failed");
    assert_eq!(clean["steps"][3]["reason"], "no_tests");
    assert_eq!(
        run(root, &["ci", "--changed"], 2)?["reason"],
        "invalid_arguments"
    );
    assert_eq!(
        run(root, &["ci", "--fix", "--changed", "--changed"], 2)?["reason"],
        "invalid_arguments"
    );
    fs::write(root.join("branch.sl"), "x=2\n")?;
    git(&["commit", "-qam", "branch change"])?;
    git(&["mv", "old.sl", "renamed file.sl"])?;
    fs::remove_file(root.join("gone.sl"))?;
    fs::write(root.join("work.sl"), "x=3\n")?;
    fs::write(root.join("fresh.sl"), source)?;
    fs::write(root.join("ignored.sl"), source)?;
    let missing = run(
        root,
        &["ci", "--fix", "--changed", "--base", "missing-ref"],
        2,
    )?;
    assert_eq!(missing["reason"], "missing_base");
    let preview = run(root, &["ci", "--changed", "--fix", "--dry-run"], 0)?;
    let paths = |report: &Value| -> Vec<Value> {
        report["fixes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| f["file"].clone())
            .collect()
    };
    assert_eq!(paths(&preview), ["fresh.sl", "renamed file.sl", "work.sl"]);
    assert_eq!(preview["fix_scope"], "changed");
    let patch = run(
        root,
        &["ci", "--fix", "--changed", "--base", "HEAD~1", "--diff"],
        0,
    )?;
    assert_eq!(
        paths(&patch),
        ["branch.sl", "fresh.sl", "renamed file.sl", "work.sl"]
    );
    assert!(!patch["diff"]
        .as_str()
        .ok_or("missing patch")?
        .contains("clean.sl"));
    assert_eq!(fs::read_to_string(root.join("work.sl"))?, "x=3\n");
    let applied = run(
        root,
        &[
            "ci",
            "--fix",
            "--only",
            "format",
            "--base",
            "HEAD~1",
            "--changed",
        ],
        2,
    )?;
    assert_eq!(paths(&applied), paths(&patch));
    assert_eq!(applied["fix_scope"], "changed");
    for file in ["clean.sl", "ignored.sl"] {
        assert_eq!(fs::read_to_string(root.join(file))?, source);
    }
    assert_eq!(fs::read_to_string(root.join("branch.sl"))?, "x = 2\n");
    assert_eq!(fs::read_to_string(root.join("work.sl"))?, "x = 3\n");
    assert!(!root.join("gone.sl").exists());
    assert!(!root.join("old.sl").exists());
    Ok(())
}

#[test]
fn ci_runs_fix_only_isolates_format_and_lint_edits() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let file = root.join("predicate.sl");
    let expr = r#"status=="one" || status == "two" || status== "three""#;
    let source = format!("# local edit\ndef allowed(status: String)\n return {expr}\nend");
    fs::write(&file, &source)?;
    for args in [
        &["ci", "--only", "format"][..],
        &["ci", "--fix", "--only"],
        &["ci", "--fix", "--only", "--diff"],
        &["ci", "--fix", "--only", "format", "--only", "format"],
        &["verify", "--only", "format"],
    ] {
        assert_eq!(run(root, args, 2)?["reason"], "invalid_arguments");
    }
    assert_eq!(
        run(root, &["ci", "--fix", "--only", "unknown"], 2)?["reason"],
        "unknown_fix_rule"
    );
    let rule = "idiom/prefer-includes";
    let preview = run(root, &["ci", "--only", rule, "--fix", "--diff"], 0)?;
    assert_eq!(preview["fixes"][0]["rules"], serde_json::json!([rule]));
    let replacement = r#"["one", "two", "three"].includes?(status)"#;
    assert!(preview["diff"]
        .as_str()
        .is_some_and(|s| s.contains(&format!("+ return {replacement}"))));
    assert_eq!(fs::read_to_string(&file)?, source);
    let lint = run(root, &["ci", "--fix", "--only", rule], 2)?;
    assert_eq!(lint["fixes"][0]["lint_edits"], 1);
    assert_eq!(lint["steps"][0]["status"], "failed");
    assert_eq!(
        fs::read_to_string(&file)?,
        source.replace(expr, replacement)
    );
    assert_eq!(
        run(root, &["ci", "--fix", "--only", rule, "--dry-run"], 0)?["fixes"],
        serde_json::json!([])
    );
    fs::write(&file, &source)?;
    let fmt = run(root, &["ci", "--fix", "--only", "format"], 2)?;
    assert_eq!(fmt["fixes"][0]["rules"], serde_json::json!(["format"]));
    assert_eq!(fmt["fixes"][0]["lint_edits"], 0);
    assert_eq!(fmt["steps"][0]["status"], "passed");
    let formatted = fs::read_to_string(&file)?;
    assert!(formatted.contains(r#"status == "one" || status == "two" || status == "three""#));
    assert_eq!(
        run(root, &["ci", "--fix", "--only", "format", "--dry-run"], 0)?["fixes"],
        serde_json::json!([])
    );
    Ok(())
}

#[test]
fn ci_runs_fix_diff_matches_applied_changes() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("lib"))?;
    let file = root.join("lib/état local.sl");
    let source = "def allowed(status: String)\n status==\"one\" || status==\"two\" || status==\"three\"\nend";
    fs::write(&file, source)?;
    let raw = || {
        Command::new(env!("CARGO_BIN_EXE_soli"))
            .env("SOLI_NO_PIN", "1")
            .current_dir(root)
            .args(["ci", "--fix", "--diff"])
            .output()
    };
    let output = raw()?;
    assert!(output.status.success(), "{output:?}");
    let patch = String::from_utf8(output.stdout)?;
    assert!(patch.starts_with("diff --git "));
    assert!(patch.contains(".includes?(status)"));
    let preview = run(root, &["ci", "--diff", "--fix", "--dry-run"], 0)?;
    assert_eq!(preview["diff"], patch);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["steps"], serde_json::json!([]));
    assert_eq!(fs::read_to_string(&file)?, source);
    let path = root.join("fix.patch");
    fs::write(&path, patch)?;
    git_in(root)(&["apply", "--check", "fix.patch"])?;
    git_in(root)(&["apply", "fix.patch"])?;
    let patched = fs::read_to_string(&file)?;
    assert_ne!(patched, source);
    assert!(raw()?.stdout.is_empty());
    assert_eq!(run(root, &["ci", "--fix", "--diff"], 0)?["diff"], "");
    fs::write(&file, source)?;
    run(root, &["ci", "--fix"], 2)?;
    assert_eq!(fs::read_to_string(&file)?, patched);
    Ok(())
}

#[test]
fn ci_runs_fix_preview_without_writes_or_checks() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let file = root.join("predicate.sl");
    let source = "# PRIVATE_MARKER\ndef allowed(status: String)\n status==\"one\" || status==\"two\" || status==\"three\"\nend\n";
    fs::write(&file, source)?;
    for args in [
        &["ci", "--dry-run"][..],
        &["ci", "--diff"],
        &["ci", "--fix", "--diff", "--diff"],
        &["verify", "--fix", "--dry-run"],
        &["ci", "--fix", "--dry-run", "--dry-run"],
        &["ci", "--fix", "--baseline", "--dry-run"],
    ] {
        assert_eq!(run(root, args, 2)?["reason"], "invalid_arguments");
    }
    let args = ["ci", "--dry-run", "--fix"];
    let preview = run(root, &args, 0)?;
    assert_eq!(preview["status"], "preview");
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["steps"], serde_json::json!([]));
    assert_eq!(
        preview["fixes"],
        serde_json::json!([{
            "file":"predicate.sl","status":"proposed","first_changed_line":3,
            "rules":["format","idiom/prefer-includes"],"lint_edits":1
        }])
    );
    assert_eq!(fs::read_to_string(&file)?, source);
    let applied = run(root, &["ci", "--fix"], 2)?;
    for key in ["file", "rules", "lint_edits"] {
        assert_eq!(preview["fixes"][0][key], applied["fixes"][0][key]);
    }
    assert_eq!(run(root, &args, 0)?["fixes"], serde_json::json!([]));
    Ok(())
}

#[test]
fn ci_runs_fix_before_checks_and_keeps_unsafe_suggestions() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let file = root.join("predicate.sl");
    let source = r#"# keep local changes
def allowed(status: String)
 status=="one" || status=="two" || status=="three"
end

def unknown(status)
  status == "one" || status == "two" || status == "three"
end

def shadowable(value)
  value == nil
end

def ignored(status: String)
  # soli-lint-disable-next-line idiom/prefer-includes
  status == "one" || status == "two" || status == "three"
end
"#;
    fs::write(&file, source)?;
    let bad = root.join("unparsed.sl");
    fs::write(&bad, "def (")?;
    fs::create_dir(root.join("vendor"))?;
    fs::write(root.join("vendor/other.sl"), source)?;
    let args = ["ci", "--fix"];
    let invalid = run(root, &["ci", "--fix", "--baseline", "absent.json"], 2)?;
    assert_eq!(invalid["reason"], "missing_baseline");
    assert_eq!(fs::read_to_string(&file)?, source);
    let initial = run(root, &["ci"], 2)?;
    assert!(initial.get("fixes").is_none());
    assert_eq!(fs::read_to_string(&file)?, source);
    let report = run(root, &args, 2)?;
    assert_eq!(
        report["fixes"],
        serde_json::json!([{"file":"predicate.sl","status":"applied","rules":["format","idiom/prefer-includes"],"lint_edits":1}]),
        "{report}"
    );
    let corrected = fs::read_to_string(&file)?;
    assert!(corrected.starts_with("# keep local changes"));
    assert!(
        corrected.contains("  [\"one\", \"two\", \"three\"].includes?(status)"),
        "{corrected}"
    );
    assert_eq!(corrected.matches("status == \"one\"").count(), 2);
    assert!(corrected.contains("value == nil"));
    assert_eq!(fs::read_to_string(&bad)?, "def (");
    assert_eq!(fs::read_to_string(root.join("vendor/other.sl"))?, source);
    assert_eq!(report["steps"][0]["status"], "failed");
    fs::remove_file(bad)?;
    let again = run(root, &args, 2)?;
    assert_eq!(again["fixes"], serde_json::json!([]));
    assert_eq!(again["steps"][0]["status"], "passed");
    assert_eq!(again["steps"][3]["reason"], "no_tests");
    assert_eq!(fs::read_to_string(&file)?, corrected);
    Ok(())
}

#[cfg(unix)]
#[test]
fn ci_runs_fix_refuses_links_and_keeps_file_permissions() -> Test {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let file = root.join("code.sl");
    fs::write(&file, "x=1\n")?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o750))?;
    let link = root.join("link.sl");
    symlink(&file, &link)?;
    let args = ["ci", "--fix"];
    assert_eq!(run(root, &args, 2)?["reason"], "linked_source");
    assert_eq!(fs::read_to_string(&file)?, "x=1\n");
    fs::remove_file(&link)?;
    fs::hard_link(&file, &link)?;
    assert_eq!(run(root, &args, 2)?["reason"], "fix_write_failed");
    assert_eq!(fs::read_to_string(&file)?, "x=1\n");
    fs::remove_file(link)?;
    run(root, &args, 2)?;
    assert_eq!(fs::read_to_string(&file)?, "x = 1\n");
    assert_eq!(fs::metadata(file)?.permissions().mode() & 0o777, 0o750);
    Ok(())
}

#[test]
fn ci_runs_history_is_opt_in_and_rejects_mixed_modes() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::write(root.join("example.sl"), "x=1 # PRIVATE_MARKER\n")?;
    let read = ["ci", "--history"];
    assert_eq!(run(root, &read, 0)?["runs"], serde_json::json!([]));
    run(root, &["ci"], 2)?;
    for args in [
        &["ci", "--history", "--record"][..],
        &["ci", "--history", "--watch"],
        &["ci", "--history", "--report-dir", "out"],
        &["ci", "--record", "--record"],
        &["ci", "--record", "--fix", "--dry-run"],
        &["verify", "--record"],
    ] {
        run(root, args, 2)?;
    }
    assert!(!root.join("tmp").exists());
    run(root, &["ci", "--record"], 2)?;
    let history = run(root, &read, 0)?;
    assert_eq!(history["runs"][0]["status"], "incomplete");
    let file = root.join("tmp/soli-ci-history.json");
    assert!(!fs::read_to_string(&file)?.contains("PRIVATE_MARKER"));
    fs::write(&file, "broken")?;
    assert_eq!(
        run(root, &["ci", "--record", "--fix"], 2)?["reason"],
        "invalid_ci_history"
    );
    assert_eq!(fs::read_to_string(&file)?, "broken");
    assert_eq!(
        fs::read_to_string(root.join("example.sl"))?,
        "x=1 # PRIVATE_MARKER\n"
    );
    Ok(())
}

#[test]
fn ci_runs_history_compares_matching_plans_and_sources() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("tmp"))?;
    let sample = |ms, coverage, plan, source, status| {
        serde_json::json!({
            "at":"2026-12-18T12:00:00Z","elapsed_ms":ms,"test_ms":ms,"coverage":coverage,
            "selection":"affected","plan":plan,"source":source,"tests":1,
            "failed":if status=="verified"{0}else{1},"status":status,
            "cases":[{"file":"tests/a_spec.sl","class":"A","name":"example",
                "status":if status=="verified"{"passed"}else{"failed"}}]
        })
    };
    let mut runs = vec![
        sample(550, 85, "a", "new", "verified"),
        sample(20, 99, "b", "new", "verified"),
        sample(30, 99, "a", "old", "failed"),
        sample(400, 90, "a", "old2", "verified"),
        sample(410, 90, "a", "old3", "verified"),
        sample(390, 90, "a", "old4", "verified"),
    ];
    let read = |runs: &[Value]| -> Result<Value, Box<dyn std::error::Error>> {
        fs::write(
            root.join("tmp/soli-ci-history.json"),
            serde_json::to_vec(&serde_json::json!({"schema":1,"runs":runs}))?,
        )?;
        run(root, &["ci", "--history"], 0)
    };
    let report = read(&runs)?;
    assert_eq!(report["runs"][0]["baseline_ms"], 400);
    assert_eq!(report["runs"][0]["slowdown"], true);
    assert_eq!(report["runs"][0]["coverage_delta_pp"], -5.0);
    assert!(report["runs"][1]["baseline_ms"].is_null());
    assert_eq!(report["unstable_tests"], serde_json::json!([]));
    runs.push(sample(50, 85, "a", "new", "failed"));
    assert_eq!(read(&runs)?["unstable_tests"][0]["name"], "example");
    runs.push(sample(50, 85, "a", "new", "verified"));
    assert_eq!(read(&runs)?["unstable_tests"][0]["changes"], 2);
    Ok(())
}

#[test]
fn ci_runs_bisect_checks_bounds_and_preserves_local_edits() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = git_in(root);
    git(&["init", "-q", "-b", "main"])?;
    fs::create_dir_all(root.join("tests"))?;
    let spec = root.join("tests/sample_spec.sl");
    fs::create_dir_all(root.join("app/services"))?;
    fs::write(
        root.join("app/services/shipping.sl"),
        "def shipping(total: Int)\n  return 0 if total >= 80\n  return 5\nend\n",
    )?;
    let passing =
        "describe(\"example\") do\n  test(\"value\") do\n    assert_eq(shipping(120), 0)\n    assert_eq(shipping(10), 5)\n  end\nend\n";
    for i in 0..6 {
        let mut source = passing.to_owned();
        if i >= 2 {
            source = source.replace("    assert_eq(shipping(10), 5)\n", "");
        }
        if i >= 3 {
            fs::write(
                root.join("app/services/shipping.sl"),
                "def shipping(total: Int)\n  return 2 if total >= 80\n  return 5\nend\n",
            )?;
        }
        fs::write(&spec, format!("{source}# {i} PRIVATE_MARKER\n"))?;
        git(&["add", "."])?;
        git(&["commit", "-qm", "fixture"])?;
        git(&["tag", &format!("v{i}")])?;
    }
    fs::write(&spec, "staged\n")?;
    git(&["add", "."])?;
    fs::write(&spec, "unstaged\n")?;
    let inspect = |args: &[&str]| -> Result<String, Box<dyn std::error::Error>> {
        let output = Command::new("git").current_dir(root).args(args).output()?;
        assert!(output.status.success());
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    };
    for options in [
        &["--bisect"][..],
        &["--bisect", "--good", "v0", "--reproduce", "--reproduce"],
        &["--replay", "missing.json"],
        &["--replay", "missing.json", "--watch"],
        &["--verify-fix"],
        &["--replay", "missing.json", "--strict"],
        &["--bisect", "--good", "v0", "--verify-fix"],
        &["--reproduce"],
        &["--bisect", "--good", "v0", "--explain", "--explain"],
        &["--bisect", "--good", "HEAD"],
        &["--bisect", "--good", "v0", "--bad", "missing"],
        &["--bisect", "--good", "v0", "--bad", "v2", "--fix"],
        &["--bisect", "--good", "v0", "--watch"],
        &[
            "--bisect",
            "--good",
            "v0",
            "--coverage-min",
            "90",
            "--test-max-ms",
            "200",
        ],
        &["--bisect", "--good", "v0", "--test-max-ms", "0"],
    ] {
        let mut args = vec!["ci"];
        args.extend_from_slice(options);
        run(root, &args, 2)?;
    }
    if std::env::var_os("SOLI_TEST_SOLIDB").is_none()
        && !Command::new("solidb")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    {
        solilang::platform::test_skip::skip("solidb-binary", "set SOLI_TEST_SOLIDB to exercise ci");
        return Ok(());
    }
    let report = run(
        root,
        &["ci", "--bisect", "--good", "v0", "--explain", "--reproduce"],
        0,
    )?;
    let details = &report["explanation"];
    assert_eq!(details["status"], "ok", "{report}");
    assert_eq!(details["symbols"][0]["symbol"], "shipping");
    assert_eq!(details["symbols"][0]["kind"], "modified");
    assert_eq!(details["symbols"][0]["line"], 1);
    assert_eq!(details["tests"][0]["file"], "tests/sample_spec.sl");
    assert_eq!(details["tests"][0]["failed"], true);
    assert!(details["tests"][0]["reasons"]
        .to_string()
        .contains("call shipping"));
    assert_eq!(details["changes"].as_array().map(Vec::len), Some(2));
    assert_eq!(report["first_bad"], inspect(&["rev-parse", "v3"])?);
    assert_eq!(report["last_good"], inspect(&["rev-parse", "v2"])?);
    assert!(report["probes"].as_array().is_some_and(|p| p.len() < 6));
    let path = report["reproduction"]["file"]
        .as_str()
        .ok_or("missing scenario")?;
    let raw = fs::read_to_string(root.join(path))?;
    assert!(!raw.contains("PRIVATE_MARKER") && !raw.contains("sample_spec.sl"));
    let mut scenario: Value = serde_json::from_str(&raw)?;
    assert_eq!(scenario["first_bad"], report["first_bad"]);
    assert_eq!(scenario["last_good"], report["last_good"]);
    let replay = run(root, &["ci", "--replay", path], 0)?;
    assert_eq!(replay["status"], "reproduced");
    assert_eq!(replay["build_matches"], true);
    assert_eq!(replay["probes"].as_array().map(Vec::len), Some(2));
    let verify = ["ci", "--replay", path, "--verify-fix"];
    let broken = inspect(&["show", "HEAD:tests/sample_spec.sl"])?;
    fs::write(&spec, &broken)?;
    let failing = run(root, &verify, 1)?;
    assert_eq!(failing["status"], "fix_failed");
    assert_eq!(failing["reason"], "tests_failed");
    let service = root.join("app/services/shipping.sl");
    let original = fs::read_to_string(&service)?;
    fs::write(&service, original.replace("return 2", "return 0"))?;
    let fixed = run(root, &verify, 0)?;
    assert_eq!(fixed["status"], "fix_verified");
    assert_eq!(fixed["worktree"]["missing_tests"], 0);
    assert_eq!(fixed["worktree"]["failed"], 0);
    assert_eq!(fs::read_to_string(&spec)?, broken);
    assert_eq!(fs::read_to_string(root.join(path))?, raw);
    let strict = ["ci", "--replay", path, "--verify-fix", "--strict"];
    assert_eq!(run(root, &strict, 0)?["status"], "fix_verified");
    let weakened = broken.replace("shipping(120), 0", "1, 1");
    fs::write(&spec, &weakened)?;
    assert_eq!(run(root, &verify, 0)?["status"], "fix_verified");
    let blocked = run(root, &strict, 1)?;
    assert_eq!(
        blocked["violations"][0]["code"],
        "assertion_removed_or_changed"
    );
    fs::write(&spec, &broken)?;
    fs::write(
        &service,
        format!(
            "# coverage: off\n{}",
            original.replace("return 2", "return 0")
        ),
    )?;
    let blocked = run(root, &strict, 1)?;
    assert_eq!(blocked["violations"][0]["code"], "coverage_disabled");
    fs::write(&service, original.replace("return 2", "return 0"))?;
    fs::write(&spec, broken.replace("value", "other"))?;
    let missing = run(root, &verify, 2)?;
    assert_eq!(missing["reason"], "missing_original_tests");
    assert_eq!(missing["worktree"]["missing_tests"], 1);
    fs::write(&service, original)?;
    fs::write(&spec, "unstaged\n")?;
    scenario["criterion"]["failure_sha256"] = serde_json::json!("0".repeat(64));
    let altered = root.join("altered.json");
    fs::write(&altered, scenario.to_string())?;
    let changed = run(root, &["ci", "--replay", "altered.json"], 1)?;
    assert_eq!(changed["reason"], "different_failure");
    let mismatch = run(root, &["ci", "--replay", "altered.json", "--verify-fix"], 1)?;
    assert_eq!(mismatch["status"], "not_reproduced");
    assert!(mismatch.get("worktree").is_none());
    scenario["first_bad"] = serde_json::json!("HEAD");
    fs::write(&altered, scenario.to_string())?;
    assert_eq!(
        run(root, &["ci", "--replay", "altered.json"], 2)?["reason"],
        "invalid_reproduction"
    );
    let clean = run(root, &["ci", "--bisect", "--good", "v0", "--bad", "v2"], 2)?;
    assert_eq!(clean["reason"], "bad_revision_passed");
    assert!(clean.get("first_bad").is_none());
    assert!(clean.get("reproduction").is_none());
    let coverage = run(
        root,
        &[
            "ci",
            "--bisect",
            "--good",
            "v0",
            "--bad",
            "v2",
            "--coverage-min",
            "95",
        ],
        0,
    )?;
    assert!(coverage.get("explanation").is_none());
    assert!(coverage.get("reproduction").is_none());
    assert_eq!(coverage["first_bad"], inspect(&["rev-parse", "v2"])?);
    let timing = run(
        root,
        &[
            "ci",
            "--bisect",
            "--good",
            "v0",
            "--bad",
            "v1",
            "--test-max-ms",
            "600000",
        ],
        2,
    )?;
    assert_eq!(timing["reason"], "bad_revision_passed");
    assert_eq!(
        timing["probes"][0]["samples_ms"].as_array().map(Vec::len),
        Some(3)
    );
    assert_eq!(inspect(&["show", ":tests/sample_spec.sl"])?, "staged");
    assert_eq!(inspect(&["branch", "--show-current"])?, "main");
    assert_eq!(fs::read_to_string(&spec)?, "unstaged\n");
    Ok(())
}

#[test]
fn ci_runs_mutation_preview_and_scores_isolated_edits() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir_all(root.join("app/services"))?;
    fs::create_dir_all(root.join("tests"))?;
    let path = "app/services/price.sl";
    let service = root.join(path);
    let source = r#"# PRIVATE_MARKER true == false
def eligible(n: Int)
  return n >= 10
end

def active()
  return true
end
"#;
    fs::write(&service, source)?;
    let spec = root.join("tests/price_spec.sl");
    let tests = r#"describe("PRIVATE_MARKER") do
  test("active") do
    assert_eq(active(), true)
    assert_eq(eligible(12), true)
  end
end
"#;
    fs::write(&spec, tests)?;
    fs::write(
        root.join("app/services/literal.sl"),
        "def text()\n  return \"PRIVATE_MARKER != true\"\nend\n",
    )?;
    let preview = run(
        root,
        &["test", "--mutation", "--dry-run", "--limit", "1"],
        0,
    )?;
    assert_eq!(preview["scope"], "mutation");
    assert_eq!(preview["jobs"], 1);
    assert_eq!(preview["workers"], 0);
    let parallel = run(root, &["test", "--mutation", "--dry-run", "--jobs=4"], 0)?;
    assert_eq!(parallel["jobs"], 4);
    assert_eq!(parallel["workers"], 0);
    run(root, &["test", "--mutation", "--dry-run", "--cache"], 0)?;
    let cache = root.join("tmp/soli-mutation-cache.json");
    assert!(!cache.exists());
    assert_eq!(preview["candidates"], 2, "{preview}");
    assert_eq!(preview["selected"], 1);
    assert_eq!(preview["mutations"][0]["line"], 3);
    assert_eq!(preview["mutations"][0]["from"], ">=");
    assert_eq!(preview["mutations"][0]["to"], ">");
    assert!(preview.get("baseline").is_none());
    for flags in [
        &["--file", "tests/price_spec.sl"][..],
        &["--limit", "0"],
        &["--mutation"],
        &["--watch", "--watch"],
        &["--dashboard"],
        &["--watch", "--dashboard", "--dashboard"],
        &["--min-score", "NaN"],
        &["--jobs", "0"],
        &["--jobs", "33"],
        &["--history", "--watch"],
        &["--history", "--fail-on-regression"],
        &["--history", "--fail-on-new-survivors"],
        &["--history", "--explain"],
        &["--dry-run", "--explain"],
        &["--explain", "--explain"],
        &["--dry-run", "--fail-on-new-survivors"],
        &["--fail-on-new-survivors", "--fail-on-new-survivors"],
        &["--fail-on-regression", "--fail-on-regression"],
        &["--fail-on-regression", "--dry-run"],
        &["--record", "--dry-run"],
        &["--record", "--record"],
        &["--record", "--history"],
        &["--jobs=bad"],
        &["--resume", "--resume"],
        &["--resume", "--history"],
        &["--resume", "--dry-run"],
        &["--resume", "--apply-suggestions", "--dry-run"],
        &["--cache", "--cache"],
        &["--report", "text"],
        &["--report=html", "--report", "html"],
        &["--jobs", "2", "--jobs=3"],
        &["--target-score"],
        &["--target-score", "-1"],
        &["--target-score=101"],
        &["--target-score", "NaN"],
        &["--target-score", "90", "--target-score=95"],
        &["--history", "--target-score", "80"],
        &["--dry-run", "--target-score", "80"],
        &["--budget"],
        &["--budget", "0s"],
        &["--budget", "-1m"],
        &["--budget", "2"],
        &["--budget=1.5s"],
        &["--budget", "18446744073709551615h"],
        &["--budget=1h", "--budget", "30m"],
        &["--history", "--budget", "60s"],
        &["--dry-run", "--budget=2m"],
        &["--optimize-suggestions", "--optimize-suggestions"],
        &["--history", "--optimize-suggestions"],
        &["--dry-run", "--optimize-suggestions"],
        &["--verify-improvement", "--verify-improvement"],
        &["--history", "--verify-improvement"],
        &["--dry-run", "--verify-improvement"],
        &["--apply-suggestions", "--apply-suggestions"],
        &["--apply-suggestions", "--export-suggestions"],
        &["--apply-suggestions", "--watch"],
        &["--apply-suggestions", "--history"],
        &["--apply-suggestions", "--dry-run", "--cache"],
        &["--export-suggestions", "--export-suggestions"],
        &["--history", "--export-suggestions"],
        &["--dry-run", "--export-suggestions"],
        &["--verify-suggestions", "--verify-suggestions"],
        &["--history", "--verify-suggestions"],
        &["--dry-run", "--verify-suggestions"],
        &["--suggest", "--suggest"],
        &["--dry-run", "--suggest"],
    ] {
        let mut args = vec!["test", "--mutation"];
        args.extend_from_slice(flags);
        run(root, &args, 2)?;
    }
    if std::env::var_os("SOLI_TEST_SOLIDB").is_none()
        && !Command::new("solidb")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    {
        solilang::platform::test_skip::skip(
            "solidb-binary",
            "set SOLI_TEST_SOLIDB to exercise mutations",
        );
        return Ok(());
    }
    let args = [
        "test",
        "--mutation",
        "--file",
        path,
        "--min-score",
        "100",
        "--suggest",
        "--jobs",
        "4",
    ];
    let limited = run(
        root,
        &[
            "test",
            "--mutation",
            "--budget=1ms",
            "--apply-suggestions",
            "--optimize-suggestions",
        ],
        2,
    )?;
    assert_eq!(limited["budget"]["exhausted"], true, "{limited}");
    assert_eq!(limited["budget"]["pending"], 2);
    assert!(limited["score"].is_null());
    assert_eq!(fs::read_dir(root.join("tests"))?.count(), 1);
    let result = run(root, &[args.as_slice(), &["--budget", "1m"]].concat(), 1)?;
    assert_eq!(result["budget"]["limit_ms"], 60000);
    assert_eq!(result["budget"]["completed"], 2);
    assert_eq!(result["budget"]["exhausted"], false);
    assert_eq!(result["workers"], 2);
    let serial = run(root, &args[..args.len() - 2], 1)?;
    assert_eq!(serial["workers"], 1);
    for index in 0..2 {
        let mut before = serial["mutations"][index].clone();
        let mut after = result["mutations"][index].clone();
        before["ms"] = Value::Null;
        after["ms"] = Value::Null;
        assert_eq!(before, after);
    }
    assert_eq!(result["score"], 50.0, "{result}");
    assert_eq!(result["mutations"][0]["status"], "survived");
    assert_eq!(result["mutations"][1]["status"], "killed");
    let hint = &result["mutations"][0]["suggestion"];
    let assertion = hint["assertion"].as_str().ok_or("missing suggestion")?;
    assert_eq!(assertion, "assert_eq(eligible(10), true)");
    let checked = run(
        root,
        &[args.as_slice(), &["--verify-suggestions"]].concat(),
        1,
    )?;
    assert_eq!(checked["score"], result["score"]);
    assert_eq!(checked["verification"]["verified"], 1, "{checked}");
    assert_eq!(
        checked["mutations"][0]["suggestion"]["verification"]["status"],
        "verified"
    );
    assert_eq!(fs::read_to_string(&spec)?, tests);
    assert_eq!(fs::read_dir(root.join("tests"))?.count(), 1);
    let export_args = [
        "test",
        "--mutation",
        "--export-suggestions",
        "--min-score",
        "100",
    ];
    let exported = run(root, &export_args, 1)?;
    let output = &exported["suggestion_export"];
    assert_eq!(output["count"], 1, "{exported}");
    let target = root.join(output["path"].as_str().ok_or("missing export")?);
    assert_eq!(target.parent(), Some(root.join("tmp").as_path()));
    let generated = fs::read_to_string(&target)?;
    assert_eq!(generated.matches(assertion).count(), 1);
    assert!(!generated.contains("PRIVATE_MARKER"));
    assert_eq!(run(root, &export_args, 1)?["suggestion_export"], *output);
    let apply_args = [
        "test",
        "--mutation",
        "--apply-suggestions",
        "--verify-improvement",
    ];
    let measured = run(
        root,
        &["test", "--mutation", "--verify-improvement", "--jobs", "2"],
        0,
    )?;
    assert_eq!(measured["improvement"]["before"], 50.0);
    assert_eq!(measured["improvement"]["after"], 100.0);
    assert_eq!(measured["improvement"]["new_kills"], 1);
    assert_eq!(measured["mutations"][0]["with_suggestions"], "killed");
    assert_eq!(fs::read_dir(root.join("tests"))?.count(), 1);
    let preview = run(root, &[apply_args.as_slice(), &["--dry-run"]].concat(), 0)?;
    assert_eq!(preview["improvement"], measured["improvement"]);
    let proposed = &preview["suggestion_apply"];
    assert_eq!(proposed["status"], "preview", "{preview}");
    assert_eq!(proposed["source"], generated);
    let adopted = root.join(proposed["path"].as_str().ok_or("missing preview")?);
    assert_eq!(adopted.parent(), Some(root.join("tests").as_path()));
    assert!(!adopted.exists());
    let relative = proposed["path"].as_str().ok_or("missing path")?;
    fs::write(
        &spec,
        tests.replace(
            "    assert_eq(active()",
            &format!("    assert_not(File.exists(\"{relative}\"))\n    assert_eq(active()"),
        ),
    )?;
    assert_eq!(
        run(root, &apply_args, 2)?["reason"],
        "suggestion_suite_failed"
    );
    assert!(!adopted.exists());
    fs::write(&spec, tests)?;
    fs::write(
        &spec,
        tests.replace(
            "    assert_eq(active(), true)",
            &format!(
                "    if !File.exists(\"{relative}\")\n      assert_eq(active(), true)\n    end"
            ),
        ),
    )?;
    let blocked = run(root, &apply_args, 1)?;
    assert_eq!(blocked["improvement"]["status"], "regressed", "{blocked}");
    assert_eq!(blocked["improvement"]["new_survivors"], 1);
    assert_eq!(blocked["suggestion_apply"]["status"], "blocked");
    assert!(!adopted.exists());
    fs::write(&spec, tests)?;
    let existing =
        "describe(\"existing\") do\n  test(\"unrelated\") do\n    assert(true)\n  end\nend\n";
    fs::write(&adopted, existing)?;
    assert_eq!(
        run(root, &apply_args, 2)?["reason"],
        "suggestion_apply_conflict"
    );
    assert_eq!(fs::read_to_string(&adopted)?, existing);
    fs::remove_file(&adopted)?;
    let applied = run(root, &apply_args, 0)?;
    assert_eq!(
        applied["suggestion_apply"]["status"], "applied",
        "{applied}"
    );
    assert_eq!(applied["suggestion_apply"]["tests"], 2);
    assert_eq!(applied["score"], 50.0);
    assert_eq!(applied["improvement"], measured["improvement"]);
    assert_eq!(fs::read_to_string(&adopted)?, generated);
    assert_eq!(
        run(root, &apply_args, 0)?["suggestion_apply"]["status"],
        "empty"
    );
    let fixed = run(root, &export_args, 0)?;
    assert_eq!(fixed["score"], 100.0);
    assert_eq!(fixed["suggestion_export"]["count"], 0);
    assert!(fixed["suggestion_export"]["path"].is_null());
    fs::remove_file(adopted)?;
    let goal_args = ["test", "--mutation", "--apply-suggestions", "--jobs", "2"];
    let already = run(
        root,
        &[goal_args.as_slice(), &["--target-score=50"]].concat(),
        0,
    )?;
    assert_eq!(already["target_score"]["status"], "already_met");
    assert_eq!(already["suggestion_apply"]["status"], "empty");
    fs::write(&service,format!("{source}\ndef extra()\n  return false\nend\ndef price(n: Int)\n  return 3 if n >= 20\n  return 0\nend\n"))?;
    let target_preview = run(
        root,
        &[goal_args.as_slice(), &["--target-score", "50", "--dry-run"]].concat(),
        0,
    )?;
    assert_eq!(
        target_preview["target_score"]["assertions"], 1,
        "{target_preview}"
    );
    assert_eq!(target_preview["suggestion_apply"]["source"], generated);
    assert_eq!(target_preview["improvement"]["after"], 50.0);
    let optimized_args = [
        goal_args.as_slice(),
        &[
            "--target-score",
            "75",
            "--optimize-suggestions",
            "--dry-run",
        ],
    ]
    .concat();
    let independent = run(root, &optimized_args, 0)?;
    assert_eq!(independent["optimization"]["after"], 2);
    assert_eq!(independent["optimization"]["trials"], 2);
    // Simulate overlapping detection when the smaller spec is present.
    fs::write(&spec, tests.replace(
        "    assert_eq(active(), true)",
        &format!("    if File.exists(\"{relative}\")\n      assert_eq(extra(), false)\n    end\n    assert_eq(active(), true)"),
    ))?;
    let reduced = run(root, &optimized_args, 0)?;
    assert_eq!(reduced["optimization"]["before"], 2, "{reduced}");
    assert_eq!(reduced["optimization"]["after"], 1);
    assert_eq!(reduced["optimization"]["removed"], 1);
    assert_eq!(reduced["target_score"]["assertions"], 1);
    assert_eq!(reduced["suggestion_apply"]["source"], generated);
    assert_eq!(reduced["improvement"]["after"], 75.0);
    assert_eq!(reduced["improvement"]["new_survivors"], 0);
    assert!(!root.join(relative).exists());
    fs::write(&spec, tests)?;
    let missed = run(
        root,
        &[goal_args.as_slice(), &["--target-score", "90"]].concat(),
        1,
    )?;
    assert_eq!(missed["target_score"]["status"], "unmet");
    assert_eq!(missed["improvement"]["after"], 75.0);
    assert_eq!(fs::read_dir(root.join("tests"))?.count(), 1);
    let met = run(
        root,
        &[goal_args.as_slice(), &["--target-score=50.01"]].concat(),
        0,
    )?;
    assert_eq!(met["target_score"]["status"], "met");
    assert_eq!(met["suggestion_apply"]["count"], 2);
    assert_eq!(met["improvement"]["after"], 75.0);
    fs::remove_file(
        root.join(
            met["suggestion_apply"]["path"]
                .as_str()
                .ok_or("missing target file")?,
        ),
    )?;
    fs::write(&service, source)?;
    fs::write(&target, "# reviewed")?;
    assert_eq!(
        run(root, &export_args, 2)?["reason"],
        "suggestion_export_conflict"
    );
    assert_eq!(fs::read_to_string(&target)?, "# reviewed");
    assert_eq!(fs::read_to_string(&spec)?, tests);
    assert_eq!(hint["test_sites"][0]["file"], "tests/price_spec.sl");
    assert_eq!(hint["test_sites"][0]["line"], 4);
    assert!(result["mutations"][1].get("suggestion").is_none());
    assert!(!cache.exists());
    let resume_args = [
        "test",
        "--mutation",
        "--resume",
        "--optimize-suggestions",
        "--jobs",
        "2",
    ];
    let cold = run(root, &resume_args, 0)?;
    assert_eq!(cold["resume"]["matched"], false);
    let resumed = run(root, &resume_args, 0)?;
    assert_eq!(resumed["resume"]["mutations"], 2, "{resumed}");
    assert_eq!(resumed["resume"]["verifications"], 1);
    assert_eq!(resumed["resume"]["proposals"], 1);
    assert_eq!(resumed["resume"]["replays"], 2);
    assert_eq!(resumed["improvement"], cold["improvement"]);
    let state = root.join("tmp/soli-mutation-resume.json");
    let stored = fs::read_to_string(&state)?;
    assert!(!stored.contains("PRIVATE_MARKER") && !stored.contains("eligible"));
    fs::write(&state, "invalid")?;
    let repaired = run(root, &resume_args, 0)?;
    assert_eq!(repaired["resume"]["matched"], false);
    fs::write(&spec, format!("{tests}\n# changed\n"))?;
    let changed = run(root, &resume_args, 0)?;
    assert_eq!(changed["resume"]["mutations"], 0);
    assert_eq!(changed["resume"]["verifications"], 0);
    assert_eq!(changed["resume"]["replays"], 0);
    fs::write(&spec, tests)?;
    let first = run(root, &["test", "--mutation", "--limit", "1", "--cache"], 0)?;
    assert_eq!(first["cache"]["misses"], 1);
    let check = [
        "test",
        "--mutation",
        "--fail-on-regression",
        "--jobs",
        "2",
        "--cache",
    ];
    let missing = run(
        root,
        &[&check[..3], &["--fail-on-new-survivors"]].concat(),
        0,
    )?;
    assert_eq!(missing["new_survivors_check"]["status"], "no_baseline");
    assert!(missing["new_survivors_check"]["new_survivors"].is_null());
    assert_eq!(missing["regression_check"]["status"], "no_baseline");
    assert!(!root.join("tmp/soli-mutation-history.lock").exists());
    let history = ["test", "--mutation", "--history"];
    assert_eq!(
        run(root, &history, 0)?["runs"].as_array().map(Vec::len),
        Some(0)
    );
    let cached = [
        args.as_slice(),
        &["--cache", "--report", "html", "--record"],
    ]
    .concat();
    let partial = run(root, &cached, 1)?;
    assert_eq!(partial["cache"]["hits"], 1, "{partial}");
    assert_eq!(partial["workers"], 1);
    assert_eq!(partial["mutations"][0]["cached"], true);
    assert_eq!(partial["mutations"][0]["suggestion"], *hint);
    assert_eq!(partial["mutations"][1]["cached"], false);
    let warm = run(root, &cached, 1)?;
    assert_eq!(warm["baseline"]["status"], "passed");
    assert_eq!(warm["workers"], 0);
    assert_eq!(warm["cache"]["hits"], 2);
    assert_eq!(warm["score"], 50.0);
    assert_eq!(warm["html_report"], "tmp/soli-mutation.html");
    let page = fs::read_to_string(root.join("tmp/soli-mutation.html"))?;
    assert!(page.contains(assertion) && !page.contains("PRIVATE_MARKER"));
    let stored = fs::read_to_string(&cache)?;
    assert!(!stored.contains("PRIVATE_MARKER") && !stored.contains("eligible"));
    fs::write(root.join("settings.json"), "{}")?;
    assert_eq!(run(root, &cached, 1)?["cache"]["misses"], 2);
    fs::write(
        &spec,
        tests.replace("  end\nend", &format!("    {assertion}\n  end\nend")),
    )?;
    let covered = run(root, &cached, 0)?;
    assert_eq!(covered["cache"]["hits"], 0);
    assert_eq!(covered["score"], 100.0);
    assert_eq!(covered["history"]["latest"]["score_delta_pp"], 50.0);
    fs::write(&spec, tests)?;
    let history_file = root.join("tmp/soli-mutation-history.json");
    let previous = fs::read(&history_file)?;
    let blocked = run(
        root,
        &[check.as_slice(), &["--record", "--report", "html"]].concat(),
        1,
    )?;
    assert_eq!(blocked["reason"], "mutation_score_regression");
    assert_eq!(blocked["regression_check"]["baseline_score"], 100.0);
    assert_eq!(blocked["history"]["recorded"], false);
    assert_eq!(blocked["history"]["latest"]["status"], "failed");
    assert_eq!(blocked["mutations"][0]["new_survivor"], true);
    let retry = run(root, &check, 1)?;
    assert_eq!(retry["cache"]["hits"], 2);
    assert_eq!(retry["regression_check"]["status"], "failed");
    let both = run(
        root,
        &[check.as_slice(), &["--min-score", "90"]].concat(),
        1,
    )?;
    assert_eq!(both["reason"], "mutation_score_below_minimum");
    assert_eq!(both["regression_check"]["status"], "failed");
    assert_eq!(fs::read(&history_file)?, previous);
    let regression = run(root, &cached, 1)?;
    assert_eq!(regression["history"]["latest"]["regression"], true);
    assert_eq!(regression["mutations"][0]["new_survivor"], true);
    let equal = run(root, &check, 0)?;
    assert_eq!(equal["regression_check"]["status"], "passed");
    assert_eq!(equal["history"]["latest"]["score_delta_pp"], 0.0);
    // Detect a lost boolean assertion even when the new boundary test
    // compensates for it in the overall score.
    let before = fs::read(&history_file)?;
    fs::write(
        &spec,
        tests
            .replace("    assert_eq(active(), true)\n", "")
            .replace("eligible(12)", "eligible(10)"),
    )?;
    let strict = [check.as_slice(), &["--fail-on-new-survivors", "--record"]].concat();
    let swap = run(root, &strict, 1)?;
    assert_eq!(swap["reason"], "mutation_new_survivors");
    assert_eq!(swap["regression_check"]["status"], "passed");
    assert_eq!(swap["new_survivors_check"]["status"], "failed");
    assert_eq!(swap["new_survivors_check"]["new_survivors"], 1);
    assert_eq!(swap["history"]["latest"]["score_delta_pp"], 0.0);
    assert_eq!(swap["history"]["recorded"], false);
    assert_eq!(swap["mutations"][1]["new_survivor"], true);
    assert_eq!(run(root, &strict, 1)?["cache"]["hits"], 2);
    assert_eq!(fs::read(&history_file)?, before);
    fs::write(&spec, tests)?;
    assert_eq!(
        run(root, &["test", "--mutation", "--fail-on-new-survivors"], 0)?["new_survivors_check"]
            ["status"],
        "passed"
    );
    let limited = run(root, &["test", "--mutation", "--record", "--limit", "1"], 0)?;
    assert!(limited["history"]["latest"]["score_delta_pp"].is_null());
    fs::write(&spec, tests.replace("eligible(12)", "eligible(9)"))?;
    let broken = run(root, &cached, 2)?;
    assert_eq!(broken["reason"], "baseline_not_passing");
    assert!(broken["score"].is_null());
    assert_eq!(broken["mutations"][0]["status"], "planned");
    assert_eq!(broken["workers"], 0);
    let log = run(
        root,
        &["test", "--mutation", "--history", "--report=html"],
        0,
    )?;
    assert_eq!(log["runs"].as_array().map(Vec::len), Some(6));
    assert_eq!(log["runs"][1]["score_delta_pp"], -50.0);
    assert_eq!(log["runs"][1]["new_survivors"], 1);
    assert_eq!(log["html_report"], "tmp/soli-mutation-history.html");
    let stored = fs::read_to_string(root.join("tmp/soli-mutation-history.json"))?;
    assert!(!stored.contains("PRIVATE_MARKER") && !stored.contains("eligible"));
    assert!(
        fs::read_to_string(root.join("tmp/soli-mutation.html"))?.contains("baseline_not_passing")
    );
    assert_eq!(fs::read_to_string(service)?, source);
    Ok(())
}

#[test]
fn ci_runs_mutation_on_changed_operator_lines() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("project");
    fs::create_dir_all(root.join("lib"))?;
    let git = git_in(tmp.path());
    git(&["init", "-q", "-b", "main"])?;
    let args = ["test", "--mutation", "--dry-run", "--changed"];
    let path = root.join("lib/price list.sl");
    let source = "def fee(n: Int)\n  return true if n >= 10\n  return false if n < 0\n  return n == 5\nend\n";
    fs::write(&path, source)?;
    assert_eq!(run(&root, &args, 0)?["candidates"], 5);
    git(&["add", "."])?;
    git(&["commit", "-qm", "original"])?;
    assert_eq!(run(&root, &args, 0)?["candidates"], 0);
    git(&["checkout", "-qb", "pricing"])?;
    git(&["mv", "project/lib/price list.sl", "project/lib/fee.sl"])?;
    assert_eq!(run(&root, &args, 0)?["candidates"], 0);
    let path = root.join("lib/fee.sl");
    let changed = source.replace("== 5", "== 6");
    fs::write(&path, &changed)?;
    git(&["commit", "-qam", "change threshold"])?;
    let branch = [args.as_slice(), &["--base", "main"]].concat();
    let preview = run(&root, &branch, 0)?;
    assert_eq!(preview["candidates"], 1, "{preview}");
    assert_eq!(preview["mutations"][0]["line"], 4);
    assert_eq!(run(&root, &args, 0)?["candidates"], 0);
    fs::write(&path, changed.replace(">= 10", "> 10"))?;
    git(&["add", "."])?;
    fs::write(
        &path,
        format!(
            "# PRIVATE_MARKER\n{}",
            changed
                .replace(">= 10", "> 10")
                .replace("  return false if n < 0\n", "")
        ),
    )?;
    fs::write(
        root.join("lib/new.sl"),
        "def new_flag()\n  return true\nend\n",
    )?;
    let limited = [args.as_slice(), &["--limit", "1"]].concat();
    let preview = run(&root, &limited, 0)?;
    assert_eq!(preview["candidates"], 3, "{preview}");
    assert_eq!(preview["selected"], 1);
    assert_eq!(preview["mutations"][0]["line"], 3);
    let focused = [branch.as_slice(), &["--file", "lib/fee.sl"]].concat();
    let preview = run(&root, &focused, 0)?;
    assert_eq!(preview["candidates"], 3, "{preview}");
    assert_eq!(preview["mutations"][2]["line"], 4);
    fs::write(&path, &changed)?;
    assert_eq!(run(&root, &args, 0)?["candidates"], 1);
    for extra in [
        &["--base", "missing"][..],
        &["--changed"],
        &["--base", "--file"],
    ] {
        run(&root, &[args.as_slice(), extra].concat(), 2)?;
    }
    run(&root, &["test", "--mutation", "--base", "main"], 2)?;
    Ok(())
}

#[test]
#[cfg(unix)]
fn ci_runs_mutation_html_preview_with_escaped_paths() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir_all(root.join("lib/<"))?;
    fs::write(
        root.join("lib/</script><img>.sl"),
        "def flag()\n  return true\nend\n",
    )?;
    let args = ["test", "--mutation", "--dry-run", "--report=html"];
    let result = run(root, &args, 0)?;
    assert_eq!(result["candidates"], 1);
    let path = root.join("tmp/soli-mutation.html");
    let page = fs::read_to_string(&path)?;
    assert!(page.contains(r"lib/\u003c/script>\u003cimg>.sl"));
    assert!(!page.contains("</script><img>"));
    fs::remove_file(&path)?;
    let outside = root.join("unrelated");
    fs::write(&outside, "untouched")?;
    std::os::unix::fs::symlink(&outside, &path)?;
    assert_eq!(run(root, &args, 2)?["reason"], "invalid_report_dir");
    assert_eq!(fs::read_to_string(outside)?, "untouched");
    Ok(())
}

#[test]
fn ci_runs_mutation_watch_recovers_and_refreshes_reports() -> Test {
    use std::{
        io::{BufRead, BufReader},
        process::Stdio,
        sync::mpsc,
        time::Duration,
    };
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("lib"))?;
    let source = root.join("lib/item.sl");
    fs::write(&source, "def enabled()\n  return true\nend\n")?;
    let mut child = StopWatcher(
        Command::new(env!("CARGO_BIN_EXE_soli"))
            .env("SOLI_NO_PIN", "1")
            .current_dir(root)
            .args([
                "test",
                "--mutation",
                "--watch",
                "--dry-run",
                "--dashboard",
                "--report",
                "html",
                "--json",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?,
    );
    let mut errors = BufReader::new(child.0.stderr.take().ok_or("stderr")?).lines();
    let msg = errors.next().ok_or("missing URL")??;
    let url = msg.split_whitespace().last().ok_or("URL")?;
    assert!(url.starts_with("http://127.0.0.1:"));
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?;
    let output = child.0.stdout.take().ok_or("stdout")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let next = |id: u64| -> Result<Value, Box<dyn std::error::Error>> {
        let line = rx.recv_timeout(Duration::from_secs(12))?;
        let report: Value = serde_json::from_str(&line)?;
        assert_eq!(report["run"], id);
        assert!(fs::read_to_string(root.join("tmp/soli-mutation.html"))?
            .contains(&format!(r#""run":{id}"#)));
        assert_eq!(
            client
                .get(format!("{url}run/{id}"))
                .send()?
                .json::<Value>()?,
            report
        );
        Ok(report)
    };
    assert_eq!(next(1)?["selected"], 1);
    assert!(client.get(url).send()?.text()?.contains("Mutation report"));
    fs::write(root.join("tmp/ignored.sl"), "false")?;
    assert!(matches!(
        rx.recv_timeout(Duration::from_millis(1100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    fs::write(&source, "def broken(\n")?;
    assert_eq!(next(2)?["reason"], "mutation_parse_failed");
    fs::write(&source, "def enabled()\n  return true && false\nend\n")?;
    assert_eq!(next(3)?["selected"], 3);
    fs::remove_file(source)?;
    assert_eq!(next(4)?["selected"], 0);
    Ok(())
}

#[test]
fn ci_runs_mutation_git_baseline_on_identical_targets() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("project");
    fs::create_dir_all(root.join("app/services"))?;
    fs::create_dir_all(root.join("tests"))?;
    let git = git_in(tmp.path());
    git(&["init", "-q", "-b", "main"])?;
    let src = root.join("app/services/price.sl");
    let spec = root.join("tests/price_spec.sl");
    let original = "def eligible(n: Int)\n  return n > 9\nend\n";
    let tests = "describe(\"PRIVATE_MARKER\") do\n  test(\"price\") do\n    assert_eq(eligible(10), true)\n  end\nend\n";
    fs::write(&src, original)?;
    fs::write(&spec, tests)?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "reference"])?;
    git(&["checkout", "-qb", "pricing"])?;
    fs::write(&src, original.replace("> 9", ">= 10"))?;
    git(&["add", "project/app"])?;
    let weaker = tests.replace("eligible(10)", "eligible(12)");
    fs::write(&spec, &weaker)?;
    let args = ["test", "--mutation", "--changed", "--baseline", "main"];
    let preview = run(&root, &[args.as_slice(), &["--dry-run"]].concat(), 0)?;
    assert_eq!(preview["selected"], 1);
    assert_eq!(preview["git_baseline"]["status"], "planned");
    assert!(preview.get("baseline").is_none());
    for flags in [&["--baseline", "main"][..], &["--history"]] {
        run(&root, &[args.as_slice(), flags].concat(), 2)?;
    }
    assert_eq!(
        run(&root, &["test", "--mutation", "--baseline", "missing"], 2)?["reason"],
        "missing_revision"
    );
    if std::env::var_os("SOLI_TEST_SOLIDB").is_none()
        && !Command::new("solidb")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    {
        solilang::platform::test_skip::skip(
            "solidb-binary",
            "set SOLI_TEST_SOLIDB to exercise mutations",
        );
        return Ok(());
    }
    let advisory = run(&root, &[args.as_slice(), &["--explain"]].concat(), 0)?;
    let detector = &advisory["mutations"][0]["explanation"]["tests"][0];
    assert_eq!(detector["file"], "tests/price_spec.sl", "{advisory}");
    assert_eq!(detector["line"], 2);
    assert_eq!(detector["status"], "passed");
    assert_eq!(advisory["git_baseline"]["score"], 100.0, "{advisory}");
    assert_eq!(advisory["score"], 0.0);
    assert_eq!(advisory["git_baseline"]["score_delta_pp"], -100.0);
    let check = [
        args.as_slice(),
        &["--fail-on-regression", "--record", "--report", "html"],
    ]
    .concat();
    let blocked = run(&root, &check, 1)?;
    assert_eq!(blocked["reason"], "mutation_score_regression");
    assert_eq!(
        blocked["regression_check"]["revision"],
        preview["git_baseline"]["revision"]
    );
    assert_eq!(blocked["mutations"][0]["new_survivor"], true);
    assert!(!root.join("tmp/soli-mutation-history.json").exists());
    assert_eq!(fs::read_to_string(&spec)?, weaker);
    git(&["diff", "--quiet", "--", "project/app"])?;
    fs::write(&spec, tests)?;
    let equal = run(&root, &check, 0)?;
    assert_eq!(equal["regression_check"]["status"], "passed");
    assert_eq!(equal["git_baseline"]["score_delta_pp"], 0.0);
    assert_eq!(equal["history"]["recorded"], true);
    let explained = ["test", "--mutation", "--explain", "--cache"];
    let duplicate = tests.replace(
        "  test(\"price\") do",
        "  test(\"price\") do\n    assert_eq(1,1)\n  end\n  test(\"price\") do",
    );
    fs::write(&spec, duplicate)?;
    let ambiguous = run(&root, &explained, 0)?;
    let failed = &ambiguous["mutations"][0]["detected_by"][0];
    assert_eq!(failed["number"], 2, "{ambiguous}");
    assert!(failed["line"].is_null() && failed["assertions"].is_null());
    fs::write(&spec, tests)?;
    let recorded = run(&root, &[explained.as_slice(), &["--record"]].concat(), 0)?;
    assert_eq!(recorded["mutations"][0]["detected_by"][0]["line"], 2);
    assert_eq!(run(&root, &explained, 0)?["cache"]["misses"], 1);
    fs::write(&spec, weaker.replace("price", "renamed"))?;
    let lost = run(&root, &explained, 0)?;
    assert_eq!(
        lost["mutations"][0]["explanation"]["tests"][0]["status"],
        "not_found"
    );
    assert_eq!(run(&root, &explained, 0)?["cache"]["hits"], 1);
    assert!(
        !fs::read_to_string(root.join("tmp/soli-mutation-history.json"))?
            .contains("PRIVATE_MARKER")
    );
    fs::write(&spec, tests)?;
    let history = root.join("tmp/soli-mutation-history.json");
    let before = fs::read(&history)?;
    fs::write(
        &src,
        format!(
            "{}def active()\n  return true\nend\n",
            original.replace("> 9", ">= 10")
        ),
    )?;
    fs::write(&spec, weaker.replace("eligible(12)", "active()"))?;
    let strict = [args.as_slice(), &["--fail-on-new-survivors", "--record"]].concat();
    let swapped = run(&root, &strict, 1)?;
    assert_eq!(swapped["reason"], "mutation_new_survivors");
    assert_eq!(swapped["git_baseline"]["score_delta_pp"], 0.0);
    assert_eq!(swapped["git_baseline"]["new_kills"], 1);
    assert_eq!(
        swapped["new_survivors_check"]["revision"],
        preview["git_baseline"]["revision"]
    );
    assert_eq!(swapped["new_survivors_check"]["new_survivors"], 1);
    assert_eq!(fs::read(&history)?, before);
    Ok(())
}

#[test]
fn ci_runs_manifest_mutations_and_enforces_score() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = git_in(root);
    git(&["init", "-q", "-b", "main"])?;
    fs::create_dir_all(root.join("tests"))?;
    fs::create_dir_all(root.join("app/services"))?;
    let manifest = root.join("soli.toml");
    let service = root.join("app/services/price.sl");
    let spec = root.join("tests/price_spec.sl");
    let source = "def eligible(n: Int)\n  return n >= 10\nend\ndef active\n  return true\nend\n";
    let tests = "describe(\"price\") do\n  test(\"active\") do\n    assert_eq(active(), true)\n    assert_eq(eligible(12), true)\n  end\nend\n";
    fs::write(&service, source.replace("n >= 10", "n>=10"))?;
    fs::write(&spec, tests)?;
    for invalid in [
        "jobs = 0",
        "limit = 0",
        "budget = 'bad'",
        "min_score = 101",
        "target_score = nan",
        "apply_suggestions = true",
        "base = 'main'",
        "enabled = 1",
    ] {
        fs::write(&manifest, format!("[ci.mutation]\n{invalid}\n"))?;
        assert_eq!(
            run(root, &["ci", "--fix"], 2)?["reason"],
            "invalid_ci_mutation",
            "{invalid}"
        );
    }
    assert!(fs::read_to_string(&service)?.contains("n>=10"));
    fs::write(&service, source)?;
    let config = "[ci.mutation]\nmin_score = 80\nlimit = 2\njobs = 2\nbudget = '30s'\nresume = true\nverify_suggestions = true\n";
    fs::write(&manifest, config)?;
    let preview = run(root, &["ci", "--fix", "--dry-run"], 0)?;
    assert_eq!(preview["steps"], serde_json::json!([]));
    assert!(!root.join("tmp/soli-mutation-resume.json").exists());
    if std::env::var_os("SOLI_TEST_SOLIDB").is_none()
        && !Command::new("solidb")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    {
        solilang::platform::test_skip::skip(
            "solidb-binary",
            "set SOLI_TEST_SOLIDB to exercise ci mutations",
        );
        return Ok(());
    }
    let fast = run(root, &["ci", "--profile", "fast"], 0)?;
    assert_eq!(fast["steps"].as_array().map(Vec::len), Some(4));
    let report = run(root, &["ci", "--report-dir", "tmp/ci"], 1)?;
    let step = &report["steps"][4];
    assert_eq!(step["id"], "mutation", "{report}");
    assert_eq!(step["score"], 50.0);
    assert_eq!(step["status"], "failed");
    assert_eq!(step["verification"]["verified"], 1);
    assert_eq!(step["budget"]["limit_ms"], 30000);
    assert!(
        fs::read_to_string(root.join("tmp/ci/junit.xml"))?.contains("mutation_score_below_minimum")
    );
    assert!(fs::read_to_string(root.join("tmp/ci/soli.sarif"))?
        .contains("mutation_score_below_minimum"));
    assert_eq!(
        run(root, &["ci"], 1)?["steps"][4]["resume"]["verifications"],
        1
    );
    assert_eq!(
        run(root, &["verify"], 0)?["steps"].as_array().map(Vec::len),
        Some(4)
    );
    fs::write(
        &manifest,
        format!("{config}\n[ci.profiles.strict.mutation]\nmin_score = 50\n"),
    )?;
    let strict = run(root, &["ci", "--profile", "strict"], 0)?;
    assert_eq!(strict["steps"][4]["minimum"], 50.0);
    assert_eq!(strict["steps"][4]["jobs"], 2);
    fs::write(&manifest, config.replace("80", "50"))?;
    assert_eq!(run(root, &["ci"], 0)?["steps"][4]["status"], "passed");
    fs::write(&manifest, "[ci.mutation]\nbudget = '1ms'\n")?;
    assert_eq!(
        run(root, &["ci"], 2)?["steps"][4]["reason"],
        "budget_exhausted"
    );
    fs::write(&manifest, "[ci.mutation]\nenabled = false\n")?;
    assert_eq!(
        run(root, &["ci"], 0)?["steps"].as_array().map(Vec::len),
        Some(4)
    );
    fs::write(&manifest, "[ci.mutation]\nchanged = true\n")?;
    git(&["add", "app", "tests", "soli.toml"])?;
    git(&["commit", "-qm", "fixture"])?;
    let skipped = run(root, &["ci"], 0)?;
    assert_eq!(skipped["steps"][4]["status"], "skipped");
    assert_eq!(skipped["steps"][4]["reason"], "no_mutations");
    fs::write(&spec, tests.replace("eligible(12)", "eligible(9)"))?;
    assert_eq!(
        run(root, &["ci"], 1)?["steps"][4]["reason"],
        "tests_not_passing"
    );
    assert_eq!(fs::read_dir(root.join("tests"))?.count(), 1);
    Ok(())
}

#[test]
fn ci_runs_profile_selection_and_validates_before_fixes() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let manifest = root.join("soli.toml");
    let file = root.join("main.sl");
    fs::write(&file, "x=1\n")?;
    for text in [
        "[ci]\nprofile='unknown'",
        "[ci.profiles.quick]",
        "[ci.profiles.fast]\ncoverage_min=101",
        "[ci.profiles.strict]\ncoverage_mn=80",
    ] {
        fs::write(&manifest, text)?;
        assert_eq!(
            run(root, &["ci", "--fix"], 2)?["reason"],
            "invalid_ci_profile"
        );
        assert_eq!(fs::read_to_string(&file)?, "x=1\n");
    }
    fs::write(
        &manifest,
        "[ci]\nprofile='auto'\n[ci.profiles.strict]\ncoverage_min=90\n",
    )?;
    let preview =
        |vars: &[(&str, &str)], args: &[&str]| -> Result<Value, Box<dyn std::error::Error>> {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_soli"));
            for key in [
                "SOLI_CI_PROFILE",
                "GITHUB_REF",
                "GITHUB_EVENT_NAME",
                "GITHUB_REF_TYPE",
                "CI",
                "CI_COMMIT_TAG",
                "CI_ENVIRONMENT_TIER",
                "CI_PIPELINE_SOURCE",
                "CI_MERGE_REQUEST_IID",
            ] {
                cmd.env_remove(key);
            }
            let out = cmd
                .current_dir(root)
                .env("SOLI_NO_PIN", "1")
                .envs(vars.iter().copied())
                .args(["ci", "--fix", "--dry-run", "--json"])
                .args(args)
                .output()?;
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stdout)
            );
            Ok(serde_json::from_slice(&out.stdout)?)
        };
    let local = preview(&[], &[])?;
    assert_eq!(local["profile"], "fast");
    assert_eq!(local["profile_auto"], true);
    assert_eq!(local["profile_source"], "manifest");
    assert_eq!(
        preview(&[("GITHUB_EVENT_NAME", "pull_request")], &[])?["profile"],
        "standard"
    );
    assert_eq!(
        preview(&[("CI_COMMIT_TAG", "v2")], &[])?["profile"],
        "strict"
    );
    assert_eq!(
        preview(&[("GITHUB_REF", "refs/tags/v1")], &[])?["profile"],
        "strict"
    );
    assert_eq!(
        preview(&[("SOLI_CI_PROFILE", "standard")], &[])?["profile_source"],
        "env"
    );
    assert_eq!(
        preview(&[("SOLI_CI_PROFILE", "fast")], &["--profile", "strict"])?["profile"],
        "strict"
    );
    run(root, &["ci", "--profile", "standard", "--profile=fast"], 2)?;
    run(root, &["ci", "--profile", "bad"], 2)?;
    run(root, &["verify", "--profile", "strict"], 2)?;
    Ok(())
}

#[test]
fn ci_runs_plan_without_executing_or_recording() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let empty = run(root, &["ci", "--plan"], 0)?;
    assert_eq!(empty["steps"][3]["reason"], "no_tests");
    fs::create_dir_all(root.join("tests"))?;
    fs::create_dir_all(root.join("app/services"))?;
    let service = root.join("app/services/price.sl");
    let source = "def eligible(n: Int)\n  return n>=10\nend\n";
    fs::write(&service, source)?;
    fs::write(
        root.join("tests/price_spec.sl"),
        "raise(\"PRIVATE_MARKER\")\n",
    )?;
    fs::write(root.join("soli.toml"),"[test]\ncoverage_min=65\n[ci.profiles.strict]\ncoverage_min=90\n[ci.mutation]\nresume=true\nrecord=true\nbudget='1ms'\nmin_score=80\nlimit=1\n")?;
    let plan = run(
        root,
        &["ci", "--plan", "--profile=strict", "--coverage-min", "75"],
        0,
    )?;
    assert_eq!(plan["scope"], "ci_plan");
    assert_eq!(plan["status"], "planned");
    assert_eq!(plan["profile"], "strict");
    assert_eq!(plan["test_plan"]["fallback_reason"], "strict_profile");
    assert_eq!(plan["test_plan"]["test_files"][0], "tests/price_spec.sl");
    assert_eq!(plan["steps"][3]["coverage_min"], 90.0);
    let mutation = &plan["steps"][4];
    assert_eq!(mutation["minimum"], 80.0);
    assert_eq!(mutation["budget_ms"], 1);
    assert_eq!(mutation["selected"], 1);
    assert_eq!(mutation["mutations"][0]["file"], "app/services/price.sl");
    let plain = Command::new(env!("CARGO_BIN_EXE_soli"))
        .env("SOLI_NO_PIN", "1")
        .current_dir(root)
        .args(["ci", "--plan", "--profile=strict"])
        .output()?;
    assert!(plain.status.success());
    let text = String::from_utf8(plain.stdout)?;
    for expected in [
        "no checks run",
        "Minimum coverage 90%",
        "tests/price_spec.sl",
        "Budget 1 ms",
        "Minimum score 80%",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    let fast = run(root, &["ci", "--profile", "fast", "--plan"], 0)?;
    assert_eq!(fast["steps"].as_array().map(Vec::len), Some(4));
    assert_eq!(fast["steps"][3]["coverage_min"], 65.0);
    for flag in [
        "--fix",
        "--record",
        "--watch",
        "--history",
        "--plan",
        "--dry-run",
        "--bisect",
        "--replay",
        "--report-dir=tmp/ci",
    ] {
        run(root, &["ci", "--plan", flag], 2)?;
    }
    run(root, &["verify", "--plan"], 2)?;
    assert_eq!(fs::read_to_string(service)?, source);
    assert!(!root.join("tmp").exists());
    Ok(())
}

#[test]
fn ci_runs_explained_plan_with_sources_and_identical_selection() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("tests"))?;
    let spec = root.join("tests/a_spec.sl");
    fs::write(
        &spec,
        "describe(\"example\") do\n  test(\"one\") do\n    assert_eq(1, 1)\n  end\nend\n",
    )?;
    let git = git_in(root);
    git(&["init", "-q", "-b", "main"])?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "fixture"])?;
    fs::write(&spec, fs::read_to_string(&spec)?.replace("one", "two"))?;
    let targeted = run(
        root,
        &["ci", "--plan", "--explain", "--profile", "standard"],
        0,
    )?;
    assert_eq!(targeted["explanation"]["tests"]["reason"], "affected");
    assert_eq!(
        targeted["test_plan"]["reasons"]["tests/a_spec.sl"][0],
        "tests/a_spec.sl (changed spec)"
    );
    assert_eq!(
        targeted["explanation"]["mutation"]["reason"],
        "not_configured"
    );
    fs::write(
        root.join("soli.toml"),
        r#"
[test]
coverage_min=70
[ci.mutation]
min_score=80
jobs=2
[ci.profiles.strict]
coverage_min=90
[ci.profiles.strict.mutation]
min_score=95
[ci.profiles.standard.mutation]
enabled=false
"#,
    )?;
    let args = ["ci", "--plan", "--coverage-min", "90", "--profile=strict"];
    let mut expanded = args.to_vec();
    expanded.push("--explain");
    let mut report = run(root, &expanded, 0)?;
    let why = report
        .as_object_mut()
        .and_then(|m| m.remove("explanation"))
        .ok_or("missing explanation")?;
    assert_eq!(report, run(root, &args, 0)?);
    assert_eq!(why["profile"]["source"], "--profile");
    assert_eq!(why["checks"]["lint"], "required_by_ci");
    assert_eq!(why["tests"]["reason"], "strict_profile");
    let inputs = &why["coverage"]["inputs"];
    assert_eq!(inputs[0]["effective"], true);
    assert_eq!(inputs[1]["effective"], true);
    assert_eq!(inputs[2]["effective"], false);
    assert_eq!(inputs[2]["source"], "test.coverage_min");
    let sources = &why["mutation"]["sources"];
    assert_eq!(
        sources["min_score"],
        "ci.profiles.strict.mutation.min_score"
    );
    assert_eq!(sources["jobs"], "ci.mutation.jobs");
    assert_eq!(sources["limit"], "default");
    for (name, reason) in [("fast", "fast_skips_inherited"), ("standard", "disabled")] {
        let plan = run(root, &["ci", "--explain", "--plan", "--profile", name], 0)?;
        assert_eq!(plan["explanation"]["mutation"]["reason"], reason);
    }
    let output = Command::new(env!("CARGO_BIN_EXE_soli"))
        .current_dir(root)
        .env("SOLI_NO_PIN", "1")
        .env("SOLI_CI_PROFILE", "auto")
        .env("GITHUB_REF_TYPE", "branch")
        .env("GITHUB_REF", "refs/tags/PRIVATE_MARKER")
        .args(["ci", "--plan", "--explain"])
        .output()?;
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout)?;
    assert!(text.contains("Auto selected strict via GITHUB_REF"));
    assert!(text.contains("ci.profiles.strict.coverage_min"));
    assert!(!text.contains("PRIVATE_MARKER"));
    run(root, &["ci", "--explain"], 2)?;
    run(root, &["ci", "--plan", "--explain", "--explain"], 2)?;
    assert!(!root.join("tmp").exists());
    Ok(())
}

#[test]
fn ci_runs_plan_comparison_in_both_directions() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let git = git_in(root);
    git(&["init", "-q", "-b", "main"])?;
    fs::create_dir(root.join("tests"))?;
    fs::create_dir_all(root.join("app/services"))?;
    let a = root.join("tests/a_spec.sl");
    let spec = "describe(\"example\") do\n  test(\"one\") do\n    assert_eq(1, 1)\n  end\nend\n";
    fs::write(&a, spec)?;
    fs::write(root.join("tests/b_spec.sl"), spec.replace("one", "two"))?;
    fs::write(
        root.join("app/services/price.sl"),
        "def eligible(n: Int)\n  return n >= 10\nend\n",
    )?;
    fs::write(root.join("soli.toml"),"[ci.profiles.strict]\ncoverage_min=90\n[ci.mutation]\nmin_score=80\nlimit=1\nresume=true\nbudget='5s'\n")?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "fixture"])?;
    fs::write(&a, spec.replace("one", "three"))?;
    let compare = |left: &str, right: &str| {
        run(
            root,
            &[
                "ci",
                "--plan",
                "--compare",
                left,
                right,
                "--base",
                "main",
                "--explain",
            ],
            0,
        )
    };
    let forward = compare("fast", "strict")?;
    assert_eq!(forward["scope"], "ci_plan_comparison");
    for (side, name) in [("left", "fast"), ("right", "strict")] {
        assert_eq!(
            forward[side],
            run(
                root,
                &[
                    "ci",
                    "--plan",
                    "--profile",
                    name,
                    "--base",
                    "main",
                    "--explain"
                ],
                0
            )?
        );
    }
    let diff = &forward["diff"];
    assert_eq!(
        diff["tests"]["added"],
        serde_json::json!(["tests/b_spec.sl"])
    );
    assert_eq!(diff["tests"]["common"], 1);
    assert_eq!(diff["coverage_min"]["right"], 90.0);
    assert!(diff["coverage_min"]["left"].is_null());
    assert_eq!(diff["mutation"]["selected_delta"], 1);
    assert_eq!(diff["mutation"]["settings"]["minimum"]["right"], 80.0);
    assert_eq!(diff["mutation"]["settings"]["budget_ms"]["right"], 5000);
    let plain = Command::new(env!("CARGO_BIN_EXE_soli"))
        .current_dir(root)
        .env("SOLI_NO_PIN", "1")
        .args([
            "ci",
            "--plan",
            "--compare",
            "fast",
            "strict",
            "--base",
            "main",
        ])
        .output()?;
    assert!(plain.status.success());
    let text = String::from_utf8(plain.stdout)?;
    for expected in [
        "fast → strict",
        "+ tests/b_spec.sl",
        "Minimum mutation score · — → 80%",
        "budget 5000 ms",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(!text.contains("— → false"));
    let reverse = compare("strict", "fast")?;
    assert_eq!(reverse["diff"]["tests"]["removed"], diff["tests"]["added"]);
    assert_eq!(reverse["diff"]["mutation"]["selected_delta"], -1);
    let same = compare("standard", "standard")?;
    assert_eq!(same["left"], same["right"]);
    assert_eq!(same["diff"]["mutation"]["settings"], serde_json::json!({}));
    for args in [
        &["ci", "--compare", "fast", "strict"][..],
        &["ci", "--plan", "--compare", "fast"],
        &["ci", "--plan", "--compare", "bad", "fast"],
        &["ci", "--plan", "--compare", "fast", "bad"],
        &[
            "ci",
            "--plan",
            "--compare",
            "fast",
            "strict",
            "--profile=fast",
        ],
        &["ci", "--plan", "--compare", "fast", "strict", "--fix"],
        &[
            "ci",
            "--plan",
            "--compare",
            "fast",
            "strict",
            "--compare",
            "strict",
            "fast",
        ],
    ] {
        run(root, args, 2)?;
    }
    assert!(!root.join("tmp").exists());
    Ok(())
}

#[test]
fn ci_runs_plan_estimates_from_compatible_history() -> Test {
    use sha2::{Digest, Sha256};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("tests"))?;
    fs::write(root.join("tests/a_spec.sl"), "raise(\"PRIVATE_MARKER\")\n")?;
    let args = [
        "ci",
        "--plan",
        "--estimate",
        "--compare",
        "fast",
        "strict",
        "--coverage-min",
        "75",
    ];
    let empty = run(root, &args, 0)?;
    assert_eq!(
        empty["left"]["estimate"]["total"]["confidence"],
        "unavailable"
    );
    assert!(empty["diff"]["estimated_delta_ms"].is_null());
    run(root, &["ci", "--estimate"], 2)?;
    run(root, &["ci", "--plan", "--estimate", "--estimate"], 2)?;
    run(root, &["ci", "--plan", "--estimate", "--record"], 2)?;
    assert!(!root.join("tmp").exists());
    fs::create_dir(root.join("tmp"))?;
    let file = root.join("tmp/soli-ci-history.json");
    let key = format!(
        "{:x}",
        Sha256::digest(empty["left"]["test_plan"]["test_files"].to_string())
    );
    let sample = |profile: &str, ms: u64| {
        serde_json::json!({
            "at":"2026-12-19","status":"verified","selection":"full","source":"a","plan":key,
            "elapsed_ms":ms,"test_ms":ms/2,"tests":1,"cases":[],
            "timing":{"profile":profile,"fixes":false,"steps_ms":{"fmt":10,"lint":20,"check":30}}
        })
    };
    let mut runs = vec![sample("fast", 400), sample("fast", 200)];
    for ms in [900, 950, 1000, 1050, 1100] {
        runs.push(sample("strict", ms));
    }
    for (field, val) in [
        ("status", "failed"),
        ("selection", "affected"),
        ("plan", "other"),
    ] {
        let mut bad = sample("strict", 1);
        bad[field] = serde_json::json!(val);
        runs.push(bad);
    }
    let mut fix = sample("strict", 9999);
    fix["timing"]["fixes"] = serde_json::json!(true);
    runs.push(fix);
    let bytes = serde_json::to_vec(&serde_json::json!({"schema":1,"runs":runs}))?;
    fs::write(&file, &bytes)?;
    let result = run(root, &args, 0)?;
    assert_eq!(result["diff"]["estimated_delta_ms"], 700);
    let fast = &result["left"]["estimate"];
    assert_eq!(fast["total"]["confidence"], "low");
    assert_eq!(fast["steps"]["test"]["median_ms"], 150);
    let strict = &result["right"]["estimate"];
    assert_eq!(strict["total"]["confidence"], "high");
    assert_eq!(strict["total"]["samples"], 5);
    assert_eq!(strict["steps"]["check"]["median_ms"], 30);
    assert_eq!(fs::read(&file)?, bytes);
    assert!(!root.join("tmp/soli-ci-history.lock").exists());
    let mut legacy = sample("fast", 500);
    legacy.as_object_mut().ok_or("object")?.remove("timing");
    fs::write(
        &file,
        serde_json::to_vec(&serde_json::json!({"schema":1,"runs":[legacy]}))?,
    )?;
    let old = run(root, &args, 0)?;
    assert_eq!(old["left"]["estimate"]["steps"]["test"]["legacy"], true);
    assert!(old["left"]["estimate"]["total"]["median_ms"].is_null());
    fs::write(&file, "PRIVATE_MARKER")?;
    assert_eq!(run(root, &args, 2)?["reason"], "invalid_ci_history");
    run(root, &["ci", "--plan", "--profile", "fast"], 0)?;
    Ok(())
}

#[test]
fn ci_runs_plan_recommendation_requires_reliable_totals_within_budget() -> Test {
    use sha2::{Digest, Sha256};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("tests"))?;
    fs::write(root.join("tests/a_spec.sl"), "raise(\"PRIVATE_MARKER\")\n")?;
    let recommend = |budget: &str| {
        run(
            root,
            &[
                "ci",
                "--plan",
                "--recommend",
                "--coverage-min",
                "70",
                "--budget",
                budget,
            ],
            0,
        )
    };
    let empty = recommend("2m")?;
    assert_eq!(empty["scope"], "ci_plan_recommendation");
    assert_eq!(empty["budget_ms"], 120000);
    assert!(empty["recommended_profile"].is_null());
    assert_eq!(empty["candidates"][0]["reason"], "no_history");
    assert!(!root.join("tmp").exists());
    for flags in [
        &["ci", "--recommend", "--budget", "1s"][..],
        &["ci", "--plan", "--recommend"],
        &["ci", "--plan", "--budget", "1s"],
        &["ci", "--plan", "--recommend", "--budget", "0s"],
        &[
            "ci",
            "--plan",
            "--recommend",
            "--budget",
            "18446744073709551615h",
        ],
        &[
            "ci",
            "--plan",
            "--recommend",
            "--budget=1s",
            "--budget",
            "1s",
        ],
        &[
            "ci",
            "--plan",
            "--recommend",
            "--budget=1s",
            "--profile",
            "fast",
        ],
        &[
            "ci",
            "--plan",
            "--recommend",
            "--budget=1s",
            "--compare",
            "fast",
            "strict",
        ],
        &["ci", "--plan", "--recommend", "--budget=1s", "--record"],
        &["ci", "--plan", "--recommend", "--budget=1s", "--fix"],
    ] {
        run(root, flags, 2)?;
    }
    fs::create_dir(root.join("tmp"))?;
    let file = root.join("tmp/soli-ci-history.json");
    let key = format!(
        "{:x}",
        Sha256::digest(empty["candidates"][0]["plan"]["test_plan"]["test_files"].to_string())
    );
    let sample = |profile: &str, ms: u64| {
        serde_json::json!({
            "at":"2026-12-19","status":"verified","selection":"full","source":"a","plan":key,
            "elapsed_ms":ms,"test_ms":ms/2,"tests":1,"cases":[],
            "timing":{"profile":profile,"fixes":false,"steps_ms":{}}
        })
    };
    let mut runs = vec![sample("strict", 100)];
    for n in [0, 50, 100] {
        runs.push(sample("fast", 400 + n));
        runs.push(sample("standard", 900 + n));
    }
    fs::write(
        &file,
        serde_json::to_vec(&serde_json::json!({"schema":1,"runs":runs}))?,
    )?;
    let result = recommend("1s")?;
    assert_eq!(result["recommended_profile"], "standard");
    assert_eq!(result["candidates"][2]["reason"], "low_confidence");
    let narrow = recommend("999ms")?;
    assert_eq!(narrow["recommended_profile"], "fast");
    assert_eq!(narrow["candidates"][1]["reason"], "over_budget");
    assert_eq!(recommend("499ms")?["reason"], "no_eligible_profile");
    runs.extend([sample("strict", 100), sample("strict", 100)]);
    let bytes = serde_json::to_vec(&serde_json::json!({"schema":1,"runs":runs}))?;
    fs::write(&file, &bytes)?;
    assert_eq!(recommend("1s")?["recommended_profile"], "strict");
    fs::write(
        root.join("soli.toml"),
        "[ci.profiles.fast]\ncoverage_min=95\n",
    )?;
    assert_eq!(recommend("1s")?["recommended_profile"], "fast");
    assert_eq!(fs::read(&file)?, bytes);
    assert!(!root.join("tmp/soli-ci-history.lock").exists());
    Ok(())
}

#[test]
fn ci_runs_adaptive_preserves_project_checks_and_fails_closed() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("tests"))?;
    fs::create_dir_all(root.join("app/services"))?;
    fs::write(root.join("tests/a_spec.sl"), "raise(\"PRIVATE_MARKER\")\n")?;
    fs::write(
        root.join("app/services/price.sl"),
        "def price(n: Int)\n  return n >= 10\nend\n",
    )?;
    let manifest = root.join("soli.toml");
    let config="[ci.profiles.standard]\ncoverage_min=85\n[ci.profiles.strict]\ncoverage_min=90\n[ci.mutation]\nmin_score=80\n[ci.profiles.strict.mutation]\nmin_score=75\n";
    fs::write(&manifest, config)?;
    let args = ["ci", "--adaptive", "--budget", "2m"];
    let cold = run(root, &args, 2)?;
    assert_eq!(cold["reason"], "no_eligible_profile");
    assert_eq!(cold["steps"], serde_json::json!([]));
    assert_eq!(
        cold["adaptive"]["candidates"]["fast"],
        "requires_project_coverage"
    );
    assert_eq!(
        cold["adaptive"]["candidates"]["strict"],
        "requires_mutation_checks"
    );
    let blocked = run(
        root,
        &["ci", "--adaptive", "--budget=1s", "--fallback", "fast"],
        2,
    )?;
    assert_eq!(blocked["reason"], "fallback_weakens_project");
    fs::write(
        &manifest,
        format!("{config}[ci.adaptive]\nfallback='project'\n"),
    )?;
    let preview = run(root, &["ci", "--plan", "--adaptive", "--budget=1s"], 0)?;
    assert_eq!(preview["adaptive"]["selected_profile"], "standard");
    assert_eq!(preview["adaptive"]["reason"], "fallback");
    assert_eq!(
        run(
            root,
            &["ci", "--adaptive", "--budget=1s", "--fallback=fail"],
            2
        )?["reason"],
        "no_eligible_profile"
    );
    fs::write(&manifest, "[ci.mutation]\nmin_score=80\n")?;
    assert_eq!(
        run(root, &args, 2)?["adaptive"]["candidates"]["fast"],
        "requires_mutation"
    );
    for flags in [
        &["ci", "--adaptive"][..],
        &["ci", "--adaptive", "--budget=1s", "--fallback", "bad"],
        &["ci", "--adaptive", "--budget=1s", "--fix"],
        &["ci", "--adaptive", "--budget=1s", "--profile", "fast"],
        &["ci", "--adaptive", "--budget=1s", "--recommend", "--plan"],
        &[
            "ci",
            "--adaptive",
            "--budget=1s",
            "--compare",
            "fast",
            "strict",
        ],
        &["ci", "--fallback", "project"],
        &["verify", "--adaptive", "--budget=1s"],
    ] {
        run(root, flags, 2)?;
    }
    assert!(!root.join("tmp").exists());
    Ok(())
}

#[test]
fn ci_runs_calibration_previews_before_recording_and_keeps_failures() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let preview = run(root, &["ci", "--calibrate", "--plan"], 0)?;
    assert_eq!(preview["scope"], "ci_calibration");
    assert_eq!(preview["planned_runs"], 9);
    assert_eq!(preview["recorded_runs"], 0);
    assert_eq!(preview["profiles"][2]["profile"], "strict");
    for flags in [
        &["--samples", "0"][..],
        &["--samples=10"],
        &["--samples", "2", "--samples=3"],
        &["--profile", "auto"],
        &["--watch"],
        &["--adaptive"],
        &["--fix"],
        &["--record"],
        &["--history"],
        &["--calibrate"],
        &["--report-dir", "tmp/report"],
        &["--coverage-min", "101"],
        &["--plan", "--plan"],
    ] {
        let mut args = vec!["ci", "--calibrate"];
        args.extend_from_slice(flags);
        run(root, &args, 2)?;
    }
    assert!(!root.join("tmp").exists());
    let missing = run(
        root,
        &["ci", "--calibrate", "--profile=fast", "--samples", "2"],
        2,
    )?;
    assert_eq!(missing["recorded_runs"], 1);
    let failures = missing["profiles"][0]["runs"][0]["failures"]
        .as_array()
        .ok_or("missing failures")?;
    assert!(failures
        .iter()
        .any(|f| f["id"] == "test" && f["reason"] == "no_tests"));
    assert_eq!(missing["profiles"][0]["estimate"]["samples"], 0);
    let history = root.join("tmp/soli-ci-history.json");
    let before = fs::read(&history)?;
    run(root, &["ci", "--calibrate", "--plan"], 0)?;
    assert_eq!(fs::read(&history)?, before);
    fs::write(&history, "PRIVATE_MARKER")?;
    assert_eq!(
        run(root, &["ci", "--calibrate"], 2)?["reason"],
        "invalid_ci_history"
    );
    assert_eq!(fs::read_to_string(history)?, "PRIVATE_MARKER");
    Ok(())
}

#[test]
fn ci_runs_calibration_supplies_adaptive_timings() -> Test {
    if std::env::var_os("SOLI_TEST_SOLIDB").is_none()
        && !Command::new("solidb")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    {
        solilang::platform::test_skip::skip(
            "solidb-binary",
            "set SOLI_TEST_SOLIDB to exercise calibration",
        );
        return Ok(());
    }
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("tests"))?;
    let spec = root.join("tests/a_spec.sl");
    let source =
        "describe(\"math\") do\n  test(\"adds\") do\n    assert_eq(2 + 2, 4)\n  end\nend\n";
    fs::write(&spec, source)?;
    let result = run(root, &["ci", "--calibrate", "--profile", "strict"], 0)?;
    assert_eq!(result["recorded_runs"], 3);
    assert_eq!(result["profiles"][0]["verified"], 3);
    let estimate = run(
        root,
        &["ci", "--plan", "--estimate", "--profile", "strict"],
        0,
    )?;
    assert_eq!(
        estimate["estimate"]["total"],
        result["profiles"][0]["estimate"]
    );
    assert_eq!(estimate["estimate"]["total"]["samples"], 3);
    fs::write(&spec, source.replace("2 + 2, 4", "2 + 2, 5"))?;
    let failed = run(root, &["ci", "--calibrate", "--samples=2"], 1)?;
    assert_eq!(failed["recorded_runs"], 3);
    assert_eq!(failed["profiles"][2]["verified"], 0);
    assert_eq!(failed["profiles"][2]["estimate"]["samples"], 3);
    assert_eq!(
        failed["profiles"][2]["runs"][0]["failures"][0]["id"],
        "test"
    );
    assert_eq!(
        run(root, &["ci", "--history"], 0)?["runs"]
            .as_array()
            .map(Vec::len),
        Some(6)
    );
    Ok(())
}

#[test]
fn inspect_symbol_limits_rename_to_one_binding_without_writes() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let source="def first(count: Int, step: Int)\n  print(\"😀\", count) # PRIVATE_MARKER\n  return count + step\nend\ndef second(count: Int)\n  return count + 2\nend\n";
    let file = root.join("example.sl");
    fs::write(&file, source)?;
    let inspect = |name: &str, status| {
        run(
            root,
            &[
                "inspect",
                "symbol",
                "example.sl",
                "2",
                "15",
                "--rename",
                name,
            ],
            status,
        )
    };
    let result = inspect("size", 0)?;
    assert_eq!(result["declaration"]["line"], 1);
    assert_eq!(result["declaration"]["column"], 11);
    assert_eq!(result["occurrences"].as_array().map(Vec::len), Some(3));
    assert_eq!(result["occurrences"][1]["column"], 14);
    assert_eq!(result["rename"]["dry_run"], true);
    assert_eq!(inspect("step", 2)?["reason"], "unsafe_rename");
    assert_eq!(inspect("return", 2)?["reason"], "unsafe_rename");
    for path in ["../example.sl", ".env", "target/example.sl"] {
        run(root, &["inspect", "symbol", path, "1", "1"], 2)?;
    }
    run(root, &["inspect", "symbol", "example.sl", "0", "0"], 2)?;
    assert_eq!(fs::read_to_string(file)?, source);
    Ok(())
}
