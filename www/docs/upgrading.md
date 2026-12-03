# Upgrading to Soli 3.0

Soli 3.0 follows Ruby where 2.x did not, and raises where 2.x dropped an error. Two changes of the language alter results without an error: **which values are false**, and **where a range ends**. Read those two first. Most of the others raise, with a message that says what to change.

## Before you start

1. Stay on your version while you migrate: pin it in `soli.toml`.

   ```toml
   [package]
   soli_version = "=2.46.0"
   ```

   Soli 3.0 refuses to start a project that declares `"2.26.0"` without `=`. One that declares no `soli_version` starts: add the pin.
2. Make sure the app's specs pass there, and keep what `soli check` says.
3. Set `soli_version = "3.0.0"`, then run `soli lint`, `soli check` and `soli test`.

## Changes that alter a result without an error

### Only `nil` and `false` are falsy

`0`, `""`, `[]` and `{}` are true now: in conditions, `!`, `&&`, `||`, `||=`, the predicates of blocks and templates.

| In 2.x | In 3.0, write |
|---|---|
| `if xs` (an array or a hash) | `if xs.present?` |
| `if xs.length` / `unless xs.count` | `if xs.present?` / `if xs.empty?` |
| `if name` (a text that may be blank) | `if name.present?` |
| `if count` (a number) | `if count > 0` |
| `name \|\| "anonymous"` (a text that may be blank) | `name.blank? ? "anonymous" : name` |
| `params["page"] \|\| 1` (`?page=` gives `""`) | `params["page"].blank? ? 1 : params["page"]` |
| `xs.filter { \|s\| s }` (drops blank texts) | `xs.filter { \|s\| s.present? }` |

These forms mean the same on 2.x: an app can be migrated, tested and deployed before it moves to 3.0. (`xs.any?` is not one of them: without a block, it needs 3.0.)

`.present?` and `.blank?` work on `nil`, on a text, on a collection and on a number (`0` is present).

`soli lint` reports what it can prove as `smell/always-true`: `if xs.length`, or a condition on a parameter typed `Int`, `String`, `Array`, `Hash`… It does not know the type of an untyped value. Read the conditions on form fields (`params`), on relations turned into arrays, and every `||` that gives a default.

### `a..b` includes its end

`(1..4)` is `[1, 2, 3, 4]`; it was `[1, 2, 3]`. `a...b` leaves its end out. `range(a, b)` does not change: it leaves its end out.

| In 2.x | In 3.0, write |
|---|---|
| `for i in 0..xs.length` | `for i in 0...xs.length` |
| `for i in 0..n` | `for i in 0...n`, or `for i in range(0, n)` |
| `(1..13).map { … }` for twelve months | `(1..12).map { … }` |

`a...b` does not parse on 2.x; `range(a, b)` means the same on both.

List the ranges of an app and read each one. `...` keeps what 2.x did:

```bash
grep -rnE --include='*.sl' --include='*.slv' '[A-Za-z0-9_)@?] ?\.\.[^./]' app config lib engines tests
```

`soli lint` reports `0..xs.length` and `0...xs.length - 1` as `smell/range-end`.

`depth: 1..3` on a graph traversal goes from 1 to 3.

### A lambda read bare is a value

```soli
answer = fn() { 42 }
x = answer      # the function; 2.x called it under `soli test` and `--dev`
x = answer()    # 42
```

A `def` read bare is still called: `x = current_user`.

### Smaller ones

- `record._errors` is `nil` after a successful `save`, `update` or `valid?`; it was `[]`. `record.errors` is an array either way.
- `"#{x}"`, `str(x)`, `print`, `join` and `<%= x %>` write an instance by the `to_s` of its class.
- A bare `obj.name` calls `method_missing`.
- `get("/", …)` in a `namespace` answers at `/admin`, not only at `/admin/`.
- `Model.transaction()` without a block opens a transaction and answers its handle. `Model.transaction(f)`, `f` being a variable, runs `f`.
- `Cache.fetch` takes a cached `nil` for a hit.
- A translation missing in the locale and in the default locale is missing: English is not tried after them, as 2.46 did. `I18n.set_fallbacks({"fr": ["en"]})` restores it.

## Changes that raise

### A failure is no longer an answer

- **Database.** A connection error, refused credentials, a 5xx or a transaction's conflict raises from every model call. In 2.x `create`, `save`, `update` and `create_many` put it in `_errors`, as if the visitor had typed something wrong; `Model.all` answered an `"Error: …"` text. `_errors` keeps what the database refuses of the data. Remove the code that compared an answer with `"Error:"`; rescue where a failure has a meaning.
- **Sessions.** A store that does not answer raises: a request that reads or writes its session is a 500. In 2.x the visitor was served as signed out.

### A call refuses what it does not read

An unknown option, an option of another type or an argument too many raises, and names the option it resembles: `HTTP.*`, `JWT.sign`, `I18n.*`, `Job`, `Cron`, `Webhook`, `S3`, `SOAP`, the `pdf_*` functions, `Mailer`, `Retry`, `CircuitBreaker`, WebAuthn, relations, uploaders, state machines and migration helpers. `Klass.new(3)` raises for a class without a constructor.

Look at what each one did in 2.x before you remove it: `has_many "lines", dependant: "destroy"` deleted nothing, and `Model.delete_all({"stale": true})` deleted every row.

`render_json(data, "404")` raises: the status is an integer.

### A controller's guards

A hook runs however it is written. Some were ignored in 2.x: a hook written `fn(req) … end` or as a block, `@before_action = …`, a comment with an apostrophe, a second `before_action`… **A guard that never ran may start to refuse requests.**

A hook that is not a function written in place (`this.before_action = require_admin`) stops the boot. Write `this.before_action = fn(req) { require_admin(req) }`.

### Mounted engines

An engine's routes are under its mount path, and its guards run. In 2.x its `get("/")` took the application's `/`. A controller file of the same name in an engine and in the application stops the boot.

### The rest

- On a SoliDB connection with one database per tenant, a query with no tenant chosen raises: call `switch_tenant` or `with_tenant` first. It answered from an empty database called `…{tenant}…`, which can be deleted. Under `soli test`, tenants have databases of the run's own.
- A `private static` field is refused outside its class.
- `soli check` refuses an unknown type name (E0303).
- `where({"total": {"gt": 9.5D}})` raises on a document model, which stores a Decimal as text.
- `"…".to_i(16)` past 64 bits, and a `Decimal` past an Int in `to_i` / `round` / `floor` / `ceil`, raise; they answered 0.
- `soli test` draws no coverage verdict without `--coverage-min`.
- The `solidb_*` functions that took an address first are gone; use the `Solidb` client.

## Keys to make again

- A pair from `Crypto.ed25519_keypair` was not an Ed25519 pair (RFC 8032): make it again.
- A private key from `Crypto.x25519_keypair` gives another public key (RFC 7748): make the pair again.

## Check the whole app

```bash
soli lint && soli check
soli test --strict
soli test --engine vm   # the engine production uses
```

Then read one page of each kind with `soli serve . --dev`: an empty list, a form with a blank field, a `0` in a total, the last line of a table.

The complete list is the 3.0.0 section of the changelog.
