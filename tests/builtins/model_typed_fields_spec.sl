# Typed model fields on SoliDB: what a form sends is stored, queried and read
# back as the type the model declares. SQLite and both engines:
# tests/typed_model_fields_test.rs.

class TypedFieldsItem < Model
  title: String
  published: Bool = false
  views: Int = 0
  price: Decimal
  starts_at: DateTime
end

describe("typed model fields") do
  before_each() do
    requires_solidb()
    TypedFieldsItem.delete_all
  end

  test("a form's text is stored and queried as the declared types") do
    item = TypedFieldsItem.create({
      "title": "a",
      "published": "true",
      "views": "12",
      "price": "19.90",
      "starts_at": "2026-12-02T10:30"
    })
    assert_null(item._errors)
    assert_eq(TypedFieldsItem.where({
      "published": true,
      "views": 12
    }).count, 1)

    found = TypedFieldsItem.find(item._key)
    assert_eq(found.published, true)
    assert_eq(found.views + 1, 13)
    assert_eq(found.price, 19.9D)
    assert_eq(found.starts_at, DateTime.parse("2026-12-02T10:30:00Z"))
    assert_not(found.changed?)
  end

  test("a value that does not cast is refused") do
    item = TypedFieldsItem.create({"views": "abc"})
    assert_null(item._key)
    assert_eq(item.views, "abc")
    assert_eq(item.errors[0]["field"], "views")
  end

  test("find_or_create_by looks its value up as the field holds it") do
    first = TypedFieldsItem.find_or_create_by("views", "10")
    again = TypedFieldsItem.find_or_create_by("views", 10)
    assert_eq(again._key, first._key)
    assert_eq(TypedFieldsItem.count, 1)
  end

  test("update_all and paginate take text") do
    TypedFieldsItem.create_many([
      {"views": "1"},
      {"views": "2"},
      {"views": "3"}
    ])
    TypedFieldsItem.where({"views": 3}).update_all({"published": "1"})
    assert_eq(TypedFieldsItem.find_by("views", 3).published, true)

    page = TypedFieldsItem.paginate({
      "page": "2",
      "per": "2"
    })
    assert_eq(page["pagination"]["page"], 2)
    assert_eq(page["records"].length, 1)
  end
end
