# Soli Lang

Soli is a Ruby-like language and MVC web framework, written in Rust: interpreter,
bytecode VM, ERB templates, ORM (SoliDB, Postgres, MySQL, SQLite, D1), `soli serve`.

**Writing Soli code** (specs, docs examples, scaffold templates, `www/`): load the
`soli-lang` skill (and `solidb` for SDBQL). This file does not repeat the language;
it covers working *in this repository* and what has gone wrong here before.

## Map

```
src/interpreter/                 builtins, class/ORM runtime and operators the VM calls (no engine of its own)
src/vm/                          bytecode compiler + VM: the only engine since 3.2
src/template/                    ERB engine: every view is compiled for the VM
src/serve/                       HTTP server, dev bar, /__soli/* pages, router, CSRF, caches
src/scaffold/templates/          what `soli new` writes (embedded at build time)
crates/soli-syntax               spans, AST, lexer, parser
crates/soli-core                 Value, Environment, RuntimeError, value JSON/stringify
crates/soli-stdlib, soli-crypto  pure builtins (no interpreter access)
crates/soli-db, soli-solidb      adapters, pool, SQL compiler, tenancy; SoliDB clients
crates/soli-types, soli-lint, soli-fmt, soli-template-parser, soli-xml, soli-platform, …
pdf/  yaml/                      workspace members too (one root Cargo.lock)
edge/  fuzz/  playground/        excluded from the workspace, each with its own Cargo.lock
tests/*.rs                       Rust integration tests;  tests/**/*_spec.sl  Soli specs
www/                             docs site (a Soli app), www/docs/*.md shipped into every app
bench/engine-parity/             VM vs the recorded answers of the removed tree-walker (CI job `engine-parity`)
```

Workspace-wide commands need `--workspace` (clippy, `test --lib`) or `--all`
(`fmt`): from the root, a bare cargo command covers the root package only.

## Commands

| Goal | Plain cargo | With `rbuild` on PATH (preferred) |
|---|---|---|
| build | `cargo build --release` | `rbuild lang` → `target/remote/release/soli`, linked first on PATH |
| fmt + clippy + unwrap ratchet | `cargo fmt --all --check && cargo clippy --workspace --exclude soli-pdf --exclude printpdf --all-targets -- -D warnings && scripts/lint_unwraps.sh` | `rbuild check lang` |
| Rust tests (everything CI runs) | `cargo test --workspace --exclude printpdf --no-fail-fast` | `rbuild test lang --profile ci --workspace --exclude printpdf --no-fail-fast` |
| some Rust tests | `cargo test --test name` | `rbuild test lang --profile ci [--test name \| --lib -- filter]` |
| Soli specs | `soli test tests/` | `rbuild soli lang test [path]` |
| audit | `cargo audit --deny warnings` | `rbuild audit lang` |
| docs site specs | `cd www && soli test` | `rbuild soli lang/www test` |

With `rbuild` present, never compile locally (no `target/` here; minutes vs ~80 s).
`rbuild` rsyncs the tree with `--delete`: edits made on the build server are wiped by
the next call. `release` ≠ shipped binary: Linux ships `[profile.dist]` (fat LTO),
profile-guided on amd64 (`scripts/pgo/build.sh`; weekly in `pgo.yml`);
benchmark with `rbuild --faithful lang` or `scripts/bench.sh` (neither uses a profile).

## A green run is not proof — known blind spots

- **Read the exit code of the whole run**, keep the full log, never `| head` the live
  output: cargo stops at the first failing test binary, so the ones after it never ran.
- **DB-backed tests skip silently and still say `ok`.** `.sl` specs calling
  `requires_solidb()` skip without a SoliDB; Postgres/MySQL adapter tests skip without a
  server. `SOLI_REQUIRE_DB=1` turns a skip into a failure (CI sets it). Touching the
  ORM/query path → run the specs against a live SoliDB
  (`SOLI_TEST_SOLIDB_HOST=http://127.0.0.1:PORT SOLIDB_USERNAME=… SOLIDB_PASSWORD=…`)
  and say in the commit how they ran. A test database kept between runs keeps its
  indexes: specs must not assume a fresh one. CI runs `soli test --strict --max-pending N`:
  lower N when a pending spec is fixed.
- **`rbuild check` does not cover**: `cargo audit` (new advisories turn `main` red
  overnight); CI's newer stable clippy; Windows (`windows-check`: compare normalised paths,
  not Unix literals). It does run the wasm32 check of `edge/` (code under `src/` that names
  a `#[cfg(not(target_arch = "wasm32"))]` module breaks CI `edge` and the cf deploy).
