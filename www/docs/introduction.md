# Introduction to Soli

Soli is a dynamically-typed, high-performance web framework and programming language written in Rust. It combines Ruby-like expressiveness with production-grade performance — 170,000+ requests/second and sub-millisecond response times on a single server, backed by a bytecode VM.

This guide gives you a full tour of what Soli can do, then gets you from zero to a running app in three commands.

## What is Soli?

Soli is two things in one:

- **A language** — dynamically typed, with *optional* type annotations you can add where they help (documentation, IDE support, runtime validation). No compile step gates execution, but `soli check` will static type-check the parts you've annotated.
- **A web framework** — a batteries-included MVC stack (routing, ORM, views, jobs, mailer, WebSockets, auth) built on top of it, following convention over configuration.

Changing the Rust implementation? See [Internals](/docs/internals) (crate map, dual engines, type/method catalog). These pages are Markdown views — edit `www/docs/internals/*.md` only.

| | |
|---|---|
| **170,000+ req/s** | Single-server throughput on the built-in HTTP server |
| **Sub-millisecond** | Typical response times, thanks to the bytecode VM |
| **3 commands** | From install to a running app — no `npm install` required |

## Feature Tour

### Language

- **Dynamic typing, optional annotations** — write fast, annotate where it pays off.
- **Classes, inheritance & interfaces** — familiar OOP with `class Foo < Bar`.
- **Pattern matching** — `match` with guards and destructuring on arrays/hashes.
- **Enums** — first-class enumerated types.
- **Closures & lambdas** — `fn(x) { ... }` and `|x| { ... }` pipe syntax.
- **Pipeline operator (`|>`)** — chain data transformations left to right.
- **Error handling** — `try/catch/finally` plus postfix `rescue` for one-line fallbacks.
- **Modern conveniences** — string interpolation (`#{}`), nullish coalescing (`??`), safe navigation (`&.`), spread/rest operators, default & named parameters, comprehensions, raw/multiline strings, symbols, percent literals (`%w`, `%i`, `%n`).
- **Metaprogramming** — `define_method`, `method_missing`, and friends.

→ [Full language reference](/docs/language)

### Web Framework

- **Convention-over-configuration autoloading** — drop files in `app/controllers`, `app/models`, `app/services`, `app/policies`, `app/jobs`, `app/mailers` and Soli finds them.
- **Declarative routing** — RESTful `resources()`, nested resources, namespaces, and named route helpers (`posts_path`, `edit_post_path(post)`).
- **ERB-style views** (`.html.slv`) — layouts, partials, and helpers.
- **Middleware pipeline** — request/response interceptors for auth, CORS, logging, and more.

→ [Routing](/docs/core-concepts/routing) · [Controllers](/docs/core-concepts/controllers) · [Views](/docs/core-concepts/views) · [Middleware](/docs/core-concepts/middleware)

### Data & Persistence

- **SoliDB** — a built-in document database queried with AQL.
- **Active-Record-style Model API** — `find`, `where`, `order`, `limit`, `create`, `update`, `delete`.
- **Relationships** — `belongs_to`, `has_many`, and has-and-belongs-to-many.
- **Validations & callbacks**, **migrations**, **state machines**, and query scopes.

→ [Models](/docs/database/models) · [Query Builder](/docs/database/query-builder) · [Relationships](/docs/database/relationships) · [Migrations](/docs/database/migrations)

### Realtime

- **WebSockets** — first-class support for bidirectional connections.
- **Live View** — server-rendered reactive components (`soli-click`, `soli-submit`, and friends), no client-side JavaScript required.
- **Streaming / SSE** — push updates to the browser as they happen.

→ [WebSockets](/docs/core-concepts/websockets) · [Live View](/docs/core-concepts/liveview) · [Streaming](/docs/core-concepts/streaming)

### Batteries Included

- **Auth & security** — JWT stateless auth, Pundit-style policy-based authorization, CSRF protection, XSS sanitization, Argon2 password hashing, secure cookies.
- **Sessions** — four pluggable backends: in-memory, disk, SoliDB, or SoliKV.
- **Background jobs & cron** — `perform_later`, `perform_in`, `perform_at`, and scheduled jobs.
- **Mailer** — HTML and text emails, attachments, SMTP delivery.
- **Document generation** — PDF rendering, including Factur-X/EN16931 e-invoicing.
- **i18n** — multi-locale support out of the box.

→ [Authentication](/docs/security/authentication) · [Authorization](/docs/security/authorization) · [Sessions](/docs/security/sessions) · [Jobs](/docs/builtins/jobs) · [Mailer](/docs/builtins/mailer) · [PDF](/docs/builtins/pdf) · [i18n](/docs/core-concepts/i18n)

### Developer Tools

