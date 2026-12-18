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

The context matrix now has a floor of 631 cases. The ten cases in
`tests/_context_matrix/cases_contracts.sl` exercise typed and dynamic
collections, reordered arguments, nil guards, per-iteration capture of values and indices, cleanup locals and push results.
The harness checks script functions and methods, specs, templates, partials,
controllers, components and services with normal and development servers.

Run `python3 -B scripts/evals/test_contracts.py` with the candidate on PATH.
It compares strict diagnostics before and after formatting, checks explicit
Any and repeats formatting over the parser seeds. Two old examples use
obsolete syntax. The formatter must reject them without modifying the files.

## Recovery checks

- Run `python3 -B scripts/test_session_concurrency.py /absolute/path/to/soli`
  with SoliDB 3.8.0 on PATH. The test starts a disposable database and a
  server with coroutines enabled outside development mode. Each of 80 rounds
  sends one request followed by seven concurrent requests using the same
  cookie. Each route checks its own previous counter before incrementing it.
  A timeout or a lost update fails the test. CI runs with one and four
  workers, plus a four-worker control with coroutines disabled. The Rust test
  `session_writer_finishes_a_pending_db_wait_before_yielding` checks the
  scheduler invariant directly, independent of request timing.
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

## Release rehearsal

Run `python3 -B scripts/stability_load.py /path/to/previous/soli /path/to/candidate/soli`
on Linux with oha and SoliDB on PATH. Use comparable builds and a quiet host.
This creates a temporary copy of the bench/load app, starts a loopback database
and alternates the binaries three times. It keeps one worker, four client
connections and a target of 200 requests per second. Each process warms up
with 200 requests per route before measuring 800 per route. All responses must
be HTTP 200. RSS (KiB) and open file descriptors come from /proc after warm-up
and again after load. The output lists both binaries and service versions.
The p95 values are milliseconds. Compare medians and investigate any regression
above 10% that repeats across the three pairs.

### Rollback procedure

1. Keep the previous binary and its build identity. Check schema compatibility,
   take a recoverable storage snapshot and record the pending job and outbox IDs.
   This patch requires no application schema migration.
2. Drain requests and pause job consumers. Reconcile any uncertain commits by
   operation ID before retrying. Keep SoliDB and SoliKV at the tested versions.
3. Switch one instance to the prior executable with the same configuration.
   Check its version, read back previously written rows, perform one controlled
   write and check the new row from a fresh process. Stop if state differs.
4. Resume traffic gradually. Restart consumers only after checking outstanding
   work and idempotency keys. Monitor errors, p95, RSS and descriptors. Avoid
   running cleanup loops affected by the previous compiler defect.

The rehearsal starts with 100 records. Each process reads and compares every
stored record including its ID, then adds a row after the measurement. The next
process must see that row. This exercises rollback and forward deployment on
disposable data. It does not roll back a schema change or restore a production
snapshot.

### Local results on 13 December 2026

Both binaries reported Soli 3.5.0, a clean tree, release optimization level 3,
debug off, x86_64-unknown-linux-gnu and the same feature list. Both used the
rbuild release profile with thin LTO and 16 codegen units. This is a relative
comparison, separate from the distribution build with profile-guided optimization.

| Binary | Commit | Source SHA-256 |
| --- | --- | --- |
| Earlier local build | bc48bb3f | `1a115be5750cd879f4772494748e918214204467e5188a9ef3c83f78194205a4` |
| Candidate | d9156359 | `40dd02e502f2c4ce189bf0c3a95cf670c378465c87dfe22a616aaaf3c6fbcfd2` |

The earlier build ran a throwing finally three times on return from try and
twice on return from catch. It collected [17, 17] for the loop in
`fuzz/seeds/parse_program/finally_locals.sl`. The candidate ran cleanup once
on each path and collected [one, two] while returning 17. The attachment
scenario failed on the pre-fix build 3f5741a8 and passed after the fix.

The load run used oha 1.17.0 and SoliDB 3.8.0 (171ef96a). All 18,000 load
requests, including warm-up, returned 200. Two switches from candidate to
previous and three switches from previous to candidate preserved all records.

| Measurement | Previous runs | Candidate runs | Median change |
| --- | --- | --- | ---: |
| JSON p95 in ms | 0.279 / 0.369 / 0.260 | 0.314 / 0.285 / 0.299 | +7.2% |
| View p95 in ms | 0.414 / 0.445 / 0.405 | 0.369 / 0.398 / 0.361 | −10.9% |
| 100 rows p95 in ms | 1.067 / 0.961 / 0.963 | 1.103 / 0.976 / 0.936 | +1.3% |
| Warm RSS in KiB | 46460 / 46112 / 45996 | 45484 / 45596 / 45568 | −1.2% |
| End RSS in KiB | 46672 / 46236 / 45980 | 45776 / 45716 / 45640 | −1.1% |
| Open descriptors, warm and end | 13 / 13 / 13 | 13 / 13 / 13 | 0% |

