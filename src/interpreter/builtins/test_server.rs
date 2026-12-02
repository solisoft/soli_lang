//! Test server infrastructure for Rails-like E2E controller testing.

use std::cell::RefCell;
use std::net::SocketAddr;

#[cfg(not(target_arch = "wasm32"))]
use tokio::net::TcpListener;
use tokio::runtime::Runtime;

use crate::interpreter::environment::Environment;
use crate::interpreter::value::{NativeFunction, Value};

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};

static TEST_SERVER_RUNNING: AtomicBool = AtomicBool::new(false);
static TEST_SERVER_PORT: AtomicU16 = AtomicU16::new(0);

/// A render captured server-side during an e2e test request, shipped back to
/// the test-runner process as response headers. The test client turns these
/// into the `assigns()` / `view_path()` / `render_template()` helpers.
#[derive(Clone)]
pub struct CapturedRender {
    /// The (normalized) template name passed to `render()`, e.g. `posts/index`.
    pub view_path: String,
    /// The view locals serialized to JSON.
    pub assigns_json: String,
    /// True when the locals were too large to ship in full and only the
    /// top-level keys (with null values) were serialized.
    pub partial: bool,
}

thread_local! {
    /// Per-thread test-server port override. Takes precedence over the
    /// global `TEST_SERVER_PORT` atomic. Set by the parallel test runner
    /// so each worker hits its own subprocess on its own port.
    static THREAD_TEST_SERVER_PORT: Cell<Option<u16>> = const { Cell::new(None) };
}

crate::request_local! {

    /// The most recent render() captured during the current request (server
    /// side, test-runner only). Reset at request start, taken at response
    /// finalization to emit the `x-soli-test-*` headers.
    static CAPTURED_RENDER: RefCell<Option<CapturedRender>> = const { RefCell::new(None) };

    /// What the current request failed on (test servers only), taken when its
    /// response leaves the worker.
    static SERVER_ERROR: RefCell<Option<(String, bool)>> = const { RefCell::new(None) };
}

/// Install a per-thread test-server port. `get_test_server_port()` on this
/// thread will return `Some(port)` regardless of the global atomic.
pub fn set_thread_test_server_port(port: u16) {
    THREAD_TEST_SERVER_PORT.with(|p| p.set(Some(port)));
}

/// Register test server built-in functions.
pub fn register_test_server_builtins(env: &mut Environment) {
    env.define(
        "test_server_start".to_string(),
        Value::NativeFunction(NativeFunction::new("test_server_start", Some(0), |_args| {
            #[cfg(target_arch = "wasm32")]
            return Err(crate::platform::unsupported_on_edge("test_server_start"));
            #[cfg(not(target_arch = "wasm32"))]
            {
                let port = start_test_server();
                Ok(Value::Int(port as i64))
            }
        })),
    );

    env.define(
        "test_server_stop".to_string(),
        Value::NativeFunction(NativeFunction::new("test_server_stop", Some(0), |_args| {
            stop_test_server();
            Ok(Value::Null)
        })),
    );

    env.define(
        "test_server_url".to_string(),
        Value::NativeFunction(NativeFunction::new("test_server_url", Some(0), |_args| {
            let url = get_test_server_url();
            Ok(Value::String(url.into()))
        })),
    );

    env.define(
        "test_server_running".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "test_server_running",
            Some(0),
            |_args| {
                let running = is_test_server_running();
                Ok(Value::Bool(running))
            },
        )),
    );
}

/// Start the test server on a random available port.
#[cfg(not(target_arch = "wasm32"))]
pub fn start_test_server() -> u16 {
    if TEST_SERVER_RUNNING.load(Ordering::SeqCst) {
        return TEST_SERVER_PORT.load(Ordering::SeqCst);
    }

    let rt = Runtime::new().expect("Failed to create Tokio runtime");
    let port = rt.block_on(async {
        let addr = SocketAddr::from(([127, 0, 0, 1], 0));
        let listener = TcpListener::bind(addr).await.unwrap();
        listener.local_addr().unwrap().port()
    });

    TEST_SERVER_PORT.store(port, Ordering::SeqCst);
    TEST_SERVER_RUNNING.store(true, Ordering::SeqCst);

    port
}

/// Store a specific port as the test server port (used when the actual app server is started externally).
pub fn start_test_server_on_port(port: u16) {
    TEST_SERVER_PORT.store(port, Ordering::SeqCst);
    TEST_SERVER_RUNNING.store(true, Ordering::SeqCst);
}

/// Stop the test server.
pub fn stop_test_server() {
    TEST_SERVER_RUNNING.store(false, Ordering::SeqCst);
    TEST_SERVER_PORT.store(0, Ordering::SeqCst);
}

