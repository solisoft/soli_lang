module Billing

  # The port: what billing needs from a payment provider, in its own words.
  interface PaymentGateway
    def charge(amount: Amount, token: String) -> String
  end
end
