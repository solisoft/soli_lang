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
soli test --affected         # Select specs from local Git changes
soli test --affected --base main  # Include commits on the current branch
soli test --affected --explain  # Show why each file runs
soli test --affected --dry-run --json  # Preview the selected files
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

Run `soli test --affected --no-coverage` from the application root for a quick local check. The runner looks at staged, unstaged and untracked changes. It includes changed specs and follows each changed source to HTTP requests and direct model references in test files. Each selected file runs once. Use `soli inspect tests --changed --json` to review the static references without executing tests.

For a branch or pull request, pass a Git reference available in the local checkout. Soli compares the common ancestor of that reference and `HEAD` with `HEAD`, then includes staged, unstaged and untracked changes. Commits unique to the target branch stay outside the comparison. A file selected several times runs once.

```bash
soli test --affected --base main --dry-run --explain --json
soli test --affected --base main --explain
soli inspect tests --changed --base main --json
```

The runner accepts `--base main` and `--base=main`. Use `origin/main` if that is the ref in your CI checkout. Soli does not fetch history. If the reference or common ancestor is unavailable, the runner keeps the full eligible suite with `missing_base`. This can happen in a shallow checkout. The inspection command reports an incomplete analysis in that case.

The preview includes the requested `base` and the resolved comparison commit in `revision`. Without `--base`, selection uses local changes and the comparison commit is normally `HEAD`. The revision can be null when Git cannot resolve it or when `--coverage-min` already requires the full suite.

Preview the selection before execution with `soli test --affected --dry-run --json`. This reads local files and Git status without loading `.env.test`, starting the app, connecting to a database or launching a browser. Use the same selection flags as the intended run, including `--browser` and `--coverage-min` when applicable. The preview cannot check whether runtime dependencies are available.

```bash
soli test --affected --dry-run --json | jq '{mode, fallback_reason, summary, test_files}'
soli test --affected --dry-run --explain --json | jq '{reasons, details}'
```

The version 1 document has `scope: "test_plan"` and `dry_run: true`. The sorted `test_files` are project-relative paths. In `affected` mode these are the matched files. In `full` mode these are all eligible files and `fallback_reason` explains why. The summary counts eligible files, selected files and skipped browser specs. With `--explain`, `reasons` maps each selected file to its evidence and `details` describes fallback conditions.

Exit 0 means the plan was computed, even for a fallback or empty selection. Check `summary.selected_files` before scheduling work. Missing test roots, unreadable directories and symbolic links in the discovered test tree produce an incomplete plan and exit 2. Invalid flag combinations exit 64. Use `--dry-run` with `--affected` and omit `--watch`, `--profile` and `--codegen`.

Add `--explain` to print the evidence on stderr while running the same tests. For example, changing a service used by a controller can produce this output.

```text
--affected selected 1 of 2 test files
  app/services/greeting.sl:1 (greeting) -> app/controllers/home_controller.sl:3 (HomeController#index) -> GET / -> tests/home_spec.sl:3 (literal_path)
```

Each route shows one shortest dependency chain from the changed file. The last location is the reference in the spec. The marker `literal_path` identifies a known request path, `inferred_path` a path inferred from variable segments, and `model_member` a direct model reference. `name_reference` marks a spec that writes a name declared in the changed file or in a file that depends on it, such as a service, a helper or a job class. `unresolved_path` marks a spec with a request whose path is not known before it runs (`get(post_path(post))`, `request(…)`): it is selected for every change that requests can reach. A modified spec is marked `changed spec`. Several chains may select the same file. If selection fails, the explanation identifies the blocking file or condition instead. Use `--explain` together with `--affected`.

The runner prints the selected file count or a reason for running the full suite on stderr. It keeps the full suite when Git is unavailable, the working tree is clean, a source has no matching spec, or the analysis is incomplete. Deletions, renames, configuration, middleware, test support files and unsupported changes also trigger a full run. Two more reasons concern the evidence itself:

- `incomplete_routes`: `config/routes.sl` declares routes the analysis cannot list (`resources`, `namespace`, `member`, `collection`, `uploads`, an import or a computed path), or the change reaches an `Action` class. Any change that requests can reach then runs the full suite.
- `test_support_file`: a test file that is not a spec, such as a shared helper, uses the changed code. The specs it serves are not known.

Browser specs still require `--browser`. A selection that includes a disabled browser spec falls back to all eligible tests.

Combine `--affected` with `--watch` to recalculate the selection on each run. Explicit paths, `--only` and `--filter` conflict with automatic selection. Coverage reports reflect the files run. An explicit `--coverage-min` keeps the full suite. Static references can miss dynamic calls, so keep a full test run in CI.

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

## Mutation testing

Use mutation testing to find behavior the suite misses. If a function checks `total >= 80`, a test with `total = 90` also passes when Soli changes the comparison to `total > 80`. Add a test with exactly 80 to catch the boundary change.

```bash
soli test --mutation --dry-run --json
soli test --mutation --changed --dry-run --json
soli test --mutation --changed --base origin/main --jobs 4 --suggest
soli test --mutation --file app/services/shipping.sl --suggest
soli test --mutation --verify-suggestions --jobs 4 --report html
soli test --mutation --export-suggestions --json
soli test --mutation --apply-suggestions --dry-run
soli test --mutation --apply-suggestions
soli test --mutation --verify-improvement --jobs 4 --json
soli test --mutation --apply-suggestions --verify-improvement
soli test --mutation --target-score 90 --json
soli test --mutation --target-score 90 --apply-suggestions --dry-run
soli test --mutation --optimize-suggestions --jobs 4 --json
soli test --mutation --budget 60s --jobs 4 --cache --json
soli test --mutation --resume --optimize-suggestions --budget 60s --json
soli test --mutation --target-score 90 --optimize-suggestions --apply-suggestions --dry-run
soli test --mutation --limit 50 --cache --min-score 80 --json
soli test --mutation --jobs 4 --report html
soli test --mutation --watch --changed --jobs 2 --dashboard --record
soli test --mutation --record
soli test --mutation --fail-on-regression --min-score 80 --json
soli test --mutation --baseline origin/main --fail-on-regression --report html
soli test --mutation --baseline origin/main --fail-on-new-survivors --explain --json
soli test --mutation --history --report html
```

Soli parses eligible `.sl` files in `app/` and `lib/`, excluding specs and test directories. It swaps equality and inequality, inclusive and exclusive comparisons, logical AND and OR, and boolean literals. `--file` restricts which source file changes. Each run still exercises the entire suite.

Use `--changed` to select operators and boolean literals on added or modified lines. Soli compares the current files with `HEAD`, including staged and unstaged edits and non-ignored untracked files. A staged edit undone in the working tree contributes no lines. New files are eligible in full, including before the first commit. Deleted lines and pure renames recognized by Git contribute no mutations. A change anywhere on a line makes all supported mutations on that line eligible.

For a pull request, use `--changed --base origin/main`. Git must have the target ref and enough history to find its common ancestor with `HEAD`. Soli compares against that ancestor, including branch commits and local edits. Combine with `--file` to narrow the selection further. JSON includes `changed: true` and the resolved `revision` (null before the first commit). The filter runs before candidate counting and selection. If no operators qualify, a preview exits 0 with zero candidates and an actual run exits 2 with `no_mutations`.

The default limit is 25 mutations in file and source order. Use a positive `--limit` to change it. Compare `selected` with `candidates` before using the score as a quality gate. Without `--apply-suggestions`, a preview with `--dry-run` lists the planned locations and replacements without running application code or starting SoliDB.

Use `--suggest` on an actual run to see a test idea for each survivor. For example, given `def eligible(n: Int)` with a single `return n >= 10`, Soli can suggest `assert_eq(eligible(10), true)`. For a condition inside a branch it suggests an input and leaves the expected outcome to you. Review examples against the intended behavior. They reflect the current implementation. By itself, `--suggest` only displays examples.

Use `--verify-suggestions` to include suggestions and run each generated assertion for a surviving mutation. Soli runs a single temporary spec on the original code, then repeats it with just the targeted mutation in a fresh copy. The project tests stay untouched. Each assertion can add two test runs, even with `--cache`. Use `--jobs` to limit concurrency. Run only trusted projects because these checks execute project code.

For a scored run, `verification` counts the outcomes. Each survivor has a `suggestion.verification.status` and an optional `reason`.

- `verified` means the spec passed on the original and failed on the mutation. Check that the expected value matches the intended behavior.
- `rejected` means the original failed or the mutation also passed.
- `inconclusive` means the comparison could not be completed, for example after a timeout.
- `skipped` means the suggestion has no executable assertion.

