# Soli for AI agents — application maintenance roadmap

13 December 2026 · Proposed track 0.1 · Local controls only

Measure whether an agent can deliver a correct, maintainable change with little
context and no human repair. A task passes only when the observable business
result is correct, including after a refusal. Policy choices about permissions,
retention and required data stay with the application owner.

## 1. Make verification trustworthy

The generated [project command](../../src/scaffold/templates/cmd_soli_verify.md)
currently runs a rewriting formatter, lint and tests with a 90% coverage floor.
The CLI already provides `fmt --check`, `lint`, project-aware `check --format json`,
`test --require-assertions` and `--version --verbose`. The [0.4 grader](../../scripts/evals/run.py)
isolates a database and distinguishes infrastructure failures. These are building
blocks. The following CLI and schema are proposed.

Implement `soli verify --changed --json` first. Have the project command call the
same implementation and preserve configured coverage thresholds. Keep source
formatting a separate explicit action. Add an MCP wrapper only after CLI parity.

- Include staged, unstaged and relevant untracked files. Record deletions and
  both paths on renames. With `--base REV`, add changes from the merge base.
  Distinguish no changes, unavailable base and missing tests.
- Run read-only formatting, lint, project checks and the applicable suite in a
  disposable copy with isolated services. Start with the full suite. Require
  assertions. Missing or stale graphs, migrations, shared policies and dynamic
  dependencies always keep broad coverage. Compare any later test selection
  against independent full CI before relying on it.
- Emit one versioned JSON document on stdout and progress on stderr. Include
  build identity, scope, files, required and optional steps, counts, diagnostics
  and omissions. Redact secrets. Exit 0 for verified, 1 for code failure and 2
  for incomplete, including interrupted runs or missing required tools. Preserve
  failures even when incomplete takes precedence.
- Match baseline findings by code, symbol and file. Report exemptions, skipped
  tests and newly introduced failures separately. Never silently relax a baseline.
- Acceptance tests cover clean trees, untracked files, renames, missing base,
  transitive changes, equal counts with a new error, formatter contract drift,
  empty suites, zero assertions, compiler failure and interruption. Assert exit
  status, JSON shape, unchanged sources and secret exclusion. Record cold and
  warm elapsed times. A surviving mutant blocks a reliability claim.

## 2. Bound the context

`soli graph query` already offers JSON, limits, hops and path/kind filters.
Proposed `soli context SYMBOL --json --budget 2000` adds ranked signatures,
owners, direct callers, routes, models, policies, refusal tests and a local
example. Cite source and freshness, label inference and truncation, define
budget units and return partial file-based results without a graph. Exclude
secrets, logs and production data.

`soli explain` currently returns text. Share structured diagnostics with
verify, the editor and `soli agent`, starting with E0401, E0405, E0406, E0502
and W0401. Include the failing range and related declaration. Only propose
mechanical, idempotent fixes with a passing example and a failing counterexample.
Keep one example per API across scaffolds, docs and skills.

## 3. Advisory diagnostics and APIs

`soli doctor --ai --json` is proposed. Expose location, confidence, rationale,
remediation and a suggested test for each observation. Measure false positives
before adding blocking lint rules.

| Candidate | Evidence to require | Control that should remain quiet |
| --- | --- | --- |
| Mail counted despite failure | A rescued delivery followed by an unconditional success increment on the same path | Counting attempts, or incrementing only after transport acceptance |
| Bulk attachment leak | Resolve a declared uploader and a bulk deletion that bypasses detach | Plain models and explicit durable purge workflows |
| Temporary file lifetime | A staged path survives an exceptional exit or its lambda cleans up before rendering | A function-level defer with per-path error handling |

Prototype a block-scoped temporary directory for PDF/XLSX with private creation,
cleanup before returning and separate reporting of cleanup failures. Preserve
the original error. Plan orphan recovery for process crashes independently.
`defer` already handles normal exits and throws. The language's general rule is
that an uncaught cleanup exception supersedes the pending exception.

For uploads, the existing per-record delete path calls uploader helpers before
deleting the row. Bulk deletes skip them. Use a transactional outbox with
idempotent storage operations for replay. External storage is outside the DB
transaction. Test interrupted acknowledgement and cross-tenant isolation before
designing a general bulk API. Likewise, an unknown commit requires reconciliation
with a stable operation ID. The client cannot infer business idempotency.

## 4. Public controls and experiment design

Keep the twelve [historical tasks](../tasks) and grader 0.4 unchanged. This
directory holds twelve independent [specifications](tasks.json) in French,
a prototype scorer and synthetic input. Run from the repository root with a
PDF-enabled Soli binary on PATH and Poppler's `pdfdetach` available.

```bash
python3 -B scripts/evals/test_contracts.py
python3 -B scripts/evals/test_grading.py
python3 -B evals/business/test_pilot.py
python3 -B evals/business/score.py --self-test
python3 -B evals/business/score.py evals/business/example.jsonl
```

The [pilot](test_pilot.py) runs four trusted Soli references and generates a
faulty version of each. Each mutant must execute successfully and produce the
specific wrong outcome. A syntax error, unavailable dependency or crash fails
the control.

| Task | Observable result | Mutation |
| --- | --- | --- |
| pdf-cleanup | Extract both payloads from a real PDF and inspect the directory after a second-read error | Clean up only on success |
| commit-uncertain | Simulated lost reply, one order and notice per operation, independent second operation and definite refusal | Retry with a new key |
| report-period | All 31 January dates at three page sizes, correct tenant and an empty period | Limit before filtering |
| mail-result | One acceptance and one rejection in both orders, plus an empty batch | Absorb the failure and count success |

The other eight tasks remain specifications. These public probes use synthetic
data and trusted code. They are neither an agent sandbox nor private grading
tests. Before running candidates, isolate prompt-only workspaces, keep oracles
outside, add empty and comment-only submissions and reserve unseen variants.
A red reference or a green mutant invalidates the task.

First vary only the framework version or capability. Freeze model, agent,
instructions, skills, services, tools, budget and tasks. Alternate order for
five paired fresh runs per task and configuration. Separate first attempt,
autonomous correction and human intervention. Compare agents only after this
baseline. Record infrastructure and missing runs separately, plus critical
failures, false successes and tokens per success. Reconcile the expected run
matrix before scoring because the prototype cannot count rows never supplied.
Treat targets as hypotheses. No agent performance has been measured here.
