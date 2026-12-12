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
      assert_match(body, "<form\\b")
      assert_match(body, "<input[^>]*name=[\"']email[\"']")
      # A field label and unrelated help text are not an email error.
      visible = body.gsub("(?s)<!--.*?-->|<script\\b.*?</script>|<style\\b.*?</style>", " ")
      visible = visible.gsub("</?(label|p|div|li|form|input|br|section|h[1-6])\\b[^>]*>", "|")
      visible = visible.gsub("<[^>]+>", " ").gsub("\\s+", " ")
      problem = "(blank|required|missing|empty|invalid|obligatoire|vide|requis)"
      assert_match(visible, "email[^|]{0,60}" + problem + "|" + problem + "[^|]{0,60}email")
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
