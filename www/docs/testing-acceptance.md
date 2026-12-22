# Acceptance Specs and Reports

A spec proves the application does what was asked. An acceptance spec also says so in words
that someone who does not read code can follow — the person who asked for the feature, a
product owner, a client validating a ticket — and `soli test --reporter=html` turns the run
into a page they read: each feature, its scenarios, the steps of each one, what passed, what
failed and where, with a picture of the browser when a step fails.

```soli
feature("Paying a call for funds", ref: "PROJ-42") do
  scenario("An owner pays the call of the quarter") do
    step("Given an owner with an open call of 450 €") do
      CallForFunds.create({ "owner_email": "ada@example.com", "amount": 450 })
      login("ada@example.com", "secret")
    end
    step("When they press Pay on their dashboard") do
      visit("/dashboard")
      click_button("Pay")
    end
    step("Then the call reads as paid") do
      assert_text("Paid")
    end
  end

  scenario("A payment the bank refuses leaves the call open", ref: "PROJ-43") do
    # …
  end
end
```

There is no second file and no matching of sentences to code, as in Cucumber: the sentence
and the code that checks it are written together, so they cannot drift apart.

## The three words

| Word | What it is |
|------|------------|
| `feature(name) do … end` | `describe` under another name: a group of scenarios, with the same hooks |
| `scenario(name) do … end` | `test` under another name: one case of the feature |
| `step(sentence) do … end` | one sentence of a test, and the code that makes it true |

`feature` and `scenario` behave exactly like `describe` and `test` — nesting, `before_each`,
`--filter`, `pending`, the VM engine — and may be mixed with them. `step` works in any test,
`it` and `specify` included.

A step runs its block and returns what the block returns. When the block fails, the test fails
as it would have without the step, and the console names the step before the error:

```
✗ A payment the bank refuses leaves the call open
→ in step "When the bank refuses the payment": expected "refused", got "accepted"
```

Write the "Given / When / Then" into the sentence itself — in any language. `when`, `then` and
`and` are reserved words, so they cannot be the names of functions.

Steps may be nested; the report indents them. A step needs a literal sentence to be listed as
*not reached* when an earlier one fails — the runner reads those from the source.

## References: `ref:`

`ref:` ties a feature or a scenario to what it checks — a ticket, a user story, a requirement —
in whatever tracker the team uses:

```soli
feature("Invoices", ref: "PROJ-12") do
  scenario("A credit note cancels an invoice", ref: ["PROJ-31", "PROJ-32"]) do
    # …
  end
end
```

A feature's references apply to every scenario in it. `ref:` works on `describe`, `context`,
`test`, `it` and `specify` too. Like the names, it is read before the file runs, so it must be a
string literal or an array of them.

To turn references into links, give the tracker's URL in `soli.toml`, with `{ref}` where the
reference goes:

```toml
[test]
ref_url = "https://yourcompany.atlassian.net/browse/{ref}"   # Jira
# ref_url = "https://github.com/acme/shop/issues/{ref}"      # GitHub, with ref: "123"
# ref_url = "https://gitlab.com/acme/shop/-/issues/{ref}"    # GitLab
```

## Reports: `--reporter`

```bash
soli test --reporter=html                    # tmp/test-report/index.html
soli test --browser --reporter=html,junit    # with the browser specs, and JUnit XML
soli test --reporter=markdown --report-dir=public/acceptance
```

| Format | File | For |
|--------|------|-----|
| `html` | `index.html` | people: one page, no code, failures open, screenshots inline; works offline and as an attachment |
| `markdown` (`md`) | `report.md` | pasting into an issue, a merge request, a wiki page |
| `junit` (`xml`) | `junit.xml` | CI: GitLab's merge request widget, GitHub Actions test reporters, Jenkins, Jira test-management imports |
| `json` | `report.json` | your own tooling |

Every test of the run is in the report, steps or not: a `describe`/`it` suite appears as
scenarios without steps. Pending and skipped tests are listed as *not run*, with their reason.

In a browser spec, a failing step is captured as a PNG of the page at that moment, embedded in
the HTML report.

The report is titled after `[package] name` in `soli.toml`; `[test] report_title = "…"` sets
another title.

Without `--reporter`, nothing is collected and nothing is written: `step` only names the step a
test failed in.

## Edge cases

