//! OpenAPI documents: `openapi(name, options, -> { … })` in `config/routes.sl`.
//!
//! Boots `soli serve` on a small app with a public `v1` document, a private
//! `admin` one and two routes in neither, and checks what each endpoint
//! serves with the endpoints off (production) and on (`SOLI_OPENAPI=1`).

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ROUTES: &str = r#"
openapi("v1", {"title": "API v1", "version": "1.0", "description": "The public API.", "public": true}, -> {
  namespace("api/v1", -> {
    get("/posts", "posts#index")
    get("/posts/:id", "posts#show")
  })
})

openapi("admin", -> {
  get("/admin/stats", "stats#index")
})

get("/", "home#index")
get("/about", "home#about")
"#;

fn write_app(dir: &Path, routes: &str) {
    for sub in ["app/controllers", "app/models", "app/views", "config"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    std::fs::write(dir.join("config/routes.sl"), routes).unwrap();
    std::fs::write(
        dir.join("app/controllers/posts_controller.sl"),
        "class PostsController < Controller\n  # List posts.\n  # @query page Int  Page number\n  def index\n    render_json([])\n  end\n\n  def show\n    render_json({\"id\": params[\"id\"]})\n  end\nend\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("app/controllers/stats_controller.sl"),
        "class StatsController < Controller\n  def index\n    render_json({\"users\": 3})\n  end\nend\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("app/controllers/home_controller.sl"),
        "class HomeController < Controller\n  def index\n    render_text(\"home\")\n  end\n\n  def about\n    render_text(\"about\")\n  end\nend\n",
    )
    .unwrap();
}

struct Server {
    child: Child,
    port: u16,
}

impl Server {
    fn start(dir: &Path, openapi: Option<&str>) -> Self {
        let port = port_not_given_before();
        let mut command = Command::new(env!("CARGO_BIN_EXE_soli"));
        command
            .arg("serve")
            .arg(dir)
            .arg("--port")
            .arg(port.to_string())
            .arg("--workers")
            .arg("1")
            .env_remove("SOLI_OPENAPI")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(value) = openapi {
            command.env("SOLI_OPENAPI", value);
        }
        let server = Server {
            child: command.spawn().expect("spawn soli serve"),
            port,
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        while server.status("/up") != 200 {
            assert!(Instant::now() < deadline, "the server never answered /up");
            std::thread::sleep(Duration::from_millis(100));
        }
        server
    }

    fn get(&self, path: &str) -> (u16, String) {
        match ureq::get(&format!("http://127.0.0.1:{}{}", self.port, path))
            .timeout(Duration::from_secs(5))
            .call()
        {
            Ok(resp) => {
                let status = resp.status();
                (status, resp.into_string().unwrap_or_default())
            }
            Err(ureq::Error::Status(code, resp)) => (code, resp.into_string().unwrap_or_default()),
            Err(_) => (0, String::new()),
        }
    }

    fn status(&self, path: &str) -> u16 {
        self.get(path).0
    }

    fn json(&self, path: &str) -> serde_json::Value {
        let (status, body) = self.get(path);
        assert_eq!(status, 200, "{path}: {body}");
        serde_json::from_str(&body).expect("JSON")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn paths(spec: &serde_json::Value) -> Vec<String> {
    let mut paths: Vec<String> = spec["paths"]
        .as_object()
        .expect("paths")
        .keys()
        .cloned()
        .collect();
    paths.sort();
    paths
}

#[test]
fn a_public_document_is_served_where_the_endpoints_are_off() {
    let dir = tempfile::tempdir().unwrap();
    write_app(dir.path(), ROUTES);
    let server = Server::start(dir.path(), None);

    let v1 = server.json("/openapi/v1.json");
    assert_eq!(v1["info"]["title"], "API v1");
    assert_eq!(v1["info"]["version"], "1.0");
    assert_eq!(v1["info"]["description"], "The public API.");
    assert_eq!(paths(&v1), ["/api/v1/posts", "/api/v1/posts/{id}"]);
    assert_eq!(server.status("/openapi/v1"), 200);

    // The private document, and the merged one, stay out of reach.
    assert_eq!(server.status("/openapi/admin.json"), 404);
    assert_eq!(server.status("/openapi/admin"), 404);
    assert_eq!(server.status("/openapi.json"), 404);

    // The reference offers the public document only.
    let (status, page) = server.get("/openapi");
    assert_eq!(status, 200);
    assert!(page.contains("/openapi/v1.json"), "{page}");
    assert!(!page.contains("/openapi/admin.json"), "{page}");
    assert!(page.contains("Search endpoints"));
    assert!(!page.contains("cdn.jsdelivr.net"));
    assert!(!page.contains("<script src="));
}

#[test]
fn with_the_endpoints_on_every_document_is_served_and_the_rest_left_out() {
    let dir = tempfile::tempdir().unwrap();
    write_app(dir.path(), ROUTES);
    let server = Server::start(dir.path(), Some("1"));

    let admin = server.json("/openapi/admin.json");
    assert_eq!(
        admin["info"]["title"], "admin",
        "the name is the default title"
    );
    assert_eq!(paths(&admin), ["/admin/stats"]);

    // `/` and `/about` are in no document, so in no spec.
    let merged = server.json("/openapi.json");
    assert_eq!(
        paths(&merged),
        ["/admin/stats", "/api/v1/posts", "/api/v1/posts/{id}"]
    );

    let (_, page) = server.get("/openapi");
    assert!(
        page.contains("/openapi/v1.json") && page.contains("/openapi/admin.json"),
        "{page}"
    );

    // A name no document has is the application's, not a 404 of ours.
    assert_eq!(server.status("/openapi/nope.json"), 404);
}

/// What `permit` lists comes with the type the model declares for it.
#[test]
fn a_body_has_the_types_of_the_typed_model() {
    let dir = tempfile::tempdir().unwrap();
    write_app(
        dir.path(),
        "post(\"/posts\", \"posts#create\")\npost(\"/drafts\", \"drafts#create\")\n",
    );
    let controller = |name: &str| {
        format!("class {name}Controller < Controller\n  # POST /\n  def create\n    permit(params, {{\"title\": true, \"views\": true, \"ratio\": true, \"live\": true, \"price\": true, \"at\": true, \"tags\": [], \"free\": true}})\n  end\nend\n")
    };
    for (file, name) in [("posts", "Posts"), ("drafts", "Drafts")] {
        std::fs::write(
            dir.path()
                .join(format!("app/controllers/{file}_controller.sl")),
            controller(name),
        )
        .unwrap();
    }
    std::fs::write(
        dir.path().join("app/models/post.sl"),
        "class Post < Model\n  title: String\n  views: Int\n  ratio: Float\n  live: Bool\n  price: Decimal\n  at: DateTime\n  tags: String\nend\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("app/models/draft.sl"),
        "class Draft < Model\nend\n",
    )
    .unwrap();
    let server = Server::start(dir.path(), Some("1"));
    let spec = server.json("/openapi.json");
    let properties = |path: &str| {
        spec["paths"][path]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["properties"]
            .clone()
    };
    assert_eq!(
        properties("/posts"),
        serde_json::json!({
            "title": { "type": "string" },
            "views": { "type": "integer" },
            "ratio": { "type": "number" },
            "live": { "type": "boolean" },
            "price": { "type": "string", "format": "decimal" },
            "at": { "type": "string", "format": "date-time" },
            // The shape `permit` gives says more than the field's type.
            "tags": { "type": "array", "items": {} },
            "free": {},
        })
    );
    assert_eq!(properties("/drafts")["views"], serde_json::json!({}));
}

#[test]
fn an_app_without_documents_keeps_every_route() {
    let dir = tempfile::tempdir().unwrap();
    write_app(
        dir.path(),
        "get(\"/\", \"home#index\")\nget(\"/api/posts\", \"posts#index\")\n",
    );
    let server = Server::start(dir.path(), Some("1"));
    assert_eq!(paths(&server.json("/openapi.json")), ["/", "/api/posts"]);
}

/// `soli routes` runs `config/routes.sl` the way the server boots it.
fn routes_error(routes: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    write_app(dir.path(), routes);
    let out = Command::new(env!("CARGO_BIN_EXE_soli"))
        .arg("routes")
        .current_dir(dir.path())
        .output()
        .expect("run soli routes");
    assert!(!out.status.success(), "routes.sl should be refused");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn documents_do_not_nest() {
    let err = routes_error(
        "openapi(\"a\", -> {\n  openapi(\"b\", -> {\n    get(\"/x\", \"home#index\")\n  })\n})\n",
    );
    assert!(err.contains("documents do not nest"), "{err}");
}

#[test]
fn an_unknown_option_or_a_bad_name_is_refused() {
    let err = routes_error(
        "openapi(\"v1\", {\"titel\": \"x\"}, -> {\n  get(\"/x\", \"home#index\")\n})\n",
    );
    assert!(err.contains("unknown option \"titel\""), "{err}");

    let err = routes_error("openapi(\"api v1\", -> {\n  get(\"/x\", \"home#index\")\n})\n");
    assert!(err.contains("is not a document name"), "{err}");
}

#[test]
fn servers_accept_a_url_a_list_of_urls_or_hashes() {
    let dir = tempfile::tempdir().unwrap();
    write_app(
        dir.path(),
        r#"
openapi("one", {"servers": "https://api.example.com"}, -> {
  get("/a", "home#index")
})
openapi("many", {"servers": ["https://api.example.com", "  ", "https://staging.example.com"]}, -> {
  get("/b", "home#index")
})
openapi("hashes", {"servers": [{"url": "https://api.example.com", "description": "Production"}, {"url": ""}]}, -> {
  get("/c", "home#index")
})
openapi("none", -> {
  get("/d", "home#index")
})
"#,
    );
    let server = Server::start(dir.path(), Some("1"));

    assert_eq!(
        server.json("/openapi/one.json")["servers"],
        serde_json::json!([{ "url": "https://api.example.com" }])
    );
    assert_eq!(
        server.json("/openapi/many.json")["servers"],
        serde_json::json!([
            { "url": "https://api.example.com" },
            { "url": "https://staging.example.com" }
        ]),
        "a blank URL is skipped"
    );
    assert_eq!(
        server.json("/openapi/hashes.json")["servers"],
        serde_json::json!([{ "url": "https://api.example.com", "description": "Production" }])
    );
    assert!(
        server.json("/openapi/none.json").get("servers").is_none(),
        "no servers option, no servers key"
    );
}

#[test]
fn a_malformed_server_is_refused() {
    let err = routes_error(
        "openapi(\"v1\", {\"servers\": [42]}, -> {\n  get(\"/x\", \"home#index\")\n})\n",
    );
    assert!(
        err.contains("\"servers\" entries must be URL strings"),
        "{err}"
    );

    let err = routes_error(
        "openapi(\"v1\", {\"servers\": [{\"uri\": \"https://x\"}]}, -> {\n  get(\"/x\", \"home#index\")\n})\n",
    );
    assert!(err.contains("unknown server key \"uri\""), "{err}");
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

#[test]
fn contracts_follow_references_only_in_the_selected_document() {
    let dir = tempfile::tempdir().unwrap();
    write_app(dir.path(), ROUTES);
    std::fs::write(
        dir.path().join("app/models/contracts.sl"),
        r#"
struct Author
  # @description Display name
  # @example "Ada"
  name: String(min_length: 1)
  rank: Int(1..5) = 1
  role: String(one_of: ["editor", "guest"])?
  manager: Author?
end
struct PostInput
  authors: Array<Author>
end
struct PrivateStats
  total: Int
end
"#,
    )
    .unwrap();
    for (file, tag) in [
        (
            "posts",
            "# @body PostInput\n  # @response 200 Array<Author>",
        ),
        ("stats", "# @response 200 PrivateStats"),
    ] {
        let path = dir
            .path()
            .join(format!("app/controllers/{file}_controller.sl"));
        let src = std::fs::read_to_string(&path)
            .unwrap()
            .replace("def index", &format!("{tag}\n  def index"));
        std::fs::write(path, src).unwrap();
    }
    let routes = ROUTES.replace("get(\"/posts\",", "post(\"/posts\",");
    std::fs::write(dir.path().join("config/routes.sl"), routes).unwrap();
    let server = Server::start(dir.path(), Some("1"));
    let v = server.json("/openapi/v1.json");
    assert_eq!(v["openapi"], "3.1.0");
    let op = &v["paths"]["/api/v1/posts"]["post"];
    assert_eq!(
        op["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/PostInput",
        "{v}"
    );
    assert_eq!(
        op["responses"]["200"]["content"]["application/json"]["schema"]["items"]["$ref"],
        "#/components/schemas/Author"
    );
    let schemas = &v["components"]["schemas"];
    assert!(schemas.get("PrivateStats").is_none());
    assert_eq!(
        schemas["Author"]["properties"]["name"]["description"],
        "Display name"
    );
    assert_eq!(
        schemas["Author"]["properties"]["name"]["examples"][0],
        "Ada"
    );
    let fields = &schemas["Author"]["properties"];
    assert_eq!(fields["name"]["minLength"], 1);
    assert_eq!(
        fields["rank"],
        serde_json::json!({"type": "integer", "minimum": 1, "maximum": 5})
    );
    assert_eq!(
        fields["role"]["enum"],
        serde_json::json!(["editor", "guest", null])
    );
    assert_eq!(
        schemas["PostInput"]["properties"]["authors"]["items"]["$ref"],
        "#/components/schemas/Author"
    );
    assert_eq!(
        server.json("/openapi.json")["components"]["schemas"]
            .as_object()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn response_assertions_hold_each_constraint_of_a_field() {
    use serde_json::json;
    use solilang::serve::openapi::validation::response;
    for (schema, accepted, refused, keyword) in [
        (json!({"minimum": 1}), json!(1), json!(0), "minimum 1"),
        (json!({"maximum": 9}), json!(9), json!(9.5), "maximum 9"),
        (
            json!({"exclusiveMaximum": 1}),
            json!(0.99),
            json!(1),
            "exclusiveMaximum 1",
        ),
        (
            json!({"minLength": 2}),
            json!("éà"),
            json!("é"),
            "minLength 2",
        ),
        (
            json!({"maxLength": 2}),
            json!("éà"),
            json!("éàü"),
            "maxLength 2",
        ),
        (json!({"minItems": 1}), json!([0]), json!([]), "minItems 1"),
        (
            json!({"maxItems": 1}),
            json!([0]),
            json!([0, 1]),
            "maxItems 1",
        ),
        (
            json!({"enum": ["open", null]}),
            json!(null),
            json!("closed"),
            "enum [\"open\",null]",
        ),
        (json!({"enum": [1, 2]}), json!(1.0), json!(3), "enum [1,2]"),
        (
            json!({"pattern": "^[A-Z]+$"}),
            json!("AB"),
            json!("Ab"),
            "pattern \"^[A-Z]+$\"",
        ),
    ] {
        let spec = json!({"paths":{"/v":{"get":{"responses":{"200":{"content":{"application/json":{"schema": schema}}}}}}}});
        // The body as it is received: a JSON text.
        let answer = |value: &serde_json::Value| {
            response(&spec, "GET", "/v", 200, &json!(value.to_string()))
        };
        assert_eq!(answer(&accepted), Ok(()), "{keyword}");
        assert_eq!(answer(&refused), Err(format!("response: breaks {keyword}")));
    }
}

#[test]
fn response_assertions_reject_an_invalid_nested_value_or_status() {
    use serde_json::json;
    use solilang::serve::openapi::validation::response;
    let schema = json!({"type":"object","properties":{"qty":{"type":"integer"}},"required":["qty"],"additionalProperties":false});
    let spec = json!({"paths":{"/lines":{"get":{"responses":{"200":{"content":{"application/json":{"schema":{"type":"array","items":{"$ref":"#/components/schemas/Line"}}}}}}}}},"components":{"schemas":{"Line":schema}}});
    for bad in [
        json!([{"qty":"1"}]),
        json!([{}]),
        json!([{"qty":1,"extra":false}]),
    ] {
        assert!(response(&spec, "GET", "/lines", 200, &bad)
            .unwrap_err()
            .contains("response[0]."));
    }
    assert!(response(&spec, "get", "/lines", 404, &json!([])).is_err());
    assert!(response(&spec, "get", "/lines", 200, &json!("not JSON")).is_err());
}

#[test]
fn the_embedded_reference_escapes_document_titles() {
    let title = r#"</title><script>alert("bad")</script>"#;
    let page = solilang::serve::openapi::ui_page_for("/openapi.json", title);
    assert!(!page.contains(title));
    assert!(page.contains("&lt;/title&gt;"));
    assert!(page.contains("/openapi.json"));
    assert!(!page.contains("SOURCES_JSON"));
}

#[test]
fn generated_soli_client_calls_the_documented_server() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), ROUTES);
    let server = Server::start(dir.path(), Some("1"));
    let client = tempfile::tempdir()?;
    let root = client.path();
    let spec = server.json("/openapi/v1.json");
    std::fs::write(root.join("v1.json"), spec.to_string())?;
    let generated = Command::new(env!("CARGO_BIN_EXE_soli"))
        .current_dir(root)
        .env("SOLI_NO_PIN", "1")
        .args(["openapi", "--soli", "v1.json"])
        .output()?;
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    std::fs::write(root.join("client.sl"), generated.stdout)?;
    let address = format!("127.0.0.1:{}", server.port);
    std::fs::write(
        root.join("main.sl"),
        format!(
            r#"import {{ SoliClient }} from "./client"
api = SoliClient.new("http://{address}")
post = api.get_posts_show({{"path": {{"id": 42}}}})
print(JSON.stringify(post))
"#
        ),
    )?;
    let result = Command::new(env!("CARGO_BIN_EXE_soli"))
        .current_dir(root)
        .env("SOLI_NO_PIN", "1")
        .env("SOLI_HTTP_ALLOW_HOSTS", address)
        .arg("main.sl")
        .output()?;
    assert!(
        result.status.success(),
        "{} {spec}",
        String::from_utf8_lossy(&result.stderr)
    );
    let post: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(post["id"], "42");
    Ok(())
}
