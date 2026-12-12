describe("fixture smoke") do
  test("serves the storefront") do
    response = get("/")
    assert_eq(res_status(response), 200)
    assert_contains(res_body(response), "<h1>Shop</h1>")
    assert_eq(Order.count, 0)
  end
end
