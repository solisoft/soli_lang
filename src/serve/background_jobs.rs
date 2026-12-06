//! In-process background job worker pool.
//!
//! Job code runs here, never on a web-worker thread, so a slow handler cannot
//! delay request serving. The job engine's poller (`crate::jobs::engine`) claims
//! due rows from the queue and hands each one to this pool; the worker reports
//! the outcome back so the row is completed or retried.
//!
//! Jobs handed over without a queue row (`enqueue`) are fire-and-forget: nothing
//! records their outcome, so they own their idempotency and error handling.
//!
//! `Value` is `Rc`-based and not `Send`, so job args cannot cross the thread
//! boundary as a `Value`. They travel as a JSON string and are re-parsed on the
//! pool thread, which runs its own fully-loaded interpreter (job classes live in
//! a `thread_local!` registry, so each pool thread must load them itself).

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::thread;
use web_time::Instant;

use crossbeam_channel as channel;

use crate::serve::tenant::TenantCell;

use super::app_loader::{load_jobs_in_worker, load_models};
use super::set_tokio_handle;
use super::uploads_prelude;
use crate::interpreter::builtins::server::{set_worker_routes, WorkerRoute};
use crate::interpreter::builtins::{mailer, named_routes, template};
use crate::interpreter::value::Value;
use crate::interpreter::Interpreter;
use crate::span::Span;

/// A unit of work handed to the background pool. Every field is `Send`; args
/// are carried as JSON (see module docs).
struct BackgroundJob {
    class_name: String,
    args_json: String,
    /// The queue row this work came from, when the job engine dispatched it.
    /// `None` for legacy fire-and-forget hand-offs, which have no row to
    /// update and therefore no retry.
    record: Option<crate::jobs::JobDoc>,
    /// The tenant to run under: the row's, or the one the hand-off was made
    /// under.
    tenant: Option<crate::db::tenancy::Tenant>,
    /// `traceparent` of the span that handed the job over, for the job
    /// trace's link back to it (`otel_jobs`).
    traceparent: Option<String>,
}

/// Set once when the pool starts. `enqueue` returns `false` while unset so
/// callers fall back to running the job inline (pool disabled / not serving).
///
/// Per application: a pool thread builds its own interpreter from *its*
/// application's models, services and mailers, and talks to that application's
/// database. Shared, a second application's jobs would be handed to the first
/// one's pool — and because this was a `OnceLock`, that is exactly what would
/// have happened, silently, to whichever application booted second.
static BG_SENDER: TenantCell<channel::Sender<BackgroundJob>> = TenantCell::new();

/// Everything a pool thread needs to build its own interpreter — the same
/// job-relevant subset a web worker loads (models/services/policies/mailers/
/// jobs/templates), minus routing/controllers/VM.
#[derive(Clone)]
pub struct PoolConfig {
    pub models_dir: PathBuf,
    pub helpers_dir: PathBuf,
    pub views_dir: PathBuf,
    pub jobs_dir: PathBuf,
    pub routes: Vec<WorkerRoute>,
    pub runtime_handle: tokio::runtime::Handle,
    pub dev_mode: bool,
    pub num_workers: usize,
}

/// The Soli runner defined in each pool interpreter.
///
/// Returns `null` on success and an error string on failure, so the Rust side
/// can complete or retry the queue row. A missing class is an error too — the
/// job must not be marked done when nothing ran (that happens during a deploy
/// where a handler was renamed; the retry gives the new code a chance).
pub(crate) const JOBS_BACKGROUND_RUNNER: &str = r#"
fn __soli_run_job_bg(name, args) {
    let cls = __soli_get_class(name);
    if cls == null {
        return "job class not loaded: " + str(name);
    }
    try {
        cls.perform(args);
        return null;
    } catch err {
        return str(err);
    }
}
"#;

/// Hand a job to the pool without a queue row: fire-and-forget, no retry.
/// Returns `false` if the pool isn't running, so the caller can fall back to
/// running the job inline.
pub fn enqueue(class_name: String, args_json: String) -> bool {
    send(BackgroundJob {
        class_name,
        args_json,
        record: None,
        tenant: crate::db::tenancy::current(),
        traceparent: super::otel_propagation::current_traceparent(),
    })
}

