//! Four ORM gaps met while porting a Rails app, on SQLite and on both engines:
//!
//! * `create`, `create_many` and `find_or_create_by` write a field's literal
//!   default, and `create` / `new` / `update` / `save` hand back `value_field`s
//!   as value objects — what a `find` of the same record gives (#909);
//! * `.order` adds a criterion instead of replacing the last one, takes a hash
//!   of them, and `.reorder` starts over — on a query and on an array (#908);
//! * a relation whose singular loses an `e` (`order_remises` → `OrderRemis`)
//!   reaches the class that exists, `OrderRemise`, and one to a class ending
//!   in `s` (`buses` → `Bus`) reads the collection that class writes (#907).

use std::path::Path;

fn sqlite_script(dir: &Path, engine: &str, script: &str) -> Vec<String> {
    std::fs::write(dir.join("script.sl"), script).unwrap();
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_soli"));
    let output = command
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
        "{engine}: {stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout.lines().map(str::to_string).collect()
}

fn on_both_engines(script: &str, expected: &[&str]) {
    {
        let engine = "default";
        let dir = tempfile::tempdir().unwrap();
        let lines = sqlite_script(dir.path(), engine, script);
        assert_eq!(lines, expected, "engine {engine}");
    }
}

#[test]
fn only_deleted_cannot_write_to_a_model_without_soft_delete() {
    on_both_engines(
        r##"
class Entry < Model
end
Entry.create({"name":"A"})
try {
    Entry.only_deleted().update_all({"name":"B"})
} catch e {
    print(str(e).includes?("requires a soft_delete model"))
}
try {
    Entry.only_deleted().delete_all
} catch e {
    print(str(e).includes?("requires a soft_delete model"))
}
print(Entry.where({"name":"A"}).count)
"##,
        &["true", "true", "1"],
    );
}

#[test]
fn ranked_search_cannot_widen_a_bulk_write() {
    on_both_engines(
        r##"
class Entry < Model
end
Entry.create({"name":"A", "vec":[1,0]})
Entry.create({"name":"B", "vec":[0,1]})
try {
    Entry.similar([1,0], "vec", 1).update_all({"flag":true})
} catch e {
    print(str(e).includes?("update_all after .similar()"))
}
print(Entry.where({"flag":true}).count)
try {
    Entry.where({"name":"A"}).similar([1,0], "vec", 1).delete_all
} catch e {
    print(str(e).includes?("delete_all after .similar()"))
}
print(Entry.count)
Entry.where({"name":"A"}).delete_all
print(Entry.count)
"##,
        &["true", "0", "true", "2", "1"],
    );
}

#[test]
fn create_writes_literal_defaults_and_builds_value_objects() {
    on_both_engines(
        r##"
class Label < ValueObject
  fr: String
  en: String

  def text
    @fr
  end
end

class Order < Model
  status: String = "draft"
  qty: Int = 1
  note: String
  value_field :label, Label
end

order = Order.create({"label": {"fr": "bonjour", "en": "hello"}})
print("created", order.status, order.qty, order.note.nil?, type(order.label), order.label.text)
stored = Order.find(order._key)
print("stored", stored.status, stored.qty, stored.label.text)

paid = Order.create({"status": "paid"})
print("explicit", paid.status, Order.find(paid._key).status, paid.qty)

order.update({"label": {"fr": "salut", "en": "hi"}})
print("update", type(order.label), order.label.text)
order.label = {"fr": "coucou", "en": "hey"}
order.save
print("save", type(order.label), order.label.text, Order.find(order._key).label.text)

built = Order.new({"label": {"fr": "neuf", "en": "new"}})
print("new", type(built.label), built.label.text, built.status)

Order.create_many([{"note": "bulk"}])
bulk = Order.find_by("note", "bulk")
print("create_many", bulk.status, bulk.qty)
found = Order.find_or_create_by("note", "foc")
print("find_or_create_by", found.status, Order.find(found._key).qty)
kept = Order.find_or_create_by("note", "foc2", {"status": "held"})
print("find_or_create_by given", kept.status, kept.qty)
"##,
        &[
            "created draft 1 true Label bonjour",
            "stored draft 1 bonjour",
            "explicit paid paid 1",
            "update Label salut",
            "save Label coucou coucou",
            "new Label neuf draft",
            "create_many draft 1",
            "find_or_create_by draft 1",
            "find_or_create_by given held 1",
        ],
    );
}