Verification leaves the mutation score and thresholds unchanged. Verification requires an actual run or an application preview. It is unavailable with `--history`.

Use `--export-suggestions` to run verification and save each distinct verified assertion as a separate test in one file under `tmp/soli_mutation_<hash>_spec.sl`. The terminal and HTML report show its path. JSON includes `suggestion_export.count` and `suggestion_export.path`. With no verified assertions, the count is zero, the path is null and Soli writes no spec. Earlier exports remain available.

The filename depends on the generated content. Repeated runs, including `--watch`, reuse identical output. If you edit that file, Soli preserves your changes and reports `suggestion_export_conflict` with exit code 2 on an attempt to write the same export. Move the reviewed file before repeating the export.

Review the expected values, then copy the tests you want into `tests/` and rerun `soli test --mutation`. Exporting alone leaves the suite and score unchanged. Each assertion was checked in isolation, so run your full suite after adoption to catch interactions.

**Preview and apply generated tests**

Run `soli test --mutation --apply-suggestions --dry-run` on a trusted checkout. This preview **executes project code and starts SoliDB**. Soli verifies each assertion, then runs the full strict suite with the generated file in a temporary project. Check the proposed path and source against the intended behavior. The preview leaves the checkout unchanged and rejects `--cache`, `--record` and `--report html`.

Remove `--dry-run` to regenerate the tests and repeat validation. Soli creates one new `tests/soli_mutation_<hash>_spec.sl` only when the original tests and all proposed tests pass together. It checks the project snapshot for changes before writing and refuses to replace existing files. It never reads a previous export. Apply and preview are incompatible with `--watch`, `--history` and `--export-suggestions`.

JSON includes `suggestion_apply.status` (`preview`, `applied` or `empty`), `count` and `path`. Preview includes `source`. An empty result creates no file. The score and quality gates describe the original suite, so a threshold failure can still return exit 1 after adding tests. Rerun `soli test --mutation` to measure the new score.

**Measure the improvement before writing tests**

Use `--verify-improvement` on a trusted project to measure the effect of the proposed tests without adding a file to `tests/`. Soli verifies assertions, checks the combined suite, then replays every selected mutation in fresh copies with the proposed tests. This adds one suite run per selected mutation after the combined check. The replay respects `--jobs` and bypasses the cache. With `--cache`, the original suite can reuse results.

The terminal and HTML report show both scores and the numbers of detections gained and lost. JSON reports `improvement.before`, `after`, `score_delta_pp`, `new_kills` and `new_survivors`. Compare each mutation's `status` with `with_suggestions`. The top-level score, thresholds and history still describe the original suite.

Combine with `--apply-suggestions` to require a measured improvement before writing. Add `--dry-run` to that pair to preview the file. The check uses these outcomes.

- `improved` means at least one new detection and no lost detections.
- `unchanged` or `regressed` blocks application and exits 1. Losing any detection counts as a regression, even if the score rises.
- `no_suggestions` skips the comparison and leaves the original exit code unchanged.
- `incomplete` leaves the proposed score null, prevents application and exits 2.

**Select verified assertions for a target score**

Use `--target-score 90` on a trusted project to select assertions and measure their effect without adding tests. The percentage accepts decimals from 0 to 100. The target covers the selected mutations, so check the scope and `--limit` first. For example, if the original suite detects 16 of 20 mutations, a 90% target requires two more detections.

Soli groups identical verified assertions, prioritizes those verified against more mutations and breaks ties in source order. It stops selecting once the groups cover the required number of additional detections or all verified groups have been used. It then runs the combined suite and replays all selected mutations as with `--verify-improvement`. This is a deterministic selection strategy. It can miss a smaller or better combination when assertions interact.

Add `--export-suggestions` to save the selected spec for review or `--apply-suggestions` to add it to the suite. Both require the measured score to reach the target without losing any existing detection. Preview adoption with `--apply-suggestions --dry-run`. The independent `--min-score` threshold still evaluates the original suite.

Read `target_score.percent`, `additional_kills_needed`, `assertions` and `status` in JSON. Each verified suggestion has a `selected_for_target` flag. Compare `score` with `improvement.after` for the measured change.

- `already_met` skips verification and creates no spec.
- `met` confirms the selected tests reached the target.
- `unmet` or `regressed` exits 1 and prevents export or application.
- `incomplete` exits 2 when the check cannot finish.

**Limit the time spent on a run**

Use `--budget 60s` or `--budget=2m` with a positive whole number and a unit (`ms`, `s`, `m` or `h`). One elapsed-time budget covers the entire pass, including the original suite, all workers, suggestion checks, Git baseline and optimization. Each `--watch` pass gets a fresh budget. The flag is unavailable with `--history` and plan-only `--dry-run`. You can use it with `--apply-suggestions --dry-run` because that preview executes tests.

At expiry, Soli stops scheduling tests, terminates active test commands and returns exit 2 with `reason: "budget_exhausted"`. This is a cooperative deadline. File operations, database cleanup and report generation can extend the observed runtime. Earlier per-suite timeouts still apply.

JSON includes `budget.limit_ms`, `elapsed_ms`, `exhausted`, `completed` and `pending`. Completed mutations retain their verdicts. Interrupted mutations are `inconclusive`, and those still waiting are `planned`. An unfinished original measurement has a null score. If time runs out later, the original score and completed checks remain available. During optimization the last fully verified combination stays in the report. An interrupted run cannot install or export an unfinished proposal. Use `--cache` on both runs to reuse completed local mutation verdicts on the same snapshot.

**Resume interrupted work**

For deterministic tests in a trusted checkout, include `--resume` from the first run. Repeat the command with the same selection after a budget expiry or Ctrl-C. You can change the time budget and worker count. Each invocation gets its own budget. For example, try these two passes.

```bash
soli test --mutation --resume --optimize-suggestions --budget 60s --jobs 2
soli test --mutation --resume --optimize-suggestions --budget 3m --jobs 4
```

Soli always reruns the original suite. The flag enables `--cache` for local mutations and adds a checkpoint for suggestion checks and proposal replays. Completed checks and conclusive replay verdicts are saved after each batch, including a batch stopped by the budget. A forced process kill can lose the current batch. Partial proposals run the combined suite again and retry unresolved mutations. Fully replayed proposals can be reused during optimization. Before installing a resumed proposal, Soli runs the combined suite again. Git reference suites run fresh.

The checkpoint uses the project snapshot, test inventory, runtime fingerprint and ordered mutation plan. Each replay also depends on the generated spec. A mismatch or malformed checkpoint starts a fresh set of checks. The local mutation cache can still reuse matching mutations when the selection changes. External state and nondeterminism can invalidate results without changing the fingerprint. Omit both `--resume` and `--cache` to force fresh measurements.

The JSON `resume` object shows `matched` and the numbers of reused `mutations`, `verifications`, `replays` and complete `proposals`. Checkpoints remain available after success. Remove `tmp/soli-mutation-resume.json` and `tmp/soli-mutation-cache.json` to reset both stores. One resumable pass can write per checkout at a time. A concurrent writer gets `resume_busy`. The flag is unavailable with `--history` or `--dry-run`.

**Reduce the number of generated tests**

Use `--optimize-suggestions` on a trusted project to check whether a smaller set of assertions works. Soli runs the improvement check first. If the proposal passes, Soli tries removing one distinct assertion at a time in reverse source order. Each trial runs the full suite in a fresh copy. A passing trial also replays the selected mutations. With 10 assertions and 25 mutations, this can add up to 260 suite runs. Narrow the scope with `--file`, `--changed` or `--limit` and use `--jobs` for concurrent mutation runs.

Without a target, a removal must preserve every detection from the full proposal. With `--target-score`, Soli starts from the target selection and requires the measured score to stay at or above the target with no loss of original detections. Soli keeps the last passing combination and tries each assertion at most once. This can miss a smaller combination.

The command alone leaves the test suite unchanged. Combine with `--export-suggestions` to review the resulting spec or `--apply-suggestions --dry-run` to preview adoption. Remove `--dry-run` to add the verified file. JSON reports `optimization.before`, `after`, `removed` and `trials`. A dropped suggestion has `removed_by_optimization` set to true. The `improvement` results describe the retained assertions.

With `--json`, each surviving row gets a `suggestion` with `kind`, `message`, up to three `test_sites` (file and line), and optional `symbol` and `assertion`. Sites are static name matches and may miss indirect calls or include unrelated calls with the same name. Suggestions keep the score and exit code unchanged. Combining `--suggest` with `--dry-run` exits 2.

