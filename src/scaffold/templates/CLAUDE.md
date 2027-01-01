# Soli app

A Soli MVC app. Soli is a Ruby-like language and web framework (Rust runtime,
`soli` binary). It looks like Ruby and has its own rules: when a habit from Ruby
or JS seems to work, check it against the tables below.

**Where the rest is.** Every directory you work in has its own `CLAUDE.md`
(`app/controllers/`, `app/models/`, `app/models/concerns/`, `app/views/`,
`app/middleware/`, `public/js/`, `tests/`, `db/migrations/`); Claude Code loads
it when you work there. The full reference is in `docs/` (refreshed by
`soli update docs`): the language in `docs/soli-language.md`, routes in
`docs/routing.md`, the rest by topic. Raw SoliDB queries: the `solidb` skill in
`.claude/skills/solidb/`.

## Before you say it is done

1. `soli fmt <files>` — before `lint`, which then only reports what needs judgement.
2. `soli lint <files>`
3. `soli test tests/<the-spec>.sl`, then `soli test --coverage --coverage-min 90.0`.
4. Changed a page or a route: `soli serve . --dev` and open it. A green spec
   POSTs to a URL; it does not prove the form on the page submits.

A failing step is fixed at its cause: no weakened assertion, lowered coverage
bar or skipped hook. `/soli-verify` checks formatting without edits, then lint, types, assertions and coverage. `soli fmt` skips
`.html.slv` templates: indent those by hand.

**Specs prove refusals too**: next to each success, the invalid input, the user
who may not, the unknown id — and assert what was stored (or that nothing was),
not only the status. Break the code once and watch the spec fail.
`tests/CLAUDE.md` → "What a spec must prove".

## Generators

There is **no** controller, model or migration generator. Run `soli generate`
with no argument for the real list.

| Task | Command |
|---|---|
| Full resource (model, controller, views, migration, routes, controller spec) | `soli generate scaffold post title:string body:text`, then `soli db:migrate up` |
| Migration | `soli db:migrate generate create_posts` |
| Seed | `soli db:seed generate demo_posts` |
| View component | `soli generate component post_card` |
| Feature slice (use case, controller, spec, route) in `app/features/` | `soli generate feature billing/pay_invoice` |
| A model, controller or spec alone | write it by hand, next to the existing ones |

- `soli generate` writes into the **nearest project above the cwd**. Never run
  one from a scratch dir inside another app: it lands in that app.
- Two migrations generated in the same second share a timestamp and the runner
  applies only one. Rename one.

## Built in — search `docs/` before writing infrastructure

Soli ships most of what an app needs. Before implementing anything that sounds
like infrastructure, `grep -ril "<term>" docs/` (and a synonym if nothing
matches); `docs/builtins.md` is indexed by its headings (`grep -n "^##"`).

