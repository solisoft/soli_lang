# Soli 3.5.x roadmap

Updated 13 December 2026. [Current public roadmap](https://soli.solisoft.net/roadmap) · [Changelog](https://soli.solisoft.net/docs/getting-started/changelog)

New features are on hold while we stabilize existing applications. These four weeks describe planned work. Release timing depends on the checks below. Urgent fixes can ship earlier.

## Week 1 · Protect data and run cleanup once

On SoliDB 3.8.0, validation failure and two write conflicts left no partial orders or notifications. After a successful commit followed by a simulated HTTP 504, two database restarts left one order and one delivery to an idempotent test recipient. External email providers may behave differently.

All 12 SoliKV checks that failed on 0.4.3 pass on 0.5.0 and now run in CI. They include preserving values and expiry on rename and append.

Verified locally, awaiting release. A throwing `finally` used to run more than once when returning from a `try` or `catch`. Two regression tests check that it runs once and the error reaches the outer handler.

Loop tests check that next and break run each finally once. A lambda runs its deferred cleanup after its own finally and before the caller sees a return value or a rethrown error.

**Verified locally.** The standard suite now has 29 skips, down from 42. The SQLite migration test covers 14, a separate run without encryption keys or KV admin access covers six, and nine deliberately exercise the test runner’s skip and pending behavior.

## Week 2 · Keep language behavior consistent

Compare scripts, tests, views and requests for typed aliases, hash keys and values, named arguments, nil and conditional returns. Formatting twice must preserve both source and explicit contracts. Pair rejected examples with valid counterparts.

## Week 3 · Recover from interrupted work

Interrupt jobs, refuse writes and disconnect services. Verify isolation, sessions, attachments and queues. Check the caller's error, persisted state and retry result. A broken recovery path must fail its test.

## Week 4 · Release criteria

The next patch target is 3.5.1. Data loss, cross-tenant access, repeated irreversible work, common crashes, hangs and silent wrong results block release.

- Reproduce each fixed bug on the previous build and pass the same test on the candidate.
- Run the full suites twice from clean environments and account for every new skipped test.
- Check p95 request latency, memory after warm-up and open resources under fixed load. Investigate regressions above 10% across three runs.
- Rehearse rollback and document remaining limitations before resuming feature work.

[Report a regression](https://github.com/solisoft/soli_lang/issues) with the output of `soli --version --verbose`, a minimal example, the expected result and the observed behavior. Remove secrets and customer data.
