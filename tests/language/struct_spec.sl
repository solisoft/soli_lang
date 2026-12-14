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
