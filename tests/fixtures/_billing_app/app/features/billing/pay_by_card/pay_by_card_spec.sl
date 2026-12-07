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
  end

  test("the test environment binds the fake") do
    assert(adapter(Billing::PaymentGateway).is_a?(Billing::FakeGateway))
  end

  test("the use case asks the port, which a spec can stand in for") do
    invoice = Billing::Invoice.create({
      "number": "F-11",
      "total": Amount.new(500),
      "status": "open"
    })
    with_adapter(Billing::PaymentGateway, Billing::DecliningGateway.new) do
      assert_raises("always declined") do
        Billing::PayByCard.call(invoice._key, "tok_visa")
      end
    end
    paid = Billing::PayByCard.call(invoice._key, "tok_visa")
    assert_eq(paid.payment_id, "pay_fake_500")
  end
end

module Billing

  class DecliningGateway implements PaymentGateway
    def charge(amount: Amount, token: String) -> String
      throw CardRefused.new("always declined")
    end
  end
end