/// Hand a claimed queue row to the pool. The worker reports its outcome back to
/// the job store, so the row is completed or retried. Returns `false` when the
/// pool isn't running — the caller must then release its claim.
pub fn enqueue_with_id(class_name: String, args_json: String, record: crate::jobs::JobDoc) -> bool {
    let tenant = record.tenant.clone();
    let traceparent = record.traceparent.clone();
    send(BackgroundJob {
        class_name,
        args_json,
        record: Some(record),
        tenant,
        traceparent,
    })
}

fn send(job: BackgroundJob) -> bool {
    match BG_SENDER.get() {
        Some(tx) => tx.send(job).is_ok(),
        None => false,
    }
}

/// Spawn the background job worker pool. No-op when `num_workers == 0`, or if
/// called twice (the sender is set once). Called from `serve()` after routes are
/// resolved and only when the jobs callback route is active.
pub fn start_pool(config: PoolConfig) {
    if config.num_workers == 0 {
        return;
    }
    let (tx, rx) = channel::unbounded::<BackgroundJob>();
    if !BG_SENDER.set_once(tx) {
        // Already started for this application — leave its pool in place.
        return;
    }

    for id in 0..config.num_workers {
        let rx = rx.clone();
        let config = config.clone();
        // Same large stack as the HTTP workers: a job runs interpreted Soli,
        // which recurses on the native stack, and an overflow aborts the whole
        // process instead of failing the job.
        let builder = thread::Builder::new()
            .name(format!("bg-job-{}", id))
            .stack_size(crate::serve::server_constants::worker_stack_bytes());
        // A pool thread serves the application that started the pool, for its
        // whole life: it builds its interpreter from that app's models and
        // mailers and talks to that app's database. Bound before anything
        // else runs on the thread — thread-locals do not cross `spawn`.
        let tenant = crate::serve::tenant::current_id();
        if let Err(e) = builder.spawn(move || {
            crate::serve::tenant::bind_current(tenant);
            run_pool_worker(id, rx, config)
        }) {
            eprintln!("Failed to spawn background job worker {}: {}", id, e);
        }
    }
    println!("Started {} background job worker(s)", config.num_workers);
}

/// One pool thread: build a loaded interpreter, then drain the channel forever.
/// Mirrors the web-worker restart-on-panic loop so a panicking job recreates the
/// interpreter and keeps the pool alive.
fn run_pool_worker(id: usize, rx: channel::Receiver<BackgroundJob>, config: PoolConfig) {
    // Job code uses Model.*/HTTP.* which need the server's tokio handle.
    set_tokio_handle(config.runtime_handle.clone());

    loop {
        let rx = rx.clone();
        let config = config.clone();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut interpreter = Interpreter::new_for_serve();
            build_job_interpreter(id, &mut interpreter, &config);
            let mut vm = crate::vm::Vm::new();
            for (name, value) in interpreter.environment.borrow().get_all_bindings() {
                vm.globals.insert(name, value);
            }
            crate::template::vm_template::set_worker_globals(&vm.globals);
            // Idle until the first job: give back what loading freed.
            crate::platform::release_freed_memory();

            let runner = interpreter.global_env().borrow().get("__soli_run_job_bg");
            let Some(runner) = runner else {
                eprintln!("Background job worker {}: runner not defined; exiting", id);
                return;
            };
            worker_recv_loop(&rx, &mut interpreter, &mut vm, runner);
        }));

        match result {
            Ok(_) => break, // channel closed — normal shutdown
            Err(_) => eprintln!("Background job worker {} panicked, restarting...", id),
        }
    }
}

/// Whether background-job interpreters should load view helpers (incl. i18n
/// locale tables). Defaults to `true`; set `SOLI_JOB_VIEW_HELPERS=0` to skip
/// them when no job renders a helper-using template — a per-job-interpreter
/// memory saving.
fn job_view_helpers_enabled() -> bool {
    !matches!(
        crate::platform::env::var("SOLI_JOB_VIEW_HELPERS")
            .ok()
            .as_deref(),
        Some("0") | Some("false") | Some("no")
    )
}

