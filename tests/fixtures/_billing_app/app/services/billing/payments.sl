module Billing

  # The one place that picks the adapter.
  class Payments
    static def gateway -> PaymentGateway
      secret = getenv("STRIPE_SECRET_KEY")
      return FakeGateway.new if secret.blank?

      StripeGateway.new(secret)
    end
  end
end
