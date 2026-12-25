//! Relations on a SQL adapter (SQLite): `has_many`, `belongs_to`, `has_one`,
//! has_and_belongs_to_many and `dependent:` cascades read and write through
//! the adapter. They built SoliDB queries, so on SQL every read raised — or,
//! for `.all` and `.length`, answered the error text as if it were the rows —
//! and `belongs_to` hydrated the target into the owner's class. A relation
//! from another bounded context to a `private class` is refused, as naming the
//! class is.

use std::path::Path;

fn sqlite_script(dir: &Path, script: &str) -> Vec<String> {
    std::fs::write(dir.join("script.sl"), script).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
        .arg("script.sl")
        .current_dir(dir)
        .env("SOLI_DB_ADAPTER", "sqlite")
        .env(
            "DATABASE_URL",
            format!("sqlite://{}/app.sqlite3", dir.display()),
        )
        .output()
        .expect("run soli");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout.lines().map(str::to_string).collect()
}

const CHECK: &str = r#"
def check(label, action)
  try
    print(label, action())
  catch e
    print(label, "raised:", e)
  end
end
"#;

#[test]
fn relations_read_and_cascade_on_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let script = format!(
        "{CHECK}{}",
        r#"
class Owner < Model
  has_many("pets", {"dependent": "delete"})
  has_one("profile")
  has_many("toys", {"dependent": "nullify"})

  def greet
    "owner #{@name}"
  end
end
class Pet < Model
  belongs_to("owner")
end
class Profile < Model
  belongs_to("owner")
end
class Toy < Model
  belongs_to("owner")
end
class Article < Model
  has_and_belongs_to_many("tags")
end
class Tag < Model
  has_and_belongs_to_many("articles")
end

ada = Owner.create({"name": "ada"})
bob = Owner.create({"name": "bob"})
Pet.create({"name": "rex", "owner_id": ada._key})
Pet.create({"name": "tom", "owner_id": ada._key})
Pet.create({"name": "kit", "owner_id": bob._key})
Profile.create({"bio": "hi", "owner_id": ada._key})
Toy.create({"name": "ball", "owner_id": ada._key})

check("count", fn() { ada.pets.count })
check("names", fn() { ada.pets.all.map { |p| p.name }.sort() })
check("length", fn() { ada.pets.length })
check("chained where", fn() { ada.pets.where({"name": "tom"}).count })
check("index", fn() { ada.pets.order("name", "asc").all[0].name })
check("belongs_to", fn() { pet = Pet.where({"name": "kit"}).first
  [type(pet.owner), pet.owner.greet] })
check("has_one", fn() { ada.profile.bio })
check("unsaved owner", fn() { Owner.new().pets.count })
article = Article.create({"title": "t"})
article.add_tag(Tag.create({"name": "soli"}))
article.add_tag(Tag.create({"name": "ruby"}))
check("habtm", fn() { article.tags.map { |t| t.name } })
ada.delete
check("dependent delete", fn() { Pet.where({"owner_id": ada._key}).count })
check("dependent nullify", fn() { Toy.where({"name": "ball"}).first.owner_id })
check("other owner", fn() { bob.pets.count })
check("string where", fn() { Owner.where("doc.name == 'x'").all })
"#
    );
    let lines = sqlite_script(dir.path(), &script);
    let refused = lines.last().cloned().unwrap_or_default();
    assert_eq!(
        lines[..lines.len() - 1],
        [
            "count 2",
            "names [rex, tom]",
            "length 2",
            "chained where 1",
            "index rex",
            "belongs_to [Owner, owner bob]",
            "has_one hi",
            "unsaved owner 0",
            "habtm [soli, ruby]",
            "dependent delete 0",
            "dependent nullify null",
            "other owner 1",
        ]
    );
    // A failed read raises: it used to answer `.all` with its error text.
    assert!(
        refused.starts_with("string where raised:") && refused.contains("SoliDB-only"),
        "{refused}"
    );
}

