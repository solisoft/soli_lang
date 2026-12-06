//! Middleware support for the MVC framework.
//!
//! Middleware functions intercept requests before they reach route handlers.
//! They can modify requests, short-circuit with responses, or pass through.
//!
//! ## Middleware Convention
//!
//! Middleware files are placed in `app/middleware/` and define functions that:
//! - Take a request hash as input
//! - Return a result hash with either:
//!   - `{"continue": true, "request": modified_request}` - pass to next middleware
//!   - `{"continue": false, "response": {...}}` - short-circuit with response
//!
//! ## Example Middleware
//!
//! ```soli
//! // app/middleware/auth.sl
//! fn authenticate(req: Any) -> Any {
//!     let token = req["headers"]["Authorization"];
//!     if (token == "") {
//!         return {
//!             "continue": false,
//!             "response": {"status": 401, "body": "Unauthorized"}
//!         };
//!     }
//!     return {"continue": true, "request": req};
//! }
//! ```
//!
//! ## Middleware Types
//!
//! ### 1. Global-Only Middleware
//!
//! Runs for ALL routes and cannot be scoped.
//!
//! ```soli
//! // app/middleware/cors.sl
//! // order: 5
//! // global_only: true
//!
//! fn add_cors_headers(req: Any) -> Any {
//!     // This runs for ALL requests
//!     // ...
//! }
//! ```
//!
//! ### 2. Scope-Only Middleware
//!
//! Does NOT run globally. Only runs when explicitly scoped.
//!
//! ```soli
//! // app/middleware/auth.sl
//! // order: 20
//! // scope_only: true
//!
//! fn authenticate(req: Any) -> Any {
//!     // This only runs when explicitly scoped
//!     // ...
//! }
//! ```
//!
//! ### 3. Regular Middleware
//!
//! Runs globally by default, but can also be scoped.
//!
//! ```soli
//! // app/middleware/validation.sl
//! // order: 15
//!
//! fn validate_request(req: Any) -> Any {
//!     // This runs globally by default
//!     // Can also be scoped to specific routes
//! }
//! ```
//!
//! In routes.sl, use the `middleware()` helper to apply scoped middleware:
//!
//! ```soli
//! // Only apply authentication to these routes
//! middleware("authenticate", -> {
//!     get("/admin", "admin#index");
//!     get("/admin/users", "admin#users");
//! });
//! ```
//!
//! ## Options
//!
//! - `// order: N` - Execution order (lower runs first, default: 100)
//! - `// global_only: true` - Only run globally, cannot be scoped
//! - `// scope_only: true` - Only run when explicitly scoped, never globally

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use uuid::Uuid;

use crate::error::RuntimeError;
use crate::interpreter::builtins::server::extract_response;
use crate::interpreter::value::{HashKey, Value};
use crate::interpreter::Interpreter;
use crate::span::Span;

use super::{
    error_logging, error_pages, error_response, middleware_log, phase_log, span_log, RequestData,
    ResponseData,
};

/// A registered middleware with its handler function.
#[derive(Clone)]
pub struct Middleware {
    pub name: String,
    pub handler: Value,
    pub order: i32,
    /// If true, this middleware only runs globally (not scoped to specific routes)
    pub global_only: bool,
    /// If true, this middleware only runs when explicitly scoped (not globally by default)
    pub scope_only: bool,
}

// Middleware registry stored in thread-local storage.
// Middleware contains Value (which uses Rc), so must be accessed from interpreter thread only.
// Behind an `Rc` so a request snapshots the list with a refcount bump instead
// of cloning every entry; registration copies on write (`Rc::make_mut`).
thread_local! {
    pub static MIDDLEWARE: RefCell<Rc<Vec<Middleware>>> = RefCell::new(Rc::new(Vec::new()));
}

/// Clear all registered middleware.
pub fn clear_middleware() {
    MIDDLEWARE.with(|mw| *mw.borrow_mut() = Rc::new(Vec::new()));
}

/// Register a middleware function.
pub fn register_middleware(name: &str, handler: Value, order: i32) {
    register_middleware_with_options(name, handler, order, false, false);
}

/// Register a middleware function with options.
pub fn register_middleware_with_options(
    name: &str,
    handler: Value,
    order: i32,
    global_only: bool,
    scope_only: bool,
) {
    MIDDLEWARE.with(|mw| {
        let mut guard = mw.borrow_mut();
        let middleware = Rc::make_mut(&mut guard);
        middleware.push(Middleware {
            name: name.to_string(),
            handler,
            order,
            global_only,
            scope_only,
        });
        // Sort by order (lower order runs first)
        middleware.sort_by_key(|m| m.order);
    });
}

/// Get all registered middleware in execution order (must be called from interpreter thread).
/// A snapshot: the `Rc` is shared, so this costs a refcount bump, and a
/// middleware that registers another while the list is being walked mutates a
/// copy rather than the snapshot.
pub fn get_middleware() -> Rc<Vec<Middleware>> {
    MIDDLEWARE.with(|mw| Rc::clone(&mw.borrow()))
}

/// Execute a closure with a reference to the middleware list (avoids cloning).
/// Returns None if there's no middleware, otherwise returns the closure result.
#[inline]
pub fn with_middleware<F, R>(f: F) -> Option<R>
where
    F: FnOnce(&[Middleware]) -> R,
{
    MIDDLEWARE.with(|mw| {
        let mw = mw.borrow();
        if mw.is_empty() {
            None
        } else {
            Some(f(&mw))
        }
    })
}

/// Check if there's any middleware registered (fast path).
#[inline]
pub fn has_middleware() -> bool {
    MIDDLEWARE.with(|mw| !mw.borrow().is_empty())
}

/// Is `a` the same middleware function as `b`? A route stores the handler
/// value it resolved from the registry, so identity is pointer identity.
fn same_handler(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Function(x), Value::Function(y)) => Rc::ptr_eq(x, y),
        (Value::NativeFunction(x), Value::NativeFunction(y)) => x.name == y.name,
        _ => false,
    }
}

/// The middleware a request runs, in order: the route's scoped middleware and
/// the global ones, merged and sorted by `# order:`.
///
/// Scoped middleware used to run first, whatever its order, and a
/// `global_only` middleware was skipped on every route that had any scoped
/// middleware — so an `# order: 5` CORS or security-headers middleware
/// silently stopped running on authenticated routes. A regular middleware
/// scoped onto a route also ran twice (once scoped, once global); it now runs
/// once. At equal order the scoped one runs first, as it always did, and a
/// scoped function that is not in the registry takes the default order, 100.
pub(crate) fn plan(scoped: &[Value], globals: &[Middleware]) -> Vec<(Value, Option<String>)> {
    let mut steps: Vec<(i32, u8, Value, Option<String>)> = Vec::new();
    for handler in scoped {
        let registered = globals.iter().find(|m| same_handler(&m.handler, handler));
        let order = registered.map_or(100, |m| m.order);
        steps.push((
            order,
            0,
            handler.clone(),
            registered.map(|m| m.name.clone()),
        ));
    }
    for mw in globals {
        if mw.scope_only || scoped.iter().any(|h| same_handler(&mw.handler, h)) {
            continue;
        }
        steps.push((mw.order, 1, mw.handler.clone(), Some(mw.name.clone())));
    }
    // Stable: equal keys keep route declaration / registry order.
    steps.sort_by_key(|(order, global, _, _)| (*order, *global));
    steps
        .into_iter()
        .map(|(_, _, handler, name)| (handler, name))
        .collect()
}

