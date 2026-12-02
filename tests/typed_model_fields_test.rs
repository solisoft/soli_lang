//! Typed model fields on SQLite and on both engines: a field declared
//! `views: Int` holds an Int whatever a form, a query string or a JSON client
//! sent — assigned, stored, queried and read back.

use std::path::Path;

type Outcome = Result<(), Box<dyn std::error::Error>>;

fn run(dir: &Path, engine: &str, script: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    std::fs::write(dir.join("script.sl"), script)?;
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_soli"));
    if engine != "default" {
        command.arg(engine);
    }
    let output = command
        .arg("--no-type-check")
        .arg("script.sl")
        .current_dir(dir)
        .env("SOLI_DB_ADAPTER", "sqlite")
        .env(
            "SOLI_ENCRYPTION_KEY",
            "dHlwZWQtZmllbGRzLXRlc3Qta2V5LTMyLWJ5dGVzISE=",
        )
        .env(
            "DATABASE_URL",
            format!("sqlite://{}/app.sqlite3", dir.display()),
        )
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if !output.status.success() {
        return Err(format!(
            "{engine}: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(stdout.lines().map(str::to_string).collect())
}

fn on_both_engines(script: &str, expected: &[&str]) -> Outcome {
    for engine in ["default", "--tree"] {
        let dir = tempfile::tempdir()?;
        assert_eq!(
            run(dir.path(), engine, script)?,
            expected,
            "engine {engine}"
        );
    }
    Ok(())
}

const ITEM: &str = r#"
class Item < Model
  title: String
  published: Bool = false
  views: Int = 0
  price: Decimal
  at: DateTime
  rate: Float?
  tags: Array
end
"#;

#[test]
fn every_way_to_assign_casts_and_reading_back_keeps_the_type() -> Outcome {
    on_both_engines(
        &format!(
            r#"{ITEM}
sent = {{"title": 5, "published": "true", "views": "12", "price": "19.90", "at": "2026-12-02T10:30", "rate": "1.5", "tags": "x"}}
i = Item.create(sent)
print("create", i.published, i.views + 1, type(i.price), type(i.at), i.rate, i.tags)
r = Item.find(i._key)
print("find", type(r.title), r.published, r.views + 1, r.price, r.price == 19.9D, r.at == i.at, r.changed?)
print("where", Item.where({{"published": true, "views": 12}}).count)
v = {{"a": "40", "b": "41"}}
r.views = v["a"]
print("assign", r.views + 2)
r["views"] = v["b"]
print("index", r.views + 2)
r.update({{"published": "false", "views": ""}})
print("update", r.published, r.views.nil?)
n = Item.new({{"views": "7"}})
print("new", n.views + 1, n.published)
n.save({{"views": "8"}})
print("save", Item.find(n._key).views + 1)
Item.update(n._key, {{"views": "9"}})
print("static update", Item.find(n._key).views + 1)
Item.create_many([{{"views": "10"}}])
print("find_or_create_by", Item.find_or_create_by("views", "10").views, Item.count)
Item.where({{"views": 10}}).update_all({{"published": "1"}})
print("update_all", Item.find_by("views", 10).published)
print("caller's hash", sent["views"])
"#
        ),
        &[
            "create true 13 decimal DateTime 1.5 x",
            "find string true 13 19.90 true true false",
            "where 1",
            "assign 42",
            "index 43",
            "update false true",
            "new 8 false",
            "save 9",
            "static update 10",
            "find_or_create_by 10 3",
            "update_all true",
            "caller's hash 12",
        ],
    )
}

#[test]
fn a_value_that_does_not_cast_is_kept_and_refused() -> Outcome {
    on_both_engines(
        &format!(
            r#"{ITEM}
bad = Item.create({{"views": "1.5", "published": "maybe"}})
print(bad._key.nil?, bad.views, bad._errors.map {{ |e| e["field"] + " " + e["message"] }}.sort.join(", "))
ok = Item.create({{"views": "1"}})
sent = {{"views": "abc"}}
ok.views = sent["views"]
print(ok.save, ok._errors.length, Item.find(ok._key).views)
print(Item.update(ok._key, {{"views": "nope"}}))
"#
        ),
        &[
            "true 1.5 published must be a bool, views must be an int",
            "false 1 1",
            "{_errors => [{field => views, message => must be an int}]}",
        ],
    )
}

/// A row written before its field was typed reads as the type it has now.
#[test]
fn a_row_stored_untyped_reads_typed() -> Outcome {
    for engine in ["default", "--tree"] {
        let dir = tempfile::tempdir()?;
        run(
            dir.path(),
            engine,
            "class Item < Model\nend\nItem.create({\"published\": \"true\", \"views\": \"3\"})\n",
        )?;
        let lines = run(
            dir.path(),
            engine,
            &format!(
                "{ITEM}\ni = Item.all[0]\nprint(i.published == true, i.views + 1, i.changed?)\n"
            ),
        )?;
        assert_eq!(lines, ["true 4 false"], "engine {engine}");
    }
    Ok(())
}

#[test]
fn an_sti_subclass_has_its_parents_types_and_its_own() -> Outcome {
    on_both_engines(
        &format!(
            "{ITEM}\nclass Special < Item\n  rank: Int\nend\n\
             s = Special.create({{\"rank\": \"3\", \"views\": \"4\"}})\n\
             print(s.rank + 1, s.views + 1)\n\
             print(Item.create({{\"rank\": \"3\"}}).rank)\n"
        ),
        &["4 5", "3"],
    )
}

/// Only a string is encrypted: cast to an Int, the value would be written in
/// clear. `reload` reads such a field decrypted, as `find` does.
#[test]
fn an_encrypted_field_stays_an_encrypted_string() -> Outcome {
    for engine in ["default", "--tree"] {
        let dir = tempfile::tempdir()?;
        let lines = run(
            dir.path(),
            engine,
            r#"
class Person < Model
  ssn: Int
  age: Int
  encrypts :ssn
end
p = Person.create({"ssn": "123456789", "age": "30"})
q = Person.find(p._key)
print(q.ssn, type(q.ssn), q.age + 1)
q.ssn = 987654321
q.save
p.reload
print(p.ssn)
"#,
        )?;
        assert_eq!(
            lines,
            ["123456789 string 31", "987654321"],
            "engine {engine}"
        );
        for entry in std::fs::read_dir(dir.path())? {
            let path = entry?.path();
            if !path.to_string_lossy().contains("app.sqlite3") {
                continue;
            }
            let stored = std::fs::read(&path)?;
            for clear in ["123456789", "987654321"] {
                assert!(
                    !stored.windows(clear.len()).any(|w| w == clear.as_bytes()),
                    "{engine}: {clear} in clear in {}",
                    path.display()
                );
            }
        }
    }
    Ok(())
}

/// A class the VM compiles itself declares the same types (`--vm`: no
/// fallback to the interpreter, so no database either).
#[test]
fn a_model_the_vm_declares_casts_too() -> Outcome {
    let dir = tempfile::tempdir()?;
    let lines = run(
        dir.path(),
        "--vm",
        "class Item < Model\n  views: Int = 0\nend\n\
         i = Item.new({\"views\": \"7\"})\nprint(i.views + 1)\n\
         i.views = \"9\"\nprint(i.views + 1)\n",
    )?;
    assert_eq!(lines, ["8", "10"]);
    Ok(())
}

/// What a query string carries: `paginate({"page": params["page"]})`.
#[test]
fn paginate_takes_the_text_of_a_page_number() -> Outcome {
    on_both_engines(
        &format!(
            r#"{ITEM}
Item.create_many([{{"views": 1}}, {{"views": 2}}, {{"views": 3}}])
for page in ["2", 2, "x", nil, "-1", "99"]
  print(Item.paginate({{"page": page, "per": "2"}})["pagination"]["page"], Item.order("views").paginate({{"page": page, "per": "2"}})["records"].length)
end
"#
        ),
        &["2 1", "2 1", "1 2", "1 2", "1 2", "2 1"],
    )
}

/// `post.save!` saved nothing and answered nil, and `post.persisted?` was
/// always false: a name ending in `?` or `!` is a method, so a missing one
/// raises. An attribute the row does not have stays nil.
#[test]
fn an_unknown_predicate_or_bang_method_raises() -> Outcome {
    on_both_engines(
        r#"
class Post < Model
  title: String
  validates("title", {"presence": true})
  def shout?
    "yes"
  end
end
p = Post.new({"title": ""})
print(p.valid?, p.invalid?, p.errors.length, p.save)
p.title = "a"
print(p.valid?, p.invalid?, p.errors.length, p._key.nil?)
print(p.save, p.valid?, p.shout?, p.subtitle.nil?, p.changed?)
for name in ["save!", "update!", "destroy!", "persisted?", "new_record?", "admin?"]
  begin
    p.save! if name == "save!"
    p.update!({"title": "b"}) if name == "update!"
    p.destroy! if name == "destroy!"
    p.persisted? if name == "persisted?"
    p.new_record? if name == "new_record?"
    p.admin? if name == "admin?"
    print(name, "answered")
  rescue e
    print(name, e.to_s.includes?(name))
  end
end
"#,
        &[
            "false true 1 false",
            "true false 0 true",
            "true true yes true false",
            "save! true",
            "update! true",
            "destroy! true",
            "persisted? true",
            "new_record? true",
            "admin? true",
        ],
    )
}
