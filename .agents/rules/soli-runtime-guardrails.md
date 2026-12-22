---
description: Boundary invariants for Soli's VM, coroutines, caches, and mandatory doc/changelog updates.
---

# Soli Runtime & Engineering Guardrails

Before committing any change to the VM, interpreter, coroutines, or runtime caches, run this boundary checklist:

## 1. Bounded Caches & Untrusted / Schemaless Data
- Never let a per-class, per-worker, or process-global cache/layout grow unboundedly from runtime keys (e.g. `Post.create(req.json)` without `attr_accessible`, schemaless SoliDB documents).
- Always enforce a hard cap (such as `MAX_FIELD_SLOTS`) with a per-instance or bounded fallback so long-lived workers cannot leak memory or degrade latency.
- Cache epochs that protect against reassignment (such as `GlobalsTable`) must draw from a monotonic thread-local/global counter, never reset to a constant `1`.

## 2. One Engine, Several Ways In
- Whenever a runtime value can now be a `Value::VmClosure` (state machine guards/hooks, validators, scopes, callbacks), check every path that calls it: from the VM itself, and from a native through `Interpreter` (`src/interpreter/executor/`), which may run it on another pooled VM (`vm::ambient`). There is no tree-walker to fall back on since 3.2.

## 3. Cancellation-Safe Blocking & Coroutine Code
- Never use `.expect()` or `.unwrap()` on the result of a `spawn_blocking` / async task inside cooperative I/O hooks (`soli_platform::coop`, `serve::coroutine`).
- Model cancellation explicitly (e.g. during `SIGTERM` shutdown) so an aborted/cancelled task degrades cleanly instead of panicking a request.

## 4. No Unsafe Reruns After Side Effects
- **Never** run code again after it failed part-way, in `soli serve` or outside it (`background_jobs`, `runner`, `db:seed`, `db:migrate`, REPL): `had_durable_commit()` does not cover DDL (`create_collection`, `create_index`), outbound HTTP, or file writes. Code the VM cannot compile is an error, reported before any instruction runs.

## 5. Cross-VM Closure Upvalues
- Any `VmClosure` escaping a VM into a registry or native that may execute it on another VM (`subscribe`, `validates`, `scope`, `state_machine` hooks) must have its `Upvalue::Open(slot)` entries snapshotted into `Upvalue::Closed` before leaving the creating VM.

## 6. Docs & Changelogs on Every Change
- Always update relevant documentation (`www/docs/...`, internals docs, and skills) **and** both changelogs (`CHANGELOG.md` and `www/app/views/docs/getting-started/changelog.html.slv`) as part of every feature or fix.

## 7. Read the Runtime Source of Truth First (Never Guess DSLs by Analogy)
- Before writing LSP, linter, type-checker, or doc code for any Soli DSL (`routes.sl`, `enum_field`, `column`, `has_many`, `state_machine`, etc.), **read the actual runtime definition first** (`ROUTES_DSL_SOURCE`, `columnar::COLUMN_TYPES`, `builtins/model/core.rs`, `router.rs`). Never assume Rails/Ruby syntax or semantics.
- Whenever you add a new symbol kind or entry to a shared index/table (e.g. `ProjectIndex`), **grep and audit every consumer** (`completions`, `hover`, `goto`, `references`, `rename`, linter) before committing.
- Write tests using **realistic multi-line inputs** and **runtime-valid Soli syntax** — never single-line shortcuts or invented DSL forms.
- Include a brief body in commit messages stating what changed and how it was verified.
