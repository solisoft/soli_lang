//! `soli publish` against a registry on the loopback: what is sent, and that
//! the saved token goes to the registry that issued it and nowhere else.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TOKEN: &str = "token-of-the-first-registry";

/// A registry that accepts anything and reports each request it got.
fn registry() -> std::io::Result<(String, Receiver<Vec<u8>>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}", listener.local_addr()?);
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            if stream
                .set_read_timeout(Some(Duration::from_millis(500)))
                .is_err()
            {
                return;
            }
            // Until the closing boundary of the form, or the client goes quiet.
            let mut request = Vec::new();
            let mut chunk = [0; 8192];
            while let Ok(read) = stream.read(&mut chunk) {
                request.extend_from_slice(&chunk[..read]);
                if read == 0 || request.ends_with(b"--\r\n") || request.ends_with(b"0\r\n\r\n") {
                    break;
                }
            }
            let answer = "HTTP/1.1 201 Created\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
            if stream.write_all(answer.as_bytes()).is_err() || sender.send(request).is_err() {
                return;
            }
        }
    });
    Ok((url, receiver))
}

fn soli(home: &Path, app: &Path, args: &[&str]) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_soli"))
        .current_dir(app)
        .env("HOME", home)
        .env("SOLI_NO_PIN", "1")
        .args(args)
        .output()
}

fn said(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn a_package_has_no_secret_and_the_token_stays_with_its_registry() -> TestResult {
    let scratch = tempfile::tempdir()?;
    let (home, app) = (scratch.path().join("home"), scratch.path().join("app"));
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(app.join("config"))?;
    for (file, content) in [
        (
            "soli.toml",
            "[package]\nname = \"maths\"\nversion = \"1.0.0\"\n",
        ),
        ("main.sl", "x = 1\n"),
        (".env", "SECRET=1\n"),
        ("config/server.key", "key"),
    ] {
        std::fs::write(app.join(file), content)?;
    }
    let (first, at_first) = registry()?;
    let (other, at_other) = registry()?;

    let login = soli(
        &home,
        &app,
        &["login", "--registry", &first, "--token", TOKEN],
    )?;
    assert!(login.status.success(), "{}", said(&login));

    let refused = soli(&home, &app, &["publish", "--registry", &other])?;
    assert!(!refused.status.success(), "{}", said(&refused));
    assert!(said(&refused).contains("soli login"), "{}", said(&refused));
    assert!(
        at_other.recv_timeout(Duration::from_secs(1)).is_err(),
        "the other registry was contacted"
    );

    let published = soli(&home, &app, &["publish"])?;
    let text = said(&published);
    assert!(published.status.success(), "{text}");
    for file in [".env", "config/server.key"] {
        assert!(
            text.contains(&format!("left out\u{1b}[0m {file} ")),
            "{text}"
        );
    }
    let request = at_first.recv_timeout(Duration::from_secs(10))?;
    assert!(String::from_utf8_lossy(&request).contains(TOKEN));
    let start = request
        .windows(2)
        .position(|bytes| bytes == [0x1f, 0x8b])
        .ok_or("no archive in the request")?;
    let mut names = Vec::new();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(&request[start..]));
    for entry in archive.entries()? {
        names.push(entry?.path()?.display().to_string());
    }
    assert_eq!(names, ["main.sl", "soli.toml"]);
    Ok(())
}
