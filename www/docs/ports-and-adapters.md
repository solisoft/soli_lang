# Ports and Adapters

The domain says what it needs from the outside world in its own words; the
application decides, per environment, who provides it. Stripe in production,
a fake in the specs, a test account on staging: the use case does not change.

## A port

A port is an `interface` declared in a bounded context:

```soli
# app/services/billing/payment_gateway.sl
module Billing
  interface PaymentGateway
    def charge(amount: Amount, token: String) -> String
  end
end
```

## Adapters

An adapter is a class that `implements` the port. It translates its
provider's world into the context's: its errors become the context's own
`DomainError`s, so the domain never sees an HTTP status of Stripe's.

```soli
# app/services/billing/stripe_gateway.sl
module Billing
  class CardRefused < DomainError
  end

  class StripeGateway implements PaymentGateway
    new(client: StripeClient)
      @client = client
    end

    def charge(amount: Amount, token: String) -> String
      charge = @client.create_charge(amount.cents, amount.currency, token)
      throw CardRefused.new(charge["error"]) if charge["status"] == "declined"

      charge["id"]
    end
  end

  class FakeGateway implements PaymentGateway
    def charge(amount: Amount, token: String) -> String
      throw CardRefused.new("declined") if token == "tok_declined"

      "ch_fake_" + token
    end
  end
end
```

## Binding a port

`config/adapters.sl` binds each port to the block that builds its adapter.
`config/adapters/<APP_ENV>.sl` binds a port again for that environment
(`config/adapters/edge.sl` comes in between on a Cloudflare Worker):

```soli
# config/adapters.sl
adapt(Billing::PaymentGateway) do
  Billing::StripeGateway.new(StripeClient.new(getenv("STRIPE_SECRET_KEY")))
end

# config/adapters/test.sl
adapt(Billing::PaymentGateway) do
  Billing::FakeGateway.new
end
```

## Asking for it

The application asks for the port, never for a provider:

```soli
module Billing
  class PayByCard
    static def call(invoice, token)
      charge_id = adapter(PaymentGateway).charge(invoice.amount, token)
      invoice.update({"status": "paid", "charge_id": charge_id})
    end
  end
end
```

`adapter(Billing::PaymentGateway)` (or `adapter(PaymentGateway)` inside
`module Billing`) runs the block the first time a worker asks; what it gives
must implement the port, and the worker keeps it.

`soli serve` refuses to boot when the application calls `adapter(X)` for an
interface that no adapter file of this environment binds.

## In specs

`config/adapters/test.sl` sets the default for `soli test`. A spec stands in
for one adapter for a moment with `with_adapter` (in `soli test` only):

```soli
test("a refused card leaves the invoice open") do
  with_adapter(Billing::PaymentGateway, DecliningGateway.new) do
    assert_raises() do
      Billing::PayByCard.call(invoice, "tok_visa")
    end
  end
  assert_eq(invoice.reload.status, "open")
end
```

## A pure domain

Ports keep I/O at the edge; `soli lint` keeps it out of the domain's own
objects. A `ValueObject`, `DomainEvent` or `DomainError` subclass, or an
`invariant` of any class, that reaches I/O — the database (`db`, `@sdbql`,
`Invoice.find`…), `HTTP`, mail, `getenv`, `File`, the clock
(`DateTime.now`), randomness (`uuid_v4`, `Crypto.random_*`), jobs,
`broadcast`, `adapter` — is reported as `smell/impure-domain`. Pass the value
in (a time, an id), or go through a port.

## See also

- [Vertical Slices](/docs/core-concepts/vertical-slices): one folder per use
  case.
- [Domain events and the context map](/docs/database/domain-events).
