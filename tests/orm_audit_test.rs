//! ORM defects found by the December 2026 audit, driven from Soli code on
//! SQLite, on a throwaway Postgres when there is one, and against a stub that
//! records what a SoliDB would have been asked.
#![cfg(feature = "sqlite")]

use std::io::{Error, Read, Write};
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

/// A SQL row has no `_id` to say which collection it is from: an event whose
/// `type` was "User" loaded as a `User`, and could not be saved or deleted.
#[test]
fn a_type_field_does_not_turn_a_row_into_another_model() -> Outcome {
    let dir = tempfile::tempdir()?;
    let lines = on_sqlite(
        dir.path(),
        r##"
class User < Model
end
class Event < Model
end
class Animal < Model
end
class Dog < Animal
end
event = Event.create({"type": "User", "name": "click"})
found = Event.find(event._key)
print(found.class)
found.name = "changed"
print(found.save, Event.where({"name": "changed"}).count, User.count)
Event.where({"name": "changed"}).first.delete
print(Event.count)
Dog.create({"name": "Rex"})
print(Animal.all.first.class)
"##,
    )?;
    assert_eq!(lines, ["Event", "true 1 0", "0", "Dog"]);
    Ok(())
}

/// `.join` on a `has_many as:` relation compared the key only: an article
/// matched the comment of the video that has the same key.
#[test]
fn a_polymorphic_join_compares_the_type() -> Outcome {
    let dir = tempfile::tempdir()?;
    let db = rusqlite::Connection::open(dir.path().join("app.sqlite3"))?;
    db.execute_batch(
        "CREATE TABLE col_articles (id INTEGER PRIMARY KEY, title TEXT);
         CREATE TABLE col_notes (id INTEGER PRIMARY KEY, body TEXT,
                                 notable_type TEXT, notable_id INTEGER);
         INSERT INTO col_articles VALUES (1, 'a'), (2, 'b');
         INSERT INTO col_notes VALUES (1, 'x', 'Video', 1), (2, 'x', 'ColArticle', 2);",
    )?;
    drop(db);
    let lines = on_sqlite(
        dir.path(),
        r##"
class Comment < Model
  belongs_to("commentable", {"polymorphic": true})
end
class Article < Model
  has_many("comments", {"as": "commentable"})
end
class Video < Model
  has_many("comments", {"as": "commentable"})
end
class ColNote < Model
  table "col_notes"
  belongs_to("notable", {"polymorphic": true})
end
class ColArticle < Model
  table "col_articles"
  has_many("col_notes", {"as": "notable"})
end
Article.create({"title": "a"}, {"key": "1"})
video = Video.create({"title": "v"}, {"key": "1"})
video.comments.create({"body": "x"})
print(Article.join("comments").count, Video.join("comments").count)
print(Article.join("comments", {"body": "x"}).count, Video.join("comments", {"body": "x"}).count)
Article.join("comments").delete_all
print(Article.count)
print(ColArticle.join("col_notes").all.map { |a| a.title }.join(","))
"##,
    )?;
    assert_eq!(lines, ["0 1", "0 1", "1", "b"]);
    Ok(())
}

/// `update_all` wrote an `encrypts` field as it came.
#[test]
fn update_all_encrypts() -> Outcome {
    let dir = tempfile::tempdir()?;
    let lines = on_sqlite(
        dir.path(),
        r##"
class Patient < Model
  encrypts(:ssn)
end
Patient.create({"ssn": "111", "n": 1})
Patient.where({"n": 1}).update_all({"ssn": "PLAINTEXT", "n": 2})
row = Patient.all.first
print(row.ssn, row.n)
"##,
    )?;
    assert_eq!(lines, ["PLAINTEXT 2"]);
    let db = rusqlite::Connection::open(dir.path().join("app.sqlite3"))?;
    let stored: String =
        db.query_row("SELECT doc ->> '$.ssn' FROM patients", [], |row| row.get(0))?;
    assert_ne!(stored, "PLAINTEXT");

    // With no key, refused: never written in clear.
    let url = format!("sqlite://{}/app.sqlite3", dir.path().display());
    let lines = soli(
        dir.path(),
        &[
            ("SOLI_DB_ADAPTER", "sqlite"),
            ("DATABASE_URL", url.as_str()),
            ("SOLI_ENCRYPTION_KEY", ""),
        ],
        r##"
class Patient < Model
  encrypts(:ssn)
end
try
  Patient.where({"n": 2}).update_all({"ssn": "PLAINTEXT"})
catch e
  print(str(e).includes?("no encryption key"))
end
"##,
    )?;
    assert_eq!(lines, ["true"]);
    Ok(())
}