/// Get a middleware by name (must be called from interpreter thread).
pub fn get_middleware_by_name(name: &str) -> Option<Middleware> {
    MIDDLEWARE.with(|mw| {
        let middleware = mw.borrow();
        middleware.iter().find(|m| m.name == name).cloned()
    })
}

/// Result of middleware execution.
pub enum MiddlewareResult {
    /// Continue to next middleware/handler with (possibly modified) request
    Continue(Value),
    /// Short-circuit with a response
    Response(Value),
    /// Error during middleware execution
    Error(String),
}

/// Extract the middleware result from a handler's return value.
///
/// Expected format:
/// - `{"continue": true, "request": {...}}` - continue processing
/// - `{"continue": false, "response": {...}}` - short-circuit
pub fn extract_middleware_result(result: &Value) -> MiddlewareResult {
    if let Value::Hash(hash) = result {
        let hash = hash.borrow();

        // Look for "continue" key
        let mut should_continue = true;
        let mut request = None;
        let mut response = None;

        for (k, v) in hash.iter() {
            if let HashKey::String(key) = k {
                match key.as_ref() {
                    "continue" => {
                        if let Value::Bool(b) = v {
                            should_continue = *b;
                        }
                    }
                    "request" => {
                        request = Some(v.clone());
                    }
                    "response" => {
                        response = Some(v.clone());
                    }
                    _ => {}
                }
            }
        }

        // No `continue`/`request`/`response` key: the hash itself is the
        // outcome, read the way a before_action's is — a response when it has
        // a `status` (`redirect(...)`, `render_json(...)`), else the
        // (modified) request, so `def authenticate` can end with `req`.
        let has_protocol_key = hash.iter().any(|(k, _)| {
            matches!(k, HashKey::String(key)
                if matches!(key.as_ref(), "continue" | "request" | "response"))
        });
        if !has_protocol_key {
            // A response has a `status`; the request hash always has `method`
            // and `path`, so a request that carries a `status` field of its
            // own (`req["status"] = "active"`) still reads as the request.
            let has_key = |name: &str| {
                hash.iter()
                    .any(|(k, _)| matches!(k, HashKey::String(key) if key.as_ref() == name))
            };
            let is_response = has_key("status") && !(has_key("method") && has_key("path"));
            return if is_response {
                MiddlewareResult::Response(result.clone())
            } else {
                MiddlewareResult::Continue(result.clone())
            };
        }

        if should_continue {
            // Continue with the request (modified or original)
            match request {
                Some(req) => MiddlewareResult::Continue(req),
                None => MiddlewareResult::Error(
                    "Middleware returned continue=true but no request".to_string(),
                ),
            }
        } else {
            // Short-circuit with response
            match response {
                Some(resp) => MiddlewareResult::Response(resp),
                None => MiddlewareResult::Error(
                    "Middleware returned continue=false but no response".to_string(),
                ),
            }
        }
    } else {
        // If not a hash, treat as an error
        MiddlewareResult::Error(format!(
            "Middleware must return a hash, got {}",
            result.type_name()
        ))
    }
}

/// Scan for middleware files in the middleware directory.
pub fn scan_middleware_files(middleware_dir: &Path) -> Result<Vec<PathBuf>, RuntimeError> {
    let mut files = Vec::new();

    // Through `platform::fs`, like the files it lists: on the edge build the
    // app lives in an in-memory tree, where `std::fs` found no directory and
    // every middleware of a Worker app was silently skipped.
    if !crate::platform::fs::exists(middleware_dir) {
        return Ok(files);
    }

    for entry in
        crate::platform::fs::read_dir(middleware_dir).map_err(|e| RuntimeError::General {
            message: format!("Failed to read middleware directory: {}", e),
            span: Span::default(),
        })?
    {
        let entry = entry.map_err(|e| RuntimeError::General {
            message: format!("Failed to read directory entry: {}", e),
            span: Span::default(),
        })?;

        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "sl") {
            files.push(path);
        }
    }

    // Sort by filename for predictable ordering
    files.sort();

    Ok(files)
}

/// Extract middleware function names from source code.
/// Returns (function_name, order, global_only, scope_only) tuples.
/// Order is determined by a comment like `// order: 10` or `# order: 10` before the function,
/// or defaults to 100.
/// Global-only is determined by a comment like `// global_only: true` or `# global_only: true`.
/// Scope-only is determined by a comment like `// scope_only: true` or `# scope_only: true`.
/// Function declarations can use either `fn` or `def` keyword.
pub fn extract_middleware_functions(source: &str) -> Vec<(String, i32, bool, bool)> {
    let mut functions = Vec::new();
    let lines: Vec<&str> = source.lines().collect();

    let mut pending_order: Option<i32> = None;
    let mut pending_global_only: Option<bool> = None;
    let mut pending_scope_only: Option<bool> = None;

    for line in lines.iter() {
        let trimmed = line.trim();

        // Strip comment prefix (// or #) and get the directive content
        let comment_body = trimmed
            .strip_prefix("//")
            .or_else(|| trimmed.strip_prefix('#'))
            .map(|rest| rest.trim_start());

        if let Some(body) = comment_body {
            // Check for order directive
            if body.starts_with("order:") {
                if let Some(order_str) = body.split(':').nth(1) {
                    if let Ok(order) = order_str.trim().parse::<i32>() {
                        pending_order = Some(order);
                    }
                }
            }

            // Check for global_only directive
            if body.starts_with("global_only:") {
                if let Some(value_str) = body.split(':').nth(1) {
                    let value = value_str.trim().to_lowercase();
                    pending_global_only = Some(
                        value.starts_with("true")
                            || value.starts_with("1")
                            || value.starts_with("yes"),
                    );
                }
            }

            // Check for scope_only directive
            if body.starts_with("scope_only:") {
                if let Some(value_str) = body.split(':').nth(1) {
                    let value = value_str.trim().to_lowercase();
                    pending_scope_only = Some(
                        value.starts_with("true")
                            || value.starts_with("1")
                            || value.starts_with("yes"),
                    );
                }
            }
        }

        // Check for function declaration (fn or def)
        let func_rest = if trimmed.starts_with("fn ") {
            trimmed.strip_prefix("fn ")
        } else if trimmed.starts_with("def ") {
            trimmed.strip_prefix("def ")
        } else {
            None
        };

        if let Some(rest) = func_rest {
            // The name runs to the first non-identifier character, so
            // `def authenticate` (no parameter list — it reads the `req`
            // global) registers like `def authenticate(req)`. It used to need
            // a `(` on the line and was silently skipped without one.
            let name_len = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '?' || c == '!'))
                .unwrap_or(rest.len());
            let func_name = rest[..name_len].to_string();
            if !func_name.is_empty() {
                // Skip private functions
                if !func_name.starts_with('_') {
                    let order = pending_order.unwrap_or(100);
                    let global_only = pending_global_only.unwrap_or(false);
                    let scope_only = pending_scope_only.unwrap_or(false);
                    functions.push((func_name, order, global_only, scope_only));
                }
            }
            pending_order = None;
            pending_global_only = None;
            pending_scope_only = None;
        }
    }

    functions
}

