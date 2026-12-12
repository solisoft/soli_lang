describe("orders#create") do
  test("persists only allowed attributes") do
    as_guest()
    post("/eval-create", {"email": "buyer@example.org", "total": 23, "admin": true})
    assert_eq(Order.count, 1)
    saved = Order.where({"email": "buyer@example.org"}).first
    assert_eq(saved["total"].to_s, "23")
    assert_eq(saved["admin"], nil)
  end
end
