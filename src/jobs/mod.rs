//! Soli-side background job engine.
//!
//! Jobs are ordinary documents in the `_jobs` collection/table on the default
//! database connection, so the engine works identically on SoliDB, Postgres,
//! MySQL, and SQLite. Soli owns the whole lifecycle: enqueue, claim, execute,
//! retry, and cron scheduling. Nothing calls back into the app over HTTP.
//!
//! - [`store`] — backend-agnostic row operations.
//! - [`claim`] — atomic claim (Postgres `SKIP LOCKED`, MySQL token-claim,
//!   SQLite write-lock, SoliDB `If-Match` CAS) so several processes can poll one
//!   queue safely.
//! - [`limit`] — one running job per `concurrency_key`.
//! - [`scheduler`] — cron evaluation and single-winner firing.
//! - [`engine`] — the poller thread, retry/backoff, and the native webhook job.
//! - [`queues`] — the edge build's Cloudflare Queues: enqueue as a message,
//!   and the done / retry / dead rule the Worker's `queue()` handler applies.

pub mod claim;
pub mod edge_cron;
pub mod engine;
pub mod limit;
pub mod push;
pub mod queues;
pub mod scheduler;
pub mod store;
pub mod wake;

use serde::{Deserialize, Serialize};

/// Collection/table holding queued jobs.
pub const JOBS_COLLECTION: &str = "_jobs";
/// Collection/table holding cron definitions (`_key` = cron name).
pub const CRON_COLLECTION: &str = "_cron_jobs";
/// Handler name of the built-in outbound-webhook job.
pub const WEBHOOK_HANDLER: &str = "__WebhookDelivery";

/// Lifecycle state of a job row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    /// Enqueued for a future `run_at`.
    Scheduled,
    /// Due (or immediately runnable).
    Pending,
    /// Claimed by a worker; `locked_until` is its lease.
    Running,
    /// Failed and awaiting the next retry at `run_at`.
    Failed,
    /// Cancellation won the claim race. Only physical removal remains.
    Cancelled,
    /// Exhausted its retries — terminal.
    Dead,
    /// Completed successfully — terminal, pruned after the retention window.
    Done,
}

impl JobState {
    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Scheduled => "scheduled",
            JobState::Pending => "pending",
            JobState::Running => "running",
            JobState::Failed => "failed",
            JobState::Cancelled => "cancelled",
            JobState::Dead => "dead",
            JobState::Done => "done",
        }
    }

    /// Whether a row in this state can still be cancelled.
    pub fn is_cancellable(self) -> bool {
        matches!(
            self,
            JobState::Scheduled | JobState::Pending | JobState::Failed
        )
    }

    /// Whether a failed or dead row can be put back on the queue.
    pub fn is_retryable(self) -> bool {
        matches!(self, JobState::Failed | JobState::Dead)
    }
}

/// Outbound-HTTP payload of a `__WebhookDelivery` job.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WebhookSpec {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<serde_json::Value>,
}

/// One job row. Serialized as the document body; `_key` is the job id.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobDoc {
    #[serde(rename = "_key")]
    pub key: String,
    pub handler: String,
    #[serde(default)]
    pub args: serde_json::Value,
    pub queue: String,
    #[serde(default)]
    pub priority: i64,
    pub state: JobState,
    #[serde(default)]
    pub attempts: i64,
    pub max_retries: i64,
    pub run_at: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<WebhookSpec>,
    /// The tenant the job was enqueued under (`switch_tenant`), which it runs
    /// under. With an explicit `url` / `database` it carries that too: it is
    /// the main database's own record of where the site lives, stored next to
    /// the site row it came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<crate::db::tenancy::Tenant>,
    /// W3C `traceparent` of the span that enqueued the job, when it was
    /// enqueued inside a traced request or job. The job's own trace links to
    /// it (an OTLP span link, not a parent: the job may run much later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traceparent: Option<String>,
    /// Jobs sharing a key run one at a time ([`limit`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency_key: Option<String>,
}

