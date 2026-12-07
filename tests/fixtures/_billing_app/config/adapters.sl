# Each port of the application, bound to the adapter it runs on. A block runs
# the first time a worker asks `adapter(Port)`; config/adapters/<APP_ENV>.sl
# binds a port again for that environment.
adapt(Billing::PaymentGateway) do
  Billing::StripeGateway.new(getenv("STRIPE_SECRET_KEY"))
end
