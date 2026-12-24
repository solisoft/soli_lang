//! `--help` on a command that acts as soon as it is typed.
//!
//! `soli update --help` updated soli, `soli update docs --help` rewrote the
//! project's docs and `soli db:seed --help` ran the seeds: an argument that
//! starts with `-` was skipped. It now prints the command's help, and an option
//! the command does not know is refused.

use std::path::Path;
use std::process::{Command, Output};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SEED: &str = "File.write(\"seeded.txt\", \"yes\")\n";

/// Run soli in `dir`. No network: if the option were skipped again, `update`
/// would fail rather than replace the binary under test.
fn soli(dir: &Path, args: &[&str]) -> std::io::Result<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_soli"));
    for proxy in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        command.env(proxy, "http://127.0.0.1:9");
    }
    command.args(args).current_dir(dir).output()
}

fn app() -> std::io::Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir_all(dir.path().join("db"))?;
    std::fs::write(dir.path().join("db/seeds.sl"), SEED)?;
    Ok(dir)
}

fn files(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    Ok(names)
}

#[test]
fn help_is_printed_and_nothing_is_done() -> TestResult {
    let dir = app()?;
    for args in [
        &["update", "--help"][..],
        &["update", "-h"],
        &["update", "3.2.0", "--help"],
        &["update", "docs", "--help"],
        &["db:seed", "--help"],
        &["db:import", "--help"],
        &["db:indexes", "--help"],
        &["update-keygen", "--help"],
    ] {
        let output = soli(dir.path(), args)?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        assert!(
            stdout.starts_with(&format!("Usage: soli {}", args[0])),
            "{args:?}: {stdout}"
        );
        assert!(!stdout.contains("PRIVATE KEY"), "{args:?}: {stdout}");
        assert_eq!(files(dir.path())?, ["db"], "{args:?} wrote something");
    }
    Ok(())
}

#[test]
fn an_unknown_option_is_refused_before_anything_is_done() -> TestResult {
    let dir = app()?;
    for args in [
        &["update", "--hepl"][..],
        &["update", "docs", "--dry-run"],
        &["db:seed", "--connection", "reports"],
        &["db:import", "--dry-run"],
        &["db:indexes", "--tenant=acme"],
        &["update-keygen", "--out"],
    ] {
        let output = soli(dir.path(), args)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(64), "{args:?}: {output:?}");
        assert!(
            stderr.starts_with(&format!("Unknown option for {}: -", args[0])),
            "{args:?}: {stderr}"
        );
        assert_eq!(files(dir.path())?, ["db"], "{args:?} wrote something");
    }
    Ok(())
}
