//! Every public ORM method, on every adapter, on both engines, against one
//! table of answers (`orm_matrix/expected.tsv`). An adapter that answers
//! something else has a row saying so and why; a method without a case fails.
//!
//! SQLite always runs. Postgres (`PG_DATABASE_URL`), MySQL (`MYSQL_URL`) and
//! SoliDB (`SOLIDB_DRIVER_TEST_HOST`) skip without a server, and fail where CI
//! requires them. D1 is in `d1_test.rs`.
//!
//! To see what the adapters answer: `cargo test --test orm_matrix_test`; each
//! difference prints the row it wanted and the answer it got.
mod orm_matrix;

use std::path::Path;
use std::process::{Command, Output};

use solilang::platform::test_skip::skip;

/// The first statement fails the script when no server answers: every case
/// would otherwise report the refused connection as its own result.
const PRELUDE: &str = r##"
class MxReach < Model
end
MxReach.where({"n": 1}).delete_all

def emit(line)
  print(line)
end
"##;

fn run(engine: &str, dir: &Path, env: &[(&str, &str)]) -> Result<Output, String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_soli"));
    if !engine.is_empty() {
        command.arg(engine);
    }
    // Nothing here may reach a SoliDB that is not the one under test: a model
    // method that forgets its adapter talks to the default host, which on a
    // developer's or a build machine can be a real one.
    command
        .arg("script.sl")
        .current_dir(dir)
        .env("SOLIDB_HOST", "http://127.0.0.1:9")
        .env("SOLIDB_USERNAME", "none")
        .env("SOLIDB_PASSWORD", "none")
        .env_remove("SOLIDB_API_KEY")
        .env_remove("SOLI_EMBEDDING_API_KEY")
        .env_remove("DATABASE_URL")
        .env(
            "SOLI_ENCRYPTION_KEY",
            "dHlwZWQtZmllbGRzLXRlc3Qta2V5LTMyLWJ5dGVzISE=",
        );
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().map_err(|e| e.to_string())
}

/// Both engines, one after the other: they share the tables.
fn conforms(adapter: &str, env: &[(&str, &str)]) -> Result<(), String> {
    for engine in ["", "--tree"] {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        std::fs::write(
            dir.path().join("script.sl"),
            format!("{PRELUDE}{}", orm_matrix::CASES),
        )
        .map_err(|e| e.to_string())?;
        let file = format!("sqlite://{}", dir.path().join("app.sqlite3").display());
        let mut env = env.to_vec();
        if adapter == "sqlite" {
            env.push(("DATABASE_URL", &file));
        }
        let output = run(engine, dir.path(), &env)?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            let said = stderr.to_lowercase();
            // A server that is not there, said by the pool on first use.
            if stdout.is_empty()
                && said.contains("pool (primary)")
                && (said.contains("could not connect") || said.contains("error connecting"))
            {
                skip("db", &format!("{adapter} is not reachable: {stderr}"));
                return Ok(());
            }
            return Err(format!("{adapter} {engine}: {stdout}{stderr}"));
        }
        // An edge is an ordinary row on SQL: said once, and only there.
        let warned = stderr.matches("MxEdge: `edge` is SoliDB-only").count();
        if warned != usize::from(adapter != "solidb") {
            return Err(format!(
                "{adapter} {engine}: {warned} edge warnings\n{stderr}"
            ));
        }
        let differences = orm_matrix::differences(adapter, &stdout)?;
        if !differences.is_empty() {
            return Err(format!(
                "{adapter} {engine}: {} differences\n{}",
                differences.len(),
                differences.join("\n")
            ));
        }
    }
    Ok(())
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_conforms() -> Result<(), String> {
    conforms("sqlite", &[("SOLI_DB_ADAPTER", "sqlite")])
}

#[cfg(feature = "postgres")]
#[test]
fn postgres_conforms() -> Result<(), String> {
    let url = std::env::var("PG_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://soli@localhost:5432/soli_test".into());
    conforms(
        "postgres",
        &[("SOLI_DB_ADAPTER", "postgres"), ("DATABASE_URL", &url)],
    )
}

#[cfg(feature = "mysql")]
#[test]
fn mysql_conforms() -> Result<(), String> {
    let url = std::env::var("MYSQL_URL")
        .unwrap_or_else(|_| "mysql://root@127.0.0.1:3306/soli_test".into());
    conforms(
        "mysql",
        &[("SOLI_DB_ADAPTER", "mysql"), ("DATABASE_URL", &url)],
    )
}

