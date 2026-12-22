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

Run `soli verify --changed --json` at the trusted project root. Add `--base main` to include committed work since the merge base. Git scope lists staged and unstaged changes, relevant untracked files, deletions and rename paths. An unchanged tree returns `unchanged` with no checks. Run `soli verify --json` for independent full CI.

Every nonempty change runs the full project. Formatting uses `fmt --check`. The next steps run lint, type checking with views and strict tests with required assertions. The generated `/soli-verify` also sets `--coverage-min 90`. A higher [test] coverage_min in soli.toml takes precedence. Apply formatting separately and check changed pages in a browser.

Each run uses a temporary copy and a private SoliDB on loopback. Install `solidb` on PATH or set `SOLI_TEST_SOLIDB` to its binary. The verifier omits hidden files, including project env files, build output, and the storage, vendor, tmp, coverage and log directories at the project root (`app/models/vendor/` is checked). Each Soli source left out that way is listed in `omitted` with the reason `excluded_directory`. It creates a fresh test configuration and clears inherited application credentials. Only run trusted tests. A disposable copy does not restrict process or network access. Set up any additional services separately.

Schema 1 returns the binary identity, scope, selection, changes, step outcomes, counts, elapsed milliseconds and diagnostics. Exit 0 means verified or unchanged, 1 means a code failure and 2 means incomplete. An absent base, unavailable database, missing report, pending tests or empty suite cannot pass. Inspect every step even on exit 2. Raw test logs and source lines are omitted. Use `--baseline previous.json` to label existing diagnostics by code, file and enclosing symbol. Matching never turns a failed check green.

## Context and diagnostic help

Run `soli context Invoice --budget 2000 --json` or pass a project-relative source file. The budget limits compact JSON bytes, from 256 to 1000000. Soli rebuilds the graph in memory, extracts literal routes without executing routing code, and adds inferred references, examples and refusal tests. Inspect `evidence` and `omitted`. Dynamic routes and calls can be missing. Definitions include signatures and source coordinates.

Use `soli explain E0401 --file app/models/invoice.sl --json` to locate matching diagnostics. Locations include one-based line and column, byte ranges and related labels when the checker supplies them. Omit the file for general help. No automatic edits are applied.

## Advisory review

Run `soli doctor --ai --json` to look for deliveries counted after a rescued error, bulk deletions on uploader models and temporary files with questionable cleanup. These source patterns are advisory. Review the confidence, reason, remedy and suggested test in each finding. Dynamic aliases, multiline expressions and unrelated cleanup in the same function can affect the results.

The local MCP server exposes `context`, `doctor`, `explain` and `verify` alongside the running-server tools. Verification runs project code and requires `confirm: true`. Use `changed: true` to opt into Git scope.

## Seeing the running server (`soli agent`)

The guides above tell an agent how to write Soli; they cannot tell it what the
app just did. `soli agent` can: it is a local MCP server that attaches the agent
to the running `soli serve --dev`, so it reads the recent requests with their
queries and N+1 alerts, the open error groups, replays a request after a fix,
and runs the one spec it touched.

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