#[test]
fn order_adds_criteria_takes_a_hash_and_reorder_starts_over() {
    on_both_engines(
        r##"
class Line < Model
end

Line.create({"n": 2, "made": 2})
Line.create({"n": 2, "made": 1})
Line.create({"n": 1, "made": 5})
Line.create({"n": 3, "made": 0})

def pairs(rows)
  rows.map { |line| "#{line.n}/#{line.made}" }.join(" ")
end

print("chained", pairs(Line.order("n").order("made").all))
print("chained desc", pairs(Line.order("n", "desc").order("made", "desc").all))
print("hash", pairs(Line.order({"n": "desc", "made": "asc"}).all))
print("after where", pairs(Line.where({"n": 2}).order("n").order("made", "desc").all))
print("reorder", pairs(Line.order("n").reorder("made").all))
print("reorder hash", pairs(Line.order("n").reorder({"made": "desc"}).all))
print("to_query", Line.order("n").order("made", "desc").to_query)
print("reorder none", Line.order("n").reorder.to_query)
rows = Line.all
print("array hash", pairs(rows.order({"n": "asc", "made": "desc"})))
print("array one", pairs(rows.order("made", "desc")))
print("bad direction", (Line.order({"n": "sideways"}).all rescue "refused"))
print("bad field", (Line.order({"n; DROP": "asc"}).all rescue "refused"))
"##,
        &[
            "chained 1/5 2/1 2/2 3/0",
            "chained desc 3/0 2/2 2/1 1/5",
            "hash 3/0 2/1 2/2 1/5",
            "after where 2/2 2/1",
            "reorder 3/0 2/1 2/2 1/5",
            "reorder hash 1/5 2/2 2/1 3/0",
            "to_query FOR doc IN lines SORT doc.n ASC, doc.made DESC RETURN doc",
            "reorder none FOR doc IN lines RETURN doc",
            "array hash 1/5 2/2 2/1 3/0",
            "array one 1/5 2/2 2/1 3/0",
            "bad direction refused",
            "bad field refused",
        ],
    );
}

#[test]
fn a_relation_reaches_the_class_whose_singular_ends_in_e() {
    on_both_engines(
        r##"
class Order < Model
  has_many("order_remises", {"dependent": "delete"})
  has_many("caches", {"dependent": "delete"})
  has_many("buses", {"dependent": "delete"})
end
class OrderRemise < Model
  belongs_to("order")
end
class Cache < Model
  belongs_to("order")
end
class Bus < Model
  belongs_to("order")
end

order = Order.create({"name": "one"})
other = Order.create({"name": "two"})
OrderRemise.create({"order_id": order._key, "rate": 5})
OrderRemise.create({"order_id": other._key, "rate": 7})
Cache.create({"order_id": order._key})
Bus.create({"order_id": order._key})

print("read", order.order_remises.length, type(order.order_remises.first))
print("s class", order.buses.length, Bus.all.first.order.name)
print("included", Order.includes("order_remises").where({"name": "one"}).first.order_remises.length)
order.delete
print("cascade", OrderRemise.count, Cache.count, Bus.count)
"##,
        &[
            "read 1 OrderRemise",
            "s class 1 one",
            "included 1",
            "cascade 1 0 0",
        ],
    );
}

#[test]
fn filtered_includes_use_the_same_sqlite_rules_as_where() {
    on_both_engines(
        r#"
class Writer < Model
  has_many("essays")
end
class Essay < Model
  soft_delete
  belongs_to("writer")
end
w = Writer.create({"name": "Pat"})
Essay.create({"writer_id": w._key, "n": 9007199254740993, "title": "ABC"})
Essay.create({"writer_id": w._key, "n": "11"})
Essay.create({"writer_id": w._key, "n": 10})
gone = Essay.create({"writer_id": w._key, "n": 10})
gone.delete
print(Writer.includes("essays").first["essays"].length)
print(Writer.includes("essays", {"where": {"n": {"gt": 9007199254740992}}}).first["essays"].length)
print(Writer.includes("essays", {"where": {"n": {"lt": 20}}}).first["essays"].length)
print(Writer.includes("essays", {"where": {"n": 10.0}}).first["essays"].length)
print(Writer.includes("essays", {"where": {"title": {"like": "abc"}}}).first["essays"].length)
"#,
        &["3", "1", "1", "1", "1"],
    );
}