- **Ignored and pending tests name their card**: `#[ignore = "… (#1234)"]`
  (`scripts/lint_ignored_tests.sh`), `pending("bug #1234: …")`. CI runs
  `scripts/stale_pendings.sh <soli>`: a pending bug whose spec passes fails it.
- **Test counts have floors** (`tests/floors.txt`, read by CI through
  `scripts/test_floor.sh`): raise one when adding tests; lower it only in the commit that
  removes them.
- **`rbuild test lang` alone tests the root package**: the crates' unit tests need
  `--workspace` (a red `soli-core` test reached `main` on 2026-12-02 that way).
- **A Rust test that needs a service** skips through `platform::test_skip::skip`, never a
  bare `return`: CI sets `SOLI_REQUIRE=all,-es`, so a missing service fails.
  `SOLI_SKIP_REPORT=<file>` lists what was skipped.
- **The runner itself** is checked by `tests/test_runner_canaries_test.rs` (specs that must
  fail). A new way for a spec to fail gets its canary there.
- **A test that passes may see nothing.** `scripts/mutants.py GROUP` (cargo-mutants) and
  `scripts/mutate_sl.py` change the code one place at a time; what no test notices is in
  `tests/mutants/*.txt` and `tests/mutants_sl.txt`, a ratchet run weekly
  (`.github/workflows/mutants.yml`). The encryption, CSRF, session and sign-in groups list no
  survivor without a reason. `scripts/mutants.py diff` runs what a change touched, on a
  build machine only: each mutant is a build.
- **Served-app tests**: a port from binding `:0` can be handed to the next test before
  the first server binds it; use a helper that never returns a port twice.
- **One engine, several ways in.** The tree-walker was removed in 3.2 (`--tree` and
  `SOLI_ENGINE=tree` only warn); comments that say "both engines" are history.
  `bench/engine-parity/sweep.sh` compares the VM with the answers it left in
  `expressions.expected`: a new line in the corpus needs its answer there.
  What still runs two ways is a component block: a frame of the page's VM in production,
  a VM of its own in `--dev`. Test a template change in both
  (`src/template/compose_tests.rs` does). A native that calls back into Soli code may
  land on another pooled VM: go through `vm::ambient`, which lends it the caller's open
  variables and what is left of the frame limit.
- **Performance claims need an end-to-end number.** Micro-benchmarks move ±40 % on
  untouched code between builds (code layout). Compare `dist` builds A/B/A/B with
  `scripts/bench.sh` (`BENCH_PATH=/route` for a DB route) before keeping an optimisation;
  a 2026-11 batch of "optimisations" measured −5.5 % req/s and was reverted.

## Git and the shared working tree

- Other sessions edit this tree at the same time. **Stage explicit paths**, never
  `git add -u` / `-A`; `git status -s` and `git diff --cached --stat` before each commit
  (a swept-in WIP file once broke every CI job on `main`).
- Commit or push only when asked. If the tree holds someone else's WIP, do release or
  multi-file work from a `git worktree` on `origin/main`, not by stashing theirs.
- **Lockfiles**: the untracked `.cargo/config.toml` patches `eui-*` to `../eui`. A
  `cargo update` run inside the tree adds `[[patch.unused]]` to `Cargo.lock` and can
  rewrite `fuzz/Cargo.lock`. Run it from outside the tree (`--manifest-path`), or strip
  those entries. A dependency bump moves `Cargo.lock`, `edge/Cargo.lock` and
  `fuzz/Cargo.lock` — and only that dependency.
- A direct dependency with a RUSTSEC *vulnerability* is upgraded, not waived;
  `.cargo/audit.toml` says when a waiver is allowed.

## Where a change has to land twice

| You change… | Also update |
|---|---|
| anything a Soli user sees | `www/docs/<topic>.md` **and** `www/app/views/docs/**/*.html.slv` (hand-written, not generated); `CHANGELOG.md`; the docs-site changelog's **Unreleased** section (`www/app/views/docs/getting-started/changelog.html.slv`); `comparison.html.slv` if a capability claim moves |
| behaviour an app author relies on | the `soli-lang` / `solidb` skills (`~/Work/soli/skills`, own repo: commit + push there; delete warnings about traps you removed); say in the commit which entries changed, or that none needed to |
| the solidb skill | `scripts/sync-solidb-skill.sh` (copy shipped by `soli new`; `--check` in CI) |
| a new docs page | route + `docs_controller` action + `www/app/helpers/docs_nav.sl` + `www/public/js/search-index.json` (edit as text) + a row in `src/scaffold/templates/CLAUDE.md`'s index |
| a TextMate grammar | `editors/grammars/` only, then `scripts/sync-grammars.sh`; keywords must equal the lexer's reserved words |
| `src/serve/eui/` or `eui*` builtins | `../eui`: `spec/*.md` first, `doc/docs/eui/*.md`, the clients; `www/docs/` copy via `scripts/sync-docs.sh` only |
| a scaffold template | the `soli new` output tests (`rbuild test lang --lib scaffold`) |
| the language: an AST variant (`ExprKind`, `StmtKind`, an operator, a pattern…), a lexer keyword, a template node, or what an existing construct does | a case in `tests/_context_matrix/` (`cases_*.sl`, `fixtures.sl`, `views/`): `context_matrix_test` runs it as a script, a spec, under `soli serve` / `--dev` in helpers, views, controllers, services, components and LiveViews, and fails on a construct no case uses. Only what cannot run there goes in `uncovered.txt`, with why (a bug: its card) |

