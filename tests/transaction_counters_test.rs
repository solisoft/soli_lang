//! Counters written inside `Model.transaction` while other clients write the
//! same row, on a real SoliDB. Each client is a `soli` process of its own.
//!
//! Needs a server: `SOLIDB_DRIVER_TEST_HOST=127.0.0.1:6745` (credentials from
//! `SOLIDB_USERNAME` / `SOLIDB_PASSWORD`, `admin`/`admin` by default). Without
//! one the tests skip, or fail where CI requires the service.
#![cfg(feature = "solidb-driver")]

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Output, Stdio};

type Outcome = Result<(), Box<dyn std::error::Error>>;

const MODELS: &str = r#"
class Ledger < Model
  has_many("entries")
end

class Entry < Model
  belongs_to("ledger", {"counter_cache": true})
end
"#;

/// The host of the test server, or `None` once the skip is recorded.
fn server() -> Option<String> {
    match std::env::var("SOLIDB_DRIVER_TEST_HOST") {
        Ok(host) if !host.is_empty() => Some(host),
        _ => {
            solilang::platform::test_skip::skip("solidb", "SOLIDB_DRIVER_TEST_HOST is unset");
            None
        }
    }
}

/// `soli <name>.sl`, the script being [`MODELS`] then `body`.
fn client(dir: &Path, host: &str, name: &str, body: &str) -> std::io::Result<Command> {
    let file = format!("{name}.sl");
    std::fs::write(dir.join(&file), format!("{MODELS}{body}"))?;
    let credential = |name: &str| std::env::var(name).unwrap_or_else(|_| "admin".into());
    let database = dir.file_name().unwrap_or_default().to_string_lossy();
    let database: String = database
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    let mut command = Command::new(env!("CARGO_BIN_EXE_soli"));
    command
        .arg(file)
        .current_dir(dir)
        .env("SOLIDB_HOST", format!("http://{host}"))
        .env("SOLIDB_DATABASE", format!("soli_counters_{database}"))
        .env("SOLIDB_USERNAME", credential("SOLIDB_USERNAME"))
        .env("SOLIDB_PASSWORD", credential("SOLIDB_PASSWORD"));
    Ok(command)
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

const SETUP: &str = r#"
Entry.create({"note": "creates the collection"})
Ledger.create({"name": "main", "hits": 0}, {"key": "L"})
print("ready")
"#;

const COUNTS: &str = r#"
ledger = Ledger.find("L")
entries = Entry.where({"ledger_id": "L"}).count
print("entries #{entries} counted #{ledger.entries_count ?? 0} hits #{ledger.hits}")
"#;

/// 3.8.0 read the row, then wrote it, in the transaction: two that had both
/// read it refused each other's write. The counter cache stayed behind and
/// the block committed all the same; `increment` raised.
///
/// A transaction waits half a second for the row: on a slow machine a block is
/// still refused, whole, and is run again.
#[test]
fn concurrent_transactions_count_every_write() -> Outcome {
    let Some(host) = server() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let setup = client(dir.path(), &host, "setup", SETUP)?.output()?;
    assert!(text(&setup).contains("ready"), "{}", text(&setup));

    let writers = (0..4)
        .map(|n| {
            client(
                dir.path(),
                &host,
                &format!("writer{n}"),
                r#"
ledger = Ledger.find("L")
stored = 0
refused = 0
while stored < 15 && refused < 200
  try
    Ledger.transaction do
      Entry.create({"ledger_id": "L", "number": stored})
      ledger.increment("hits", 2)
    end
    stored += 1
  catch e
    throw e unless e.to_s.includes?("TransactionConflict")

    refused += 1
  end
end
print("wrote #{stored}")
"#,
            )?
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        })
        .collect::<Result<Vec<_>, _>>()?;
    for writer in writers {
        let output = writer.wait_with_output()?;
        assert!(text(&output).contains("wrote 15"), "{}", text(&output));
    }

    let counts = client(dir.path(), &host, "counts", COUNTS)?.output()?;
    assert!(
        text(&counts).contains("entries 60 counted 60 hits 120"),
        "{}",
        text(&counts)
    );
    Ok(())
}

/// The row is held by a transaction that read it, so the counter cannot move:
/// the block fails as a whole. It used to commit the entry with a line on
/// stderr, and the count was wrong from then on.
#[test]
fn a_counter_cache_that_loses_a_conflict_rolls_the_block_back() -> Outcome {
    let Some(host) = server() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let setup = client(dir.path(), &host, "setup", SETUP)?.output()?;
    assert!(text(&setup).contains("ready"), "{}", text(&setup));

    // Reads the row in a transaction and keeps it open until `done` exists.
    let mut holder = client(
        dir.path(),
        &host,
        "holder",
        r#"
Ledger.transaction do
  Ledger.find("L")
  print("holding")
  for _ in 0...200
    break if File.exists("done")

    sleep(0.05)
  end
end
"#,
    )?
    .stdout(Stdio::piped())
    .spawn()?;
    let mut line = String::new();
    BufReader::new(holder.stdout.take().ok_or("no stdout")?).read_line(&mut line)?;

    let writer = client(
        dir.path(),
        &host,
        "writer",
        r#"
try
  Ledger.transaction do
    Entry.create({"ledger_id": "L"})
  end
  print("committed")
catch e
  print("refused: #{e}")
end
"#,
    )?
    .output();
    std::fs::write(dir.path().join("done"), "")?;
    holder.wait()?;
    assert_eq!(line.trim(), "holding");
    let said = text(&writer?);
    assert!(
        said.contains("refused:") && said.contains("counter cache ledgers/L.entries_count"),
        "{said}"
    );
    assert!(said.contains("nothing was stored"), "{said}");

    let counts = client(dir.path(), &host, "counts", COUNTS)?.output()?;
    assert!(
        text(&counts).contains("entries 0 counted 0 hits 0"),
        "{}",
        text(&counts)
    );
    Ok(())
}
