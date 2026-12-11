# Collections and bound values in raw SDBQL (#1312). SoliDB binds no
# collection, so `@sdbql{}` writes one into the query, checked to be a plain
# name: `IN #{Model}` is a model's collection, `IN @#{name}` one named by a
# string. Values stay bound (`@name`). `db_query_raw` and `Model.transaction`
# take their bound values as a second argument.

class SbNote < Model
end

class SbTask < Model
end

# One query for any model: the collection is a parameter.
def titles_in(model, min)
  @sdbql{ FOR d IN #{model} FILTER d.rank >= #{min} SORT d.rank RETURN d.title }
end

describe("raw SDBQL binds") do
  before_each() do
    requires_solidb()
    SbNote.create({"title": "n1", "rank": 1})
    SbNote.create({"title": "n2", "rank": 2})
    SbTask.create({"title": "t3", "rank": 3})
  end

  after_each() do
    SbNote.delete_all()
    SbTask.delete_all()
  end

  describe("@sdbql") do
    test("a model class is its collection") do
      assert_eq(titles_in(SbNote, 2), ["n2"])
      assert_eq(titles_in(SbTask, 0), ["t3"])
    end

    test("a collection bound by its name") do
      coll = "sb_notes"
      min = 1
      titles = @sdbql{ FOR d IN @#{coll} FILTER d.rank >= #{min} SORT d.rank RETURN d.title }

      assert_eq(titles, ["n1", "n2"])
    end

    test("a value with the shape of a collection stays a value") do
      title = "sb_notes"
      found = @sdbql{ FOR d IN sb_notes FILTER d.title == #{title} RETURN d }

      assert_eq(found, [])
    end

    test("a collection name must be a model class or a plain name") do
      coll = 5
      assert_raises("names a collection: a model class or a name of letters, digits and `_`, got int") do
        @sdbql{ FOR d IN @#{coll} RETURN d }
      end
      coll = "sb_notes RETURN 1"
      assert_raises("got \"sb_notes RETURN 1\"") do
        @sdbql{ FOR d IN @#{coll} RETURN d }
      end
    end
  end

  describe("__sdql_exec") do
    test("binds a value the query names as @name (#1352)") do
      rows = __sdql_exec("FOR d IN sb_notes FILTER d.rank >= @min SORT d.rank RETURN d.title", {"min": 2})

      assert_eq(rows, ["n2"])
    end

    test("binds a placeholder as before") do
      rows = __sdql_exec("FOR d IN sb_notes FILTER d.rank >= #" + "{min} SORT d.rank RETURN d.title", {"min": 1})

      assert_eq(rows, ["n1", "n2"])
    end
  end

  describe("db_query_raw") do
    test("takes bound values") do
      body = db_query_raw("FOR d IN sb_notes FILTER d.rank >= @min SORT d.rank RETURN d.title", {"min": 2})

      assert_eq(JSON.parse(body)["result"], ["n2"])
    end

    test("a model bound as a value is its collection's name") do
      body = db_query_raw("RETURN @c", {"c": SbNote})

      assert_eq(JSON.parse(body)["result"], ["sb_notes"])
    end

    test("without binds, as before") do
      body = db_query_raw("FOR d IN sb_tasks RETURN d.title")

      assert_eq(JSON.parse(body)["result"], ["t3"])
    end

    test("bound values must be a hash") do
      assert_raises("expects its bound values as a hash") do
        db_query_raw("FOR d IN sb_tasks RETURN d", "min")
      end
    end
  end
end
