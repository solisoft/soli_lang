# Vertical Slices

A vertical slice holds one use case: its service, its controller or `Action`,
its views, its job and its spec, in one folder under `app/features/`. A change
to "pay an invoice" touches one folder instead of five.

`soli new` writes the classic layout (`app/models`, `app/controllers`,
`app/views`). Slices are opt-in and live beside it: a slice may extend
`ApplicationController`, use any model of `app/models/`, render with
`app/views/layouts/`. Move one use case at a time.

## A slice

```
app/features/billing/pay_invoice/
├── pay_invoice_use_case.sl       # a service: loads with the models
├── pay_invoice.sl                # class PayInvoice < Action: loads with the controllers
├── receipt.html.slv              # its views, beside it
├── _line.html.slv                # its partials
├── receipt_job.sl                # loads with the jobs
├── ledger.sl                     # calls subscribe(…): loads with the subscribers
└── pay_invoice_spec.sl           # never loaded by the server; run by soli test
```

The folder does not say what a file is: its name and contents do, as
elsewhere. `*_controller.sl` and a class `< Action` load with the controllers,
`*_job.sl` with the jobs, a file calling `subscribe(…)` at its top level with
the subscribers, `*_spec.sl` only under `soli test`. Everything else (models,
value objects, services, policies, mailers) loads with the models.

`soli generate feature billing/pay_invoice` writes a slice to start from: the
use case (`Billing::PayInvoice.call`), its controller
(`Billing::PayInvoiceController`, `POST /billing/pay_invoice`) and its spec,
and adds the route to `config/routes.sl`.

## An Action: one endpoint, its own route

```soli
# app/features/billing/pay_invoice/pay_invoice.sl
module Billing
  class PayInvoice < Action
    post "/invoices/:id/pay"

    # POST /invoices/:id/pay
    def call(req)
      @invoice = PayInvoiceUseCase.call(params["id"])
      render("billing/pay_invoice/receipt")
    end
  end
end
```

An `Action` is a `Controller` with one action, `call`. Its body declares its
route (`get`, `post`, `put`, `patch`, `delete`, one line each), so the route
sits beside the code that answers it. It is keyed by its class
(`Billing::PayInvoice` → `billing/pay_invoice#call`), keeps hooks, CSRF and
`render`, and gets a path helper named after its key:
`billing_pay_invoice_path({"id": 7})`. `soli routes` lists it.

A route that `config/routes.sl` or another Action declares too stops the boot,
naming both. A route line in a class that is not `< Action` is an error.

A slice may keep a classic controller instead. It is named by its class, not
its folder: `Billing::PayInvoiceController` is `billing/pay_invoice`, routed
from `config/routes.sl` with `post("/invoices/:id/pay", "billing/pay_invoice#create")`.

## Views beside the code

A view named `billing/pay_invoice/receipt` is first looked up in the folder of
the slice controller keyed `billing/pay_invoice` (or in
`app/features/billing/pay_invoice/`), then in `app/views/billing/pay_invoice/`.
An action's implicit view, `render("billing/pay_invoice/receipt")` and
`partial("billing/pay_invoice/line")` (`_line.html.slv`) all find the slice's
files, under `soli serve`, in jobs and in mailers. Layouts stay in
`app/views/layouts/`.

## Specs

`soli test` with no path runs `tests/` and the `*_spec.sl` of `app/features/`;
`soli test app/features` runs only the slices'. Under `soli serve --dev`,
`/__soli/tests` lists them, and a slice's feature page shows its files and
routes.

## Keeping slices apart

Slices stay independent when nothing of one is named by another. What two
slices need belongs to the context, outside both: `app/features/billing/rules.sl`
(a file right in the context's folder), `app/models`, a value object, or an
event one publishes and the other subscribes to.

With a `[slices]` table in `soli.toml`, `soli lint` holds the code to it:
a slice that names a class another slice declares (its use case, controller,
local service), by name or in a `class_name:` string, is reported as
`smell/slice-coupling`. The table lists the exceptions, slice → the slices it
may use:

```toml
[slices]
"billing/refund" = ["billing/pay_invoice"]
```

Without the table nothing is checked. Contexts have their own rule,
`[contexts]` (`smell/context-boundary`): see the context map in
[Models](/docs/database/domain-events#context-map).

## See also

- [Ports and Adapters](/docs/core-concepts/ports-and-adapters): what a slice
  needs from the outside world, behind an interface.
- [Linting](/docs/development-tools/linting): `smell/slice-coupling`,
  `smell/impure-domain`.
