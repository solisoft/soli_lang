# Runtime performance measurements

These local measurements compare the optimized VM at `819160b6` with the same build including the runtime changes below. The inputs are synthetic. Application-wide gains depend on how much time each request spends on these operations.

## Reproduction

Build with `rbuild --faithful lang` and run the following from the repository root.

```sh
bin=target/remote/release/soli
"$bin" --vm bench/cross-language/bench_all.sl
"$bin" --vm bench/micro/bench_scaling.sl
"$bin" --vm --profile=cpu --profile-hz 999 --profile-out /tmp/scaling.cpu.folded bench/micro/bench_scaling.sl
"$bin" --vm --profile=alloc --profile-out /tmp/scaling.alloc.folded bench/micro/bench_scaling.sl
python3 bench/micro/bench_truncate_words.py "$bin"
python3 -B scripts/bench_runtime_paths.py path/to/before path/to/after
```

## Before and after

The [HTTP benchmark](../scripts/bench_runtime_paths.py) runs one worker on loopback without a database. The controllers generate their inputs on each request. The client checks a response against an independent expected value before each series. Two alternating passes per binary each use 50 warmup requests and 250 timed requests per route over a persistent connection. The table gives the median of 500 requests per route including transport.

| HTTP workload | Before (µs) | After (µs) | Before / after |
| --- | ---: | ---: | ---: |
| Return OK | 60.48 | 56.81 | 1.06× |
| Sort 2,000 rows by score and return 20 | 1,087.85 | 520.51 | 2.09× |
| Index 4,000 mixed Unicode characters in sequence | 1,458.78 | 297.16 | 4.91× |
| Format a date 1,000 times | 422.22 | 348.49 | 1.21× |

Running the same binary on both sides produced differences of up to about 6%. The empty route falls within that variation.

The following VM timings are medians of three benchmark runs per binary. The date workload uses the best of seven samples per run. The scaling workloads use the median of seven.

| VM workload | Before (ms) | After (ms) |
| --- | ---: | ---: |
| Sort 16,000 shuffled scores by field | 7.306 | 1.846 |
| Sort 16,000 already ordered scores by field | 0.644 | 0.385 |
| Index 16,000 Unicode characters in sequence | 12.997 | 0.854 |
| Alternate a read and an append 8,000 times | 0.641 | 0.698 |
| Format a date 20,000 times | 6.247 | 4.909 |

The growing string case was about 9% slower in this run. Keep it as a regression check because retaining a shared reference across every append can force a full copy on every iteration.

## Baseline alternatives

The [scaling benchmark](../bench/micro/bench_scaling.sl) checks equality before timing, alternates the order of the variants and reports median elapsed milliseconds per invocation over seven samples. Data generation, printing and equality checks are outside the timed loops. Index construction is inside. Each cell below shows the first variant followed by the second. The profiler ran separately. Allocation totals measure cumulative traffic, not peak memory.

| Operation | 2,000 | 4,000 | 8,000 | 16,000 |
| --- | ---: | ---: | ---: | ---: |
| Repeated find_by / build index_by once | 0.66 / 0.11 | 2.72 / 0.24 | 10.80 / 0.51 | 42.76 / 1.07 |
| Unicode indexing / direct iteration | 0.38 / 0.07 | 1.11 / 0.15 | 3.70 / 0.29 | 13.22 / 0.58 |
| sort_by field / sort_by block | 0.67 / 0.22 | 1.48 / 0.49 | 3.45 / 1.09 | 7.57 / 2.23 |

## Changes and trade-offs

### Field sorting

Previously, the [VM array dispatcher](../src/vm/vm_array_methods.rs) looked up and cloned two hash values per comparison. In the baseline, a block that extracted each key once beat the field form by 3.4× on 16,000 shuffled scores. Already sorted rows reversed the result at 0.79 ms for the field and 0.85 ms for the block.