A feature proves the case that works; its other scenarios should prove the cases that must
fail. The report lists, for each `feature`, which of those its passing scenarios covered,
deduced from what they observed while they ran, never from their names:

| Case | Covered when a passing scenario… |
|------|----------------------------------|
| Invalid input | received a 422 or a 400 |
| Not allowed | received a 401 or a 403, or was redirected to a sign-in page |
| Not found | received a 404 |
| Raises an error | caught the error it expected with `assert_raises` |
| What a refusal leaves | after a refused request, checked that a number did not change: `assert_eq(Payment.count, before)` |
| Boundaries | never deduced: the report asks to check them by hand |

A case no passing scenario showed is listed as *missing*, with what a run would have shown.
A failing scenario covers nothing, whatever it received. Only the responses of the request
helpers (`get`, `post`…) are seen, not the pages a browser spec visits, and a status that a
scenario checks (`assert_eq(res_status(response), 422)`) is not taken for a count.

The matrix is in the HTML and Markdown reports, and in `report.json` under `features`, each
case with its state (`covered`, `missing`, `to_check`), the scenarios that covered it and what
they received: what a person, or an agent, writes the next scenarios from.

The Markdown report also draws each feature as a Mermaid flowchart (its scenarios, their
steps, its edge cases), which GitHub and GitLab render in an issue or a merge request.

## Running one scenario: `--only`

```bash
soli test tests/browser/payment_spec.sl --only "Paying a call for funds › An owner pays the call of the quarter"
soli test --only "Paying a call for funds"     # every scenario of the feature
```

`--only` takes the path of a test, its suites then its name joined by ` › `, as the report
writes it, and runs exactly that test, or every test of the suite it names. `--filter` matches
part of a name: `--filter "Paying"` also runs "Paying twice".

## In the browser: `/__soli/tests`

Under `soli serve --dev`, `/__soli/tests` lists every feature and scenario of `tests/`, read
from the spec files without running them, each with its steps, its `ref:` links and the last
result it had: from `tmp/test-report/report.json` or from a replay, whichever is newer. It is
also in the dev bar's **tools** menu.

- **By theme.** The page lists the spec files by theme: their folder under `tests/`, or for a
  file right in `tests/` the first word of its name (`dossier_fees_spec.sl` goes with the
  other `dossier_` files). Each file shows how many tests passed, failed or did not run; a
  theme with a failure is open. A file's page shows its scenarios and their steps.
- **Search.** Words find the tests holding all of them in their file, their suites, their
  name, a step or a ref; the tabs keep the tests that failed, passed or did not run. A search
  shows the first 200 tests it finds.

- **Replay** runs one scenario, or **Replay all** a whole feature, with
  `soli test <file> --only "<path>"` in the application's folder, on the test database that
  `.env.test` names. The variables the server read from `.env` are left out of its
  environment, as in a terminal. Its page shows each step as it passes or fails, and the
  output of `soli test` when it ends. A browser spec's scenario can be replayed with the
  browser shown. One replay runs at a time: the runner resets the test database first.
  The last 50 are kept.
- **Diagram and edge cases** draws the feature in SVG (its scenarios coloured by their last
  result, their steps, its edge cases), lists its edge cases, and gives the same diagram in
  Mermaid, with a button that copies it.

The page exists only under `--dev`, for a request from this machine; otherwise it answers 404
and costs nothing. Replays write under `tmp/test-report/runs/`.

## In CI

```yaml
# GitLab
test:
  script: soli test --browser --reporter=html,junit
  artifacts:
    when: always
    paths: [tmp/test-report/]
    reports:
      junit: tmp/test-report/junit.xml
```

```yaml
# GitHub Actions
- run: soli test --browser --reporter=html,junit
- uses: actions/upload-artifact@v4
  if: always()
  with:
    name: acceptance-report
    path: tmp/test-report/
```

## Writing a ticket's acceptance criteria as scenarios

One scenario per criterion of the ticket, named with the criterion's own words, tagged with the
ticket's reference. Then the cases that must fail — invalid input, someone who may not do it,
something that does not exist, the boundaries — each a scenario of its own (see
[What a spec must prove](testing.md#what-a-spec-must-prove)). The report then answers the
question the ticket asked, criterion by criterion.

See also: [Testing](testing.md), [Browser Testing](testing-browser.md).
