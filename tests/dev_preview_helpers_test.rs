//! The dev previews (`/__soli/mailers/…`, `/__soli/components/…`) render with
//! the app's view helpers.
//!
//! `/__soli/*` pages are answered in the async handler, before any worker, and
//! workers are where `app/helpers/*.sl` gets loaded. A mailer view calling an
//! app helper — a translation helper, in every localised email — therefore
//! rendered "Cannot call non-function value" in the gallery while the real
//! email rendered fine (every email of a GRC app, 29/09/2026). The preview now
//! loads the helpers on its own thread first.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Server {
    child: Child,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    port_not_given_before()
}

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn get(port: u16, path: &str) -> String {
    // Empty while the server is still starting: the caller polls.
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return String::new();
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let asked = write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    );
    // A server that is starting may also cut the connection it has taken.
    if asked.is_err() {
        return String::new();
    }
    let mut out = String::new();
    let _ = stream.read_to_string(&mut out);
    out
}

fn start(app: &Path) -> Server {
    let port = free_port();
    let child = Command::new(PathBuf::from(env!("CARGO_BIN_EXE_soli")))
        .arg("serve")
        .arg(app)
        .arg("--dev")
        .arg("--port")
        .arg(port.to_string())
        .arg("--workers")
        .arg("1")
        .env(
            "SOLI_SESSION_SECRET",
            "preview-test-secret-0123456789abcdef",
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn soli serve");
    let server = Server { child, port };
    let deadline = Instant::now() + Duration::from_secs(30);
    while !get(port, "/ping").contains(" 200 ") {
        assert!(Instant::now() < deadline, "server did not start");
        std::thread::sleep(Duration::from_millis(200));
    }
    server
}

fn app_with_a_helper() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(root, "config/routes.sl", "get(\"/ping\", \"home#ping\")\n");
    write(
        root,
        "app/controllers/home_controller.sl",
        "class HomeController < Controller\n  def ping(req)\n    return render_text(\"ok\")\n  end\nend\n",
    );
    write(
        root,
        "app/helpers/greeting_helper.sl",
        "def greeting_for(name)\n  return \"Bonjour \" + name.upcase()\nend\n",
    );
    write(
        root,
        "app/views/welcome_mailer/hello.html.slv",
        "<%# preview: { \"user\": { \"name\": \"ada\" } } %>\n<p><%= greeting_for(user[\"name\"]) %></p>\n",
    );
    write(
        root,
        "app/views/components/badge.html.slv",
        "<%# preview: { \"label\": \"ada\" } %>\n<% props(\"label\") %><span><%= greeting_for(label) %></span>\n",
    );
    write(
        root,
        "app/views/layouts/application.html.slv",
        "<html><head><link rel=\"stylesheet\" href=\"<%= public_path(\"css/site.css\") %>\"></head>\
<body class=\"theme\"><%= yield %></body></html>\n",
    );
    dir
}

#[test]
fn a_mailer_preview_calls_an_app_helper() {
    let app = app_with_a_helper();
    let server = start(app.path());
    let page = get(server.port, "/__soli/mailers/welcome_mailer/hello");
    assert!(!page.contains("render error"), "preview failed:\n{page}");
    assert!(
        page.contains("Bonjour ADA"),
        "helper output missing:\n{page}"
    );
}

#[test]
fn a_component_preview_calls_an_app_helper() {
    let app = app_with_a_helper();
    let server = start(app.path());
    let page = get(server.port, "/__soli/components/badge?framed=1");
    assert!(!page.contains("render error"), "preview failed:\n{page}");
    assert!(
        page.contains("Bonjour ADA"),
        "helper output missing:\n{page}"
    );
    // Dressed like the app: its layout's stylesheet and body class.
    assert!(
        page.contains("href=\"/css/site.css"),
        "app stylesheet missing:\n{page}"
    );
    assert!(
        page.contains("<body class=\"theme\">"),
        "body class missing:\n{page}"
    );
}

#[test]
fn a_component_preview_loads_stylesheets_from_shared_head_partials() {
    let app = app_with_a_helper();
    let root = app.path();
    write(
        root,
        "app/views/layouts/application.html.slv",
        r#"<html><head>
<link rel="stylesheet" href="/base.css">
<%- partial("shared/head", {
  "url": absolute_url(req["path"])
}) %>
<link rel="stylesheet" href="/overrides.css">
</head><body><%- partial("sidebar") %><%= yield %></body></html>"#,
    );
    write(
        root,
        "app/views/shared/_head.html.slv",
        r#"<title><%= url %></title>
<%= render_partial("shared/fonts") %>
<link rel="stylesheet" href="<%= public_path("css/brand.css") %>">
<link rel="stylesheet" href="<%= current_theme() %>">
<%- partial("missing") %>
<%- partial("shared/" + theme) %>
<%# partial("sidebar") %>"#,
    );
    write(
        root,
        "app/views/shared/_fonts.html.slv",
        r#"<style>.badge{font-weight:bold}</style><%- partial("shared/head") %>"#,
    );
    write(
        root,
        "app/views/_sidebar.html.slv",
        "<style>.sidebar{}</style>",
    );
    write(root, "public/css/brand.css", ".badge{color:rebeccapurple}");

    let server = start(root);
    let page = get(server.port, "/__soli/components/badge?framed=1");
    let Some((before, after)) = page.split_once(r#"href="/css/brand.css?v="#) else {
        panic!("missing versioned stylesheet:\n{page}");
    };
    assert!(
        before.contains("/base.css\"><style>.badge{font-weight:bold}</style>"),
        "{page}"
    );
    assert!(after.contains("/overrides.css"), "{page}");
    assert_eq!(page.matches("/css/brand.css").count(), 1);
    assert!(!page.contains(".sidebar") && !page.contains("<%"), "{page}");
    assert!(page.contains("Bonjour ADA"), "{page}");

    let url = after.split('"').next().unwrap_or_default();
    let css = get(server.port, &format!("/css/brand.css?v={url}"));
    assert!(
        css.contains(" 200 ") && css.contains("text/css") && css.contains("rebeccapurple"),
        "{css}"
    );
}

#[test]
fn a_components_page_documents_its_inputs() {
    let app = app_with_a_helper();
    let server = start(app.path());
    let page = get(server.port, "/__soli/components/badge");
    assert!(page.contains("<h3>Inputs</h3>"), "no inputs table:\n{page}");
    assert!(page.contains(">label</td>"), "label input missing:\n{page}");
    assert!(
        page.contains("props()"),
        "declared prop not marked:\n{page}"
    );
    assert!(
        page.contains("component(&quot;badge&quot;, {&quot;label&quot;: &quot;ada&quot;})"),
        "usage missing:\n{page}"
    );
    assert!(
        page.contains("/__soli/components/badge?framed=1"),
        "no preview:\n{page}"
    );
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
