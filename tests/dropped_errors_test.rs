//! Errors that used to be dropped (scripts/lint_swallowed.py): each is now
//! raised or written where somebody reads it.
#![cfg(all(feature = "sqlite", unix))]

use std::error::Error;
use std::path::Path;
use std::process::{Command, Output};

type Outcome = Result<(), Box<dyn Error>>;

fn write(root: &Path, file: &str, source: &str) -> Outcome {
    let path = root.join(file);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(std::fs::write(path, source)?)
}

fn soli(root: &Path, args: &[&str]) -> Result<Output, Box<dyn Error>> {
    Ok(Command::new(env!("CARGO_BIN_EXE_soli"))
        .args(args)
        .current_dir(root)
        .env("SOLIDB_HOST", "http://127.0.0.1:1")
        .output()?)
}

fn both(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A post in one database, its comments in another.
fn two_databases(root: &Path) -> Outcome {
    write(
        root,
        "config/database.toml",
        "default = \"primary\"\n\n[connections.primary]\nadapter = \"sqlite\"\nurl = \
         \"sqlite://db/primary.db\"\n\n[connections.archive]\nadapter = \"sqlite\"\nurl = \
         \"sqlite://db/archive.db\"\n",
    )?;
    write(root, "config/routes.sl", "get(\"/\", \"home#index\")\n")?;
    write(
        root,
        "app/models/post.sl",
        "class Post < Model\n  connection \"archive\"\n  has_many \"comments\"\nend\n",
    )?;
    write(
        root,
        "app/models/comment.sl",
        "class Comment < Model\n  belongs_to \"post\", counter_cache: true\nend\n",
    )?;
    std::fs::create_dir_all(root.join("db"))?;
    Ok(())
}

#[test]
fn a_counter_cache_is_written_in_the_parents_database() -> Outcome {
    let dir = tempfile::tempdir()?;
    two_databases(dir.path())?;
    let run = soli(
        dir.path(),
        &[
            "runner",
            "-e",
            "post = Post.create({\"title\": \"t\"}); Comment.create({\"post_id\": post.id}); \
             print(\"count \" + str(Post.find(post.id).comments_count))",
        ],
    )?;
    assert!(both(&run).contains("count 1"), "{}", both(&run));
    Ok(())
}

#[test]
fn a_counter_cache_that_cannot_be_written_is_reported() -> Outcome {
    let dir = tempfile::tempdir()?;
    two_databases(dir.path())?;
    let run = soli(
        dir.path(),
        &[
            "runner",
            "-e",
            "Comment.create({\"post_id\": \"absent\"}); print(\"comments \" + str(Comment.count))",
        ],
    )?;
    let text = both(&run);
    assert!(text.contains("comments 1"), "{text}");
    assert!(
        text.contains("counter cache: posts/absent.comments_count is off by 1"),
        "{text}"
    );
    Ok(())
}

#[test]
fn a_migration_file_that_is_no_migration_is_named() -> Outcome {
    let dir = tempfile::tempdir()?;
    two_databases(dir.path())?;
    write(
        dir.path(),
        "db/migrations/add_users.sl",
        "def up(db: Any)\nend\n",
    )?;
    let run = soli(dir.path(), &["db:migrate", "up"])?;
    assert!(
        both(&run).contains("add_users.sl: skipped, a migration is named"),
        "{}",
        both(&run)
    );
    Ok(())
}

#[test]
fn a_migration_that_cannot_be_read_stops_the_run() -> Outcome {
    let dir = tempfile::tempdir()?;
    two_databases(dir.path())?;
    // Not a file: reading it fails whoever runs the test, root included.
    std::fs::create_dir_all(dir.path().join("db/migrations/20260101000000_users.sl"))?;
    let run = soli(dir.path(), &["db:migrate", "up"])?;
    assert!(!run.status.success(), "{}", both(&run));
    assert!(
        both(&run).contains("20260101000000_users.sl: cannot be read"),
        "{}",
        both(&run)
    );
    Ok(())
}

#[test]
fn a_coverage_report_that_cannot_be_written_fails_the_run() -> Outcome {
    let dir = tempfile::tempdir()?;
    write(
        dir.path(),
        ".env.test",
        "SOLI_DB_ADAPTER=sqlite\nDATABASE_URL=sqlite::memory:\n",
    )?;
    write(dir.path(), "app/models/two.sl", "def two\n  2\nend\n")?;
    write(
        dir.path(),
        "tests/two_spec.sl",
        "describe(\"two\") do\n  test(\"is two\") do\n    assert_eq(1 + 1, 2)\n  end\nend\n",
    )?;
    write(dir.path(), "coverage", "a file, not a directory")?;
    let run = soli(dir.path(), &["test", "--coverage=json"])?;
    assert!(!run.status.success(), "{}", both(&run));
    assert!(
        both(&run).contains("Coverage report not written"),
        "{}",
        both(&run)
    );
    Ok(())
}
