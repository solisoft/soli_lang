# Per-execution statistics for SoliDB

This proposal covers the SoliDB server and its Rust client. Soli already reads a scan count and a restricted list of plan operators when an HTTP cursor supplies them.

## P0 integration status

The local SoliDB development server can return version 1 counters when started with `solidb --metrics` and given `profile: "counters"` on each profiled request. This includes HTTP and transactional calls. SoliDB 3.8.4 predates this work. Read totals from the first batch only. A result cache hit reports zero scans. Missing counters remain unknown, including unsupported distributed, columnar, historical and row-policy reads and writes.

The local Rust client at `df477014a59640f6c83d49b6b9cf7babd7b4d646` requests counters through `query_as_with_stats::<T>(database, sdbql, bind_vars, cache)`. It returns `rows`, optional `stats` and `frame_bytes`. Use the full frame size, including metadata and the four-byte prefix, for `db_bytes`. Direct operations can use `get_with_bytes` and `command_with_bytes`. Native execution time and plans remain unavailable.

Soli still uses the older client below. Once the new client is available from the shared Git remote, update the dependency lock, use the new methods for instrumented calls and request the counters explicitly for HTTP. Keep the existing unprofiled paths for ordinary requests.

## Baseline before profiling

In SoliDB 3.8.3 at revision `29d6831b`, `ExecuteQueryResponse` in `src/server/handlers/query.rs` contains `result`, `count`, `has_more` and optional fields including `id`, `cached`, `executionTimeMs`, `inserted`, `updated` and `deleted`. A cursor can return multiple batches. Soli counts the rows it receives and sums the lengths of the response bodies before decoding.

The diagnostic path in `crates/solidb-sdbql/src/sdbql/executor/explain.rs` has access to `documents_scanned`. The usual cursor response does not reliably supply that measurement. An estimated plan cannot establish how much work a particular execution performed. Rerunning the statement could repeat side effects, use a cache or see different data.

The Rust client pinned by Soli at `27a1d5af` returns a `Vec<T>` from `query_with_cache` and `query_as` in `clients/rust-client/src/client/query.rs`. Soli cannot see the MessagePack frame length or execution counters. The native transport is the default.

## Proposed contract

Add an optional `profile: "counters"` setting to individual HTTP, transactional and native calls. A separate `profile: "operators"` setting would also request operator names. Preserve the existing result shape, cache behavior and direct decoding into `T` for current clients.

An aggregation that visits 400,000 documents and returns one value could use this response.

```json
{
  "result": [88],
  "count": 1,
  "has_more": false,
  "stats": {
    "version": 1,
    "documents_scanned": 400000,
    "documents_returned": 1,
    "index_scans": 0,
    "full_scans": 1,
    "execution_time_ms": 2810.45,
    "peak_memory": 16777216,
    "bytes_returned": 4,
    "cache_hit": false,
    "plan": {
      "nodes": [{"type": "FullScan"}, {"type": "Aggregate"}, {"type": "Return"}]
    }
  }
}
```

| Field | Definition |
| --- | --- |
| `documents_scanned` | Documents actually examined by read operators before filtering and aggregation. Count each visit, including a second read of the same document. |
| `documents_returned` | Rows in the logical result before batching. A returned scalar counts as one row. |
| `index_scans` | Index traversals started. A separate `index_entries_scanned` could count visited entries, including covering index reads. |
| `full_scans` | Collection scans started without an index, including those that stop early. |
| `execution_time_ms` | Engine execution time in milliseconds from a monotonic clock, excluding transport. Keep `executionTimeMs` for older clients. |
| `peak_memory` | Peak bytes attributable to this execution. Omit when only process-wide memory is known. |
| `bytes_returned` | Encoded bytes of the current batch's result, excluding the envelope. Measure in the encoder. Omit if a second encoding would be necessary. |
| `cache_hit` | Whether the result cache served the response. Reusing a compiled plan alone does not count. |
| `plan.nodes[].type` | A bounded, ordered list of operator codes. Exclude statements, values, conditions, keys, tenant names and document excerpts. |

Counts and byte sizes are unsigned 64-bit integers. Omit an unavailable measurement or return `null`. Zero means the execution did no work of that kind. On a result cache hit, report zero scans if the engine can guarantee it. Never reuse the scan count of the execution that populated the cache.

For materialized results, send statement totals **only on the first batch**. Only `bytes_returned` applies to a single batch. If a future streaming cursor learns totals only at completion, version that variant and mark the final batch explicitly. Clients must never add cumulative totals together. Include nested reads once in the parent total. For distributed queries, sum the executing partitions once and report any estimates separately.

## Rust client

Keep existing methods and add a generic method such as `query_as_with_stats<T>` returning rows, optional counters and the received frame length. The decoder already knows the length before producing `T`. Expose the same measurement for direct document operations. Soli can then populate `db_bytes` on native connections. This frame length includes metadata, just like the HTTP response body length measured by Soli today.

## Acceptance checks

1. Cover an empty result with and without reads, an indexed lookup, a 400,000-document aggregation and a join that revisits documents.
2. Compare HTTP, transactional and native counters with and without a result cache. Include a cursor with over 1,000 rows and a partially filled final batch.
3. Run two concurrent statements with profiling enabled on only one. Exercise errors, cancellation and plans containing private literals.
4. Verify older clients with newer servers and the reverse. Measure CPU, allocation and transfer overhead with profiling enabled and disabled.
5. On the Soli side, `python3 -B scripts/test_request_performance.py path/to/soli` provides a simulated cursor and aggregation for cross-checking the contract.
