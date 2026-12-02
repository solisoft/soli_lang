//! A database that does not answer raises, whatever the call and whichever
//! engine runs it: an "Error: …" string is truthy, an empty list reads as "no
//! such row", and an entry in `_errors` reads as a mistake of the user's.

use std::error::Error;
use std::process::Command;

type TestResult = Result<(), Box<dyn Error>>;

/// Every way a model reaches its database. Each must raise.
const CALLS: &[&str] = &[
    "Item.all",
    "Item.all_json",
    "Item.count",
    "Item.find(\"k\")",
    "Item.find_by(\"name\", \"a\")",
    "Item.first_by(\"name\", \"a\")",
    "Item.find_or_create_by(\"name\", \"a\")",
    "Item.create({ \"name\": \"a\" })",
    "Item.create_many([{ \"name\": \"a\" }])",
    "Item.upsert(\"k\", { \"name\": \"a\" })",
    "Item.update(\"k\", { \"name\": \"a\" })",
    "Item.delete(\"k\")",
    "Item.delete_all",
    "Item.paginate({ \"page\": 1 })",
    "Item.new({ \"name\": \"a\" }).save",
    "Item.live_where({ \"name\": \"a\" })",
    "Item.similar([0.1, 0.2], \"vec\", 3).all",
    "Item.where({ \"name\": \"a\" }).all",
    "Item.where({ \"name\": \"a\" }).first",
    "Item.where({ \"name\": \"a\" }).first(2)",
    "Item.where({ \"name\": \"a\" }).count",
    "Item.where({ \"name\": \"a\" }).exists.first",
    "Item.where({ \"name\": \"a\" }).sum(\"n\").first",
    "Item.where({ \"name\": \"a\" }).group_by(\"name\", \"sum\", \"n\").all",
    "Item.where({ \"name\": \"a\" }).pluck(\"name\").all",
    "Item.where({ \"name\": \"a\" }).find_by(\"name\", \"a\")",
    "Item.where({ \"name\": \"a\" }).paginate({ \"page\": 1 })",
    "Item.where({ \"name\": \"a\" }).update_all({ \"n\": 1 })",
    "Item.where({ \"name\": \"a\" }).delete_all",
    "Item.where({ \"name\": \"a\" }).map { |i| i.name }",
    "len(Item.where({ \"name\": \"a\" }))",
];

/// A program that prints one `RAISED` or `ANSWERED` line per call.
fn program() -> String {
    let mut source = String::from("class Item < Model\nend\n");
    for (index, call) in CALLS.iter().enumerate() {
        source.push_str(&format!(
            "try {{\n  got = {call}\n  print(\"ANSWERED {index} \" + type(got))\n}} \
             catch e {{\n  print(\"RAISED {index} \" + str(e))\n}}\n"
        ));
    }
    source
}

fn outcomes(dir: &std::path::Path, engine: &[&str]) -> Result<Vec<String>, Box<dyn Error>> {
    let script = dir.join("outage.sl");
    std::fs::write(&script, program())?;
    let output = Command::new(env!("CARGO_BIN_EXE_soli"))
        .args(engine)
        .arg(&script)
        .current_dir(dir)
        // Nothing listens on port 1.
        .env("SOLIDB_HOST", "http://127.0.0.1:1")
        .env("SOLIDB_DATABASE", "outage_test")
        .env("SOLIDB_USERNAME", "nobody")
        .env("SOLIDB_PASSWORD", "nothing")
        .env_remove("SOLIDB_API_KEY")
        .env_remove("SOLI_DB_ADAPTER")
        .env_remove("DATABASE_URL")
        .output()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let lines: Vec<String> = text
        .lines()
        .filter(|l| l.starts_with("RAISED ") || l.starts_with("ANSWERED "))
        .map(str::to_string)
        .collect();
    if lines.len() != CALLS.len() {
        return Err(format!("{} of {} calls ran:\n{text}", lines.len(), CALLS.len()).into());
    }
    Ok(lines)
}

fn every_call_raises(engine: &[&str]) -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut wrong = Vec::new();
    for (call, line) in CALLS.iter().zip(outcomes(dir.path(), engine)?) {
        // Raised, and for the outage: not an unknown method or a bad argument.
        let about_the_database = line.contains("127.0.0.1:1") || line.contains("HTTP error");
        if !line.starts_with("RAISED ") || !about_the_database {
            wrong.push(format!("{call}\n    {line}"));
        }
    }
    assert!(wrong.is_empty(), "{engine:?}\n{}", wrong.join("\n"));
    Ok(())
}

#[test]
fn an_outage_raises_on_the_tree_walker() -> TestResult {
    every_call_raises(&["--tree"])
}

#[test]
fn an_outage_raises_on_the_vm() -> TestResult {
    every_call_raises(&["--vm"])
}
