# Soli 3.2: architecture in the app, one engine underneath

3.2 has two themes. The first is for the people writing the app: an
application that outgrows models, views and controllers gets three tools
that fit together. **Feature slices** group a use case's files in one
folder. **Interfaces in a module** let a bounded context name its own ports.
**Ports and adapters** bind each port to an adapter per environment,
checked at boot. The second is underneath: the tree-walking interpreter is
gone, and everything runs on the bytecode VM.

<figure style="margin:1.5rem auto;max-width:1024px;">
  <img src="/images/blog/soli-3-2.svg" width="1024" height="576" alt="Soli 3.2. On the left, a feature slice: the folder app/features/billing/pay_by_card holding the use case, its controller and its spec, and config/adapters.sl binding Billing::PaymentGateway to a Stripe adapter, with config/adapters/test.sl binding it to a fake. On the right, five cards: feature slices (one folder per use case, loaded by file name); ports in their context (interface PaymentGateway inside module Billing, interfaces are values); adapters per environment (adapt, adapter, with_adapter, the boot refuses an unbound port); one engine (the tree-walker removed, no request re-run, a failing action runs once); lighter (optional builtins loaded on first use, 13 MB less after serving pages, components rendered inside their page)." style="display:block;width:100%;height:auto;border-radius:12px;border:1px solid #30363d;background:#0b0d0f;">
  <figcaption style="text-align:center;color:#8b949e;font-size:0.875rem;margin-top:0.5rem;">What 3.2 adds, by area.</figcaption>
</figure>

The three architecture pieces are walked through on one use case, paying an
invoice by card, in
[Domain-driven, hexagonal or sliced?](/docs/blog/ddd-hexagonal-or-slices). This
post says what each one is, and what changes underneath.

## Feature slices

`app/features/` holds one folder per use case, with every file it needs side
by side:

```
app/features/billing/pay_by_card/
├── pay_by_card.sl                # the use case: loads with the models
├── pay_by_card_controller.sl     # loads with the controllers
└── pay_by_card_spec.sl           # never loaded by the server; run by soli test
```

The server loads each file by its name, as it does elsewhere: a
`*_controller.sl` with the controllers, a `*_job.sl` with the jobs, a file
calling `subscribe(…)` with the subscribers, the rest with the models, value
objects first. That holds at boot, on a `--dev` hot reload, in the job
workers, on the edge and in protected bundles.

A slice's controller is named by its class, not its folder:
`Billing::PayByCardController` is `billing/pay_by_card`, so `config/routes.sl`
routes to it with `post("/invoices/:id/pay_by_card", "billing/pay_by_card#create")`.
A file of a slice ending in `_controller.sl` must declare a class ending in
`Controller`, or the server refuses to boot.