#[test]
fn a_relation_cannot_reach_another_contexts_private_model() {
    let dir = tempfile::tempdir().unwrap();
    let script = format!(
        "{CHECK}{}",
        r#"
module Billing
  private class Ledger < Model
  end

  class Account < Model
    has_many("ledgers")
  end

  class Statement < Model
    belongs_to("ledger", {"class_name": "Billing::Ledger"})
  end
end

module Shipping
  class Parcel < Model
    belongs_to("ledger", {"class_name": "Billing::Ledger"})
  end
end

account = Billing::Account.create({"name": "acme"})
ledger = Billing::Account.find(account._key).ledgers.create({"amount": 30})
check("inside", fn() { Billing::Statement.create({"ledger_id": ledger._key}).ledger.amount })
check("inside has_many", fn() { account.ledgers.count })
parcel = Shipping::Parcel.create({"ledger_id": ledger._key})
check("outside", fn() { parcel.ledger })
check("outside includes", fn() { Shipping::Parcel.includes("ledger").all })
check("by name", fn() { Billing::Ledger.count })
"#
    );
    let lines = sqlite_script(dir.path(), &script);
    assert_eq!(lines[0], "inside 30");
    assert_eq!(lines[1], "inside has_many 1");
    for (line, label) in lines[2..]
        .iter()
        .zip(["outside", "outside includes", "by name"])
    {
        assert!(
            line.starts_with(&format!("{label} raised:"))
                && line.contains("Billing::Ledger")
                && line.contains("private to Billing"),
            "{line}"
        );
    }
}

#[test]
fn association_order_and_counts_preserve_duplicate_links_but_ignore_missing_targets() {
    let dir = tempfile::tempdir().unwrap();
    let lines = sqlite_script(
        dir.path(),
        r#"
class Article < Model
  has_and_belongs_to_many("tags")
  has_many("notes")
end
class Tag < Model
  soft_delete
  has_and_belongs_to_many("articles")
end
class ArticlesTag < Model
end
class Note < Model
  belongs_to("article")
end
a = Article.create({"title": "a"})
b = Article.create({"title": "b"})
x = Tag.create({"name": "x"})
y = Tag.create({"name": "y"})
a.add_tag(y)
a.add_tag(x)
ArticlesTag.create({"article_id": a._key, "tag_id": x._key})
ArticlesTag.create({"article_id": a._key, "tag_id": "missing"})
Note.create({"article_id": a._key})
Note.create({"article_id": a._key})
print(a.tags.map(fn(t) t.name))
print(Article.includes("tags").order("title", "asc").all.first.tags.map(fn(t) t.name))
print(Article.includes_count("tags").includes_count("notes").order("title", "asc").all.map(fn(v) [v.tags_count, v.notes_count]))
y.delete()
print(Article.includes_count("tags").includes_count("notes").order("title", "asc").all.map(fn(v) [v.tags_count, v.notes_count]))
"#,
    );
    assert_eq!(
        lines,
        [
            "[y, x]",
            "[y, x, x]",
            "[[3, 2], [0, 0]]",
            "[[2, 2], [0, 0]]"
        ]
    );
}

#[test]
#[cfg(feature = "sqlite")]
fn column_counts_group_foreign_keys_and_check_the_associated_id() {
    let dir = tempfile::tempdir().unwrap();
    let conn = rusqlite::Connection::open(dir.path().join("app.sqlite3")).unwrap();
    conn.execute_batch(
        "CREATE TABLE articles(id INTEGER PRIMARY KEY, title TEXT);
         CREATE TABLE tags(id INTEGER PRIMARY KEY, name TEXT);
         CREATE TABLE articles_tags(id INTEGER PRIMARY KEY, article_id INTEGER, tag_id INTEGER);
         CREATE TABLE notes(id INTEGER PRIMARY KEY, article_id INTEGER);
         INSERT INTO articles VALUES (1,'a'),(2,'b');
         INSERT INTO tags VALUES (42,'x');
         INSERT INTO articles_tags VALUES (1,1,42),(2,1,42),(3,1,99);
         INSERT INTO notes VALUES (1,1),(2,1),(3,1);",
    )
    .unwrap();
    drop(conn);
    let lines = sqlite_script(
        dir.path(),
        r#"
class Article < Model
  table "articles"
  has_and_belongs_to_many("tags")
  has_many("notes")
end
class Tag < Model
  table "tags"
end
class Note < Model
  table "notes"
end
print(Article.includes_count("tags").includes_count("notes").order("title", "asc").all.map(fn(v) [v.tags_count, v.notes_count]))
"#,
    );
    assert_eq!(lines, ["[[2, 3], [0, 0]]"]);
}