Run on trusted projects with the same SoliDB setup as `soli ci`. Soli first runs the unmodified suite in strict mode with required assertions. Each mutation gets a fresh copy of the same snapshot and a disposable database. Only an explicit `--apply-suggestions` without `--dry-run` adds a test file. Test code still runs with your operating system permissions.

Use `--jobs 4` or `--jobs=4` to run up to four mutations concurrently after the baseline passes. The default is 1 and the accepted range is 1–32. Each suite uses one test worker. Database startups are staggered to avoid port conflicts. Allow enough memory and disk for each concurrent copy and keep the default when tests share external resources such as fixed ports or remote services.

The report keeps file and line order regardless of completion order. JSON records the requested limit in `jobs` and the number of mutation workers allocated in `workers`. This is zero for a preview or a failed baseline and may be lower than requested if there are fewer mutations or the system limits threads.

Use `--record` to keep the last 50 scored runs in `tmp/soli-mutation-history.json`. This includes scores below the minimum and cached results. Incomplete runs are skipped. Recording with `--dry-run` is invalid. The history stores timestamps, selection hashes, outcomes and threshold status. Remove the JSON file to clear it.

Run `soli test --mutation --history` to review scores newest first without starting tests or SoliDB. Add `--json` for structured output or `--report html` to explore each selection in `tmp/soli-mutation-history.html`. With `--record`, the regular HTML report and live dashboard also show the trend for the current selection.

Soli compares the same ordered mutations on byte-identical target files. A change to a target file starts a separate series, even if the number of mutations stays the same. Changes to tests can be compared. A first observation has a null `score_delta_pp`. A negative change in percentage points sets `regression`. The `new_survivors` count identifies lost detections even when the total score holds steady. A recorded report exposes these fields under `history.latest` and marks affected rows with `new_survivor`. Regressions are advisory by default.

Use `--baseline origin/main` to compare the current tests with a trusted Git branch, tag or commit available locally. Soli resolves the exact commit at the start of each pass. It runs both suites on the **current application** with exactly the same mutations. In a separate temporary copy, Soli replaces the entire `tests/` tree (including helpers and fixtures) and all `app/features/**/*_spec.sl` files with the versions from the commit. Other dependencies and configuration come from the current snapshot. The index and working tree stay in place. Only use trusted revisions because the test code runs with your permissions.

Combine `--changed --base origin/main` with `--baseline origin/main` to select changed lines since the merge base and compare the tests at the tip of the branch. A preview with `--dry-run` resolves the commit without executing either suite. Each suite must pass on the unmodified current code. The reference suite gets fresh databases and uses the same `--jobs` limit. `--cache` applies only to the local suite.

Read `git_baseline.revision`, `score`, `score_delta_pp`, `new_survivors` and `new_kills` in the comparison. Each mutation includes `baseline_status` and marks a changed outcome with `new_survivor` or `new_kill`. The top-level `baseline` still describes the current suite before mutation. If the reference suite is missing, incompatible or inconclusive, the command exits 2 with `git_baseline_incomplete` and a nested reason. The local score remains visible. An unknown ref exits 2 with `missing_revision`.

Use `--explain` to trace a lost detection. For example, run `soli test --mutation --baseline main --explain --report html`, then select **New survivors**. Expand a mutation to see the reference tests that failed on it and how their current counterparts behaved. Soli also generates the same suggestions as `--suggest`. For a killed mutation, `detected_by` lists the current tests that failed on it.

For a new survivor, `explanation.tests` lists reference locations and a status for each match. Soli matches the file, suite and test name. A unique literal declaration supplies the line. Otherwise the report uses the one-based test number within the file.

| Status | Observation |
| --- | --- |
| `passed` | The matching test now passes with the mutation applied. Review the inputs and expected values. |
| `fewer_assertions` | The matching test now passes the mutation and ran fewer assertions on unmodified code. |
| `not_found` | No test with that identity ran. The test may have moved, changed name or been removed. |
| `ambiguous` | Duplicate identities prevent a unique comparison. |

The observations are clues. An assertion count alone cannot establish why coverage changed. Reports omit raw test names and failure messages. Use `--record --explain` to retain relative test locations, assertion counts and hashed identities in local history. Later runs with `--explain` use the latest comparable record unless `--baseline` is set. Records made without `--explain` can show that a detection was lost but lack test details. With `--cache`, Soli replays killed mutations to collect evidence and reuses surviving outcomes. Combining `--explain` with `--dry-run` or `--history` exits 2.

Use `--fail-on-new-survivors` to exit 1 when a mutation killed by the reference tests survives the current suite. For example, losing a boundary assertion and gaining a boolean assertion can leave the score at 50%. The new survivor still fails this check. Mutations that already survived in the reference do not count. In the HTML report, select **New survivors** to see the affected locations and suggestions.

The check uses `--baseline REF` when supplied, otherwise the latest comparable local record. Read `new_survivors_check.status` and `new_survivors_check.new_survivors` in JSON. Without a local match, the status is `no_baseline`, the count is null and this check is skipped. A requested Git comparison that cannot complete exits 2. A blocked comparison leaves the reference unchanged even with `--record`.

You can combine both comparison flags with `--min-score`. When several fail, `mutation_score_below_minimum` takes priority over `mutation_score_regression`, followed by `mutation_new_survivors` in the primary `reason` field. Both check objects retain their individual verdicts. Neither comparison flag works with `--dry-run` or `--history`.

With `--baseline`, `--fail-on-regression` checks the Git score even if local history exists. Its JSON includes `regression_check.revision` in place of `baseline_at`. You can still add `--record` to track the local score separately. A blocked regression leaves history unchanged.

Without `--baseline`, use `--fail-on-regression` to exit 1 if the score drops below the latest comparable recorded score. Soli compares killed counts before rounding. A steady score passes this check even when individual mutations change outcome. A missing match gives `regression_check.status` of `no_baseline` and skips the check. A changed target file can cause this even with an existing history. Pair the flag with `--min-score 80` to enforce an absolute floor on every scored run.

For CI, create a reference with `soli test --mutation --record` on a trusted checkout. Restore its `tmp/soli-mutation-history.json` before running the check on a fresh runner. The check alone leaves history unchanged. Combining it with `--record` saves the current score unless the regression check blocked it, so a retry of the same drop still fails. Use `history.recorded` to see whether Soli saved the result.

For comparisons with local history, JSON includes `regression_check.status` (`passed`, `failed` or `no_baseline`), `baseline_score` and `baseline_at` inside `regression_check`. A blocked regression sets `reason` to `mutation_score_regression`. If both checks fail, `reason` remains `mutation_score_below_minimum` and the regression check also reports failure. The flag works with `--watch` and `--cache`. Combining it with `--history` or `--dry-run` exits 2.

Use `--watch` to run immediately and repeat after saves. Soli watches additions, edits and deletions of `.sl`, `.sli`, `.slv`, `soli.toml` and `soli.lock` in the project snapshot scope. Changes under `tmp/` are ignored. Saves during a run are picked up after it finishes. Other fixture changes alone do not trigger a pass. Each pass applies the same filters and limit. With `--changed`, Soli also tracks changes to HEAD and the optional base ref and recomputes the Git diff. When using `--baseline`, it also watches the reference commit.

The watcher keeps running after a failing score, a broken baseline, a parse error or an empty selection. Use Ctrl-C to stop. With `--json`, standard output contains one JSON object per pass with `run` and `elapsed_ms`. Check the `exit` field for each outcome. Combine with `--dry-run` to watch the mutation plan without executing tests.

Add `--dashboard` to `--watch` for a live browser view. Open the loopback URL printed on standard error. This read-only view keeps the latest report in memory and refreshes automatically. It enables suggestions for actual runs. The URL expires when the watcher stops. Add `--report html` to also save an offline copy after every pass. Reopen or refresh the offline file to see new results.

Use `--report html` to write a self-contained report to `tmp/soli-mutation.html`. Open the file in a browser with JavaScript enabled. Filter by outcome, choose a file or search for a path or suggested symbol. Expand a survivor to see test ideas. The report enables suggestions automatically on actual runs. A preview shows planned mutations only.

Each file score covers all selected mutations in that file, regardless of the active filters. A dash means some results are missing or inconclusive. The report also records threshold failures and incomplete runs. With `--json`, read the output path from `html_report`. Each new report replaces the previous file. Archive it before another run if you need to keep it.