/// Load the job-relevant slice of the app into a pool interpreter: templates and
/// view helpers (jobs may render), the Mailer prelude, models + sibling
/// services/policies/mailers, the uploads prelude, named-route URL helpers, and
/// the job classes themselves. Then define the background runner.
fn build_job_interpreter(id: usize, interpreter: &mut Interpreter, config: &PoolConfig) {
    // URL/context parity with web workers (named-route helpers read these).
    set_worker_routes(config.routes.clone());

    if config.views_dir.exists() {
        template::init_templates(config.views_dir.clone());
    }
    // View helpers (which include an app's i18n locale tables — often the
    // single largest per-interpreter cost) are only needed if a job renders a
    // template that calls a helper. Most jobs don't, so this is opt-out via
    // `SOLI_JOB_VIEW_HELPERS=0` to drop the helper/locale ASTs from every job
    // interpreter. Default keeps the previous behavior for apps whose mailers
    // render helper-using templates in a job.
    if template::view_helpers_present(&config.helpers_dir) && job_view_helpers_enabled() {
        if let Err(e) = template::load_view_helpers(&config.helpers_dir) {
            eprintln!(
                "Background job worker {}: error loading view helpers: {}",
                id, e
            );
        }
    }
    // A restarted worker (a panic escaped the loop) keeps its thread-local
    // template env, built with the previous run's helper env: drop it, as
    // `worker_loop` does, so a mailer view reads the helpers just loaded
    // (#631).
    crate::template::core_eval::reset_builtins_rc();
    template::set_dev_mode(config.dev_mode);

    // Mailer/Message/__MailDelivery base classes (used by `deliver_later` jobs).
    mailer::ensure_prelude(interpreter);
    crate::interpreter::events::ensure_prelude(interpreter);
    crate::interpreter::builtins::policy::ensure_prelude(interpreter);

    if let Err(e) = load_models(interpreter, &config.models_dir) {
        eprintln!("Background job worker {}: error loading models: {}", id, e);
    }
    if let Some(parent) = config.models_dir.parent() {
        for sub in ["services", "policies", "mailers"] {
            let dir = parent.join(sub);
            if dir.exists() {
                if let Err(e) = load_models(interpreter, &dir) {
                    eprintln!("Background job worker {}: error loading {}: {}", id, sub, e);
                }
            }
        }
    }

    if let Err(e) = uploads_prelude::define_uploads_prelude(interpreter) {
        eprintln!(
            "Background job worker {}: error loading uploads prelude: {}",
            id, e
        );
    }

    {
        let mut env = interpreter.environment.borrow_mut();
        named_routes::register_named_route_helpers(&mut env);
    }

    // Job classes + `__soli_get_class`/callback prelude registration.
    if config.jobs_dir.exists() {
        // `false`: never sync `static cron` — web worker 0 already did.
        load_jobs_in_worker(id, interpreter, &config.jobs_dir, false);
    }
    // A job that publishes an event reaches its subscribers.
    if let Some(app_dir) = config.models_dir.parent() {
        crate::serve::app_loader::load_subscribers(id, interpreter, app_dir);
    }

    define_bg_runner(id, interpreter);
}

/// Lex/parse/execute `JOBS_BACKGROUND_RUNNER` into the interpreter, mirroring
/// `mailer::ensure_prelude`.
fn define_bg_runner(id: usize, interpreter: &mut Interpreter) {
    let tokens = match crate::lexer::Scanner::new(JOBS_BACKGROUND_RUNNER).scan_tokens() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("Background job worker {}: runner lex error: {}", id, e);
            return;
        }
    };
    let program = match crate::parser::Parser::new(tokens).parse() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Background job worker {}: runner parse error: {}", id, e);
            return;
        }
    };
    if let Err(e) = interpreter.interpret(&program) {
        eprintln!("Background job worker {}: runner execute error: {}", id, e);
    }
}

