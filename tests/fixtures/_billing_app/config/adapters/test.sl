# Specs never reach Stripe.
adapt(Billing::PaymentGateway) do
  Billing::FakeGateway.new
end
