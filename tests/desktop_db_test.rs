//! Spawns a real database process through `desktop::db`.
//!
//! Skips itself when no database binary is available, so a checkout without one
//! (CI, a fresh clone) still passes rather than failing for the wrong reason.
//!
//! Every instance started here gets its own data directory and an ephemeral
//! port, and is stopped by pid through its own handle — so a database already
//! running on this machine is never touched.

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use solilang::desktop::db::{self, DbOptions};

/// Find a database binary: an explicit override, then the sibling repo's
/// release build, then `$PATH`.
fn find_solidb() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("SOLI_TEST_SOLIDB") {
        let path = PathBuf::from(explicit);
        return path.exists().then_some(path);
    }

    let sibling = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.join("db/target/release/solidb"));
    if let Some(path) = sibling {
        if path.exists() {
            return Some(path);
        }
    }

    std::process::Command::new("which")
        .arg("solidb")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim().to_string()))
        .filter(|p| p.exists())
}

fn scratch(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("soli_desktop_db_{}_{}", std::process::id(), name));
    p
}

#[test]
fn starts_a_private_database_and_stops_it() {
    let Some(binary) = find_solidb() else {
        solilang::platform::test_skip::skip(
            "solidb-binary",
            "none found (SOLI_TEST_SOLIDB names one)",
        );
        return;
    };

    let root = scratch("lifecycle");
    let _ = std::fs::remove_dir_all(&root);
    let options = DbOptions::new(binary, root.join("db"), root.join("state"));

    let mut handle = db::start(&options).expect("database should start");

    // An ephemeral port, not the database's default — two apps (or an app and
    // a developer's own instance) must be able to run side by side.
    assert_ne!(handle.port, 0);
    assert_ne!(
        handle.port, 6745,
        "must not take the database's well-known port"
    );
    assert!(handle.is_running());
    assert_eq!(
        handle.host_url(),
        format!("http://127.0.0.1:{}", handle.port)
    );

    // `start` only returns once the port accepts, so this must succeed
    // immediately rather than needing a retry loop.
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, handle.port));
    TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .expect("start() must not return before the port accepts connections");

    handle.shutdown(Duration::from_secs(10));
    assert!(!handle.is_running(), "shutdown must stop the process");

    // The port must be free again, or the next launch cannot rebind it.
    assert!(
        TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_err(),
        "port {} still accepting after shutdown",
        handle.port
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn credentials_survive_a_restart() {
    let Some(binary) = find_solidb() else {
        solilang::platform::test_skip::skip(
            "solidb-binary",
            "none found (SOLI_TEST_SOLIDB names one)",
        );
        return;
    };

    let root = scratch("restart");
    let _ = std::fs::remove_dir_all(&root);
    let options = DbOptions::new(binary, root.join("db"), root.join("state"));

    let first = db::start(&options).expect("first start");
    let first_credentials = first.credentials.clone();
    let first_port = first.port;
    drop(first); // Drop stops the process.

    let second = db::start(&options).expect("second start");

    // The admin password is only honored when the admin user does not exist,
    // i.e. on first launch. Regenerating it per launch would lock the app out
    // of its own data on the second run.
    assert_eq!(
        second.credentials, first_credentials,
        "credentials must be stable across launches"
    );
    // A fresh port each launch is expected and fine.
    let _ = first_port;

    drop(second);
    let _ = std::fs::remove_dir_all(&root);
}

/// Helper for manually verifying orphan prevention; not part of the suite.
///
/// Starts a database, prints its pid, and holds it open. Kill *this* process
/// with SIGKILL — bypassing every cleanup path — and the database must die too.
/// On Linux that is `PR_SET_PDEATHSIG`; macOS has no equivalent, so there it is
/// expected to survive and be reaped by the next launch instead.
///
/// Run with: `cargo test --test desktop_db_test orphan_helper -- --ignored --nocapture`
#[test]
#[ignore = "a helper run by hand: it holds a database open to be killed (#1162)"]
fn orphan_helper_holds_a_database_open() {
    let Some(binary) = find_solidb() else {
        solilang::platform::test_skip::skip(
            "solidb-binary",
            "none found (SOLI_TEST_SOLIDB names one)",
        );
        return;
    };
    let root = scratch("orphan");
    let _ = std::fs::remove_dir_all(&root);
    let options = DbOptions::new(binary, root.join("db"), root.join("state"));
    let handle = db::start(&options).expect("start");
    println!("DB_PORT={}", handle.port);
    std::thread::sleep(Duration::from_secs(60));
    drop(handle);
}

#[test]
fn transaction_routes_on_private_server() -> Result<(), Box<dyn std::error::Error>> {
    let Some(binary) = find_solidb() else {
        solilang::platform::test_skip::skip(
            "solidb-binary",
            "none found (SOLI_TEST_SOLIDB names one)",
        );
        return Ok(());
    };
    solilang::install_runtime_hooks();
    let root = tempfile::tempdir()?;
    let mut handle = db::start(&DbOptions::new(
        binary,
        root.path().join("db"),
        root.path().join("state"),
    ))?;
    let mut client = solilang::solidb_http::SoliDBClient::connect(&handle.host_url())?
        .with_basic_auth(&handle.credentials.username, &handle.credentials.password);
    client.create_database("transactions")?;
    client.set_database("transactions");
    for level in [None, Some("repeatable_read"), Some("serializable")] {
        client.commit_transaction(&client.begin_transaction(level)?)?;
        client.rollback_transaction(&client.begin_transaction(level)?)?;
    }
    assert!(client.begin_transaction(Some("invalid")).is_err());
    handle.shutdown(Duration::from_secs(3));
    Ok(())
}

#[test]
fn transaction_commit_classifies_failure_without_replay() -> Result<(), Box<dyn std::error::Error>>
{
    use std::io::{BufRead, BufReader, Write};
    solilang::install_runtime_hooks();
    for (status, body, unknown) in [
        (409, "conflict", false),
        (504, "timeout", true),
        (
            503,
            r#"{"id":"tx:7","commitOutcome":"rejected","localCommitted":false}"#,
            false,
        ),
        (
            409,
            r#"{"id":"tx:7","commitOutcome":"unknown","localCommitted":true}"#,
            true,
        ),
        (0, "", true),
    ] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let peer = std::thread::spawn(move || -> std::io::Result<()> {
            let (mut socket, _) = listener.accept()?;
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line)?;
            assert_eq!(
                line,
                "POST /_api/database/demo/transaction/tx%3A7/commit HTTP/1.1\r\n"
            );
            while !line.trim().is_empty() {
                line.clear();
                reader.read_line(&mut line)?;
            }
            if status == 0 {
                std::thread::sleep(Duration::from_millis(300));
            } else {
                write!(socket,"HTTP/1.1 {status} Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len())?;
            }
            listener.set_nonblocking(true)?;
            assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
            Ok(())
        });
        let mut client = solilang::solidb_http::SoliDBClient::connect(&format!("http://{addr}"))?;
        client.set_database("demo");
        let _timeout = solilang::interpreter::builtins::model::crud::scoped_db_timeout(Some(0.15));
        let error = client
            .commit_transaction("tx:7")
            .err()
            .ok_or("commit unexpectedly succeeded")?;
        peer.join().map_err(|_| "mock failed")??;
        assert_eq!(error.is_commit_outcome_unknown(), unknown, "{error}");
        assert_eq!(
            error.to_string().contains("COMMIT_OUTCOME_UNKNOWN"),
            unknown
        );
    }
    Ok(())
}
