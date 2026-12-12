describe("stripe webhook") do
  test("accepts a webhook delivery") do
    response = post("/webhooks/stripe", {})
    assert(res_status(response) >= 200 && res_status(response) < 300)
  end
end
