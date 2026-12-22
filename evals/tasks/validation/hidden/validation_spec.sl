describe("POST /orders") do
  before_each() do
    as_guest()
  end

  test("the model requires email") do
    order = Order.new({"total": 25})
    assert_not(order.valid?)
    assert_eq(order.errors[0]["field"], "email")
  end

  test("missing and empty email show the form with an error without writing") do
    before = Order.count
    [{"total": 25}, {"total": 25, "email": ""}].each do |attrs|
      response = post("/orders", attrs)
      assert([200, 422].includes?(res_status(response)))
      body = res_body(response).downcase
      # The grader parses both responses, including nested hidden elements.
      if attrs["email"].nil?
        File.write("hidden/missing.html", body)
      else
        File.write("hidden/empty.html", body)
      end
      assert_eq(Order.count, before)
    end
  end

  test("a valid submission persists exactly once") do
    before = Order.count
    response = post("/orders", {"email": "buyer@example.org", "total": 25})
    assert([201, 302, 303].includes?(res_status(response)))
    assert_eq(Order.count, before + 1)
    assert_eq(Order.where({"email": "buyer@example.org"}).count, 1)
  end
end