`www/docs/internals/*.md` are Markdown views: no parallel `.slv`. Code blocks use `#`
comments, never `//`.

### Changelog detail

Keep the Unreleased sections in `CHANGELOG.md` and the docs site in sync.
Review the changes since the latest release and group entries by area. Give
each distinct user-visible fix its own short entry with the affected command
or API, when it matters, and the observable result. Include a small example
when it clarifies the change. Check the rendered changelog page after editing,
including the Unreleased block and release pagination.
Use a single summary paragraph, then an `h3` and a list per area. Start entries
with `<li><strong` so the home page can extract its highlights. Link each entry
to the relevant docs section and keep a matching link in the Markdown file.
Verify the targets and the home page card when changing the section.

## Code traps in this codebase

- `/__soli/*` dev pages are answered in the async handler, before any worker: app
  helpers and component classes are not loaded there unless the handler loads them.
- A has_many accessor is a re-querying, chainable QueryBuilder: never serve a
  preloaded array from it (`.where`, `.count`, `.create` must hit the query).
- A layout must see the names its view assigned, whichever engine rendered the view.
- `Model.find` raises (404 for the request); `find_by` / `first_by` return `nil`.
- Per-tenant databases resolve in `db::tenancy`, hooked into
  `registry::with_active_spec`: pools and per-URL caches split per tenant through it.
- `--dev` only: `X-Soli-Route` / `X-Soli-Request-Id` / `X-Soli-Render-Us` headers, the
  request snapshots in `serve::dev_store` behind `/__solidev/request/:id`. Nothing of it
  may cost anything in production.
- Errors dropped outside tests (`let _ = f()`, `.ok();`, `Err(_) => None`…) are
  ratcheted per directory (`scripts/lint_swallowed.py`, `--list DIR`): handle it, or
  say why on the line or the one above: `// ignored: the peer is gone`.
- `unwrap`/`expect` are ratcheted per directory (`scripts/unwrap_baseline.txt`), tests
  included: write test helpers that return `Result` and use `?`.
- Don't `pkill -f` from a tool shell (it matches its own command line); kill by PID.

## Soli style (code, specs, docs, scaffolds)

Terse, Ruby-style; full rules and traps in the `soli-lang` skill. The ones reviews catch:
`@field` / `@method` not `this.` (except `static`, scope bodies, passing self); no `()`
on zero-arg method calls (`Post.all`) but keep them on bare functions
(`current_user()`); blocks `xs.map { |x| x * 2 }`, `fn(x) { … }` only for stored
lambdas, always with braces; implicit returns; a blank line after a guard clause; `nil`
not `null`; no `let` unless annotating; every controller action has a `# GET /path`
comment, helpers are `_private`. Ruby habits that break: a paren-less
`def name` whose body starts with `(` takes that line as its parameters;
`range(a, b)` leaves its end out (`a..b` includes it, `a...b` does not). Run `soli lint` and `soli fmt`.

## Releasing

`scripts/release.sh patch|minor|major` bumps `Cargo.toml`, `Cargo.lock`,
`edge/Cargo.lock`, `playground/Cargo.lock`, commits, tags, pushes. It refuses a dirty tree; then do the same
one-line edits from a worktree. Before tagging: `main`'s CI green
(`gh run list --workflow CI --branch main`), the user named the version. In the same
change, move the docs-site **Unreleased** entries into a new `<section id="vX-Y-Z">`
above it (curated, by area; `www/app/helpers/changelog.sl` slices on those sections) and
give `CHANGELOG.md` its version heading. The tag creates a draft release; it is
published once every check and binary build passes — a cancelled runner (macOS arm64
capacity) needs `gh run rerun <id> --failed`, not a new tag. Never create tags by hand
outside this flow.

## Local deploy

`rbuild lang` (or `cargo install --path . --locked` — `--locked` matters: without it
cargo re-resolves to crates whose MSRV exceeds the toolchain), then `pdev` to restart
the dev server. `rbuild --install lang` also overwrites `~/.cargo/bin/soli`.