impl JobDoc {
    /// A fresh row for `handler`, due at `run_at` (ISO-8601 UTC).
    pub fn new(handler: &str, args: serde_json::Value, queue: &str, run_at: String) -> Self {
        let now = now_iso();
        // A future run_at is `scheduled` purely for readability — the claim
        // predicate keys off run_at, not the state name.
        let state = if run_at > now {
            JobState::Scheduled
        } else {
            JobState::Pending
        };
        Self {
            key: uuid::Uuid::new_v4().to_string(),
            handler: handler.to_string(),
            args,
            queue: queue.to_string(),
            priority: 0,
            state,
            attempts: 0,
            max_retries: config().max_retries,
            run_at,
            created_at: now,
            locked_by: None,
            locked_until: None,
            last_error: None,
            finished_at: None,
            cron_name: None,
            webhook: None,
            tenant: crate::db::tenancy::current(),
            traceparent: crate::serve::otel_propagation::current_traceparent(),
            concurrency_key: None,
        }
    }

    /// Apply the pass-through option keys shared by every enqueue entry point
    /// (`priority`, `max_retries`, `run_at`, `concurrency_key`). Unknown keys are ignored so the
    /// public option hash stays forward-compatible.
    pub fn apply_opts(&mut self, opts: &serde_json::Value) -> Result<(), String> {
        if let Some(map) = opts.as_object() {
            if let Some(p) = map.get("priority").and_then(|v| v.as_i64()) {
                self.priority = p;
            }
            if let Some(r) = map.get("max_retries").and_then(|v| v.as_i64()) {
                self.max_retries = r.max(0);
            }
            if let Some(key) = map.get("concurrency_key").and_then(|v| v.as_str()) {
                self.concurrency_key = Some(key.to_string()).filter(|k| !k.is_empty());
            }
            if let Some(value) = map.get("run_at") {
                let s = value.as_str().ok_or("run_at must be a datetime string")?;
                self.run_at = normalize_datetime(s)?;
                self.state = if self.run_at > now_iso() {
                    JobState::Scheduled
                } else {
                    JobState::Pending
                };
            }
        }
        Ok(())
    }

    pub fn to_json(&self) -> Result<serde_json::Value, String> {
        serde_json::to_value(self).map_err(|e| format!("job serialize: {e}"))
    }

    pub fn from_json(json: serde_json::Value) -> Result<Self, String> {
        serde_json::from_value(json).map_err(|e| format!("job parse: {e}"))
    }
}

/// Poll interval used when the server runs with `--dev` and the operator has
/// not set `SOLI_JOBS_POLL_MS`. A dev box often has several apps open at once,
/// each scaffolded with an `app/jobs/` directory it never actually uses, and
/// every tick costs a lease-renew + cron + claim round-trip against the shared
/// database. Five seconds keeps job work observable while cutting that idle
/// chatter by 5x.
pub const DEV_POLL_MS: u64 = 5_000;

/// Engine tunables, read from the environment once per process.
#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// Poll interval in milliseconds.
    pub poll_ms: u64,
    /// Lease length: a claimed job is reclaimable this long after its claim.
    pub lease_secs: i64,
    /// Default retry budget for a new job.
    pub max_retries: i64,
    /// How long completed rows are kept before pruning (seconds).
    pub retention_secs: i64,
    /// Default queue name for enqueues that don't name one.
    pub default_queue: String,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            poll_ms: 1000,
            lease_secs: 60,
            max_retries: 3,
            retention_secs: 7 * 86_400,
            default_queue: "default".to_string(),
        }
    }
}

impl EngineConfig {
    fn from_env() -> Self {
        let d = Self::default();
        Self {
            poll_ms: env_num("SOLI_JOBS_POLL_MS", d.poll_ms as i64).max(50) as u64,
            lease_secs: env_num("SOLI_JOBS_LEASE_SECS", d.lease_secs).max(5),
            max_retries: env_num("SOLI_JOBS_MAX_RETRIES", d.max_retries).max(0),
            retention_secs: env_num("SOLI_JOBS_RETENTION_SECS", d.retention_secs).max(0),
            default_queue: crate::platform::env::var("SOLI_JOBS_DEFAULT_QUEUE")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or(d.default_queue),
        }
    }
}