| Need | Built in as | Read |
|---|---|---|
| Login / signup, `current_user`; passkeys, 2FA, magic link, API tokens, impersonation | `soli generate auth [--passkeys --two-factor --magic-link --api-tokens --impersonation]` | `docs/authentication.md`, `docs/sessions.md` |
| Policies | `authorize`, Pundit-style policies | `docs/authorization.md` |
| GitHub / Google sign-in; SAML; SCIM; be an OIDC provider | `soli generate oauth github\|google`, `saml`, `scim`, `oidc_provider` | `docs/oauth-client.md`, `docs/saml.md`, `docs/scim.md`, `docs/oidc-provider.md` |
| GDPR export / erasure; audit log | `soli generate privacy`; `soli generate audit [--chain]` + `include Audited` | `docs/privacy.md`, `docs/models.md` → Audit Log |
| Password hashing, JWT / PASETO, HMAC, random tokens, signatures, TOTP | `password_hash`, `JWT.*`, `Paseto.*`, `Crypto.*` | `docs/builtins.md` |
| Sessions, flash, signed / encrypted cookies, CSRF | `Session.*`, `Cookie.*`, `csrf_field()` | `docs/sessions.md`, `docs/forms.md` |
| Forms, nested params, validation schemas | `form_with`, `permit`, `V.*` | `docs/forms.md`, `docs/request-params.md`, `docs/validation.md` |
| Rate limit, circuit breaker, retry; spam without captcha | `RateLimiter`, `CircuitBreaker`, `Retry.with_backoff`; `spam_check(req)` | `docs/builtins.md`, `docs/security/spam.md` |
| Cache, KV, feature flags | `Cache.*`, `KV`, `FeatureFlags.enabled?` | `docs/builtins.md`, `docs/feature-flags.md` |
| One folder per use case; an endpoint that declares its own route | `app/features/`, `soli generate feature`, `class X < Action` | `docs/vertical-slices.md` |
| A provider behind an interface, swapped per environment / in specs | `adapt(Port)`, `adapter(Port)`, `with_adapter` | `docs/ports-and-adapters.md` |
| Uploads, S3, image resize | `find_uploaded_file(req, …)`, `S3.*`, `Image` | `docs/builtins.md`, `app/models/CLAUDE.md` |
| PDF, invoices, Factur-X | `PDF.render`, `PDF.facturx` | `docs/builtins/pdf.md` |
| Email out / in | `soli generate mailer`, `Imap`, `Pop3` | `docs/mailer.md` |
| Jobs, cron | `app/jobs/`, `static cron` | `docs/jobs.md` |
| WebSockets, presence, Live View, SSE, web push | built in | `docs/websockets.md`, `docs/liveview.md`, `docs/streaming.md`, `docs/builtins/vapid.md` |
| htmx / Alpine (no build step) | `public/js/` | `docs/client-interactivity.md` |
| i18n, money, dates, durations | `I18n.*`, `Money`, `DateTime`, `Duration` | `docs/i18n.md` |
| State machines; vector / fulltext / geo search | `state_machine`; model search indexes | `docs/state-machines.md`, `docs/search.md` |
| Postgres / MySQL / SQLite, several databases | adapters, named connections | `docs/database.md`, `docs/multi-database.md` |
| Multi-tenant SaaS: customers isolated by row; a database per tenant | `tenant_owned("customer_id")` + `across_tenants(reason)`; `switch_tenant` | `docs/multi-tenant.md`, `docs/multi-database.md` |
| Embeddings, LLM calls | `embed`, `llm_generate` | `docs/builtins.md` → AI Functions |
| HTTP, JSON, XML, YAML, TOML, Markdown, zip, encodings | `HTTP.*`, `Xml.*`, `Zip.*`, … | `docs/builtins.md`, `docs/xml.md`, `docs/bytes.md` |
| Error tracking, slow queries, metrics, alerts | on by default: `/__soli/errors`, `/__soli/slow_queries` | `docs/observability.md` |
| OpenAPI | under `--dev` at `/openapi`, from `# @param` / `# @response` comments | `docs/openapi.md` |
| Native mobile / desktop, EUI, Cloudflare Workers, deploy, CI | `soli generate client`, `soli edge build`, `soli deploy` | `docs/native/*.md`, `docs/eui/*.md`, `docs/edge.md`, `docs/deploy.md`, `docs/ci-cd.md` |
| A slow loop over numbers or texts | `soli zeus suggest` (the types to write, or a `@zeus{ … }` block) | `docs/zeus.md`, `docs/native-kernels.md` |
| Debugging, code search for agents | `soli serve --dev` (dev bar: queries, timings); `soli graph` | `docs/debugging.md`, `docs/graph.md` |

