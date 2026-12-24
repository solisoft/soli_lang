# Removing Tokio's global timer wheel from every HTTP request

When we profiled Soli 3.8.1 under load on a 32-core box, we expected the bytecode VM or the crossbeam worker queue to sit at the top of the flamegraph. Instead, `perf` pointed straight at Tokio's timer wheel mutex: every single HTTP request was registering and tearing down a 40-second timeout even though it finished in 0.3 ms.

Replacing that per-request `tokio::time::timeout` with a 64-shard, 1-second `tokio::sync::watch` watchdog gave, in two rounds against 3.8.1, 17% to 42% more requests per second on the routes without a database. The database routes gained 51% and 61% in one round and lost in the other, when the shared machine was busy:

<figure style="margin:1.5rem auto;max-width:1024px;">
  <img src="/images/blog/replacing-tokio-timeout-with-a-sharded-watchdog.svg" width="1024" height="576" alt="Before: 16 Tokio worker threads contending on the global timer wheel mutex. After: one background task ticking every second across 64 watch shards. Gains over Soli 3.8.1 in rounds one and two: /json +42% and +25%, /template +36% and +17%, /db -50% and +61%, /db-template -22% and +51%; the host was busy during the database cells of round one." style="display:block;width:100%;height:auto;border-radius:12px;border:1px solid #30363d;background:#0b0d0f;">
  <figcaption style="text-align:center;color:#8b949e;font-size:0.875rem;margin-top:0.5rem;">Moving the 40-second backstop off Tokio's global timer wheel, measured in two rounds on a shared host.</figcaption>
</figure>

| Route | Soli 3.8.1 (R1 / R2) | With sharded watchdog (R1 / R2) | Gain (R1 / R2) | p99, better round |
|---|---:|---:|---:|---|
| `/json` | 405k / 424k | 576k / 529k | **+42% / +25%** | 1.36 → 0.84 ms |
| `/template` | 442k / 447k | 599k / 524k | **+36% / +17%** | 1.28 → 0.79 ms |
| `/db` | 174k / 174k | 87k\* / 281k | **−50%\* / +61%** | 2.22 → 1.37 ms |
| `/db-template` | 179k / 181k | 140k\* / 273k | **−22%\* / +51%** | 2.20 → 1.41 ms |

*\*During Round 1's `/db` cells the shared host's load average spiked from 11 to 33 (p99 jumped to 11.96 ms). In Round 2 the watchdog build held 281k / 273k req/s at 1.37 / 1.41 ms p99, while Soli 3.8.1 ran immediately after at 174k / 181k (2.2 ms p99).*

The two rounds are far apart, and one of them is unusable for the database routes. Read the direction, not the decimals: a quiet machine and more rounds would be needed to give each route one number.

## What we ruled out first

Before touching the timeout, we tried the obvious suspects and measured each one in A/B/A/B against `soli-3.8.1`:

- **Pre-converting `pluck` field keys and switching `response_cache` to an MRU `Vec`:** real, clean win (+0.6% to +0.9% on `/template`, `/db` and `/db-template`), not the big lever.
- **Sharding the `crossbeam::bounded` MPMC worker queue** (4 workers per shard instead of one shared queue): no consistent gain — reverted.
- **Caching non-standard `HeaderName` constants** (`x-request-id`, `permissions-policy`, `cross-origin-*`, `x-robots-tag`): avoids per-response allocations, kept.

And an early trap worth admitting: a previous benchmark run left an orphaned `soli` process pinned to port `15080`, so subsequent `--strict-port` runs exited immediately while `oha` kept hammering the orphan. Adding `kill -0 "$SOLI_PID"` before every cell and switching to dedicated ports (`15980` / `16945`) fixed our measurements for good.

## What `perf record` actually showed

Running `perf record -F 999` on a release build with line tables (`CARGO_PROFILE_RELEASE_DEBUG=line-tables-only`) made the real bottleneck impossible to miss:

```text
 3.19%  tokio-rt-worker  libc.so.6   [.] __memmove_avx512_unaligned_erms
 2.45%  tokio-rt-worker  soli-perf   [.] <parking_lot::raw_mutex::RawMutex>::lock_slow
 1.65%  tokio-rt-worker  soli-perf   [.] mi_free
 1.11%  tokio-rt-worker  soli-perf   [.] solilang::serve::handle_hyper_request::{closure#0}
 1.00%  tokio-rt-worker  soli-perf   [.] <tokio::runtime::time::handle::Handle>::clear_entry
 0.93%  tokio-rt-worker  soli-perf   [.] <parking_lot_core::word_lock::WordLock>::lock_slow
 0.89%  tokio-rt-worker  soli-perf   [.] <tokio::sync::task::atomic_waker::AtomicWaker>::register_by_ref
 0.88%  tokio-rt-worker  soli-perf   [.] <http::header::name::HeaderName>::from_bytes
 0.88%  worker-12        soli-perf   [.] <solilang::vm::vm::Vm>::run_dispatch
 ...
 0.81%  tokio-rt-worker  soli-perf   [.] <tokio::runtime::time::handle::Handle>::reregister
```

