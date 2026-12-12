//! Keep the intermediate cancellation state observable by interrupting cleanup.
#![cfg(feature = "sqlite")]

#[test]
fn retry_cannot_revive_a_cancelled_job() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("jobs.sqlite");
    let run = |source: &str| -> Result<String, Box<dyn std::error::Error>> {
        std::fs::write(dir.path().join("job.sl"), source)?;
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
            .arg("job.sl")
            .current_dir(dir.path())
            .env("SOLI_DB_ADAPTER", "sqlite")
            .env("DATABASE_URL", format!("sqlite://{}", path.display()))
            .output()?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(String::from_utf8(result.stdout)?.trim().to_owned())
    };
    let id = run(r#"print(Job.enqueue("Noop", {}, "cancel_test"))"#)?;
    let db = rusqlite::Connection::open(path.as_path())?;
    db.execute_batch(
        "CREATE TRIGGER pause_cleanup BEFORE DELETE ON _jobs
                      BEGIN SELECT RAISE(ABORT, 'pause cleanup'); END;",
    )?;
    let output = run(&format!(
        r#"
try {{
    Job.cancel("{id}")
}} catch e {{
    print(str(e).includes?("pause cleanup"))
}}
try {{
    Job.retry("{id}")
}} catch e {{
    print(str(e).includes?("cancelled"))
}}
print(Job.queues)
"#
    ))?;
    assert_eq!(output.lines().collect::<Vec<_>>(), ["true", "true", "[]"]);
    let state: String = db.query_row(
        "SELECT doc ->> '$.state' FROM _jobs WHERE _key = ?1",
        [&id],
        |row| row.get(0),
    )?;
    assert_eq!(state, "cancelled");
    Ok(())
}