/// Drain the channel: parse args JSON, run the job via the Soli runner, then
/// report the outcome to the job store (when the work came from a queue row).
/// Returns when the channel is closed.
fn worker_recv_loop(
    rx: &channel::Receiver<BackgroundJob>,
    interpreter: &mut Interpreter,
    vm: &mut crate::vm::Vm,
    runner: Value,
) {
    while let Ok(job) = rx.recv() {
        // A job is a request as far as the per-request logs go: nothing else
        // empties them on a pool thread, so they grew for its whole life.
        super::request_scope::forget_request_logs(template::is_dev_mode());
        // A job writes and reads the primary (`db::roles`).
        crate::db::roles::clear();
        if let Some(record) = &job.record {
            crate::jobs::engine::mark_started(&record.key);
        }
        // Every exit path below must clear the in-flight marker, or the poller
        // keeps renewing a lease for work that already finished. The job runs
        // under the tenant it was enqueued under, and the next one starts with
        // none.
        // With tracing on, the job is a CONSUMER span of a trace of its own,
        // linked to the span that enqueued it.
        let trace = super::otel_jobs::begin(super::otel_jobs::JobInfo {
            class_name: &job.class_name,
            job_id: job.record.as_ref().map(|r| r.key.as_str()),
            queue: job.record.as_ref().map(|r| r.queue.as_str()),
            attempt: job.record.as_ref().map(|r| r.attempts),
            enqueued_by: job.traceparent.as_deref(),
        });
        let outcome = crate::db::tenancy::scoped(job.tenant.clone(), || {
            run_one(&job, interpreter, vm, &runner)
        });
        super::otel_jobs::finish(trace, outcome.as_deref());
        if let Some(record) = &job.record {
            crate::jobs::engine::mark_finished(&record.key);
            crate::jobs::engine::report_outcome(record, outcome.as_deref());
        } else if let Some(err) = &outcome {
            eprintln!("Background job {} error: {}", job.class_name, err);
        }
    }
}

/// Execute one job. Returns `None` on success, `Some(error)` otherwise.
///
/// A panicking handler is caught here (not just at the thread level) so the
/// queue row is failed and retried rather than lost when the worker restarts.
fn run_one(
    job: &BackgroundJob,
    interpreter: &mut Interpreter,
    vm: &mut crate::vm::Vm,
    runner: &Value,
) -> Option<String> {
    let args = match crate::interpreter::value::parse_json(&job.args_json) {
        Ok(value) => value,
        Err(e) => return Some(format!("invalid args JSON: {e}")),
    };

    super::slow_queries::set_context(&format!("job {}", job.class_name));
    // A mailer view a job renders has no request: its helpers read `nil`.
    crate::interpreter::builtins::template::clear_helper_request_context();
    let start = Instant::now();
    let call_args = vec![Value::String(job.class_name.clone().into()), args];
    let _transaction = crate::interpreter::builtins::model::crud::UnfinishedTransactionGuard;
    crate::interpreter::builtins::model::crud::clear_durable_commit();
    let vm_result = catch_unwind(AssertUnwindSafe(|| {
        vm.call_value_direct(runner.clone(), &call_args, Span::default())
    }));
    vm.reset();

    let result = match vm_result {
        Ok(Err(ref e))
            if e.is_engine_fallback()
                && !crate::interpreter::builtins::model::crud::had_durable_commit() =>
        {
            // A panic unwinds past the scope swaps and frame pops of the job's code;
            // without the mark the next job on this thread would run inside the dead
            // job's innermost scope, a few frames deeper each time.
            let engine_mark = interpreter.engine_mark();
            let fallback = catch_unwind(AssertUnwindSafe(|| {
                interpreter.call_value(runner.clone(), call_args, Span::default())
            }));
            interpreter.restore_engine_mark(engine_mark);
            fallback
        }
        other => other,
    };
    super::slow_queries::end_unit();

    let error = match result {
        // The runner returns null on success, an error string on failure.
        Ok(Ok(Value::String(err))) => Some(err.to_string()),
        Ok(Ok(_)) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(_) => Some("job panicked".to_string()),
    };

    let ms = start.elapsed().as_millis();
    if error.is_none() {
        println!("[bg-job] {} finished in {}ms", job.class_name, ms);
    }
    error
}
