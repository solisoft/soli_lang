struct CreateOrder
  customer_id: String
  amount: Float
  items: Int
  paid: Bool = false
  currency: String = "EUR"
  notes: String?
end

describe("Service contracts") do
  test("validates a JSON object and fills defaults") do
    order = CreateOrder.from_json('{"customer_id":"C1","amount":3.5,"items":2}')
    assert_eq(order.currency, "EUR")
    assert_eq(order.notes, null)
    assert_eq(order.paid, false)
    assert_eq(CreateOrder.from_json(JSON.stringify(order)), order)
    assert_raises("immutable") do
      order.currency = "USD"
    end
  end

  test("checks missing, mistyped, unknown and null fields") do
    assert_raises("items must be Int") do
      CreateOrder.from_json('{"customer_id":"C1","amount":1}')
    end
    assert_raises("customer_id must be String") do
      CreateOrder.new(1, 2, 3)
    end
    assert_raises("no field") do
      CreateOrder.from_json('{"customer_id":"C1","amount":1,"items":2,"extra":0}')
    end
    assert_raises("paid must be Bool") do
      CreateOrder.from_json('{"customer_id":"C1","amount":1,"items":2,"paid":null}')
    end
    assert_raises("JSON object") do
      CreateOrder.from_json("[]")
    end
  end

  test("publishes an OpenAPI 3.1 compatible object schema") do
    schema = CreateOrder.schema()
    assert_eq(schema["required"], ["customer_id", "amount", "items"])
    assert_eq(schema["properties"]["notes"]["type"], ["string", "null"])
    assert_eq(schema["additionalProperties"], false)
  end
end

struct OrderLine
  quantity: Int
  tags: String[] = []
end

struct Shipment
  primary: OrderLine
  lines: Array<OrderLine>
  extras: Hash<String, OrderLine>?
  backup: OrderLine?
end

struct Metadata
  entries: Array
  labels: Hash
end

struct TreeNode
  label: String
  child: TreeNode?
end

describe("Nested service contracts") do
  test("hydrates nested structs and applies their defaults") do
    shipment = Shipment.from_json('{"primary":{"quantity":2},"lines":[{"quantity":1}],"extras":{"gift":{"quantity":3}}}')
    assert_eq(shipment.primary, OrderLine.new(2))
    assert_eq(shipment.lines[0].tags, [])
    assert_eq(shipment.extras["gift"], OrderLine.new(3))
    assert_eq(shipment.backup, null)
    assert_eq(Shipment.from_json(JSON.stringify(shipment)), shipment)
    assert_raises("immutable") do
      shipment.primary.quantity = 0
    end
  end

  test("accepts typed instances and validates replacements") do
    line = OrderLine.new(1)
    shipment = Shipment.new(line, [line])
    assert_eq(shipment.with(backup: {"quantity": 3}).backup.quantity, 3)
    assert_raises("Shipment.lines[1].quantity must be Int") do
      shipment.with(lines: [line, {"quantity": "two"}])
    end
    assert_raises("Shipment.primary must be OrderLine") do
      Shipment.new(TreeNode.new("wrong"), [])
    end
    assert_raises("Shipment.extras.gift.quantity must be Int") do
      shipment.with(extras: {"gift": {}})
    end
    assert_raises("no field") do
      shipment.with(primary: {"quantity": 1, "extra": true})
    end
    assert_raises("tags[0] must be String") do
      OrderLine.new(1, [null])
    end
  end

  test("isolates mutable collections on input, read and export") do
    labels = {"colors": ["red"]}
    metadata = Metadata.new([labels], labels)
    labels["colors"][0] = "blue"
    entries = metadata.entries
    entries[0]["colors"][0] = "green"
    exported = metadata.to_h()
    exported["labels"]["colors"][0] = "yellow"
    assert_eq(metadata.labels["colors"], ["red"])
    assert_eq(metadata.entries[0]["colors"], ["red"])
    assert_raises("entries must be Array") do
      Metadata.new({}, {})
    end
    assert_raises("labels must be Hash") do
      Metadata.new([], [])
    end
  end

  test("publishes references and supports recursive nullable children") do
    root = TreeNode.from_json('{"label":"root","child":{"label":"leaf"}}')
    assert_eq(root.child.label, "leaf")
    assert_eq(root.child.child, null)
    props = Shipment.schema()["properties"]
    assert_eq(props["lines"]["items"]["$ref"], "#/components/schemas/OrderLine")
    assert_eq(props["extras"]["additionalProperties"], props["primary"])
    assert_eq(props["backup"]["anyOf"][0], props["primary"])
    assert_eq(OrderLine.schema()["properties"]["tags"]["items"]["type"], "string")
  end
end

struct GroupedLines
  groups: Hash<String, Array<OrderLine>>
  codes: Array<String?>
end

describe("Composite collection contracts") do
  test("validates through maps and lists, including nullable items") do
    grouped = GroupedLines.from_json('{"groups":{"sale":[{"quantity":2}]},"codes":[null,"FR"]}')
    assert_eq(grouped.groups["sale"][0], OrderLine.new(2))
    assert_eq(grouped.codes, [null, "FR"])
    assert_raises("GroupedLines.groups.sale[0].quantity must be Int") do
      GroupedLines.from_json('{"groups":{"sale":[{"quantity":false}]},"codes":[]}')
    end
    assert_raises("codes[1] must be String") do
      grouped.with(codes: [null, 1])
    end
  end

  test("stops cyclic input before overflowing the stack") do
    child = {"label": "loop"}
    child["child"] = child
    assert_raises("nesting exceeds") do
      TreeNode.new("parent", child)
    end
    child["child"] = null
  end
