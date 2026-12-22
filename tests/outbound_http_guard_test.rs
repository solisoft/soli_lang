//! What the `HTTP` class may read and reach for a request: the file of a
//! multipart part stays inside the app root, `HTTP.parallel` takes headers and
//! bodies by the rules of `HTTP.request`, and a private host named in
//! `SOLI_HTTP_ALLOW_HOSTS` is reachable by its name, others are not.
//!
//! Lives in its own test binary, as one test: the jail is process state and
//! first-write-wins, and the environment is shared.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

use solilang::interpreter::builtins::file::set_file_jail;
use solilang::{run_script, Engine};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn run(source: &str) -> Result<(), String> {
    run_script(source, None, false, Engine::Vm).map_err(|e| e.to_string())
}

fn refused(source: &str, needle: &str) {
    match run(source) {
        Ok(()) => panic!("expected a refusal for:\n{source}"),
        Err(message) => assert!(message.contains(needle), "{needle:?} not in {message:?}"),
    }
}

/// Read one request and answer `ok`; the request as text, head and body.
fn answer(stream: std::net::TcpStream) -> std::io::Result<String> {
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        request.push_str(&line);
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    request.push_str(&String::from_utf8_lossy(&body));
    reader
        .get_mut()
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")?;
    Ok(request)
}

/// Report every request to a local server.
fn serve() -> std::io::Result<(u16, mpsc::Receiver<String>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for request in listener.incoming().flatten().flat_map(answer) {
            if tx.send(request).is_err() {
                break;
            }
        }
    });
    Ok((port, rx))
}

#[test]
fn http_requests_read_and_reach_only_what_they_may() -> TestResult {
    let base = std::env::temp_dir().join(format!("soli_http_guard_{}", std::process::id()));
    fs::create_dir_all(base.join("app"))?;
    let base = fs::canonicalize(&base)?;
    let app = base.join("app");
    let outside = base.join("outside.txt");
    fs::write(&outside, "the-secret")?;
    fs::write(app.join("note.txt"), "the-note")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, app.join("link.txt"))?;

    let (port, requests) = serve()?;
    let next = || requests.recv_timeout(Duration::from_secs(10));
    let upload = |host: &str, path: &str| {
        format!(
            "HTTP.post(\"http://{host}:{port}/up\", {{\"file\": {{\"path\": {path:?}}}}}, \
             {{\"multipart\": true}})"
        )
    };
    let outside = outside.display().to_string();

    // --- A name that resolves to a private address.
    refused(&upload("localhost", &outside), "");
    std::env::set_var("SOLI_HTTP_ALLOW_HOSTS", format!("127.0.0.1:{port}"));
    refused(&upload("localhost", &outside), "");
    // The name is listed, the port is another one.
    std::env::set_var("SOLI_HTTP_ALLOW_HOSTS", "localhost:1");
    refused(&upload("localhost", &outside), "");
    assert!(requests.try_recv().is_err(), "nothing got through");

    std::env::set_var("SOLI_HTTP_ALLOW_HOSTS", format!("localhost:{port}"));
    // A script has no app root: any path goes.
    run(&upload("localhost", &outside))?;
    assert!(next()?.contains("the-secret"));

    // --- HTTP.parallel.
    let parallel = |options: &str| {
        format!(
            "results = HTTP.parallel([{{\"url\": \"http://localhost:{port}/p\", \
             \"method\": \"POST\", {options}}}])\n\
             throw \"#{{results}}\" unless results[0][\"status\"] == 200"
        )
    };
    run(&parallel(
        "\"body\": [1, 2, 65], \"headers\": {\"X-Try\": 3}",
    ))?;
    let request = next()?;
    assert!(
        request.to_ascii_lowercase().contains("x-try: 3\r\n"),
        "{request}"
    );
    assert!(request.ends_with("\u{1}\u{2}A"), "{request:?}");
    refused(
        &parallel("\"body\": \"abc\", \"headers\": {\"Content-Length\": \"1\"}"),
        "derived from the body",
    );
    refused(
        &parallel("\"headers\": {\"X-A\": \"b\\r\\nX-C: d\"}"),
        "Invalid value for HTTP header X-A",
    );

    // --- Under a jail, as `soli serve` installs one.
    set_file_jail(app.clone());
    run(&upload("localhost", "note.txt"))?;
    assert!(next()?.contains("the-note"));
    refused(&upload("localhost", &outside), "escapes the app-root jail");
    refused(
        &upload("localhost", "../outside.txt"),
        "escapes the app-root jail",
    );
    #[cfg(unix)]
    refused(&upload("localhost", "link.txt"), "HTTP.post()");
    assert!(requests.try_recv().is_err(), "nothing was sent");

    fs::remove_dir_all(&base)?;
    Ok(())
}
