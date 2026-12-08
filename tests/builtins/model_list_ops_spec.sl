# push_to / add_to_set / pull_from (#1311): a list field changed by one
# statement on the database, so two requests holding the same record each
# keep their change. A missing or nil field is an empty list; the record
# holds the stored list afterwards, clean.

class ListDoc < Model
end

class ListLocked < Model
  optimistic_lock
end

class ListSecret < Model
  encrypts(:codes)
end

describe("list operations on a record") do
  before_each() do
    requires_solidb()
  end

  after_each() do
    ListDoc.delete_all()
    ListLocked.delete_all()
  end

  test("push_to appends and answers the stored list") do
    doc = ListDoc.create({"tags": ["a"]})

    assert_eq(doc.push_to("tags", "b"), ["a", "b"])
    assert_eq(doc.tags, ["a", "b"])
    assert_eq(doc.changed?, false)
    assert_eq(ListDoc.find(doc._key).tags, ["a", "b"])
  end

  test("two holders of the record both keep their value") do
    doc = ListDoc.create({"tags": []})
    first = ListDoc.find(doc._key)
    second = ListDoc.find(doc._key)
    first.push_to("tags", "x")
    second.push_to("tags", "y")

    assert_eq(ListDoc.find(doc._key).tags, ["x", "y"])
    assert_eq(second.tags, ["x", "y"])
  end

  test("a missing field starts as an empty list") do
    doc = ListDoc.create({"title": "t"})

    assert_eq(doc.push_to("tags", 1), [1])
  end

  test("add_to_set appends only what is not there") do
    doc = ListDoc.create({"tags": ["a"]})
    doc.add_to_set("tags", "a")

    assert_eq(doc.add_to_set("tags", "b"), ["a", "b"])
  end

  test("pull_from removes every occurrence") do
    doc = ListDoc.create({"tags": [
      "a",
      "b",
      "a"
    ]})

    assert_eq(doc.pull_from("tags", "a"), ["b"])
    assert_eq(ListDoc.find(doc._key).tags, ["b"])
  end

  test("a hash is a value like any other") do
    doc = ListDoc.create({"items": []})
    doc.push_to(
      "items",
      {"sku": "k1", "qty": 2}
    )

    assert_eq(ListDoc.find(doc._key).items, [{
      "sku": "k1",
      "qty": 2
    }])
  end

  test("an optimistic_lock model's version moves") do
    doc = ListLocked.create({"tags": []})
    stale = ListLocked.find(doc._key)
    doc.push_to("tags", "a")
    stale.title = "late"

    assert_eq(stale.save, false)
  end

  test("refuses what it cannot change") do
    doc = ListDoc.create({"tags": []})
    assert_raises("is not a field this can change") do
      doc.push_to("tags]: 1, x: [", "a")
    end
    assert_raises("the record is not saved yet") do
      ListDoc.new({"tags": []}).push_to("tags", "a")
    end
    assert_raises("is encrypted") do
      ListSecret.new({}).push_to("codes", "a")
    end
    assert_raises("takes 2 arguments") do
      doc.push_to("tags")
    end
  end
end