// ---------------------------------------------------------------------------
// Running one
// ---------------------------------------------------------------------------

/// What running one middleware decided.
pub(crate) enum Step {
    /// Carry on to the next one with this request hash, which the middleware
    /// may have modified.
    Continue(Value),
    /// Stop here: this is the response. Either the middleware chose it
    /// (`{"continue": false, "response": …}`) or it failed.
    Halt(ResponseData),
}

/// Run one middleware and decide what happens next.
///
/// `handler` is the function to call and `preferred_name` the name to show if
/// it has none of its own — the two things that differed between the route's
/// own middleware and the global list, which otherwise ran through a hundred
/// identical lines each. They are one copy now.
///
/// Everything else here is error presentation, and it is most of the volume:
/// a middleware can fail in two ways (return `{"error": …}`, or raise), and
/// each is reported one way under `--dev` (the full error page, with the
/// interpreter environment) and another in production (a request id, the
/// context to stderr, and nothing else to the client).
pub(crate) fn run(
    interpreter: &mut Interpreter,
    vm: Option<&mut crate::vm::Vm>,
    data: &RequestData,
    handler: Value,
    preferred_name: Option<&str>,
    request_hash: Value,
    dev_mode: bool,
) -> Step {
    let (mw_name, mw_source, mw_span) = middleware_source_info(&handler, preferred_name);
    let call_result = invoke_middleware_with_frame(
        interpreter,
        vm,
        &mw_name,
        mw_source.as_deref(),
        mw_span,
        handler,
        request_hash,
    );
    // `render_json(...)` / `render_text(...)` answer through a fast path and
    // return nil, so a middleware ending on one answered 500 ("Middleware
    // must return a hash, got null"). What it rendered is the response —
    // and taking it here also keeps it from leaking into the action's.
    if call_result.is_ok() {
        if let Some(rendered) = crate::interpreter::builtins::server::take_fast_path_response() {
            return Step::Halt(ResponseData {
                status: rendered.status,
                headers: rendered.headers,
                body: rendered.body.into(),
            });
        }
    }
    match call_result {
        Ok(result) => match extract_middleware_result(&result) {
            MiddlewareResult::Continue(modified_request) => Step::Continue(modified_request),
            MiddlewareResult::Response(resp) => {
                let (status, headers, body) = extract_response(resp);
                Step::Halt(ResponseData {
                    status,
                    headers,
                    body,
                })
            }
            MiddlewareResult::Error(err) => {
                if dev_mode {
                    let stack_trace = middleware_fallback_stack(&mw_name, mw_source.as_deref());
                    let request_id = Uuid::new_v4().to_string();
                    let env_json = interpreter.serialize_environment_for_debug();
                    error_logging::log_production_error(
                        &request_id,
                        data,
                        &err,
                        &stack_trace,
                        Some(&env_json),
                        None,
                    );
                    let error_html = error_pages::render_error_page(
                        &err,
                        interpreter,
                        data,
                        &stack_trace,
                        None,
                        None,
                        None,
                    );
                    return Step::Halt(ResponseData {
                        status: 500,
                        headers: vec![(
                            "Content-Type".to_string(),
                            "text/html; charset=utf-8".to_string(),
                        )],
                        body: error_html.into(),
                    });
                }
                Step::Halt(middleware_prod_error_string(
                    interpreter,
                    data,
                    &mw_name,
                    mw_source.as_deref(),
                    &err,
                ))
            }
        },
        Err(e) => {
            // `halt(...)`, `forbidden()` or a `find` miss: the answer, not a
            // failure (it used to be a 500 here).
            if let Some(response) = super::raised_response(&e) {
                return Step::Halt(response);
            }
            if dev_mode {
                // Prefer the captured stack trace (populated by the inner
                // call_function) over interpreter.get_stack_trace(), then
                // fall back to a synthetic middleware frame so the error
                // page can still show the source file.
                let captured = e.breakpoint_stack_trace().map(|st| st.to_vec());
                let stack_trace = captured
                    .unwrap_or_else(|| middleware_fallback_stack(&mw_name, mw_source.as_deref()));
                let breakpoint_env = e.breakpoint_env_json();
                let fallback_env: Option<String> = if breakpoint_env.is_none() {
                    Some(interpreter.serialize_environment_for_debug())
                } else {
                    None
                };
                let env_for_log = breakpoint_env.or(fallback_env.as_deref());
                // Breakpoints are intentional debug pauses, not failures,
                // so don't emit the stderr error block for them.
                if !e.is_breakpoint() {
                    let request_id = Uuid::new_v4().to_string();
                    error_logging::log_production_error(
                        &request_id,
                        data,
                        &e.to_string(),
                        &stack_trace,
                        env_for_log,
                        Some(&e.exception_type()),
                    );
                }
                let error_html = error_pages::render_error_page(
                    &e.to_string(),
                    interpreter,
                    data,
                    &stack_trace,
                    breakpoint_env,
                    Some(&e.exception_type()),
                    e.code(),
                );
                return Step::Halt(ResponseData {
                    status: if e.is_breakpoint() { 200 } else { 500 },
                    headers: vec![(
                        "Content-Type".to_string(),
                        "text/html; charset=utf-8".to_string(),
                    )],
                    body: error_html.into(),
                });
            }
            Step::Halt(middleware_prod_error_runtime(
                interpreter,
                data,
                &mw_name,
                mw_source.as_deref(),
                &e,
            ))
        }
    }
}

/// Extract `(name, source_path, span)` metadata for a middleware handler.
///
/// If the handler is a `Value::Function`, its declared name/source/span are
/// used; otherwise we fall back to `preferred_name` (the registered name for
/// global middleware) or `"middleware"`.
fn middleware_source_info(
    handler: &Value,
    preferred_name: Option<&str>,
) -> (String, Option<String>, Span) {
    if let Value::Function(ref func) = handler {
        let name = if !func.name.is_empty() {
            func.name.clone()
        } else {
            preferred_name.unwrap_or("middleware").to_string()
        };
        let source = func.source_path.clone();
        let span = func.span.unwrap_or_else(|| Span::new(0, 0, 1, 1));
        (name, source, span)
    } else {
        (
            preferred_name.unwrap_or("middleware").to_string(),
            None,
            Span::new(0, 0, 1, 1),
        )
    }
}

/// Synthesize a single-frame stack trace for a middleware that failed before
/// (or while returning) a RuntimeError could be captured. Lets the dev error
/// page pick up the source file via its regex-based frame parser.
fn middleware_fallback_stack(name: &str, source_path: Option<&str>) -> Vec<String> {
    match source_path {
        Some(path) => vec![format!("{} at {}:1", name, path)],
        None => vec![format!("{} at unknown:1", name)],
    }
}

