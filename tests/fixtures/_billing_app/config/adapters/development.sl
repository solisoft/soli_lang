# Development never reaches Stripe either.
adapt(Billing::PaymentGateway) do
  Billing::FakeGateway.new
end
