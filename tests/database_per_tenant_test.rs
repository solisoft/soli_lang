//! One database per tenant, on SQLite files: a main database for the sites, and
//! a `site` connection whose url holds `{tenant}`, chosen per request with
//! `switch_tenant` / `with_tenant`. Driven from Soli code, checked on disk.
#![cfg(feature = "sqlite")]

use std::collections::HashMap;
use std::path::Path;

use solilang::db::registry::registry_test_lock;
use solilang::db::{
    clear_registry_override, set_registry_for_tests, Adapter, ConnectionRegistry, ConnectionSpec,
};

fn sqlite(name: &str, url: String) -> (String, ConnectionSpec) {
    (
        name.to_string(),
        ConnectionSpec {
            name: name.to_string(),
            adapter: Adapter::Sqlite,
            url: Some(url),
            solidb_host: None,
            solidb_database: None,
            solidb_username: None,
            solidb_password: None,
            solidb_api_key: None,
            pool_size: None,
            replicas: Vec::new(),
            replica_delay: None,
        },
    )
}

/// `primary` holds the sites; `site` one file per tenant under `dir/sites`.
fn registry(dir: &Path) -> ConnectionRegistry {
    let connections: HashMap<_, _> = [
        sqlite(
            "primary",
            format!("sqlite://{}/main.sqlite3", dir.display()),
        ),
        sqlite(
            "site",
            format!("sqlite://{}/sites/{{tenant}}.sqlite3", dir.display()),
        ),
    ]
    .into_iter()
    .collect();
    ConnectionRegistry {
        default: "primary".to_string(),
        connections,
        from_file: false,
    }
}

/// Scripts here run on the tree-walker: under the VM no class-body DSL
/// (`connection "site"`) receives its class in a plain script, while `soli
/// serve` loads model files on the tree-walker and runs actions on the VM —
/// which `a_served_app_keeps_each_sites_data_in_its_database` covers.
fn run(source: &str) -> Result<(), String> {
    let (_, result) = solilang::run_with_path_and_coverage(source, None, false, None, None, &[]);
    result.map_err(|e| e.to_string())
}

fn rows(file: &Path, table: &str) -> i64 {
    let conn = rusqlite::Connection::open(file).expect("open");
    conn.query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |r| {
        r.get(0)
    })
    .expect("count")
}

const MODELS: &str = r##"
class Site < Model
end

class Post < Model
  connection "site"
end

def check(label, got, want)
  throw "#{label}: got #{got}, want #{want}" unless got == want
end
"##;

#[test]
fn each_tenant_reads_and_writes_its_own_database() {
    let _lock = registry_test_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().expect("tempdir");
    set_registry_for_tests(registry(dir.path()));
    solilang::db::tenancy::clear();
    let moved = dir.path().join("elsewhere.sqlite3");

    let script = format!(
        "{MODELS}\n{}",
        r##"
Site.create({"key": "acme"})
Site.create({"key": "globex"})

# No tenant chosen: the site connection refuses rather than guessing.
refused = Post.count rescue "refused"
check("no tenant", refused, "refused")
check("no tenant yet", current_tenant(), nil)

switch_tenant("acme")
Post.create({"title": "a1"})
Post.create({"title": "a2"})
check("acme", current_tenant(), "acme")

switch_tenant("globex")
Post.create({"title": "g1"})
check("globex posts", Post.count, 1)

with_tenant("acme") do
  check("acme posts inside with_tenant", Post.count, 2)
  check("acme titles", Post.order("title", "asc").all.map { |p| p.title }.join(","), "a1,a2")
end
check("back to globex", current_tenant(), "globex")
check("globex again", Post.count, 1)

# The main database does not move with the tenant.
check("sites", Site.count, 2)

# A site whose data lives elsewhere brings its own url.
with_tenant("moved", {"url": "MOVED_URL"}) do
  Post.create({"title": "m1"})
  check("moved posts", Post.count, 1)
end

bad = switch_tenant("../etc") rescue "bad key"
check("a key that leaves its directory", bad, "bad key")
check("a refused key leaves the tenant alone", current_tenant(), "globex")

switch_tenant(nil)
check("none again", current_tenant(), nil)
"##
        .replace("MOVED_URL", &format!("sqlite://{}", moved.display()))
    );
    let result = run(&script);
    clear_registry_override();
    result.unwrap_or_else(|e| panic!("the Soli script failed: {e}"));

    let sites = dir.path().join("sites");
    assert_eq!(rows(&sites.join("acme.sqlite3"), "posts"), 2);
    assert_eq!(rows(&sites.join("globex.sqlite3"), "posts"), 1);
    assert_eq!(rows(&moved, "posts"), 1);
    assert!(
        !sites.join("moved.sqlite3").exists(),
        "an explicit url replaces the template"
    );
    assert_eq!(rows(&dir.path().join("main.sqlite3"), "sites"), 2);
    let main = rusqlite::Connection::open(dir.path().join("main.sqlite3")).unwrap();
    let posts_in_main: i64 = main
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'posts'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(posts_in_main, 0, "no tenant data in the main database");
}