/// The recipe of www/docs/models.md, "Values already stored in clear": they
/// are encrypted by a save that names the field, and a wrong key is noticed before anything is
/// encrypted a second time.
#[test]
fn values_stored_in_clear_are_encrypted_by_saving_them() -> Outcome {
    let dir = tempfile::tempdir()?;
    let models = r##"
class Patient < Model
  encrypts(:ssn)
end
class ColPatient < Model
  table "col_patients"
  encrypts(:ssn)
end
"##;
    let recipe = |model: &str| {
        r##"
unreadable = 0
MODEL.find_each { |row|
  unreadable += 1 if row.ssn.present? && Regex.matches("^(soli2:.*|[A-Za-z0-9+/]{38,}={0,2})$", row.ssn)
}
throw "wrong SOLI_ENCRYPTION_KEY? #{unreadable} values cannot be read" if unreadable > 0

MODEL.find_each { |row|
  print("not saved", row.id, row._errors) unless row.ssn.nil? || row.save({"ssn": row.ssn})
}
"##
        .replace("MODEL", model)
    };
    let db = rusqlite::Connection::open(dir.path().join("app.sqlite3"))?;
    db.execute_batch(
        "CREATE TABLE col_patients (id INTEGER PRIMARY KEY, ssn TEXT);
         INSERT INTO col_patients VALUES (1, 'CLEAR'), (2, NULL);",
    )?;
    let create = "Patient.create({\"ssn\": \"111\"})\nPatient.create({\"n\": 1})\n";
    on_sqlite(dir.path(), &format!("{models}{create}"))?;
    db.execute_batch("UPDATE patients SET doc = json_set(doc, '$.ssn', 'CLEAR') WHERE doc ->> '$.ssn' IS NOT NULL")?;

    let both = format!("{}{}", recipe("Patient"), recipe("ColPatient"));
    let show = "print(Patient.all.map { |p| p.ssn }.compact, ColPatient.find(1).ssn)\n";
    let stored = || -> rusqlite::Result<(String, String)> {
        db.query_row(
            "SELECT (SELECT doc ->> '$.ssn' FROM patients WHERE doc ->> '$.ssn' IS NOT NULL),
                    (SELECT ssn FROM col_patients WHERE id = 1)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    };
    let lines = on_sqlite(dir.path(), &format!("{models}{both}{show}"))?;
    assert_eq!(lines, ["[CLEAR] CLEAR"]);
    let (document, column) = stored()?;
    assert!(
        document.len() > 38 && column.len() > 38,
        "{document} {column}"
    );

    // Another key: refused, and nothing is written.
    let url = format!("sqlite://{}/app.sqlite3", dir.path().display());
    let env = [
        ("SOLI_DB_ADAPTER", "sqlite"),
        ("DATABASE_URL", url.as_str()),
        ("SOLI_ENCRYPTION_KEY", "another-key"),
    ];
    let refused = soli(dir.path(), &env, &format!("{models}{both}"));
    let said = refused.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(said.contains("1 values cannot be read"), "{said}");
    assert_eq!(stored()?, (document, column));
    Ok(())
}

/// A value copied in the database to another field or table does not decrypt
/// there. What an older version wrote still does, and `bound_as` keeps the
/// values of a field that was renamed.
#[test]
fn an_encrypted_value_opens_only_in_its_own_field() -> Outcome {
    let dir = tempfile::tempdir()?;
    let db = rusqlite::Connection::open(dir.path().join("app.sqlite3"))?;
    db.execute_batch("CREATE TABLE people (id INTEGER PRIMARY KEY, ssn TEXT, bio TEXT)")?;
    let lines = on_sqlite(
        dir.path(),
        r##"
class Patient < Model
  encrypts(:ssn, :bio)
end
class Admin < Model
  encrypts(:ssn)
end
class Doctor < Patient
end
class Person < Model
  table "people"
  encrypts(:ssn, :bio)
end
class Human < Model
  table "people"
  encrypts(:ssn)
end
Patient.create({"ssn": "111", "bio": "b"})
Doctor.create({"ssn": "222"})
Admin.create({"ssn": "a"})
Person.create({"ssn": "333", "bio": "c"})
print(Patient.all.map { |p| p.ssn }.sort, Doctor.all.first.ssn, Admin.all.first.ssn)
print(Person.all.first.ssn, Person.all.first.bio, Human.all.first.ssn)
print(Crypto.encrypt("old"))
"##,
    )?;
    assert_eq!(lines[..2], ["[111, 222] 222 a", "333 c 333"]);
    let old = &lines[2];

    db.execute_batch(&format!(
        "UPDATE admins SET doc = json_set(doc, '$.ssn',
           (SELECT doc ->> '$.ssn' FROM patients WHERE doc ->> '$.bio' IS NOT NULL));
         UPDATE patients SET doc = json_set(doc, '$.bio', doc ->> '$.ssn', '$.tax', doc ->> '$.ssn');
         UPDATE people SET bio = ssn, ssn = '{old}';"
    ))?;
    let lines = on_sqlite(
        dir.path(),
        r##"
class Patient < Model
  encrypts(:ssn, :bio)
  encrypts(:tax, {"bound_as": "patients.ssn"})
end
class Admin < Model
  encrypts(:ssn)
end
class Person < Model
  table "people"
  encrypts(:ssn, :bio)
end
row = Patient.all.first
print(row.ssn, row.bio.starts_with?("soli2:"), row.tax, Admin.all.first.ssn.starts_with?("soli2:"))
print(Person.all.first.ssn, Person.all.first.bio.starts_with?("soli2:"))
person = Person.all.first
person.save({"ssn": person.ssn})
sealed = Crypto.encrypt_field("x", "people.ssn")
print(Crypto.decrypt_field(sealed, "people.ssn"))
try
  Crypto.decrypt_field(sealed, "people.bio")
catch e
  print(e.to_s.includes?("people.bio"))
end
"##,
    )?;
    assert_eq!(lines, ["111 true 111 true", "old true", "x", "true"]);
    let stored: String = db.query_row("SELECT ssn FROM people", [], |row| row.get(0))?;
    assert!(stored.starts_with("soli2:"), "{stored}");
    Ok(())
}

