# Database access costs per HTTP request

An endpoint can load an entire collection in one query and return only a few rows. A query count or N+1 check alone misses this regression. The examples below use synthetic data.

## Runtime inventory and design

| Existing component | Integration |
| --- | --- |
| `model/query_log.rs` and `serve/request_scope.rs` | A bounded log already feeds the N+1 detector, dev bar and test assertions. Counters, route context and weak references use the same `request_local!` mechanism, which follows coroutine switches. |
| `serve/query_stats.rs`, `slow_queries`, spans and Prometheus | Production statistics by query shape and existing slow query tracking stay independent. Budgets never subtract process-wide counters to estimate request costs. |
| `model/crud.rs`, `model/batch.rs`, `solidb.rs` and `soli-solidb` | Return counters to the calling worker after network I/O. Record one entry per statement, even for multiple cursor batches. For `grouped`, add up the rows in each subresult under one physical call. |
| `soli-db/src/trace.rs` and `src/db/mod.rs` | SQL adapters pass row counts when the operation knows them. Unmeasured fields stay unavailable. |
| `RowLoader::finish` | Count each document hydrated into an ORM instance separately from returned rows. |
| `src/vm/vm.rs` | After a database operation, resolve the application file, line and method from the active frame without capturing locals. Calls outside an application frame can lack a source location. |
| `serve/finalize.rs` and `request_helpers.rs` | The test server sends selected fields as base64-encoded JSON in an internal header. The test client removes the header. Regular servers do not emit it. |
| `src/performance.rs` and `performance/runner.rs` | Budgets and detectors produce one report format for the test client and dev bar. The runner collects sanitized reports across workers only on request. |
| `soli-lint` | Performance and tenant rules share traversal of method chains. Performance warnings appear in text and JSON output, support the usual lint suppression mechanism and do not fail a lint run on their own. |
| `soli quality --bench` | The existing URL benchmark retains percentile and resource measurements. It shares the configuration and only probes an endpoint when a URL is configured. |

