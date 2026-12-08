# Domain-driven, hexagonal or sliced?

Three names come up whenever an app outgrows "models, views, controllers":
domain-driven design, hexagonal architecture (ports and adapters) and
vertical slices. They are usually presented as rival schools, and a team
ends up arguing about which one to adopt.

They are not rivals. Each one answers a different question:

| Model | The question it answers |
|---|---|
| Domain-driven design | Where do the business rules live? |
| Hexagonal | What does the core depend on? |
| Feature slices | How are the files grouped? |

An app can answer all three, and the answers do not contradict each other.
This post takes one use case, paying an invoice by card, and shows what
each model brings in Soli, what it costs, and when to skip it. Every
snippet below ran in one app, and the outputs are the ones it gave.

<figure style="margin:1.5rem auto;max-width:1024px;">
  <img src="/images/blog/ddd-hexagonal-or-slices.svg" width="1024" height="576" alt="Three columns. Domain-driven design answers where the rules live: Amount, Invoice.mark_paid, InvoicePaid sent to Shipping. Hexagonal answers what the core depends on: a billing hexagon with a PaymentGateway port and Stripe and Fake adapters. Feature slices answer how files are grouped: app/features/billing/pay_by_card holding the service, the controller and the spec." style="display:block;width:100%;height:auto;border-radius:12px;border:1px solid #30363d;background:#0b0d0f;">
  <figcaption style="text-align:center;color:#8b949e;font-size:0.875rem;margin-top:0.5rem;">Three questions about one billing app, not three rival styles</figcaption>
</figure>

## Domain-driven design: where the rules live

DDD says a rule belongs to the object it is about, not to the controller
that happened to need it first. In Soli the building blocks are part of the
language and the ORM; [Domain-driven design in Soli](/docs/blog/domain-driven-design-in-soli)
covers them one by one. Here we need three of them.

A **value object** that cannot exist in a bad state:

```soli
# app/models/values/amount.sl
class Amount < ValueObject
  cents: Int
  currency: String = "EUR"

  invariant(:cents, "an amount is never negative") do
    @cents >= 0
  end
end
```

An **aggregate** that guards its own rules, a **domain error** that knows
its HTTP status, and a **domain event** for what happened:

```soli
# app/models/billing/invoice.sl
module Billing
  class InvoicePaid < DomainEvent
    number: String
    cents: Int
  end

  class InvoiceAlreadyPaid < DomainError
    static http_status: Int = 409
  end

  class Invoice < Model
    optimistic_lock
    value_field(:total, Amount)

    def ensure_open
      throw InvoiceAlreadyPaid.new("invoice #{@number} is already paid") if @status == "paid"
    end

    def mark_paid(payment_id: String)
      @ensure_open
      @status = "paid"
      @payment_id = payment_id
      @record_event(InvoicePaid.new(@number, @total.cents))
    end
  end
end
```

Nothing outside `Invoice` decides whether an invoice can be paid twice.
The `Billing` module is a **bounded context**: its names do not leak into
the rest of the app, and another context (say, `Shipping`) reacts to
`InvoicePaid` through `subscribe` instead of reaching into billing's tables.

**What it costs**: a few more classes, and the discipline to put a rule on
the aggregate rather than in the first controller that needs it.
**When to skip it**: a CRUD screen with no rule beyond "the title is
required". `validates` on a plain model is enough there.

## Hexagonal: what the core depends on

Hexagonal architecture is about direction. The core (the rules above, and
the use cases that drive them) must not depend on Stripe, on an SMTP server
or on the clock. It states what it needs as a **port**, and the outside
world plugs **adapters** into it.

In Soli a port is an interface, written in billing's own words and
declared inside its bounded context:

```soli
# app/services/billing/payment_gateway.sl
module Billing
  interface PaymentGateway
    def charge(amount: Amount, token: String) -> String
  end
end
```

