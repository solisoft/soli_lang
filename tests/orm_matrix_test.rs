//! Every public ORM method, on every adapter, against one table of answers
//! (`orm_matrix/expected.tsv`). An adapter that answers something else has a
//! row saying so and why; a method without a case fails.
//!
//! On the SQL servers the same cases run a second time on models of real
//! tables (`table "…"`), whose queries another compiler writes. Until 3.10.0
//! only documents were tested, and a table sorted its numbers as text.
//!
//! Then `orm_matrix/oracle.soli` asks for the right rows, not for an answer:
//! sixty rows made to go wrong (`9` and `50`, negatives, `nil`, repeats), every
//! filter, order, page, aggregate, relation and batch, each compared with what
//! the same rows give in memory. What is known to be wrong is in
//! `orm_matrix/oracle_known.tsv`; a check listed there that passes fails here,
//! until its line goes.
//!
//! SQLite always runs. Postgres (`PG_DATABASE_URL`), MySQL (`MYSQL_URL`) and
//! SoliDB (`SOLIDB_DRIVER_TEST_HOST`) skip without a server, and fail where CI
//! requires them. D1 is in `d1_test.rs`.
//!
//! To see what the adapters answer: `cargo test --test orm_matrix_test`; each
//! difference prints the row it wanted and the answer it got.
mod orm_matrix;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
#[path = "orm_matrix/tables.rs"]
mod tables;

use std::fs::File;
use std::process::Command;
use std::time::{Duration, Instant};

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
use solilang::db::Adapter;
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

/// A script takes a second or two; a query that never ends must not take the
/// whole CI job with it.
const DEADLINE: Duration = Duration::from_secs(120);

/// What a script printed, on each stream.
struct Said {
    stdout: String,
    stderr: String,
}

/// Run `source` on `adapter`; `None` when its server is not there.
fn run(adapter: &str, source: &str, env: &[(&str, &str)]) -> Result<Option<Said>, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let file = |name: &str| dir.path().join(name);
    let text = |e: std::io::Error| e.to_string();
    std::fs::write(file("script.sl"), format!("{PRELUDE}{source}")).map_err(text)?;
    let database = format!("sqlite://{}", file("app.sqlite3").display());
    let mut command = Command::new(env!("CARGO_BIN_EXE_soli"));
    // Nothing here may reach a SoliDB that is not the one under test: a model
    // method that forgets its adapter talks to the default host, which on a
    // developer's or a build machine can be a real one.
    command
        .arg("script.sl")
        .current_dir(dir.path())
        .stdout(File::create(file("stdout")).map_err(text)?)
        .stderr(File::create(file("stderr")).map_err(text)?)
        .env("SOLIDB_HOST", "http://127.0.0.1:9")
        .env("SOLIDB_USERNAME", "none")
        .env("SOLIDB_PASSWORD", "none")
        .env_remove("SOLIDB_API_KEY")
        .env_remove("SOLI_EMBEDDING_API_KEY")
        .env("DATABASE_URL", database)
        .env(
            "SOLI_ENCRYPTION_KEY",
            "dHlwZWQtZmllbGRzLXRlc3Qta2V5LTMyLWJ5dGVzISE=",
        );
    if adapter == "solidb" {
        command.env_remove("DATABASE_URL");
    }
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command.spawn().map_err(text)?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(text)? {
            break Some(status);
        }
        if started.elapsed() > DEADLINE {
            child.kill().map_err(text)?;
            child.wait().map_err(text)?;
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let read = |name: &str| -> Result<String, String> {
        let bytes = std::fs::read(file(name)).map_err(text)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    let said = Said {
        stdout: read("stdout")?,
        stderr: read("stderr")?,
    };
    if status.is_some_and(|status| status.success()) {
        return Ok(Some(said));
    }
    let Said { stdout, stderr } = said;
    if status.is_none() {
        let last = stdout.lines().last().unwrap_or("nothing");
        return Err(format!(
            "{adapter}: still running after {DEADLINE:?}; last: {last}"
        ));
    }
    if stdout.is_empty() && not_there(&stderr) {
        skip("db", &format!("{adapter} is not reachable: {stderr}"));
        return Ok(None);
    }
    Err(format!("{adapter}: {stdout}{stderr}"))
}

/// A server that is not there, said by the pool on first use.
fn not_there(error: &str) -> bool {
    let said = error.to_lowercase();
    said.contains("could not connect")
        || said.contains("error connecting")
        || said.contains("connection refused")
}

fn conforms(adapter: &str, env: &[(&str, &str)]) -> Result<(), String> {
    let Some(said) = run(adapter, orm_matrix::CASES, env)? else {
        return Ok(());
    };
    // An edge is an ordinary row on SQL: said once, and only there.
    let warned = said.stderr.matches("MxEdge: `edge` is SoliDB-only").count();
    if warned != usize::from(adapter != "solidb") {
        return Err(format!(
            "{adapter}: {warned} edge warnings\n{}",
            said.stderr
        ));
    }
    agree(adapter, &said.stdout)
}

fn agree(adapter: &str, reported: &str) -> Result<(), String> {
    let differences = orm_matrix::differences(adapter, reported)?;
    if differences.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{adapter}: {} differences\n{}",
        differences.len(),
        differences.join("\n")
    ))
}

