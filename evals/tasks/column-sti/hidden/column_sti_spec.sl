describe("Payment STI") do
  test("the child inherits Payment") do
    assert(CardPayment.new().is_a?("Payment"))
    card = CardPayment.create({"total": 42})
    assert_eq(card["type"], "CardPayment")
    assert_eq(Payment.count, 1)
    assert_eq(Payment.all[0]["total"], 42)
  end
end
