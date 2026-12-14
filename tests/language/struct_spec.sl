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
