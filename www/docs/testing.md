# Testing MVC Applications

Soli provides a comprehensive testing framework for MVC applications with BDD-style DSL, parallel execution, and coverage reporting.

## What a spec must prove

A spec is evidence that the code does the right thing **and refuses the wrong one**. A suite of
happy paths passes just as well against an app that accepts everything, lets anyone in and never
checks an id. For every behavior, write the cases that must fail next to the one that must succeed:

- **Invalid input** — missing, blank, wrong type, too long, out of range, a value already taken.
  Assert the refusal (`422`), *which* field it names, and that nothing was written.
- **Someone who may not do it** — a guest, another user's record, a role without the right.
  Assert `401`/`403`/the redirect, and that the data did not change.
- **Something that does not exist** — an unknown id answers `404`, not `500`.
- **Errors raised on purpose** — `assert_raises("fragment") do … end`: the error *and* its message.
- **Boundaries** — 0, 1, the limit and one past it, an empty list, the last page.
- **What a failure leaves behind** — after a refused create, update or payment, the count and the
  stored record are what they were before.

Assert the outcome, not only the status code. Coverage does not catch a missing refusal test: a
happy path executes the line of a `return … if invalid` guard without ever taking it. Before
calling a spec done, break the code it protects — drop the validation, the permission check — and
watch it fail.

```soli
describe("POST /posts") do
  before_each() do
    as_guest()
  end

  test("creates a post from valid data") do
    response = post("/posts", { "title": "Hello", "body": "World" })
    assert_eq(res_status(response), 302)
    assert_eq(Post.where({ "title": "Hello" }).count, 1)
  end

  test("refuses a post without a title, and writes nothing") do
    count_before = Post.count
    response = post("/posts", { "body": "World" })
    assert_eq(res_status(response), 422)
    # The form builder marks the field in error.
    assert_contains(res_body(response), "name=\"title\" class=\"field-error\"")
    assert_eq(Post.count, count_before)
  end
end

describe("GET /posts/:id") do
  test("answers 404 for an unknown id, not 500") do
    assert_eq(res_status(get("/posts/no-such-key")), 404)
  end
end

describe("POST /posts/:id/publish") do
  test("refuses a visitor, and leaves the post unpublished") do
    as_guest()
    post_record = Post.create({ "title": "Draft" })
    response = post("/posts/" + post_record._key + "/publish", {})
    assert_eq(res_status(response), 403)
    assert(!Post.find(post_record._key).published)
  end
end

describe("Post") do
  test("names the field a refused create is missing, and stores nothing") do
    post_record = Post.create({ "body": "World" })
    assert_eq(post_record._errors[0]["field"], "title")
    assert_null(post_record._key)
  end

  test("find raises on an unknown key") do
    message = assert_raises() do
      Post.find("no-such-key")
    end
    assert_contains(message, "no-such-key")
  end
end
```

The record is `post_record` because a local named `post` would replace the `post()` request
helper for the rest of the file. The controller spec reads the refused field from the page because
`assigns()` serialises a model the way `render_json` does, so `_errors` is not in it; check
`_errors` in a model spec. Apps created with `soli new` carry this checklist in `tests/CLAUDE.md`.

## Test Structure

Tests live in the `tests/` directory of your application:

```
myapp/
├── app/
│   ├── controllers/
│   ├── models/
│   └── views/
└── tests/
    ├── users_spec.sl
    ├── posts_spec.sl
    └── integration/
        └── api_spec.sl
```

Every spec file, whatever its name, starts with the app's `app/models`,
`policies`, `services`, `mailers`, `helpers`, `middleware`, `jobs` and
`subscribers` loaded — the directories `soli serve` loads — and with the
template system pointed at `app/views`, so a service a spec calls can render
and send its mailer's email. Job classes
get the same facade as in the server (`perform_later`, `perform_now`,
`perform_in`…), and `HTTP.*` calls block as they do in a request, so a `try`
or `rescue` around one catches its failure.

## Test DSL

### Basic Test Structure

```soli
describe("UsersController", fn()
  test("creates a new user", fn()
    # Test code here
    expect(true).to_be(true)
  end)
  
  context("when valid", fn()
    test("returns success", fn()
      # Nested context
    end)
  end)
end)
```

### Available Functions

| Function | Purpose |
|----------|---------|
| `describe(name, fn)` | Group related tests |
| `context(name, fn)` | Group tests with conditions |
| `test(name, fn)` | Define a test case |
| `it(name, fn)` | Alias for test |
| `specify(name, fn)` | Alias for test |
| `before_each(fn)` | Setup before each test |
| `after_each(fn)` | Teardown after each test |
| `before_all(fn)` | Setup before all tests |
| `after_all(fn)` | Teardown after all tests |
| `pending(reason?)` / `skip(reason?)` | Stop a test and count it as pending — not a failure |

Write hooks and `assert_raises` with parentheses before `do`: `before_each() do … end`.
A bare `before_each do` does not parse.

### Hooks