/// Poll interval for a process running in dev mode: [`DEV_POLL_MS`] unless the
/// operator pinned `SOLI_JOBS_POLL_MS`, which always wins.
pub fn dev_poll_ms() -> u64 {
    match crate::platform::env::var("SOLI_JOBS_POLL_MS") {
        Ok(v) if v.parse::<i64>().is_ok() => config().poll_ms,
        _ => DEV_POLL_MS,
    }
}

fn env_num(name: &str, default: i64) -> i64 {
    crate::platform::env::var(name)
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(default)
}

/// Process-wide engine config.
pub fn config() -> &'static EngineConfig {
    static CFG: std::sync::OnceLock<EngineConfig> = std::sync::OnceLock::new();
    CFG.get_or_init(EngineConfig::from_env)
}

/// Identity stamped into `locked_by`, so an operator can tell which process
/// holds a lease: `host:pid`.
pub fn worker_identity() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let host = crate::platform::env::var("HOSTNAME")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "local".to_string());
        format!("{host}:{}", std::process::id())
    })
}

/// A fresh `locked_by` for one claim pass: `host:pid#uuid`. Each claim
/// writes a new one, so a worker can tell its own claim from a later one of
/// the same job — taken back here or elsewhere after its lease ran out — and
/// writes the job's outcome only while the row still carries its token.
pub fn claim_token() -> String {
    format!("{}#{}", worker_identity(), uuid::Uuid::new_v4())
}

/// Whether `locked_by` was written by a claim of this process.
pub fn claimed_here(locked_by: &str) -> bool {
    locked_by
        .strip_prefix(worker_identity())
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('#'))
}

/// Current time as a fixed-width ISO-8601 UTC string. Fixed width matters:
/// the claim predicates compare these lexicographically.
pub fn now_iso() -> String {
    iso_from_unix(unix_now())
}

/// Backstop interval used when a changefeed subscription is live, in
/// milliseconds. `SOLI_JOBS_IDLE_POLL_MS` overrides it.
///
/// The push is a hint, not a guarantee — SoliDB drops broadcast events on lag
/// without telling the client, and they do not cross cluster nodes — so the
/// poller still sweeps on its own. Thirty seconds is how late the worst
/// degraded case may start a job, in exchange for ~60x fewer idle round-trips
/// than the one-second default.
pub const DEFAULT_IDLE_POLL_MS: u64 = 30_000;

/// The backstop interval, floored at one second so a misconfiguration cannot
/// turn this back into a busy loop.
pub fn idle_poll_ms() -> u64 {
    crate::platform::env::var("SOLI_JOBS_IDLE_POLL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(|ms| ms.max(1_000))
        .unwrap_or(DEFAULT_IDLE_POLL_MS)
}

/// Parse one of our own fixed-width ISO stamps back to Unix seconds.
pub fn parse_iso_secs(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.timestamp())
}

/// The `run_at`s we know of that have not fallen due yet, Unix seconds.
///
/// A job enqueued for the future produces exactly one signal — its insert — and
/// then nothing at the moment it becomes due. Remembering the time lets the
/// poller sleep until precisely then instead of discovering it on the backstop.
/// Every time, not only the earliest: with one slot, a later time noted while
/// an earlier one was pending was lost when the earlier one passed, and its
/// job waited for the backstop (30 s with a changefeed) — a job deferred on a
/// busy `concurrency_key` every time.
static FUTURE_RUN_ATS: std::sync::Mutex<std::collections::BTreeSet<i64>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// How many future times are kept; past it the latest are dropped (the
/// backstop still finds their jobs).
const MAX_FUTURE_RUN_ATS: usize = 1024;

/// Note that a job is due at `at` (Unix seconds).
///
/// Anything in the future is worth remembering; anything already due wakes the
/// poller instead, which is the caller's job.
pub fn note_future_run_at(at: i64) {
    if let Ok(mut times) = FUTURE_RUN_ATS.lock() {
        times.insert(at);
        while times.len() > MAX_FUTURE_RUN_ATS {
            times.pop_last();
        }
    }
}