`soli test` with no path runs `tests/` and the slices' specs, and preloads the
slices as the server loads them. `soli check`, `soli lint`, the language server
and the duplicate-global check read `app/features/` too. The classic folders
keep working beside it: a slice may use any model of `app/models/`, and an app
can move one use case at a time. [Feature slices](/docs/getting-started/introduction#feature-slices)

## Ports in their bounded context

A module can now declare its own interfaces:

```soli
# app/services/billing/payment_gateway.sl
module Billing
  interface PaymentGateway
    def charge(amount: Amount, token: String) -> String
  end
end
```

The classes of the module name it bare, in any file of the module
(`class StripeGateway implements PaymentGateway`). The rest of the app names
it in full (`implements Billing::PaymentGateway`), and `extends` reads the
same. Type annotations take qualified names: `-> Billing::Invoice`,
`gateway: Billing::PaymentGateway?`.

An interface is also a value now. It prints as `<interface PaymentGateway>`,
`is_a?` and `implements?` take it as well as its name, and
`Billing::PaymentGateway.new` raises "cannot instantiate interface". The boot
check that refuses a class missing a method of its interface reads module
interfaces, and names the port in full:

```
Error: classes missing a method of an interface or an abstract class:
  - class `Billing::FakeGateway` (app/services/billing/fake_gateway.sl:3) implements `Billing::PaymentGateway`, whose `charge` takes 2 arguments, but its own `charge` takes 1 argument
```

Two fixes came with it. A return type naming an interface now admits its
implementers: `def pick -> Named` returning a `Person implements Named` used
to raise "expected to return Named" at run time. And `soli fmt` no longer
drops an interface declared inside a module when it rewrites the file.
[Interfaces in a module](/docs/language/classes-oop#interface-in-module)

## Adapters, per environment

Which adapter serves a port is configuration. `config/adapters.sl` binds each
port to the block that builds its adapter:

```soli
# config/adapters.sl
adapt(Billing::PaymentGateway) do
  Billing::StripeGateway.new(getenv("STRIPE_SECRET_KEY"))
end
```

`config/adapters/<APP_ENV>.sl` binds a port again for one environment, and
`config/adapters/edge.sl` comes in between on a Cloudflare Worker:

```soli
# config/adapters/test.sl
adapt(Billing::PaymentGateway) do
  Billing::FakeGateway.new
end
```

The code asks for the port, never for a provider:

```soli
module Billing
  class PayByCard
    static def call(invoice_key: String, token: String, gateway: PaymentGateway = adapter(PaymentGateway)) -> Invoice
      # ...
    end
  end
end
```

The block runs the first time a worker asks, and what it returns must
implement the port; the worker keeps it. A spec can stand in for one adapter
for a while, with `with_adapter(Billing::PaymentGateway, DecliningGateway.new) do … end`.
That function exists only under `soli test`: production code cannot swap an
adapter.

`soli serve` refuses to boot when the application calls `adapter(X)` for an
interface that no adapter file of the environment binds:

```
Error: ports with no adapter:
  - adapter(Billing::PaymentGateway) (app/features/billing/pay_by_card/pay_by_card.sl:4) has no adapter: bind one in config/adapters.sl (or config/adapters/development.sl) — adapt(Billing::PaymentGateway) { … }
```

With no `APP_ENV`, only `config/adapters.sl` is read. Bind the real adapter
there and the fakes in `test.sl` and `development.sl`: a production that
forgot `APP_ENV` then gets Stripe, never a fake.

Ports are for what is outside the app: payments, SMS, storage, a provider's
API. There is no port in front of the database, since the ORM's adapters
already are that seam. There is none for the clock either: pass the time in.
[Ports and adapters](/docs/getting-started/introduction#ports-and-adapters)

## One engine

Soli had two engines: a tree-walking interpreter that read the AST, and a
bytecode VM. They had to agree, a CI job compared them, and the VM handed
back to the interpreter whatever it could not run. In 3.2 the interpreter is
gone.

- **App files load on the VM.** `soli serve`, the job pool and the edge
  compile models, controllers, middleware, jobs, mailers, helpers and
  concerns as they load them. Controller hooks, the framework's preludes,
  the REPL, the dev console and debugger evaluations run on the VM too.
- **Nothing is re-run.** An action, a middleware, a hook or a view that fails
  on the VM answers its error: a 500 whose error page and log name the
  handler or the template. Before, it was run again on the interpreter, and
  in some cases kept there for the worker's life. A failing action no longer
  runs twice.
- **`--tree`, `SOLI_ENGINE=tree` and `soli test --engine tree` are still
  accepted.** They print that the interpreter was removed, and run on the VM.
  Code the VM cannot compile stops with the compile error. The only construct
  still refused is a function body of more than 65,533 instructions.

What the VM did not do the way the interpreter did is now ordinary
behaviour:

- `<%= callback %>` calls a lambda and writes its result.
- A view whose data, controller or helpers bind a name that the template
  calls as a bare builtin (`clock`) fails, and says to rename one of them.
- `defined("x")` in a view is answered by the compiled view. A computed name,
  as in `defined("ti" + "tle")`, does not compile.
- Named arguments to a native constructor or a function value arrive as a
  trailing hash.

The interpreter's answers are kept as recorded fixtures, so the engine-parity
checks still compare the VM against what the interpreter used to say.

## Lighter

- **Optional builtins load on first use.** About seventy optional modules
  (PDF, S3, SAML, Markdown, UUID, Imap, …) are no longer registered in every
  interpreter, template scope and worker. The first lookup of one of their
  names registers its module on that thread. Measured on a `soli new` app with
  16 workers: 6.8 MB less memory at boot (−5.7 %) and 13 MB less after serving
  pages (−8.9 %), with throughput unchanged. `SOLI_LAZY_BUILTINS=0` registers
  them all up front, as before.
- **Every view renders on the VM, however small.** A component rendered by a
  compiled view is called inside that render and writes straight into its
  page, without a VM and a page of its own. A page of 50 small components
  serves 12.7 % more requests per second, with identical output.
- **Smaller binaries if you build your own.** The `core` and `web` Cargo
  profiles build Soli without PDF, Office, AI, EUI, the LSP or SSH. A feature
  left out answers with the Cargo flag that brings it back, instead of
  `Undefined variable`.

## In the editor and the dev pages

- **`soli lsp` shows type diagnostics as you type.** It reads the
  `[check] level` of `soli.toml` and the `# soli: <level>` pragmas. It knows
  model schemas (`column`, `enum_field`, `value_field`, the `state_machine`
  events and their predicates), the named route helpers of
  `config/routes.sl`, and follows chained receivers (`post.author.`,
  `Post.published.`) for completion, hover and go-to-definition.
- **The `/__soli/*` pages are one console.** One sidebar groups operations
  (overview, errors, queries, jobs) and workbench pages (catalogs, the mail
  inbox, tests). Each page has a breadcrumb and a Day/Night toggle, and lists
  have a quick filter.
- **`/__soli/tests` scales.** On an application with 488 spec files, the page
  went from 3.6 MB and 4.6 s to 196 KB and 15 ms. Tests are grouped by theme,
  and can be searched by name, step, file or ref.

## Upgrading

Application code needs no change for these, but check three things:

- **A handler that only worked through the fallback** now answers its error.
  Run your specs; `soli test` now runs on the VM in every mode.
- **`SOLI_VM_VIEWS` and `SOLI_VM_VIEWS_CHECK` are gone**, since views always
  render on the VM.
- **Breaking for source builds only:** the `codegraph` Cargo feature and its
  tree-sitter grammars were removed. `cargo install --features …` must no
  longer pass `codegraph`. `soli graph` indexes Soli code as before, and
  other files as text.

The full list is in the
[changelog](/docs/getting-started/changelog#v3-2-0).
