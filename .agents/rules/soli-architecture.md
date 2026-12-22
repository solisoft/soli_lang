---
description: Soli Lang architecture, real DSLs, tooling ratchets, and conventions (source of truth from CLAUDE.md and runtime code).
---

# Soli Lang — Architecture & Reference Notes

Soli is a Rust-implemented MVC web framework paired with its own interpreted/bytecode-VM language (terse, Ruby-inspired syntax, **not** Ruby/Rails).

## Workspace Layout
- `src/vm/` — Bytecode compiler and VM, the only engine since 3.2 (`soli serve`, `--dev`, `soli test`, jobs, `runner`, `db:seed`, `db:migrate`, REPL). `bench/engine-parity/sweep.sh` compares it with the recorded answers of the removed tree-walker.
- `src/interpreter/` — No engine of its own: builtins needing interpreter state (`builtins/model/`, `builtins/router.rs`, `builtins/named_routes.rs`, `events.rs`).
- `src/template/` — `.slv` ERB-like templates (every view is compiled for the VM).
- `src/serve/` — Hyper async HTTP server, stackful `corosensei` coroutines (`SOLI_COROUTINES` on by default in prod, off in `--dev`), router, dev bar, `/__soli/*` console, CSRF, sessions, caches.
- `src/lsp/` & `src/dap/` — Language Server (`soli lsp`) and Debug Adapter (`soli dap`).
- `src/scaffold/templates/` — Files embedded for `soli new`.
- `crates/` — `soli-syntax`, `soli-core` (`Value`/`HashKey` <= 24 B, `FieldLayout`/`FieldMap` capped at 64 slots), `soli-stdlib`, `soli-crypto`, `soli-db`, `soli-solidb`, `soli-types`, `soli-lint`, `soli-fmt`, `soli-template-parser`, `soli-xml`, `soli-platform` (`coop`), `soli-native` (Cranelift JIT), `soli-ai`, `soli-graph`, `soli-cloud`, `soli-cdp`, `soli-metrics`, `soli-coverage`, `soli-module`, plus `pdf/` and `yaml/`.
- `edge/` & `fuzz/` — Excluded from root workspace, separate `Cargo.lock` files. Note: code under `src/` must not break `edge/` `wasm32` builds.
- `www/` — Docs website (a Soli app). `www/docs/<topic>.md` and `www/app/views/docs/**/*.html.slv` are **both** hand-written (not generated); `www/docs/internals/*.md` are Markdown-only.

## Real Soli DSLs (Never Assume Rails)
- **Routes (`src/serve/app_loader.rs` `ROUTES_DSL_SOURCE`)**:
  - `get`/`post`/`put`/`patch`/`delete(path, action, name = null)` — explicit names via 3rd positional arg or `name:` are **not** prefixed by `namespace`.
  - `resources(name, block = null)` — nested `resources` compose `name_prefix` (`post_comments_path`). No `resource` or `scope` DSL in routes.
  - Scoping blocks: `namespace`, `middleware`, `member`, `collection`, `openapi`, plus `websocket`, `uploads`.
- **Models (`src/interpreter/builtins/model/`)**:
  - `enum_field(:status, Status)` takes an **enum class**, not an array.
  - `value_field(:amount, Amount)` takes a value object class (or string name).
  - `column(:name, :type)` accepts only `columnar::COLUMN_TYPES`.
  - `has_many` / `has_and_belongs_to_many` return a **re-querying chainable QueryBuilder**, never a preloaded array.
  - `Model.find` raises (404); `find_by` / `first_by` return `nil`.
  - `state_machine(:status) do initial(:draft); event(:pay) do transition(from: ..., to: ...) end end` generates `ev`, `ev!`, `can_ev?`, and `snake_case` `<state>?` predicates.
- **Soli Code Style**:
  - `@field` / `@method` (not `this.` except `static`, scope bodies, or passing self).
  - No `()` on zero-arg method calls (`Post.all`), keep `()` on bare functions (`current_user()`).
  - Blocks `xs.map { |x| x * 2 }`; stored lambdas `fn(x) { … }` with braces; `nil` (not `null`); `#` comments (never `//`); `range(a, b)` exclusive (`a..b` inclusive, `a...b` exclusive).

## Build, Lint & Ratchet Checks
- Prefer `rbuild` when on PATH; otherwise `cargo fmt --all -- --check`, `cargo clippy --workspace --exclude soli-pdf --exclude printpdf --all-targets -- -D warnings`.
- **Repo ratchets**: `scripts/lint_unwraps.sh` (`scripts/unwrap_baseline.txt`, tests included — avoid new `.unwrap()`/`.expect()`), `scripts/lint_swallowed.py` (comment `// ignored: <reason>` if intentionally dropping an error), `scripts/lint_ignored_tests.sh`, `scripts/stale_pendings.sh`, `scripts/test_floor.sh` (`tests/floors.txt`).
- **DB tests**: `SOLI_REQUIRE_DB=1` fails instead of silently skipping; `SOLI_REQUIRE=all,-es` in CI.
- **Shared working tree**: always stage explicit paths, never `git add -u` / `-A`; strip `[[patch.unused]]` for `eui-*` from `Cargo.lock` if cargo appends them.