/// The numbers of a `table "…"` model are read as text. A sort used that text,
/// so `9` came before `50`, and with a limit the query answered other rows.
#[test]
#[cfg(feature = "sqlite")]
fn every_ordered_read_of_a_column_table_sorts_numbers_as_numbers(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let conn = rusqlite::Connection::open(dir.path().join("app.sqlite3"))?;
    conn.execute_batch(
        "CREATE TABLE authors(id INTEGER PRIMARY KEY, name TEXT);
         CREATE TABLE posts(id INTEGER PRIMARY KEY, author_id INTEGER, price DECIMAL(10,2), ratio REAL);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 50)
         INSERT INTO posts SELECT i, 1 + i % 12, i * 1.5, i * 0.5 FROM n;
         INSERT INTO authors SELECT id, 'a' || id FROM posts WHERE id <= 12;",
    )?;
    drop(conn);
    let lines = sqlite_script(
        dir.path(),
        r#"
class Author < Model
  table "authors"
  has_many("posts")
end
class Post < Model
  table "posts"
  belongs_to("author")
end
def ids(rows)
  rows.map { |row| row.id }
end
print(ids(Post.order("id", "desc").limit(6).all))
print(ids(Post.order("id", "asc").limit(6).all))
print(ids(Post.order("price", "desc").limit(3).all))
print(ids(Post.order("ratio", "desc").limit(3).all))
print([Post.order("id", "desc").first.id, Post.order("id", "asc").last.id])
print(Post.first_by("author_id", 10).id)
print(ids(Post.order("id", "asc").paginate(page: 2, per: 5)["records"]))
print(ids(Post.order("id", "asc").offset(47).all))
print(ids(Post.order({"author_id": "desc", "id": "desc"}).limit(3).all))
print(ids(Author.find(10).posts.order("id", "desc").all))
print(ids(Post.where({"author_id": 10}).order("id", "asc").all))
print(ids(Post.includes("author").order("id", "desc").limit(3).all))
print(ids(Author.join("posts").order("id", "desc").limit(3).all))
print(Post.select("ratio").order("id", "desc").limit(2).all.map { |row| row.ratio })
"#,
    );
    assert_eq!(
        lines,
        [
            "[50, 49, 48, 47, 46, 45]",
            "[1, 2, 3, 4, 5, 6]",
            "[50, 49, 48]",
            "[50, 49, 48]",
            "[50, 50]",
            "9",
            "[6, 7, 8, 9, 10]",
            "[48, 49, 50]",
            "[47, 35, 23]",
            "[45, 33, 21, 9]",
            "[9, 21, 33, 45]",
            "[50, 49, 48]",
            "[12, 11, 10]",
            "[25, 24.5]",
        ]
    );
    Ok(())
}