Use `--cache` for repeated runs of deterministic tests. Soli still runs the original suite first. It reuses killed and survived outcomes when the project snapshot, test inventory, Soli and SoliDB binaries and forwarded environment match. Any change to a copied file, including a fixture or configuration file, invalidates the snapshot. Increasing `--limit` runs only the missing mutations. Suggestions and the score threshold are evaluated again. Inconclusive mutations are retried.

JSON includes `cache.hits`, `cache.misses` and a `cached` flag on each evaluated mutation. Cached results have zero execution time. All hits means zero mutation workers. A preview skips the cache entirely.

The local file `tmp/soli-mutation-cache.json` holds hashes and verdicts for one snapshot. Delete it to reset the cache or omit `--cache` to bypass it without updating it. Use only a trusted cache. Results can go stale if tests depend on time, randomness, or external services.

- **Killed** means a test failed with the mutation in place.
- **Survived** means the suite still passed. Inspect the reported location for a missing test or an equivalent change that preserves behavior.
- **Inconclusive** means the comparison was unreliable, for example because the test inventory changed, the process crashed or the run timed out. The timeout for each mutated test process is five times the baseline duration, bounded between 5 and 300 seconds.

The score is the percentage of selected mutations killed. A completed run exits 0 unless it fails `--min-score` (0–100), `--fail-on-regression` or `--fail-on-new-survivors`, which exits 1. No candidates, a failing baseline or any inconclusive mutation leave the score null and exit 2. A successful preview exits 0 even if there are no candidates.

## Continuous integration with affected tests

Run `soli ci` at the root of a trusted application. Install `solidb` on PATH or set `SOLI_TEST_SOLIDB` to the binary. By default, the command checks formatting without rewriting files, runs lint and type checking across the project, then runs the selected tests in strict mode with required assertions. Each stage reports its own outcome, even when an earlier check fails.

```bash
soli ci --base main --json
soli ci --base origin/main --coverage-min 90 --json
```

The runner computes the test plan in the checkout and executes it in a temporary project copy with a private SoliDB instance. Project env files and Git metadata are excluded from the copy. Tests can still use the network and access other files. Only run code you trust.

With `--base`, selection includes commits since the common ancestor and local changes. Without it, selection uses local changes. A clean checkout, missing Git history or an unmatched change keeps the full eligible suite. The higher of `--coverage-min` and `[test].coverage_min` in `soli.toml` applies to the full suite. Use `soli verify --json` for an unconditional full check.

Read `steps` for the check outcomes, `diagnostics` for source locations and `test_plan` for selected files, reasons and fallback details. A baseline from `--baseline previous.json` labels existing diagnostics without waiving failures. Save reports outside the checkout so they do not become untracked inputs to the next run.

| Exit | Meaning |
| --- | --- |
| 0 | All required checks passed for the reported selection. |
| 1 | A check failed, including a failed assertion or unmet coverage threshold. |
| 2 | Verification was incomplete. Check for missing tests, pending tests, skipped browser specs or an unavailable database. |

Browser specs require a separate browser run. See [quality checks](linting.md) for `soli quality --ci` and configured browser engines. A skipped browser suite still makes `soli ci` incomplete.

### Preview a CI run

Use `soli ci --plan` to see the effective profile, project checks, selected test files and thresholds before running CI.

```bash
soli ci --plan
soli ci --plan --profile strict --coverage-min 90
soli ci --plan --base main --format json
```

The preview reads the manifest and Git selection. When mutations are enabled, it parses a temporary source snapshot and lists candidates up to the configured limit. It runs no project checks, starts no database and leaves the checkout, cache, history and resume state untouched.

With `--json`, look for `scope: "ci_plan"` and `status: "planned"`. Use `test_plan.test_files` for the selection, `test_plan.fallback_reason` for a full run and `test_plan.summary.browser_specs_skipped` for separate browser work. Find steps by `id`. The test step reports `coverage_min`. The optional mutation step reports `minimum`, `target_score`, `budget_ms`, `jobs`, comparison flags and `mutations`. Mutation execution depends on passing tests and uses the full suite.

Exit 0 means the preview was computed. A missing test root yields `selection: "none"`, a null `test_plan` and a `no_tests` reason on the test step. An empty changed-line mutation selection appears as `skipped`. Invalid configuration or incompatible flags return 2. Run fixes, watch mode, history commands and report exports separately. Use `soli ci --fix --dry-run` to preview edits.

#### Explain a CI plan

```bash
soli ci --plan --explain --profile auto --base main
soli ci --plan --explain --coverage-min 85 --json
```

Add `--explain` to trace the decisions behind a preview. The JSON output adds one `explanation` object and keeps the original steps and file selection.

| Field under `explanation` | How to read it |
| --- | --- |
| `profile.source`, `profile.trigger` | The winning selector and the first matching signal for `auto`. Environment signals show the variable name only. |
| `checks` | The four required CI checks and the reason for including or omitting mutations. |
| `coverage.inputs` | Each supplied floor with its source and value. Every input tied for the maximum has `effective: true`. |
| `tests.reason` | For `affected`, follow the changed spec or dependency chain under `test_plan.reasons[file]`. For a full suite, read `test_plan.details` for the shared reason. |
| `mutation.sources` | The winning configuration key per option. A profile override takes precedence over the shared value. |
| `mutation.selection`, `mutation.limited` | Whether eligible operators come from changed lines or all eligible lines, and whether the limit excluded candidates. |

For example, with `test.coverage_min = 80`, `ci.profiles.strict.coverage_min = 90` and `--coverage-min 85 --profile strict`, the effective coverage floor is 90%. The mutation score follows the profile override even when it is lower than the shared score.

#### Compare CI profiles

```bash
soli ci --plan --compare fast strict
soli ci --plan --compare standard strict --base main --explain
soli ci --plan --compare auto fast --coverage-min 80 --json
```

Read the comparison from left to right. A `+` marks a test file selected only on the right, and a `-` marks one selected only on the left. Both sides use the same manifest, `--base` and CLI coverage floor. Each side can be `fast`, `standard`, `strict` or `auto`. The two selectors replace `--profile` for this preview. Add `--explain` to see the reasoning for each plan.

The JSON report has `scope: "ci_plan_comparison"` and contains the ordinary plans under `left` and `right`.

| Field | Meaning |
| --- | --- |
| `diff.tests` | Sorted `added` and `removed` paths, a shared file count in `common` and the signed `files_delta`. |
| `diff.coverage_min` | Effective floor on each side. A null value means no floor. |
| `diff.mutation.enabled` | Whether each plan includes a mutation step, including a skipped step. |
| `diff.mutation.selected_delta` | Right selected count minus left selected count. A disabled step contributes zero. |
| `diff.mutation.settings` | Changed fields with left and right values, including score thresholds, jobs, budget and Git comparisons. |

Use the selected counts to gauge workload. Each mutation can require a full test run. Cache hits, parallelism and time budgets affect actual duration. Equal counts can cover different operators, so check the mutation rows in both plans when comparing scope. Exit 0 means both previews were built, even if the plans differ. Invalid selectors or incompatible flags return 2.

#### Estimate CI duration

```bash
# Run checks and collect local timings for each profile
soli ci --record --profile fast
soli ci --record --profile strict

# Preview using the existing history
soli ci --plan --estimate --profile strict
soli ci --plan --estimate --compare fast strict --json
```

`--estimate` reads local history once. It works with `--explain` and runs no checks. Missing samples produce `median_ms: null` and `confidence: "unavailable"`. A skipped mutation step reports `confidence: "skipped"`. Invalid history returns 2. A plain preview ignores history.

Each estimate uses up to nine of the newest matching verified recordings. Soli excludes runs with `--fix` and matches the resolved profile. Formatting, lint and type checks use project-wide timings. Test estimates also match the selection mode and exact test file list. If no matching test timings exist, older entries without profile metadata can supply a low-confidence test estimate marked `legacy: true`. Mutation timings match the configuration fingerprint, selected mutation count and eligible test file count.

Read `estimate.steps` by check ID. The separate `estimate.total` uses end-to-end timings matching both test selection and mutation workload, including setup time. For comparisons, `diff.estimated_delta_ms` is the right total median minus the left, or null if either is missing.

Each available estimate includes `samples`, `median_ms`, `min_ms`, `max_ms` and `confidence`. Confidence is a heuristic. Fewer than three samples or a range wider than the median gives low confidence. Five or more samples with a range at most half the median give high confidence. Other estimates have medium confidence. Recording collects coverage, and machine load, cache state and changes inside files can affect actual duration.