- **Hot reload** — edit and refresh, no restart.
- **Beautiful dev error pages** — with variable inspection.
- **Scaffold generator** — `soli generate scaffold` produces a complete resource in seconds.
- **Built-in package manager** — `soli add`, `soli install`, `soli publish` against a registry, configured via `soli.toml`.
- **Lint, format, type-check** — `soli lint`, `soli fmt`, `soli check`.
- **LSP + editor integration** — a language server and VS Code extension for autocomplete, diagnostics, and go-to-definition.
- **BDD testing framework** — `describe`/`test`/`before_each`, HTTP integration testing, and coverage reporting.

→ [Live Reload](/docs/development-tools/live-reload) · [Scaffold](/docs/development-tools/scaffold) · [Linting](/docs/development-tools/linting) · [Formatting](/docs/development-tools/formatting) · [Editor Integration](/docs/development-tools/editor-integration) · [Testing](/docs/testing)

## The MVC Pattern

Soli follows the **Model-View-Controller (MVC)** architectural pattern:

- **Model** (`app/models/`) — manages data, business logic, and database interactions.
- **View** (`app/views/`) — handles presentation and HTML rendering.
- **Controller** (`app/controllers/`) — orchestrates the flow between models and views.

## Quick Start

```bash
# Install the Soli CLI
curl -sSL https://raw.githubusercontent.com/solisoft/soli_lang/main/install.sh | sh

# Scaffold a new app
soli new my_app
cd my_app

# Start the dev server (auto-compiles Tailwind CSS, hot reload enabled)
soli serve . --dev
```

Your app is now running at `http://localhost:5011`. No `npm install` needed to get started — `--dev` mode compiles your Tailwind CSS for you.

## Project Structure

```
my_app/
├── app/
│   ├── controllers/       # Request handlers
│   ├── features/           # One folder per use case (optional)
│   ├── jobs/               # Background jobs
│   ├── middleware/         # Request interceptors
│   ├── views/              # HTML templates (.html.slv)
│   └── assets/
│       └── css/            # Tailwind source
├── config/
│   ├── routes.sl          # Route definitions
│   ├── application.sl     # App configuration
│   └── locales/            # i18n translation files
├── public/
│   └── css/                # Compiled CSS output (committed; no npm needed)
└── soli.toml               # Project manifest
```

### Feature slices

The full guide: [Vertical Slices](/docs/core-concepts/vertical-slices).

`app/features/` holds one folder per use case, with every file it needs side
by side: its models and value objects, the service that carries it out, its
controller, its job, its subscribers and its spec. The server loads each file
by its name, as it does elsewhere:

```
app/features/billing/pay_invoice/
├── invoice.sl                    # loads with the models
├── pay_invoice.sl                # a service: loads with the models
├── pay_invoice_controller.sl     # loads with the controllers
├── receipt_job.sl                # loads with the jobs
├── ledger.sl                     # calls subscribe(…): loads with the subscribers
└── pay_invoice_spec.sl           # never loaded by the server; run by soli test
```

`soli generate feature billing/pay_invoice` writes a slice to start from:
the use case (`Billing::PayInvoice.call`), its controller
(`Billing::PayInvoiceController`, `POST /billing/pay_invoice`) and its spec,
and adds the route to `config/routes.sl`. Under `soli serve --dev`,
`/__soli/tests` lists the slices' specs, and a slice's feature page shows its
files and its routes.

A slice's controller is named by its class, not its folder:
`Billing::PayInvoiceController` is `billing/pay_invoice`, so
`config/routes.sl` routes to it with
`post("/invoices/:id/pay", "billing/pay_invoice#create")`. Its file must
declare a class ending in `Controller`, or the server refuses to boot.

Its views sit beside it. A view named `billing/pay_invoice/show` is
`show.html.slv` in the folder of the controller keyed `billing/pay_invoice`
(or `app/features/billing/pay_invoice/`) before `app/views/billing/pay_invoice/`:
an action's implicit view, a bare `render("receipt")` and
`partial("billing/pay_invoice/line")` (`_line.html.slv`) all find the slice's
files. Layouts stay in `app/views/layouts/`.

A use case with one endpoint can be an `Action`, a controller that declares
its own route and answers it with `call`:

```soli
# app/features/billing/pay_invoice/pay_invoice.sl
module Billing
  class PayInvoice < Action
    post "/invoices/:id/pay"

    # POST /invoices/:id/pay
    def call(req)
      render_json(PayInvoiceUseCase.call(params["id"]), 201)
    end
  end
end
```

It is keyed by its class (`billing/pay_invoice#call`), keeps every controller
feature (hooks, CSRF, `render`), and gets a path helper named after its key
(`billing_pay_invoice_path({"id": 7})`). `get`, `put`, `patch` and `delete`
declare the other verbs, one line each. A route that `config/routes.sl` or
another Action declares too stops the boot, naming both.

Slices stay independent when nothing of one is named by another: what two
slices need belongs to the context (`app/features/billing/rules.sl`,
`app/models`) or travels as an event. With a `[slices]` table in `soli.toml`,
`soli lint` holds the code to it (`smell/slice-coupling`); the table lists the
exceptions:

```toml
[slices]
"billing/refund" = ["billing/pay_invoice"]
```

`soli test` with no path runs `tests/` and the `*_spec.sl` of `app/features/`;
`soli test app/features` runs only the slices' specs. The classic folders keep
working beside it: a slice may extend `ApplicationController` or use any model
of `app/models/`.

### Ports and adapters

The full guide: [Ports and Adapters](/docs/core-concepts/ports-and-adapters).

A port is an `interface` declared in a bounded context: what the domain needs
from the outside world, in its own words. An adapter is a class that
`implements` it.

```soli
# app/services/billing/payment_gateway.sl
module Billing
  interface PaymentGateway
    def charge(amount: Amount, token: String) -> String
  end
end
```

`config/adapters.sl` binds each port to the block that builds its adapter, and
`config/adapters/<APP_ENV>.sl` binds a port again for that environment
(`config/adapters/edge.sl` comes in between on a Cloudflare Worker):

```soli
# config/adapters.sl
adapt(Billing::PaymentGateway) do
  Billing::StripeGateway.new(getenv("STRIPE_SECRET_KEY"))
end

# config/adapters/test.sl
adapt(Billing::PaymentGateway) do
  Billing::FakeGateway.new
end
```

The application asks for the port, never for a provider:
`adapter(Billing::PaymentGateway)` (or `adapter(PaymentGateway)` inside
`module Billing`). The block runs the first time a worker asks, and what it
gives must implement the port; the worker keeps it. A spec stands in for one
adapter for a moment with `with_adapter(Billing::PaymentGateway,
DecliningGateway.new) do … end` (in `soli test` only).

`soli serve` refuses to boot when the application calls `adapter(X)` for an
interface that no adapter file of this environment binds. Let an adapter
translate its provider's errors into the context's own `DomainError`s
(`CardRefused`), so the domain never sees an HTTP status of Stripe's.

## Quick Example

**1. Define a route** (`config/routes.sl`):

```soli
get("/", "home#index")
get("/users/:id", "users#show")
```

**2. Create a controller** (`app/controllers/home_controller.sl`):

```soli
class HomeController < Controller
  def index
    message = "Welcome to Soli!"

    render("home/index", {
      "title": "Home",
      "message": message
    })
  end
end
```

**3. Build a view** (`app/views/home/index.html.slv`):

```erb
<h1><%= message %></h1>
<p>Start building something amazing.</p>
```

## The Package Manager

Pass the path as one shell argument. `soli add` handles TOML escaping for you, including quotes and Windows backslashes.

Use double quotes for TOML escapes and single quotes for literal backslashes in package metadata and dependency paths.

A generated `soli.toml` stores each package field on one line. Embedded line breaks are encoded as TOML escapes.

Soli ships with a built-in package manager, no separate tool needed:

```bash
soli init                       # create soli.toml in the current directory
soli init --ci                  # add a GitHub Actions workflow and keep an existing manifest
soli init --ci gitlab           # generate .gitlab-ci.yml for GitLab CI/CD
soli add utils --path ../shared/utils
soli add soli-math --version 1.0.0
soli install                    # install everything from soli.toml
soli publish                    # publish your package to a registry
```

`soli publish` sends the files git tracks or would track (`.gitignore` is followed; without a
repository, every file), and prints the list. Hidden files (`.env`), keys, credential files,
`deploy.toml`, SQLite databases, symbolic links and what a running application writes (`storage/`,
`uploads/`, `log/`…) are left out even when they are committed. The token saved by `soli login` goes
only to the registry it was issued for, over `https` (or on the loopback): to publish somewhere else,
run `soli login --registry URL` first.

The manifest also declares which interpreter the project runs on, in `[package]`.
`soli_version = "1.16.0"` is a **minimum** — `soli serve`/`test`/`run` refuse to
start on an older `soli`, and on another major version from 3.0 on. `soli_version = "=1.16.0"` is an **exact pin**: `soli`
run inside the project switches to that version, fetching and verifying it the
first time. `soli which` shows what will run and why.

See [Modules & Packages](/docs/language/modules) for the full `soli.toml` reference.

## Design Philosophy

Soli favors convention over configuration. By following standard naming patterns, you write less glue code and focus on building features.

## Next Steps

- **[Installation](/docs/getting-started/installation)** — get the CLI installed and your first app running.
- **[Configuration](/docs/getting-started/configuration)** — environment variables for databases, sessions, jobs, and deployment.
- **[Routing](/docs/core-concepts/routing)** — define your application's URLs.
- **[Language Reference](/docs/language)** — the complete Soli syntax, types, and language features.
- **[Models](/docs/database/models)** — ORM-style data modeling with CRUD operations.
- **[Deploy](/docs/development-tools/deploy)** — ship to production with blue-green deployment.