A preliminary comparison against 3f5741a8 showed a 10.1% increase in median
database p95. Reversing the order gave 1.005 ms versus 1.018 ms for the
earlier build. The increase did not repeat on the corrected candidate.
JSON varied across pairs. The candidate was slower by more than 10% in two
pairs and faster in one. A separate run with identical Rust source gave
0.305 versus 0.298 ms. No measured regression exceeded 10% in all three pairs.
Short runs cannot rule out slow leaks or predict production saturation.

### Decision and limits

No confirmed P0 or P1 remains open in the scenarios above. This closes the
local stabilization cycle. Release approval and lifting the feature freeze
remain separate decisions.

- Two post-fix rbuild workspace runs used the CI profile and a disposable
  SoliDB. Each passed 6,676 Rust tests with the same nine explicit ignores.
  The second build came from a clean checkout. Build caches were reused.
  These runs do not establish coverage of every optional external service.
- Two fresh Soli test environments each passed 5,318 strict tests and
  5,318 explicit VM tests with 9,650 assertions per invocation and the same
  29 skips. Both use the VM. The restricted profile passed 137 tests.
  Both runs checked disk recovery and the HTTP commit proxy against real
  SoliDB 3.8.0 processes. SoliKV was 0.5.0.
- The parser corpus had 43 inputs including the reduced cleanup case.
  No saved crash artifact was present. This was corpus replay, not an
  extended fuzz campaign. All 12 offline grading tests passed.
- The site passed twice with 104 tests after the final documentation and
  mobile CSS edits. The archived URL remains accessible. The home page,
  documentation navigation, search and changelog no longer link to it.
- Recheck the packaged build before deployment. The measured candidate
  precedes the final site assets, results documentation and load script.
  The runtime source has not changed since that build.

## Worker memory and template eviction

On Linux with SoliDB 3.8.0 on PATH, run
`python3 -B scripts/bench_view_workers.py /path/to/old/soli /path/to/new/soli`.
Use the same build profile for both. The script starts a disposable database
and production servers with job and WebSocket workers disabled. Each process
serves one warm-up request. The script checks the view and user in each
response and compares a digest of all response bodies across runs.

These medians compare three runs per binary against bf8817e8, using rbuild's
release profile. Memory is the server's anonymous proportional resident memory
from Linux smaps_rollup after the final pass. CPU is user plus system time
for the server process across all passes.

| Workload | Previous memory | Shared plans | Previous CPU | Shared plans |
| --- | ---: | ---: | ---: | ---: |
| 4 workers, 80 views, 5 passes | 27.82 MiB | 19.97 MiB | 0.33 s | 0.28 s |
| 1 worker, 510 views, 4 passes | 38.61 MiB | 15.90 MiB | 0.43 s | 0.44 s |

The first case exercises concurrent compilation. The second repeatedly exceeds
the 500-entry parsed cache. The old worker retained every generation of compiled
views. The new limit counts entries, so the byte cost still varies by template.
CPU time is short and includes compilation. These figures do not predict
steady-state throughput on an application that repeatedly serves one page.

## Request lifetime across routes

On Linux with SoliDB 3.8.0 on PATH, run
`python3 -B scripts/bench_request_memory.py /path/to/old/soli /path/to/new/soli`.
Use the same build profile for both. The script starts a disposable database
and production servers with one HTTP worker and no job or WebSocket workers.
It warms 40 distinct actions with 128-byte fields, repeats with 1 MiB fields,
then samples anonymous proportional resident memory after ten small GETs.
Every POST must return the field length plus the action index.

The VM caches global reads by bytecode location. Hitting just one action
repeatedly would replace the same cache entry and hide retention elsewhere.
These medians cover three processes per binary, built with rbuild's release
profile, comparing commit 7c01121b with the request cache fix.

| Action reads | Before, MiB | After, MiB |
| --- | ---: | ---: |
| `req["body"]` (text) | 53.95 | 30.93 |
| `params["blob"]` (JSON) | 60.21 | 34.81 |

Warm values were about 5.7 MiB. The allocator can keep freed pages resident,
so these figures vary. The Rust regression test in `src/vm/global_cache.rs`
checks reference lifetime directly for req, params and cookies.

### Concurrent uploads