The [testing guide](../www/docs/testing-e2e.md#request-performance-budgets) covers commands, assertions and overrides. The [SoliDB proposal](solidb-request-stats.md) defines the missing counters.

## What the measurements mean

- HTTP time covers server handling through finalization. It excludes report construction and response transfer to the client. Database durations include transport and decoding. The total adds durations even when calls overlap.
- Returned rows, hydrated models and examined documents are separate counts. Direct document operations contribute to the query count. Write acknowledgements contribute zero read rows. Direct key lookups do not create synthetic N+1 groups.
- HTTP cursors use the bytes already received. The raw text API counts array elements with a deserializer that skips their contents. Soli never re-encodes results to measure their size. The current native driver omits byte lengths. The engine often omits scan counts. One unknown measurement makes the corresponding request total unavailable.
- The log keeps up to 10,000 details. Totals keep increasing beyond that point. Statement-level detectors and rankings cover the retained entries. The test header carries up to 32 query details, 8 slow calls and 64 warnings. It reduces those lists further to target 24 KiB of JSON. Soli evaluates budgets before this reduction. Check `truncated` before using query details as a complete trace.
- Performance reports exclude URL parameters, returned data, query text, binds and tenant bypass reasons. Plans include known operators only. The existing development query panel still supports local debugging. Keep that panel out of CI artifacts.
- The exact repetition detector compares statement text and ordered binds between writes. A repeated read can be intentional. Scan amplification, missing bounds and in-memory transformations are heuristics. The runtime tracks the original array through a weak reference. A copy, derived array or opaque scope can lose that association. The linter checks chains and the statement immediately following a local assignment. It cannot prove model identity or predicate equivalence.
- The report covers finalized application requests. Early static responses and work outside a request do not form HTTP scenarios. Browser specs that never use the HTTP helpers do not contribute to the runner's JSON file.

## Reproducing excessive reads

The [test controller](../tests/fixtures/_performance/app/controllers/scaling_controller.sl) compares two ways of reading 88 requirements on a real SoliDB instance with synthetic data. One path loads the entire series and filters in memory. The other selects the scope in the database and limits the result to 88 rows. The benchmark adds scopes outside the measured requests. At each size it verifies that the two responses contain exactly the same 88 identifiers.

| Scopes | Rows loaded and hydrated with an in-memory filter | With a database filter | Queries per variant | N+1 groups per variant |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 88 | 88 | 1 | 0 |
| 10 | 880 | 88 | 1 | 0 |
| 100 | 8,800 | 88 | 1 | 0 |

A budget of `max_documents_loaded = 88` catches the regression at 10 scopes. At 100 scopes the database sends about 2.7 MB for the in-memory filter and 27 kB for the database filter. The decline in bytes and hydration does not establish how many documents the engine examined. That counter is unavailable on this server. CI runs `scripts/bench_request_performance.py <binary> --check` to verify results, volumes, violations and request isolation without a wall-time threshold.

The [example JSON report](request-performance.example.json) comes from `soli test --performance --performance-report=json` with 100 scopes. The spec prepared its data before making the two HTTP calls. Timings and byte counts vary between runs. In this example, `assert_documents_loaded_under(response, 89)` deliberately fails on the path that loads the entire series.

```text
Performance budget exceeded

GET /scale/broad

Documents loaded: 8,800
Budget: < 89

Most expensive queries:

  8,800 documents   samples   app/controllers/scaling_controller.sl:13 ScalingController#broad
```

## Verification and overhead

Build with `rbuild --faithful lang`, put `solidb` on the path and run these two commands from the repository root.

```sh
python3 -B scripts/test_request_performance.py target/remote/release/soli
python3 -B scripts/bench_request_performance.py target/remote/release/soli 1500
```

The first script simulates an HTTP cursor to verify batching, direct client access, assertions and report privacy. An aggregation that examines 400,000 documents and returns one row exercises the diagnostic even when the local engine omits scans.

The second script creates a disposable SoliDB instance. It first checks isolation with two workers, eight concurrent clients and 48 requests per transport, first HTTP and then native. The scores scenario loads and hydrates 40 documents before counting two results. The report identifies the in-memory filter and points to `app/services/score_reader.sl:3`.

The local benchmark uses SoliDB 3.8.3, a single worker, HTTP keep-alive over loopback and `SOLI_DB_DRIVER=0`. It alternates the same optimized binary between normal and instrumented test modes in the order off, on, on, off. Each pass discards 50 warmup requests per route and measures 1,500 more. We ran this sequence five times for a total of 15,000 measured requests per route and mode.

All times are in microseconds. The two mode columns show the median of five run medians. To preserve pairing, we also subtracted the normal median from the test median **within each run**. The last columns summarize those five differences.

| Route | Normal | Test | Median paired difference | Range of differences |
| --- | ---: | ---: | ---: | ---: |
| `/empty` without database access | 77.41 | 82.16 | −6.52 | −11.81 to +14.11 |
| `/raw` with one SDBQL result row | 202.87 | 225.76 | +30.14 | −32.32 to +35.67 |
| `/page` with 20 models | 248.96 | 289.71 | +41.39 | +7.12 to +43.86 |
| `/scores/:id` with 40 models | 297.89 | 337.09 | +40.55 | +19.95 to +90.82 |

The difference includes test instrumentation, N+1 logging, report generation and header transfer. The client times the full response without decoding the report. These small synthetic scenarios are sensitive to machine load. Negative differences on the two lightest routes illustrate the noise in individual runs. The benchmark does not measure production changes across versions or the cost of rendering the development panel. Prefer volume counters in CI.

## P2 feasibility of growth assertions

The instrumented response supports a future `assert_scales` helper. Its contract should separate setup from the cost of each measured request. Use a worker-specific database or an explicit reset for every independent sample. A transaction opened only in the test process cannot isolate the HTTP server.

1. Fix the page size, ordering, data distribution and requested scope. Grow only the data outside that scope. For example, keep 88 requirements and add 10, 100 and then 1,000 unrelated scopes.
2. Generate each dataset independently, verify its size and compare functional output before comparing costs. An empty or failed endpoint must never pass a growth check.
3. At each size, collect query counts, returned rows, hydrations and available scans. Separate cold and warm runs. Apply absolute budgets and an explicit tolerance per metric. For a page size of 20, start above 20 or adjust the reference with `min(size, 20)`.
4. For a constant expectation, compare each point with the first full page plus the tolerance. With a fixed call and 20 expected rows, a tolerance of one accepts both `[20, 20, 20]` and `[20, 21, 20]`. It rejects `[20, 200, 2000]` even when durations are identical.
5. For a tentative classification, take three input sizes a factor of ten apart. Compare successive differences in cost to remove fixed overhead. A ratio near 10 suggests linear growth and a ratio near 100 suggests quadratic growth. Zero differences, opposite signs, pagination thresholds or plan changes make this inference unreliable. Collect more points before assigning a class. Three measurements cannot prove asymptotic complexity.
6. Mark a scenario unverifiable if a required counter is missing. Report the budget, measurement and dominant queries by collection and source for each size. Keep wall time descriptive. A quadratic application loop over an already loaded dataset would require a separate metric such as a VM iteration counter.

Today a suite can repeat the same HTTP helper after each setup and apply the same volume assertions. This protects the invariant while the general growth classifier remains a proposal.
