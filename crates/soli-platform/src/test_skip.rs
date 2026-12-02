//! One way for a Rust test to skip, so a skip can be seen and forbidden.
//!
//! A test that returns early still reports `ok`, and `cargo test` swallows
//! what a passing test prints: a run without Postgres, Chrome or a SoliDB
//! looked exactly like a run that used them.
//!
//! - `SOLI_REQUIRE=solidb,chrome` — a skip for want of one of these fails the
//!   test. `all` names every service; `-name` takes one back out
//!   (`SOLI_REQUIRE=all,-es`). CI sets it.
//! - `SOLI_REQUIRE_<NAME>=1` — the older one-service form. `SOLI_REQUIRE_DB`
//!   stands for every database.
//! - `SOLI_SKIP_REPORT=<file>` — every skip adds a line there: the test, the
//!   service, the reason.

use std::io::Write;

use crate::env;

const DATABASES: [&str; 4] = ["db", "postgres", "mysql", "solidb"];

/// The running test needs `service`, which is missing for `reason`. Returns
/// when the test may skip; panics when the environment says it may not.
pub fn skip(service: &str, reason: &str) {
    if is_required(service) {
        panic!("this test needs {service}, which the environment requires: {reason}");
    }
    eprintln!("skip: {service}: {reason}");
    let Ok(report) = env::var("SOLI_SKIP_REPORT") else {
        return;
    };
    let thread = std::thread::current();
    let line = format!(
        "{}\t{service}\t{}\n",
        thread.name().unwrap_or("?"),
        reason.replace(['\n', '\t'], " ")
    );
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&report)
        .and_then(|mut file| file.write_all(line.as_bytes()));
    if let Err(error) = written {
        panic!("SOLI_SKIP_REPORT={report} cannot be written: {error}");
    }
}

/// Whether the environment says `service` must be there.
pub fn is_required(service: &str) -> bool {
    required(service, |name| env::var(name).ok())
}

fn required(service: &str, var: impl Fn(&str) -> Option<String>) -> bool {
    let named = |name: &str| name == service || (name == "db" && DATABASES.contains(&service));
    let list = var("SOLI_REQUIRE").unwrap_or_default();
    let entries = || list.split(',').map(str::trim).filter(|e| !e.is_empty());
    if entries().any(|e| e.strip_prefix('-').is_some_and(named)) {
        return false;
    }
    if entries().any(|e| e == "all" || named(e)) {
        return true;
    }
    let on = |name: &str| {
        var(&format!("SOLI_REQUIRE_{}", name.to_ascii_uppercase())).is_some_and(|v| v == "1")
    };
    on(service) || (DATABASES.contains(&service) && on("db"))
}

#[cfg(test)]
mod tests {
    use super::required;

    fn with(vars: &[(&str, &str)], service: &str) -> bool {
        required(service, |name| {
            vars.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn nothing_is_required_by_default() {
        assert!(!with(&[], "solidb"));
        assert!(!with(&[("SOLI_REQUIRE", "")], "solidb"));
        assert!(!with(&[("SOLI_REQUIRE_DB", "0")], "solidb"));
    }

    #[test]
    fn a_service_is_required_by_name_by_all_and_by_its_own_variable() {
        assert!(with(&[("SOLI_REQUIRE", "chrome, node")], "node"));
        assert!(!with(&[("SOLI_REQUIRE", "chrome")], "node"));
        assert!(with(&[("SOLI_REQUIRE", "all")], "node"));
        assert!(with(&[("SOLI_REQUIRE_ANDROID", "1")], "android"));
        assert!(!with(&[("SOLI_REQUIRE_ANDROID", "1")], "chrome"));
    }

    #[test]
    fn db_stands_for_every_database() {
        for service in ["db", "postgres", "mysql", "solidb"] {
            assert!(with(&[("SOLI_REQUIRE", "db")], service), "{service}");
            assert!(with(&[("SOLI_REQUIRE_DB", "1")], service), "{service}");
        }
        assert!(!with(&[("SOLI_REQUIRE_DB", "1")], "chrome"));
        assert!(!with(&[("SOLI_REQUIRE", "postgres")], "mysql"));
    }

    #[test]
    fn an_exception_wins() {
        assert!(!with(&[("SOLI_REQUIRE", "all,-es")], "es"));
        assert!(with(&[("SOLI_REQUIRE", "all,-es")], "chrome"));
        assert!(!with(&[("SOLI_REQUIRE", "all,-db")], "mysql"));
        assert!(!with(
            &[("SOLI_REQUIRE", "-solidb"), ("SOLI_REQUIRE_DB", "1")],
            "solidb"
        ));
    }
}
