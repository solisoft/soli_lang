module Billing

  class FakeGateway implements PaymentGateway
    def charge(amount: Amount, token: String) -> String
      throw CardRefused.new("card declined") if token == "tok_declined"

      "pay_fake_#{amount.cents}"
    end
  end
end