The [field sorter](../src/interpreter/executor/calls/array_ops.rs) now reads one key per row. It checks adjacent keys before allocating sort indices. When a sort is needed, it applies the existing stable merge order to indices and drops the key buffer before collecting the result. This costs a temporary vector of keys. The comparator retains the same handling of missing fields, ties, NaN and mixed types.

### Repeated array lookup

[Array.find_by](../src/interpreter/executor/calls/array_ops.rs) scans from the start. The benchmark searches near the end for one unique ID per 100 rows. Doubling both the number of records and the lookup count quadruples the work. At 16,000 rows, 160 probes were about 40 times faster with one index. A single probe took 0.27 ms versus 0.98 ms to build and use the index. Four probes were close to break-even and eight clearly favored the index. Earlier matches move that threshold.

The [lint warning](../www/docs/linting.md#performance) suggests a local index when it sees a two-argument search with a literal field in a loop. It does not rewrite the call. An index keeps the last duplicate and find_by returns the first. Array mutation and key equality also matter. Building indexes accounted for 72.6% of cumulative allocations in the original baseline suite before adding the growing string case, which deliberately rebuilds an index for each lookup-count trial. Reuse an index only while the data stays unchanged.

### Sequential UTF-8 indexing

The [general lookup](../src/interpreter/executor/calls/string_methods.rs) checks the prefix for ASCII and uses a fresh character iterator for Unicode. The benchmark counts matches in a string of repeated `é` characters. Previously, repeated indexing cost about 23 times as much as direct iteration at 16,000 characters.

The [VM](../src/vm/vm.rs) keeps one forward cursor per dispatch loop. After two consecutive reads at the same byte length, it keeps a shared reference to the immutable string and the byte position of the next character. It checks string identity before resuming. It releases the reference on reaching the end. Isolated reads of a growing string avoid forcing a copy on the next append. Negative indices and jumps use the regular lookup. Alternating between strings or stepping by more than one can still require repeated scans. Direct iteration remains a good choice when only the character is needed.

### Date formatting

The [formatter](../src/interpreter/builtins/datetime_class.rs) now writes directly to a Soli string using chrono's fallible writer. A valid pattern is parsed once. If formatting fails, the existing validator distinguishes invalid directives from other formatting errors and preserves the original error text. The type checker also accepts the runtime's optional string locale.

## Native whole-word truncation

The [CPU benchmark](../bench/micro/bench_truncate_words.py) measures child process user and system time. It takes the median of seven differences between 45,000 and 5,000 iterations per variant to remove fixed setup costs. Both paths produce the same 20 words and ellipsis on single-space inputs. There is no HTTP or JSON work.

| Words | Native µs per call | Split, slice, join and append µs per call | Ratio |
| ---: | ---: | ---: | ---: |
| 40 | 0.247 | 1.187 | 4.81× |
| 400 | 0.236 | 6.906 | 29.33× |

## Collection and string benchmarks

Run the [collection and string benchmark](../bench/micro/bench_materialization.sl) on the optimized VM with the changes described above.

```sh
"$bin" --vm bench/micro/bench_materialization.sl
"$bin" --vm --profile=alloc --profile-out /tmp/materialization.alloc.folded bench/micro/bench_materialization.sl
```

The baseline below compares existing APIs on the same binary before the record and string optimizations. Each pair checks output equality before timing. Each cell gives milliseconds per call for both variants, using the median of three runs of seven alternating samples. The alternatives have narrower semantics in some cases.

| Operation / alternative | 1,000 items | 2,000 items | 4,000 items |
| --- | ---: | ---: | ---: |
| Hash records with uniq / uniq_by("id") | 3.158 / 0.044 | 13.196 / 0.127 | 50.528 / 0.293 |
| Filter with contains / intersection | 1.156 / 0.019 | 4.506 / 0.032 | 19.472 / 0.105 |
| Drain with shift / iterate with for | 3.259 / 0.016 | 12.697 / 0.033 | 50.633 / 0.066 |
| Sort then first / min_by | 0.033 / 0.016 | 0.066 / 0.031 | 0.134 / 0.064 |

### Same calls before and after the collection and string changes

Both optimized builds include the earlier sorting, indexing and date changes. The VM timings below use three runs per binary, alternating the starting binary between pairs. The record fixture uses two fields and repeats each ID twice unless otherwise indicated.

| VM workload | Before (ms) | After (ms) |
| --- | ---: | ---: |
| `uniq()`, 1,000 records | 3.332 | 0.046 |
| `uniq()`, 2,000 records | 12.771 | 0.095 |
| `uniq()`, 4,000 records | 51.920 | 0.199 |
| `uniq()`, 4,000 identical records | 0.109 | 0.101 |
| `uniq()`, 4,000 records with four distinct values | 0.185 | 0.195 |
| `uniq()`, 4,000 distinct records | 102.428 | 0.180 |
| `substring(0, 20)`, 128,000 characters | 0.11304 | 0.00016 |
| `insert(0, "X")`, 128,000 characters | 0.43396 | 0.00481 |

The same [HTTP benchmark](../scripts/bench_runtime_paths.py) also runs these routes. Rows and strings are built on every request. The records route returns the ordered IDs after deduplication. The preview route returns the first 20 characters. The insertion route returns the resulting byte count.

| HTTP workload | Before (µs) | After (µs) | Before / after |
| --- | ---: | ---: | ---: |
| Return OK | 62.86 | 64.15 | 0.98× |
| Deduplicate 1,000 records | 3,401.23 | 268.37 | 12.67× |
| Preview 128,000 characters | 198.85 | 84.09 | 2.36× |
| Prepend to 128,000 characters | 564.45 | 85.43 | 6.61× |
| Generate and reduce 20,000 integers | 2,371.25 | 2,640.92 | 0.90× |

**Regression observed before the callback changes below.** The integer reduction control was about 11% slower over HTTP in this build. The isolated `Array.reduce` benchmark in `bench/cross-language/bench_all.sl` went from 0.647 to 0.841 ms. Repeating the callback in isolation reproduced the slowdown. The [VM callback loop](../src/vm/vm_callback_loop.rs) was unchanged. The cause remains unknown. The native `Array.sum` control measured 0.0062 ms in both builds for the same integer array.

### Runtime changes

1. [Array.uniq](../src/interpreter/executor/calls/array_ops.rs) previously searched all previously seen hashes for structural equality. For arrays with at least 16 records, the new implementation checks for a single repeated value before allocating an index. Otherwise it combines independent hashes of key-value pairs in any order. It uses the same numeric normalization as scalar deduplication and checks equality on fingerprint matches. A collision, a mixed array or an unsupported field such as a nested record falls back to the original algorithm. Two records with the same ID and different labels both survive `uniq()`. Use `uniq_by("id")` only when the ID defines uniqueness.
2. [Substring extraction](../src/interpreter/executor/calls/string_methods.rs) previously counted the entire string and materialized a vector of Unicode characters for a non-ASCII slice. Bounded forward scans now stop at the required character boundary. A negative start in the one-argument form scans from the end. Whole-string results share the original storage.
3. [String insertion](../src/interpreter/executor/calls/string_methods.rs) now locates one character boundary and appends the two original UTF-8 slices and the insertion into a preallocated string. An empty insertion still validates the index.

### Lint warnings

The [performance rules](../www/docs/linting.md#performance) are syntactic. A receiver can have a custom implementation and the linter cannot infer uniqueness or mutation. All three warnings leave the source unchanged.

- `performance/shift-in-loop` flags repeated shifts. [Array.shift](../src/vm/vm_array_methods.rs) clones the array and removes its first item. Draining 4,000 entries copies 8,002,000 slots. An isolated allocation profile attributed 183.3 MiB of cumulative allocations to one call to `drain` over 4,000 integers. Peak memory is a separate metric. Suggest iteration when the loop only consumes the elements in order. Other references may still need the original array.
- `performance/linear-membership-in-loop` flags possible array scans. A membership filter scans the second array for every element. The fixture selects even integers from a unique sequence. `[1, 1, 2].intersection([1])` returns `[1]`, while filtering retains both ones. When duplicates matter, build a membership index once and keep the filter. Check key equality and avoid reusing an index across mutations.
- `performance/sort-for-extreme` checks field sorts followed by `first` or `last`. With ties, `max_by` keeps the first maximum while a stable ascending sort followed by `last` keeps the last maximum. Consider `min_by` for ascending field sorts followed by `first` only when every record has a comparable field. Missing fields are skipped by `min_by`. The timing here covers two mostly ordered runs of integer IDs.

## Callback costs and growing collections

The two binaries use the same release profile. The first includes the field sort, UTF-8 cursor and date improvements. The second also includes record deduplication and the string changes. Run these checks from the repository root.

```sh
"$bin" --vm bench/micro/bench_callbacks.sl
python3 -B bench/micro/bench_callback_cpu.py path/to/before path/to/after
python3 -B scripts/bench_runtime_paths.py path/to/before path/to/after --callbacks
```

### Historical scope of the callback regression

The [CPU comparison](../bench/micro/bench_callback_cpu.py) checks the computed total and measures child CPU time on Unix. Each sample subtracts a 100-call run from a 1,100-call run. This historical table shows median microseconds per call over three samples per binary on each logical CPU, selected with `taskset -c`. Each call processes 2,000 elements. The HTTP comparison also checks each route against an independent expected response. Under concurrent host load the median empty route varied from 89 to 297 µs across builds in one HTTP run, so small wall-time differences are inconclusive.

| Workload | CPU 4 before | CPU 4 after | CPU 2 before | CPU 2 after |
| --- | ---: | ---: | ---: | ---: |
| Integer reduce with addition | 91.80 | 133.21 | 67.36 | 92.61 |
| Count above a captured threshold | 88.72 | 133.12 | 74.80 | 96.61 |
| Count above the literal 10 | 15.89 | 16.67 | 14.68 | 15.21 |
| Map a score field then sum | 95.69 | 139.63 | 93.60 | 135.18 |
| Native sum_by on the same field | 62.61 | 61.64 | 58.30 | 57.38 |

All three slower cases used a callback frame per element in the [VM loop](../src/vm/vm_callback_loop.rs). The literal comparison runs through `Kernel::of` and `run_kernel`. The matcher at that point excluded reductions and had no template for the captured threshold or field projection. This narrows the investigation to the frame path without establishing the underlying cause. Measure frame entry, argument movement and return separately before changing dispatch. Keep timeout checks, source locations and fallback behavior intact. Any new numeric template must handle seeds, empty inputs, type changes and overflow exactly as the regular callback does.

### Quadratic accumulation before the callback changes

The [scaling script](../bench/micro/bench_callbacks.sl) checks paired results before timing. Isolated allocation profiles for 4,000 elements include the same fixture setup in each pair. The figures below subtract that common cost by comparing cumulative allocations in `run_callbacks` and its callees. They do not measure peak memory.

| Operation | Alternative on this fixture | Extra allocation |
| --- | --- | ---: |
| `result += [v]` in a loop | `result.push(v)` | 183.5 MiB |
| `reduce(fn(a, x) a + [x], [])` | Loop with `push` | 183.5 MiB |
| Concatenate 4,000 eight-byte strings using reduce | `join("")` | 61.1 MiB |
| `filter(fn(x) x > 10).first()` | `find(fn(x) x > 10)` | 93.8 KiB |

[Array addition](../src/interpreter/executor/operators.rs) copies both operands into a new vector. Appending 4,000 singletons this way copies 8,002,000 slots. The [VM string addition](../src/vm/vm.rs) also rebuilds the growing prefix. In two HTTP runs on the second binary, constructing and returning 1,000 integers with repeated array addition took 3.81–4.97 ms versus 0.15–0.24 ms with push. Concatenation took 1.67–1.94 ms versus 0.33 ms with join.

A conversion from filter to find is safe only when skipping later predicate evaluations preserves effects and errors. A projection followed by sum is only comparable to sum_by when field access and numeric handling agree.

### Callback and array fixes

Compare the build immediately before the callback changes with the updated VM using the commands above. Both builds include the record and text optimizations. The [CPU script](../bench/micro/bench_callback_cpu.py) now increases the iteration count for short calls to reduce startup noise. It subtracts 100 iterations from each run and reports the median of three differences per binary. These measurements used logical CPU 4. A separate run on CPU 2 confirmed the direction of all three targeted improvements.

| CPU per call, 2,000 elements | Before (µs) | After (µs) |
| --- | ---: | ---: |
| Integer reduce with addition | 87.83 | 3.73 |
| Count above a captured threshold | 89.59 | 7.24 |
| Count above the literal 10 | 7.45 | 7.38 |
| Map a score field then sum | 95.68 | 28.13 |
| Native sum_by on the same field | 50.53 | 50.62 |
| Native integer sum | 0.72 | 0.71 |

The HTTP cases below use the same controller code on each binary. Each median covers 500 requests after warmup and includes data generation, response rendering and loopback transport. The empty route measured 63.02 and 62.23 µs.

| HTTP workload | Before (µs) | After (µs) | Before / after |
| --- | ---: | ---: | ---: |
| Build 1,000 integers with array += and return JSON | 3,425.07 | 161.37 | 21.22× |
| Concatenate 4,000 strings using reduce | 1,351.10 | 265.09 | 5.10× |
| Sum 20,000 integers using reduce | 1,691.55 | 826.53 | 2.05× |
| Count 20,000 integers above a captured threshold | 1,704.92 | 885.57 | 1.93× |

The [VM callback loop](../src/vm/vm_callback_loop.rs) recognizes additive reductions, appending one element to an array accumulator, projections of a literal string key on a hash and numeric comparisons with a captured right operand. Unsupported values and integer overflow resume ordinary evaluation at the current element. The accumulator and index advance only on success. A fallback can change a captured threshold, so each new run reads the capture again. General callbacks still use frames. These changes avoid the observed slowdown for the measured expressions. They do not establish why frame execution slowed down between the earlier builds.

[Array addition assignment](../src/vm/vm.rs) reuses the buffer only when the variable still holds the original array after evaluating the right operand and the array is exclusively owned. With 4,000 singletons, the median time for the loop fell from 48.94 to 0.31 ms. Cumulative allocations above the push control fell from 183.5 MiB to about 281 KiB. Keeping snapshots of the array can still require copying.

The [intermediate-array warning](../www/docs/linting.md#performance) suggests checking whether an application can avoid materializing a filtered or projected array. This is a memory trade-off. In the numeric benchmark above, the optimized projection plus sum is faster than sum_by while retaining an intermediate array. There is no automatic rewrite.

## SQL relations, hash updates and compound callbacks

These measurements compare optimized builds immediately before and after the relation, hash and compound callback changes. The first two commands run once per binary per trial. CPU measurements used logical CPU 4. The HTTP comparison uses a disposable local application.

```sh
python3 -B scripts/bench_sql_relations.py "$bin"
"$bin" --vm bench/micro/bench_hash_scaling.sl
python3 -B bench/micro/bench_callback_cpu.py "$before" "$after"
python3 -B scripts/bench_runtime_paths.py "$before" "$after" --collections
```

### SQL relation assembly and counting

The [SQLite fixture](../scripts/bench_sql_relations.py) gives one article a distinct link to each tag. Seeding and verification run outside the timer. The plain read measures loading the same tags without processing any links. Both this table and the hash table show before → after in milliseconds, using the median of three alternating runs with seven samples after warmup per run.

| Operation | 1,000 | 2,000 | 4,000 |
| --- | ---: | ---: | ---: |
| Direct association | 10.113 → 2.163 | 39.505 → 4.680 | 141.593 → 9.542 |
| Eager loading with `includes` | 3.727 → 3.275 | 10.839 → 6.317 | 30.411 → 11.992 |
| Count only with `includes_count` | 2.890 → 0.930 | 8.725 → 1.475 | 25.909 → 2.854 |
| Plain tag read | 0.692 → 0.873 | 1.700 → 1.441 | 2.932 → 3.018 |

The [direct loader](../src/interpreter/builtins/model/crud.rs) deduplicates keys in first-seen order and indexes the fetched targets. The [eager loader](../src/interpreter/builtins/model/query.rs) deduplicates the keys it requests and preserves repeated links in the result. SQL counts group rows by parent in the database. A link counts only if its target exists and is visible. Parents without matches receive zero.

Adding an unused 8 KiB field to each of 1,000 tags gave a count-only median of 8.878 → 1.120 ms. These timings apply to SQLite. SoliDB uses its existing count subquery.

### Accumulating and pruning hashes

The [hash benchmark](../bench/micro/bench_hash_scaling.sl) prepares single-entry patches outside timing and checks both values and iteration order. Both removal cases keep the original source intact.

| Operation | 1,000 | 2,000 | 4,000 |
| --- | ---: | ---: | ---: |
| Reassign merge per patch | 7.862 → 0.117 | 32.652 → 0.278 | 135.882 → 0.528 |
| Reassign update per patch | 8.071 → 0.121 | 32.712 → 0.250 | 134.171 → 0.614 |
| Direct writes | 0.343 → 0.321 | 0.695 → 0.558 | 1.441 → 1.406 |
| Copy and delete the first half in a loop | 0.947 → 0.027 | 3.774 → 0.049 | 16.976 → 0.124 |
| Remove the same keys with except | 0.038 → 0.025 | 0.076 → 0.045 | 0.179 → 0.102 |

The VM can reuse a temporary hash or a local about to be overwritten when no other references can observe it. A patch containing the old hash forces a copy. For an array of at least eight supported keys and a loop body consisting solely of a discarded local hash deletion, the VM can mark positions and compact once. Other loops retain per-key dispatch. The same ordered removal algorithm powers `except` on a copy.

### Compound callbacks

For 2,000 elements, the [CPU benchmark](../bench/micro/bench_callback_cpu.py) checks the computed total and subtracts a shorter run to account for startup. Each row gives the median of three runs of three paired CPU measurements. A mixed operand or arithmetic overflow returns control to the ordinary VM at that element, preserving the partial result.

| Expression | Before (µs) | After (µs) |
| --- | ---: | ---: |
| `reduce` | 3.74 | 4.41 |
| `sum` | 0.72 | 0.62 |
| `captured` | 7.34 | 2.61 |
| `literal` | 7.37 | 2.69 |
| `projection` | 27.64 | 27.82 |
| `sum_by` | 50.36 | 50.8 |
| `field_threshold` | 127.6 | 21.35 |
| `field_literal` | 106.26 | 16.94 |
| `even` | 104.17 | 13.2 |
| `weighted_reduce` | 89.08 | 17.08 |
| `mapped_sum` | 17.25 | 16.84 |
| `field_reduce` | 84.63 | 19.51 |

The plain additive `reduce` control was slower on CPU 4. A longer check with 50,000 extra repetitions measured 3.48 → 3.54 µs on CPU 2, 3.56 → 4.09 µs on CPU 4 and 3.53 → 3.46 µs on CPU 6. The improvement in weighted and field reductions does not extend to plain addition.

### HTTP checks

The [HTTP comparison](../scripts/bench_runtime_paths.py) verifies responses before timing. Each median covers two runs of 250 requests and includes input creation. The hash fixtures apply 500 patches or remove 1,000 of 2,000 entries. The array fixtures process 10,000 elements. The empty route indicates baseline variation. Small differences near that variation are inconclusive.

| Route | Before (µs) | After (µs) |
| --- | ---: | ---: |
| `/empty` | 64.80 | 68.53 |
| `/mergepatches` | 2196.08 | 187.30 |
| `/updatepatches` | 2178.10 | 172.76 |
| `/prune` | 3547.04 | 338.44 |
| `/sum` | 478.20 | 471.79 |
| `/above` | 531.85 | 486.54 |
| `/weighted` | 921.60 | 580.46 |
| `/even` | 957.00 | 553.56 |
| `/scores` | 1617.62 | 1182.72 |
| `/total` | 1499.91 | 1150.05 |

## Dynamic hash access

The [hash access benchmark](../bench/micro/bench_hash_access.py) runs the same loop bodies in two optimized Soli VMs and Ruby 4.0.10 with YJIT off and on. It prepares keys and source data before timing. Each result is the median of three process medians, with ten warmup and 51 timed samples per process. A small sample batches 250 calls. The benchmark verifies results and key order after timing. All four programs ran on logical CPU 4.

```sh
taskset -c 4 python3 -B bench/micro/bench_hash_access.py "$before" "$after" --ruby
python3 -B scripts/bench_runtime_paths.py "$before" "$after" --hashes
```

The write loop builds a fresh hash with `dest[k] = value`. The read loop sums integer values using `total += source[k]`. The VM recognizes these complete loop bodies over arrays. Unsupported operands resume ordinary execution at the first unprocessed key. The identity case writes `dest[k] = k`. At this stage the transform loop, `dest[k] = source[k] + 1`, still used ordinary indexed access. The following section measures the later arithmetic optimization. The numbers include iteration and the enclosing function, so they cannot isolate the cost of a single lookup.

| Keys | Entries | Operation | Before (µs) | After (µs) | Ruby (µs) | Ruby + YJIT (µs) |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| int | 6 | write | 0.555 | 0.281 | 0.356 | 0.186 |
| int | 6 | identity | 0.546 | 0.269 | 0.346 | 0.176 |
| int | 6 | read | 0.462 | 0.190 | 0.304 | 0.117 |
| int | 6 | transform | 0.710 | 0.677 | 0.426 | 0.220 |
| int | 4000 | write | 350.714 | 56.505 | 245.816 | 142.665 |
| int | 4000 | identity | 358.582 | 56.505 | 247.870 | 144.718 |
| int | 4000 | read | 226.498 | 23.127 | 163.884 | 52.437 |
| int | 4000 | transform | 470.161 | 372.887 | 263.389 | 147.033 |
| short | 6 | write | 0.617 | 0.302 | 0.558 | 0.378 |
| short | 6 | identity | 0.623 | 0.305 | 0.556 | 0.374 |
| short | 6 | read | 0.484 | 0.231 | 0.375 | 0.188 |
| short | 6 | transform | 0.765 | 0.719 | 0.684 | 0.476 |
| short | 4000 | write | 383.615 | 64.373 | 461.077 | 362.453 |
| short | 4000 | identity | 381.947 | 66.996 | 493.046 | 370.328 |
| short | 4000 | read | 228.643 | 45.061 | 251.587 | 103.913 |
| short | 4000 | transform | 500.202 | 422.955 | 545.172 | 435.789 |
| long | 6 | write | 0.617 | 0.330 | 0.605 | 0.421 |
| long | 6 | identity | 0.670 | 0.327 | 0.597 | 0.425 |
| long | 6 | read | 0.454 | 0.236 | 0.387 | 0.203 |
| long | 6 | transform | 0.770 | 0.779 | 0.743 | 0.547 |
| long | 4000 | write | 394.821 | 71.764 | 465.525 | 373.884 |
| long | 4000 | identity | 438.929 | 75.340 | 472.387 | 377.932 |
| long | 4000 | read | 234.842 | 49.591 | 243.292 | 113.270 |
| long | 4000 | transform | 522.375 | 449.657 | 593.993 | 440.057 |

The HTTP fixtures build 4,000 keys and any required source hash inside each request. The text version interpolates each key. The benchmark verifies output before timing each route. Each median covers two runs of 250 requests.

| Route | Before (µs) | After (µs) |
| --- | ---: | ---: |
| `/empty` | 75.39 | 66.45 |
| `/intwrite` | 702.50 | 390.71 |
| `/intread` | 851.05 | 681.68 |
| `/inttransform` | 1131.71 | 1161.48 |
| `/textwrite` | 946.23 | 621.21 |
| `/textread` | 1144.31 | 840.27 |
| `/texttransform` | 1486.88 | 1343.96 |

### Integer arithmetic in hash loops

The VM recognizes a loop over an array of keys whose only statement is
`dest[k] = source[k] + delta`. It also supports subtraction and multiplication.
Both maps must be locals. The right operand can be an integer literal or a
local integer. The result is checked before each write. If a key is missing,
a value changes type or the calculation overflows, the regular VM resumes at
that key. When the source and destination refer to the same map, a repeated
key sees the previous write.

These timings compare the previous indexed-access build and the arithmetic
build with the same protocol as above. The default transform adds one to
each value. The reverse case assigns distinct values and traverses the keys
in reverse insertion order. Each run checks the result and key order.

```sh
taskset -c 4 python3 -B bench/micro/bench_hash_access.py "$before" "$after" --ruby --reverse
```

| Order | Keys | Entries | Before (µs) | After (µs) | Ruby (µs) | Ruby + YJIT (µs) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Forward | int | 6 | 0.650 | 0.286 | 0.422 | 0.224 |
| Forward | int | 4000 | 361.919 | 74.863 | 270.352 | 167.811 |
| Forward | short | 6 | 0.717 | 0.329 | 0.696 | 0.493 |
| Forward | short | 4000 | 401.735 | 107.050 | 543.709 | 426.221 |
| Forward | long | 6 | 0.753 | 0.341 | 0.750 | 0.553 |
| Forward | long | 4000 | 433.207 | 118.494 | 738.270 | 451.468 |
| Reverse | int | 6 | 0.798 | 0.289 | 0.431 | 0.226 |
| Reverse | int | 4000 | 400.066 | 80.824 | 298.875 | 164.576 |
| Reverse | short | 6 | 0.755 | 0.331 | 0.701 | 0.490 |
| Reverse | short | 4000 | 424.623 | 116.825 | 576.490 | 475.392 |
| Reverse | long | 6 | 0.771 | 0.347 | 0.767 | 0.556 |
| Reverse | long | 4000 | 468.493 | 124.454 | 678.219 | 624.228 |

The HTTP fixtures also create the input and sum the resulting values.
The write and read routes serve as controls.

| Route | Before (µs) | After (µs) |
| --- | ---: | ---: |
| `/empty` | 69.67 | 59.86 |
| `/intwrite` | 413.16 | 376.27 |
| `/intread` | 624.48 | 691.36 |
| `/inttransform` | 1036.10 | 751.48 |
| `/textwrite` | 559.19 | 568.39 |
| `/textread` | 884.82 | 852.23 |
| `/texttransform` | 1348.90 | 919.86 |

The forward integer read control rose from 22.89 to 25.75 µs for 4,000
entries and from 624 to 691 µs over HTTP. The reverse-order read control
fell from 36.96 to 25.75 µs. The transformation results apply to the
specific loop above. Ruby with YJIT still finished the six-integer
transformation faster in both orders.