/// On a `table "…"` model each batch was the first one again, for ever, and a
/// filter given to `join` or `includes` was looked up on the parent's table.
#[test]
#[cfg(feature = "sqlite")]
fn batches_and_filtered_relations_of_a_column_table() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let conn = rusqlite::Connection::open(dir.path().join("app.sqlite3"))?;
    conn.execute_batch(
        "CREATE TABLE authors(id INTEGER PRIMARY KEY, name TEXT);
         CREATE TABLE posts(id INTEGER PRIMARY KEY, author_id INTEGER, kind TEXT, price INTEGER);
         INSERT INTO authors VALUES (1,'ada'),(2,'bob'),(9,'eve'),(10,'zoe'),(11,'max');
         INSERT INTO posts VALUES (1,1,'a',5),(2,1,'b',50),(3,2,'a',7),(4,10,'b',9);",
    )?;
    drop(conn);
    let lines = sqlite_script(
        dir.path(),
        r#"
class Author < Model
  table "authors"
  has_many("posts")
end
class Post < Model
  table "posts"
  belongs_to("author")
end
seen = []
Author.find_each(fn(a) {
  seen.push(a.id)
  throw "endless" if seen.length > 9
}, {"batch_size": 2})
print(seen)
sizes = []
Author.where({"name": {"ne": "bob"}}).in_batches(fn(rows) {
  sizes.push(rows.map { |a| a.id })
  throw "endless" if sizes.length > 9
}, {"batch_size": 2})
print(sizes)
def names(rows)
  rows.map { |a| a.name }
end
print(names(Author.join("posts", {"kind": "b"}).order("id").all))
print(names(Author.join("posts", {"price": {"gt": 6}}).where({"name": {"ne": "zoe"}}).order("id").all))
print(Author.join("posts", {"kind": "a"}).count)
print(Author.includes("posts", {"kind": "a"}).order("id").all.map { |a| a["posts"].length })
print(Author.includes("posts", {"price": {"gte": 9}}).order("id").all.map { |a| a["posts"].length })
print(names(Author.join("posts", {"kind": "a"}).includes("posts", {"kind": "b"}).order("id").all))
print(Author.join("posts", "doc.price > @p", {"p": 6}).all.length rescue "refused")
"#,
    );
    assert_eq!(
        lines,
        [
            "[1, 2, 9, 10, 11]",
            "[[1, 9], [10, 11]]",
            "[ada, zoe]",
            "[ada, bob]",
            "2",
            "[1, 1, 0, 0, 0]",
            "[1, 0, 0, 1, 0]",
            "[ada, bob]",
            "refused",
        ]
    );
    Ok(())
}

#[test]
#[cfg(feature = "sqlite")]
fn a_record_just_read_from_a_table_with_dates_is_unchanged(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let conn = rusqlite::Connection::open(dir.path().join("app.sqlite3"))?;
    conn.execute_batch(
        "CREATE TABLE authors(id INTEGER PRIMARY KEY, name TEXT, born DATE);
         CREATE TABLE posts(id INTEGER PRIMARY KEY, author_id INTEGER, title TEXT, at DATETIME);
         INSERT INTO authors VALUES (1,'ada','2026-12-01');
         INSERT INTO posts VALUES (1,1,'one','2026-12-01 10:00:00'),(2,1,NULL,NULL);",
    )?;
    drop(conn);
    let lines = sqlite_script(
        dir.path(),
        r#"
class Author < Model
  table "authors"
  has_many("posts")
end
class Post < Model
  table "posts"
  belongs_to("author")
end
def state(label, record)
  print(label, record.changed?, record.changes)
end
state("list", Post.order("id").limit(5).all.first)
state("nil date", Post.order("id").all[1])
state("first", Post.order("id").first)
state("find", Post.find(1))
state("find_by", Post.find_by("title", "one"))
state("batch", Post.order("id").includes("author").all.first)
state("included", Author.includes("posts").all.first)
created = Post.create({"title": "two", "author_id": 1, "at": "2026-12-02 08:00:00"})
state("created", created)
created.title = "three"
state("edited", created)
created.save
state("saved", created)
post = Post.order("id").all.first
print(post.at.year, post._key, post.id, post.title)
found = Post.find(1)
print(found.at.year, found.reload.at.year, found.author.born.year, found.changed?, found.author.changed?)
post.at = DateTime.parse("2027-01-02T00:00:00Z")
print(post.changed?, post.changes.keys)
"#,
    );
    assert_eq!(
        lines,
        [
            "list false {}",
            "nil date false {}",
            "first false {}",
            "find false {}",
            "find_by false {}",
            "batch false {}",
            "included false {}",
            "created false {}",
            "edited true {title => [two, three]}",
            "saved false {}",
            "2026 1 1 one",
            "2026 2026 2026 false false",
            "true [at]",
        ]
    );
    Ok(())
}