/// The binds of a replaced include met those of the next relation's.
#[test]
fn an_include_after_a_replaced_one_keeps_its_own_filter() -> Outcome {
    let dir = tempfile::tempdir()?;
    let lines = on_sqlite(
        dir.path(),
        r##"
class Author < Model
  has_many("books")
  has_many("notes")
  has_many("talks")
end
class Book < Model
end
class Note < Model
end
class Talk < Model
end
ada = Author.create({"name": "A"})
Book.create({"author_id": ada._key, "n": 3})
Note.create({"author_id": ada._key, "n": 2})
Talk.create({"author_id": ada._key, "n": 4})
row = Author.includes("books", {"n": 1}).includes("notes", {"n": 2}).includes("books", {"n": 3}).includes("talks", {"n": 4}).first
print(row["books"].length, row["notes"].length, row["talks"].length)
print(Author.join("books", {"n": 1}).join("notes", {"n": 2}).join("books", {"n": 3}).join("talks", {"n": 4}).count)
"##,
    )?;
    assert_eq!(lines, ["1 1 1", "1"]);
    Ok(())
}

/// Text in a string filter was read byte by byte, and its `=` and `&&` as
/// operators. `to_query` needs no database.
#[test]
fn a_string_filter_keeps_its_literals() -> Outcome {
    let dir = tempfile::tempdir()?;
    let lines = soli(
        dir.path(),
        &[("SOLI_DB_ADAPTER", "solidb")],
        r##"
class Place < Model
end
print(Place.where("city = 'Genève' && token = 'a=b && c'").to_query)
"##,
    )?;
    assert_eq!(
        lines,
        ["FOR doc IN places FILTER doc.city == 'Genève' AND doc.token == 'a=b && c' RETURN doc"]
    );
    Ok(())
}

/// `get_blob` put the id in the path as it came: `..` led to any document of
/// the database, fetched with the app's credentials.
#[test]
fn a_blob_id_cannot_leave_its_path_segment() -> Outcome {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let host = format!("http://{}", listener.local_addr()?);
    let server = std::thread::spawn(move || -> Result<Vec<String>, Error> {
        let mut asked = Vec::new();
        for _ in 0..2 {
            let (mut socket, _) = listener.accept()?;
            let mut request = Vec::new();
            let mut chunk = [0; 1024];
            while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                match socket.read(&mut chunk)? {
                    0 => break,
                    n => request.extend_from_slice(&chunk[..n]),
                }
            }
            let request = String::from_utf8_lossy(&request).to_string();
            asked.push(request.lines().next().unwrap_or_default().to_string());
            socket.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\nConnection: close\r\n\r\n{\"results\":[]}",
            )?;
        }
        Ok(asked)
    });

    let dir = tempfile::tempdir()?;
    soli(
        dir.path(),
        &[],
        &format!(
            r##"
db = Solidb("{host}", "app")
db.get_blob("files", "../../../database/app/document/users/admin")
"##
        ),
    )?;
    solilang::install_runtime_hooks();
    let mut client = solilang::solidb_http::SoliDBClient::connect(&host)?;
    client.set_database("app");
    client.vector_search("docs", "../../../document/users", &[1.0], 1, None)?;

    let asked = server.join().map_err(|_| "the stub panicked")??;
    assert_eq!(
        asked,
        [
            "GET /_api/blob/app/files/..%2F..%2F..%2Fdatabase%2Fapp%2Fdocument%2Fusers%2Fadmin HTTP/1.1",
            "POST /_api/database/app/vector/docs/..%2F..%2F..%2Fdocument%2Fusers/search HTTP/1.1",
        ]
    );
    Ok(())
}