Also in `docs/`: `docs/introduction.md`, `docs/installation.md`, `docs/configuration.md`,
`docs/upgrading.md` (from 2.x to 3.0),
`docs/controllers.md`, `docs/views.md`, `docs/middleware.md`, `docs/migrations.md`, `docs/scaffold.md`,
`docs/solidb-reference.md` (every SoliDB call in one page), `docs/analytics.md`,
`docs/postgres.md`, `docs/mysql.md`, `docs/sqlite.md`, `docs/engines.md` (mountable sub-apps),
`docs/error-pages.md`, `docs/error-codes.md` (`soli explain`), `docs/formatting.md`,
`docs/linting.md`, `docs/live-reload.md`, `docs/static-server.md`, `docs/editor-integration.md`,
`docs/metaprogramming.md`, `docs/native-kernels.md` (typed functions as machine code), `docs/zeus.md` (compiled functions: `@zeus{ … }` blocks and `Zeus.load`; `soli zeus suggest` finds what to write),
`docs/native-bridge.md`, `docs/desktop.md`, `docs/auto-update.md`, `docs/encoding.md`, `docs/base64.md`,
`docs/roadmap.md`, `docs/benchmarks.md`, `docs/ai.md`, `docs/ai-agents.md`, `docs/ai-evals.md`; testing in
`docs/testing.md`, `docs/testing-guide.md`, `docs/testing-e2e.md`, `docs/testing-assertions.md`,
`docs/testing-browser.md`, `docs/testing-acceptance.md` (feature/scenario/step, `--reporter`),
`docs/testing-quick-reference.md`; subfolders
`docs/builtins/*.md`, `docs/security/*.md`; tutorials in `docs/blog/`.

## Ruby / JS habits that break

| You'd write | In Soli | Why |
|---|---|---|
| `for i in 0..xs.length` | `for i in 0...xs.length` | `a..b` includes its end, `a...b` leaves it out; `range(a, b)` leaves it out |
| `if (xs.length)`, `if (name)` for "not empty" | `if xs.any?`, `if name.present?` | Only `nil` and `false` are falsy: `0`, `""`, `[]`, `{}` are **truthy** |
| `x \|\| default` for a blank field | `x.blank? ? default : x` | `\|\|` replaces `nil` and `false`, not `""` |
| `// comment`, `${x}`, `@"raw"`, `[[raw]]` | `# comment`, `"#{x}"`, `"""raw"""`, `r"raw"` | `[[` is a nested array |
| `reduce(0) { \|acc, x\| … }` | `reduce(fn(acc, x) { acc + x }, 0)`, or `xs.map(&:total).sum` | No Ruby form of `reduce` |
| `for key, value in hash` | `for key in hash.keys` | The pair form silently fails |
| `xs.forEach`, `padStart` | `xs.each do \|x\| … end`, `lpad` / `rpad` | |
| `<% xs.each do \|x\| %>` in a template | `<% for x in xs %>` | Doesn't parse in ERB |
| `def name` whose body starts with `(` | put the expression on a named local first | A paren-less `def` reads that line as its parameters |
| `fn(…)` as a method's last expression | assign it, or `return fn(…)` | Read as a named function declaration: the app won't boot |
| `Post.find(id)` then `if post.nil?` | `find` raises (→ 404); `find_by` / `first_by` return `nil` | |
| `redirect(referer)` | redirect to a local path | `redirect` refuses a full URL |
| `Model.all.slice(0, n)` | `Model.limit(n).all` | `slice` loads every row |
| `.pluck(field)` as an array | `.all.map(&:field)` | `pluck` returns a query |
| a URL built by string concatenation | `post_path(post)`, `posts_path()` | Named helpers from `resources(…)` |
| `import "../models/post.sl"` | nothing | Models and services are auto-loaded |

## Runtime behaviours found the hard way

None of these shows in the code you write.