- **Nested suites inherit hooks.** Every enclosing `before_each` runs, outermost
  first; `after_each` hooks run innermost first. One hook of each kind per `describe`.
- **A raising hook fails the test, it is never swallowed.** A `before_each` that raises
  fails the test with `before_each: <error>` and the body does not run. A raising
  `after_each` fails the test (`after_each: …`). Teardown hooks always run.
- A raising `before_all` fails the suite — `<suite> (before_all, N test(s) not run)` —
  without running its tests; a raising `after_all` is reported as a failure.
- `skip("why")` or `pending("why")` in a `before_each` marks each test pending: this is
  how a suite skips itself (see [Specs that need a service](#specs-that-need-a-service)).

```soli
cart = []                      # shared state lives at the top level

describe("Cart") do
  before_each() do
    cart = ["book"]
  end

  describe("with a gift") do
    before_each() do           # runs after the outer one
      cart.push("wrapping")
    end

    test("holds both items") do
      assert_eq(cart, ["book", "wrapping"])
    end
  end

  test("starts with the book only") do
    assert_eq(cart, ["book"])
  end
end
```

### How the runner reads a spec

The runner reads the spec tree from the file **without running the `describe`
bodies**. So a variable assigned in a `describe` body never reaches its tests — only
top-level assignments and `def`s do; put shared state at the top level and (re)assign
it in a `before_each`. Whatever the runner cannot register fails the file, one line
per problem, rather than being silently dropped:

```
posts_spec.sl                                  0 ✗
┌─ 2 spec declaration problem(s):
- line 5: `describe` inside an `if`, loop or `try` is never registered
- line 17: a `describe` body is never executed, so this statement never runs
```

- a `describe`/`context`/`test`/`it`/`specify` inside a top-level `if`, `unless`, loop
  or `try` — the old `if db_available … describe(…) … end` guard ran nothing;
- a `test` outside any `describe`;
- any statement in a `describe` body other than `test`/`it`/`specify`,
  `describe`/`context`, the four hooks and `viewport` (`url = "/posts"` there never ran);
- a suite or test name that is not a string literal (interpolated or computed);
- a second `before_each` (or other hook) in the same `describe`.

### Expectations

```soli
expect(value).to_equal(expected);
expect(value).to_be(expected);
expect(value).to_not_equal(other);
expect(value).to_be_null();
expect(value).to_not_be_null();
expect(value).to_be_greater_than(10);     # an Int and a Float compare mixed
expect(value).to_be_less_than(100);
expect(value).to_contain("substring");
expect(value).to_match("Saved");          # substring check, NOT a regex
expect(hash).to_have_key("name");
expect(json_string).to_be_valid_json();
```

For a regex use `assert_match(string, pattern)`.

### Assertions

`assert_eq`, `assert_null`, `assert_match` and the rest are builtins — see
[Testing Assertions](testing-assertions.md). A failure shows the values
(`expected 3, got 2`), and every `assert_*` takes an optional trailing message
prefixed to it: `assert_eq(count, 3, "the cart size")` fails with
`the cart size: expected 3, got 2`.

`assert_raises` checks that a block raises, and returns the error message:

```soli
message = assert_raises("out of stock") do
  cart.add(sold_out_item)
end
assert_contains(message, sold_out_item.sku)
```

## HTTP Integration Testing

### Making Requests

```soli
describe("Users API", fn()
  test("GET /users returns list", fn()
    response = TestHTTP.get("/users")
    expect(response.status).to_equal(200)
    expect(response.body).to_contain("users")
  end)
  
  test("POST /users creates user", fn()
    response = TestHTTP.post("/users", hash(
      "email": "test@example.com",
      "name": "Test User"
    ))
    expect(response.status).to_equal(201)
  end)
  
  test("PUT /users/:id updates user", fn()
    response = TestHTTP.put("/users/1", hash("name": "Updated"))
    expect(response.status).to_equal(200)
  end)
  
  test("DELETE /users/:id removes user", fn()
    response = TestHTTP.delete("/users/1")
    expect(response.status).to_equal(204)
  end)
end)
```

### Request Options

```soli
TestHTTP.get("/users");
TestHTTP.get("/users", query: hash("page": "2"));
TestHTTP.post("/users", payload);
TestHTTP.post("/users", payload, headers: hash("Content-Type": "application/json"));
TestHTTP.put("/users/1", payload);
TestHTTP.patch("/users/1", payload);
TestHTTP.delete("/users/1");
```

## Controller Testing

### Direct Calls

A class-based action is tested through the spec client (`get`, `post`…,
above): it runs in the test server, with routing, filters and the view. What
is a plain function can be called directly. `soli test` loads the app's
helpers, middleware, models, services, jobs, mailers, policies and controllers
before each spec, so a helper, a middleware, a function-style action or an EUI
handler and view are callable as they are:

```soli
describe("authenticate middleware") do
  test("passes a request with an API key on") do
    req = {"headers": {"x-api-key": "secret"}}
    assert_eq(authenticate(req), req)
  end
end

describe("counter component") do
  test("the handler steps the count") do
    assert_eq(counter({"event": "increment", "state": {"count": 1}}), {"count": 2})
  end
end
```

A controller file with a top-level `def` named like a request function of the
spec client (`get`, `post`, `put`, `patch`, `delete`, `head`, `options`,
`request`) or another test-DSL function is not loaded: it would replace that
function in every spec. Test it through HTTP.

## Database Testing

### Transaction Rollback

The test runner **keeps** its worker databases between runs and empties them: every
collection is truncated, except `_migrations`. Set `SOLI_TEST_DROP_DB=1` to drop them when
the suite finishes instead — the next run then rebuilds the schema from nothing, which grows
with the collection count. Databases left behind by a run with a wider `--jobs` are swept
at the start of the next run either way. `SOLI_TEST_FRESH_DB=1` drops and recreates them at
the start of a run.

Within a run, a worker's database keeps the rows of every spec file the worker ran before:
it is emptied at the start and at the end of the suite, not between files. A page that lists
"everything" therefore grows as the suite goes on, and a spec that passes alone can render a
page a hundred times its size in the full suite. `SOLI_TEST_TRUNCATE_EACH_FILE=1` empties the
worker's database after each spec file (the collections that hold rows, `_migrations`
excepted), so every file starts from the same empty schema. It costs a truncation per file
(one app's 447-file suite: 117 s → 147 s) and fails the specs that relied on another file's
rows, which is what it is for: a spec that needs a record creates it.

The base test database has the app's schema: before the first spec, `soli test` applies
the **pending** migrations of `db/migrations` to it and truncates any rows they seed, so
every collection exists before the first spec runs. The first run (or the first after a drop)
applies all of them; later runs apply only the new ones, usually none. When migrations
fail on a kept database — one whose `_migrations` rows an older runner emptied, or a
migration edited after it ran — the runner drops it and migrates it from nothing once. A
failed migration on a fresh database is reported and the run continues; collections are then
created on first write, as before. Because the migrations
also create the app's indexes, a spec that inserts a duplicate value into a uniquely indexed
field fails as it would in production — give such fixtures distinct values. Every other worker
database gets the base database's collections and indexes, so a spec sees the same schema
whichever worker runs it.

`SOLI_TEST_SOLIDB_HOST` sends test runs to a SoliDB of their own, overriding the
`SOLIDB_HOST` from `.env.test` for the runner and its test servers. Set it in the shell on a
workstation whose `localhost:6745` is the dev instance every `soli serve --dev` shares —
a suite that creates, truncates and drops databases there runs at its pace, not yours. CI
leaves it unset and keeps `.env.test`.

```bash
SOLI_TEST_SOLIDB_HOST=http://localhost:6746 soli test
```

For **per-example** isolation inside a spec, wrap DB writes in `with_transaction` — it begins a SolidB transaction, runs your block, then **always rolls back** (even when the block succeeds):

```soli
describe("User model") do
  test("creates user") do
    Factory.define("user", {"email": "tx@test.com", "name": "Test"})
    Factory.bind("user", User)

    with_transaction(fn() {
      user = Factory.insert("user")
      assert(user._key.present?)
      assert_eq(user.name, "Test")
    })
    # Rolled back — nothing persisted
    assert_eq(User.count, 0)
  end
end
```

A query inside the block (`User.count`, `User.all`, `find`) sees the block's
own inserts on SoliDB 2.10.2 and later: `User.count` there is `1`. On an
older SoliDB it reads committed data and is still `0`, so assert on the
records the block creates when the suite has to run on both.

Unlike `Model.transaction { }`, which commits on success, `with_transaction` is test-only and never commits.

### Specs that need a service

Call `requires_solidb()` or `requires_solikv()` from a `before_each`. When the service
does not answer, each test is skipped (`needs SoliDB: …`) and counted as pending, rather
than failing on a connection error:

```soli
describe("PriceCache") do
  before_each() do
    requires_solikv()
  end

  test("keeps a price") do
    PriceCache.store("SKU-1", 1200)
    assert_eq(PriceCache.fetch("SKU-1"), 1200)
  end
end
```

- SoliDB is probed with a health check of the models' `SOLIDB_HOST`; SoliKV with a
  `PING` to `SOLIKV_RESP_HOST` / `SOLIKV_RESP_PORT`.
- `solidb_available?()` / `solikv_available?()` return the same answer as a Bool.
- Under `SOLI_REQUIRE_DB=1` — what CI should set — the skip becomes a failure
  (`SOLI_REQUIRE_DB=1 but this test needs SoliKV: …`), so a misconfigured CI cannot
  pass by skipping. A test database the runner cannot reset or empty fails the run
  there too.

This replaces probing with `Model.create` in a top-level `try` and `return`-ing early
from each test, which made tests pass while testing nothing.

### Time Travel

Pin `datetime_now()`, `DateTime.now`, `DateTime.utc` and `time_ago` for cron, TTL, and expiration specs:

```soli
freeze_time(1_700_000_000)          # int timestamp
travel_to("2024-06-15")             # alias — parses date strings too
assert_eq(datetime_now(), 1_715_212_800)
unfreeze_time()                     # also cleared automatically before each test
```

### Factory Pattern

`#{n}` in a template string becomes a per-factory counter on each create — inside a
**raw string** only (`r"…"`). In a normal string Soli interpolates `#{n}` itself first
and fails with `Undefined variable 'n'`.

```soli
# Static template
Factory.define("user", {
  "email": r"user#{n}@example.com",
  "name": "Test User"
})

# Callable template (fresh data every create)
Factory.define("post", fn() {
  {"title": "Post #{Factory.sequence("post")}"}
})

# Build hashes (no DB)
user = Factory.create("user")
post = Factory.create_with("post", {"title": "Custom Title"})
users = Factory.create_list("user", 5)

# Persist through a model
Factory.bind("user", User)
persisted = Factory.insert("user")
```

## Parallel Execution

The default is **3 workers** when the app has `app/controllers` (request specs spend
their time waiting on test servers) and **1** otherwise, capped at the number of spec
files. `--jobs N` overrides it:

```bash
soli test                    # 3 workers with app/controllers, else 1
soli test --jobs=4           # 4 workers
soli test --jobs=1           # Sequential (debug)
```

## Filtering and Fail-Fast

```bash
soli test --filter "creates a post"   # only tests whose full name contains the text
soli test -n checkout                 # short form; matches describe names too
soli test --only "Posts › creates a post"   # exactly that test (or that suite), by its path
soli test --fail-fast                 # stop scheduling tests after the first failure
soli test --require-assertions        # fail any test that makes no assertion
soli test --strict                    # fail a run that passes without checking anything
soli test --max-pending 3             # fail when more than 3 tests did not run
soli test --engine vm                 # run the specs on the bytecode VM
soli test --watch                     # rerun the suite whenever a .sl / .slv file changes
soli test --profile                   # sample the specs; hottest functions on stderr
```

`--filter` matches case-insensitively against the full description: the enclosing
`describe` names followed by the test name, space-joined (`Posts creates a post`).
`--only` takes a path, the suites then the test joined by ` › `, and runs exactly that
test, or every test of the suite it names: `--filter "Paying"` also runs "Paying twice",
`--only "Paying"` does not. It may be given several times.
Files with no matching test still load, but run nothing. With `--fail-fast`, the
remaining tests and files are skipped once one test fails, so the report lists the
failure without a wall of follow-on noise. `--require-assertions` fails a test that
passes without asserting anything (`made no assertions`); without it the summary only
counts them (`3 tests made no assertions (--require-assertions fails them)`). A mock's
`assert_received` / `assert_not_received` count as assertions; a test with nothing to
check should call `skip("why")`. `--profile` samples the run and prints the hottest
functions when it ends, each spec file's top level as its own `<main> (file)` root, and
writes `soli-profile.folded` (or `--profile-out FILE`; a `.json` name gives speedscope) —
see [Debugging](debugging.md#profiling-scripts-and-tests). It cannot be combined with
`--watch`, and a request spec's controllers run in the test server, which is not profiled. `--watch` (`-w`) runs the suite, then polls `app/`, `config/`, `lib/`, `db/`, `tests/` and any path you passed, and reruns it in a fresh process on every change; the other flags are passed through. Both compose with `--jobs`, `--coverage`
and the rest.

## Strict Mode

A green run should prove something. `soli test --strict` fails a run that passes without
having checked anything:

| Passes by default | Under `--strict` |
|---|---|
| No test ran: no spec file, `--filter` matching nothing, every test skipped | the run fails (`No test ran`) |
| A `*_spec.sl` / `*_test.sl` file that declares no test | the file fails |
| A test that makes no assertion (as `--require-assertions`) | the test fails |
| `expect(total == 3)` with no matcher after it | the test fails |
| `assert_raises() do … end` satisfied by an unknown name or member, a typo most often | the test fails: name the error, `assert_raises("part of the message") do … end` |
| A request the application failed to answer (an error nothing rescued) | the request raises, with the application's error |

`soli new` turns it on in `soli.toml`; an older application adds it:

```toml
[test]
strict = true
```

`--strict` and `--no-strict` win over the file; `SOLI_TEST_STRICT=1` applies when the file
says nothing. A spec that expects the application to raise says so first:

```soli
test("a broken import answers 500") do
  allow_server_errors()
  response = get("/import")
  assert_eq(res_status(response), 500)
end
```

`allow_server_errors()` holds until the end of the test (call it in a `before_each` for a
suite). A 500 the application renders itself is an answer like another, and raises nothing.

Strict or not, a test that fails lists what the application raised while it ran, the summary
groups the tests that did not run by reason, and `--max-pending N` fails a run where more than
N did not run.

## Choosing the Engine

Use `--vm` for scripts or `--engine vm` for tests to select the default explicitly. The legacy `--tree` flag prints a warning and runs on the same VM.

Specs run on the bytecode VM, the engine `soli serve` uses in development and production: the
app's files, each spec file and the `before_each`, `test` and `after_each` blocks. The
tree-walking interpreter was removed in 3.2; `--engine tree` says so and runs on the VM.

```bash
soli test                             # the bytecode VM
soli test --strict --engine vm --known-failures tests/vm-known-failures.txt
```

A server started by `soli test` uses the VM too. An action that fails there answers its error,
as in production; under `--strict` the request raises in the spec, with that error.

`--known-failures FILE` lists the tests allowed to fail, one `file :: describe names test name`
a line, `#` for comments:

```
# issue 42
tests/models/order_spec.sl :: Order totals rounds half up
```

They count as not run. The list only shrinks: a listed test that passes, or that its file no
longer has, fails the run until the line is removed. A failing test prints its line. The flag
replaces nothing in an application whose suite is green.

## Coverage Reporting

Use a finite percentage between 0 and 100 inclusive for `--coverage-min`. Both `--coverage-min 82.5` and `--coverage-min=82.5` are accepted. Invalid values exit with status 64.

A minimum requires coverage collection. If the last coverage switch is `--no-coverage`, adding `--coverage-min` exits with status 64 regardless of option order.

The test runner excludes the project’s own `tests/` directory. A checkout such as `tests/my-app/` still measures `my-app/app/`.

The `summary` in `coverage/coverage.json` includes `test_count`, `passed_count`, `failed_count` and `pending_count`, matching the test runner.

Paths containing characters such as `&` and double quotes remain readable by XML tools in `coverage/cobertura.xml`.

Read XML files at `coverage/packages/package/classes/class`. Each class contains an empty method list and line hit counts.

The XML root totals cover all files. Each package rate divides covered lines or branches by the corresponding total in that directory.

Open `coverage/index.html` to navigate to a source file by path. Page numbers under `coverage/src/` are specific to the current run.

If coverage falls below the requested minimum or the reporter cannot write a file, the runner cleans up its workers and exits with status 1. Failed runs retain test server logs.

The comparison uses the unrounded percentage. For example, covering two of three lines falls short of `--coverage-min=66.7` even though the summary rounds the result to 66.7%.

Coverage is **on by default** — every `soli test` prints the console report.
`--no-coverage` turns it off for a faster loop.

```bash
soli test --no-coverage              # Skip coverage
soli test --coverage                 # Generate coverage
soli test --coverage=html            # HTML report
soli test --coverage=json            # JSON for CI
soli test --coverage=xml              # Cobertura XML
soli test --coverage-min=90          # Exit 1 below 90% (without it, no verdict)
```

### Coverage Features

- **Tests excluded**: The `tests/` directory is automatically excluded from coverage reports
- **Relative paths**: Coverage reports display relative paths for easier reading
- **Global tracker**: HTTP request coverage tracking via global coverage tracker for test server

### Coverage Output

```
Coverage: 87.5% (1250/1428 lines) ✓

src/controllers/users.sl     ▓▓▓▓▓▓▓▓▓▓▓▓▓▓░░░░░░░░  94.2%
src/models/user.sl           ▓▓▓▓▓▓▓▓▓▓▓▓▓░░░░░░░░  91.1%
src/controllers/posts.sl     ▓▓▓▓▓▓░░░░░░░░░░░░░░░  78.5%
```

### Route coverage

When the specs call the app (`get("/posts")`, `post(...)`), the report also
says what share of the app's routes they reached, and names the ones they did
not — the first ten, every one with `--show-uncovered`:

```
Route coverage: 87.6% (438/500 routes reached by e2e specs)
  Not reached:
    GET /pricing        pages#pricing
    GET /help/:slug     pages#help_article
    … and 60 more (--show-uncovered lists them all)
```

A route counts as reached when a request matched it, whatever it answered (a
404 from `Post.find` or a redirect to sign-in still reached it). A route is a
pattern: `GET /posts/:id` is reached by `get("/posts/42")`.

### What a new app starts with

`soli new` writes specs for the code it generates — the home controller, the
application helper and the sample `authenticate` middleware (and, with
`--eui`, the counter component) — and `soli generate scaffold` a controller
spec that creates its own records. A fresh app's first `soli test` covers 100%
of its lines, scaffolds included.

### Leaving a file out: `# coverage: off`

A line `# coverage: off` in a file's leading comment block (where a
middleware's `# order: N` sits) keeps the file out of the report — for code the
app carries but does not own. `soli new --eui` writes it above the widget
catalogue, which the framework tests:

```soli
# coverage: off — the EUI widget catalogue, tested by the framework.
```

Text may follow after a space or a dash; the directive counts only before the
first line of code.

## Complete Example

```soli
describe("UsersController", fn()
  before_each(fn()
    Factory.clear
    Database.clean_all()
  end)
  
  context("POST /users", fn()
    test("creates user with valid data", fn()
      response = TestHTTP.post("/users", hash(
        "email": "user@example.com",
        "name": "Test User"
      ))
      expect(response.status).to_equal(201)
      expect(response.body).to_contain("Test User")
    end)
    
    test("returns 422 with invalid email", fn()
      response = TestHTTP.post("/users", hash(
        "email": "invalid-email"
      ))
      expect(response.status).to_equal(422)
    end)
    
    test("returns 422 without email", fn()
      response = TestHTTP.post("/users", hash(
        "name": "Test"
      ))
      expect(response.status).to_equal(422)
    end)
  end)
  
  context("GET /users/:id", fn()
    test("shows user profile", fn()
      user = Factory.create("user")
      response = TestHTTP.get("/users/" + user.id)
      expect(response.status).to_equal(200)
      expect(response.body).to_contain(user.name)
    end)
    
    test("returns 404 for unknown user", fn()
      response = TestHTTP.get("/users/99999")
      expect(response.status).to_equal(404)
    end)
  end)
  
  context("DELETE /users/:id", fn()
    test("removes user", fn()
      user = Factory.create("user")
      response = TestHTTP.delete("/users/" + user.id)
      expect(response.status).to_equal(204)
      expect(User.find(user.id)).to_be_null()
    end)
  end)
end)
```

## Running Tests

```bash
# Run all tests
soli test

# Run specific file
soli test tests/users_spec.sl

# Run with coverage
soli test --coverage

# Sequential execution
soli test --jobs=1

# Reports in tmp/test-report/: html, markdown, junit, json
# (see testing-acceptance.md)
soli test --reporter=html,junit
```

### Password hashing under test

`soli test` sets `SOLI_ARGON2_FAST=1` for itself and for the servers it
starts. New password hashes are then made at 4 MiB and one pass instead of
the RFC 9106 default of 19 MiB and two — roughly 2 ms instead of 20.

A suite pays the full price twice per authenticated test: once creating the
fixture user, once verifying at login. On one real application — 1 013
logins and as many fixture users — that was 38 of the 106 seconds the run
took, and the average login went from 62 ms to 29 ms.

Two things keep this from reaching anything real:

- It changes **hashing only**. `Crypto.argon2_verify` reads the cost from the
  stored hash (Argon2 records `m`, `t` and `p` in the PHC string it returns),
  so a password hashed in production keeps its full cost however the variable
  is set, and one database may hold both kinds.
- Only `soli test` sets it. It is read once, and only `1` or `true` count —
  an empty `SOLI_ARGON2_FAST=` is off.

Never set it on a machine that stores real passwords: a hash made under it
carries its weakness for as long as it is stored.

### Running the CLI from a spec

`soli test` exports `SOLI_TEST_EXE`, the path of the binary running the
suite. A spec that runs a script through the CLI uses it rather than `soli`
from `PATH`, which may be missing or another version:

```soli
result = System.run_sync([getenv("SOLI_TEST_EXE"), "tmp/script.sl"])
assert_eq(result["stdout"], "done\n")
```

## Test Doubles: `Mock`

`Mock` is a hand-rolled double for the collaborator your code takes as an argument.
It is defined in the test environment only (`soli test`), so it never shadows an app
class in production.

```soli
test("charges through the gateway") do
  gateway = Mock.new("gateway", {
    "charge": fn(amount) { {"ok": true, "amount": amount} },
    "currency": "EUR"
  })

  result = Checkout.new(gateway).pay(1200)

  assert(result["ok"])
  gateway.assert_received("charge", [1200])
  gateway.assert_not_received("refund")
end
```

- Stubs are a hash of method name to a value, or to a lambda called with the arguments (up to four).
- `stub(name, value)` adds one later and returns the double.
- Every call is recorded: `calls`, `calls_to(name)`, `call_count(name)`, `received?(name)`, `reset_calls`.
- `assert_received(name)` / `assert_received(name, args)` and `assert_not_received(name)` throw a readable message on failure.
- A message with no stub throws (`gateway received unexpected message refund`), so a typo fails loudly.
- A bare `gateway.currency` calls the stub, as `gateway.currency()` does.

### Stubbing a real class

`Mock.stub_class` and `Mock.stub_instance` replace one method on a class other code
already references, for the rest of the current test:

```soli
test("checkout charges through the gateway") do
  charge = Mock.stub_class(Gateway, "charge", fn(amount) { {"ok": true} })

  assert(Checkout.new().pay(1200)["ok"])       # Checkout calls Gateway.charge(...)
  charge.assert_received("charge", [1200])

  Mock.stub_instance(User, "save", true)     # every User#save answers true
end
```

- The stub is a `Mock`, so it records calls and supports `assert_received`. The handler is a value or a lambda.
- It is undone automatically when the test ends (`Mock.unstub_all` does it early). A stub set in `before_all` lasts the whole `describe` (nested ones included) and is undone after its `after_all`; one set in a test or `before_each` ends with that test.
- Works on model finders (`Post.find`, `Post.all`) and instance methods, including native ones such as `save`. A stubbed `save` / `update` / `create` answers from the stub even when the model has callbacks; a spy on one still runs the callbacks. Only the stubbed method changes; the rest of the class is untouched.
- It patches the code that runs in the test process. A request spec's app runs in the test *server*, a separate process, so stub there with a dependency you pass in.
- Don't stub a name `Mock` itself defines (`stub`, `calls`, `received?`, ...).

#### RSpec-shaped chains and spies

```soli
Mock.allow(Gateway).to_receive("charge").and_return({"ok": true})
Mock.allow(Gateway).to_receive("charge").and_call(fn(amount) { {"ok": amount > 0} })
spy = Mock.allow(Gateway).to_receive("charge").and_call_original
Mock.allow_any_instance(User).to_receive("save").and_return(true)
```

`and_call_original` makes a **spy**: the call is recorded on the returned `Mock` and the
real method still runs, so `spy.assert_received("charge", [1200])` checks what happened
without changing it (`Mock.spy_class(Gateway, "charge")` / `Mock.spy_instance(...)` are the
same thing spelled directly). Every chain ends by returning the `Mock`. A stub matches any
arguments; there is no `with(...)` filter, so branch inside an `and_call` lambda when a
method must answer differently per argument.

For the database and HTTP use the sections below.

## Mock Database Queries

For integration tests that don't need a real database, use `Model.mock_query_result()` to intercept queries and return predefined data.

### Registering Mocks

```soli
describe("User queries", fn()
  before_each(fn()
    User.clear_mocks()
  end)
  
  after_each(fn()
    User.clear_mocks()
  end)
  
  test("finds user by id", fn()
    User.mock_query_result(
      "FOR doc IN users FILTER doc._key == @key RETURN doc",
      [
        {
          "_key": "123",
          "_id": "default:users/123",
          "name": "Alice",
          "email": "alice@example.com"
        }
      ]
    )
    
    user = User.find("123")
    expect(user.name).to_equal("Alice")
    expect(user.class_name).to_equal("User")
  end)
end)
```

### Mocking Include Queries

When testing relations with `includes()`, mock both the parent and related queries:

```soli
describe("Contact with organisation", fn()
  before_each(fn()
    Contact.clear_mocks()
    Organisation.clear_mocks()
  end)
  
  test("returns correct class for included relations", fn()
    # Mock Contact query
    Contact.mock_query_result(
      "FOR doc IN contacts RETURN doc",
      [
        {
          "_key": "c1",
          "_id": "default:contacts/c1",
          "name": "Bob",
          "organisation_id": "default:organisations/o1"
        }
      ]
    )
    
    # Mock Organisation query (for includes)
    Organisation.mock_query_result(
      "FOR doc IN organisations FILTER doc._key IN @keys RETURN doc",
      [
        {
          "_key": "o1",
          "_id": "default:organisations/o1",
          "name": "Acme Corp"
        }
      ]
    )
    
    contact = Contact.includes("organisation").first
    org = contact.organisation
    
    # Verify the relation has the correct class
    expect(org.class_name).to_equal("Organisation")
    expect(org.name).to_equal("Acme Corp")
  end)
end)
```

### How It Works

The mock system intercepts queries at the database layer before HTTP calls are made:

1. `Model.mock_query_result(query, results)` registers mock data for a specific AQL query
2. `Model.clear_mocks()` removes all registered mocks
3. Mocks are stored per-model using thread-local storage

### Mock Query Format

The query string should match the AQL being generated. You can find the exact query by:
- Looking at generated queries in tests
- Using logging to capture queries
- Inspecting the model's query builder output

```soli
# Common query patterns
User.mock_query_result("FOR doc IN users RETURN doc", [...])
User.mock_query_result("FOR doc IN users FILTER doc._key == @key RETURN doc", [...])
Post.mock_query_result("FOR doc IN posts SORT doc.created_at DESC LIMIT 10 RETURN doc", [...])
```

### Best Practices

```soli
describe("Model Integration Tests", fn()
  before_each(fn()
    # Clear mocks before each test to avoid cross-test contamination
    Model.clear_mocks()
  end)
  
  after_each(fn()
    # Ensure clean state
    Model.clear_mocks()
  end)
  
  test("specific scenario", fn()
    # Register only the mocks needed for this test
    Model.mock_query_result("FOR doc IN model RETURN doc", [...])
  end)
end)
```

## Mock HTTP Services

When the code under test calls **another** service — a payment API, an
OpenID provider, a webhook receiver — start the local mock server and script
what it answers:

```soli
let port = mock_http_server_start()
let base = "http://127.0.0.1:" + port.to_s

# Any method on this path answers 200 with this body. The query string is
# ignored; scripting the same path again replaces the answer.
mock_http_route("/idp/.well-known/openid-configuration", 200, json_stringify({
  "issuer": base + "/idp",
  "token_endpoint": base + "/idp/token",
  "jwks_uri": base + "/idp/keys"
}))
mock_http_route("/idp/token", 400, "{\"error\":\"invalid_grant\"}")

# ... drive the app ...

# What the app SENT is often the thing to prove.
let sent = mock_http_last_body("/idp/token")
assert(sent.includes?("code_verifier="))
```

- A fourth argument adds response headers: `mock_http_route("/idp/login",
  302, "", {"Location": "/home", "Set-Cookie": ["sid=1", "theme=dark"]})`. A
  String value sends one line, an Array one line per item — how to stand in
  for a server that sets two cookies.
- The body can be raw bytes: an Array of Ints 0–255 goes out byte for byte
  (an Int outside that range raises), so a spec can serve a PNG, a PDF or a
  Latin-1 page and check what `HTTP.get(url, {"response": "binary"})` reads:
  `mock_http_route("/files/logo.png", 200, slurp("spec/fixtures/logo.png",
  "binary"))`. A String body is sent as its UTF-8 bytes. Every answer carries
  `Content-Type: application/json`.
- The server is a real socket on `127.0.0.1`, so the app's **test server** —
  a separate process — reaches it exactly as it would reach the real service.
  Point the app at `base` through whatever configuration it reads.
- A path that was never scripted answers `200` with `{"ok":true}`.
- `mock_http_last_body(path)` returns the body of the last request on that
  path (up to 64 KiB), or `nil` if none arrived.
- Routes are shared by the whole spec file. Give each test its own path
  prefix so one test's answers never reply in another's place.
- Test-only: none of the three exists in a served app.

## Test Results

While the suite runs, each worker gets a row and the aggregate bar at the bottom
carries the running totals. A row names its spec by its path under the tested
directory, and a narrow terminal shortens the folders before the filename:

```
 W0  [████████░░░░░░] ⠇ models/users_spec                2.4s  6
 W1  [██████░░░░░░░░] ⠹ controllers/buildings/pages_spec 10.0s  4

[██████████░░░░░░░░░░░░░░░░░░░░] ⠇ 41/158 1 204 tests · 6 018 assertions
```

The three counters advance at different rates on purpose. `41/158` is **files**,
and only moves when one finishes. `tests` counts each `test(...)` block as it
ends, and `assertions` counts every assertion as it fires — both are live, so a
spec file that runs for twenty seconds visibly contributes while it is still
running rather than landing all at once at the end. A failing test is called out
in red on the bar as soon as it fails, before its file has finished:

```
[██████████░░░░░░░░░░░░░░░░░░░░] ⠇ 41/158 1 204 tests 2 failed · 6 018 assertions
```

The summary repeats the three, and says which unit each line counts:

```
❌
  156 files passed, 2 failed (158 total)
  1 204 tests, 2 failed
  6 018 assertions
  Time: 41.2s

Coverage: 87.5% (1250/1428 lines) ✓
```

Under a failing file, each failed test is listed with its error and, when the
error points into the spec, a code frame at the line that failed — the same
frame `soli run` draws, with the "did you mean" and the error code:

```
  math_spec.sl                                  3ms      1 ✗
  ┌─ 2 test failures
  │
  │  ✗ adds
  │     → expected 3, got 2 at 4:5
  │      --> tests/math_spec.sl:4:5
  │       |
  │     4 |     assert_eq(total, 3)
  │       |     ^^^^^^^^^
  │
  │  ✗ typo
  │     → Undefined variable 'y' (did you mean 'x'?) at 9:15 at 1:1
  │      --> tests/math_spec.sl:9:15
  │       |
  │     9 |     assert_eq(y, 2)
  │       |               ^
  │       |
  │       = help: did you mean 'x'?
  │       = note: error[E0301] undefined-variable — `soli explain E0301`
  └─
```

The failure text itself is unchanged; a test whose error lies in another file
(a model, a controller) keeps the text alone rather than a frame of the wrong
file.

What a spec prints — `print`, `println`, `puts`, at the top of the file or
inside a test — is listed under its file's row, passing or failing, once the
suite is done (printed live, it would tear through the workers' rows):

```
  users_spec.sl                                12ms      4 ✓
  │ user id: 42
  │ {"name": "Ada", "role": "admin"}
```

Each file's output stays with its file even under `--jobs`.

### Memory

The summary ends with the runner's peak memory and, when a spec file held 256 MB or more
while it ran, the heaviest of them:

```
  Time: 116.9s
  Memory: 1.0 GB peak (runner)
  Heaviest spec files (memory held at most while each ran):
    owners_controller_listing_spec.sl  800.1 MB
```

A file's figure is what its worker held above where it stood when the file started: the
app code loaded for it, its records, the response bodies it read. A request whose response
reaches 10 MB is listed under its file's row:

```
  owners_controller_listing_spec.sl            1.2s     14 ✓
  │ ⚠ GET /owners?council=no answered 388.2 MB
```

Such a response is usually a page that renders every row the suite left in the test
database, once per row of another list (a selector of every building in each owner's row).
The page is the bug, and it is one production would hit with enough data; the rows that
inflate it come from earlier files (see `SOLI_TEST_TRUNCATE_EACH_FILE` under Database
Testing).

A file that panics outright (rather than failing an assertion) loses its own
assertion count, so the summary reports what the per-file tally saw. The test
count has no second source — it is counted as each block ends, so the tests a
panicking file ran before it died are still there.