/// A tenant database has no checkpointer thread, and the hook that wakes one
/// had replaced SQLite's automatic checkpoint: its WAL grew with every write.
#[test]
fn a_tenant_database_is_checkpointed() -> Result<(), Box<dyn std::error::Error>> {
    let _lock = registry_test_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir()?;
    set_registry_for_tests(registry(dir.path()));
    solilang::db::tenancy::clear();
    let result = run(&format!(
        "{MODELS}\n{}",
        r##"
body = "x" * 3000
with_tenant("busy") do
  6000.times { |i| Post.create({"body": body}) }
end
"##
    ));
    clear_registry_override();
    solilang::db::tenancy::clear();
    result?;
    // The pool is still open: closing it would checkpoint.
    let wal = std::fs::metadata(dir.path().join("sites/busy.sqlite3-wal"))?.len();
    assert!(wal < 20_000_000, "a WAL of {wal} bytes");
    Ok(())
}

#[test]
fn with_tenant_puts_the_tenant_back_when_the_block_raises() {
    let _lock = registry_test_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().expect("tempdir");
    set_registry_for_tests(registry(dir.path()));
    solilang::db::tenancy::clear();
    let result = run(&format!(
        "{MODELS}\n{}",
        r##"
switch_tenant("acme")
caught = nil
try
  with_tenant("globex") do
    throw "boom"
  end
catch e
  caught = "caught"
end
check("raised", caught, "caught")
check("tenant restored", current_tenant(), "acme")

missing = nil
try
  with_tenant("globex")
catch e
  missing = "no block"
end
check("a block is required", missing, "no block")
"##
    ));
    clear_registry_override();
    solilang::db::tenancy::clear();
    result.unwrap_or_else(|e| panic!("the Soli script failed: {e}"));
}

// ---------------------------------------------------------------------------
// Through `soli serve`: the middleware picks the site, actions run on the VM,
// one worker serves every request in turn, and a job runs under the tenant it
// was enqueued under.
// ---------------------------------------------------------------------------

fn write(root: &Path, path: &str, body: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, body).unwrap();
}

fn served_app(root: &Path) {
    write(
        root,
        "config/database.toml",
        r#"default = "primary"

[connections.primary]
adapter = "sqlite"
url = "sqlite://db/main.sqlite3"

[connections.site]
adapter = "sqlite"
url = "sqlite://db/sites/{tenant}.sqlite3"
"#,
    );
    write(
        root,
        "config/routes.sl",
        r#"get("/posts", "posts#index")
post("/posts", "posts#create")
post("/later", "posts#later")
get("/whoami", "posts#whoami")
"#,
    );
    write(root, "app/models/site.sl", "class Site < Model\nend\n");
    write(
        root,
        "app/models/post.sl",
        "class Post < Model\n  connection \"site\"\nend\n",
    );
    write(
        root,
        "app/middleware/site.sl",
        r#"# order: 10
def choose_site(req)
  key = req["headers"]["x-site"]
  switch_tenant(key) unless key.blank?
  req
end
"#,
    );
    write(
        root,
        "app/jobs/stamp_job.sl",
        r#"class StampJob
  static def perform(args: Hash)
    Post.create({"title": "from job #{current_tenant()}"})
  end
end
"#,
    );
    write(
        root,
        "app/controllers/posts_controller.sl",
        r#"class PostsController < Controller
  # GET /posts
  def index(req)
    titles = Post.order("title", "asc").all.map { |p| p.title }
    render_json({"tenant": current_tenant(), "titles": titles})
  end

  # POST /posts
  def create(req)
    Post.create({"title": params["title"]})
    render_json({"tenant": current_tenant(), "count": Post.count})
  end

  # POST /later
  def later(req)
    StampJob.perform_later({})
    render_json({"queued": current_tenant()})
  end

  # GET /whoami
  def whoami(req)
    render_json({"tenant": current_tenant()})
  end
end
"#,
    );
}

