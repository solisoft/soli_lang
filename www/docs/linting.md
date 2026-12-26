# Linting

Static analysis that catches style issues and code smells without executing
your code.

```bash
soli lint                  # every .sl file under the current directory
soli lint src/             # a directory
soli lint app/main.sl      # one file
```

Exit code `0` when clean, `1` when anything was found — a file that does not
parse (`[parse/error]`, at the error's line) or cannot be read (`[io/error]`)
counts: none of its rules ran. These two tags are not rules (`soli explain`
does not know them); in `--format=json` a parse error is the diagnostic
`soli check` gives — an `E` code, severity `error`. A directory whose name starts with `_` or `.`
is not walked: keep a deliberately broken fixture there.

Each issue is one line — path, line, column, rule, message:

```text
app/main.sl:12:5 - [naming/snake-case] variable 'myVar' should use snake_case
app/main.sl:30:9 - [smell/unreachable-code] unreachable code after return statement

2 issue(s) found in 1 file(s)
```

The one-line form is the default, so CI output you grep does not change. Two
flags add to it:

```bash
soli lint --frames          # a code frame (source line, caret, hint) under each issue
soli lint --format json     # one JSON document instead, for editors and CI
soli explain smell/undefined-local   # what a rule wants, and how to silence it
```

```text
app/main.sl:3:9 - [smell/undefined-local] variable 'totl' is read but never assigned in this scope (did you mean 'total'?)
 --> app/main.sl:3:9
  |
3 |   print(totl)
  |         ^^^^
  |
  = help: did you mean 'total'?
  = note: `soli explain smell/undefined-local`
```

The JSON shape is described in [`error-codes.md`](error-codes.md#machine-readable-output).

## The rules

### Performance

These warnings flag likely ORM calls and repeated array searches in application code. Soli checks syntax, including the next statement after a local assignment. It cannot prove the receiver is a model, resolve arbitrary scopes or estimate cardinality. Verify findings in the Performance panel. Test files are exempt.

| Rule | What to check |
| --- | --- |
| `performance/unbounded-query` | A visible `.all` without a limit may load a large collection. |
| `performance/in-memory-filter` | Move an equivalent predicate on stored fields into `.where`. |
| `performance/in-memory-pagination` | Apply a stable order and `.limit` before materialization. |
| `performance/in-memory-sort` | Consider `.order(:name)` for `.all.sort_by(&:name)` when collation and null handling match. |
| `performance/intermediate-array` | Consider `find` for `filter(...).first()` only if later calls can be skipped, `count` for a filtered length and `sum_by` for a projected numeric field present on every row. |
| `performance/shift-in-loop` | Repeated Array.shift copies the remaining elements. Iterate directly if you only need to read them in order. |
| `performance/linear-membership-in-loop` | Array membership can scan the entire array on every iteration. For stable keys, build a membership index once. Intersection drops duplicates. |
| `performance/sort-for-extreme` | Consider min_by or max_by for a single extreme record. Check missing fields and ties before replacing a sort. |
| `performance/array-lookup-in-loop` | Repeated `rows.find_by("id", id)` can scan an array on every iteration. For stable rows with unique keys, build `by_id = rows.index_by("id")` once and use `by_id[id]`. |
| `performance/query-in-loop` | Look for a bulk read or preload where a loop calls a model. |
| `performance/repeated-query` | Two adjacent `.all` assignments may be reusable if freshness allows. |
| `performance/unnecessary-hydration` | Consider `.count`, `.first` or `.pluck(:email)` for `.all.length`, `.all.first` or `.all.map(&:email)`. |

```soli
users = User.for_customer(customer_id).all
users.filter { |user| user.active }.take(20)

# When active is a stored boolean and the same ordering applies
User.for_customer(customer_id).where({"active": true}).limit(20).all
```

The array lookup warning looks for a literal field name and two arguments on a variable inside a loop or iterator. It cannot infer uniqueness or detect every mutation. With duplicate keys, `find_by` returns the first matching row and `index_by` keeps the last. For a single lookup, scanning may cost less than building an index.

### Naming

| Rule | What it wants |
|---|---|
| `naming/snake-case` | variables, functions, methods and parameters in `snake_case` |
| `naming/pascal-case` | classes and interfaces in `PascalCase` |

```soli
# Bad
let myVar = 10
def processData end
class my_class end

# Good
let my_var = 10
def process_data end
class MyClass end
```

### Style

| Rule | What it wants |
|---|---|
| `style/empty-block` | a block should do something, or not exist |
| `style/line-length` | at most 120 characters, accented letters counted once. [`soli fmt`](/docs/development-tools/formatting#long-lines) breaks the lines it can |
| `style/redundant-model-import` | no `import "../models/*.sl"` inside `app/controllers/` — models are auto-loaded |

### Code smells

| Rule | What it catches |
|---|---|
| `smell/unreachable-code` | code after `return` |
| `smell/empty-catch` | a `catch` that swallows the error silently |
| `smell/duplicate-methods` | two methods of one class sharing a name — an instance `def kind_label` and a `static def kind_label` are distinct and pass |
| `smell/impure-domain` | a `ValueObject`, `DomainEvent` or `DomainError` subclass, or an `invariant` of any class, reaches I/O: the database (`db`, `@sdbql`, `Invoice.find`…), `HTTP`, mail, `getenv`, `File`, the clock (`DateTime.now`), randomness (`uuid_v4`, `Crypto.random_*`), jobs, `broadcast`, `adapter`. Pass the value as a parameter, or go through a port |
| `smell/slice-coupling` | a feature slice (`app/features/<context>/<slice>/`) names a class another slice declares (use case, controller, local service), by name or in a string; move it into the context or publish an event. `[slices]` in `soli.toml` lists the exceptions (`"billing/refund" = ["billing/pay_invoice"]`). Without the table nothing is checked |
| `smell/context-boundary` | code in a bounded context (a top-level `module`) uses another context that `[contexts]` in `soli.toml` does not let it use — a qualified name or a string naming its class; `"Billing:events"` allows only Billing's domain events. Without the table nothing is checked |
| `smell/unimplemented-interface` | a class of an app `implements` an interface but lacks one of its methods, or has it with a parameter count the interface's calls cannot use; or it extends an `abstract class` without defining one of its `abstract def`s. Methods count from superclasses and included modules; a chain that leaves the app (`< Model`) is not judged. `soli serve` refuses to boot on it too |
| `smell/duplicate-global` | two files of an app declaring the same top-level class, module, `def` or `const`: the one loaded last would replace the other, so `soli serve` refuses to boot on it too. Controllers' top-level `def`s (function-style actions) are exempt |
| `smell/always-true` | a condition that never fails, only `nil` and `false` being falsy: `if xs.length` (`.size`, `.count`), or a parameter typed `Int`, `Float`, `Decimal`, `String`, `Array` or `Hash` (a nullable one, or one defaulting to `nil`, passes) — use `.any?`, `.empty?`, `.present?` or `> 0` |
| `smell/range-end` | a range one off its collection: `0..xs.length` goes past the last element (`..` includes its end), `0...xs.length - 1` skips it |
| `smell/create-is-truthy` | `if Post.create(…)`, or `if post` right after `post = Post.create(…)`: `create` returns the record even when validation refused it |
| `smell/return-in-block` | `return value` in the block of `each`, `each_with_index`, `times`, `upto`…: it leaves the block, not the method, and the loop goes on. Write a `for` loop, or `.find` / `.any?` |
| `smell/deep-nesting` | more than four levels |
| `smell/undefined-local` | a bare name never assigned in this scope |
| `smell/dangerous-server-builtin` | an injection sink reached from a request layer |
| `smell/closure-cycle` | a closure that uses `this`, stored onto `this` — the instance and the closure keep each other alive |
| `smell/shadowed-builtin` | a local named after a builtin, in a scope that also calls the builtin |

`smell/undefined-local` exists because `let` is optional: `x = 1` declares `x`,
so a typo like `optsx.push(...)` fails only at run time. The rule finds it
statically.

`smell/shadowed-builtin` flags a local — a bare assignment, or a parameter
annotated with a value type (`options: Hash`) — named after a global the runtime
installs, when the same scope also calls that global. The call then reaches the
local, not the builtin. (Inside a def, a method, a lambda or a block the
assignment only makes a local — the builtin is still there outside it. At the
file's top level it rebinds the builtin for the rest of the program.)

```soli
def register(path)
  options = "a#b"          # flagged: options() is a builtin...
  options(path, options)   # ...and this calls the String
end
```

Only a scope that uses the builtin is reported — a local `post`, `json` or
`stream` in an action that never calls `post(...)` is ordinary Soli. Not
reported either: `let options = …` (the documented way to shadow a function on
purpose), a lambda assigned to the name, an unannotated parameter the body
calls (a callback), and a name the app itself declares. Blocks belong to the
enclosing scope, and the file's top level is a scope too. `soli check` names
the builtin in the same situation: assigning a value over one says so and
suggests renaming, and calling a `let`-shadowed name reports that the local
shadows the builtin (`` `options` is a local String here, shadowing the builtin
options(); rename it ``).

`smell/closure-cycle` flags a closure that uses `this` and is assigned onto the
instance — `this.x = fn(...) ...`, `@x = |y| ...`, `this.handlers["k"] = fn ...`,
directly or inside an array or hash literal. A closure keeps the variables it
uses alive; when one of them is `this`, storing it on `this` makes a reference
cycle, so neither the instance nor anything it holds is ever freed. In a
long-lived worker that is a leak per object. Store a method **name** and
dispatch on it, or pass the closure in per call:

```soli
# Leaks: the instance holds a closure that holds the instance
this.on_save = fn(record) { this.log(record) }

# Instead: keep the name, call the method when needed
this.on_save = "log"
```

Using `this` means naming it, reading a field (`@total`), calling `super`, or
calling a method of the instance by its bare name (`log(record)`). A closure that
does none of these is freed with its instance and is not flagged:
`@convert = fn(x) { x * rate }`. A closure stored through a local variable
(`handler = fn…; @on_save = handler`) is not seen by the rule.

The rule only watches instance code. Where `this` is the class — a
`static { … }` block, a `static def`, class-level statements — a closure stored
on it is held by a class that lives as long as the process, so the documented
controller hooks (`this.before_action = fn(req) { … }`,
`this.after_action = fn(req, response) { … }`) are not flagged. The body of such
a lambda is instance code again: a closure it stores on `this` is flagged.

`smell/dangerous-server-builtin` fires on `db_query_raw`, `Trusted.*`,
`System.shell` / `System.shell_sync`, and backtick command substitution, when
called from `app/controllers/`, `app/middleware/` or `app/views/`. It also fires on `System.run` / `run_sync` / `exec` given an **interpolated string** (`System.run("convert #{name} out.png")`): the string is split on spaces, so a value containing one adds arguments of its own — pass an argv array. These are
powerful primitives that become injection or traversal sinks once fed
request-controlled data, and the diagnostic names the safe form for each:

- `db_query_raw` → a parameterised `@sdbql{ … #{value} … }` block, or
  `Model.where("x = #{v}", { "v": v })`
- `Trusted.*` → the jailed `File.*` (`read` / `write` / `exists`), which keeps
  every operation under the app root
- `System.shell` / backticks → `System.run(["prog", "arg1", …])` with an argv
  array, which never invokes a shell

Models, migrations and tests are out of scope: those layers legitimately use
these APIs against operator-controlled data.

```soli
def example
  return 42
  print("never reached")   # smell/unreachable-code
end

# Bad — the error vanishes
try
  risky()
catch e
end

# Good — at least say something
try
  risky()
catch e
  print("Error: " + str(e))
end
```

### Idioms

Correct code that reads better with a builtin.

| Rule | Instead of | Write |
|---|---|---|
| `idiom/nil-comparison` | `user == nil` / `user != nil` (or `null`) | `user.nil?` / `!user.nil?` |
| `idiom/prefer-blank` | `name == ""` | `name.blank?` (covers nil too) |
| `idiom/prefer-includes` | three or more `==` on one value | `["up", "late"].includes?(status)` |
| `idiom/prefer-to-s` | `record.title ?? ""` | `record.title.to_s` |
| `idiom/manual-find-guard` | a nil-check after `Model.find` | nothing — `find` raises |

`idiom/prefer-includes` costs nothing at run time. Where code runs on the
bytecode VM (production `soli serve`, scripts), the list of literals in
`["up", "late"].includes?(status)` is built once, when the code is compiled:
each evaluation only compares `status` with its elements, which makes the
rewrite faster than the `==` chain it replaces.

`idiom/prefer-to-s` is about honesty as much as brevity. Coalescing to an empty
string means "render this, and render nothing when it is nil", which `.to_s`
says in one call. It also fixes a type that changes with the data: `count ?? ""`
is a number when there is one and a string when there is not. A *real* fallback
(`name ?? "Guest"`) is left alone — it says something `.to_s` cannot.

`idiom/manual-find-guard` is about dead code. `Model.find` raises
`RecordNotFound` on a miss, which the request handler turns into a 404, so the
guard after it never runs:

```soli
# Bad — dead code: .find already raised
post = Post.find(id)
return not_found() if post.nil?

# Good
post = Post.find(id)

# When you want nil on a miss, ask for it
post = Post.find_by("slug", slug)
```

The rule only looks at `.find` called on a class name (`Post.find`,
`Admin::User.find`). Every other `find` returns nil on a miss — `Array#find`,
`Hash#find`, `XmlNode#find`, and a query chain's `.find { … }`, which runs over
the loaded rows — so a guard after `doc.find("item")`, `@doc.find(…)` or
`xs.find { |x| … }` is live code and is left alone.

### Security

`security/unfiltered-mass-assignment` — `Model.create(params)`, `.update` and
`.create_many` in `app/controllers/` or `app/services/` persist every posted
key, and Soli is schemaless, so "every key" means every key an attacker sends.
Whitelist first. It does not fire on a hash literal, or on `permit` /
`_permit_params`.

```soli
# Bad
Post.create(params)
Post.create(req["json"])

# Good
Post.create(permit(params, {"title": true, "body": true}))
Post.create(this._permit_params(params))
```

`security/tenant-scope` — two checks for [row-level multi-tenancy](multi-tenant.md).
An `across_tenants(…)` with no reason, or a blank one, is flagged. And on a model
declared `tenant_owned("customer_id")` (in its class body, or in a concern's
`included do … end`), a chain that starts with `Model.find(…)`, `Model.all`,
`Model.count`, `Model.find_by("other", …)` or a `Model.where` whose literal never
names the tenant field is flagged: it raises at run time. A chain is fine once
anything in it scopes it: `where` / `find_by` on the tenant field, a scope,
`find_in`, or `across_tenants("reason")`; a condition the linter cannot read
(`where(conditions)`) is left alone. `soli lint` reads `app/models` (concerns
included) to know which models are tenant-owned; the editor knows only the open
file's. Specs are not checked for queries, and neither is code inside
`across_tenants("…") do … end`.

```soli
# Bad
Action.find(key)
Action.where({"status": "open"}).all
Action.across_tenants("").count

# Good
Action.find_in(customer_id, key)
Action.for_customer(customer_id).where({"status": "open"})
Action.across_tenants("nightly billing export").count
```

### Components

`component/props` — a `props(...)` declaration must use string literals, with no
duplicates. Missing or unknown props are checked at render time under `--dev`,
not here.

```soli
props("title", "title")   # duplicate
props("title", x)         # not a string literal
props("title", "value")   # good
```

### OpenAPI doc comments

`docs/openapi` — in `app/controllers/`, a mistake in an action's
[OpenAPI doc comments](openapi.md#documenting-an-action): an unknown tag, a
`@response` without a status code, a `@param` without a name, or a `@body` /
`@response` that starts like JSON but does not parse. The spec tolerates all of
them, so without the rule a typo just disappears.

```soli
# @returns 200            # unknown tag — @response
# @response ok Fine       # needs a status code
# @body {"title": }       # not JSON
def create
```

## Locale files are skipped

Translation tables are data that happens to be written in Soli — long sentences
in a hash literal, one key per line. Style rules over them produce hundreds of
`style/line-length` hits nobody will act on, drowning the real findings.
Walking a directory skips:

- anything under a directory named `locales/` (the `config/locales/` convention);
- a file whose stem is `locale_<tag>` or `<tag>_locale`, where the tag looks
  like a locale code — `locale_fr.sl`, `locale_zh-Hans.sl`, `pt_BR_locale.sl`.

The tag check is narrow on purpose, so helpers *about* locales keep being
linted: `locale_helper.sl` and `locale_switcher.sl` are code, not data. Skipped
files are counted in the summary, and naming one explicitly always lints it:

```bash
soli lint app/helpers/
# No issues found. (9 locale files skipped)

soli lint app/helpers/locale_fr.sl   # the escape hatch
```

## Suppressing a warning

When a finding is a known false positive or a deliberate exception, say so
inline.

```soli
# soli-lint-disable-next-line smell/dangerous-server-builtin
if Trusted.is_dir(wt_path)
  ...
end

Trusted.read(p)  # soli-lint-disable-line smell/dangerous-server-builtin
```

Block form, for several adjacent exceptions:

```soli
# soli-lint-disable smell/dangerous-server-builtin
exists = Trusted.is_dir(path)
data   = Trusted.read(path)
# soli-lint-enable smell/dangerous-server-builtin
```

- Omit the rule name to suppress every rule (`# soli-lint-disable`); pass a
  comma-separated list to scope to several.
- An `enable` for a specific rule re-enables only that rule, even when the
  preceding `disable` was blanket.
- A block `disable` with no matching `enable` runs to the end of the file.
- Prefer naming the exact rule, so unrelated warnings still surface.

## Type checking: `soli check`

Where `soli lint` catches style and smells, `soli check` runs Soli's optional
type system over your code **without executing it** — for CI, or a pre-commit
hook. It resolves imports and reports each mismatch with a `file:line:column`,
exiting non-zero when any are found.

```bash
soli check                 # the current project
soli check app/models      # a directory
soli check app/models/user.sl
soli check --format json   # one JSON document, for editors and CI
```

Every type error of a file is reported, each on the line it always printed and
with a code frame under it — the source line, a caret, the "did you mean"
suggestion and the error code:

```text
app/models/user.sl: Type error: Undefined variable 'ponits' (did you mean 'points'?) at 12:5
  --> app/models/user.sl:12:5
   |
12 |     ponits + bonus
   |     ^^^^^^
   |
   = help: did you mean 'points'?
   = note: error[E0301] undefined-variable — `soli explain E0301`

1 error(s) in 1 of 38 file(s)
```

The codes are listed in [`error-codes.md`](error-codes.md).

### A directory is checked as one namespace

A running server loads `app/controllers`, `app/models`, `app/services`,
`app/policies`, `app/middleware`, `app/mailers`, `config` and `stdlib` into
**one** environment, so a helper declared in one file is callable from its
neighbours with no import. Given a *directory*, `soli check` reads the top-level
declarations of all of them first, and checks each file knowing what its
neighbours declare.

Two consequences:

- **A project declaration overrides a builtin of the same name**, because that
  is what happens at run time. A project defining its own three-argument
  `input` is checked against that one.
- **A name declared without `let` counts.** `MAX_WIDTH = 280` at the top of a
  file declares `MAX_WIDTH` for the whole project, exactly as `const` would.

A target *inside* an application — `soli check app`, `soli check
app/controllers`, `soli check app/models/user.sl` — reads the auto-loaded set of
the application's root (the nearest directory up holding `soli.toml` or
`config/routes.sl`), and still checks only the files it names. `soli check app`
used to look for `app/app/models` and report every model as undefined.

A neighbour is known by its declaration, not only its name:

- **A `def` is checked for arity** — at least its parameters without a
  default, at most all of them — and for the types of its annotated
  parameters, wherever it is called from. `report_title("x", "y")` against a
  sibling's `def report_title(name)` is `Wrong number of arguments: expected
  1, got 2`.
- **A class is known by its members.** `Pricing.new()` (or `new Pricing()`)
  is a `Pricing`, so `pricing.totl(3)` is `Cannot access member 'totl' on type
  'Pricing' (did you mean 'total'?)`, whichever file declares `Pricing`.
- **A parent in another file is resolved.** `class PostPolicy <
  ApplicationPolicy` inherits the sibling's methods, and a typo in one of them
  is reported instead of answered with `Any`.

What stays open: a `Model` subclass's fields (the schema is the database's),
a class whose ancestry leaves the application (`< Controller`), and a name two
files declare — which one wins depends on load order, so it is only known to
exist. An instance variable a method or the constructor assigns (`@total =
…`) is a field of the class, declared or not, as on both engines. The class
of an `app/jobs/*_job.sl` file has the job facade (`perform_later`,
`perform_now`, `perform_in`, `perform_at`, `schedule_cron`) the loader gives
it, and a static method read on its class (`Feed._text(…)`) is not refused
for being `private`: neither engine enforces it there.

A loose file or directory with no application around it keeps the narrower
per-file view.

`render` and `redirect` stay unknown to the checker on purpose: they only mean
anything inside a request, and `serve` does not type-check.

### Strictness levels

How much `soli check` reports is set per file, per run or per project:

| Level | Reports |
|---|---|
| `off` | nothing — the file is not checked |
| `loose` | only what certainly fails at run time: an undefined name or type (`E0301`–`E0303`), an unknown member (`E0304`), calling what is not a function (`E0402`), a wrong number of arguments (`E0403`), invalid argument labels (`E0405`) |
| `standard` | everything the checker knows — the default |
| `strict` | `standard`, and every parameter and return type must be written (`E0404`) |

```soli
# soli: strict
def total(prices: Array) -> Int   # `def total(prices)` is two E0404 errors
  prices.length
end
```

- **`# soli: <level>`** among the comment lines at the top of a file sets that
  file's level, and wins over everything else. `soli script.sl` honours it
  too: `# soli: off` runs a script unchecked, as `--no-type-check` does for
  one run.
- **`soli check --level <level>`** sets it for the run.
- **`level` under `[check]` in `soli.toml`** sets it for the application, when
  no flag is given:

  ```toml
  [check]
  level = "strict"
  ```

At `strict`, a `&block` parameter and a constructor's return need no type, and
a `def` that returns nothing says `-> Void`.

### Views

`soli check` reads the `.slv` views too (`--no-views` leaves them out; a view
named on the command line is always checked). The code of a view's tags is
checked as one program, with the template's line numbers, against what a
rendering sees: the view helpers (`h`, `t`, `link_to`, `partial`,
`form_with`, `public_path`…), the `def`s of `app/helpers/`, the classes of
`app/components/`, and the application's models and services.

```erb
<%= monye(post.cents) %>        <%# Undefined variable 'monye' (did you mean 'money'?) %>
<%= money(post.cents, "EUR") %> <%# Wrong number of arguments: expected 1, got 2 %>
<%= Invoice.new.totl %>         <%# Cannot access member 'totl' on type 'Invoice' %>
```

What a view cannot know is left open: `@title` is whatever the controller
set, and a bare name it reads — `post`, `items` — may be a local the caller
passed (a partial's, a component's), so neither is an error. A name it
*calls* must exist somewhere. A controller's own top-level `def`s
(function-style actions) are not view helpers and are not seen. Two tags on
one source line are read one line apart, so an error after them may be
reported a line low.

In any file of an application, an undefined `*_path` or `*_url` is a route
helper (`post_path(@post)`, `posts_url()`): the router names them when
`config/routes.sl` runs, which the checker does not do.

### What else a file sees, by where it lives

The checker gives a file the names the runtime gives it:

| File | Also in scope |
|---|---|
| `app/`, `config/`, `stdlib/`, a spec | the request scope (`req`, `params`, `session`, `render`, `redirect`…) |
| `db/migrations/` | the runner's prelude: `_db` (with `_db_host`, `_db_name`) and `MigrationDb` |
| a module a sibling script imports and opens an `eui_window` with | the EUI widget catalogue (`button`, `row`, `canvas`…) |
| a spec (`tests/`, `*_spec.sl`) | the test DSL (`describe`, `test`, `expect`…) |

A file of `app/helpers/` does **not** get the view-only helpers
(`datetime_format`, `substring`, `t`, `paginate`…): a helper runs in the
application's environment, and calling one of them there is a 500 ("Cannot
call non-function value"), so `soli check` reports it. Use the methods
(`DateTime.from_unix(ts).format("%Y")`, `text.substring(0, 3)`).

### Calls, mutations and strict control flow

For a known source signature, positional and named arguments use the same declared types. Labels can skip defaults. Unknown labels and missing required arguments report `E0405`. Strict mode also rejects duplicate bindings. Dynamic calls still rely on runtime binding.

Declared arrays check `push`, `insert`, `unshift` and `concat`. Use positional arguments for array mutations. `push` takes one value and `insert` takes an index and at least one value. The element type also applies to `<<`, `+`, `+=` and spreads in typed array literals. Declared hashes check keys and values on indexed writes. Direct local aliases retain these checks. Inferred literals remain flexible. Passing a value through `Any` or an untyped function can lose the contract.

Strict mode checks both results of a final `if` or `unless`. A missing branch yields nil. Guard a nullable local before accessing it, for example with `return "" if s.nil?`. A nullable call result needs the same check. Safe navigation such as `s&.upcase` can still yield nil. Use a nullable return type or provide a fallback. A guard like `s != nil && s.upcase == "A"` protects the right operand. Reassigning the variable on any continuing path invalidates that guard.

A negated nil test reverses which branch is safe. For example, `!s.nil? && s.upcase == "A"` checks the value before calling `upcase`. With `||` instead, the call can run on nil and strict mode reports `E0406`.

For an `Int[]`, `a[0] += "x"` would store a string and is rejected. Concatenating literal arrays into a typed slot checks every part. Untyped literals remain dynamic.

After `let a = f()` where `f` returns `String?`, guard `a` before using it. In `if a != nil && a.length > 0`, the body can use `a` safely.

With `let cb = accept`, a call like `cb(n: "oops")` is checked against the declared type of `accept`’s parameter `n`. Rebinding the alias changes which labels are accepted.

### Collection types and writes

An array inferred from `let a = [1]` allows `a[0] = "text"`. Use an explicit `Int[]` to constrain future writes. Indices must still be integers.

For `let rows: Int[][] = [[1]]`, assigning `rows[0] = [2, "x"]` raises `E0401`. The same check applies when an array is stored under a typed hash key.

For `const A: Int[] = [1]`, the checker rejects a string in the initializer, in `A.push("x")` or in an indexed write. An unannotated constant bound to an existing typed collection preserves that contract.

For `Int[]?`, the collection may be nil. Every item must still be an integer. To allow nil items use `Array<Int?>`.

### Conditional values and local variables

Both alternatives in `let xs: Int[] = flag ? [1] : [2, "x"]` must satisfy `Int[]`. A guard such as `x != nil ? x : 0` still narrows a nullable value inside its branch.

In `let count: Int = value ?? 0`, a nil left operand selects zero. A string on the left still fails the type check.

Inside a method, a fresh local such as `field = params["field"] ?? "name"` takes its type from the expression. Explicitly annotated variables retain their declared type.

### Reading type mismatches

For `[[1], [2]].union([1])`, the diagnostic compares `Int[][]` with `Int[]` and points to the argument. Mixed literals are checked entry by entry.

An initializer such as `let xs: Array<Int> = ["a"]` reports `expected Int[], found String[]`. A mixed initializer still points to the incompatible element.

Strict mode can prove some literal lookup failures. For example, an immediate read of `labels[3]` after `let labels: String[] = ["a"]` reports `E0502`. If a function only returns `row["cost"]` as a non-nullable value, passing a literal hash with only a price key reports `E0406`. Dynamic keys, later mutations and arbitrary control flow still need runtime checks.

### What it does not report

`soli check` is a gate you can trust only if it does not cry wolf, so code that
runs is not refused for being Soli:

- **Any value is a condition.** `if hash`, `while node`, `flag ? a : b` are
  truthiness tests (`false` and `nil` are falsy), whatever the type.
- **A local holds whatever was last put in it.** Reassigning an unannotated
  local with another type widens it — `total = 0` then `total = total * 1.5`
  makes it a `Float`, a String later given a Hash becomes `Any` — instead of an
  error. A binding whose type you wrote down still refuses: `let x: Int = 1`
  then `x = "s"`, or a typed parameter, is a mismatch. So is a bare
  `helper = 5` where `helper` is a `def` of the same file, or a builtin at the
  top level: both engines rebind the function rather than make a local, so
  the next `helper()` fails. Rename the local, or write `let helper = 5` to
  shadow it. Inside a function, a builtin's name is an ordinary local.
- **`T?` takes `nil`.** `def f(x: Int?)` accepts `f(nil)` and `f(2)`, and
  `x = nil` or `return nil` into an `Int?` slot is fine. Standard mode permits reads as `T`. Strict mode checks direct uses as described above.
- **A union takes any of its members.** `def f(x: Int | String)` accepts
  `f(1)` and `f("a")`, refuses `f(1.5)`; a union *value* goes only where every
  member fits (`let n: Int = int_or_string` is refused). A value read from a
  union is `Any` until the checker narrows, so its methods are not checked.
- **One mistake does not hide the rest.** Each statement of a `def`, a method,
  a block or a `describe` body is checked even after an earlier one failed, so
  every error of a file is reported — and a name the failing line would have
  bound (`x = broken(…)`) does not then read as undefined on every later line.

The in-repo corpus — the docs site, `examples/`, and what `soli new`,
`soli new --eui`, `soli generate auth` (with and without `--passkeys`) and
`soli generate scaffold` write — checks with **zero** errors, and a test keeps
it there (`tests/check_corpus_test.rs`, a ratchet that may only go down).

### Paths and diagnostics

Passing both a directory and an individual file under it produces one set of diagnostics. The first path encountered determines how that file is displayed.

When a source cannot be read as UTF-8, `soli check --format json` includes an `io/error` diagnostic for that path. The checker continues with the remaining files and exits 1.

When a file ends after an opening parenthesis or bracket, `soli check` reports the missing expression at EOF.

When piping text or JSON diagnostics to another process, read the complete output. If the reader closes early and a write fails, `soli check` returns 1.

### Checking the Soli repository

The repository’s `scripts/check-examples.sh` checks the syntax of shipped examples, including paths containing whitespace.

The example check exits 1 on syntax errors and 2 when no file was checked or the checker could not run. Type errors alone do not fail this syntax check.

The repository’s `bench/engine-parity/checkscan.sh` compares type checking with runtime arity. Exit 2 means the scan could not run correctly.

A known invalid argument label stops execution before a surrounding `try` runs. The parity suite uses `--no-type-check` to exercise the runtime error path separately.

A corpus supplied on standard input to the engine comparison scripts may end directly after its final expression.

Set `SOLI` to the path of a single binary when running the comparison scripts. Paths containing spaces are supported.

## Editor integration

The VS Code / Cursor extension starts `soli lsp`: real-time linting (the
path-aware rules included), hover documentation, autocomplete,
go-to-definition, find-references. When the server cannot run, it falls back
to `soli lint` on open and save.

```bash
cd editors/vscode
npm ci && npm run package    # then install soli-language.vsix
```

| Setting | Default |
|---|---|
| `soli.lsp.enabled` | `true` |
| `soli.lsp.path` | `""` (`PATH`, then `~/.local/bin`, `~/.cargo/bin`, `/usr/local/bin`) |
| `soli.lint.enable` | `true` (fallback only) |
| `soli.lint.onSave` | `true` (fallback only) |

For an editor that takes an LSP server directly:

```lua
require('lspconfig').soli.setup({
  cmd = {"soli", "lsp"},
  filetypes = {"soli"},
  root_dir = lspconfig.util.root_pattern("soli.toml", ".git"),
})
```

## See also

- [`editor-integration.md`](editor-integration.md) — full editor setup
- [`formatting.md`](formatting.md) — `soli fmt`
- Rendered page: `/docs/development-tools/linting`

## Quality checks for a project

Run `soli quality` at the project root. It checks types without views, service
contracts, domain dependencies, duplicate code and complexity in `app/`
(or `src/` when there is no `app/`). It exits with status 1 on a violation.
Use `soli quality --ci` to also run browser tests and any configured HTTP budget.

### Service contracts

```soli
struct OrderLine
  quantity: Int
  tags: String[] = []
end

struct CreateOrder
  customer_id: String
  primary: OrderLine
  lines: Array<OrderLine>
  extras: Hash<String, OrderLine>?
end

order = CreateOrder.from_json('{"customer_id":"C1","primary":{"quantity":2},"lines":[]}')
print(order.primary.quantity)
print(JSON.stringify(order))
print(JSON.stringify(CreateOrder.schema()))
```

A struct is a frozen value object. Use String, Bool, Int, Float or another struct.
Float also accepts integers. A trailing `?` permits null and omission.
`new`, `from_json` and `with` accept nested objects, apply defaults and reject
unknown fields. Errors identify the failing field, such as `CreateOrder.lines[1].quantity`.

A refused payload is a `DomainError`. When an action does not catch it, the
request answers **422** for a wrong, missing or unknown field, and **400**
(`MalformedJson`) for a text that is not JSON. `e.details["field"]` names the field.
A misspelled named argument, as in `OrderLine.new(quantty: 1)`, is an error of the
program and stays a 500.

Use `Array<T>` or `T[]` for lists and `Hash<String, T>` for maps. Bare `Array`
and `Hash` accept JSON values. Collections are copied on input and read.
Validation stops at 32 levels to guard against cycles.

`schema()` returns an OpenAPI 3.1 schema. Register each referenced struct under
`components.schemas`, for example `OrderLine.schema()` under `OrderLine`.

Run `soli quality --baseline` to write `soli-contracts.json`. Review and commit
this file. Subsequent quality checks flag removals and any change to field names,
types or required status, including optional additions to an existing contract.
New contracts are allowed. Default values themselves are outside the comparison.

#### Constrained fields

A field can say which values it takes. Write the constraint in parentheses, against the type. The names are those of a model's `validates`.

```soli
struct CreateOrder
  month: Int(1..12)
  quantity: Int(min: 1) = 1
  discount: Float(0...1)?
  currency: String(one_of: ["EUR", "USD"]) = "EUR"
  reference: String(format: r"^[A-Z]{3}-\d+$")
  note: String(max_length: 200)?
  tags: Array<String(min_length: 2)>(max_length: 5) = []
end

CreateOrder.new(month: 13, reference: "ABC-1")
# CreateOrder: CreateOrder.month must be between 1 and 12
```

| Type | Constraints | In the schema |
|---|---|---|
| Int, Float | a range, `min`, `max`, `one_of` | `minimum`, `maximum`, `exclusiveMaximum`, `enum` |
| String | `min_length`, `max_length`, `one_of`, `format` | `minLength`, `maxLength`, `enum`, `pattern` |
| Lists | `min_length`, `max_length` | `minItems`, `maxItems` |

- `1..12` includes both ends and `0...1` leaves the last one out. For a single bound, write `min:` or `max:`.
- `format` is a regular expression, searched anywhere in the text: start it with `^` and end it with `$` to match the whole. Lengths count characters.
- The `?` goes last: `Int(1..12)?`. A constraint also applies to the items of a list or the values of a map, as in `Hash<String, Int(min: 0)>`.
- The values are literals. A default that breaks its own constraint, or bounds that no value can meet, are errors when the file is read.

`new`, `from_json` and `with` check them. The message names the field and what is expected, never the value received. `schema()` and the OpenAPI documents publish each constraint, `soli openapi --typescript` turns `one_of` into a union of its values, and `soli quality` reports a constraint that changed.

A constraint is read in the fields of a `struct` only, not in a class, a parameter or a variable. A rule that involves two fields does not fit in one: check it in a [`ValueObject`](soli-language.md#value-objects) with an `invariant`.

### Domain and code checks

```toml
[contexts]
Orders = ["Billing:events"]
Billing = []

[architecture]
strict = true
allow_cycles = false

[quality]
min_duplicate_statements = 6
max_complexity = 15
browser_path = "tests/browser"
browsers = ["chromium"]
```

- `soli lint --architecture` enforces the context map. Strict mode requires
  an entry for each top-level module. Outside modules the map does not apply.
- `soli graph --domains` prints JSON edges from qualified names and strings
  naming known classes. `soli lint --cycles` checks these edges even when
  `allow_cycles` disables the cycle check in quality and architecture runs.
- `soli lint --duplicates` compares whole function and method bodies and runs of
  consecutive statements. It normalizes local and parameter names in the syntax
  tree, keeping literals and member names. The default minimum is six statements.
- `soli lint --complexity` starts each function or method at one and adds one
  for each if, unless, case, while, for and try. The default limit is 15.

### Auditing smaller duplicates

For an occasional audit, try four statements. The override applies only to
this invocation. The default for normal checks and CI remains six.

```bash
soli lint --duplicates --min-statements 4
soli lint --duplicates --min-body-statements 2
```

The first command sets both thresholds. The second looks for short whole
functions while keeping the configured threshold for consecutive blocks.
Counts for whole bodies include nested statements. Block length counts
consecutive statements at the top level of the function. Review matches
before extracting shared logic. Identical initial values can serve different purposes.

For persistent settings, use `soli.toml`. When a helper and a model must
implement the same logic in separate namespaces, declare the exact pair.

```toml
[quality]
min_duplicate_statements = 6
min_duplicate_body_statements = 4
mirrored_functions = [
  ["app/helpers/text.sl#fold", "app/models/text.sl#Text.fold"]
]
```

Omit `min_duplicate_body_statements` to inherit the block threshold.
Use a project-relative path, a hash sign and the function name or qualified
method name. Both definitions must exist and match in parameter count and
normalized body, even below the threshold. A change to one copy fails
`soli lint --duplicates` and `soli quality`. A third copy remains subject to
ordinary duplicate checks.

### Browser tests in CI

Prepare the project's test database and `.env.test` as for `soli test`.
The CI command requires a nonempty browser directory containing `*_spec.sl`.
For each configured browser it runs the equivalent of

```bash
soli test tests/browser --browser=chromium --strict --max-pending 0 --require-assertions --no-coverage --reporter=html
```

Missing tests, pending tests, failures and tests without assertions fail the job.
Playwright, Firefox and WebKit use the optional [browser backend](/docs/testing-browser).
Run ordinary unit tests separately.

### HTTP budgets

Start a dedicated local server on a fixed dataset. Set limits from repeated
measurements on the same runner. These values are examples for one endpoint.

```toml
[performance]
url = "http://127.0.0.1:5011/orders"
samples = 3000
max_p95_ms = 150
max_p99_ms = 400
max_rss_mb = 256
max_cpu_percent = 80
max_regression_percent = 10
# max_queries = 15
```

`soli bench --baseline` writes `soli-bench.json`. Use `soli bench --check`
or `soli quality --ci` to enforce limits. Only the relative p95 and p99 limits
need a baseline, with the same URL and sample count. One warm-up GET precedes
1–10000 sequential GETs (default 100). Timings include the response body.
The probe accepts HTTP on IPv4 loopback, refuses redirects and fails on non-2xx
responses. Query limits require the test server's `x-soli-test-query-count`
header on every response.

For RSS or CPU limits, export `SOLI_BENCH_PID` with the Linux server PID.
RSS is the largest sample taken after a request, in MiB. CPU is the process
average over the run, with 100% representing one full core. Increase the sample
count if the run spans fewer than ten scheduler ticks. Child processes are excluded.