/// The cases on real tables, then the oracle on documents and on tables.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
fn tables_conform(adapter: Adapter, name: &str, url: &str) -> Result<(), String> {
    if let Err(error) = tables::create(adapter, url) {
        if not_there(&error) {
            skip("db", &format!("{name} is not reachable: {error}"));
            return Ok(());
        }
        return Err(error);
    }
    let env = [
        ("SOLI_DB_ADAPTER", name),
        ("DATABASE_URL", url),
        ("ORACLE_COLUMNS", "1"),
    ];
    let cases = run(name, &tables::cases()?, &env)?.map_or(Ok(()), |said| {
        agree(&format!("{name}_columns"), &tables::reported(&said.stdout))
    });
    let oracle = consults_the_oracle(name, &env);
    match (cases, oracle) {
        (Err(cases), Err(oracle)) => Err(format!("{cases}\n{oracle}")),
        (cases, oracle) => cases.and(oracle),
    }
}

fn consults_the_oracle(adapter: &str, env: &[(&str, &str)]) -> Result<(), String> {
    let Some(said) = run(adapter, ORACLE, env)? else {
        return Ok(());
    };
    let wrong = orm_matrix::oracle_differences(adapter, ORACLE_KNOWN, &said.stdout)?;
    if wrong.is_empty() {
        return Ok(());
    }
    Err(format!("{adapter} oracle:\n{}", wrong.join("\n")))
}

const ORACLE: &str = include_str!("orm_matrix/oracle.soli");
const ORACLE_KNOWN: &str = include_str!("orm_matrix/oracle_known.tsv");

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_conforms() -> Result<(), String> {
    conforms("sqlite", &[("SOLI_DB_ADAPTER", "sqlite")])
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_tables_conform() -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let url = format!("sqlite://{}", dir.path().join("tables.sqlite3").display());
    tables_conform(Adapter::Sqlite, "sqlite", &url)
}

#[cfg(feature = "postgres")]
fn postgres_url() -> String {
    std::env::var("PG_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://soli@localhost:5432/soli_test".into())
}

#[cfg(feature = "postgres")]
#[test]
fn postgres_conforms() -> Result<(), String> {
    conforms(
        "postgres",
        &[
            ("SOLI_DB_ADAPTER", "postgres"),
            ("DATABASE_URL", &postgres_url()),
        ],
    )
}

#[cfg(feature = "postgres")]
#[test]
fn postgres_tables_conform() -> Result<(), String> {
    tables_conform(Adapter::Postgres, "postgres", &postgres_url())
}

#[cfg(feature = "mysql")]
fn mysql_url() -> String {
    std::env::var("MYSQL_URL").unwrap_or_else(|_| "mysql://root@127.0.0.1:3306/soli_test".into())
}

#[cfg(feature = "mysql")]
#[test]
fn mysql_conforms() -> Result<(), String> {
    conforms(
        "mysql",
        &[("SOLI_DB_ADAPTER", "mysql"), ("DATABASE_URL", &mysql_url())],
    )
}

#[cfg(feature = "mysql")]
#[test]
fn mysql_tables_conform() -> Result<(), String> {
    tables_conform(Adapter::Mysql, "mysql", &mysql_url())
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
    let env = [
        ("SOLI_DB_ADAPTER", "solidb"),
        ("SOLIDB_HOST", &base),
        ("SOLIDB_USERNAME", &user),
        ("SOLIDB_PASSWORD", &password),
        ("SOLIDB_DATABASE", &database),
    ];
    let outcome = conforms("solidb", &env).and_then(|()| consults_the_oracle("solidb", &env));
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