/// Invoke a middleware handler with an interpreter frame set up so errors
/// carry the middleware's source path in their captured stack trace.
fn invoke_middleware_with_frame(
    interpreter: &mut Interpreter,
    vm: Option<&mut crate::vm::Vm>,
    name: &str,
    source_path: Option<&str>,
    span: Span,
    handler: Value,
    request_hash: Value,
) -> Result<Value, RuntimeError> {
    let _phase = phase_log::PhaseTimer::start("middleware");
    let _span = span_log::SpanGuard::start(name, span_log::SpanKind::Middleware);

    // Clock only when something will read it: Prometheus (`SOLI_METRICS=1`)
    // or the --dev middleware log. Otherwise Instant::now is a syscall per
    // middleware on every request.
    let record_metrics = crate::metrics::metrics_enabled();
    let record_dev = middleware_log::is_enabled();
    let mw_start = (record_metrics || record_dev).then(web_time::Instant::now);

    // `def name` without a parameter list reads the request through the `req`
    // global, as an action does — so publish this request's hash there (it
    // still holds the previous request's otherwise) and call with no argument.
    let wants_request = !matches!(&handler, Value::Function(f) if f.full_arity() == 0);

    let vm_attempt = match vm {
        Some(vm)
            if !middleware_demoted(name) && !stays_on_tree_walker(name, &handler, interpreter) =>
        {
            call_on_vm(
                vm,
                interpreter,
                name,
                &handler,
                &request_hash,
                wants_request,
                span,
            )
        }
        _ => VmAttempt::NotTried,
    };
    let result = match vm_attempt {
        VmAttempt::Done(result) => result,
        VmAttempt::NotTried | VmAttempt::FellBack => {
            let fell_back = matches!(vm_attempt, VmAttempt::FellBack);
            interpreter.push_frame(name, span, source_path.map(|s| s.to_string()));
            if let Some(path) = source_path {
                interpreter.set_source_path(PathBuf::from(path));
            }
            let args = if wants_request {
                vec![request_hash]
            } else {
                interpreter
                    .global_env()
                    .borrow_mut()
                    .define_or_update("req", request_hash);
                Vec::new()
            };
            let result = interpreter.call_value(handler, args, span);
            interpreter.pop_frame();
            // The VM failed where the tree-walker succeeds: the VM's gap, so
            // the middleware leaves it. A failure both engines share does not.
            if fell_back && super::settle_engine_divergence(super::tree_walker_answered(&result)) {
                demote_middleware(name);
            }
            result
        }
    };

    if let Some(start) = mw_start {
        let elapsed = start.elapsed();
        if record_metrics {
            crate::metrics::Metrics::global().record_middleware(elapsed);
        }
        if record_dev {
            middleware_log::record(name, elapsed.as_micros() as u64);
        }
    }
    result
}

/// What running a middleware on the VM came to.
enum VmAttempt {
    /// No VM (dev mode), or this middleware was demoted earlier.
    NotTried,
    /// The VM's answer — including a raised `halt`/404/403, and a failure
    /// after a durable commit, which must not run a second time.
    Done(Result<Value, RuntimeError>),
    /// The VM failed before doing anything durable: run it on the tree-walker.
    FellBack,
}

thread_local! {
    /// Middleware this worker moved off the VM — the VM refused it, failed
    /// where the tree-walker then succeeded, or failed after a durable write
    /// (`super::vm_failure_verdict`): run on the tree-walker from then on,
    /// like a demoted action (`Vm::failed_handlers`). Kept apart so a
    /// middleware and an action that share a name cannot demote each other.
    static DEMOTED_MIDDLEWARE: std::cell::RefCell<ahash::AHashSet<String>> =
        std::cell::RefCell::new(ahash::AHashSet::new());
}

fn middleware_demoted(name: &str) -> bool {
    DEMOTED_MIDDLEWARE.with(|demoted| demoted.borrow().contains(name))
}

fn demote_middleware(name: &str) {
    DEMOTED_MIDDLEWARE.with(|demoted| demoted.borrow_mut().insert(name.to_string()));
}

/// Clear per-worker middleware VM caches on hot reload so edited middleware
/// is freshly classified and retried on the VM.
pub(super) fn reset_vm_state() {
    DEMOTED_MIDDLEWARE.with(|demoted| demoted.borrow_mut().clear());
    TREE_WALKER_ONLY.with(|only| only.borrow_mut().clear());
}

thread_local! {
    /// Per middleware, whether it must keep running on the tree-walker (see
    /// `stays_on_tree_walker`). Worked out on its first request in a worker.
    static TREE_WALKER_ONLY: std::cell::RefCell<ahash::AHashMap<String, bool>> =
        std::cell::RefCell::new(ahash::AHashMap::new());
}

/// Whether a middleware must stay on the tree-walker because it — or a
/// function it calls — reads a zero-argument function without parentheses
/// (`user = current_user`).
///
/// The tree-walker calls such a function; the VM hands over the function
/// itself, and nothing fails, so the fallback never fires: the middleware
/// would just see a truthy function where it used to see a user. Middleware
/// has always run on the tree-walker, so it may rely on this — scripts get the
/// same treatment (`bare_call_reason`).
fn stays_on_tree_walker(name: &str, handler: &Value, interpreter: &Interpreter) -> bool {
    if let Some(known) = TREE_WALKER_ONLY.with(|cache| cache.borrow().get(name).copied()) {
        return known;
    }
    let reason = bare_call_in(handler, interpreter);
    if let Some(ref reason) = reason {
        if crate::platform::env::var("SOLI_ENGINE_LOG")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        {
            eprintln!("[soli engine] middleware '{name}' runs on the interpreter: {reason}");
        }
    }
    let stays = reason.is_some();
    TREE_WALKER_ONLY.with(|cache| cache.borrow_mut().insert(name.to_string(), stays));
    stays
}

/// The first bare call to a zero-argument function in `handler` or in a
/// global function it calls, transitively, as "`fn` calls `name` without
/// parentheses".
fn bare_call_in(handler: &Value, interpreter: &Interpreter) -> Option<String> {
    use crate::ast::expr::ExprKind;

    let Value::Function(root) = handler else {
        return None;
    };
    let env = interpreter.environment.clone();
    let mut visited: ahash::AHashSet<String> = ahash::AHashSet::new();
    let mut pending = vec![root.clone()];
    while let Some(function) = pending.pop() {
        if !visited.insert(function.name.clone()) {
            continue;
        }
        let program = crate::ast::Program::new(function.body.to_vec());
        let params: Vec<&str> = function.params.iter().map(|p| p.name.as_str()).collect();
        let zero_arg = |candidate: &str| {
            !params.contains(&candidate)
                && match env.borrow().get(candidate) {
                    Some(Value::Function(f)) => f.params.iter().all(|p| p.default_value.is_some()),
                    Some(Value::NativeFunction(native)) => {
                        crate::interpreter::builtins::bare_read_differs_between_engines(
                            candidate, &native,
                        )
                    }
                    _ => false,
                }
        };
        if let Some(bare) = crate::bare_call_reason(&program, &zero_arg) {
            let caller = if function.name.is_empty() {
                "it"
            } else {
                function.name.as_str()
            };
            return Some(format!("{caller} calls `{bare}` without parentheses"));
        }
        let mut callees = Vec::new();
        crate::ast::walk::walk_program(&program, &mut |_| {}, &mut |expr| {
            if let ExprKind::Call { callee, .. } = &expr.kind {
                if let ExprKind::Variable(callee_name) = &callee.kind {
                    callees.push(callee_name.clone());
                }
            }
        });
        for callee_name in callees {
            if let Some(Value::Function(callee)) = env.borrow().get(&callee_name) {
                pending.push(callee);
            }
        }
    }
    None
}