/// Needs `PG_DATABASE_URL`; skipped without it, failed instead under
/// `SOLI_REQUIRE_DB=1`.
#[cfg(feature = "postgres")]
mod postgres_server {
    use super::{soli, Outcome};

    fn server() -> Option<(String, postgres::Client)> {
        let Ok(url) = std::env::var("PG_DATABASE_URL") else {
            solilang::platform::test_skip::skip("postgres", "PG_DATABASE_URL is not set");
            return None;
        };
        match postgres::Client::connect(&url, postgres::NoTls) {
            Ok(client) => Some((url, client)),
            Err(e) => {
                solilang::platform::test_skip::skip("postgres", &format!("no answer: {e}"));
                None
            }
        }
    }

    /// A refused `create` is `_errors`, not a raise, and Postgres then rolls
    /// the whole transaction back: `COMMIT` answered no error, `after_commit`
    /// ran, and the order had never existed.
    #[test]
    fn a_transaction_postgres_gave_up_on_does_not_commit() -> Outcome {
        let Some((url, mut admin)) = server() else {
            return Ok(());
        };
        let drop = "DROP TABLE IF EXISTS audit_tx_orders; DROP TABLE IF EXISTS audit_tx_coupons;";
        admin.batch_execute(drop)?;
        let dir = tempfile::tempdir()?;
        let lines = soli(
            dir.path(),
            &[("SOLI_DB_ADAPTER", "postgres"), ("DATABASE_URL", &url)],
            r##"
class AuditTxOrder < Model
end
class AuditTxCoupon < Model
end
AuditTxOrder.create({"n": 0})
AuditTxCoupon.create({"code": "a"}, {"key": "k1"})
try
  AuditTxOrder.transaction do
    AuditTxOrder.create({"n": 1})
    after_commit { print("after_commit ran") }
    coupon = AuditTxCoupon.create({"code": "b"}, {"key": "k1"})
    print("refused", coupon._errors.length)
  end
  print("committed")
catch e
  print(str(e).includes?("nothing was stored"))
end
print(AuditTxOrder.count)
AuditTxOrder.transaction do
  AuditTxOrder.create({"n": 2})
  after_commit { print("after_commit ran") }
end
print(AuditTxOrder.count)
"##,
        );
        admin.batch_execute(drop)?;
        assert_eq!(lines?, ["refused 1", "true", "1", "after_commit ran", "2"]);
        Ok(())
    }

    /// One stored text that is no number failed the query for every row, and
    /// an integer above 2^53 was rounded.
    #[test]
    fn a_numeric_range_skips_text_and_keeps_every_digit() -> Outcome {
        let Some((url, mut admin)) = server() else {
            return Ok(());
        };
        let drop = "DROP TABLE IF EXISTS audit_ranges; DROP TABLE IF EXISTS audit_range_owners;";
        admin.batch_execute(drop)?;
        let dir = tempfile::tempdir()?;
        let lines = soli(
            dir.path(),
            &[("SOLI_DB_ADAPTER", "postgres"), ("DATABASE_URL", &url)],
            r##"
class AuditRangeOwner < Model
  has_many("audit_ranges")
end
class AuditRange < Model
end
owner = AuditRangeOwner.create({"name": "o"})
for n in [1, 2.5, "11", "1e1", "unknown", "", true, nil, 9007199254740993]
  AuditRange.create({"n": n, "audit_range_owner_id": owner._key})
end
print(AuditRange.where({"n": {"gte": 1}}).count)
print(AuditRange.where({"n": {"lt": 2.75}}).count)
print(AuditRange.where({"n": {"gt": 9007199254740992}}).count)
print(AuditRangeOwner.join("audit_ranges", {"n": {"gt": 10}}).count)
"##,
        );
        admin.batch_execute(drop)?;
        assert_eq!(lines?, ["5", "2", "1", "1"]);
        Ok(())
    }
}
