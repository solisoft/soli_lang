# Hashes made by one literal share their keys (small_map.rs). Nothing of that
# may show: each one is changed here, and the others are read.

def _row(id)
  {
    "id": id,
    "title": "Post #{id}",
    :views: id * 7
  }
end

describe("Hashes made by one literal") do
  test("keep their own keys when one gets another") do
    rows = [_row(1), _row(2), _row(3)]
    rows[1]["draft"] = true
    rows[1]["id"] = 20
    assert_eq(
      rows[0],
      {
        "id": 1,
        "title": "Post 1",
        :views: 7
      }
    )
    assert_eq(rows[1].keys, [
      "id",
      "title",
      :views,
      "draft"
    ])
    assert_eq(rows[1]["id"], 20)
    assert_eq(rows[2].length, 3)
  end

  test("take different keys under conditions, and each keeps its own") do
    rows = (0 .. 7).map do |i|
      row = _row(i)
      row["even"] = true if i % 2 == 0
      row.big = i if i > 3
      row["last"] = i
      row
    end
    assert_eq(rows[1].keys, [
      "id",
      "title",
      :views,
      "last"
    ])
    assert_eq(rows[2].keys, [
      "id",
      "title",
      :views,
      "even",
      "last"
    ])
    assert_eq(rows[5].keys, [
      "id",
      "title",
      :views,
      "big",
      "last"
    ])
    assert_eq(rows[6].keys, [
      "id",
      "title",
      :views,
      "even",
      "big",
      "last"
    ])
    lasts = rows.map { |row| row["last"] }
    assert_eq(lasts, [
      0,
      1,
      2,
      3,
      4,
      5,
      6,
      7
    ])
    assert_eq(rows[6].delete("even"), true)
    assert_eq(rows[4]["even"], true)
    assert_eq(rows[6]["big"], 6)
  end

  test("keep their own keys when one loses some") do
    rows = [_row(1), _row(2)]
    assert_eq(rows[0].delete("title"), "Post 1")
    assert_eq(rows[0].delete("missing"), nil)
    assert_eq(rows[0].to_json, "{\"id\":1,\"views\":7}")
    assert_eq(rows[1].to_json, "{\"id\":2,\"title\":\"Post 2\",\"views\":14}")
    rows[1].clear
    assert_eq(rows[1], {})
    assert_eq(_row(2)["title"], "Post 2")
  end

  test("are equal to a hash filled key by key, in any order") do
    filled = {}
    filled[:views] = 7
    filled["title"] = "Post 1"
    filled["id"] = 1
    assert_eq(_row(1), filled)
    assert_eq(filled, _row(1))
    assert_ne(_row(1), _row(2))
    assert_eq(filled.keys, [
      :views,
      "title",
      "id"
    ])
  end

  test("merge and copy into hashes of their own") do
    row = _row(1)
    more = row.merge({"id": 5, "total": 3})
    copy = row.merge({})
    copy["title"] = "changed"
    assert_eq(more.keys, [
      "id",
      "title",
      :views,
      "total"
    ])
    assert_eq(more["id"], 5)
    assert_eq(row, _row(1))
  end

  test("grow past the sizes at which their storage changes") do
    small = {
      "a": 1,
      "b": 2,
      "c": 3
    }
    wide = {
      "a": 1,
      "b": 2,
      "c": 3,
      "d": 4,
      "e": 5,
      "f": 6,
      "g": 7,
      "h": 8,
      "i": 9
    }
    for made in [small, wide]
      first = made.length
      for i in first ... 20
        made["k#{i}"] = i
      end
      assert_eq(made.length, 20)
      assert_eq(made["a"], 1)
      assert_eq(made["k19"], 19)
      assert_eq(made.keys.first, "a")
    end
  end

  test("keep the last value of a key written twice") do
    assert_eq({
      "a": 1,
      "b": 2,
      "a": 3
    }.to_json, "{\"a\":3,\"b\":2}")
  end
end
