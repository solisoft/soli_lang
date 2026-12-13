---
description: Check formatting, lint, types, assertions and coverage without rewriting sources
---

Run `soli verify --json --coverage-min 90` from the trusted project root.
For feedback on a Git worktree use `soli verify --changed --json --coverage-min 90`.
An unchanged worktree skips the suite. Run the full command before handoff.

Report failed and incomplete steps separately. Exit 2 means verification is
incomplete, even if a different step found an error. Read the file, line and
code in diagnostics and use `soli explain CODE --file PATH --json` for context.
Run a failing spec separately for details. Keep test credentials isolated.

Use `soli fmt <files>` separately when editing. Preserve assertions, coverage
thresholds and hooks. For each changed behavior check a refusal and read back
persisted state. Flag missing refusal coverage. For changed routes and pages,
also check the rendered UI.
