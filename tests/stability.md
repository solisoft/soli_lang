# Soli 3.5.x stability checks

## Commit recovery

Run `python3 -B scripts/test_transaction_recovery.py /absolute/path/to/soli` with
SoliDB 3.8.0 on PATH. The script starts its own authenticated loopback database
in a temporary directory. Its Soli fixture lives under scripts/fixtures so normal
test discovery cannot execute it against a different database.

- Validation fails after staging a notification. The application raises on
  validation errors to roll back the entire transaction.
- Two serializable transactions read an absent key and an existing key,
  respectively. A second client inserts or updates that key. Both commits
  must return 409. SoliDB 2.14.0 accepted both in the same experiment.
- The proxy replaces the third commit response with a 504 after a real success.
  The client must report an uncertain result and run neither a second attempt
  nor a success callback. A separate control commit runs its own callback once.
- Two process restarts reuse the data directory. Each read must find exactly
  one order and one notification, plus both external writes. The first recovery
  stops after delivery. A test recipient deduplicates by operation ID on the
  second recovery, when the worker records acknowledgement.

This uses HTTP and orderly database restarts. It does not simulate power loss
or guarantee delivery semantics for a mail provider.

## Test inventory on 13 December 2026

The standard strict suite uses authenticated SoliDB 3.8.0, SoliKV 0.5.0
with admin commands enabled, and the repository test encryption key.
Of 42 previously pending cases, 12 failed on SoliKV 0.4.3 and now pass
on 0.5.0. The anonymous ping test now checks for an HTTP 401 when the
test server requires credentials and for a successful ping otherwise.

| Remaining | Specs | Reason and execution condition |
| ---: | --- | --- |
| 14 | sql_column_model_spec | SQLite column mappings require migrated tables. The Rust test `a_migration_then_the_soli_column_model_spec` creates both tables and runs the spec. |
| 3 | model_encrypts_spec (2), crypto_spec (1) | Missing-key behavior requires an environment without SOLI_ENCRYPTION_KEY. Run the restricted profile. |
| 3 | kv_spec | Rejection of admin commands requires starting Soli without SOLI_KV_ALLOW_ADMIN. Run the restricted profile. |
| 9 | dsl/test_dsl_spec (6), builtins/pending_skip_spec (3) | Intentional stops exercise skip, pending, hooks and teardown. Keep the failing assertions after each stop unreachable. |

The restricted profile runs `bash scripts/ci/test_restricted_specs.sh /absolute/path/to/soli`
from the repository root with the same disposable services and test credentials
as CI. It uses a temporary suite and an empty environment file. Its ten skips
are the opposite configuration (seven model and one crypto test need the key,
two KV tests need admin rights). All ten run in the standard suite.

The Rust workspace also reported nine explicit ignores in the CI profile.

- Three manual tools (#1162) measure EUI fingerprints, report template coverage
  on a supplied application and hold a desktop database open for a kill test.
  Use only with an isolated target and their respective test harnesses.
- `without_a_display_the_error_says_so` needs a Linux build with eui-desktop.
- Five documentation snippets (request_local, TenantCell, TenantValue, trace,
  vapid) remain ignored until supplied with standalone buildable examples.

## Language contracts

The context matrix now has a floor of 628 cases. The seven cases in
`tests/_context_matrix/cases_contracts.sl` exercise typed and dynamic
collections, reordered arguments, nil guards, per-iteration capture and cleanup locals.
The harness checks script functions and methods, specs, templates, partials,
controllers, components and services with normal and development servers.

Run `python3 -B scripts/evals/test_contracts.py` with the candidate on PATH.
It compares strict diagnostics before and after formatting, checks explicit
Any and repeats formatting over the parser seeds. Two old examples use
obsolete syntax. The formatter must reject them without modifying the files.

## Recovery checks

- Run `python3 -B scripts/test_served_recovery.py /absolute/path/to/soli` with
  SoliDB 3.8.0 on PATH. The script starts one worker and a private database.
  An unwritable session path must produce a 5xx. Restoring the original
  directory must recover the first value, and the next update must stick.
  During a database outage both rendering and insertion must fail. After
  restart the first row remains, the refused write is absent and a fresh
  write adds exactly one row.
- The tenant attachment spec rolls back a purge, then retries it. Two manual
  mutations in isolated copies failed on the expected assertions. Switching
  the deletion to tenant B left tenant A present. Omitting disk deletion
  left the supposedly purged attachment readable.
- The SQLite job test in `served_faults_test.rs` terminates a worker during a
  job and requires two attempts and a final done state. Two entries in its
  execution log demonstrate why consumers need an idempotency key.
- The project verification test pairs a real passing assertion with a comment,
  printed assertion count or skipped test. The first two must fail with exit 1.
  A skip must report incomplete verification with exit 2. Source stays intact.