/// Run a middleware on the VM, as production runs actions.
///
/// It used to go through the tree-walker every time: a one-line middleware
/// (`req["started_at"] = DateTime.utc.to_unix`) cost 8% of a plaintext
/// route's CPU, more than the action itself on the VM. The fallback rules are
/// the action's (`call_handler`): a raised response is the answer, anything
/// else re-runs the middleware on the tree-walker — unless the VM run already
/// committed a transaction, where a re-run would repeat the write. It leaves
/// the VM for good when the VM refused it, when it wrote before failing, or
/// when the re-run answers (`super::vm_failure_verdict`); an error both
/// engines raise (a `throw` on a bad header) keeps it on the VM, and is
/// answered from the VM, without a re-run, the next time it happens.
fn call_on_vm(
    vm: &mut crate::vm::Vm,
    interpreter: &mut Interpreter,
    name: &str,
    handler: &Value,
    request_hash: &Value,
    wants_request: bool,
    span: Span,
) -> VmAttempt {
    crate::interpreter::builtins::model::crud::clear_durable_commit();
    let outcome = if wants_request {
        vm.call_value_direct_one(handler.clone(), request_hash.clone(), span)
    } else {
        interpreter
            .global_env()
            .borrow_mut()
            .define_or_update("req", request_hash.clone());
        vm.globals.insert("req".to_string(), request_hash.clone());
        vm.call_value_direct(handler.clone(), &[], span)
    };
    vm.reset();
    match outcome {
        Ok(value) => VmAttempt::Done(Ok(value)),
        Err(err) if super::raised_response(&err).is_some() || err.is_breakpoint() => {
            VmAttempt::Done(Err(err))
        }
        // The handler budget ran out: no demotion, no re-run on the
        // tree-walker (see `call_handler`).
        Err(err) if crate::interpreter::deadline::exhausted() => VmAttempt::Done(Err(err)),
        Err(err) => {
            let verdict = super::vm_failure_verdict(super::HandlerKind::Middleware, name, &err);
            if verdict.demotes() {
                demote_middleware(name);
            }
            // It wrote first, or both engines were seen to raise this error.
            if !verdict.reruns() {
                return VmAttempt::Done(Err(err));
            }
            VmAttempt::FellBack
        }
    }
}

/// Build a production 500 response for a middleware that returned an
/// `Error(String)` result. Captures the synthetic middleware stack
/// frame and the interpreter's current environment, writes the full
/// context block to stderr, and embeds the same context in the
/// rendered HTML.
fn middleware_prod_error_string(
    interpreter: &Interpreter,
    data: &RequestData,
    mw_name: &str,
    mw_source: Option<&str>,
    err: &str,
) -> ResponseData {
    let request_id = Uuid::new_v4().to_string();
    let stack_trace = middleware_fallback_stack(mw_name, mw_source);
    let env_json = interpreter.serialize_environment_for_debug();
    error_logging::log_production_error(
        &request_id,
        data,
        err,
        &stack_trace,
        Some(&env_json),
        None,
    );
    error_response::html(
        500,
        error_pages::render_production_error_page(500, err, &request_id),
    )
}