Inside `module Billing` it is `PaymentGateway`, in any file of the module;
anywhere else it is `Billing::PaymentGateway`. Two adapters implement it.
The real one talks to Stripe, and turns Stripe's error into billing's own
`CardRefused` (a `DomainError` answering 402), so nothing past the adapter
ever sees an HTTP status of Stripe's:

```soli
# app/services/billing/stripe_gateway.sl
module Billing
  class StripeGateway implements PaymentGateway
    def new(secret: String)
      @secret = secret
    end

    def charge(amount: Amount, token: String) -> String
      response = HTTP.post_json("https://api.stripe.com/v1/charges", {
        "amount": amount.cents,
        "currency": amount.currency.downcase,
        "source": token
      }, {"Authorization": "Bearer #{@secret}"})
      throw CardRefused.new(response["error"]["message"]) if response["error"]

      response["id"]
    end
  end
end
```

The other one answers instantly, for development and specs:

```soli
# app/services/billing/fake_gateway.sl
module Billing
  class FakeGateway implements PaymentGateway
    def charge(amount: Amount, token: String) -> String
      throw CardRefused.new("card declined") if token == "tok_declined"

      "pay_fake_#{amount.cents}"
    end
  end
end
```

Which adapter runs is configuration. `config/adapters.sl` binds the port
to the block that builds its adapter, and `config/adapters/<APP_ENV>.sl`
binds it again for one environment:

```soli
# config/adapters.sl
adapt(Billing::PaymentGateway) do
  Billing::StripeGateway.new(getenv("STRIPE_SECRET_KEY"))
end
```

```soli
# config/adapters/test.sl (and development.sl)
adapt(Billing::PaymentGateway) do
  Billing::FakeGateway.new
end
```

The code asks for the port, never for a provider:
`adapter(Billing::PaymentGateway)`. The block runs the first time a worker
asks, and what it returns must implement the port.

Both are checked when the app boots, not when the first payment fails.
Drop the `token` parameter from `FakeGateway.charge` and `soli serve`
refuses to start:

```
Error: classes missing a method of an interface or an abstract class:
  - class `Billing::FakeGateway` (app/services/billing/fake_gateway.sl:3) implements `Billing::PaymentGateway`, whose `charge` takes 2 arguments, but its own `charge` takes 1 argument
```

Forget to bind the port for an environment and it refuses as well, naming
the call:

```
Error: ports with no adapter:
  - adapter(Billing::PaymentGateway) (app/features/billing/pay_by_card/pay_by_card.sl:4) has no adapter: bind one in config/adapters.sl (or config/adapters/development.sl) — adapt(Billing::PaymentGateway) { … }
```

**What it costs**: an interface and a class per external system, plus a
line per environment in `config/adapters/`. **When to skip it**: for anything that is not an
external effect. Soli does **not** put a port in front of the database:
`Invoice.find` and `invoice.save` stay on the model. A repository layer
over an ORM you already trust doubles the code and hides the queries; the
ORM's own adapters (SoliDB, Postgres, MySQL, SQLite, D1) are already the
seam. Ports pay for themselves where the outside world is slow, costly,
flaky or billed per call: payments, mail, SMS, third-party APIs.

## Feature slices: how the files are grouped

The classic layout groups files by kind: every controller in
`app/controllers`, every model in `app/models`. Reading one use case means
opening five folders. Vertical slices group them by what they do instead.

Soli loads `app/features/` as of this release. A slice is a folder, and
each file is loaded according to its name:

```
app/features/billing/pay_by_card/
  pay_by_card.sl              # the use case, loaded with the models
  pay_by_card_controller.sl   # loaded with the controllers
  pay_by_card_spec.sl         # never loaded by the server; run by soli test
```

The use case is the one place that drives the aggregate and the port:

