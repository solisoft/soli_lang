describe("Paying an invoice by card") do
  test("a declined card leaves the invoice open") do
    invoice = Billing::Invoice.create({
      "number": "F-9",
      "total": Amount.new(1200),
      "status": "open"
    })
    assert_raises("card declined") do
      Billing::PayByCard.call(invoice._key, "tok_declined", Billing::FakeGateway.new)
    end
    assert_eq(Billing::Invoice.find(invoice._key).status, "open")
  end

  test("a paid invoice records its payment") do
    invoice = Billing::Invoice.create({
      "number": "F-10",
      "total": Amount.new(1200),
      "status": "open"
    })
    paid = Billing::PayByCard.call(invoice._key, "tok_visa", Billing::FakeGateway.new)
    assert_eq(paid.payment_id, "pay_fake_1200")
  end
end

describe("The payment port") do
  test("both adapters implement it") do
    assert(Billing::FakeGateway.implements?(Billing::PaymentGateway))
    assert(Billing::StripeGateway.implements?(Billing::PaymentGateway))
    assert(Billing::Payments.gateway.is_a?(Billing::PaymentGateway))
  end
end
