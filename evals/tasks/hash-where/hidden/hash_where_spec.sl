describe("orders#index") do
  test("returns exactly orders above the threshold") do
    [9, 10, 11, 99].each do |price|
      Order.create({"total": price})
    end
    rows = res_json(get("/eval-orders"))["orders"]
    assert_eq(rows.map { |row| row["total"] }.sort, [11, 99])
  end
end