struct Server(std::process::Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(root: &Path) -> Server {
    let port = port_not_given_before();
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
        .arg("serve")
        .arg(root)
        .arg("--port")
        .arg(port.to_string())
        .arg("--workers")
        .arg("1")
        // `sqlite://db/…` is relative to the working directory, as for an app
        // run from its own folder.
        .current_dir(root)
        .env("SOLI_SESSION_SECRET", "tenant-test-secret-0123456789abcdef")
        .env("SOLI_FAIL_ON_VM_DEMOTION", "1")
        .env("SOLI_JOBS_POLL_MS", "100")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn soli serve");
    let server = Server(child, port);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if ureq::get(&format!("http://127.0.0.1:{port}/whoami"))
            .call()
            .is_ok()
        {
            return server;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("soli serve did not answer on {port}");
}

fn call(
    server: &Server,
    method: &str,
    path: &str,
    site: Option<&str>,
    body: Option<&str>,
) -> (u16, serde_json::Value) {
    let mut request = ureq::request(method, &format!("http://127.0.0.1:{}{path}", server.1));
    if let Some(site) = site {
        request = request.set("X-Site", site);
    }
    let response = match body {
        Some(body) => request
            .set("Content-Type", "application/json")
            .send_string(body),
        None => request.call(),
    };
    let response = match response {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(e) => panic!("{method} {path}: {e}"),
    };
    let status = response.status();
    let text = response.into_string().unwrap_or_default();
    (
        status,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
    )
}

#[test]
fn a_served_app_keeps_each_sites_data_in_its_database() {
    let dir = tempfile::tempdir().expect("tempdir");
    served_app(dir.path());
    let server = serve(dir.path());

    for (site, title) in [("acme", "a1"), ("acme", "a2"), ("globex", "g1")] {
        let (status, body) = call(
            &server,
            "POST",
            "/posts",
            Some(site),
            Some(&format!(r#"{{"title": "{title}"}}"#)),
        );
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["tenant"], site);
    }
    let (_, acme) = call(&server, "GET", "/posts", Some("acme"), None);
    assert_eq!(acme["titles"], serde_json::json!(["a1", "a2"]));
    let (_, globex) = call(&server, "GET", "/posts", Some("globex"), None);
    assert_eq!(globex["titles"], serde_json::json!(["g1"]));

    // The one worker last served globex: a request that chooses no site
    // starts with none, and a site-data read refuses instead of answering
    // with globex's rows.
    let (status, whoami) = call(&server, "GET", "/whoami", None, None);
    assert_eq!(status, 200);
    assert_eq!(whoami["tenant"], serde_json::Value::Null);
    let (status, _) = call(&server, "GET", "/posts", None, None);
    assert!(status >= 500, "a site read without a site: {status}");

    // A job enqueued under acme runs under acme.
    let (status, queued) = call(&server, "POST", "/later", Some("acme"), Some("{}"));
    assert_eq!(status, 200, "{queued}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let (_, acme) = call(&server, "GET", "/posts", Some("acme"), None);
        if acme["titles"]
            .as_array()
            .is_some_and(|t| t.iter().any(|t| t == "from job acme"))
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the job never ran under acme: {acme}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let (_, globex) = call(&server, "GET", "/posts", Some("globex"), None);
    assert_eq!(
        globex["titles"],
        serde_json::json!(["g1"]),
        "nothing leaked into globex"
    );

    let db = dir.path().join("db");
    assert_eq!(rows(&db.join("sites/acme.sqlite3"), "posts"), 3);
    assert_eq!(rows(&db.join("sites/globex.sqlite3"), "posts"), 1);
}

// ---------------------------------------------------------------------------
// SoliDB: a `database` with `{tenant}` in it. Needs a server, like the native
// driver test: `SOLIDB_DRIVER_TEST_HOST=127.0.0.1:16745` (admin/admin unless
// SOLIDB_USERNAME / SOLIDB_PASSWORD say otherwise). Skipped without one, and
// failed instead under `SOLI_REQUIRE_DB=1`, which CI sets.
// ---------------------------------------------------------------------------

fn solidb_server() -> Option<String> {
    match std::env::var("SOLIDB_DRIVER_TEST_HOST") {
        Ok(host) if !host.is_empty() => Some(host),
        _ => {
            solilang::platform::test_skip::skip("solidb", "SOLIDB_DRIVER_TEST_HOST is unset");
            None
        }
    }
}

fn solidb_auth() -> String {
    use base64::Engine;
    let user = std::env::var("SOLIDB_USERNAME").unwrap_or_else(|_| "admin".into());
    let pass = std::env::var("SOLIDB_PASSWORD").unwrap_or_else(|_| "admin".into());
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
    )
}

fn solidb_databases(host: &str) -> Vec<String> {
    let Ok(response) = ureq::get(&format!("http://{host}/_api/databases"))
        .set("Authorization", &solidb_auth())
        .call()
    else {
        return Vec::new();
    };
    let body: serde_json::Value = response.into_json().unwrap_or_default();
    body["databases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|name| name.as_str().map(str::to_string))
        .collect()
}

/// Documents in `collection` of `database`, or 0 when either is missing.
fn solidb_count(host: &str, database: &str, collection: &str) -> i64 {
    let url = format!("http://{host}/_api/database/{database}/collection");
    let Ok(response) = ureq::get(&url).set("Authorization", &solidb_auth()).call() else {
        return 0;
    };
    let body: serde_json::Value = response.into_json().unwrap_or_default();
    body["collections"]
        .as_array()
        .and_then(|all| all.iter().find(|c| c["name"] == collection))
        .and_then(|c| c["count"].as_i64())
        .unwrap_or(0)
}

#[test]
fn solidb_tenants_get_a_database_each() {
    let Some(host) = solidb_server() else { return };
    let _lock = registry_test_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let prefix = format!("soli_tenancy_test_{}", std::process::id());
    let main = format!("{prefix}_main");
    // The ORM reads its SoliDB host and default database from the environment.
    std::env::set_var("SOLIDB_HOST", format!("http://{host}"));
    std::env::set_var("SOLIDB_DATABASE", &main);

    let solidb = |name: &str, database: String| {
        (
            name.to_string(),
            ConnectionSpec {
                name: name.to_string(),
                adapter: Adapter::Solidb,
                url: None,
                solidb_host: Some(format!("http://{host}")),
                solidb_database: Some(database),
                solidb_username: None,
                solidb_password: None,
                solidb_api_key: None,
                pool_size: None,
                replicas: Vec::new(),
                replica_delay: None,
            },
        )
    };
    set_registry_for_tests(ConnectionRegistry {
        default: "primary".to_string(),
        connections: [
            solidb("primary", main.clone()),
            solidb("site", format!("{prefix}_{{tenant}}")),
        ]
        .into_iter()
        .collect(),
        from_file: false,
    });
    solilang::db::tenancy::clear();

    let result = run(r##"
class TenancySite < Model
end

class TenancyPost < Model
  connection "site"
end

def check(label, got, want)
  throw "#{label}: got #{got}, want #{want}" unless got == want
end

TenancySite.create({"key": "acme"})
switch_tenant("acme")
TenancyPost.create({"title": "a1"})
TenancyPost.create({"title": "a2"})
switch_tenant("globex")
TenancyPost.create({"title": "g1"})
check("globex", TenancyPost.count, 1)
with_tenant("acme") do
  check("acme", TenancyPost.count, 2)
end
chain = TenancyPost.where({"title": "g1"})
switch_tenant(nil)
check("sites", TenancySite.count, 1)

def refused(label, &block)
  raised = ""
  begin
    block()
  rescue e
    raised = str(e)
  end
  throw "#{label}: raised #{raised}" unless raised.include?("choose one first")
end

refused("count") { TenancyPost.count }
refused("a chain") { TenancyPost.where({"title": "g1"}).all }
refused("a chain built under a tenant") { chain.all }
refused("find") { TenancyPost.find("x") }
refused("create") { TenancyPost.create({"title": "none"}) }
refused("transaction") { TenancyPost.transaction { 1 } }
"##);
    let template = solidb_databases(&host)
        .into_iter()
        .filter(|name| name.starts_with(&prefix) && name.contains("{tenant}"))
        .collect::<Vec<_>>();
    solilang::db::tenancy::clear();
    clear_registry_override();

    let counts = (
        solidb_count(&host, &main, "tenancy_sites"),
        solidb_count(&host, &main, "tenancy_posts"),
        solidb_count(&host, &format!("{prefix}_acme"), "tenancy_posts"),
        solidb_count(&host, &format!("{prefix}_globex"), "tenancy_posts"),
    );
    for database in [
        main.clone(),
        format!("{prefix}_acme"),
        format!("{prefix}_globex"),
    ] {
        let _ = ureq::delete(&format!("http://{host}/_api/database/{database}"))
            .set("Authorization", &solidb_auth())
            .call();
    }
    result.expect("the Soli script failed against SoliDB");
    assert!(
        template.is_empty(),
        "no tenant, yet a database: {template:?}"
    );
    assert_eq!(
        counts,
        (1, 0, 2, 1),
        "(main sites, main posts, acme posts, globex posts)"
    );
}

const TENANT_SPEC: &str = r##"
describe("tenants") do
  before_each(fn() {
    ["lome", "kara"].each do |site|
      with_tenant(site) do
        Probe.delete_all
      end
    end
  })

  test("a spec and its server share a tenant, and tenants nothing") do
    with_tenant("lome") do
      Probe.create({"code": "a"})
    end
    with_tenant("kara") do
      assert_eq(Probe.count, 0)
    end
    assert_eq(res_json(get("/probes/lome"))["count"], 1)
    assert_eq(res_json(get("/probes/kara"))["count"], 0)
  end

  test("the tenant's migrations ran") do
    with_tenant("lome") do
      Probe.create({"code": "a"})
      Probe.create({"code": "a"})
      assert_eq(Probe.count, 1)
    end
  end

  test("a database the tenant brings is not the real one") do
    with_tenant("lome", {"database": "PREFIX_real"}) do
      Probe.create({"code": "b"})
      assert_eq(Probe.count, 1)
      Probe.delete_all
    end
  end

  test("no tenant raises, on the server too") do
    assert_raises("choose one first") do
      Probe.count
    end
    allow_server_errors()
    assert_eq(res_status(get("/probes_bare")), 500)
  end
end
"##;

/// `soli test` on an application with a SoliDB database per tenant: its specs
/// reach databases of the test run's own, which go at its end, and no other.
#[test]
fn a_test_run_keeps_its_tenant_databases_to_itself() {
    let Some(host) = solidb_server() else { return };
    let dir = tempfile::tempdir().expect("a temporary folder");
    let root = dir.path();
    let prefix = format!("soli_tenant_specs_{}", std::process::id());
    let user = std::env::var("SOLIDB_USERNAME").unwrap_or_else(|_| "admin".into());
    let pass = std::env::var("SOLIDB_PASSWORD").unwrap_or_else(|_| "admin".into());
    write(
        root,
        ".env.test",
        &format!(
            "SOLIDB_HOST=http://{host}\nSOLIDB_DATABASE={prefix}_test\n\
             SOLIDB_USERNAME={user}\nSOLIDB_PASSWORD={pass}\n"
        ),
    );
    write(
        root,
        "soli.toml",
        "[package]\nname = \"tenantspecs\"\nversion = \"0.1.0\"\n",
    );
    // One template derives from SOLIDB_DATABASE, the other names real databases.
    write(
        root,
        "config/database.toml",
        &format!(
            "default = \"primary\"\n\n[connections.primary]\nadapter = \"solidb\"\n\
             database = \"${{SOLIDB_DATABASE}}\"\n\n[connections.diocese]\n\
             adapter = \"solidb\"\ndatabase = \"{prefix}_{{tenant}}\"\n"
        ),
    );
    write(
        root,
        "config/routes.sl",
        "get(\"/probes/:site\", \"probes#index\")\nget(\"/probes_bare\", \"probes#bare\")\n",
    );
    write(
        root,
        "app/models/probe.sl",
        "class Probe < Model\n  connection \"diocese\"\nend\n",
    );
    write(
        root,
        "app/controllers/probes_controller.sl",
        "class ProbesController < Controller\n  # GET /probes/:site\n  def index\n    \
         switch_tenant(params[\"site\"])\n    render_json({\"count\": Probe.count})\n  end\n\n  \
         # GET /probes_bare\n  def bare\n    render_json({\"count\": Probe.count})\n  end\nend\n",
    );
    write(
        root,
        "db/migrations/20260101000000_probes.sl",
        "connection \"diocese\"\n\ndef up(db)\n  db.create_collection(\"probes\")\n  \
         db.create_index(\"probes\", \"idx_probes_code\", [\"code\"], {\"unique\": true})\nend\n\n\
         def down(db)\n  db.drop_collection(\"probes\")\nend\n",
    );
    let spec = TENANT_SPEC.replace("PREFIX", &prefix);
    write(root, "tests/one_spec.sl", &spec);
    write(root, "tests/two_spec.sl", &spec);

    // What a cleanup by prefix would take, and what an interrupted run left.
    let kept = [
        format!("{prefix}_lome"),
        format!("{prefix}_real"),
        format!("{prefix}_test_backup"),
        format!("{prefix}_test_app__tenant__diocese__lome"),
    ];
    let stale = format!("{prefix}_w5_test__tenant__diocese__old");
    for name in kept.iter().chain([&stale]) {
        ureq::post(&format!("http://{host}/_api/database"))
            .set("Authorization", &solidb_auth())
            .send_json(serde_json::json!({ "name": name }))
            .expect("a database is created");
    }

    let mut runs = Vec::new();
    for args in [
        &["--jobs", "1"][..],
        &["--jobs", "2"],
        &["--jobs", "1", "--engine", "vm"],
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
            .args(["test", "tests", "--no-coverage"])
            .args(args)
            .current_dir(root)
            .env("SOLI_TEST_DROP_DB", "1")
            .env_remove("SOLI_TEST_SOLIDB_HOST")
            .env_remove("SOLIDB_HOST")
            .env_remove("SOLIDB_DATABASE")
            .output()
            .expect("soli test runs");
        runs.push((
            args,
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned()
                + &String::from_utf8_lossy(&output.stderr),
        ));
    }

    let mut left: Vec<String> = solidb_databases(&host)
        .into_iter()
        .filter(|name| name.starts_with(&prefix))
        .collect();
    left.sort();
    let touched: Vec<i64> = kept
        .iter()
        .map(|name| solidb_count(&host, name, "probes"))
        .collect();
    for name in &left {
        let _ = ureq::delete(&format!("http://{host}/_api/database/{name}"))
            .set("Authorization", &solidb_auth())
            .call(); // ignored: the tidying of a test
    }

    for (args, passed, output) in runs {
        assert!(passed && output.contains("8 tests"), "{args:?}:\n{output}");
        assert!(!output.contains("falling back"), "{args:?}:\n{output}");
    }
    let mut expected = kept.to_vec();
    expected.sort();
    assert_eq!(left, expected);
    assert_eq!(touched, [0; 4]);
}

/// A free port no other test of this binary was given: the tests run side
/// by side, and a port released by one could be handed to another while the
/// first server was still going down.
fn port_not_given_before() -> u16 {
    static TAKEN: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
    loop {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .map(|addr| addr.port())
            .expect("a free port");
        let mut taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
        if !taken.contains(&port) {
            taken.push(port);
            return port;
        }
    }
}