end

struct Listing
  month: Int(1..12)
  quantity: Int(min: 1) = 1
  discount: Float(0...1)?
  currency: String(one_of: ["EUR", "USD"]) = "EUR"
  code: String(format: r"^[A-Z]{3}-\d+$")?
  title: String(max_length: 5)?
  tags: Array<String(min_length: 2)>(max_length: 2) = []
end

struct Catalog
  listings: Array<Listing>(min_length: 1)
end

describe("Constrained fields") do
  test("accepts the values at each bound") do
    listing = Listing.new(month: 12, quantity: 1, discount: 0, code: "ABC-1", title: "élève", tags: ["ab", "cd"])
    assert_eq(listing.month, 12)
    assert_eq(listing.currency, "EUR")
    assert_eq(listing.with(discount: 0.99).discount, 0.99)
    assert_eq(Listing.from_json(JSON.stringify(listing)), listing)
    assert_eq(Listing.new(month: 1).discount, nil)
  end

  test("says what a value outside of them should be") do
    refusals = {
      "Listing.month must be between 1 and 12": {"month": 13},
      "Listing.quantity must be at least 1": {"quantity": 0},
      "Listing.discount must be at least 0 and less than 1": {"discount": 1},
      "Listing.currency must be one of \"EUR\", \"USD\"": {"currency": "GBP"},
      "Listing.code must match ^[A-Z]{3}-\\d+$": {"code": "abc-1"},
      "Listing.title must have at most 5 characters": {"title": "élèves"},
      "Listing.tags must have at most 2 items": {"tags": ["ab", "cd", "ef"]},
      "Listing.tags[1] must have at least 2 characters": {"tags": ["ab", "c"]}
    }
    valid = Listing.new(month: 1)
    for message in refusals
      changes = refusals[message]
      assert_raises(message) do
        valid.with(changes)
      end
      assert_raises(message) do
        Listing.from_json(JSON.stringify({"month": 1}.merge(changes)))
      end
    end
  end

  test("still names the type of a value of another one") do
    assert_raises("Listing.month must be Int") do
      Listing.new(month: "12")
    end
    assert_raises("Listing.currency must be String") do
      Listing.new(month: 1, currency: nil)
    end
    assert_raises("Listing.title must be String") do
      Listing.new(month: 1, title: ["a", "b", "c", "d", "e", "f"])
    end
  end

  test("follows the path into a nested struct") do
    assert_raises("Catalog.listings must have at least 1 item") do
      Catalog.new([])
    end
    assert_raises("Catalog.listings[1].month must be between 1 and 12") do
      Catalog.from_json('{"listings":[{"month":1},{"month":0}]}')
    end
  end

  test("publishes the constraints in the schema") do
    props = Listing.schema()["properties"]
    assert_eq(props["month"], {"type": "integer", "minimum": 1, "maximum": 12})
    assert_eq(props["discount"]["exclusiveMaximum"], 1)
    assert_eq(props["currency"]["enum"], ["EUR", "USD"])
    assert_eq(props["code"]["pattern"], r"^[A-Z]{3}-\d+$")
    assert_eq(props["tags"]["maxItems"], 2)
    assert_eq(props["tags"]["items"]["minLength"], 2)
  end
end

def _refusal(action)
  try
    action()
    nil
  catch DomainError e
    [e.class, e.message, e.details["field"]]
  end
end

describe("Refused payloads") do
  test("an unknown key is a domain error that names it") do
    refusal = _refusal(fn() { OrderLine.from_json('{"quantity":1,"zone":2,"color":3}') })
    assert_eq(refusal, ["InvariantViolation", "OrderLine has no field `color` (fields: quantity, tags)", "color"])
    refusal = _refusal(fn() { OrderLine.new({"quantity": 1, "zone": 2}) })
    assert_eq(refusal[2], "zone")
    refusal = _refusal(fn() { Shipment.new({"quantity": 1}, [{"quantity": 1, "zone": 2}]) })
    assert_eq(refusal[1], "Shipment.lines[0]: OrderLine has no field `zone` (fields: quantity, tags)")
  end

  test("a document that is not an object, or does not parse, is a domain error") do
    assert_eq(_refusal(fn() { OrderLine.from_json("[1]") })[1], "OrderLine expects a JSON object")
    refusal = _refusal(fn() { OrderLine.from_json('{"quantity":') })
    assert_eq(refusal[0], "MalformedJson")
    assert_eq(refusal[1], "OrderLine: the payload is not valid JSON")
    assert_eq(MalformedJson.http_status, 400)
  end

  test("a misspelled named argument is an error of the program, not of the data") do
    message = try
      OrderLine.new(quantity: 1, zone: 2)
      "accepted"
    catch DomainError e
      "domain error"
    catch e
      e
    end
    assert_contains(message, "no field `zone`")
  end
end