| Behaviour | What to do |
|---|---|
| A `before_*` callback returning `false` aborts the save (`@flag \|\|= false` as last line rejects every record) | End callbacks with `return true` |
| `update(attrs)` / `save(attrs)` skip callbacks | Assign the fields, then `save` |
| `"uniqueness": true` is global and best-effort | Composite unique index in the migration, plus a lookup for the message |
| An `@sdbql{}` block returns an `"Error: …"` **string** on a bad query; an unknown function matches nothing | Prove every query in a spec with `.all` |
| `permit` drops a nested container declared `true` | Spell the shape: `{"days": [{"hour": true}]}` |
| A repeated field without `[]` (`name="tags"`) sends one value | `name="tags[]"` |
| `<%= attr(x) + suffix %>` escapes the combined string again | Use `<%= x + suffix %>` or `<%= attr(x + suffix) %>` inside quotes |
| A `<form>` directly in a `<tr>` is hoisted out by the browser and never submits — specs still pass | Cards, not table rows, for editable lists |
| `halt`, `forbidden()` and a `find` miss **raise**: a surrounding `rescue` swallows them and the request goes on | Keep them outside `rescue` |
| `HTTP.*_json` raise on non-2xx | `HTTP.request`, then read `response["status"]` |
| `before_action` guards are wired at startup: `--dev` reload keeps the old one | Restart after changing a guard |
| Instant navigation (on by default) swaps `<body>`; a `<script src>` runs once per tab | Setup in an idempotent `init()`, also on `soli:load`; test by clicking a link (`public/js/CLAUDE.md`) |
| A `.md` view goes through the template engine: a tag quoted in prose runs | Describe tags, don't quote them |
| `setenv` doesn't exist: a spec can't flip an env-driven mode | Keep the env read a one-liner; put the work in a method the spec calls |
| A query on a `tenant_owned` model that does not pin one tenant raises (`find(key)`, `count`, a `where` without `customer_id`, an OR) | Scope every query (`where({"customer_id": …})`, `Model.find_in(tenant, key)`), or `across_tenants("why")` when it really crosses tenants |

## Where code goes

- **Model owns the rules, controller owns HTTP.** If a method can be described
  without a request, it goes on a model or in `app/services/`. When two screens
  word the same rule differently, the model returns the fact and each caller
  writes its sentence.
- **Top-level names are global.** Two files defining the same `def`, `class` or
  `const` stop the app booting (`smell/duplicate-global`). Shared logic lives on
  a class (base controller, model, service), never in a free function.
- **Loading scopes don't overlap**: `app/helpers/` is visible to views only;
  models and services are **not** visible from views (a class name in a `.slv`
  raises → 500). Compute in the controller, hand the view a plain `@value`.
- Two jobs sharing a layout / lookup / guard: a base controller with **no
  actions**, and one subclass per job.
- An `interface` or `abstract class` only where a real seam exists (two payment
  providers); the app refuses to boot when an implementation misses a method.

## Style

`soli fmt` settles layout; `soli lint` catches the rest. What reviews still flag:

- `@field` / `@method`, not `this.` (except in `static { }` and `static def`).
- **No `()` on a zero-argument method call** — `Post.all`, `@post.save`,
  `name.trim.downcase`, `@greet`, `user.admin?`, `DateTime.utc.to_unix`.
  `Post.new` builds an instance like `Post.new()`. One place keeps them: a
  **bare function** (`current_user()`, `csrf_token()`), so a call reads
  as one — both engines call a zero-argument def, helper or builtin read bare,
  but a lambda kept in a variable needs them.
  `.any?`, `.all?`, `.none?` and `.one?` take a block or none
  (`xs.any? { |x| x.done }`, `if xs.any?`).
- Blocks `xs.map { |x| x * 2 }` / `do |x| … end`; `fn(x) { … }` only for a stored
  lambda, always with braces.
- Last expression is the value: `return` only in guard clauses, and a blank line
  after a guard unless `end` / `else` / another guard follows.
- `nil`, not `null`. No `let` except to annotate a type, or to declare a local
  whose name is a builtin or an outer variable (`response`, `url`, `options`):
  without it, the assignment replaces that name.
- `.blank?`, `.nil?`, `&.`, `||=`, `.includes?` over hand-written comparisons.
  Readable names: `search_query`, not `q`.
- Controllers: data for the view goes in `@fields` (the layout sees them too),
  every action has a `# GET /path` comment above its `def`, helpers are
  `_private` under a `private` line. Pages set `@title` and `@description`.

## Commands

```bash
soli serve . --dev                    # dev server: reload, dev bar, /__soli/* pages
soli runner -e 'print(User.count)'    # code with the app loaded (soli -e loads no app)
soli db:migrate up | down | status
soli routes -g posts                  # expanded route table (--json for scripts)
soli update docs                      # refresh these CLAUDE.md files and docs/
```