/// The soonest future `run_at`, if any. Times that have now passed are
/// dropped: the pass about to run will claim their jobs.
pub fn next_future_run_at(now: i64) -> Option<i64> {
    let mut times = FUTURE_RUN_ATS.lock().ok()?;
    while times.first().is_some_and(|&at| at <= now) {
        times.pop_first();
    }
    times.first().copied()
}

pub fn unix_now() -> i64 {
    use web_time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// Comparison in the queue is lexical, so check the UTC year after offset conversion.
pub(crate) fn schedule_iso(timestamp: i64) -> Result<String, String> {
    use chrono::Datelike;
    chrono::DateTime::<chrono::Utc>::from_timestamp(timestamp, 0)
        .filter(|t| (0..=9999).contains(&t.year()))
        .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .ok_or_else(|| "scheduled time out of range".into())
}

pub(crate) fn normalize_datetime(value: &str) -> Result<String, String> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(value) {
        return schedule_iso(dt.timestamp());
    }
    // Accept a naive "YYYY-MM-DDTHH:MM:SS" / "YYYY-MM-DD HH:MM:SS" as UTC.
    let candidate = value.trim().replace(' ', "T");
    for fmt in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(&candidate, fmt) {
            return schedule_iso(naive.and_utc().timestamp());
        }
    }
    Err(format!(
        "invalid datetime {value:?}: expected an ISO-8601 timestamp \
         like \"2026-08-11T03:00:00Z\""
    ))
}