Add `--concurrent --bursts 4` to the request memory command. One action
sleeps for 200 ms before reading the payload. A warm-up request allows the
scheduler to move that action to a coroutine. Each burst sends 20 requests
with distinct payload lengths so the check catches mixed-up request data
after a suspension. The disposable server allows 64 MiB from the loopback
client and 128 MiB overall for this run. Production settings are unchanged.

For a separate comparison, prefix the command with `MIMALLOC_PURGE_DELAY=0`.
This passes the same setting to both child servers. It helps distinguish
live request data from freed pages that the allocator may reuse. Compare
runs under the same allocator settings and check CPU cost separately.

Comparing ab65d7b1 with both the binding cleanup and the idle worker trim
on Linux (rbuild release, SoliDB 3.8.0, default allocator settings),
`--concurrent --bursts 4` gave these median anonymous PSS values across
three processes per build. Each measurement follows ten small GETs and
250 ms of idle time. These numbers describe memory after a burst, not
peak memory during uploads or steady-state memory under continuous load.

| Action reads | Before, MiB | After, MiB |
| --- | ---: | ---: |
| `req["body"]` (text) | 95.14 | 31.51 |
| `params["blob"]` (JSON) | 124.59 | 30.72 |

### Memory during upload processing

Use `--concurrent --bursts 2` to compare b30f900f with the shared request
body implementation. The script samples the server's anonymous PSS 100 ms
after submitting each burst of 20 POSTs, while the actions wait for 200 ms.
It checks that no response has finished at sampling time. This measures
overlap and can miss the peak. The idle sample follows ten small GETs and
a 250 ms wait after the last burst.

| Payload | During, before | During, after | Idle, before | Idle, after |
| --- | ---: | ---: | ---: | ---: |
| Text | 69.51 MiB | 54.08 MiB | 26.34 MiB | 28.75 MiB |
| JSON | 90.96 MiB | 71.72 MiB | 25.24 MiB | 28.41 MiB |

These are medians across three processes per binary on Linux with the
default allocator settings and rbuild release builds. The HTTP server and
the action share a single copy of the decoded request text. The parsed
JSON still has its own storage. Idle memory increased in this run.

With `--bursts 6`, in-flight medians changed from 75.75 to 59.95 MiB for
text and from 95.72 to 75.99 MiB for JSON. Idle medians changed from 33.23
to 34.21 MiB and from 34.12 to 32.96 MiB respectively. The repeatable
saving was during overlapping uploads.

### Multipart uploads

Run `python3 -B scripts/bench_request_memory.py OLD NEW --multipart --concurrent --bursts 8`.
Each payload splits roughly 1 MiB equally between a text field and a binary
file. After resuming, the controller returns the sum of the field length and
raw file size. The script measures server CPU time during the large POST
bursts, excluding warm-up, follow-up GETs and the idle wait.

These are medians across three processes per binary on Linux, using
`rbuild lang` release builds of 51fd5251 and the multipart changes.
The worker now consumes the parsed parts and writes Base64 into the VM
string in chunks. Memory is anonymous PSS in MiB.

| Allocator | In flight, before → after | Idle, before → after | CPU ms/upload, before → after |
| --- | ---: | ---: | ---: |
| Default | 86.67 → 68.83 | 37.65 → 40.38 | 2.875 → 2.500 |
| `MIMALLOC_PURGE_DELAY=0` | 73.11 → 54.14 | 32.32 → 34.00 | 4.750 → 4.438 |

Both runs showed lower memory while requests overlapped. Idle medians
increased, with overlapping ranges across processes. The in-flight sample
is taken 100 ms into each burst and does not measure peak RSS.

## Streaming a large response

The regression test `vm_stream_blocks_keep_their_request_until_the_last_chunk`
runs on one HTTP worker, writes more chunks than fit in the response channel,
checks the error path, then reads SSE and another raw response on that worker.

For a separate memory comparison, serve these two actions on the same build,
starting a fresh process for each sample. Both responses must have the same
SHA-256 digest and contain exactly 16 MiB.

```soli
def raw
  chunk = "a" * 8192
  stream(req, "text/plain") do |out|
    for i in 0...2048
      out.write(chunk)
    end
  end
end

def full
  render_text("a" * 16777216)
end
```

With a loopback client waiting 150 ms after the response headers before
reading the body, server Pss_Anon at the end of that wait was 5.93 MiB for
`raw` and 37.27 MiB for `full` (median of three processes each, Linux,
one worker, release build). This compares two ways of writing an action
during a slow read. It does not measure peak RSS. The streaming block holds
a worker until it finishes.