#[test]
fn solidb_conforms() -> Result<(), String> {
    let host = match std::env::var("SOLIDB_DRIVER_TEST_HOST") {
        Ok(host) if !host.is_empty() => host,
        _ => {
            skip("solidb", "SOLIDB_DRIVER_TEST_HOST is unset");
            return Ok(());
        }
    };
    // The client blocks on its futures through a hook the binary installs.
    solilang::install_runtime_hooks();
    let credential = |name: &str| std::env::var(name).unwrap_or_else(|_| "admin".into());
    let (user, password) = (credential("SOLIDB_USERNAME"), credential("SOLIDB_PASSWORD"));
    let base = format!("http://{host}");
    let database = format!("soli_orm_matrix_{}", std::process::id());
    let client = || -> Result<solilang::solidb_http::SoliDBClient, String> {
        Ok(solilang::solidb_http::SoliDBClient::connect(&base)
            .map_err(|e| e.to_string())?
            .with_basic_auth(&user, &password))
    };
    client()?
        .create_database(&database)
        .map_err(|e| e.to_string())?;
    let outcome = conforms(
        "solidb",
        &[
            ("SOLI_DB_ADAPTER", "solidb"),
            ("SOLIDB_HOST", &base),
            ("SOLIDB_USERNAME", &user),
            ("SOLIDB_PASSWORD", &password),
            ("SOLIDB_DATABASE", &database),
        ],
    );
    let dropped = client()?
        .delete_database(&database)
        .map_err(|e| e.to_string());
    outcome.and(dropped.map(|_| ()))
}

/// The methods the query builder dispatches on, read from its `match`.
fn query_builder_methods() -> Result<Vec<String>, String> {
    let source = include_str!("../src/interpreter/executor/calls/query_builder_methods.rs");
    let body = source
        .split_once("match method_name {")
        .and_then(|(_, rest)| rest.split_once("_ => Err(RuntimeError::no_such_property"))
        .map(|(body, _)| body)
        .ok_or("the query builder's dispatch moved: update this test")?;
    let mut names = Vec::new();
    for line in body.lines() {
        // Arms only: twelve spaces, then a literal or the next alternative.
        let Some(arm) = line.strip_prefix("            ") else {
            continue;
        };
        if !arm.starts_with('"') && !arm.starts_with("| \"") {
            continue;
        }
        let pattern = arm.split("=>").next().unwrap_or_default();
        names.extend(pattern.split('"').skip(1).step_by(2).map(str::to_string));
    }
    names.sort();
    names.dedup();
    Ok(names)
}

/// Nothing to compare across adapters: a spec's own stubs, and the attachments,
/// whose bytes live in a storage service (`attachments_dsl_spec.sl`, `uploads_spec.sl`).
const ELSEWHERE: [&str; 5] = [
    "Model.mock_query_result",
    "Model.clear_mocks",
    "Model.has_one_attached",
    "Model.has_many_attached",
    "Model.uploader",
];

/// A case calls it, or a class of the cases declares with it.
fn has_a_case(prefixes: &[&str], method: &str) -> bool {
    let called = orm_matrix::case_names().iter().any(|case| {
        prefixes.iter().any(|prefix| {
            case.strip_prefix(prefix)
                .and_then(|rest| rest.split(' ').next())
                == Some(method)
        })
    });
    // A record's and a class's methods are also called inside other cases; a
    // builder's names are Array's too, and need a case of their own.
    let inside = prefixes[0] != "QB."
        && orm_matrix::CASES
            .match_indices(&format!(".{method}"))
            .any(|(at, word)| {
                orm_matrix::CASES[at + word.len()..].starts_with(['(', ' ', '[', '.', '\n'])
            });
    called
        || inside
        || orm_matrix::CASES.lines().any(|line| {
            line.strip_prefix("  ")
                .and_then(|l| l.strip_prefix(method))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(['(', ' ']))
        })
}

#[test]
fn every_orm_method_has_a_case() -> Result<(), String> {
    use solilang::interpreter::builtins::model;
    let mut missing = Vec::new();
    let builder = query_builder_methods()?;
    // The parse above found the dispatch, not a piece of it.
    if builder.len() < 60 {
        return Err(format!(
            "only {} builder methods: {builder:?}",
            builder.len()
        ));
    }
    for (prefixes, names) in [
        (&["Model."][..], model::model_static_method_names()),
        (&["#"], model::model_instance_method_names()),
        (&["QB.", "QB array "], builder),
    ] {
        for name in names {
            let full = format!("{}{name}", prefixes[0]);
            if !ELSEWHERE.contains(&full.as_str()) && !has_a_case(prefixes, &name) {
                missing.push(full);
            }
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "no case in tests/orm_matrix/cases.soli for: {}",
        missing.join(", ")
    ))
}

/// The comparison itself: silence, a wrong value, a float for an integer, a
/// success for an error and a case nobody knows are all differences.
#[test]
fn a_difference_is_reported() -> Result<(), String> {
    let silent = orm_matrix::differences("sqlite", "")?;
    if silent.len() != orm_matrix::case_names().len() {
        return Err(format!("{} differences for no output", silent.len()));
    }
    for line in [
        "Model.count\t999",
        "Model.count\t3.0",
        "Model.find missing\tnull",
        "Model.find missing\t!something else",
        "Model.invented\t1",
        "a stray line",
    ] {
        let name = line.split('\t').next().unwrap_or_default();
        let told = orm_matrix::differences("sqlite", line)?;
        let reported = told
            .iter()
            .any(|d| d.contains(name) && !d.contains("(not reported)"));
        if !reported {
            return Err(format!("{line:?} went unnoticed"));
        }
    }
    let right = orm_matrix::differences("sqlite", "Model.count\t3")?;
    if right.iter().any(|d| d.starts_with("Model.count\n")) {
        return Err("the right answer was reported".to_string());
    }
    Ok(())
}
