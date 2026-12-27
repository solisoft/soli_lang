//! Who a served app takes for its developer and its operators, and which host
//! its links name: the refusals that only show on the wire (#1386, #1391).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;

type Outcome = Result<(), Box<dyn std::error::Error>>;

struct Server {
    child: Child,
    port: u16,
    _app: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill(); // ignored: already exited
        let _ = self.child.wait(); // ignored: nothing to reap
    }
}

impl Server {
    /// The status and the whole response of a request with these headers,
    /// written as they are: a `Host` no client library would send.
    fn ask(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> std::io::Result<(u16, String)> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port))?;
        stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        let mut request = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
        if !headers.iter().any(|(name, _)| *name == "Host") {
            request.push_str(&format!("Host: 127.0.0.1:{}\r\n", self.port));
        }
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        stream.write_all(request.as_bytes())?;
        let mut response = Vec::new();
        stream.read_to_end(&mut response)?;
        let response = String::from_utf8_lossy(&response).into_owned();
        let status = response
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(0);
        Ok((status, response))
    }
}

fn serve(args: &[&str], env: &[(&str, &str)]) -> Result<Server, Box<dyn std::error::Error>> {
    let app = tempfile::tempdir()?;
    for (path, text) in [
        (
            "config/routes.sl",
            "get(\"/ping\", \"home#ping\")\nget(\"/reset\", \"home#reset\", name: \"reset\")\n\
             get(\"/boom\", \"home#boom\")\n",
        ),
        (
            "app/controllers/home_controller.sl",
            "class HomeController < Controller\n  # GET /ping\n  def ping\n    render_text(\"ok\")\n  end\n\n  \
             # GET /reset\n  def reset\n    render_text(reset_url())\n  end\n\n  \
             # GET /boom\n  def boom\n    throw \"kaboom\"\n  end\nend\n",
        ),
    ] {
        let path = app.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        std::fs::write(path, text)?;
    }
    let port = port_not_given_before()?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_soli"));
    command
        .arg("serve")
        .arg(app.path())
        .args(["--port", &port.to_string(), "--workers", "1"])
        .args(args)
        .env("SOLI_HOST", "127.0.0.1")
        .env(
            "SOLI_SESSION_SECRET",
            "operator-test-secret-0123456789abcdef",
        )
        // No database: nothing here needs one.
        .env("SOLIDB_HOST", "http://127.0.0.1:1")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for name in [
        "APP_ENV",
        "SOLI_APP_HOSTS",
        "SOLI_TRUST_PROXY",
        "SOLI_DEV_TRUSTED_CLIENTS",
        "SOLI_DEV_REPL_ALLOW_REMOTE",
    ] {
        command.env_remove(name);
    }
    let server = Server {
        child: command.envs(env.iter().copied()).spawn()?,
        port,
        _app: app,
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    // An error is a server still starting.
    while !matches!(server.ask("GET", "/ping", &[], ""), Ok((200, _))) {
        if Instant::now() > deadline {
            return Err("the server did not start".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(server)
}

/// Past the gate of a page that then reads the database: there is none, so
/// what it answers is a 500.
fn let_in(status: u16) -> bool {
    matches!(status, 200 | 500)
}

/// A port the kernel says is free and that this process has not handed out:
/// asked twice in a row it may give the same one to two tests.
fn port_not_given_before() -> std::io::Result<u16> {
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

/// A reset link mailed from a request names a declared host, whatever comes
/// after it in the header.
#[test]
fn a_link_never_names_the_host_hidden_behind_a_declared_one() -> Outcome {
    let server = serve(
        &[],
        &[
            ("APP_ENV", "production"),
            ("SOLI_APP_HOSTS", "app.example.com"),
        ],
    )?;
    for (host, link) in [
        ("app.example.com", "http://app.example.com/reset"),
        ("app.example.com:8443", "http://app.example.com:8443/reset"),
        ("evil.example", "http://app.example.com/reset"),
        (
            "app.example.com:x@evil.example",
            "http://app.example.com/reset",
        ),
        (
            "app.example.com:443@evil.example",
            "http://app.example.com/reset",
        ),
    ] {
        let (status, response) = server.ask("GET", "/reset", &[("Host", host)], "")?;
        // The HTTP layer may refuse the header before the app sees it.
        if status == 400 {
            continue;
        }
        assert_eq!(status, 200, "{host}: {response}");
        assert!(response.ends_with(link), "{host}: {response}");
    }
    Ok(())
}

/// A proxy on this machine makes everyone a loopback peer, `Host` rewritten
/// to match. The error page then handed out the token of the REPL, which is
/// the server's shell.
#[test]
fn a_relayed_visitor_of_a_dev_server_gets_neither_the_token_nor_the_repl() -> Outcome {
    let token = "operator-test-repl-token";
    let server = serve(&["--dev"], &[("SOLI_DEV_REPL_SECRET", token)])?;
    let code = r#"{"code": "1 + 41"}"#;
    let repl = |via: &[(&str, &str)]| {
        let mut headers = vec![
            ("X-Soli-Dev-Token", token),
            ("Content-Type", "application/json"),
        ];
        headers.extend_from_slice(via);
        server.ask("POST", "/__dev/repl", &headers, code)
    };

    // The developer, directly and through a proxy that says it is them.
    for via in [&[][..], &[("X-Forwarded-For", "127.0.0.1")][..]] {
        let (_, page) = server.ask("GET", "/boom", via, "")?;
        assert!(page.contains(token), "{via:?}: no token on the error page");
        let (status, answer) = repl(via)?;
        assert!(status == 200 && answer.contains("42"), "{via:?}: {answer}");
        let (status, _) = server.ask("GET", "/__soli/inbox", via, "")?;
        assert_eq!(status, 200, "{via:?}");
        let (status, _) = server.ask("GET", "/__soli/errors", via, "")?;
        assert!(let_in(status), "{via:?}: {status}");
    }

    for via in [
        [("X-Forwarded-For", "203.0.113.9")],
        [("X-Real-IP", "203.0.113.9")],
        [("Forwarded", "for=203.0.113.9")],
    ] {
        let (status, page) = server.ask("GET", "/boom", &via, "")?;
        assert_eq!(status, 500, "{via:?}");
        assert!(!page.contains(token), "{via:?}: the token was handed out");
        let (status, answer) = repl(&via)?;
        assert_eq!(status, 403, "{via:?}: {answer}");
        for page in ["/__soli/inbox", "/__soli/errors", "/__solidev/requests"] {
            let (status, _) = server.ask("GET", page, &via, "")?;
            assert_eq!(status, 404, "{via:?}: {page}");
        }
    }
    Ok(())
}

/// The developer's laptop, whose `*.test` names point at this machine, reads
/// the pages. What runs code stays closed to it, and to everyone else both do.
#[test]
fn a_listed_client_opens_the_dev_pages_and_never_the_repl() -> Outcome {
    let token = "operator-test-repl-token";
    let server = serve(
        &["--dev"],
        &[
            ("SOLI_DEV_REPL_SECRET", token),
            ("SOLI_DEV_TRUSTED_CLIENTS", "203.0.113.0/24, 2001:db8::7"),
            ("SOLI_APP_HOSTS", "shop.test"),
        ],
    )?;
    let pages = [
        "/__soli/",
        "/__soli/inbox",
        "/__soli/mailers",
        "/__soli/zeus",
        "/__solidev/requests",
    ];
    for via in [
        ("X-Forwarded-For", "203.0.113.9"),
        ("X-Forwarded-For", "2001:db8::7"),
        ("X-Forwarded-For", "127.0.0.1, 203.0.113.9"),
        ("Forwarded", "for=203.0.113.9;proto=https"),
    ] {
        let headers = [("Host", "shop.test"), via];
        for page in pages {
            let (status, _) = server.ask("GET", page, &headers, "")?;
            assert_eq!(status, 200, "{via:?}: {page}");
        }
        let (status, _) = server.ask("GET", "/__soli/errors", &headers, "")?;
        assert!(let_in(status), "{via:?}: {status}");

        let (status, page) = server.ask("GET", "/boom", &headers, "")?;
        assert_eq!(status, 500, "{via:?}");
        assert!(!page.contains(token), "{via:?}: the token was handed out");
        let (status, answer) = server.ask(
            "POST",
            "/__dev/repl",
            &[
                ("Host", "shop.test"),
                via,
                ("X-Soli-Dev-Token", token),
                ("Content-Type", "application/json"),
            ],
            r#"{"code": "1 + 41"}"#,
        )?;
        assert_eq!(status, 403, "{via:?}: {answer}");
    }

    for headers in [
        // Another machine, and one that claims to be the laptop: the proxy
        // appends the address it saw.
        [("Host", "shop.test"), ("X-Forwarded-For", "198.51.100.9")],
        [
            ("Host", "shop.test"),
            ("X-Forwarded-For", "203.0.113.9, 198.51.100.9"),
        ],
        // A page that re-points its own name here, read from the laptop.
        [
            ("Host", "rebind.example"),
            ("X-Forwarded-For", "203.0.113.9"),
        ],
    ] {
        for page in pages.into_iter().chain(["/__soli/errors"]) {
            let (status, _) = server.ask("GET", page, &headers, "")?;
            assert_eq!(status, 404, "{headers:?}: {page}");
        }
    }
    // Its forms are held to the same origin, as the developer's are.
    let clear = |origin| {
        server.ask(
            "POST",
            "/__soli/inbox/clear",
            &[
                ("Host", "shop.test"),
                ("X-Forwarded-For", "203.0.113.9"),
                ("Origin", origin),
            ],
            "",
        )
    };
    assert_eq!(clear("http://evil.example")?.0, 403);
    assert_ne!(clear("http://shop.test")?.0, 403);
    Ok(())
}

/// A list that cannot be read, or that lists everyone, opens nothing; nor does
/// a good one on a server that is not in `--dev`.
#[test]
fn a_client_list_opens_nothing_when_it_is_wrong_or_outside_dev() -> Outcome {
    let laptop = [("X-Forwarded-For", "203.0.113.9")];
    for (args, list) in [
        (&["--dev"][..], "203.0.113.0/24, my-laptop"),
        (&["--dev"][..], "0.0.0.0/0"),
        (&["--dev"][..], ""),
        (&[][..], "203.0.113.0/24"),
    ] {
        let server = serve(args, &[("SOLI_DEV_TRUSTED_CLIENTS", list)])?;
        for page in ["/__soli/inbox", "/__soli/errors", "/__solidev/requests"] {
            let (status, _) = server.ask("GET", page, &laptop, "")?;
            assert_eq!(status, 404, "{args:?} {list:?}: {page}");
        }
    }
    Ok(())
}

/// The overview asks every page's gate. Credentials that open one of them
/// were counted as wrong at the others, and four visits locked them out.
#[test]
fn the_overview_does_not_count_right_credentials_as_guesses() -> Outcome {
    let server = serve(
        &[],
        &[
            ("SOLI_ERRORS_USER", "errors"),
            ("SOLI_ERRORS_PASSWORD", "one"),
            ("SOLI_JOBS_USER", "jobs"),
            ("SOLI_JOBS_PASSWORD", "two"),
            ("SOLI_SPAM_USER", "spam"),
            ("SOLI_SPAM_PASSWORD", "three"),
        ],
    )?;
    let basic = |pair: &str| {
        let pair = base64::engine::general_purpose::STANDARD.encode(pair);
        format!("Basic {pair}")
    };
    let get = |path: &str, authorization: &str| {
        server
            .ask("GET", path, &[("Authorization", authorization)], "")
            .map(|(status, _)| status)
    };
    let (right, wrong) = (basic("errors:one"), basic("errors:nope"));
    for load in 1..=25 {
        assert_eq!(get("/__soli/", &right)?, 200, "load {load}");
    }
    let status = get("/__soli/errors", &right)?;
    assert!(let_in(status), "{status}");

    // Wrong ones count once a request, there as anywhere.
    for _ in 0..19 {
        assert_eq!(get("/__soli/", &wrong)?, 401);
    }
    assert_eq!(get("/__soli/", &right)?, 200, "19 guesses are not 20");
    assert_eq!(get("/__soli/", &wrong)?, 401);
    assert_eq!(get("/__soli/", &right)?, 401);
    assert_eq!(get("/__soli/errors", &right)?, 401);
    Ok(())
}