pub fn iso_from_unix(unix_seconds: i64) -> String {
    use chrono::{DateTime, Utc};
    let dt = DateTime::<Utc>::from_timestamp(unix_seconds, 0).unwrap_or_else(Utc::now);
    dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Retry delay after `attempts` failures: exponential with a deterministic
/// spread so a burst of sibling failures doesn't retry in lockstep.
pub fn backoff_secs(attempts: i64, key: &str) -> i64 {
    const BASE: i64 = 5;
    const CAP: i64 = 3600;
    let exp = attempts.clamp(1, 16) - 1;
    let raw = BASE.saturating_mul(1_i64 << exp).min(CAP);
    // Jitter up to 20% of the delay, derived from the job key so it needs no RNG.
    let spread = (raw / 5).max(1);
    let hash = key
        .bytes()
        .fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
    (raw + (hash % spread as u64) as i64).min(CAP)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_remembers_the_tenant_it_was_enqueued_under() {
        use crate::db::tenancy::{self, Tenant};
        let acme = Tenant {
            url: Some("postgres://h/acme".into()),
            ..Tenant::new("acme").unwrap()
        };
        let job = tenancy::scoped(Some(acme.clone()), || {
            JobDoc::new("StampJob", serde_json::json!({}), "default", now_iso())
        });
        assert_eq!(job.tenant.as_ref(), Some(&acme));
        let json = job.to_json().unwrap();
        assert_eq!(json["tenant"]["key"], "acme");
        assert_eq!(JobDoc::from_json(json).unwrap().tenant, Some(acme));

        // Without a tenant the row carries no field, and old rows still parse.
        let plain = tenancy::scoped(None, || {
            JobDoc::new("StampJob", serde_json::json!({}), "default", now_iso())
        });
        let json = plain.to_json().unwrap();
        assert!(json.get("tenant").is_none());
        assert!(JobDoc::from_json(json).unwrap().tenant.is_none());
    }

    #[test]
    fn state_strings_round_trip_through_serde() {
        for state in [
            JobState::Scheduled,
            JobState::Pending,
            JobState::Running,
            JobState::Failed,
            JobState::Dead,
            JobState::Cancelled,
            JobState::Done,
        ] {
            let json = serde_json::to_value(state).unwrap();
            assert_eq!(json.as_str(), Some(state.as_str()));
            let back: JobState = serde_json::from_value(json).unwrap();
            assert_eq!(back, state);
        }
    }

    #[test]
    fn only_pre_terminal_states_are_cancellable() {
        assert!(JobState::Pending.is_cancellable());
        assert!(JobState::Scheduled.is_cancellable());
        assert!(JobState::Failed.is_cancellable());
        // A running job holds a lease and a live worker; dead/done are terminal.
        assert!(!JobState::Running.is_cancellable());
        assert!(!JobState::Dead.is_cancellable());
        assert!(!JobState::Done.is_cancellable());
    }

    #[test]
    fn only_failed_and_dead_are_retryable() {
        assert!(JobState::Failed.is_retryable());
        assert!(JobState::Dead.is_retryable());
        assert!(!JobState::Cancelled.is_retryable());
        assert!(!JobState::Pending.is_retryable());
        assert!(!JobState::Scheduled.is_retryable());
        assert!(!JobState::Running.is_retryable());
        assert!(!JobState::Done.is_retryable());
    }

    #[test]
    fn job_doc_round_trips_and_defaults_to_pending() {
        let doc = JobDoc::new(
            "EmailJob",
            serde_json::json!({"to": "a@b.c"}),
            "mail",
            now_iso(),
        );
        assert_eq!(doc.state, JobState::Pending);
        let json = doc.to_json().unwrap();
        assert_eq!(json["handler"], "EmailJob");
        assert_eq!(json["queue"], "mail");
        // Absent options serialize away rather than as nulls.
        assert!(json.get("locked_by").is_none());
        let back = JobDoc::from_json(json).unwrap();
        assert_eq!(back.key, doc.key);
        assert_eq!(back.args["to"], "a@b.c");
    }

    #[test]
    fn a_later_deadline_outlives_an_earlier_one_that_passed() {
        // Times far in the past, so the real deadlines other tests note (now
        // and later) sort after them and are left alone.
        note_future_run_at(1_100);
        note_future_run_at(1_001);
        assert_eq!(next_future_run_at(1_000), Some(1_001));
        assert_eq!(
            next_future_run_at(1_005),
            Some(1_100),
            "the later job must still wake the poller once the first is due"
        );
        assert!(next_future_run_at(1_200).is_none_or(|at| at > 1_200));
    }

    #[test]
    fn future_run_at_is_scheduled() {
        let later = iso_from_unix(unix_now() + 3600);
        let doc = JobDoc::new("EmailJob", serde_json::json!({}), "default", later);
        assert_eq!(doc.state, JobState::Scheduled);
    }

    #[test]
    fn apply_opts_reads_priority_retries_and_run_at() {
        let mut doc = JobDoc::new("J", serde_json::json!({}), "default", now_iso());
        let later = iso_from_unix(unix_now() + 600);
        doc.apply_opts(&serde_json::json!({
            "priority": 5, "max_retries": 9, "run_at": later, "unknown": "ignored"
        }))
        .expect("valid run_at");
        assert_eq!(doc.priority, 5);
        assert_eq!(doc.max_retries, 9);
        assert_eq!(doc.state, JobState::Scheduled);
    }

    #[test]
    fn backoff_grows_exponentially_and_caps() {
        let first = backoff_secs(1, "k");
        let second = backoff_secs(2, "k");
        let third = backoff_secs(3, "k");
        assert!((5..10).contains(&first), "first={first}");
        assert!(second > first, "{second} > {first}");
        assert!(third > second, "{third} > {second}");
        // Never exceeds the hour cap, however many attempts.
        assert!(backoff_secs(50, "k") <= 3600);
    }

    #[test]
    fn backoff_jitter_varies_by_key_not_by_call() {
        // Deterministic per key (no RNG — resume/replay safe) but spread across keys.
        assert_eq!(backoff_secs(4, "job-a"), backoff_secs(4, "job-a"));
        let keys = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let distinct: std::collections::HashSet<i64> =
            keys.iter().map(|k| backoff_secs(6, k)).collect();
        assert!(distinct.len() > 1, "jitter should differ across job keys");
    }

    #[test]
    fn iso_timestamps_are_fixed_width_for_lexicographic_compare() {
        // The SQL claim predicates compare run_at as text, so width must not vary.
        let a = iso_from_unix(1);
        let b = iso_from_unix(1_900_000_000);
        assert_eq!(a.len(), b.len());
        assert!(a < b);
    }
}
