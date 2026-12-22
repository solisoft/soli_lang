# Background Jobs and Cron

Soli ships a background-job and cron system that runs **inside the Soli process**. Define a handler class in `app/jobs/`, enqueue it from your controllers or models, and Soli's job engine stores it, claims it, runs it on a worker thread, retries it on failure, and fires your cron schedules.

> **Storage.** Jobs are ordinary documents in a `_jobs` collection (and `_cron_jobs` for schedules) on your default database connection, so the engine works the same on SolidB, PostgreSQL, MySQL, and SQLite. On a SQL connection the queue indexes itself on first enqueue (`state`, `run_at`, `priority`), so the claim query does not scan the table on every poll tick. Nothing calls back into your app over HTTP — no callback URL, no inbound route, no shared secret required.

## Defining a Job

Create a file under `app/jobs/`. The filename and class name follow the same convention as controllers and models — `email_job.sl` defines `class EmailJob`.

```soli
# app/jobs/welcome_email_job.sl
class WelcomeEmailJob {
  static def perform(args: Hash) {
    user = User.find(args["user_id"]);
    Mailer.send(user.email, "Welcome to the app");
  }
}
```

Every job class must define a `static def perform(args: Hash)`. That's the entry point the engine calls when the job runs.

## Enqueueing Jobs (Facade-style)

Job classes get a set of static helpers automatically — you don't need to inherit from anything:

```soli
# Enqueue. A worker claims it on the next poll and runs it.
WelcomeEmailJob.perform_later({ "user_id": 42 });

# Schedule for later.
WelcomeEmailJob.perform_in("5 minutes", { "user_id": 42 });
WelcomeEmailJob.perform_at("2026-05-01T08:00:00Z", { "user_id": 42 });

# Run it right here, right now — no queue, no worker. Useful in specs.
WelcomeEmailJob.perform_now({ "user_id": 42 });

# Pick a non-default queue: pass its name as the trailing argument.
WelcomeEmailJob.perform_later({ "user_id": 42 }, "mailers");

# Pass an options hash to set the queue *and* priority (higher runs first).
WelcomeEmailJob.perform_later({ "user_id": 42 }, { "queue": "mailers", "priority": 10 });
```

Every enqueue helper (`perform_later`, `perform_in`, `perform_at`) takes the same optional trailing argument — either a queue-name **string** or an **options hash**:

| Key           | Type   | Purpose                                            |
|---------------|--------|----------------------------------------------------|
| `queue`       | String | Queue name (defaults to `SOLI_JOBS_DEFAULT_QUEUE`) |
| `priority`    | Int    | Higher executes first                              |
| `max_retries` | Int    | Retry budget (defaults to `SOLI_JOBS_MAX_RETRIES`) |
| `concurrency_key` | String | Jobs sharing it run one at a time ([below](#one-job-at-a-time-per-key)) |

Duration strings accept `seconds`, `minutes`, `hours`, `days`, `weeks` (and the singular/abbreviated forms — `s`, `min`, `hr`, `d`, `wk`). Numeric values are interpreted as seconds.

`perform_now` runs the handler synchronously in the calling process and returns whatever `perform` returns. It writes no queue row, so it works with no database and no worker pool — which is what makes it the right tool in a test.

## Low-level API

If you'd rather not use the per-class facade:

```soli
job_id = Job.enqueue("WelcomeEmailJob", { "user_id": 42 });
Job.enqueue_in("WelcomeEmailJob", "30 minutes", { "user_id": 42 });
Job.enqueue_at("WelcomeEmailJob", "2026-05-01T08:00:00Z", { "user_id": 42 });

# The trailing queue argument is also a string or an options hash, exactly
# like the facade helpers.
Job.enqueue("WelcomeEmailJob", { "user_id": 42 }, "mailers");
Job.enqueue("WelcomeEmailJob", { "user_id": 42 }, { "queue": "mailers", "priority": 10 });

Job.cancel(job_id);              # true when removed; raises if already running
Job.retry(job_id);               # failed/dead → pending; keeps attempts + last_error
jobs = Job.list("default");      # rows in the "default" queue (omit for all)
queue_names = Job.queues();      # queues with non-terminal work
```

`Job.cancel` only applies to work that hasn't started (`scheduled`, `pending`, `failed`). A `running` job holds a worker and a lease, so cancelling it raises rather than pretending to stop it.

`Job.cancel` marks waiting work as `cancelled` before removing it. If removal fails, the call raises and the row may remain visible in `Job.list`. Workers skip it and `Job.retry` refuses it. A job already running still cannot be cancelled.

`Job.retry` puts a `failed` or `dead` row back on the queue immediately. It keeps `attempts` and `last_error` so the dashboard still shows why it died. Other states raise.

## Webhook Jobs (Arbitrary URLs)

Sometimes the work you want to enqueue isn't a Soli class — it's a POST to a third-party API (Slack, Stripe, an internal service), or a webhook to some other system on a delay. The `Webhook` class enqueues jobs whose target is a URL. The engine fires the HTTP request itself, with the same retry policy as any other job.

```soli
# Fire immediately
Webhook.enqueue("https://hooks.slack.com/services/T00/B00/abc", {
  "text": "Order #1234 shipped"
});

# Delay 5 minutes
Webhook.enqueue_in(
  "https://api.example.com/order-completed",
  "5 minutes",
  { "order_id": 1234 }
);

# At a specific time
Webhook.enqueue_at(
  "https://api.example.com/daily-summary",
  "2026-05-01T08:00:00Z",
  { "report": "daily" }
);
```

The `opts` hash (last argument) accepts:

| Key            | Type    | Purpose                                                                   |
|----------------|---------|---------------------------------------------------------------------------|
| `queue`        | String  | Queue name (defaults to `SOLI_JOBS_DEFAULT_QUEUE`)                        |
| `priority`     | Int     | Higher executes first                                                     |
| `max_retries`  | Int     | Retry budget                                                              |
| `secret`       | String  | Per-job HMAC key (overrides `SOLI_WEBHOOK_SECRET`)                        |
| `headers`      | Hash    | Extra HTTP headers attached to the outgoing request                       |

```soli
Webhook.enqueue(
  "https://api.partner.test/event",
  { "kind": "user.created", "user_id": user.id },
  {
    "queue": "external",
    "priority": 10,
    "secret": getenv("PARTNER_HMAC_SECRET"),
    "headers": { "Authorization": "Bearer " + getenv("PARTNER_TOKEN") }
  }
);
```

When the job fires, Soli POSTs the payload as JSON with these headers:

- `Content-Type: application/json`
- `X-Webhook-Event: job`
- `X-Webhook-Delivery: <job-id>`
- `X-Webhook-Signature: <lowercase hex HMAC-SHA256(body, secret)>` — present when a secret is configured (per-job `secret`, else `SOLI_WEBHOOK_SECRET`)
- Plus any `headers` you supply

Non-2xx responses count as failure and are retried with the same exponential backoff as class-target jobs. `Webhook.cancel(id)` and `Webhook.list(queue)` operate on the same `_jobs` collection as `Job`.

## Cron (Recurring Jobs)

Schedule a recurring job by passing a cron expression to `Cron.schedule` or by declaring it on the class. Soli evaluates the expressions and fires the schedules itself.

### Imperative

```soli
Cron.schedule("nightly_report", Cron.daily_at("03:00"), "ReportJob", {});
Cron.schedule("warm_cache",     Cron.every("5 minutes"), "WarmCacheJob", {});
Cron.list();
Cron.update("nightly_report", { "cron_expression": "0 0 4 * * *" });
Cron.delete("nightly_report");
```

`Cron.schedule` is **idempotent**. Registering the same name twice updates one entry. The scheduler and `Cron.list` read all schedules, including those after the first 500. If enqueueing fails, the occurrence stays due for retry. On SQLite, PostgreSQL and MySQL, disabling a schedule before the worker claims an occurrence prevents it from being queued. Jobs already queued are unaffected.

`Cron.update` accepts `cron_expression` and `handler` as strings, `args` as a hash or array (null clears the payload), and `enabled` as a boolean. Any other field raises. Both `Cron.update` and `Cron.delete` raise for unknown names. Use `Cron.delete(name) rescue false` if the entry may already be gone.

An object passed as `args` replaces the previous payload. On a finite schedule the last occurrence is queued once, then the scheduler disables the entry and clears its next run. Delays outside the supported timestamp range raise before a job or webhook is queued. The `run_at` option on `enqueue` accepts a timestamp and converts it to UTC. The UTC year must be between 0000 and 9999. Passing `run_at` to `enqueue_in` or `enqueue_at` raises because those calls already specify the schedule.

An invalid expression is rejected by `Cron.schedule` / `Cron.update` with an error naming the expected shape — a schedule that could never fire is never stored.

A schedule that fell behind (the app was down, or stopped for a while) runs once for all the occurrences it missed, then resumes at the next one after now: a `Cron.every("2 seconds")` stopped for a day enqueues one job on restart, not 43,200.

On SoliDB, disabling or editing a versioned schedule before the worker claims its slot invalidates the pending claim. Jobs already enqueued are unaffected.

Two runs of one schedule never overlap: each fired job carries the [`concurrency_key`](#one-job-at-a-time-per-key) `cron:<name>`, so a run that outlasts the interval makes the next one wait instead of running beside it. A schedule declared, changed or re-enabled in another process (the web process, when `soli jobs` runs the jobs) is picked up at once over SoliDB's changefeed, else within 30 seconds.

### Convention (declarative)

A class can declare a `static cron`. On boot, worker 0 upserts a cron entry named after the class, from a thread of its own so the server does not wait on the writes before it listens:

```soli
class NightlyReportJob {
  static cron: String = Cron.daily_at("03:00");

  static def perform(args: Hash) {
    Report.generate();
  }
}
```

The auto-derived cron name is the snake-case of the class (`nightly_report_job`). To remove a static-cron schedule, delete the field and call `Cron.delete(name)` once — Soli does not auto-delete to avoid surprise data loss.

### Cron expression helpers

Soli uses **six-field** cron expressions: `sec min hour day-of-month month day-of-week`. That leading seconds field is what distinguishes them from five-field Unix crontab lines — pasting a five-field line is an error, not a silently-never-firing schedule.

| Helper                                    | Cron string         |
|-------------------------------------------|---------------------|
| `Cron.every("5 minutes")`                 | `0 */5 * * * *`     |
| `Cron.every("1 hour")`                    | `0 0 * * * *`       |
| `Cron.every("2 hours")`                   | `0 0 */2 * * *`     |
| `Cron.every("1 day")`                     | `0 0 0 */1 * *`     |
| `Cron.hourly()`                           | `0 0 * * * *`       |
| `Cron.daily_at("03:00")`                  | `0 0 3 * * *`       |
| `Cron.weekly_at("monday", "09:00")`       | `0 0 9 * * Mon`     |

You can always pass a raw six-field cron string instead.

## Configuration

Set these env vars (typically in `.env`):

| Variable                  | Purpose                                                                       | Default   |
|---------------------------|-------------------------------------------------------------------------------|-----------|
| `SOLI_JOBS_DEFAULT_QUEUE` | Queue name when none is supplied                                              | `default` |
| `SOLI_JOB_WORKERS`        | Worker threads that run job code; `0` disables the engine in this process     | `1`       |
| `SOLI_JOBS_POLL_MS`       | How often the poller looks for due work (milliseconds); `--dev` uses `5000`    | `1000`    |
| `SOLI_JOBS_LEASE_SECS`    | Lease length; a claimed job is reclaimable this long after its last heartbeat  | `60`      |
| `SOLI_JOBS_MAX_RETRIES`   | Default retry budget per job                                                  | `3`       |
| `SOLI_JOBS_RETENTION_SECS`| How long completed rows are kept before pruning                               | `604800`  |
| `SOLI_WEBHOOK_SECRET`     | Default HMAC key for **outgoing** `Webhook.*` deliveries                      | unset     |
| `SOLI_JOB_VIEW_HELPERS`   | Set `0` to skip loading view helpers/i18n into job interpreters (saves memory) | enabled   |

The engine starts with `soli serve` when the app has something to run: `app/jobs/` holds at least one job class (a `*_job.sl` file, subdirectories included — which is also where `static cron` lives), or a mailer is configured (`SOLI_SMTP_HOST`, so `deliver_later` works). An empty `app/jobs/` — what `soli new` scaffolds — does not start it. An app without job files that enqueues anyway (`Webhook.enqueue`, `Cron.schedule`) starts the engine on that first enqueue. `SOLI_JOB_WORKERS=0` disables it in that process; enqueued rows wait for a process that does run workers — typically `soli jobs` (see [Standalone worker](#standalone-worker)), which always starts its poller.

### When the database is unreachable

The poller does not print a line per tick when it cannot reach the database. It says so once:

```text
[jobs] database unreachable at localhost:6745: HTTP error: …; retrying with backoff (up to 300s between attempts)
```

then waits twice the poll interval after the first failed attempt, doubling after each one up to five minutes, and prints `[jobs] database reachable again at … after N failed attempt(s)` when the database answers. Errors the database does return (a refused query, say) still print, at most once a minute per kind, with a count of the ones not shown. The `Warning: JWT login failed (…)` line from the SoliDB login prints once per run of identical failures, again for a different error, and a note when a login succeeds again.

There is **no** callback URL and **no** required secret any more. `SOLI_JOBS_CALLBACK_URL`, `SOLI_JOBS_SECRET`, and `SOLI_JOBS_DATABASE` are no longer read; `SOLI_WEBHOOK_SECRET` now only signs outgoing webhook deliveries.

## How Dispatch Works

1. `WelcomeEmailJob.perform_later(args)` writes a row to `_jobs` with `state: "pending"` and `run_at: now`.
2. The poller thread claims due rows atomically — Postgres `FOR UPDATE SKIP LOCKED`, MySQL a token claim, SQLite the database write lock (`BEGIN IMMEDIATE`), SolidB an `If-Match` compare-and-swap — stamping each with `state: "running"`, a `locked_until` lease, and an incremented `attempts`.
3. Claimed jobs go to the worker pool, where a fully-loaded interpreter (models, services, mailers, templates) calls `WelcomeEmailJob.perform(args)`.
4. The worker reports the outcome: success marks the row `done`; a raised error, a panic, or a non-2xx webhook response marks it `failed` with the next retry time, or `dead` once the retry budget is spent.

Because claiming is atomic, several `soli serve` **or** `soli jobs` processes can share one database and one queue: a due job is claimed by one of them. Each claim writes a token of its own into `locked_by`, and the outcome is recorded only while the row still carries it, so a worker that lost its job (below) writes nothing over the one now running it. Cron works the same way: the poller claims a due schedule with a compare-and-swap on its `next_run_at`, so exactly one process enqueues each occurrence.

Job code never runs on a web-server worker, so a slow handler cannot delay request serving.

A job runs under the tenant it was enqueued under: `perform_later` in a request that chose `switch_tenant("acme")` reads and writes `acme`'s database (see [One database per tenant](multi-database.md#one-database-per-tenant)). Cron jobs have none; loop over the sites with `with_tenant(key) do … end`.

## Retries and Crash Recovery

- **Backoff** is exponential from 5 seconds, doubling per attempt, capped at 1 hour, with a small per-job spread so a burst of sibling failures doesn't retry in lockstep.
- **`attempts` increments at claim time**, not at completion. A worker that dies mid-job therefore counts the lost attempt.
- **Leases recover crashes.** A `running` row whose `locked_until` has passed is claimable again, so a job whose process was killed is picked up by the next poller instead of being stranded. The poller heartbeats the leases of in-flight jobs each tick, so a long job is not reclaimed while it is still running.
- **At-least-once semantics.** A job that outlives its lease (longer than `SOLI_JOBS_LEASE_SECS` without a heartbeat, e.g. a hard-frozen process) can be picked up elsewhere, and then runs twice, once in each process. **Write handlers to be idempotent**, and raise `SOLI_JOBS_LEASE_SECS` if your jobs are long-running. When the frozen worker comes back, its result is not recorded: it prints `[jobs] … finished after its lease ran out and another worker took it`, and the row stays with the worker that took it, its lease and its `concurrency_key` included.
- **`Job.cancel` and `Job.retry` act on the state they read.** A job claimed between the read and the write is left running, and the call raises (`job … is running and cannot be cancelled`) rather than answering that it stopped or re-queued it.
- **Completed rows are pruned** after `SOLI_JOBS_RETENTION_SECS`; `failed` and `dead` rows are kept for inspection.

## Standalone worker

`soli serve` can run the poller next to HTTP. To scale job capacity separately — or to keep a long job from sharing a process with request serving — set `SOLI_JOB_WORKERS=0` on the web process and run a dedicated worker:

```bash
soli jobs                  # current directory, SOLI_JOB_WORKERS or 1 slot
soli jobs ./myapp --workers 4
soli worker ./myapp        # alias
```

The worker loads models, services, mailers, and `app/jobs/`, registers `static cron` schedules, then claims and runs work until Ctrl-C / SIGTERM. It opens no HTTP port. Several workers can share one queue; claiming is still atomic.

On Ctrl-C / SIGTERM it claims nothing more and waits for the running jobs, up to `SOLI_SHUTDOWN_GRACE_SECS` (25 by default); a second signal stops at once. A job cut off that way runs again once its lease ends.

Inspect and operate the queue without starting HTTP:

On SolidB, `_jobs` is a privileged collection. A normal app JWT is not enough — set `SOLIDB_API_KEY` (or `SOLIDB_USERNAME` / `SOLIDB_PASSWORD` for an admin). On loopback with no credentials configured, Soli tries SolidB's bootstrap `admin` / `admin`, same as the native driver.

```bash
soli jobs list                        # every queue
soli jobs list --queue mailers
soli jobs list --state failed
soli jobs retry <id>
soli jobs cancel <id>
```

The same operations are a page at `/__soli/jobs` (linked from the dev-bar tools panel in `--dev`). Cancel pending/scheduled/failed rows; retry failed/dead ones.

In production the dashboard is off unless you set credentials. Configure **HTTP Basic**:

```bash
SOLI_JOBS_USER=ops
SOLI_JOBS_PASSWORD=a-long-random-secret
```

or a **bearer token** (`Authorization: Bearer …`):

```bash
SOLI_JOBS_TOKEN=a-long-random-secret
```

Both can be set; either method is accepted. `SOLI_ADMIN_USER` / `SOLI_ADMIN_PASSWORD` / `SOLI_ADMIN_TOKEN` are accepted too — one set for this page, [`/__soli/errors`](observability.md#error-tracking-__solierrors) and [`/__soli/slow_queries`](observability.md#slow-queries-__solislow_queries). Without any of them, `/__soli/jobs` answers `404` so the route does not advertise itself. A wrong password answers `401` with `WWW-Authenticate: Basic realm="Soli jobs"`. Under `--dev` it is open without a prompt only to a **loopback peer with a local `Host`** (`localhost`, `*.localhost`, an IP literal, or a host in `SOLI_APP_HOSTS`); any other client needs the configured credentials, and gets `404` when none are set. The CLI (`soli jobs list` / `retry` / `cancel`) and `Job.*` still work without the dashboard.

A LiveView that enqueues an upload job and refreshes when it finishes is walked through in [A Live Field Desk](/docs/blog/liveview-desk).

## Long-Running Jobs

Nothing special is required: every job already runs on the worker pool, off the request path, with no timeout and with retries. Size the pool with `SOLI_JOB_WORKERS` — each worker holds its own loaded interpreter (models, services, mailers, jobs), so it costs memory as well as concurrency.

A job that mostly **waits** is the exception. A job reading a model's streamed
answer with `HTTP.stream` holds its worker for as long as the model takes,
minutes at a time. Start the stream with
[`HTTP.stream_to`](builtins.md#httpstream_tomethod-url-options-body-to)
instead: the HTTP runtime reads it, and its `job` runs once at the end with the
whole text. One worker then serves every other job while answers stream.

`static background: Bool = true` is still accepted for compatibility but has no effect — it described the old opt-out from running jobs on a web worker, which is now the default for every job. It can be removed from your job classes.

## One Job at a Time per Key

With several workers (`SOLI_JOB_WORKERS`, or several `soli jobs` processes on
one database), two jobs run at the same time. When both rewrite the same rows
from what they read at their start, the one that started first can finish
last and write its older result over the newer one. Give such jobs a
`concurrency_key`: of the jobs sharing a key, one runs at a time.

```soli
# One refresh of a customer's scores at a time; two customers in parallel.
Job.enqueue("ScoresRefreshJob", { "customer_id": id }, { "concurrency_key": "scores:#{id}" })
ScoresRefreshJob.perform_later({ "customer_id": id }, { "concurrency_key": "scores:#{id}" })
```

- A job claimed while another of its key runs goes back to the queue and is
  taken again two seconds later. That wait is not counted as an attempt.
- The key is held by the job running it, not by its worker. A job that
  finishes, fails or is buried frees the key. So does a worker that dies: the
  lease of its job runs out, and the next job of the key can start.
- The key orders nothing. Two jobs waiting on one key run in the order the
  queue claims them. A job that reads at its start still has to be enqueued
  after the change it must see; a job already waiting serves later changes
  too.
- Like every lease, the key assumes a live worker renews it. A process frozen
  past `SOLI_JOBS_LEASE_SECS` loses its job and its key, and the job can run
  a second time beside it.
- The locks are rows of a `_job_locks` collection on the same connection as
  `_jobs`, one per key ever used.
- Not on Cloudflare Workers: an enqueue with a `concurrency_key` raises there.

## On Cloudflare Workers (Queues)

On the [edge build](edge.md#background-jobs-cloudflare-queues) there is no job
table and no poller: every enqueue (`perform_later`, `perform_in`,
`perform_at`, `Job.enqueue*`, `Webhook.enqueue*`) becomes a message on a
Cloudflare Queue (`[[queues.producers]] binding = "JOBS"`), and the Worker's
`queue()` handler runs it with the same job classes. Retries follow the same
rule and backoff. Delays stop at Cloudflare's 12 hours; `Job.list`,
`Job.queues`, `Job.cancel` and `Job.retry` are not available there. A
`static cron` runs on a Cloudflare Cron Trigger, which `soli edge build`
writes from it ([Cron on the edge](edge.md#cron-cloudflare-cron-triggers));
`Cron.schedule` and the cron table are not available.

## Testing Jobs

`perform_now` runs a handler inline with no queue and no database, which is the simplest way to test job logic:

```soli
test("welcome email job sends mail", fn() {
  WelcomeEmailJob.perform_now({ "user_id": user.id });
  assert_eq(Mailer.deliveries().length(), 1);
});
```

`soli test` runs no poller, so `perform_later` in a test writes a row that nothing claims. Assert on the enqueue (`Job.list(...)`) or call `perform_now` to exercise the handler.

## Idempotency and Registration Notes

- **Cron upsert.** `Cron.schedule(name, ...)` is keyed by `name`: same name updates, never duplicates. Only worker 0 performs `static cron` auto-registration at boot, and the row key is the schedule name, so concurrent boots converge instead of racing.
- **`_jobs` lives on the default connection.** Per-model `connection "name"` routing does not apply to the queue itself.

## Hot Reload

In `--dev` mode, editing a file under `app/jobs/` reloads the class without restarting the server, like controllers and models. A job already executing finishes on the code it started with; the next job picks up the new code.

## Worker Convention Notes

- Filename and class name must match (`email_job.sl` ↔ `EmailJob`). A mismatch is a startup error.
- `perform` must be `static` — it's invoked on the class, never on an instance.
- Job arguments round-trip through JSON; pass plain hashes/arrays/strings/numbers, not class instances.
- A handler that isn't loaded fails the job (and retries), rather than marking it done — so a rename mid-deploy recovers once the new code is live.

## Migrating from the SolidB-callback engine

Earlier releases delegated the queue, schedule, and retry policy to SolidB, which POSTed a signed webhook back to `/_jobs/run/:name`. That inbound route, `SOLI_JOBS_CALLBACK_URL`, and the required callback secret are gone. To upgrade:

1. Let SolidB's internal queue drain before deploying (in-flight jobs there are invisible to the new engine).
2. Remove `SOLI_JOBS_CALLBACK_URL` and `SOLI_JOBS_SECRET`; keep `SOLI_WEBHOOK_SECRET` only if you use `Webhook.*`.
3. Drop any firewall or ingress rule that let SolidB reach your app — the app no longer receives job traffic.
4. Your job classes, `Job.*`, `Webhook.*`, `Cron.*` calls, and `static cron` declarations need no changes.

## See Also

- [Multiple Databases](multi-database.md) — the queue works on any configured adapter.
- [Sessions](sessions.md) — same pluggable-backend pattern, different domain.
