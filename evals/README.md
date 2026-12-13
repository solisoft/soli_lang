# Agents on Soli (evals)

Atomic coding tasks used to grade **models** on real Soli work. Results
are published on [`/ai`](https://solisoft.net/ai) from
`www/data/ai_evals.json`.

This is **not** a Cursor-vs-Claude-Code table. The harness is frozen; the
variable is the model.

## Layout

```
evals/app/                 fixture MVC app (the starting worktree)
evals/tasks/<slug>/
  prompt.md                what the model is asked (visible)
  expect.md                identifiers that count as an API hit
  hidden/                  tests the model never sees
scripts/evals/run.py       copy → (optional agent) → lint + test → JSON
```

## Grade locally (no paid run)

Put `soli` and `solidb` on PATH. The grader starts a disposable loopback
database for each copy. A passing grade exits 0, a failed solution exits 1
and an infrastructure error exits 2. Run `python3 -B scripts/evals/test_grading.py`
for the twelve reference solutions, empty submissions, comments and mutants.
Run `python3 -B scripts/evals/test_contracts.py` to compare strict diagnostics
before and after formatting. Harness 0.4 checks the email error in context, probes the missing-query guard in index and inspects the SSE output binding in ask. No model or published board is involved.

```bash
# lint + test the fixture as-is (no model)
python3 scripts/evals/run.py --grade-fixture

# after you apply a task by hand in a copy of evals/app:
python3 scripts/evals/run.py --grade --task hello-world --workdir /tmp/soli-eval
```

## Paid board refresh

Frozen runners: **Claude Code** (`claude -p`), **OpenCode + DeepSeek**,
**Grok Build**. Each run is a fresh copy of `evals/app`.

```bash
python3 scripts/evals/run.py --list
python3 scripts/evals/run.py --dry-run --models claude,opencode,grok --tasks hello-world --runs 1
python3 scripts/evals/run.py --models claude,opencode,grok --tasks hello-world --runs 1 --keep
python3 scripts/evals/run.py --models claude,opencode,grok --out www/data/ai_evals.json
```

Commit the JSON. Do **not** invent scores. Do **not** run this on every PR.

See `www/docs/ai-evals.md`.

## Application maintenance pilot

The [agent roadmap and public controls](business/README.md) live separately
from the twelve historical tasks. The pilot runs offline on synthetic fixtures.