#### Calibrate adaptive CI

```bash
soli ci --calibrate --plan
soli ci --calibrate
soli ci --calibrate --profile strict --samples 5 --base main --json
soli ci --plan --adaptive --budget 2m
```

Use `--plan` first to inspect the number of runs, selected files and available estimates without running checks or writing history. By default calibration runs `fast`, `standard` and `strict` three times each. These are real CI runs, including configured mutations. Use `--profile` with one concrete profile to limit the work. Choose 1–9 fresh runs per profile with `--samples`. Keep `--base` and `--coverage-min` consistent with the runs you want to estimate.

Calibration validates all requested plans first. Each completed attempt is saved through the usual local CI history, which retains the last 50 runs. A failed or incomplete check stops repetitions for that profile. Other profiles continue. Only verified runs inform estimates. Three samples can still give low confidence when timings vary widely.

JSON reports use `scope: "ci_calibration"`. Compare `planned_runs` with `recorded_runs`. Each profile lists the new attempts in `runs`, the count of new successes in `verified`, and the current total `estimate` including comparable earlier recordings. Exit 0 means the preview completed or every requested run passed. A failed check returns 1 and incomplete verification returns 2. Calibration accepts text and JSON output.

#### Recommend a CI profile within a budget

```bash
soli ci --plan --recommend --budget 2m
soli ci --plan --recommend --budget=90s --base main --explain
soli ci --plan --recommend --budget 45000ms --coverage-min 80 --json
```

