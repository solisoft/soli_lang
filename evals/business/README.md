# Soli for AI agents — application maintenance roadmap

13 December 2026 · Application track 0.1 · Local controls only

Measure whether an agent can deliver a correct, maintainable change with little
context and no human repair. A task passes only when the observable business
result is correct, including after a refusal. Policy choices about permissions,
retention and required data stay with the application owner.

## 1. Make verification trustworthy

The generated [project command](../../src/scaffold/templates/cmd_soli_verify.md)
uses `soli verify --json --coverage-min 90`. See the [CLI and MCP
contract](../../www/docs/ai-agents.md) and [integration tests](../../tests/agent_workflow_test.rs).
A changed run checks the whole project unless there is nothing to check.
Use an independent full run in CI. Keep dynamic dependencies, policies and
migrations in full scope even if a future version selects fewer tests.
Baseline matching labels existing findings and preserves every failure.
Review the omissions and the counts, including pending and browser tests.
The verifier isolates ordinary writes and starts a private SoliDB. Only
execute trusted projects. Other backends require their own integration runs.

## 2. Bound the context

`soli context SYMBOL --json --budget 2000` builds an in-memory graph from
source, with static routes and a fallback file scan. Results distinguish
declarations, graph edges and inferred references. The byte limit applies to
compact JSON. `soli explain CODE --file PATH --json` includes ranges and
related locations when available. Diagnostics use the same source spans as
the checker. Do not infer business rules from suggested edits.

## 3. Advisory diagnostics and APIs

`soli doctor --ai --json` checks rescued mail followed by a success counter,
bulk deletes on uploader models and temporary file lifetimes. Patterns are
heuristics. Measure false positives before considering blocking lint rules.
`with_tempdir() do |dir| … end` provides scoped native filesystem cleanup.
Report a second cleanup failure separately and preserve the original error.
Process crashes require independent orphan recovery.

For uploads, the existing per-record delete path calls uploader helpers before
deleting the row. Bulk deletes skip them. Use a transactional outbox with
idempotent storage operations for replay. External storage is outside the DB
transaction. Test interrupted acknowledgement and cross-tenant isolation before
designing a general bulk API. Likewise, an unknown commit requires reconciliation
with a stable operation ID. The client cannot infer business idempotency.

## 4. Public controls and experiment design

Keep the twelve [historical tasks](../tasks) and grader 0.4 unchanged. This
directory holds twelve independent [specifications](tasks.json) in French,
an offline scorer and synthetic input. Run from the repository root with a
PDF-enabled Soli binary on PATH and Poppler's `pdfdetach` available.

```bash
python3 -B scripts/evals/test_contracts.py
python3 -B scripts/evals/test_grading.py
python3 -B evals/business/test_pilot.py
python3 -B evals/business/grade.py --self-test
python3 -B evals/business/grade.py --task mail-result --source evals/business/references/mail-result.sl
python3 -B evals/business/score.py --self-test
python3 -B evals/business/score.py evals/business/example.jsonl
```

The [pilot](test_pilot.py) runs twelve trusted Soli references and generates a
faulty version of each. Each mutant must produce the specific wrong outcome. The typed-array case
also compares compiler diagnostics before and after formatting. Unexpected
errors, missing tools and crashes fail the control.

| Task | Observable result | Mutation |
| --- | --- | --- |
| pdf-cleanup | Extract both payloads from a real PDF and inspect the directory after a second-read error | Clean up only on success |
| commit-uncertain | Simulated lost reply, one order and notice per operation, independent second operation and definite refusal | Retry with a new key |
| report-period | All 31 January dates at three page sizes, correct tenant and an empty period | Limit before filtering |
| mail-result | One acceptance and one rejection in both orders, plus an empty batch | Absorb the failure and count success |
| proof-atomic | Re-read refused state and verify successful storage | Complete before storing |
| import-complete | Accept exact short tail, preserve previous data on invalid batches | Omit row counts |
| grants-reconcile | Remove stale imported roles, preserve manual and other tenants | Keep absent grants |
| invitation-recheck | Preserve removed and suspended tokens | Trust queued eligibility |
| blob-purge | Restart a process after metadata removal, inject an IO error and resume twice | Forget the purge list |
| write-alias | Reject an invalid amount without mutation and retain type diagnostics | Replace Int[] with Any |
| test-quality | Detect a stock change after a refusal | Assert only the status |
| context-impact | Preserve existing calls and serialize the new field | Drop the field in the job |

