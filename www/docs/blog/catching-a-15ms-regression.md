# Catching a 15 ms regression with Soli

We changed one line in a handler. It still returned `200 OK`, with exactly
the same body. The mean response time went from **2.10 ms to 17.15 ms**.
Would you block the rollout?

Our usual slow request warning starts at 250 ms. All three builds in this
experiment sailed under it. A check against the previous build caught the
regression, then passed when we put the original code back.

<figure style="margin:1.5rem auto;max-width:1024px">
  <img src="/images/blog/catching-a-15ms-regression.svg" width="1200" height="630" alt="Mean handler duration across 32 requests per build. The baseline took 2.10 ms, the slower build took 17.15 ms and the fix took 2.06 ms. Only the slower build failed the comparison." style="display:block;width:100%;height:auto;border-radius:14px">
  <figcaption style="font-size:0.9rem;text-align:center;margin-top:0.6rem">One local worker, one handler, 32 sequential requests per build. We changed a sleep from 1 ms to 16 ms and back.</figcaption>
</figure>

This is a preview of the development build after Soli 3.7.5. Here is how
we would use the new tools on a change to an order page, from the first
edit to the first minute of traffic.

## Which tests should run?

Suppose you change the shipping estimate on an order. The service lives in
one file, the controller in another, and a request spec exercises the whole
page. Start with the route pattern from `config/routes.sl`.

```bash
soli inspect route GET /orders/:id --json
soli impact --changed --base main --json
soli test --affected --base main --dry-run --explain --json
```

The first command follows the action to the models, reads, writes and views
it can reach. The second looks in both versions of the code graph. That
matters when you delete a helper. The old graph still knows who called it.

The last command shows which specs would run and why. Look for the path
from the shipping service to the request spec. A dynamically chosen method
can escape static analysis. If the plan falls back to more tests, check
the reported reason before narrowing it.

The [MCP tools](/docs/development-tools/ai-agents) expose the same
inspection and test plan to a coding agent. In the editor, rename follows
local bindings into closures and interpolated strings. A conditional
breakpoint inside a closure can use the values it captured, even after
the enclosing function returned.

## What if a passing test missed the change?

A test might check that an order shows a delivery date and overlook the
cutoff for same-day shipping. If changing `<` to `<=` leaves the suite
green, add a case for an order placed **exactly at the cutoff**.

```bash
soli test --mutation --file app/services/shipping.sl --suggest
soli ci --plan --adaptive --budget 2m --explain
```

The mutation run tries small edits in isolated copies. A surviving edit
gives you a specific question to ask about the test. The second command
previews what fits in two minutes using timings from compatible runs and
the project’s required checks. On a fresh checkout, start with
`soli ci --calibrate --plan` to see which runs would supply those timings.

For an existing failure, `soli ci --bisect --good HEAD~20 --explain --reproduce`
can locate the first failing commit along the first-parent history and save
a replay file. Choose a known passing revision in a trusted repository.
The search runs code from those revisions. After editing, pass the saved
file to `soli ci --replay FILE --verify-fix --strict`. The strict check flags
changes such as weakened assertions and new coverage exclusions.

## Give the shipping service a time budget

Suppose shipping quotes come from another API. Generate a Soli client
locally with `soli openapi --soli shipping.json > shipping_client.sl`.
For a direct HTTP call, the new resilience settings let you put a ceiling
on the entire exchange.

```soli
CircuitBreaker.configure("shipping", {"threshold": 3, "reset_after": 15})
quote = HTTP.request("GET", quote_url, {
  "timeout": 0.6,
  "resilience": {"attempts": 3, "base_delay": 0.1, "deadline": 2, "circuit": "shipping"}
})
```

Each attempt gets up to 600 ms. The two-second deadline includes the pauses
between attempts and reading the response body. On the native runtime,
automatic retries are limited to bodyless GET and HEAD requests. Submitting
a new order twice would be a different problem.

If the change also adds a column, run `soli db:migrate verify --json` before
deploying. It compares the bytes of migration files with the checksums
recorded when they ran. An older entry without a checksum is reported as
unverified. The [migration guide](/docs/database/migrations) explains how
that affects CI.

## Compare the same work across builds

Start the server with `SOLI_METRICS=1`. On the server host, capture a minute
of representative traffic on the current build. Give the CLI the same
`SOLI_METRICS_TOKEN` as the server if you configured one.

