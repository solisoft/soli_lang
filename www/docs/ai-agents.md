# AI agents in Soli projects

`soli new` scaffolds a project that's ready for AI coding agents (Claude Code, Cursor, Aider, Copilot CLI, Codex CLI, etc.) from the first commit. This page describes what ships and how to make use of it.

## What you get

Every fresh `soli new myapp` project includes:

| Path | Purpose |
|---|---|
| `CLAUDE.md` | Root agent guide — verification loop, generators, built-in capability index (need → builtin → `docs/` file), Ruby/JS habits that break, runtime traps, where code goes, style |
| `AGENTS.md` | Tool-agnostic stub pointing other agents to `CLAUDE.md` |
| `app/controllers/CLAUDE.md` | Controller-specific rules (auto-loaded models, named route helpers, mass-assignment) |
| `app/models/CLAUDE.md` | Model rules (don't override CRUD; safe `where`/`@sdbql{}` query forms) |
| `app/views/CLAUDE.md` | View rules (`<%= %>` escaping, locals, helpers, indent) |
| `app/middleware/CLAUDE.md` | Middleware shape and directive comments |
| `tests/CLAUDE.md` | BDD DSL, controller HTTP client, coverage gate |
| `db/migrations/CLAUDE.md` | Migration naming and `up`/`down` requirements |
| `.claude/settings.json` | Permissions allowlist for safe `soli` subcommands |
| `.claude/commands/soli-verify.md` | `/soli-verify` slash command — format check, lint, types, assertions and coverage |
| `.claude/commands/soli-test.md` | `/soli-test [path]` — run one spec or full suite |
| `.claude/commands/soli-resource.md` | `/soli-resource <name>` — scaffold a full RESTful resource |
| `.claude/skills/solidb/` | The `solidb` skill: SDBQL, the SoliDB HTTP API, index and search behaviour and the ORM → SDBQL mapping, each claim observed on a running server with the version noted. Loaded by Claude Code when the task is a query or a call to the database |

The per-directory `CLAUDE.md` files are picked up automatically by Claude Code as the agent works in that directory; you don't need to import them. Other agents read the root `CLAUDE.md` (and `AGENTS.md` as a fallback).

## The verification loop

For a continuous stream, use `soli ci --watch --json` and read each line as an independent report with its own `exit` code.

Add `--record` to keep local summaries across sessions. Read `soli ci --history --json` separately to inspect `runs[].coverage_delta_pp`, `runs[].slowdown` and `unstable_tests`. Missing comparisons are null. Treat suspected instability as a reason to investigate. The history command's exit code describes the read operation.

For a reproducible regression in trusted history, use `soli ci --bisect --good REF --bad HEAD --json`. Read `first_bad` and `last_good` only when `status` is `found`. The search follows first parents and assumes a single transition. See [regression searches](testing.md#find-the-commit-that-introduced-a-regression) for coverage and duration thresholds.

Add `--explain` to inspect `explanation.symbols` and `explanation.tests` at that boundary. Prioritize test files with `failed: true`. Other entries are static leads. Check `explanation.status` for incomplete analysis before drawing conclusions.

Add `--reproduce` to save a portable [regression scenario](testing.md#save-and-replay-a-regression). From the same project directory in a trusted checkout, pass `reproduction.file` as one argument to `soli ci --replay FILE --json`. A `reproduced` result confirms the original boundary even after switching branches.

After editing, run `soli ci --replay FILE --verify-fix --json`. Only `fix_verified` confirms the local suite passed the recorded criterion after reproducing the regression. Inspect `reason` and `worktree.missing_tests` when available. A `not_reproduced` result skips the local run.

For repairs that should preserve test expectations, add `--strict`. Read `violations` for changed assertion statements, new returns, fewer successful assertions or new coverage exclusions. Static checks can reject the edit before `worktree` is available.

Use `soli test --mutation --file app/services/shipping.sl --dry-run --json` to preview a focused [mutation test](testing.md#mutation-testing). For a pull request, preview with `soli test --mutation --changed --base origin/main --dry-run --json` and check `candidates` before running. Replace `--dry-run` with `--suggest` to execute and get test ideas. Use `--jobs 4` to run up to four mutations at once when tests can safely share external resources. For deterministic tests, add `--cache` to reuse conclusive mutations and inspect `cache.hits` and `cache.misses`. Add `--record` to track scores, then read `soli test --mutation --history --json` without executing tests. Use `--fail-on-regression` to block a lower score against the latest comparable record. To compare without local history, use `--baseline origin/main --fail-on-regression` with a trusted ref. Both suites run against current sources. Check `git_baseline` for the pinned commit, score and outcome changes. A `regression_check.status` of `no_baseline` means the comparison was skipped. Combine with `--min-score` for an independent minimum. Use `--fail-on-new-survivors` to block lost detections even if the score improves. Check `new_survivors_check.status` for `no_baseline` and inspect rows marked `new_survivor`. Add `--explain` to compare observed failures against a trusted Git baseline or a prior `--record --explain` run. Inspect `explanation.tests` before attributing a lost detection to a specific edit. For interactive sessions, `--watch --json` emits one report per pass. Use the per-pass `exit` field and stop the process when done. To share an offline review, add `--report html` and use the path in `html_report`. Use `--verify-suggestions` on trusted projects to run generated assertions in temporary copies. Look for `suggestion.verification.status` equal to `verified` to find examples that detect a survivor. Use `--export-suggestions` to verify and write a reviewable spec outside the suite. Read `suggestion_export.path` from the current report because earlier files can remain in `tmp/`. A null path means no examples qualified. To preview adding tests, use `--apply-suggestions --dry-run` on trusted projects. This runs the full suite with the proposed file in a temporary copy. Review `suggestion_apply.source` before applying without `--dry-run`, then rerun mutation testing to measure the resulting score. Use `--verify-improvement` to replay the same mutations with the proposed tests. Combine it with `--apply-suggestions` to require at least one new detection with no losses. Check `improvement.status` because `no_suggestions` can exit successfully without a comparison. Use `--target-score 90 --json` to select and verify assertions for a target on the current mutation selection. Inspect `target_score.status` and `suggestion.selected_for_target`. Only `met` produces a new spec when combined with export or application. Use `--optimize-suggestions` on a focused selection to try removing redundant assertions. Each trial can replay the full mutation selection. Inspect `optimization.removed` and `improvement.after` before adoption. Use `--budget 60s --cache` to limit a pass and retain completed verdicts. On `budget_exhausted` inspect `budget.completed` and `budget.pending` before retrying with the same cache and more time. For deterministic tests, use `--resume` on both passes to reuse completed suggestion checks and proposal replays too. Inspect `resume.matched` and `resume.replays` after restarting. Check any `suggestion.assertion` against the specification before using it. Use `suggestion.test_sites` to locate existing calls. Inspect `mutations` entries with `status` equal to `survived` and add a behavioral test when the replacement changes the expected result. A null score is inconclusive.

Use [`soli ci --plan --json`](testing.md#preview-a-ci-run) to inspect checks, thresholds and selected files before execution. Add [`--explain`](testing.md#explain-a-ci-plan) for profile signals, threshold sources and mutation policy. Follow `test_plan.reasons[file]` for affected test evidence. Treat `scope: "ci_plan"` as a preview. Require an actual CI run for verification.

Use [`soli ci --plan --compare fast strict --json`](testing.md#compare-ci-profiles) to compare two previews. Read `diff.tests.added` for additional test files and `diff.mutation.selected_delta` for the change in mutation count. The `left` and `right` plans preserve the full selections.

Preview [`soli ci --calibrate --plan --json`](testing.md#calibrate-adaptive-ci) before collecting local timings. Omitting `--plan` runs up to nine CI passes by default. Check `profiles[].runs[].failures` and the exit code before relying on the estimates.

Add [`--estimate`](testing.md#estimate-ci-duration) to a plan to read local timing medians. Check `estimate.total.samples` and `confidence` before using `median_ms`. A null estimate means no comparable duration is available. The comparison field `diff.estimated_delta_ms` uses right minus left.

Use [`soli ci --plan --recommend --budget 2m --json`](testing.md#recommend-a-ci-profile-within-a-budget) for a time-constrained preview. Check `recommended_profile` for null and inspect `candidates[].reason` before selecting a profile. Required project checks still apply.

Use [`soli ci --plan --adaptive --budget 2m --json`](testing.md#run-adaptive-ci) to preview the choice with project requirements enforced. Omit `--plan` to execute. The default fallback stops with exit 2 if no compatible profile qualifies. Check `adaptive.selected_profile` and `adaptive.reason` in the report.

Read `profile`, `profile_source` and `profile_auto` in the CI report. Use `soli ci --profile strict --json` for all eligible tests and `--profile standard` for normal affected-test selection. The [fast profile](testing.md#choose-a-ci-profile) skips mutations unless explicitly configured for that profile.

Check `soli.toml` for [CI mutation testing](testing.md#configure-mutation-testing-in-ci). When enabled, find the `mutation` step by ID and read its actual `score` separately from `improvement.after`. A skipped step has no score. The mutation check uses the full suite and can increase CI runtime.

For a branch, run `soli ci --base main --json`. Add `--report-dir tmp/ci` to save `report.json`, `soli.sarif` and `junit.xml` from the same run. It checks formatting, lint and types across the project and executes the affected tests in a temporary copy. Check `test_plan.mode`, `test_plan.fallback_reason` and the four entries in `steps`. An unavailable comparison or a coverage threshold selects the full eligible suite. See [continuous integration](testing.md#continuous-integration-with-affected-tests) for prerequisites and exit codes.

The MCP tool `ci` executes trusted project tests and requires `{"confirm":true,"base":"main"}` for this example. Omit `base` to use local changes. Use `test_plan` to inspect candidates without executing tests.

Run `soli verify --changed --json` at the trusted project root. Add `--base main` to include committed work since the merge base. Git scope lists staged and unstaged changes, relevant untracked files, deletions and rename paths. An unchanged tree returns `unchanged` with no checks. Run `soli verify --json` for independent full CI.

Every nonempty change runs the full project. Formatting uses `fmt --check`. The next steps run lint, type checking with views and strict tests with required assertions. The generated `/soli-verify` also sets `--coverage-min 90`. A higher [test] coverage_min in soli.toml takes precedence. Apply formatting separately and check changed pages in a browser.

Each run uses a temporary copy and a private SoliDB on loopback. Install `solidb` on PATH or set `SOLI_TEST_SOLIDB` to its binary. The verifier omits hidden files, including project env files, build output, and the storage, vendor, tmp, coverage and log directories at the project root (`app/models/vendor/` is checked). Each Soli source left out that way is listed in `omitted` with the reason `excluded_directory`. It creates a fresh test configuration and clears inherited application credentials. Only run trusted tests. A disposable copy does not restrict process or network access. Set up any additional services separately.

Schema 1 returns the binary identity, scope, selection, changes, step outcomes, counts, elapsed milliseconds and diagnostics. Exit 0 means verified or unchanged, 1 means a code failure and 2 means incomplete. An absent base, unavailable database, missing report, pending tests or empty suite cannot pass. Inspect every step even on exit 2. Raw test logs and source lines are omitted. Use `--baseline previous.json` to label existing diagnostics by code, file and enclosing symbol. Matching never turns a failed check green.

Use `soli inspect symbol app/services/shipping.sl 12 9 --rename quantity --json` to preview a local rename without changing files. Omit `--rename quantity` for lookup alone. The MCP tool `inspect_symbol` accepts `file`, `line`, `column` and an optional `rename`. Lines and columns start at one and columns count Unicode scalar values. The report lists the declaration and all occurrences in this file, including the declaration. Each `byte` offset starts at zero. Exit 2 with `unsafe_rename` means the proposed name failed validation. Review callers in other files separately.

## Inspecting an application

Run these commands from the application root. Start with the summary to see how large the project is, then follow a specific controller or export the whole graph.

```bash
soli inspect app --summary --json
soli inspect app --file app/controllers/users_controller.sl --json
soli inspect app --json > app-graph.json
```

All three return project-wide counts in `summary`. Use `files_by_role.controller` to count controller files, including those that define actions as functions. The `controller` count in `nodes_by_kind` counts controller classes. Missing counts mean zero. Files without a known role contribute to `files` only.

The full and file reports also contain `nodes` and `edges`. Each edge joins a `from` key to a `to` key in the same report. With `--file`, the graph includes the file's symbols and all direct incoming and outgoing links. For transitive callers use `soli impact`.

For example, list the literal routes and their handlers with the following command.

```bash
jq -r '.nodes[] | select(.kind == "route") | [.name, .qualified_name] | @tsv' app-graph.json
```

Inspection reads local sources under `app/`, `config/` and `lib/`. It requires no database, runs no application code and omits source snippets, signatures, comments and embeddings. File names, identifiers and route paths are visible. Check `parse_failures`, `skipped_links` and `unresolved_calls` before relying on the graph. Generated routes and dynamic calls can be missing. Exit 2 indicates an incomplete analysis, including a project with no indexed sources. When a file fails to parse, the report still includes the usable parts of the graph.

The MCP tool `inspect_app` returns the summary by default. Pass `{"file":"app/controllers/users_controller.sl"}` for direct neighbors or `{"full":true}` for the whole graph.

### Inspecting a model

```bash
soli inspect model User --json
soli inspect model User --json | jq '.model.attributes, .model.associations, .routes'
```

Pass a class name, including its namespace when needed. The MCP equivalent is `inspect_model` with `{"name":"User"}`. Inspection uses the local syntax tree and code graph without connecting to a database or executing callbacks.

The `model` object records the class location, superclass, inferred collection, literal table name, methods, associations, validations and callbacks. It describes declarations in this class. Inspect the superclass separately for inherited behavior. Validation entries list option names. Default values and validation expressions are omitted.

Each attribute records its source line and the strongest available `evidence` in the order below.

| Evidence | Meaning |
| --- | --- |
| `declared` | Instance field, with its type when available and a flag for a default |
| `validated` | Named by a literal `validates` call |
| `assigned` | Written through `this` or an instance variable, including literal keys passed to `this.update` or `this.save` |

These are static hints. A document can contain additional fields, and a field used by a method may be transient. Association targets follow literal class overrides or naming conventions. Polymorphic targets can be null.

Use `dependencies` for direct outgoing links. Follow `dependents` and `routes` for the reverse paths starting at the class and its methods. The command returns exit 2 for an unknown or ambiguous class, a class outside the model hierarchy, or an incomplete parse.

### Following a request through the application

```bash
soli inspect route GET /users/:id --json
soli inspect route DELETE /users/:id --json | jq '{action, models, reads, writes}'
```

Use the declared pattern, including the colon or wildcard, and quote wildcard paths in the shell. The MCP equivalent is `inspect_route` with `{"method":"GET","path":"/users/:id"}`. The lookup accepts GET, POST, PUT, PATCH and DELETE without regard to case. It matches the path exactly against literal single-line declarations in `config/routes.sl`. It never sends a request or runs the router.

Start with `route` for the declaration and `action` for the handler's file and line. The lists `models`, `views`, `reads`, `writes` and `redirects` summarize reachable code. Reads and writes list collection names. Use `nodes` and `edges` to follow calls and rendering through helpers and partials. For a database edge, `relation` identifies the operation and `line` locates it. A resolved redirect ends the trace at the target route. Inspect that route separately to see what the next request can do.

This is static analysis. It can include multiple branches, miss dynamic dispatch and omit middleware or callbacks. An empty list of writes does not guarantee a read-only request. The unresolved call count and parse failures apply to the whole project. Missing or duplicate declarations, unresolved actions and parse failures return exit 2.

### Reviewing security declarations

```bash
soli inspect security --summary --json
soli inspect security --json
```

This local inventory reads the same sources as `inspect app`. It never executes a request, loads a database or calls a policy. The MCP tool `inspect_security` returns the summary by default. Pass `{"full":true}` to include source locations and route evidence.

- `middleware` lists middleware functions, their order and the server's `global_only` and `scope_only` directives. Each route lists the literal names in its enclosing `middleware(...)` blocks separately. Those names are sorted for comparison. Consult [middleware ordering](middleware.md) for runtime behavior.
- `before_actions` lists controller hooks declared in static blocks. An empty action list means no filter was written. A null list means the filter could not be resolved. Check inherited hooks on the parent controller separately.
- `policies` lists policy classes and predicate names. `function_calls` locates explicit calls to `authorize`, `policy_for`, `forbidden`, `current_user`, `signed_in?`, `authenticate`, `authenticate_api_token` and `require_second_factor`. The summary also counts calls inside recognized hooks.
- `model_protections` lists literal fields in `encrypts` and literal arrays returned by `audit_redacted`. Route reads and writes refer to those models' collections. A collection operation alone cannot establish which field was accessed.
- `routes` follows static calls from each recognized action. Check `action_resolved` and `dynamic_middleware_lines`. Duplicate declarations appear in `ambiguous_routes` and are excluded from route details. Duplicates and parse failures return exit 2.

A successful inventory means the analysis ran. It does not certify enforcement. Helper calls can be conditional, identity lookups can return nil, and custom guards or generated routes can be absent. Verify access decisions with application tests. Reports include names, paths and field identifiers. Treat them as project metadata.

### Finding tests for a change

```bash
soli inspect tests --summary --json
soli inspect tests route GET /users/:id --json
soli inspect tests model User --json
soli inspect tests --file app/controllers/users_controller.sl --json
soli inspect tests --changed --json
soli inspect tests --changed --base main --json
soli inspect tests --json | jq '.routes | keys[] as $r | select(.[$r] == []) | $r'
```

The full report maps each declared route and model to a list of test file and line references. An empty list means no match was found. The top-level `test_files` lists unique candidates for the selected scope. The summary counts all discovered test files separately from selected files.

Soli parses `.sl` files under `tests/` and `*_spec.sl` under `app/features/`, skipping links and excluded directories. It recognizes direct model member access such as `User.find(id)` and calls to `get`, `post`, `put`, `patch` and `delete`. Query strings and fragments are ignored. A `:parameter` matches one nonempty path segment. When several patterns match, the call stays unassigned. A reference marked `inferred_path` assumes each interpolated or concatenated variable fills a whole parameter segment, as in `get("/users/" + user.id)`. It cannot verify the value at runtime. A `literal_path` has a known path. Dynamic and ambiguous request counts are project-wide. The inferred count is a subset of dynamic requests. Wildcards, wrappers and indirect model references can be missed. References may occur in setup or unused code. Use coverage from a test run to check actual execution.

The file filter follows the current impact graph to routes and includes models defined in that file. The Git filter considers staged, unstaged and untracked files, including changed tests. It uses the current tree only. Check `unindexed` for missing files such as deletions. Missing files, duplicate declarations and parse failures make the report partial (exit 2).

Use the read-only MCP tool `test_plan` or `soli test --affected --dry-run --json` to preview the [runner’s file selection](testing.md). Pass `{"explain":true}` for evidence or `{"browser":true}` to include browser specs. Use `{"base":"main","explain":true}` to include branch commits and local changes. The CLI equivalent is `soli test --affected --base main --dry-run --explain --json`. Read `revision` for the common ancestor. If the checkout lacks the reference or enough history, the plan falls back to the full suite with `missing_base`. Check `mode`, `fallback_reason` and `test_files` before scheduling a run. A successful preview provides no test results.

To run the candidate files locally, use `soli test --affected` from the project root. Add `--explain` for dependency chains and fallback details on stderr. The [test runner](testing.md) falls back to the full eligible suite if any changed source lacks a matching spec or the selection is incomplete.

The MCP tool `inspect_tests` defaults to the summary. Use `{"full":true}`, `{"changed":true}`, `{"changed":true,"base":"main"}`, `{"file":"app/models/user.sl"}`, `{"model":"User"}` or `{"method":"GET","path":"/users/:id"}`.

## Context and diagnostic help

Run `soli context Invoice --budget 2000 --json` or pass a project-relative source file. The budget limits compact JSON bytes, from 256 to 1000000. Soli rebuilds the graph in memory, extracts literal routes without executing routing code, and adds inferred references, examples and refusal tests. Inspect `evidence` and `omitted`. Dynamic routes and calls can be missing. Definitions include signatures and source coordinates.

Run `soli impact app/models/invoice.sl --json` from the project root to trace callers and other dependents across files. The command builds a local graph from `.sl` and `.slv` sources under `app/`, `config/` and `lib/`. It requires no database or embedding key and never runs the router.

Each entry in `dependents` gives one shortest path back to the input. A direct caller has `depth: 1`. A literal route pointing to that caller has `depth: 2`. Follow `via` to see the next symbol toward the input. Line zero means no source location was recorded. Cycles do not repeat symbols.

This is a static estimate. The graph excludes tests and skips symbolic links listed under `skipped_links`. The graph follows literal partial and component names. It also recognizes a controller function that directly passes its first parameter to `render` in a single statement. Dynamic calls and generated routes can be absent. Use `soli context` to find example tests. Check the project-wide `unresolved_calls` count even on exit 0. Exit 2 means the analysis was incomplete. If parsing failed, `parse_failures` lists the files and the remaining results are partial.

Use `soli explain E0401 --file app/models/invoice.sl --json` to locate matching diagnostics. Locations include one-based line and column, byte ranges and related labels when the checker supplies them. Omit the file for general help. No automatic edits are applied.

### Reviewing Git changes

```bash
soli impact --changed --json
soli impact --changed --base main --json
```

The first command includes staged, unstaged and non-ignored untracked changes. The second also includes commits since the common ancestor of HEAD and `main`. Both trace dependencies in the working tree (`current`) and in the committed tree at `revision` (`previous`). This keeps callers of deleted or renamed symbols visible. Before the first commit, `previous` is null. The command leaves the index and working tree untouched.

Read `changes` for Git status and `files` for the source paths selected from both sides of renames. Each graph lists its selected `sources`, distinct affected `routes` and the nearest dependency chain for each dependent. For example, after deleting a model, check `previous.routes` for endpoints that might still need the old model. The analysis starts from whole files, so editing the router includes all recognized routes. Intermediate index versions contribute paths only.

With no selected source files the result is `unchanged`, even if documentation changed. A missing base, a parse failure or a selected path absent from both graphs (`unindexed`) returns exit 2. Run `soli verify --changed` separately to test the application.

## Advisory review

Run `soli doctor --ai --json` to look for deliveries counted after a rescued error, bulk deletions on uploader models and temporary files with questionable cleanup. These source patterns are advisory. Review the confidence, reason, remedy and suggested test in each finding. Dynamic aliases, multiline expressions and unrelated cleanup in the same function can affect the results.

The local MCP server exposes `context`, `impact` (pass `file` or `changed: true` with optional `base`), `doctor`, `explain` and `verify` alongside the running-server tools. Verification runs project code and requires `confirm: true`. Use `changed: true` to opt into Git scope.

## Seeing the running server (`soli agent`)

The guides above tell an agent how to write Soli; they cannot tell it what the
app just did. `soli agent` can: it is a local MCP server that attaches the agent
to the running `soli serve --dev`, so it reads the recent requests with their
queries and N+1 alerts, the open error groups, replays a request after a fix,
runs the one spec it touched, and asks which functions are worth compiling
([`zeus_suggest`](zeus.md#find-what-to-write-in-zeus)).

```json
{
  "mcpServers": {
    "soli": { "command": "soli", "args": ["agent"] }
  }
}
```

Put that in `.mcp.json` at the app root (Claude Code) or your client's MCP
settings, and start `soli serve . --dev` before the agent session. Tools,
safeguards and the discovery file are described in
[Debugging → Attaching a coding agent](debugging.md#attaching-a-coding-agent-soli-agent).

## Slash commands

| Command | What it does |
|---|---|
| `/soli-verify` | Runs the full pre-merge check (format check, lint, types and tests with coverage gate) |
| `/soli-test [path\|all]` | Runs one spec for fast feedback or the full suite with coverage |
| `/soli-resource <singular>` | Scaffolds model + migration + controller + views + route + spec |

`/soli-resource post` prefers `soli generate scaffold post` (model, controller, views, migration, routes, and a controller E2E spec under `tests/controllers/`), then `soli db:migrate up`. If you need pieces one at a time instead: hand-write the model, `soli db:migrate generate create_posts`, hand-write the controller, add `resources("posts")`, and stub views/specs. It pauses after the model/migration exist so you can fill in fields and validations before continuing.

## Permissions

`.claude/settings.json` pre-allows the safe, read-only-or-sandboxed `soli` subcommands an agent uses constantly: `soli lint`, `soli test`, `soli serve`, `soli generate`, `soli db:migrate`, `soli run`. This removes the per-prompt approval tax without granting blanket access. Destructive things (`git push`, package mutations, anything outside the project) are deliberately left to require explicit approval.

## Keeping docs up to date (`soli update docs`)

Agent guides and the language reference under `docs/` are **embedded in the
`soli` binary** at compile time (from the soli_lang git tree). After you
upgrade soli, refresh an existing project so those files match the current
release:

```bash
# From the project root
soli update docs

# Or point at a project path
soli update docs ./myapp
```

This rewrites:

- Root `CLAUDE.md` and `AGENTS.md`
- Per-directory `CLAUDE.md` files under `app/`, `tests/`, and `db/migrations/`
- `.claude/settings.json` and `.claude/commands/*`
- The whole language reference tree under `docs/` (repo-internal
  `docs/**/CLAUDE.md` files are still skipped)

**Custom edits in those paths are replaced.** Keep project-specific recipes in
a separate file you own (or re-apply them after `update docs`).
`.claude/settings.local.json` is never touched.

Typical flow after a soli upgrade:

```bash
soli update                 # self-update the CLI (no args)
soli update docs            # refresh this project's agent guides + docs/
```

## Migrating an older project (first-time agent kit)

If the project was created before agent scaffolding existed, `soli update docs`
is enough — it creates any missing host directories and writes the full kit.
Then run `/soli-verify` to confirm nothing
regresses.

## Customizing

The shipped files are starting points — edit them to fit project conventions,
knowing `soli update docs` will overwrite them. Common additions that survive
an update:

- **Project-specific notes** in a file you control (e.g. `docs/project.md` or
  `AGENTS.local.md`) and a one-line pointer from root `CLAUDE.md` that you
  re-add after updates.
- **Stop hook** in `.claude/settings.local.json` (not the shipped
  `settings.json`) to auto-run `soli lint` after the agent stops editing.
- **Extra slash commands** under `.claude/commands/` with **your own names** —
  only the three `soli-*.md` commands are rewritten.

Don't store secrets or environment-specific paths in the shipped
`.claude/settings.json` — that file is committed. Use
`.claude/settings.local.json` (gitignored) for per-machine overrides.