```soli
# app/features/billing/pay_by_card/pay_by_card.sl
module Billing
  class PayByCard
    static def call(invoice_key: String, token: String, gateway: PaymentGateway = adapter(PaymentGateway)) -> Invoice
      invoice = Invoice.find(invoice_key)
      invoice.ensure_open
      payment_id = gateway.charge(invoice.total, token)
      invoice.mark_paid(payment_id)
      throw StaleRecord.new("invoice #{invoice.number} changed while it was being paid") unless invoice.save
      invoice
    end
  end
end
```

The controller only translates HTTP. Its class gives its route key,
`Billing::PayByCardController` → `billing/pay_by_card`:

```soli
# app/features/billing/pay_by_card/pay_by_card_controller.sl
module Billing
  class PayByCardController < Controller
    # POST /invoices/:id/pay_by_card
    def create(req)
      invoice = PayByCard.call(params["id"], params["token"])
      render_json({
        "number": invoice.number,
        "status": invoice.status,
        "payment": invoice.payment_id
      })
    end
  end
end
```

```soli
# config/routes.sl
post("/invoices/:id/pay_by_card", "billing/pay_by_card#create")
```

The spec sits next to the code it tests. The test environment already
binds the fake, and a spec can also hand an adapter in directly:

```soli
# app/features/billing/pay_by_card/pay_by_card_spec.sl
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
```

`soli test` with no path runs `tests/` and every slice's specs:

```
billing/pay_by_card
  billing/pay_by_card/pay_by_card_spec.sl       5ms      3 ✓
  1 file passed, 0 failed (1 total)
  2 tests
```

**What it costs**: almost nothing. A slice is a folder; nothing in it needs
a base class or a registration. **When to skip it**: rarely. A small app
whose use cases are one controller action each loses nothing by staying in
`app/controllers`, and both layouts live in the same app.

## The three together

Put side by side, the three answers nest:

- the **bounded context** (`module Billing`) is the outer boundary;
- inside it, each **use case** is a slice (`pay_by_card/`, `refund/`…);
- the **aggregates and value objects** are shared by the context's slices,
  in `app/models/billing/`;
- the **ports** sit at the edge, where a slice touches the outside world.

On the wire, each layer answers for its own failures. A declined card is
the adapter's `CardRefused` (402); a second payment is the aggregate's
`InvoiceAlreadyPaid` (409), and since the use case calls `ensure_open`
before charging, the card is not charged twice:

```
$ curl -X POST /invoices/$KEY/pay_by_card -d '{"token":"tok_declined"}'
card declined   [402]
$ curl -X POST /invoices/$KEY/pay_by_card -d '{"token":"tok_visa"}'
{"number":"F-001","status":"paid","payment":"pay_fake_3000"}   [200]
$ curl -X POST /invoices/$KEY/pay_by_card -d '{"token":"tok_visa"}'
invoice F-001 is already paid   [409]
```

No line of that controller mentions a status code.

## Where to start

- **A new app**: start classic. When a controller action grows a second
  step (charge, then save, then notify), move it into a slice under
  `app/features/`.
- **A rule found in two places**: move it onto the aggregate, or into a
  value object if it is about a value. That is DDD, one rule at a time.
- **A third-party API in a use case**: put an interface in front of it the
  day you want to test that use case without the network. Not before.

## What comes next

Writing this post changed Soli. A file declaring a domain event beside its
model (`invoice.sl` above) was loaded before the value objects that model
names, and the app stopped at boot with `Undefined variable 'Amount'`;
that is fixed. Interfaces can now be declared inside a `module`, so the
port is `Billing::PaymentGateway` and stays in its context. And ports and
adapters became configuration, `config/adapters.sl` checked at boot,
instead of a hand-written class choosing the adapter. All three ship in
Soli 3.2.

`soli generate feature billing/pay_by_card`, which writes the slice's three
files, shipped in Soli 3.2.1. Since then the slice can also keep its views
beside it, declare its endpoint as an `Action` with its own route, and be
held apart from the other slices and from I/O by `soli lint`: see
[Vertical Slices](/docs/core-concepts/vertical-slices) and
[Ports and Adapters](/docs/core-concepts/ports-and-adapters).
