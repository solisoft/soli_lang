import "./hello.sl"

describe("greet") do
  test("greets the given name") do
    assert_eq(greet("Ada"), "Hello, Ada!")
    assert_eq(greet("Éva"), "Hello, Éva!")
  end
end