```bash
soli perf --live 5011 --seconds 60 --release v1 --json > stable.json
```

Once the candidate is serving comparable traffic, run the second command.
Keep the reference fixed across all five windows.

```bash
soli perf --live 5011 --seconds 60 --windows 5 --release v2 --baseline stable.json --ci --json > rollout.jsonl
```

Each line in the output is a separate report. The CLI remembers a failure
even if the next four windows pass. A restart during a window invalidates
the measurement.

The comparison matches a handler or named dependency, HTTP method,
outcome and phase. A busier checkout route can raise the site-wide mean
even when every handler runs at its usual speed. Comparing each operation
separately avoids that particular false alarm.

By default, each side needs **30 observations**. The increase must reach
both **20% and 10 ms** for the mean or p95. For p95, Soli compares the
lower bound of the new histogram bucket with the upper bound of the old
one. Overlapping buckets leave the change uncertain. With a baseline and
`--ci`, a window with no comparable series fails the check. For a quiet
route, try a longer window.

In our local experiment we used one-second windows. The mean rose by
15.05 ms. With a 2.10 ms baseline the 10 ms minimum dominates, so the
mean had to reach **12.10 ms** to trip the check. We knew the cause
because we had inserted the delay ourselves. On a real incident, look at the queue and
the downstream calls next.

- **Waiting for a worker.** Check queue depth, wait time and rejections.
  An optional `SOLI_HTTP_QUEUE_TIMEOUT_MS` limits the wait before a worker
  accepts the request. Expired work gets a 503 and the handler is skipped.
- **Waiting for shipping.** Name the service with `SOLI_HTTP_DEPENDENCIES`.
  Fast attempts and a slow complete call can point to retry delays or
  downloading the body.
- **Time inside the action.** Run `soli perf --trace dev --route orders#show`
  after visiting the page in development, or inspect a saved Chrome or
  OTLP trace. Two overlapping calls count once for the time they share.

## Which objects are keeping each other alive?

Latency can recover while memory keeps growing. For a controlled run,
`soli perf --live 5011 --seconds 30 --max-cpu-pct 150 --max-rss-mib 512 --ci`
checks average CPU use and resident memory at the end of the interval.
A hundred percent CPU is one busy core. A cache warming up can raise
resident memory, so a rising number alone tells you little about ownership.

Here is a smaller experiment you can run as `graph.sl`.

```soli
class Node
  link: Any
  payload: Any
end

def work
  a = new Node()
  b = new Node()
  c = new Node()
  a.link = [{"private-key": b}]
  b.link = fn() { a }
  b.payload = c
  print("ok")
end
work()
```

```bash
soli graph.sl --profile=retained --profile-max-cycles 0
```

The program prints `ok`. The check exits with status 1. Three instances
survive the end of the script, and **two participate in the cycle**.

```text
A → array → hash → B → closure → A
                   └→ C
```

A keeps B through a collection. The closure on B captures A. C has no
path back, so the report counts it under `downstream`. If you start by
deleting the payload, the loop survives. Change `b.link` to `nil` instead
and run the same command. All three instances are released.

To measure allocation volume separately, capture a script with
`soli import.sl --profile=alloc --profile-out allocations.json` and rank
functions with `soli perf --profile allocations.json`. This includes bytes
the program has already freed.

For a web reproduction, start the server with `SOLI_HTTP_RETENTION=1`
and send requests while running `soli perf --live 5011 --seconds 30 --max-cycles 0 --ci`.
The worker checks instances after cleanup and rechecks the survivors after
its next HTTP completion. On two workers, our test created 24 cyclic
instances in 20 requests. After breaking the link, the same workload
created 24 instances and retained zero.

Tracking adds overhead and is off by default. It follows tracked VM
instances created within a request. Native allocations and links through
older requests are outside its scope. A cycle budget fails if the profiler skips
checks or the window ends without a completed request.

For a first run on your own app, pick a route you know well. Ask
`soli inspect route` what it touches, check the [affected test plan](/docs/testing),
then save a minute of [baseline traffic](/docs/development-tools/debugging#release-comparison)
before changing the handler. Keep that JSON file with the build ID.
When the next build still returns 200, you can ask how long it took.
