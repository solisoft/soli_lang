describe("streaming action") do
  test("orders has an ask action") do
    assert_contains(File.read("app/controllers/orders_controller.sl"), "llm_stream")
  end
end
