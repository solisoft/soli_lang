# Agents on Soli — methodology

Public table: [`/ai`](/ai). Source of numbers: `www/data/ai_evals.json`.
Corpus and harness: `evals/` and `scripts/evals/run.py`.

This page is the contract. The `/ai` table is only allowed to show numbers
that this process produced.

## What is being compared

The first board freezes **three coding CLIs**, each with one default model:

| Runner | CLI | Default model |
|---|---|---|
| `claude` | `claude -p` (Claude Code) | `sonnet` (`SOLI_EVALS_CLAUDE_MODEL`) |
| `opencode` | `opencode run` | `opencode/deepseek-v4-flash-free` |
| `grok` | `grok --prompt-file` (Grok Build) | `grok-4.6` |

Same fixture, same prompts, same hidden tests. The table id is the
**runner** (claude-code / opencode-deepseek / grok-build), not a raw
API model name.

This is not Cursor vs Claude Code vs Codex as products. Later boards
can swap the model under one CLI.

Not compared: Soli vs Rails on the same score. Rails’ [Agents on Rails](https://rubyonrails.org/2026/8/12/llm-benchmarking-project)
uses Writebook and a different grader. Different corpus, different
language.

## Application maintenance pilot

The application maintenance pilot in `evals/business` is separate from the twelve historical tasks. Run `python3 -B evals/business/test_pilot.py` with Soli and Poppler’s `pdfdetach` on PATH. The twelve public controls cover file cleanup, commit reconciliation, imports, permissions, refusal state, type contracts and compatibility. Use grade.py --self-test in the same folder to check valid, empty and comment-only submissions. Execute only trusted files in an isolated environment. Each reference has a faulty variant with a specific observable failure. The scorer example uses synthetic data. These controls supply no agent scores to the public table.

The [interactive pilot report](https://soli.solisoft.net/ai/pilot) compares Claude Code, Codex, Gemini Neon via agy and Grok on three synthetic tasks with and without a Soli MCP tool. Choose an exercise and two submissions to inspect the code, expected and actual output, and tool responses. The first series retained scores only. The second captured 21 functions from 24 attempts. The third compares Opus 5.5 and GPT-6.3 Astra on four exercises, including PDF cleanup. The default view combines these results with the earlier Neon and Grok submissions and six additional PDF attempts and a separately labelled Grok retry. Each card identifies its source. Explicit defer follow-ups are excluded from the scores.

## Corpus (Stage 1)

Twelve one-capability tasks on a tiny MVC fixture (`evals/app`), not the
docs site:

| Slug | Capability |
|---|---|
| `hello-world` | harness smoke |
| `scaffold-resource` | `resources` + controller |
| `hash-where` | portable `{ "total": { "gt": 10 } }` |
| `column-sti` | subclass + `type` |
| `job-enqueue` | `NotifyJob.perform_later` |
| `unless-guard` | block `unless` |
| `csrf-webhook` | `skip_csrf` on the webhook only |
| `form-permit` | `permit` / mass-assignment |
| `validation` | `validates` |
| `attachment` | `has_one_attached` |
| `test-spec` | `describe` / `assert_eq` (not `assert_equal`) |
| `llm-stream` | `sse` + `out.llm_stream` |

Each task has a visible `prompt.md`, hidden tests the model never sees,
and `expect.md` identifiers for **API recall**.

Stage 2 (not this cycle): multi-step features across model + job + view.

## Grading

The `unless-guard` probe checks both a missing query and a nonempty `q`. An unconditional early return fails.

The `llm-stream` grader runs `ask` with an empty request and a local SSE stand-in. The action must reach `llm_stream` on the supplied emitter.

For each missing or empty email submission the grader parses the returned HTML. It ignores hidden elements, templates, scripts and inline `display: none` or `visibility: hidden`. External stylesheets are not evaluated.

For each run:

1. Copy `evals/app` to a fresh worktree.
2. Apply the prompt with one of the frozen CLIs (`claude -p`, `opencode run`, `grok --prompt-file`). Hidden tests are not in the tree yet.
3. The grader runs lint and strict hidden tests in a temporary copy with a fresh local SoliDB. The column task also uses SQLite. The validation task posts missing, empty and valid email addresses, checks the response and counts stored orders. For `test-spec` the submitted spec must pass on the reference app and detect a mutation of `1 + 1`. Syntax requirements are checked separately. The grader checks that the email error appears with the field name. It probes the `unless` block inside `index` with a temporary response and checks that `ask` calls `llm_stream` on its SSE output without contacting a model. Infrastructure failures stop the run and API recall is informational.
4. Run `python3 -B scripts/evals/test_grading.py` to replay offline reference and negative controls.

**3 runs per model.** Published:

- **accuracy** — passes / (tasks × 3)
- **speed** — median wall time (seconds)
- **tokens** — mean input+output
- **cost** — mean USD from a published price table
- **API recall** — mean hits / expected identifiers

## Cost

A full refresh is about 5 models × 12 tasks × 3 ≈ 180 runs. At
$0.50–$2 per run that is roughly **$90–$360**. That is why this is
**not** on every PR.

## Reproduce

```bash
python3 scripts/evals/run.py --list
python3 scripts/evals/run.py --grade-fixture
python3 scripts/evals/run.py --dry-run --models claude,opencode,grok --tasks hello-world --runs 1
# smoke (1 task × 1 run × 3 runners)
python3 scripts/evals/run.py --models claude,opencode,grok --tasks hello-world --runs 1 \
  --out /tmp/ai_evals_smoke.json --keep
# full board (12 × 3 × 3) — costs real credits
python3 scripts/evals/run.py --models claude,opencode,grok --out www/data/ai_evals.json
```

A paid refresh writes `www/data/ai_evals.json` and that file is
committed. Until `models` is non-empty, `/ai` shows an empty state —
never placeholder scores. Token/cost stay `null` when a CLI does not
report them (do not fill them from a guessed price table).

Harness id: `soli-evals/0.4`.
