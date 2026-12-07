# Billing: DDD, hexagonal and feature slices in one app

Copied to a temporary folder by `tests/billing_app_test.rs`, which serves it
and runs its specs on both engines. The app of the blog post
`www/docs/blog/ddd-hexagonal-or-slices.md`, with the port declared in its
bounded context (`Billing::PaymentGateway`, #1303):

- `app/models/values/amount.sl`: a value object;
- `app/models/billing/invoice.sl`: the aggregate, a domain error and the
  event it records, in one file (it once loaded before `Amount`);
- `app/services/billing/`: the port and its adapters, one file each;
- `config/adapters.sl`: Stripe for the port; `config/adapters/test.sl` and
  `development.sl`: the fake (#1300);
- `app/features/billing/pay_by_card/`: the use case, its controller, its spec.
