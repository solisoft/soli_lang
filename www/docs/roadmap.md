# Soli 3.5.x roadmap

Updated 13 December 2026. [Changelog](https://soli.solisoft.net/docs/getting-started/changelog)

New features are on hold while we stabilize existing applications. This archive records the stabilization checks. Release timing depends on the checks below. Urgent fixes can ship earlier.

## Week 1 · Protect data and run cleanup once

On SoliDB 3.8.0, validation failure and two write conflicts left no partial orders or notifications. After a successful commit followed by a simulated HTTP 504, two database restarts left one order and one delivery to an idempotent test recipient. External email providers may behave differently.

All 12 SoliKV checks that failed on 0.4.3 pass on 0.5.0 and now run in CI. They include preserving values and expiry on rename and append.

Verified locally, awaiting release. A throwing `finally` used to run more than once when returning from a `try` or `catch`. Two regression tests check that it runs once and the error reaches the outer handler.

Loop tests check that next and break run each finally once. A lambda runs its deferred cleanup after its own finally and before the caller sees a return value or a rethrown error.

**Verified locally.** The standard suite now has 29 skips, down from 42. The SQLite migration test covers 14, a separate run without encryption keys or KV admin access covers six, and nine deliberately exercise the test runner’s skip and pending behavior.

## Week 2 · Keep language behavior consistent

The context matrix checks 628 cases in scripts, specs, templates and HTTP handlers. It covers shared typed collections, dynamic literals, named arguments, nil guards, conditional returns and loop captures.

A loop inside finally could read a pending return value instead of a file ID. The compiler now keeps them separate. We also check that formatting twice preserves explicit types and leaves rejected input untouched.

## Week 3 · Recover from interrupted work

One web worker recovered its saved session after a disk failure and rendered the original rows after a database restart. Failed writes returned server errors. Retrying added one row.

The attachment tests caught two intentional mistakes, deleting the wrong tenant’s record and leaving a file behind. A killed job ran twice before completion. Use a stable operation ID to deduplicate its effects.

## Week 4 · Release criteria

We alternated three runs per binary at 200 requests per second. The earlier build (bc48bb3f) and candidate (d9156359) served 18,000 successful requests. Switching between them preserved all rows, including writes from the preceding process.

| Median p95 in milliseconds | Earlier | Candidate |
| --- | ---: | ---: |
| JSON | 0.279 | 0.299 |
| Rendered view | 0.414 | 0.369 |
| 100 database rows | 0.963 | 0.976 |

Open descriptors stayed at 13. Median RSS after load fell from 46,236 to 45,716 KiB. No slowdown above 10% repeated in all three pairs. This short, single-worker rehearsal cannot establish production capacity or rule out slow leaks. Publishing the next patch remains a separate decision.

[Report a regression](https://github.com/solisoft/soli_lang/issues) with the output of `soli --version --verbose`, a minimal example, the expected result and the observed behavior. Remove secrets and customer data.