/// Build a production 500 response for a middleware that raised a
/// `RuntimeError`. Prefers the error's captured stack/env when present
/// (set by the inner interpreter frame) and falls back to a synthetic
/// middleware frame plus the current environment otherwise.
fn middleware_prod_error_runtime(
    interpreter: &Interpreter,
    data: &RequestData,
    mw_name: &str,
    mw_source: Option<&str>,
    e: &RuntimeError,
) -> ResponseData {
    let request_id = Uuid::new_v4().to_string();
    let error_msg = e.to_string();
    let stack_trace: Vec<String> = e
        .breakpoint_stack_trace()
        .map(|st| st.to_vec())
        .unwrap_or_else(|| middleware_fallback_stack(mw_name, mw_source));
    let env_json: String = e
        .breakpoint_env_json()
        .map(|s| s.to_string())
        .unwrap_or_else(|| interpreter.serialize_environment_for_debug());
    error_logging::log_production_error(
        &request_id,
        data,
        &error_msg,
        &stack_trace,
        Some(&env_json),
        Some(&e.exception_type()),
    );
    error_response::html(
        500,
        error_pages::render_production_error_page(500, &error_msg, &request_id),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::value::HashPairs;
    use std::rc::Rc;

    #[test]
    fn test_extract_middleware_functions() {
        let source = r#"
// order: 10
fn authenticate(req: Any) -> Any {
    return {"continue": true, "request": req};
}

// order: 20
fn log_request(req: Any) -> Any {
    print("Request: " + req["path"]);
    return {"continue": true, "request": req};
}

fn default_order(req: Any) -> Any {
    return {"continue": true, "request": req};
}

fn _private_helper() {
    // should be skipped
}
"#;

        let functions = extract_middleware_functions(source);

        assert_eq!(functions.len(), 3);
        assert_eq!(functions[0], ("authenticate".to_string(), 10, false, false));
        assert_eq!(functions[1], ("log_request".to_string(), 20, false, false));
        assert_eq!(
            functions[2],
            ("default_order".to_string(), 100, false, false)
        );
    }

    #[test]
    fn test_extract_middleware_functions_def_and_hash_comments() {
        let source = r#"
# order: 10
# scope_only: true

def require_auth(req: Any) -> Any
    return {"continue": true, "request": req}
end

# order: 5
# global_only: true

def add_cors(req: Any) -> Any
    return {"continue": true, "request": req}
end

def _private_helper()
    # should be skipped
end
"#;

        let functions = extract_middleware_functions(source);

        assert_eq!(functions.len(), 2);
        assert_eq!(functions[0], ("require_auth".to_string(), 10, false, true));
        assert_eq!(functions[1], ("add_cors".to_string(), 5, true, false));
    }

    #[test]
    fn test_middleware_result_continue() {
        let mut request_map: HashPairs = HashPairs::default();
        request_map.insert(
            HashKey::String("path".into()),
            Value::String("/test".into()),
        );
        let request = Value::Hash(Rc::new(RefCell::new(request_map)));

        let mut result_map: HashPairs = HashPairs::default();
        result_map.insert(HashKey::String("continue".into()), Value::Bool(true));
        result_map.insert(HashKey::String("request".into()), request.clone());
        let result = Value::Hash(Rc::new(RefCell::new(result_map)));

        match extract_middleware_result(&result) {
            MiddlewareResult::Continue(_) => {}
            _ => panic!("Expected Continue result"),
        }
    }

    #[test]
    fn test_middleware_result_response() {
        let mut response_map: HashPairs = HashPairs::default();
        response_map.insert(HashKey::String("status".into()), Value::Int(401));
        response_map.insert(
            HashKey::String("body".into()),
            Value::String("Unauthorized".into()),
        );
        let response = Value::Hash(Rc::new(RefCell::new(response_map)));

        let mut result_map: HashPairs = HashPairs::default();
        result_map.insert(HashKey::String("continue".into()), Value::Bool(false));
        result_map.insert(HashKey::String("response".into()), response);
        let result = Value::Hash(Rc::new(RefCell::new(result_map)));

        match extract_middleware_result(&result) {
            MiddlewareResult::Response(_) => {}
            _ => panic!("Expected Response result"),
        }
    }

    /// Regression test: a middleware that throws must produce an error whose
    /// captured stack trace includes the middleware's source path, so the dev
    /// error page can show the right file.
    #[test]
    fn test_middleware_error_carries_source_path() {
        use crate::interpreter::value::Function as ValueFunction;
        use crate::lexer::Scanner;
        use crate::parser::Parser;

        let source = r#"
            fn failing_middleware(req) {
                let x = undefined_variable
                return req
            }
        "#;

        let tokens = Scanner::new(source).scan_tokens().unwrap();
        let program = Parser::new(tokens).parse().unwrap();
        let mut interpreter = Interpreter::new();
        interpreter.interpret(&program).unwrap();

        // Mark the parsed function as coming from a concrete middleware file
        // (the real server sets source_path when it loads middleware files).
        let handler_val = interpreter
            .environment
            .borrow()
            .get("failing_middleware")
            .unwrap();
        let handler_with_source = match handler_val {
            Value::Function(ref f) => {
                let mut cloned: ValueFunction = (**f).clone();
                cloned.source_path = Some("app/middleware/failing.sl".to_string());
                Value::Function(Rc::new(cloned))
            }
            _ => panic!("failing_middleware did not resolve to a function"),
        };

        let (name, source_path, span) = middleware_source_info(&handler_with_source, None);
        assert_eq!(name, "failing_middleware");
        assert_eq!(source_path.as_deref(), Some("app/middleware/failing.sl"));

        let request_hash = Value::Hash(Rc::new(RefCell::new(HashPairs::default())));
        let err = invoke_middleware_with_frame(
            &mut interpreter,
            None,
            &name,
            source_path.as_deref(),
            span,
            handler_with_source,
            request_hash,
        )
        .expect_err("middleware should raise a runtime error");

        // The dispatch-time frame PLUS the inner call_function frame both
        // reference the middleware source path, so the captured trace is
        // guaranteed to expose it to render_error_page.
        let captured = err
            .breakpoint_stack_trace()
            .expect("thrown error should carry a captured stack trace");
        assert!(
            captured
                .iter()
                .any(|frame| frame.contains("app/middleware/failing.sl")),
            "captured stack trace should include the middleware source path; got {:?}",
            captured
        );
    }

    // ---------- running one ----------

    #[test]
    fn a_def_without_a_parameter_list_is_registered() {
        let source = r#"
# order: 7
def authenticate
  req
end

def stamp?(req)
  req
end

def _helper
  nil
end
"#;
        let functions = extract_middleware_functions(source);
        assert_eq!(
            functions,
            vec![
                ("authenticate".to_string(), 7, false, false),
                ("stamp?".to_string(), 100, false, false),
            ]
        );
    }

    fn native(name: &str) -> Value {
        Value::NativeFunction(crate::interpreter::value::NativeFunction::new(
            name,
            Some(1),
            |_| Ok(Value::Null),
        ))
    }

    fn registered(name: &str, order: i32, global_only: bool, scope_only: bool) -> Middleware {
        Middleware {
            name: name.to_string(),
            handler: native(name),
            order,
            global_only,
            scope_only,
        }
    }

    fn plan_names(scoped: &[&str], globals: &[Middleware]) -> Vec<String> {
        let scoped: Vec<Value> = scoped.iter().map(|n| native(n)).collect();
        plan(&scoped, globals)
            .into_iter()
            .map(|(_, name)| name.unwrap_or_else(|| "?".to_string()))
            .collect()
    }

    #[test]
    fn scoped_and_global_middleware_run_in_order() {
        let globals = vec![
            registered("cors", 5, true, false),
            registered("auth", 20, false, true),
            registered("log", 50, false, false),
        ];
        // No scope: the globals, scope_only left out.
        assert_eq!(plan_names(&[], &globals), vec!["cors", "log"]);
        // A scoped auth at order 20 runs after the order-5 CORS, and the
        // global_only CORS still runs on a scoped route.
        assert_eq!(plan_names(&["auth"], &globals), vec!["cors", "auth", "log"]);
        // A regular middleware scoped onto a route runs once, not twice.
        assert_eq!(plan_names(&["log"], &globals), vec!["cors", "log"]);
    }

    #[test]
    fn at_equal_order_the_scoped_middleware_runs_first() {
        let globals = vec![
            registered("global", 100, false, false),
            registered("scoped", 100, false, true),
        ];
        assert_eq!(plan_names(&["scoped"], &globals), vec!["scoped", "global"]);
    }

    #[test]
    fn halt_and_forbidden_in_a_middleware_are_the_response() {
        let (mut interpreter, handler, request) = middleware_from(
            r#"
            fn mw(req) {
                halt(429, "slow down")
                return {"continue": true, "request": req}
            }
        "#,
        );
        let data = request_data();
        match run(&mut interpreter, None, &data, handler, None, request, true) {
            Step::Halt(response) => {
                assert_eq!(response.status, 429);
                assert_eq!(String::from_utf8_lossy(&response.body), "slow down");
            }
            Step::Continue(_) => panic!("halt must stop the chain"),
        }

        let (mut interpreter, handler, request) = middleware_from(
            r#"
            fn mw(req) {
                forbidden("members only")
            }
        "#,
        );
        match run(&mut interpreter, None, &data, handler, None, request, false) {
            Step::Halt(response) => assert_eq!(response.status, 403),
            Step::Continue(_) => panic!("forbidden must stop the chain"),
        }
    }

    #[test]
    fn a_request_with_a_status_field_still_continues() {
        let mut pairs = HashPairs::default();
        for (k, v) in [("method", "GET"), ("path", "/x"), ("status", "active")] {
            pairs.insert(HashKey::String(k.into()), Value::String(v.into()));
        }
        let request = Value::Hash(Rc::new(RefCell::new(pairs)));
        assert!(matches!(
            extract_middleware_result(&request),
            MiddlewareResult::Continue(_)
        ));
        let mut pairs = HashPairs::default();
        pairs.insert(HashKey::String("status".into()), Value::Int(302));
        let response = Value::Hash(Rc::new(RefCell::new(pairs)));
        assert!(matches!(
            extract_middleware_result(&response),
            MiddlewareResult::Response(_)
        ));
    }

    #[test]
    fn render_json_in_a_middleware_is_the_response() {
        let (mut interpreter, handler, request) = middleware_from(
            r#"
            fn mw(req) {
                return render_json({"error": "nope"}, 401)
            }
        "#,
        );
        let data = request_data();
        match run(&mut interpreter, None, &data, handler, None, request, false) {
            Step::Halt(response) => {
                assert_eq!(response.status, 401);
                assert!(String::from_utf8_lossy(&response.body).contains("nope"));
            }
            Step::Continue(_) => panic!("render_json must answer"),
        }
    }

    #[test]
    fn a_middleware_without_parameters_reads_the_req_global() {
        let (mut interpreter, handler, _) = middleware_from(
            r#"
            def mw
              req["stamp"] = "seen"
              req
            end
        "#,
        );
        let mut pairs = HashPairs::default();
        pairs.insert(HashKey::String("path".into()), Value::String("/x".into()));
        let request = Value::Hash(Rc::new(RefCell::new(pairs)));
        let data = request_data();
        match run(&mut interpreter, None, &data, handler, None, request, false) {
            Step::Continue(Value::Hash(hash)) => {
                let hash = hash.borrow();
                assert_eq!(
                    hash.get(&HashKey::String("stamp".into())).cloned(),
                    Some(Value::String("seen".into()))
                );
                assert_eq!(
                    hash.get(&HashKey::String("path".into())).cloned(),
                    Some(Value::String("/x".into()))
                );
            }
            _ => panic!("expected the request back"),
        }
    }

    /// A `RequestData` with nothing interesting in it: the error paths below
    /// only read it to log, and the `response_tx` is never used.
    fn request_data() -> RequestData {
        let (response_tx, _rx) = tokio::sync::oneshot::channel();
        RequestData {
            method: std::borrow::Cow::Borrowed("GET"),
            path: "/probe".to_string(),
            query: Vec::new(),
            headers: hyper::HeaderMap::new(),
            body: String::new(),
            body_reservation: None,
            multipart_form: None,
            multipart_files: None,
            peer_ip: "127.0.0.1".to_string(),
            enqueued_at: None,
            replay: false,
            file_template: None,
            response_tx,
        }
    }

    /// An interpreter with `mw` defined, and the empty hash to hand it.
    fn middleware_from(source: &str) -> (Interpreter, Value, Value) {
        use crate::lexer::Scanner;
        use crate::parser::Parser;
        let tokens = Scanner::new(source).scan_tokens().unwrap();
        let program = Parser::new(tokens).parse().unwrap();
        let mut interpreter = Interpreter::new();
        interpreter.interpret(&program).unwrap();
        let handler = interpreter.environment.borrow().get("mw").unwrap();
        let request = Value::Hash(Rc::new(RefCell::new(HashPairs::default())));
        (interpreter, handler, request)
    }

    /// A production worker's VM: every global of the interpreter copied in,
    /// as `worker_loop` does at startup.
    fn vm_for(interpreter: &Interpreter) -> crate::vm::Vm {
        let mut vm = crate::vm::Vm::new();
        for (name, value) in interpreter.environment.borrow().get_all_bindings() {
            vm.globals.insert(name, value);
        }
        vm
    }

    fn stamp_of(step: &Step) -> Option<Value> {
        match step {
            Step::Continue(Value::Hash(hash)) => {
                hash.borrow().get(&HashKey::String("stamp".into())).cloned()
            }
            _ => None,
        }
    }

    #[test]
    fn on_the_vm_a_middleware_hands_on_its_request() {
        let (mut interpreter, handler, request) = middleware_from(
            r#"
            fn mw(req) {
                req["stamp"] = "vm"
                return req
            }
        "#,
        );
        let mut vm = vm_for(&interpreter);
        let data = request_data();
        let step = run(
            &mut interpreter,
            Some(&mut vm),
            &data,
            handler,
            None,
            request,
            false,
        );
        assert_eq!(stamp_of(&step), Some(Value::String("vm".into())));
        assert!(
            !middleware_demoted("mw"),
            "a passing middleware stays on the VM"
        );
    }

    #[test]
    fn on_the_vm_a_parameterless_middleware_reads_the_req_global() {
        let (mut interpreter, handler, _) = middleware_from(
            r#"
            def mw
              req["stamp"] = "global"
              req
            end
        "#,
        );
        let mut vm = vm_for(&interpreter);
        let request = Value::Hash(Rc::new(RefCell::new(HashPairs::default())));
        let data = request_data();
        let step = run(
            &mut interpreter,
            Some(&mut vm),
            &data,
            handler,
            None,
            request,
            false,
        );
        assert_eq!(stamp_of(&step), Some(Value::String("global".into())));
        assert!(!middleware_demoted("mw"));
    }

    #[test]
    fn on_the_vm_halt_and_render_json_are_the_response_not_a_demotion() {
        let (mut interpreter, handler, request) = middleware_from(
            r#"
            fn mw(req) {
                halt(429, "slow down")
            }
        "#,
        );
        let mut vm = vm_for(&interpreter);
        let data = request_data();
        let step = run(
            &mut interpreter,
            Some(&mut vm),
            &data,
            handler,
            None,
            request,
            false,
        );
        assert_eq!(body_of(&step), "slow down");
        assert!(
            !middleware_demoted("mw"),
            "halt is an answer, not a VM failure"
        );

        let (mut interpreter, handler, request) = middleware_from(
            r#"
            fn mw(req) {
                return render_json({"error": "nope"}, 401)
            }
        "#,
        );
        let mut vm = vm_for(&interpreter);
        match run(
            &mut interpreter,
            Some(&mut vm),
            &data,
            handler,
            None,
            request,
            false,
        ) {
            Step::Halt(response) => assert_eq!(response.status, 401),
            Step::Continue(_) => panic!("render_json must answer"),
        }
        assert!(!middleware_demoted("mw"));
    }

    /// The VM hands over a zero-argument function read without `()`; the
    /// tree-walker calls it. Such a middleware keeps the tree-walker, which is
    /// what it was written against.
    #[test]
    fn a_middleware_reading_a_function_bare_stays_on_the_tree_walker() {
        let (mut interpreter, handler, request) = middleware_from(
            r#"
            def current_flag
              "called"
            end
            fn mw(req) {
                req["stamp"] = current_flag
                return req
            }
        "#,
        );
        let mut vm = vm_for(&interpreter);
        let data = request_data();
        let step = run(
            &mut interpreter,
            Some(&mut vm),
            &data,
            handler,
            None,
            request,
            false,
        );
        assert_eq!(stamp_of(&step), Some(Value::String("called".into())));
        assert!(stays_on_tree_walker("mw", &Value::Null, &interpreter));
    }

    #[test]
    fn a_bare_call_in_a_function_the_middleware_calls_counts_too() {
        let (mut interpreter, handler, request) = middleware_from(
            r#"
            def current_flag
              "called"
            end
            def flag_for(req)
              current_flag
            end
            fn mw(req) {
                req["stamp"] = flag_for(req)
                return req
            }
        "#,
        );
        let mut vm = vm_for(&interpreter);
        let data = request_data();
        let step = run(
            &mut interpreter,
            Some(&mut vm),
            &data,
            handler,
            None,
            request,
            false,
        );
        assert_eq!(stamp_of(&step), Some(Value::String("called".into())));
    }

    #[test]
    fn reading_the_request_parameter_bare_keeps_the_vm() {
        let (interpreter, handler, _) = middleware_from(
            r#"
            def stamp_value
              "x"
            end
            fn mw(req) {
                req["stamp"] = stamp_value()
                return req
            }
        "#,
        );
        assert!(bare_call_in(&handler, &interpreter).is_none());
    }

    /// A failure both engines share is the app's own: the re-run answers with
    /// the production error page, and the middleware stays on the VM. It used
    /// to be demoted for the rest of the worker's life by one such request.
    #[test]
    fn reading_clock_bare_keeps_the_vm() {
        // Both engines call a bare `clock`; it is the time on the VM too.
        let (mut interpreter, handler, request) = middleware_from(
            r#"
            fn mw(req) {
                req["stamp"] = clock
                return req
            }
        "#,
        );
        assert!(bare_call_in(&handler, &interpreter).is_none());
        let mut vm = vm_for(&interpreter);
        let data = request_data();
        let step = run(
            &mut interpreter,
            Some(&mut vm),
            &data,
            handler,
            None,
            request,
            false,
        );
        assert!(matches!(stamp_of(&step), Some(Value::Float(_))));
    }

    #[test]
    fn a_middleware_failing_on_both_engines_stays_on_the_vm() {
        let (mut interpreter, handler, request) = middleware_from(
            r#"
            fn mw(req) {
                return no_such_function_anywhere(req)
            }
        "#,
        );
        let mut vm = vm_for(&interpreter);
        let data = request_data();
        let step = run(
            &mut interpreter,
            Some(&mut vm),
            &data,
            handler.clone(),
            None,
            request,
            false,
        );
        // The tree-walker fails the same way: the production error page.
        match step {
            Step::Halt(response) => assert_eq!(response.status, 500),
            Step::Continue(_) => panic!("an undefined function cannot pass"),
        }
        assert!(
            !middleware_demoted("mw"),
            "an error both engines raise keeps the middleware on the VM"
        );
    }

    /// A failure the tree-walker's re-run does not reproduce is the VM's: the
    /// re-run's answer goes on, and the middleware leaves the VM.
    #[test]
    fn a_middleware_only_the_vm_fails_is_demoted() {
        // A divergence is a hard stop under the strict flag: it would end
        // this test binary.
        if crate::platform::env::var("SOLI_FAIL_ON_VM_DEMOTION")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        {
            return;
        }
        let (mut interpreter, handler, request) = middleware_from(
            r#"
            fn mw(req) {
                req["stamp"] = flaky()
                return req
            }
        "#,
        );
        let calls = Rc::new(std::cell::Cell::new(0));
        let counter = calls.clone();
        let flaky = crate::interpreter::value::NativeFunction::new("flaky", Some(0), move |_| {
            counter.set(counter.get() + 1);
            if counter.get() == 1 {
                Err("the first call fails".to_string())
            } else {
                Ok(Value::Int(7))
            }
        });
        interpreter
            .environment
            .borrow_mut()
            .define("flaky".to_string(), Value::NativeFunction(flaky));
        let mut vm = vm_for(&interpreter);
        let data = request_data();
        let step = run(
            &mut interpreter,
            Some(&mut vm),
            &data,
            handler,
            None,
            request,
            false,
        );
        assert_eq!(stamp_of(&step), Some(Value::Int(7)));
        assert_eq!(calls.get(), 2, "once on the VM, once on the re-run");
        assert!(middleware_demoted("mw"), "the VM's gap demotes it");
    }

    fn body_of(step: &Step) -> String {
        match step {
            Step::Halt(response) => String::from_utf8_lossy(&response.body).to_string(),
            Step::Continue(_) => panic!("expected Halt"),
        }
    }

    #[test]
    fn a_passing_middleware_hands_its_request_to_the_next_one() {
        let (mut interpreter, handler, request) = middleware_from(
            r#"
            fn mw(req) {
                req["stamp"] = "seen"
                return {"continue": true, "request": req}
            }
        "#,
        );
        let data = request_data();
        match run(&mut interpreter, None, &data, handler, None, request, false) {
            Step::Continue(modified) => {
                let Value::Hash(hash) = modified else {
                    panic!("expected a hash back")
                };
                let stamped = hash
                    .borrow()
                    .get(&HashKey::String("stamp".into()))
                    .cloned()
                    .expect("the middleware's edit survived");
                assert_eq!(stamped, Value::String("seen".into()));
            }
            Step::Halt(_) => panic!("a passing middleware must not halt"),
        }
    }

    #[test]
    fn a_short_circuiting_middleware_is_the_response() {
        let (mut interpreter, handler, request) = middleware_from(
            r#"
            fn mw(req) {
                return {"continue": false, "response": {"status": 401, "body": "sign in"}}
            }
        "#,
        );
        let data = request_data();
        match run(&mut interpreter, None, &data, handler, None, request, false) {
            Step::Halt(response) => {
                assert_eq!(response.status, 401);
                assert_eq!(String::from_utf8_lossy(&response.body), "sign in");
            }
            Step::Continue(_) => panic!("a short-circuiting middleware must halt"),
        }
    }

    /// A middleware whose *return value* is the wrong shape. The framework
    /// says what is wrong; production must not repeat it to the client.
    #[test]
    fn a_malformed_return_is_a_500_that_says_nothing_in_production() {
        let source = r#"
            fn mw(req) {
                return {"continue": true}
            }
        "#;
        let complaint = "no request";

        let (mut interpreter, handler, request) = middleware_from(source);
        let data = request_data();
        let dev = run(&mut interpreter, None, &data, handler, None, request, true);
        assert!(matches!(&dev, Step::Halt(r) if r.status == 500));
        assert!(
            body_of(&dev).contains(complaint),
            "dev page names the fault"
        );

        let (mut interpreter, handler, request) = middleware_from(source);
        let prod = run(&mut interpreter, None, &data, handler, None, request, false);
        assert!(matches!(&prod, Step::Halt(r) if r.status == 500));
        assert!(
            !body_of(&prod).contains(complaint),
            "production page must not leak the fault"
        );
    }

    /// A middleware that *raises*. Same rule, different arm — these were two
    /// separate hundred-line blocks, so it is worth pinning both.
    #[test]
    fn a_raised_error_is_a_500_that_says_nothing_in_production() {
        let source = r#"
            fn mw(req) {
                let x = undefined_variable
                return {"continue": true, "request": req}
            }
        "#;

        let (mut interpreter, handler, request) = middleware_from(source);
        let data = request_data();
        let dev = run(&mut interpreter, None, &data, handler, None, request, true);
        assert!(matches!(&dev, Step::Halt(r) if r.status == 500));
        assert!(
            body_of(&dev).contains("undefined_variable"),
            "dev page names the undefined variable"
        );

        let (mut interpreter, handler, request) = middleware_from(source);
        let prod = run(&mut interpreter, None, &data, handler, None, request, false);
        assert!(matches!(&prod, Step::Halt(r) if r.status == 500));
        assert!(
            !body_of(&prod).contains("undefined_variable"),
            "production page must not leak the interpreter's message"
        );
    }
}
