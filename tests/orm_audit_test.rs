//! ORM defects found by the December 2026 audit, driven from Soli code on
//! SQLite, on a throwaway Postgres when there is one, and against a stub that
//! records what a SoliDB would have been asked.
#![cfg(feature = "sqlite")]

use std::io::Error;
use std::path::Path;

type Outcome = Result<(), Box<dyn std::error::Error>>;

/// Run `script` in `dir`; its lines, or an error holding all it said.
fn soli(dir: &Path, env: &[(&str, &str)], script: &str) -> Result<Vec<String>, Error> {
    std::fs::write(dir.join("script.sl"), script)?;
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
        .arg("script.sl")
        .current_dir(dir)
        .envs(env.iter().copied())
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::other(format!("{stdout}{stderr}")));
    }
    Ok(stdout.lines().map(str::to_string).collect())
}

fn on_sqlite(dir: &Path, script: &str) -> Result<Vec<String>, Error> {
    let url = format!("sqlite://{}/app.sqlite3", dir.display());
    let env = [
        ("SOLI_DB_ADAPTER", "sqlite"),
        ("DATABASE_URL", url.as_str()),
        ("SOLI_ENCRYPTION_KEY", "audit-test-key-please-rotate"),
    ];
    soli(dir, &env, script)
}

/// `owner.rel.create(params)` was the one mass assignment `attr_accessible`
/// did not see: a request added `approved` through the relation.
#[test]
fn a_relation_create_keeps_to_the_whitelist() -> Outcome {
    let dir = tempfile::tempdir()?;
    let lines = on_sqlite(
        dir.path(),
        r##"
class Author < Model
  has_many("posts")
  has_many("animals")
end
class Post < Model
  belongs_to("author")
  attr_accessible("title", "pages")
  pages: Int
end
class Animal < Model
  belongs_to("author")
end
class Dog < Animal
end
author = Author.create({"name": "Ada"})
other = Author.create({"name": "Eve"})
post = author.posts.create({"title": "t", "pages": "12", "approved": true, "author_id": other._key})
print(post._errors, post.approved)
stored = Post.find(post._key)
print(stored.title, stored.pages + 1, stored.approved, stored.author_id == author._key)
pet = author.animals.create({"name": "Rex", "type": "Dog"})
print(Animal.find(pet._key).class, pet.name)
"##,
    )?;
    assert_eq!(lines, ["null null", "t 13 null true", "Animal Rex"]);
    Ok(())
}
