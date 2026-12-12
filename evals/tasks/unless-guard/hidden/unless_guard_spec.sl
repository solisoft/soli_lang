describe("orders#index") do
  test("handles missing q") do
    assert_eq(res_json(get("/eval-orders")), {"orders": []})
  end
end