Each of the 16 Soli worker threads spent only **~0.8%** of total CPU inside `Vm::run_dispatch`. Meanwhile, the `tokio-rt-worker` threads were stalling on `parking_lot::RawMutex::lock_slow` (`2.45%`), `WordLock::lock_slow` (`0.93%`), `Handle::clear_entry` (`1.00%`) and `Handle::reregister` (`0.81%`) — **over 5% of total process CPU** spent on Tokio's global timer wheel lock.

The culprit sat in `await_worker` in `src/serve/pipeline.rs`:

```rust
match tokio::time::timeout(
    Duration::from_secs(server_constants::RESPONSE_WAIT_TIMEOUT_SECS), // 40s
    response_rx,
)
.await
```

That 40-second timeout is only a backstop for a genuinely wedged worker thread (it sits above the 30s outbound DB/HTTP client timeouts). Yet at 400k+ req/s, hundreds of thousands of Tokio tasks per second were registering and immediately clearing entries on the same timer wheel.

## The fix: a 64-shard 1-second `watch` watchdog

For a 40-second backstop, millisecond precision buys nothing. A single background task ticking once per second is more than accurate enough — and if it broadcasts through **64 sharded `tokio::sync::watch` channels**, request tasks never touch Tokio's global timer wheel and rarely contend on the same `Notify` waiter list:

```rust
const DEADLINE_SHARDS: usize = 64;

fn deadline_shard_rx() -> tokio::sync::watch::Receiver<u64> {
    static SHARDS: OnceLock<Vec<watch::Receiver<u64>>> = OnceLock::new();
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    let shards = SHARDS.get_or_init(|| {
        let mut txs = Vec::with_capacity(DEADLINE_SHARDS);
        let mut rxs = Vec::with_capacity(DEADLINE_SHARDS);
        for _ in 0..DEADLINE_SHARDS {
            let (tx, rx) = watch::channel(0u64);
            txs.push(tx);
            rxs.push(rx);
        }
        let origin = Instant::now();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await;
            loop {
                interval.tick().await;
                let elapsed = origin.elapsed().as_secs();
                for tx in &txs {
                    tx.send_replace(elapsed);
                }
            }
        });
        rxs
    });
    let idx = NEXT.fetch_add(1, Ordering::Relaxed) % DEADLINE_SHARDS;
    shards[idx].clone()
}
```

Each request computes its own monotonic `deadline = Instant::now() + timeout` and races `response_rx` against `wait_worker_deadline` with a `biased` `tokio::select!`:

```rust
async fn wait_worker_deadline(timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut rx = deadline_shard_rx();
    rx.mark_unchanged(); // only a tick after this one counts
    loop {
        if Instant::now() >= deadline {
            return;
        }
        if rx.changed().await.is_err() {
            // Ticker runtime was dropped; sleep only the remaining duration.
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !remaining.is_zero() {
                tokio::time::sleep(remaining).await;
            }
            return;
        }
    }
}
```

At 200 concurrent in-flight requests spread across 64 shards, each shard holds roughly **3 waiters**, so a 1-second tick wakes only ~200 tasks per second — negligible compared to 500,000+ requests per second.

## What code review caught immediately

We ran both Codex and Claude Opus over the first version of the commit (`5780080b`), and each caught a real edge case worth fixing:

1. **Tick count vs. elapsed time (Codex, P1):** the first draft incremented a tick counter (`tick += 1`) under `MissedTickBehavior::Skip`. If the runtime stalled for 30 seconds, `interval` skipped the missed ticks and incremented the counter only once — silently turning a 40-second timeout into a 70-second timeout. Checking `Instant::now() >= deadline` on every wakeup fixes it completely.
2. **Runtime drop fallback (Claude Opus):** if the runtime that spawned the ticker is ever dropped (mainly in tests or embedded use), the first draft slept a full extra `timeout_secs`. Sleeping only `deadline.saturating_duration_since(Instant::now())` keeps the total wait exact.
3. **Swallowed-error lint (Claude Opus):** `let _ = tx.send(tick);` tripped Soli's `lint_swallowed.py` ceiling (`src/serve` 116 vs 115). `tx.send_replace(elapsed)` handles the no-receivers case without discarding a `Result`. We did not run the lint again, though: the same commit had added `let _ = rx.borrow_and_update();`, the count stayed at 116, and CI failed on the release. `rx.mark_unchanged()`, which returns nothing, replaced it afterwards.
4. **One code path in tests (both):** the first draft kept `tokio::time::timeout` under `#[cfg(test)]`, so unit tests never exercised the production watchdog. Removing the `cfg` split ensures tests run the exact code production runs.

## Takeaway

At 400k+ req/s, the biggest wins rarely hide where you expect them. Don't guess whether it's the VM, the queue, or the allocator — run `perf record`, look at which thread is stalling on which lock, and verify every change with a clean A/B/A/B run. A 40-second safety timeout should never sit on the hottest mutex in your server.
