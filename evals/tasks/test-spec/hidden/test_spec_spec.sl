describe("orders spec") do
  test("the candidate provided the requested file") do
    assert(File.exists("tests/orders_spec.sl"))
  end
end
