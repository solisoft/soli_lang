describe("receipt") do
  test("registers one uploader") do
    config = model_uploader_config(Order, "receipt")
    assert_eq(config["name"], "receipt")
    assert_eq(config["multiple"], false)
  end
end
