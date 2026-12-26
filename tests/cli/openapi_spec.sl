def _order_spec()
  order = {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"], "additionalProperties": false}
  ref = {"$ref": "#/components/schemas/Order"}
  payload = {"content": {"application/json": {"schema": {"type": "array", "items": ref}}}}
  op = {"operationId": "get_orders_index", "responses": {"200": payload}}
  return {"openapi": "3.1.0", "paths": {"/orders": {"get": op}}, "components": {"schemas": {"Order": order}}}
end

describe("OpenAPI contracts") do
  test("checks JSON HTTP responses using the declared operation and status") do
    assert_openapi_response(_order_spec(), "GET", "/orders", {"status": 200, "body": '[{"id":42}]'})
  end

  test("accepts a response that meets the constraints of its fields") do
    spec = _order_spec()
    schemas = spec["components"]["schemas"]
    schemas["Order"]["properties"] = {
      "id": {"type": "integer", "minimum": 1, "maximum": 9},
      "rate": {"type": "number", "exclusiveMaximum": 1},
      "code": {"type": ["string", "null"], "pattern": "^[A-Z]+$", "minLength": 2, "maxLength": 3},
      "state": {"type": ["string", "null"], "enum": ["open", null]},
      "lines": {"type": "array", "minItems": 1, "maxItems": 2}
    }
    accepted = {"id": 9, "rate": 0.5, "code": "ABC", "state": nil, "lines": [1]}
    body = JSON.stringify([accepted])
    assert_openapi_response(spec, "GET", "/orders", {"status": 200, "body": body})
  end

  test("generates a typed client and detects contract changes in CI") do
    folder = System.run_sync(["mktemp", "-d"]).stdout.trim
    assert(folder.present?)
    defer do
      System.run_sync(["rm", "-rf", folder])
    end
    baseline = "#{folder}/before.json"
    current = "#{folder}/current.json"
    spec = _order_spec()
    barf(baseline, JSON.stringify(spec))
    exe = getenv("SOLI_TEST_EXE")
    client = System.run_sync([exe, "openapi", "--typescript", baseline])
    assert_eq(client.exit_code, 0)
    assert_contains(client.stdout, "class SoliClient")
    assert_contains(client.stdout, 'Promise<Array<Schemas["Order"]>>')
    spec["components"]["schemas"]["Order"]["description"] = "New documentation"
    barf(current, JSON.stringify(spec))
    assert_eq(System.run_sync([exe, "openapi", "--check", baseline, current]).exit_code, 0)
    spec["components"]["schemas"]["Order"]["properties"]["id"]["enum"] = [1, 2]
    barf(current, JSON.stringify(spec))
    assert_contains(System.run_sync([exe, "openapi", "--typescript", current]).stdout, '"id": 1 | 2;')
    result = System.run_sync([exe, "openapi", "--check", baseline, current])
    assert_contains(result.stderr, "schema Order changed")
    spec["components"]["schemas"]["Order"]["properties"]["id"]["type"] = "string"
    barf(current, JSON.stringify(spec))
    result = System.run_sync([exe, "openapi", "--check", baseline, current])
    assert_eq(result.exit_code, 1)
    assert_contains(result.stderr, "schema Order changed")
  end
end