/// Get the test server base URL.
fn get_test_server_url() -> String {
    if !TEST_SERVER_RUNNING.load(Ordering::SeqCst) {
        return String::new();
    }
    let port = TEST_SERVER_PORT.load(Ordering::SeqCst);
    format!("http://127.0.0.1:{}", port)
}

/// Check if test server is running.
fn is_test_server_running() -> bool {
    TEST_SERVER_RUNNING.load(Ordering::SeqCst)
}

/// Whether this process is the `soli test` parent or a test-server child
/// it spawned. Backed by the same in-process `AtomicBool` SEC-017 uses to
/// relax the SSRF blocklist (`http_class::ssrf_test_mode`): the flag is
/// flipped exactly once at startup — by `cli/commands/test_runner.rs` for
/// the runner itself, and by `main.rs` for children that see
/// `SOLI_INTERNAL_TEST_RUNNER=<uuid-v4>` in their environment (SEC-084:
/// only well-formed UUID v4 tokens trip the gate; the legacy `=1` shape
/// is rejected so a stray env-var leak in production stays guarded).
/// REPLs, `soli run`,
/// dev tooling, and `soli serve --dev` cannot flip it, and Soli code has
/// no way to set it. SEC-040: the dangerous test session helpers
/// (currently `with_session`) consult this gate so that even if they were
/// accidentally registered in a non-test interpreter, attacker-injected
/// Soli code can't forge an authenticated session in the live store.
pub fn is_test_runner_process() -> bool {
    crate::interpreter::builtins::http_class::ssrf_test_mode()
}

/// Response header on which a test server ships what the application raised,
/// base64-encoded, when nothing in it answered for the error.
pub const SERVER_ERROR_HEADER: &str = "x-soli-test-error";

/// Note what the request this worker is running failed on. Test servers only.
pub fn note_server_error(message: impl FnOnce() -> String) {
    if is_test_runner_process() {
        SERVER_ERROR.with(|cell| *cell.borrow_mut() = Some((message(), false)));
    }
}

/// Note that the VM failed the request and the tree-walker's re-run answered
/// it, whatever the answer's status. Servers of a `soli test --engine vm`.
pub fn note_engine_divergence(message: impl FnOnce() -> String) {
    if is_test_runner_process()
        && crate::platform::env::var("SOLI_TEST_ENGINE").is_ok_and(|engine| engine == "vm")
    {
        SERVER_ERROR.with(|cell| *cell.borrow_mut() = Some((message(), true)));
    }
}

/// What the request answered with `status` has to tell the spec: an engine
/// divergence, or the error a 5xx answers for. Clears the note.
pub fn take_server_error(status: u16) -> Option<String> {
    SERVER_ERROR
        .with(|cell| cell.borrow_mut().take())
        .filter(|(_, any_status)| *any_status || status >= 500)
        .map(|(message, _)| message)
}

/// The per-run token `soli test` hands its test servers as
/// `SOLI_INTERNAL_TEST_RUNNER`. The runner keeps it so the spec client can
/// present it to `/__soli/test/session` (see `serve::test_session`), the
/// endpoint that writes session fields where the server reads them.
static INTERNAL_RUNNER_TOKEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Record the token minted for this run's test servers. Set once, by the
/// runner, before any spec runs.
pub fn set_internal_runner_token(token: String) {
    if !token.is_empty() {
        let _ = INTERNAL_RUNNER_TOKEN.set(token);
    }
}

/// The token to present to this run's test servers, when this process
/// spawned any.
pub fn internal_runner_token() -> Option<&'static str> {
    INTERNAL_RUNNER_TOKEN.get().map(String::as_str)
}

/// Get the test server port. Prefers the thread-local override (set by
/// the parallel test runner) so each worker reaches its own subprocess.
pub fn get_test_server_port() -> Option<u16> {
    if let Some(port) = THREAD_TEST_SERVER_PORT.with(|p| p.get()) {
        return Some(port);
    }
    if TEST_SERVER_RUNNING.load(Ordering::SeqCst) {
        Some(TEST_SERVER_PORT.load(Ordering::SeqCst))
    } else {
        None
    }
}

/// Record the view path + locals JSON rendered during this request
/// (test-runner only). The last render in a request wins, matching how a
/// controller's final `render()` determines the response body.
pub fn set_captured_render(view_path: String, assigns_json: String, partial: bool) {
    CAPTURED_RENDER.with(|cell| {
        *cell.borrow_mut() = Some(CapturedRender {
            view_path,
            assigns_json,
            partial,
        });
    });
}

/// Take (read and clear) the render captured for this request.
pub fn take_captured_render() -> Option<CapturedRender> {
    CAPTURED_RENDER.with(|cell| cell.borrow_mut().take())
}

/// Clear any captured render. Called at request start so a render from a
/// prior request on the same pooled worker thread never leaks into the next.
pub fn clear_captured_render() {
    CAPTURED_RENDER.with(|cell| {
        *cell.borrow_mut() = None;
    });
}