This preview evaluates `fast`, `standard` and `strict` against the same checkout and local history. It includes [duration estimates](#estimate-ci-duration) automatically. Use a positive integer followed by `ms`, `s`, `m` or `h`. The budget applies to the whole CI run. It leaves the mutation time limit and the default profile unchanged. Omit `--profile` and `--compare`.

A profile needs at least three comparable successful recordings, medium or high confidence, and a recent maximum duration at or below the budget. A plan with no selected tests, skipped browser specs or a required mutation check with no candidates is ineligible. Use [`soli ci --calibrate`](#calibrate-adaptive-ci) to collect timings for all profiles. Keep the same `--base` and coverage options when recording.

Soli prefers more selected test files, then more selected mutations, then higher coverage and mutation score minimums. Ties favor `strict`, then `standard`, then `fast`. For example, with a 90-second budget, a median of 80 seconds and a recent maximum of 95 seconds exclude a profile. Actual durations can still exceed the budget.

In JSON, `scope` is `ci_plan_recommendation`. Each entry in `candidates` provides the profile, `eligible`, a decision `reason` and the full `plan`. Check `recommended_profile` before using the result. A null value and `reason: "no_eligible_profile"` indicate that no candidate qualified. Exit 0 means the preview completed. Invalid budgets, incompatible options and invalid history return 2. The preview never starts a CI run.

#### Run adaptive CI

```bash
soli ci --plan --adaptive --budget 2m --explain
soli ci --adaptive --budget 2m
soli ci --adaptive --budget 90s --fallback project --record --json
```

Adaptive CI uses the [recommendation rules](#recommend-a-ci-profile-within-a-budget) and runs one compatible profile. It first resolves the normal project profile, including `SOLI_CI_PROFILE` and any `auto` signals. A full test selection must stay full. The chosen plan must preserve the project test selection, coverage floor, mutation operators, score floors, regression checks, verification options and Git baseline. A lower budget cannot waive these checks. The budget guides selection and does not interrupt a running check.

Use `--plan --adaptive` to preview the decision without executing. The standalone `--plan --recommend` preview ranks all three profiles without enforcing the normal profile as a minimum. Adaptive mode takes a budget and cannot be combined with `--profile`, `--compare`, `--recommend` or `--fix`.

If no compatible candidate fits the budget with sufficient confidence, choose a fallback in `soli.toml` or override it with `--fallback`.

```toml
[ci.adaptive]
fallback = "project"
```

| Fallback | Behavior |
| --- | --- |
| `fail` (default) | Return 2 before running checks. |
| `project` | Run the usual project profile, including on the first run with no history. |
| `fast`, `standard`, `strict` | Run that profile if it preserves project requirements. Otherwise return 2 with `fallback_weakens_project`. |

A fallback can exceed the budget. It applies only during selection. A failed test or unmet threshold ends the run with the usual CI result. Soli never retries a failing run under a weaker profile.

The JSON report includes `adaptive.project_profile`, `adaptive.candidates`, `adaptive.selected_profile`, `adaptive.reason`, `adaptive.budget_ms` and the selected estimate. A preview returns 0 even when `selected_profile` is null. An executed run reports `profile_source: "adaptive"` and includes `adaptive.elapsed_ms` and `adaptive.over_budget`. Add `--record` to save timings under the selected profile.

### Choose a CI profile

The default profile is `standard`. Use a profile for one run or set a project default in `soli.toml`.

```bash
soli ci --profile fast --watch
soli ci --profile standard --base main --json
soli ci --profile strict --report-dir tmp/ci
```

| Profile | Tests | Mutation checks |
| --- | --- | --- |
| `fast` | Affected tests with the usual full-suite fallbacks | Off unless you add `[ci.profiles.fast.mutation]` |
| `standard` | Affected tests with the usual full-suite fallbacks | Uses `[ci.mutation]` when present |
| `strict` | All eligible tests, even with `--base` | Uses `[ci.mutation]` when present |

All three keep formatting, lint, type checks, strict test execution and required assertions. A coverage minimum forces a full test run. The highest of `[test].coverage_min`, the selected profile's `coverage_min` and `--coverage-min` applies. The full test selection in `strict` does not change the mutation scope. Set `changed = false` for full-project mutation selection, subject to the configured limit.

```toml
[ci]
profile = "auto"

[ci.mutation]
min_score = 75
limit = 10
jobs = 2
budget = "60s"

[ci.profiles.strict]
coverage_min = 90

[ci.profiles.strict.mutation]
min_score = 85
limit = 50
budget = "5m"
```

Here, local runs skip mutations, pull requests check up to 10 mutations, and releases check up to 50. The strict profile inherits `jobs = 2`. A profile's mutation table overrides individual keys in the shared table. Use `enabled = false` to disable the step in a profile. Soli validates all named sections before running fixes, including inactive profiles.

Selection precedence is `--profile`, then `SOLI_CI_PROFILE`, then `[ci].profile`, then `standard`. The optional `auto` selector chooses the first matching context.

1. `strict` for a GitHub tag or release event, a GitLab commit tag or `CI_ENVIRONMENT_TIER=production`.
2. `standard` with `--base`, `CI=true`, `CI=1`, a GitHub event, a GitLab pipeline source or a merge request ID.
3. `fast` otherwise.

For a deployment without those signals, pass `--profile strict` explicitly. A regular branch push uses `standard` in CI. The JSON report includes the resolved `profile`, `profile_source` and `profile_auto`. Watch mode rereads the manifest after edits. Profiles apply to normal CI runs and fix previews. Standalone `soli verify` and `soli test` keep their existing behavior.

### Configure mutation testing in CI

Add `[ci.mutation]` to the project’s `soli.toml` to enable a fifth check in `soli ci` and `soli ci --watch`. Omitting the table or setting `enabled = false` keeps the four default checks. Start with a small limit on a trusted project.

```toml
[ci.mutation]
min_score = 80
limit = 10
jobs = 2
budget = "60s"
```

```bash
soli ci --report-dir tmp/ci --json
```

The check runs after the selected tests pass, using a clean copy of the same project snapshot. Mutation testing reruns the full eligible suite, even when the ordinary test step uses affected tests. If the test step fails or is incomplete, the mutation step is skipped and the test exit code is retained. Fix previews run no checks. The table leaves `soli verify` and standalone `soli test --mutation` unchanged.

| Setting | Effect |
| --- | --- |
| `min_score` | Require this percentage of selected mutations to be detected by the current suite. The default has no threshold. |
| `limit`, `jobs`, `budget` | Select up to 25 mutations by default. Use 1–32 workers (default 1). The optional time budget starts at the mutation step. |
| `changed`, `base` | Set `changed = true` to check changed lines. The optional Git ref `base` takes precedence over `soli ci --base`. Without either ref, compare local edits with HEAD. An empty diff selection skips the step. |
| `baseline`, `fail_on_regression`, `fail_on_new_survivors` | Compare with tests from a trusted Git ref or, without a ref, comparable local mutation history. A missing local reference skips the comparison. The CI argument `--baseline` still names a diagnostics report. |
| `record`, `explain` | Save mutation history or collect evidence about changes in detection. CI run history uses the separate `soli ci --record` option. |
| `cache`, `resume` | Reuse local results on deterministic projects. Resume includes the mutation cache and checkpoints suggestion checks and proposal replays. |
| `suggest`, `verify_suggestions`, `verify_improvement`, `optimize_suggestions` | Enable the corresponding [mutation testing](#mutation-testing) features. Verification and optimization can run many additional suites. |
| `target_score` | Check whether proposed tests reach a percentage without losing existing detections. Use `min_score` to enforce the current score. |

Boolean features default to false except for `enabled` when the table is present. Unknown keys and invalid values return `invalid_ci_mutation` before fixes run. The mutation step cannot apply or export generated tests.

Find the step with `id = "mutation"` in `steps`. Inspect `score`, `selected`, `candidates`, `killed`, `survived` and `mutations`. A missed threshold fails CI with exit 1. An incomplete measurement, including budget exhaustion or no eligible mutations in full mode, returns exit 2. JUnit includes the check, and SARIF reports failures as execution notifications. See the JSON report for individual mutation outcomes.

### Watch the project during development

```bash
soli ci --watch
soli ci --watch --base main --report-dir tmp/ci
soli ci --watch --json
```

Soli runs immediately, then watches eligible `.sl`, `.slv`, `.sli`, `soli.toml` and `soli.lock` files. It polls paths, sizes and modification times, groups rapid saves and runs one check at a time. Changes during a run trigger another pass after it finishes. Changes to the Git index alone do not trigger a pass.

Each pass recomputes the Git selection and runs formatting, lint, type checks and the selected tests in a fresh copy. A failing check keeps the watcher running. Press Ctrl-C to stop.

The terminal summary includes step outcomes, diagnostic codes and file locations. With `--json` or `--format json`, stdout contains one compact JSON report per line. Read each report's `exit` field for the result. Use `--report-dir tmp/ci` to refresh JSON, SARIF and JUnit files after each pass. Direct SARIF or JUnit output and fix previews are unavailable in watch mode.

Watching leaves source files untouched by default. Adding `--fix` applies corrections on every pass, including the first one. Use `soli ci --watch --fix --changed --only format` to restrict writes to formatting files with Git changes.

### Follow checks in a local dashboard

```bash
soli ci --watch --dashboard
soli ci --watch --dashboard --base main --report-dir tmp/ci
```

Open the session URL printed to stderr. Soli binds to a free port on `127.0.0.1`. With `--json`, stdout still carries one JSON report per pass.

The read-only page checks for updates once a second. Select a previous run to hold it on screen, then choose **Latest run** to resume following new results. Filter diagnostics and tests by name or file. Each run shows up to 500 diagnostics and 500 test cases, with failing cases first. Anyone with local access and the URL can see file paths and test names. The page omits raw command output.

The dashboard measures line coverage for the selected tests. A coverage minimum still triggers the full suite. Soli keeps the last 20 runs in memory. Ctrl-C stops the server and clears this history. Reports written with `--report-dir` remain on disk.

### Compare recorded runs

```bash
soli ci --record
soli ci --watch --dashboard --record --base main
soli ci --history
soli ci --history --json
```

Add `--record` to measure coverage and save each completed CI report as a local summary. Recording is optional and works with `--report-dir`. It cannot be combined with `--dry-run` or `--diff`.

With `soli ci --watch --dashboard --record`, **Recorded trends** shows successful runs matching the latest recorded selection, including previous sessions. Click either graph or move the shared slider with the arrow keys to inspect coverage and test duration together. Points are ordered from oldest to newest, with gaps for missing coverage. The panel refreshes after each recorded pass even when you pin a session run.

**Possibly unstable tests** ranks up to ten tests across the entire recorded history by the number of switches between passing and failing under matching conditions. A pass, failure and another pass count as two changes. Anyone with local access and the session URL can see the ranked test names and paths. Omit `--record` to keep the dashboard limited to the current session.

`soli ci --history` reads up to 50 summaries, newest first, without running checks. An empty history is valid. The command exits successfully even when earlier checks failed. Use `--json` to read the `runs` and `unstable_tests` arrays.

- **Coverage** shows the change in percentage points since the previous comparable successful run with coverage. Comparisons require the same selection mode, selected files and test count.
- **Slowdown** appears when the test step of a successful run takes at least 25% and 100 ms longer than the median of the previous three comparable successes. Timing includes database setup. Check machine load before attributing a slowdown to code.
- **Possibly unstable** identifies a test that passed and failed under the same selection and source fingerprint. Soli matches file, suite and test name, skipping ambiguous duplicates. The fingerprint covers Soli sources, `soli.toml` and `soli.lock`. External services, fixtures and environment changes can still affect results.

Keep `tmp/soli-ci-history.json` and its sibling `soli-ci-history.lock` out of version control. The history includes test names, paths, outcomes, resolved profiles, step timings, fingerprints, fix mode and coverage. It omits source text, assertion messages and command output. To reset it, stop recording and remove the JSON file. Soli refuses to overwrite a malformed history.

### Find the commit that introduced a regression

Start from a known passing revision on the first-parent history of the failing revision. Omit `--bad` to use `HEAD`.

```bash
soli ci --bisect --good v1.2.0
soli ci --bisect --good v1.2.0 --bad main --explain --json
soli ci --bisect --good v1.2.0 --bad main --coverage-min 90 --json
soli ci --bisect --good HEAD~20 --test-max-ms 1500
```

Soli checks both endpoints, then narrows the interval by testing its midpoint. This assumes one persistent change from good to bad. Intermittent failures or a regression fixed and reintroduced within the range can give a misleading boundary. A merge can be the first failing commit on this path.

Each probe runs the revision's full test suite with the current Soli executable, a fresh project copy and a disposable SoliDB. Only the test step runs. The default criterion is a strict test failure. Choose at most one alternative.

- `--coverage-min N` marks a revision bad when line coverage falls below N percent.
- `--test-max-ms N` marks a revision bad when the median test step duration across three fresh runs exceeds N milliseconds. Timing includes database setup and excludes Git extraction. Check for changes in the suite size and machine load when interpreting results.

Both alternatives require passing tests. Soli stops on an incomplete probe, missing coverage in coverage mode or an invalid range. A successful search exits 0 and prints the first bad commit. JSON includes `last_good`, `first_bad` and the measurements in `probes`. An inconclusive search exits 2 with a `reason`.

Run this command only on trusted history. Soli reads committed files under the current project directory with the usual CI exclusions, skipping local edits and the index. It leaves the checkout in place and rejects included symbolic links and submodules. The temporary copy isolates ordinary relative file writes. Historical tests still execute with your operating system permissions.

#### Inspect the regression

Add `--explain` to compare the adjacent `last_good` and `first_bad` snapshots after a successful search. The explanation uses the committed files even if your checkout contains newer edits. It adds no extra test runs.

- `explanation.changes` lists project paths and Git change codes. Renames appear as a deletion and an addition.
- `explanation.symbols` lists added, removed and modified functions and methods with their old and new declaration lines. Soli compares declaration text, so moving a declaration within a file leaves it unchanged while edits to comments inside a function can count as changes.
- `explanation.tests` lists failing test files first, followed by suggestions from the first bad revision. Each entry includes its reasons. A changed spec, a matching call, a model reference or a route can suggest a test even if it passed. Dynamic calls can escape this analysis.

The report omits source bodies and assertion messages. Check `explanation.status` separately. Partial static analysis can leave a valid commit boundary with an incomplete explanation.

#### Save and replay a regression

```bash
soli ci --bisect --good v1.2.0 --bad main --reproduce
soli ci --bisect --good HEAD~20 --coverage-min 90 --explain --reproduce --json
```

After finding the boundary, Soli writes a JSON scenario under `tmp/soli-repro-<id>.json` and prints the exact `soli ci --replay FILE` command. The JSON report exposes the path in `reproduction.file` and the command arguments in `reproduction.argv`. Identical scenarios reuse the same file. Soli refuses to overwrite different content.

To share the scenario, copy the JSON file to a trusted checkout containing both commits. Run the printed command from the same project directory relative to the repository root, adjusting the file path if needed. Add `--json` for machine output. Replay runs the suite on the two pinned revisions without moving the current branch or repeating the search. It requires the same test dependencies as bisect, including SoliDB.

The scenario stores the commit IDs, project subdirectory, Soli version and build identifier, and the criterion. For test failures, it stores a digest of failing test identities and failure counters. It omits application source, test names, logs and assertion messages. The digest cannot distinguish different assertion failures inside the same test. Coverage and duration use the original threshold, with three timing samples per revision. Machine load, external data and build differences can still affect results. Check `build_matches` in the replay report.

| Exit | Status | Meaning |
|---|---|---|
| 0 | `reproduced` | The good revision passes and the bad revision reproduces the recorded failure or threshold crossing. |
| 1 | `not_reproduced` | The good revision fails, the bad revision passes or different tests fail. |
| 2 | `incomplete` | The scenario is invalid, an object is unavailable or a probe could not finish. |

Review the two revisions before replaying a shared scenario. The JSON contains no executable script, but replay runs historical project code with your permissions.

#### Verify a local fix before committing

Append `--verify-fix` to the replay command printed by `--bisect --reproduce`. Replace the example path with the saved scenario.

```bash
soli ci --replay tmp/soli-repro-0123456789abcdef01234567.json --verify-fix --json
```

Soli first confirms the historical regression. Only then does it copy the current working tree, including eligible untracked files and unstaged edits, with the usual CI exclusions. It runs the full test step in isolation and applies the recorded threshold. For duration checks each of the three samples starts from the same local snapshot with a fresh database. The command leaves the index, checkout and scenario untouched.

The local suite must include every test from the first bad revision. Soli matches file, suite and test name, including the number of duplicate names. Additional tests are allowed. Removing, moving or renaming an original test can make verification incomplete. Matching identities cannot detect weakened assertions inside a test.

| Exit | Status | Meaning |
|---|---|---|
| 0 | `fix_verified` | The regression reproduced, local tests passed and the recorded criterion was met. |
| 1 | `fix_failed` | The local suite failed, missed the threshold or violated a strict check. |
| 1 | `not_reproduced` | Historical results differed, so local verification was skipped. |
| 2 | `incomplete` | A probe could not finish or the test inventory could not be matched. |

Inspect `probes` for the two historical results and `worktree` for local measurements when available. Run `soli ci` separately for formatting, lint and type checks.

#### Check for weakened tests

Add `--strict` to `--verify-fix` when the repair should preserve existing checks. This option also works with previously saved scenarios.

```bash
soli ci --replay tmp/soli-repro-0123456789abcdef01234567.json --verify-fix --strict --json
```

After confirming the regression, Soli compares the local snapshot with the first bad revision. Static violations stop the check before local test execution. The command exits 1 with `reason` set to `strict_check_failed`. Each entry in `violations` identifies the file and the check.

| Code | What changed |
|---|---|
| `assertion_removed_or_changed` | An existing statement containing `assert`, `assert_*` or `expect` disappeared or its parsed structure changed. `old_line` refers to the first bad revision. |
| `new_test_return` | A test or hook gained a return statement. |
| `coverage_disabled` | A file under `app/`, `config/` or `lib/` newly opts out with a leading `# coverage: off` directive. |
| `fewer_assertions` | A local test passed with fewer successful assertions than the matching historical test. |

Separate new assertions and formatting changes are allowed. The static check examines test blocks and hooks in test sources. It conservatively flags edits to assertion statements, including legitimate changes to expected values. Dynamic helper behavior can escape detection. Skipped and pending tests still prevent verification. Review deliberate changes to test expectations separately.

### Applying corrections before CI

Preview proposed edits before writing to the working tree.

```bash
soli ci --fix --dry-run --json
```

The preview uses the same correction rules as `--fix`. It leaves project files untouched and skips test selection, CI checks and database startup. The report has `status: "preview"` and `dry_run: true`. Each entry in `fixes` lists the file, the first changed line (counting from 1), the rules, the number of lint edits and `status: "proposed"`. Source text stays out of the report.

Exit code 0 means the preview completed, even when it found edits. An empty `fixes` array means there are no automatic changes to apply. Run CI to verify the project and catch any write failures. Preview requires `--fix` and does not support SARIF.

To review the exact edits, request a Git patch. This requires Git on PATH and works outside a Git repository. The patch includes source code and surrounding lines, so keep it out of public logs.

```bash
soli ci --fix --diff > ../soli.patch
if test -s ../soli.patch; then
  git apply --check ../soli.patch
fi
```

`--diff` implies `--dry-run`. It writes only the patch to stdout and leaves stdout empty when no changes are proposed. Use `soli ci --fix --diff --json` to include the patch as a string in the preview report's `diff` field. By default, the patch compares against current files, including uncommitted changes. Use `--changed` or `--staged` to narrow the selection.

To apply the changes and run CI, use the following commands.

```bash
soli ci --fix --base main --json
git diff
```

`--fix` writes to the working tree. It formats eligible `.sl` files across the project, including local edits. Without `--changed`, `--base` controls test selection only. Soli computes the test plan after applying corrections, then checks the resulting files in a fresh copy. The changes stay in your working tree even if a check fails. Nothing is staged or committed.

Add `--changed` to restrict corrections to files with Git changes. The filter works with previews, patches and writes.

```bash
soli ci --fix --changed --dry-run --json
soli ci --fix --changed --base main --only format --diff
soli ci --fix --changed --base main --only format
```

By default, this includes staged changes, unstaged changes and non-ignored untracked files. With `--base main`, Soli also includes files changed between the common ancestor with `main` and HEAD. Renames use the destination path. Deleted files are skipped. Corrections can affect the entire current file, including unstaged lines. Git's index stays untouched.

The JSON report includes `fix_scope: "changed"`. If Git cannot determine the changes or resolve the base, the command exits with code 2 before writing. A clean selection yields an empty `fixes` list. Unless previewing, CI still runs all four stages, so problems in unchanged files can still fail the run.

Use `--staged` to select eligible `.sl` files in the Git index. This works before the first commit and includes rename destinations. Deleted files are skipped. Choose either `--staged` or `--changed`. With `--staged`, `--base` only affects test selection.

```bash
soli ci --fix --staged --dry-run --json
soli ci --fix --staged --only format --diff
soli ci --fix --staged
git diff
```

Previews read the indexed content, so unstaged edits stay out of the patch. The JSON report includes `fix_scope: "staged"`. Before applying fixes, Soli checks that every selected working file matches its indexed bytes. A missing file, partial staging or line-ending conversion can cause `unstaged_changes` (exit 2) before any writes. CI checks the working tree after corrections. Review and stage the desired corrections yourself. Previews keep showing the indexed version until you do.

The automatic lint correction covers a narrow case of `idiom/prefer-includes`. A function or method must consist of a single expression or return statement comparing the same `String` parameter against at least three string literals with `==` and `||`. For example, `status == "new" || status == "open" || status == "done"` becomes `["new", "open", "done"].includes?(status)`. Calls, property reads, untyped parameters, suppressed findings and comparisons to nil stay available for manual review.

Use `--only` with `--fix` to select one correction rule. The same filter applies to previews, patches and writes.

```bash
soli ci --fix --only format --dry-run --json
soli ci --fix --only idiom/prefer-includes --diff
soli ci --fix --only idiom/prefer-includes
```

`format` runs the formatter alone. `idiom/prefer-includes` rewrites eligible single-line expressions in the original source and preserves all text outside those expressions. Omit `--only` to allow both rules. Unknown or repeated rules stop the command before any edits with exit code 2.

The filter limits corrections only. After writing files, Soli still runs all four CI stages. For example, a lint-only fix can leave a formatting failure for you to address separately.

Soli skips files it cannot format consistently. It leaves templates, hidden directories, excluded project data and directories beginning with `_` alone. Each replacement checks the original content and preserves file permissions. An unsuccessful write makes CI incomplete. Replacements are atomic per file, so review the diff even after an interrupted run.

The JSON report lists the files in `fixes`, with the applied rules, the number of lint edits and the write status. An empty list means no edits were made. `diagnostics` and SARIF results describe the checks after this pass.

### Git hooks

Run these commands at the root of a trusted Git repository. The hooks use the `soli` executable on Git's PATH, including when a GUI launches Git.

```bash
soli hooks status
soli hooks install
soli hooks status --json
soli hooks uninstall
```

By default, each command covers both hooks. To select a single hook, add `--pre-commit` or `--pre-push`, for example `soli hooks install --pre-commit`.

| Hook | What it checks |
| --- | --- |
| `pre-commit` | Runs `soli ci --fix --staged --diff`. Blocks the commit on errors or pending corrections. Keeps the patch out of the hook output and leaves the index and working files untouched. |
| `pre-push` | Runs `soli verify` on a copy of the current working tree, including local changes. Requires the full verification suite to pass. Install SoliDB as described above. |

Review blocked commits with `soli ci --fix --staged --diff`, correct the files and stage the desired changes. The push check runs application tests and covers the current checkout even when pushing another branch. Keep server-side CI enabled for the actual commits.

Soli uses Git's default hooks directory (shared by linked worktrees) or a repository-local `core.hooksPath` such as `.githooks`. It leaves Git configuration unchanged and refuses external custom directories. Repeating an installation preserves identical scripts. A custom hook, modified script or symlink causes `hook_conflict` and exit code 2 before changes to either selected hook. Uninstall removes only scripts matching this version of Soli. Use `status` to inspect each hook (`installed`, `missing`, `disabled` or `conflict`).

### Generate CI configuration

Run the command for your provider at the repository root.

| Command | Generated file |
| --- | --- |
| `soli init --ci` or `soli init --ci github` | `.github/workflows/soli.yml` |
| `soli init --ci gitlab` | `.gitlab-ci.yml` |

Both commands create `soli.toml` if missing and preserve an existing manifest. Repeating the same command leaves an identical workflow untouched. A different file at the selected path stops generation. You can generate both configurations in one repository. Plain `soli init` still creates only the manifest.

Add at least one test with an assertion before the first run. Soli leaves an empty suite incomplete. Review and commit the generated file to enable CI.

Both configurations fetch the full history, install the Soli release matching the generating CLI and SoliDB, verify the archive checksums and run `soli install`. Both release archives must be available on GitHub. On a pull or merge request, `soli ci` uses the base commit to select affected tests. Soli 3.7.5 uses `soli verify --json` for full verification and converts its diagnostics to SARIF with `jq`.

**GitHub Actions** runs on pushes and pull requests with read-only repository permissions. Download the `soli-sarif` artifact from the Actions run. For annotations in GitHub Code Scanning, see the upload example below.

**GitLab CI/CD** runs the `soli-checks` job in Ubuntu 24.04 on a Linux x86-64 runner with container support. It runs on pushes and merge requests, skipping the duplicate branch job when a merge request is open. It uses [GitLab's merge request base SHA](https://docs.gitlab.com/ci/variables/predefined_variables/#predefined-variables-for-merge-request-pipelines). Download `soli.sarif` from the job artifacts. The job preserves the check exit code and collects the report [even when checks fail](https://docs.gitlab.com/ci/yaml/#artifactswhen).

### Save all CI reports in one run

Use `--report-dir` to run the selected tests once and save all three formats. Choose a directory outside the checkout or under `tmp/` to keep previous reports out of Git-based test selection.

```bash
soli ci --base main --report-dir tmp/ci --json
```

| File | Contents |
| --- | --- |
| `report.json` | Schema 1 CI report with the test plan, steps, counts and diagnostics. Also accepted by `--baseline`. |
| `soli.sarif` | SARIF 2.1.0 diagnostics and invocation status. |
| `junit.xml` | Individual tests, skipped cases and CI failures. |

The flag accepts `--report-dir DIR` and `--report-dir=DIR`. The usual output still goes to stdout. Use `--json`, `--format sarif` or `--format junit` to choose that output. Preview modes (`--dry-run` and `--diff`) do not accept a report directory.

Soli writes reports after the checks, including failed and incomplete runs. It creates missing directories and replaces the three named files individually, leaving other files alone. Symlink destinations are rejected. An invalid destination or write failure returns exit code 2. Use a fresh directory per build because an early configuration error or interruption can leave older reports in place.

### JUnit XML reports

Run `soli ci --format junit` to send one XML document to stdout. Write it outside the checkout so the output file cannot affect Git selection.

```bash
soli ci --base main --format junit > ../soli-junit.xml
```

Each spec file gets a suite with test names, classes, file paths and durations in seconds. A failed assertion produces a `failure` and an unexecuted test produces a `skipped` element. The extra `Soli CI` suite appears for failed checks and incomplete stages, including a missing database, missing tests or pending tests. Its cases count towards the totals. A failed assertion appears only once. Exit codes remain 0 for success, 1 for failed checks and 2 for incomplete verification.

CI omits assertion values, application output, step text and skip reasons. Keep secrets out of test names. For a detailed local test report, use `soli test --reporter=junit`. Select one CI output format at a time. Fix previews require JSON or plain output.

For [GitLab unit test reports](https://docs.gitlab.com/ci/testing/unit_test_reports/), use these job steps once Soli with `--report-dir` support, SoliDB and project dependencies are installed. This example replaces the SARIF check and artifact steps and keeps all three reports.

```yaml
script:
  - soli ci --report-dir tmp/ci
artifacts:
  when: always
  paths:
    - tmp/ci/
  reports:
    junit: tmp/ci/junit.xml
```

### SARIF reports for code scanning

Run `soli ci --base main --format sarif > ../soli.sarif` from the repository root. Write the report outside the checkout so the new file does not affect Git selection. The command writes a single SARIF 2.1.0 document to stdout and keeps the CI exit code. Select one output format at a time. Use a regular Soli JSON report as the input to `--baseline`.

The driver lists each rule once. Results carry the Soli diagnostic code, severity, project-relative file URI and available source coordinates. File-wide formatting results omit the region. The message uses the rule description from Soli's registry. Source snippets, test logs and absolute checkout paths are omitted. The `properties.existing` flag records matches against the supplied baseline.

Read `runs[0].invocations[0]` for the exit code and notifications about failed or incomplete steps. A failed test can have no source location, so an empty `results` array alone cannot establish that CI passed. An incomplete run sets `executionSuccessful` to false.

For GitHub Actions, add the following steps to a trusted job with code scanning enabled, `contents: read` and `security-events: write` permissions. Check out the repository with enough history for the base comparison and install Soli and SoliDB first. The example uses `origin/main` as the target. The upload step runs after a failed check without changing its outcome.

```yaml
- name: Check Soli project
  id: soli_ci
  run: soli ci --base origin/main --format sarif > "$RUNNER_TEMP/soli.sarif"
- name: Upload Soli diagnostics
  if: ${{ !cancelled() && (steps.soli_ci.outcome == 'success' || steps.soli_ci.outcome == 'failure') }}
  uses: github/codeql-action/upload-sarif@v4
  with:
    sarif_file: ${{ runner.temp }}/soli.sarif
    category: soli-ci
```

See [GitHub's upload instructions](https://docs.github.com/en/code-security/how-tos/find-and-fix-code-vulnerabilities/integrate-with-existing-tools/upload-sarif-file) for repository permissions and [SARIF support](https://docs.github.com/en/code-security/reference/code-scanning/sarif-files/sarif-support) for pull request annotation requirements. GitHub only annotates eligible results on changed lines.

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

### Enforcing a minimum

Use a finite percentage between 0 and 100 inclusive for `--coverage-min`. Both `--coverage-min 82.5` and `--coverage-min=82.5` are accepted. Invalid values exit with status 64.

A minimum requires coverage collection. If the last coverage switch is `--no-coverage`, adding `--coverage-min` exits with status 64 regardless of option order.

The comparison uses the unrounded percentage. For example, covering two of three lines falls short of `--coverage-min=66.7` even though the summary rounds the result to 66.7%.

If coverage falls below the requested minimum or the reporter cannot write a file, the runner cleans up its workers and exits with status 1. Failed runs retain test server logs.

### Reading reports

The runner excludes the project’s own `tests/` directory. A checkout under `tests/my-app/` still measures application code.

The `summary` in `coverage/coverage.json` includes `test_count`, `passed_count`, `failed_count` and `pending_count`, matching the test runner.

Open `coverage/index.html` to navigate to a source file by path. Page numbers under `coverage/src/` are specific to the current run.

Read XML files at `coverage/packages/package/classes/class`. Each class contains an empty method list and line hit counts.

The XML root totals cover all files. Each package rate divides covered lines or branches by the corresponding total in that directory.

Paths containing characters such as `&` and double quotes remain readable by XML tools in `coverage/cobertura.xml`.

### Coverage Output

```
Coverage: 87.5% (7/8, threshold: 80%) ✓
  app/controllers/users.sl                 ▓▓▓▓▓▓▓▓▓▓  100.0%
  app/models/user.sl                       ▓▓▓▓▓▓▓░░░   75.0%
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

Overlapping paths run each file once. For example, `soli test tests ./tests/users_spec.sl` counts the users spec once even when both paths select it.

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