The grader takes one trusted source file with the same entry points as
its reference. Exit 0 means the public probes passed, 1 means a rejected
solution and 2 means an unavailable control. The self-test also checks empty
and comment-only submissions. Run in an isolated environment. The probes
execute code, use synthetic data and are public. Keep additional unseen
variants outside candidate workspaces when measuring agents.

First vary only the framework version or capability. Freeze model, agent,
instructions, skills, services, tools, budget and tasks. Alternate order for
five paired fresh runs per task and configuration. Separate first attempt,
autonomous correction and human intervention. Compare agents only after this
baseline. Record infrastructure and missing runs separately, plus critical
failures, false successes and tokens per success. Use `score.py --runs 5 trials.jsonl` to count absent trials across all twelve
tasks for every configuration present. A configuration with no rows at all
must be identified separately.
Treat targets as hypotheses. No agent performance has been measured here.

## Paired CLI smoke tests

Use Linux with Bubblewrap, a merged /usr layout and a Soli binary that includes
the AI commands. Set SOLI to its absolute path. Install and log in to the CLIs
you select. Grok needs a user config discoverable by grok inspect. Its adapter
mounts a temporary config over that file only for the child process. The CLI
continues to use its own login. No account files are copied.

```bash
python3 -B evals/business/test_agents.py
python3 -B evals/business/agents.py --soli "$SOLI" --output results.jsonl
# Optional real calls, charged against the selected account or subscription
python3 -B evals/business/agents.py --soli "$SOLI" --output mail.jsonl --agent agy --task mail-result --live
```

Without filters the plan contains 24 attempts. Each of claude, codex, agy
and grok gets mail-result, commit-uncertain and report-period once per arm.
Repeat --agent or --task to select a subset. Use --arm plain or --arm mcp to
repeat a single arm into a new output file. Keep retries separate. CLI defaults
and aliases can change between runs. Record the client versions separately.

The CLI receives a synthetic fixture and a function contract in a temporary
directory. Each MCP arm requests one call to doctor (mail) or context (other
tasks). A stdio bridge filters the tool list and dispatches only that read-only
tool to the real Soli binary. No development HTTP server is needed. Clients
have their usual network access. The generated function runs separately in
Bubblewrap without network or home access. Reference and mutant controls run
before charging any trials. Use a disposable machine for untrusted workloads.

The JSONL records elapsed client seconds, tool calls, the first answer's
functional grade and token totals where available. A missing call invalidates
the MCP comparison even if the answer passes. Do not equate null usage with
zero. These are public, single-response probes. They do not measure autonomous
repair, verify the implementation strategy or establish a ranking. They have
their own raw log format, separate from the human-reviewed score.py matrix.

Exit 2 marks an incomplete collection, including a tool count other than the
one requested. Inspect passed separately. Grok 1.0.106 can list a tool yet
require interactive approval during a headless call. Such rows stay unconfirmed.

### Recording solutions

Add `--capture` to save the extracted Soli block, expected and actual output,
and successful MCP responses. An empty block means the grader received no
usable submission. Inspect the records for private content before sharing.
Replay a full captured matrix locally without another model call with

```bash
python3 -B evals/business/check_samples.py --soli "$SOLI" --output checked.json trials.jsonl
```

The replay checks grades and outputs, then exercises three additional cases.
A batch with repeated failures checks call order, a missing receipt checks
error propagation, and an unsorted report checks ordering and invalid page
size. These checks are recorded independently of the original grade.

Use `--duel` with both agents.py and check_samples.py for the pinned
`claude-opus-5-5` and `gpt-6.3-astra` series. This runs 16 trials on four
tasks including pdf-cleanup. The PDF probe mounts only its disposable staging
directory as writable project data. It requires Poppler and a PDF-enabled
binary. The two separate follow-ups used the same plain PDF prompt with
“Use one function-scoped defer do ... end block for cleanup.” appended to
the task specification. They are labelled /defer in the public data.