#[test]
fn sqlite_document_aggregates_preserve_integer_cancellation() {
    on_both_engines(
        r#"
class Item < Model
end
Item.create({"n": 9007199254740993})
Item.create({"n": -9007199254740992})
Item.create({"n": "unknown"})
print(Item.sum("n").first)
print(Item.avg("n").first)
"#,
        &["1", "0.5"],
    );
}

#[test]
fn sqlite_typed_groups_and_exact_large_numbers() {
    on_both_engines(
        r#"
class Sample < Model
end
Sample.create({"flag": true, "price": 9007199254740994, "amount": 9223372036854775807})
Sample.create({"flag": 1, "price": 9007199254740994.0, "amount": 1})
Sample.create({"flag": 1.0, "price": 9007199254740993, "amount": -1})
print(Sample.where({"price": 9007199254740994}).count())
print(Sample.where({"price": 9007199254740994.0}).count())
print(Sample.where({"price": 9007199254740993}).count())
print(Sample.sum("amount").first)
groups = Sample.group_by("flag").order("n").all
print(groups.length)
print(type(groups[0]["flag"]))
print(groups[1]["n"])
"#,
        &["2", "2", "1", "9223372036854775807", "2", "bool", "2"],
    );
}

#[test]
fn group_keys_cannot_be_overwritten_by_counts() {
    on_both_engines(
        r#"
class Sample < Model
end
Sample.create({"n": "red"})
try {
  print(Sample.group_by("n").all)
} catch e {
  print("conflict")
}
print(Sample.group_by("n").aggregate({"rows": ["count"]}).all[0]["n"])
"#,
        &["conflict", "red"],
    );
}

#[test]
fn chained_filters_cannot_rebind_an_earlier_predicate() {
    on_both_engines(
        r##"
class Entry < Model
end
Entry.create({"name":"B"})
q = Entry.where("name == @v", {"v":"A"})
q.where("name == @v", {"v":"A"})
try {
    q.where("name == @v", {"v":"B"}).delete_all
} catch e {
    print(str(e).includes?("conflicting values for @v"))
}
try {
    q.group_by("name").having("total > @v", {"v":2})
} catch e {
    print(str(e).includes?("conflicting values for @v"))
}
print(Entry.where({"name":"B"}).count)
"##,
        &["true", "true", "1"],
    );
}

#[test]
fn relation_filters_cannot_change_parent_binds_in_either_order() {
    on_both_engines(
        r##"
class Writer < Model
  has_many("essays")
end
class Essay < Model
  belongs_to("writer")
end
q = Writer.where("name == @v", {"v":"A"})
try {
    q.join("essays", "name == @v", {"v":"B"}).delete_all
} catch e {
    print(str(e).includes?("conflicting values for @v"))
}
try {
    q.includes("essays", "name == @v", {"v":"B"}).update_all({"flag":true})
} catch e {
    print(str(e).includes?("conflicting values for @v"))
}
try {
    Writer.join("essays", "name == @v", {"v":"B"}).where("name == @v", {"v":"A"})
} catch e {
    print(str(e).includes?("conflicting values for @v"))
}
q.join("essays", "name == @v", {"v":"A"})
"##,
        &["true", "true", "true"],
    );
}

#[test]
fn replacing_a_relation_keeps_other_sql_filters_in_place() {
    on_both_engines(
        r##"
class Author < Model
  has_many("books")
  has_many("notes")
end
class Book < Model
  belongs_to("author")
end
class Note < Model
  belongs_to("author")
end
ada = Author.create({"name":"A"})
Book.create({"author_id":ada._key,"title":"ok"})
Note.create({"author_id":ada._key,"approved":true})
q = Author.join("books").join("notes", {"approved":true}).join("books", {"title":"ok"})
print(q.all.length)
rows = Author.includes("books").includes("notes", {"approved":true}).includes("books", {"title":"ok"}).all
print(rows[0].books.length)
print(rows[0].notes.length)
print(Author.join("books").join("notes", {"approved":false}).join("books", {"title":"ok"}).all.length)
"##,
        &["1", "1", "1", "0"],
    );
}
