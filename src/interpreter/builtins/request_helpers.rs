//! Request helper functions for Rails-like E2E controller testing.

use crate::interpreter::call_shape::CallShape;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::interpreter::environment::Environment;
use crate::interpreter::value::{HashKey, HashPairs, NativeFunction, SoliStr, Value};

use super::test_server::get_test_server_port;

/// `--fail-on-n1` guard. Armed process-wide by the test runner (see
/// `cli::commands::test_runner::run_test`); every request spec's response is
/// checked at the `http_request` choke point below and fails the test if an
/// N+1 query pattern fired — no per-test `assert_no_n_plus_one` needed.
static FAIL_ON_N1: AtomicBool = AtomicBool::new(false);

/// Arm the `--fail-on-n1` guard for this (test-runner) process.
pub fn enable_fail_on_n1() {
    FAIL_ON_N1.store(true, Ordering::SeqCst);
}

fn fail_on_n1_enabled() -> bool {
    FAIL_ON_N1.load(Ordering::Relaxed)
}

crate::request_local! {
    #[allow(clippy::missing_const_for_thread_local)]
    static REQUEST_HEADERS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    #[allow(clippy::missing_const_for_thread_local)]
    static AUTH_HEADERS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    static COOKIES: RefCell<String> = const { RefCell::new(String::new()) };
    /// The responses above [`LARGE_RESPONSE_BYTES`] the running spec file
    /// received, as `GET /path answered 12.0 MB`, for `soli test` to print
    /// under the file's row.
    static LARGE_RESPONSES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// What the application failed to answer during the running test, as
    /// `GET /posts: <error>`.
    static SERVER_ERRORS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// `allow_server_errors()`: the running test expects the application to
    /// raise, so a 500 is an answer like another.
    static SERVER_ERRORS_ALLOWED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A test begins: no server error seen, none allowed.
pub fn start_test_requests() {
    SERVER_ERRORS.with(|cell| cell.borrow_mut().clear());
    SERVER_ERRORS_ALLOWED.with(|cell| cell.set(false));
}

/// What the application failed to answer since [`start_test_requests`].
pub fn take_server_errors() -> Vec<String> {
    SERVER_ERRORS.with(|cell| std::mem::take(&mut *cell.borrow_mut()))
}

/// A test-client response at least this large is reported under its spec
/// file. Such a body is a page that renders data the whole suite left in the
/// test database, often once per row: one app's directory page reached
/// 1.2 GB halfway through its suite, and held the runner at gigabytes.
pub const LARGE_RESPONSE_BYTES: usize = 10 * 1024 * 1024;

/// The large responses the calling thread received since the last call.
pub fn take_large_responses() -> Vec<String> {
    LARGE_RESPONSES.with(|cell| std::mem::take(&mut *cell.borrow_mut()))
}

pub fn register_request_helpers(env: &mut Environment) {
    // Test HTTP helpers accept variadic args so callers can tack on an
    // options hash (with a "headers" sub-hash) — scaffolded tests use
    // `get(path, null, { "headers": { ... } })` and
    // `post(path, body, { "headers": { ... } })`.
    env.define(
        "allow_server_errors".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "allow_server_errors",
            Some(0),
            |_args| {
                SERVER_ERRORS_ALLOWED.with(|cell| cell.set(true));
                Ok(Value::Null)
            },
        )),
    );

    env.define(
        "get".to_string(),
        Value::NativeFunction(NativeFunction::checked(
            "get",
            CallShape::up_to(3),
            |args| {
                let path = arg_string(args, 0, "get(path)")?;
                // `get(path, options)`, or `get(path, nil, options)` as `post` has it.
                let options = args
                    .get(2)
                    .or_else(|| args.get(1).filter(|v| !matches!(v, Value::Null)))
                    .cloned();
                http_request("GET", &path, None, None, options)
            },
        )),
    );

    env.define(
        "post".to_string(),
        Value::NativeFunction(NativeFunction::checked(
            "post",
            CallShape::up_to(3),
            |args| {
                let path = arg_string(args, 0, "post(path, data)")?;
                let data = args.get(1).cloned();
                let options = args.get(2).cloned();
                http_request("POST", &path, None, data, options)
            },
        )),
    );

    env.define(
        "put".to_string(),
        Value::NativeFunction(NativeFunction::checked(
            "put",
            CallShape::up_to(3),
            |args| {
                let path = arg_string(args, 0, "put(path, data)")?;
                let data = args.get(1).cloned();
                let options = args.get(2).cloned();
                http_request("PUT", &path, None, data, options)
            },
        )),
    );

    env.define(
        "patch".to_string(),
        Value::NativeFunction(NativeFunction::checked(
            "patch",
            CallShape::up_to(3),
            |args| {
                let path = arg_string(args, 0, "patch(path, data)")?;
                let data = args.get(1).cloned();
                let options = args.get(2).cloned();
                http_request("PATCH", &path, None, data, options)
            },
        )),
    );

    env.define(
        "delete".to_string(),
        Value::NativeFunction(NativeFunction::checked(
            "delete",
            CallShape::up_to(2),
            |args| {
                let path = arg_string(args, 0, "delete(path)")?;
                let options = args.get(1).cloned();
                http_request("DELETE", &path, None, None, options)
            },
        )),
    );

    env.define(
        "head".to_string(),
        Value::NativeFunction(NativeFunction::checked(
            "head",
            CallShape::up_to(2),
            |args| {
                let path = arg_string(args, 0, "head(path)")?;
                let options = args.get(1).cloned();
                http_request("HEAD", &path, None, None, options)
            },
        )),
    );

    env.define(
        "options".to_string(),
        Value::NativeFunction(NativeFunction::checked(
            "options",
            CallShape::up_to(2),
            |args| {
                let path = arg_string(args, 0, "options(path)")?;
                let options = args.get(1).cloned();
                http_request("OPTIONS", &path, None, None, options)
            },
        )),
    );

    env.define(
        "request".to_string(),
        Value::NativeFunction(NativeFunction::checked(
            "request",
            CallShape::up_to(4),
            |args| {
                let method = arg_string(args, 0, "request(method, path)")?;
                let path = arg_string(args, 1, "request(method, path)")?;
                let body = args.get(2).cloned();
                let options = args.get(3).cloned();
                http_request(&method, &path, None, body, options)
            },
        )),
    );

    env.define(
        "set_header".to_string(),
        Value::NativeFunction(NativeFunction::new("set_header", Some(2), |args| {
            let name = arg_string(args, 0, "set_header(name, value)")?;
            let value = arg_string(args, 1, "set_header(name, value)")?;
            REQUEST_HEADERS.with(|cell| {
                let mut headers = cell.borrow_mut();
                headers.insert(name, value);
            });
            Ok(Value::Null)
        })),
    );

    env.define(
        "clear_authorization".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "clear_authorization",
            Some(0),
            |_args| {
                clear_authorization_inner();
                Ok(Value::Null)
            },
        )),
    );

    env.define(
        "set_authorization".to_string(),
        Value::NativeFunction(NativeFunction::new("set_authorization", Some(1), |args| {
            let token = arg_string(args, 0, "set_authorization(token)")?;
            AUTH_HEADERS.with(|cell| {
                let mut headers = cell.borrow_mut();
                headers.insert("Authorization".to_string(), format!("Bearer {}", token));
            });
            Ok(Value::Null)
        })),
    );

    env.define(
        "clear_authorization".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "clear_authorization",
            Some(0),
            |_args| {
                AUTH_HEADERS.with(|cell| {
                    *cell.borrow_mut() = HashMap::new();
                });
                Ok(Value::Null)
            },
        )),
    );

    env.define(
        "set_request_cookie".to_string(),
        Value::NativeFunction(NativeFunction::new("set_request_cookie", Some(2), |args| {
            let name = arg_string(args, 0, "set_request_cookie(name, value)")?;
            let value = arg_string(args, 1, "set_request_cookie(name, value)")?;
            // Replaces a cookie of the same name rather than sending it twice:
            // the server keeps the first of duplicate cookies, so an appended
            // second value was never seen.
            set_cookie_inner(name, value);
            Ok(Value::Null)
        })),
    );

    env.define(
        "clear_cookies".to_string(),
        Value::NativeFunction(NativeFunction::new("clear_cookies", Some(0), |_args| {
            clear_cookies_inner();
            Ok(Value::Null)
        })),
    );

    env.define(
        "clear_headers".to_string(),
        Value::NativeFunction(NativeFunction::new("clear_headers", Some(0), |_args| {
            REQUEST_HEADERS.with(|cell| {
                *cell.borrow_mut() = HashMap::new();
            });
            Ok(Value::Null)
        })),
    );
}

pub fn clear_authorization_inner() {
    AUTH_HEADERS.with(|cell| {
        *cell.borrow_mut() = HashMap::new();
    });
}

pub fn clear_cookies_inner() {
    COOKIES.with(|cell| {
        *cell.borrow_mut() = String::new();
    });
}

pub fn set_authorization_inner(token: String) {
    AUTH_HEADERS.with(|cell| {
        let mut headers = cell.borrow_mut();
        headers.insert("Authorization".to_string(), format!("Bearer {}", token));
    });
}

pub fn set_cookie_inner(name: String, value: String) {
    COOKIES.with(|cell| {
        let mut cookies = cell.borrow_mut();
        // Parse current jar, drop any existing entry for this name, then
        // either append the new entry (if non-empty) or drop it.
        let mut pairs: Vec<(String, String)> = Vec::new();
        for pair in cookies.split(';') {
            let pair = pair.trim();
            if pair.is_empty() {
                continue;
            }
            if let Some((k, v)) = pair.split_once('=') {
                if k.trim() == name {
                    continue;
                }
                pairs.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        if !value.is_empty() {
            pairs.push((name, value));
        }
        *cookies = pairs
            .into_iter()
            .map(|(k, v)| format!("{}={}", k, v))
            .collect::<Vec<_>>()
            .join("; ");
    });
}

pub fn current_cookies() -> String {
    COOKIES.with(|cell| cell.borrow().clone())
}

fn http_request(
    method: &str,
    path: &str,
    _query: Option<HashMap<String, Value>>,
    body: Option<Value>,
    options: Option<Value>,
) -> Result<Value, String> {
    let port = match get_test_server_port() {
        Some(p) => p,
        None => {
            return Err("Test server is not running. Call test_server_start() first.".to_string())
        }
    };

    let full_url = format!("http://127.0.0.1:{}{}", port, path);

    let mut all_headers: HashMap<String, String> = HashMap::new();
    REQUEST_HEADERS.with(|cell| {
        for (name, value) in cell.borrow().iter() {
            all_headers.insert(name.clone(), value.clone());
        }
    });
    AUTH_HEADERS.with(|cell| {
        for (name, value) in cell.borrow().iter() {
            all_headers.insert(name.clone(), value.clone());
        }
    });
    // Extract per-call options, e.g. { "headers": { "HX-Request": "true" } }.
    if let Some(Value::Hash(opts)) = options {
        if let Some(limits) = opts.borrow().get(&HashKey::String("performance".into())) {
            all_headers.insert(
                "x-soli-test-budget".to_string(),
                crate::performance::request_override(limits)?,
            );
        }
        if let Some(Value::Hash(headers)) = opts
            .borrow()
            .get(&HashKey::String("headers".into()))
            .cloned()
        {
            for (k, v) in headers.borrow().iter() {
                if let HashKey::String(name) = k {
                    if let Value::String(s) = v {
                        all_headers.insert(name.to_string(), s.to_string());
                    }
                }
            }
        }
    }
    let body_str = match body {
        None | Some(Value::Null) => None,
        Some(body_val) => Some(value_to_string(body_val)?),
    };

    if is_unsafe_method(method) {
        add_same_origin_headers(&mut all_headers, port);
        add_csrf_token(&mut all_headers, body_str.as_deref())?;
    }
    // Read after `add_csrf_token`, which may have installed the session
    // cookie the token belongs to.
    let cookies = COOKIES.with(|cell| cell.borrow().clone());

    let (status, response_headers, set_cookies, body_text) = raw_http_request(
        port,
        method,
        path,
        &all_headers,
        &cookies,
        body_str.as_deref(),
    )?;
    super::test_edges::observe_response(
        method,
        path,
        status,
        response_headers.get("location").map(String::as_str),
    );
    if body_text.len() >= LARGE_RESPONSE_BYTES {
        let note = format!(
            "{} {} answered {}",
            method,
            path,
            crate::debug::heap::format_bytes(body_text.len() as u64)
        );
        LARGE_RESPONSES.with(|cell| cell.borrow_mut().push(note));
    }

    // Update the thread-local cookie jar with any Set-Cookie values so the
    // next request carries them (session continuity across get/post calls).
    for raw in &set_cookies {
        let kv = raw.split(';').next().unwrap_or(raw).trim();
        if let Some((name, value)) = kv.split_once('=') {
            set_cookie_inner(name.trim().to_string(), value.trim().to_string());
        }
    }

    // Logout convention: hitting any path ending in "/logout" that returns
    // success or redirect should tear down the client's session state.
    // Soli controllers typically delete the user from the session but don't
    // send a clearing cookie, so the cookie jar alone can't tell us whether
    // the user is still signed in. Pattern-matching the path keeps the
    // test DSL's `signed_in()` honest across `logout()` helper and raw
    // `post("/logout")` calls.
    if (200..400).contains(&status) {
        let path_only = path.split('?').next().unwrap_or(path);
        if path_only == "/logout" || path_only.ends_with("/logout") {
            clear_cookies_inner();
            super::session_helpers::clear_test_user_public();
        }
    }

    let mut server_error: Option<String> = None;

    // E2E render introspection: the test server ships the rendered view path
    // and locals (base64-encoded JSON) back as `x-soli-test-*` headers. Decode
    // them into the assigns()/view_path()/render_template() thread-locals and
    // strip them so they never surface in res_headers(). Absent headers
    // (redirect / JSON response) leave view_path = None, so render_template()
    // reports false for this request.
    let mut test_view_path: Option<String> = None;
    let mut test_assigns_json: Option<String> = None;
    // AQL query instrumentation (dev/test-runner server): surfaced on the
    // response as `query_count` + `n_plus_one` for assert_query_count /
    // assert_no_n_plus_one. Stripped from the header hash so they don't leak
    // into res_headers().
    let mut performance = None;
    let mut test_query_count: Option<i64> = None;
    let mut test_n1: Option<Value> = None;
    let mut test_ungrouped: Option<Value> = None;

    let mut header_pairs: HashPairs = HashPairs::default();
    for (name, value) in response_headers {
        if name.eq_ignore_ascii_case("x-soli-test-view-path") {
            test_view_path = Some(value);
            continue;
        }
        if name.eq_ignore_ascii_case("x-soli-test-assigns") {
            test_assigns_json = base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                value.as_bytes(),
            )
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
            continue;
        }
        if name.eq_ignore_ascii_case(super::test_server::SERVER_ERROR_HEADER) {
            server_error = base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                value.as_bytes(),
            )
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
            continue;
        }
        if name.eq_ignore_ascii_case("x-soli-test-assigns-partial") {
            // Internal marker (locals were too large to ship in full); not
            // surfaced to user tests. Strip it.
            continue;
        }
        if name.eq_ignore_ascii_case("x-soli-test-performance") {
            performance = Some(value);
            continue;
        }
        if name.eq_ignore_ascii_case("x-soli-test-query-count") {
            test_query_count = value.parse::<i64>().ok();
            continue;
        }
        if name.eq_ignore_ascii_case("x-soli-test-n1") {
            test_n1 = base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                value.as_bytes(),
            )
            .ok()
            .and_then(|bytes| {
                let s = std::str::from_utf8(&bytes).ok()?;
                crate::interpreter::value::parse_json(s).ok()
            });
            continue;
        }
        if name.eq_ignore_ascii_case("x-soli-test-ungrouped") {
            test_ungrouped = base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                value.as_bytes(),
            )
            .ok()
            .and_then(|bytes| {
                let s = std::str::from_utf8(&bytes).ok()?;
                crate::interpreter::value::parse_json(s).ok()
            });
            continue;
        }
        header_pairs.insert(HashKey::String(name.into()), Value::String(value.into()));
    }
    // `set-cookie` is always an Array of strings, one per `Set-Cookie` line,
    // as on an `HTTP.get` response (also under the Title-Case alias).
    if !set_cookies.is_empty() {
        let cookies: Vec<Value> = set_cookies
            .iter()
            .map(|c| Value::String(c.clone().into()))
            .collect();
        for name in ["set-cookie", "Set-Cookie"] {
            header_pairs.insert(
                HashKey::String(name.into()),
                Value::Array(Rc::new(RefCell::new(cookies.clone()))),
            );
        }
    }
    super::assigns_helpers::set_last_render(test_view_path, test_assigns_json);

    let mut response_hash: HashPairs = HashPairs::default();
    response_hash.insert(HashKey::String("status".into()), Value::Int(status as i64));
    response_hash.insert(
        HashKey::String("headers".into()),
        Value::Hash(Rc::new(RefCell::new(header_pairs))),
    );
    response_hash.insert(HashKey::String("body".into()), Value::String(body_text));
    response_hash.insert(
        HashKey::String("url".into()),
        Value::String(full_url.into()),
    );
    response_hash.insert(
        HashKey::String("method".into()),
        Value::String(method.to_string().into()),
    );
    // Query instrumentation from a dev/test-runner server. `query_count` is
    // always present when the server tagged the response; `n_plus_one` is an
    // array of {query, count} for every AQL template that fired >= 2x in the
    // request (empty when clean). assert_query_count / assert_no_n_plus_one
    // read these keys.
    if let Some(count) = test_query_count {
        response_hash.insert(HashKey::String("query_count".into()), Value::Int(count));
        response_hash.insert(
            HashKey::String("n_plus_one".into()),
            test_n1.unwrap_or_else(|| Value::Array(Rc::new(RefCell::new(Vec::new())))),
        );
        // `ungrouped_reads` is the coalescing counterpart: reads that each cost
        // a round-trip outside any `grouped` block (empty when clean). Read by
        // assert_no_ungrouped_reads.
        response_hash.insert(
            HashKey::String("ungrouped_reads".into()),
            test_ungrouped.unwrap_or_else(|| Value::Array(Rc::new(RefCell::new(Vec::new())))),
        );
    }

    let performance_check = performance
        .as_deref()
        .map(|header| crate::performance::receive(header, &mut response_hash));
    let response = Value::Hash(Rc::new(RefCell::new(response_hash)));

    // The application raised and nothing in it answered for the error. Under
    // `--strict` that fails the test here, at the request, unless it called
    // `allow_server_errors()`: a spec that only reads the body, or that a
    // response came back, passed over it.
    if let Some(error) = server_error {
        let error = format!("{method} {path}: {error}");
        if super::test_progress::strict() && status < 500 {
            return Err(error);
        }
        if super::test_progress::strict() && !SERVER_ERRORS_ALLOWED.with(|cell| cell.get()) {
            return Err(format!(
                "the application answered 500 to {error}\n(--strict: call allow_server_errors() \
first when the test expects it)"
            ));
        }
        SERVER_ERRORS.with(|cell| cell.borrow_mut().push(error));
    }

    // `--fail-on-n1`: fail the spec here if this request triggered an N+1,
    // reusing the exact detection + message behind `assert_no_n_plus_one`. An
    // uninstrumented response (`n_plus_one_of` errors) is treated as clean so
    // the guard never fails spuriously on non-request assertions.
    if fail_on_n1_enabled() {
        if let Ok(groups) = super::assertions::n_plus_one_of(&response) {
            if !groups.is_empty() {
                return Err(super::assertions::n_plus_one_failure_message(&groups));
            }
        }
    }

    if let Some(check) = performance_check {
        check?;
    }
    Ok(response)
}

/// Methods the server's CSRF barriers look at.
fn is_unsafe_method(method: &str) -> bool {
    !matches!(
        method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "OPTIONS"
    )
}

/// The key of `name` in `headers`, compared case-insensitively.
fn header_key(headers: &HashMap<String, String>, name: &str) -> Option<String> {
    headers
        .keys()
        .find(|k| k.eq_ignore_ascii_case(name))
        .cloned()
}

/// Behave like a same-origin browser: a state-changing request carries an
/// `Origin` naming the test server, so the server's Origin/Referer gate sees
/// what a page it served would send. Without it, every `post`/`patch`/`delete`
/// made after `login()` was refused — "missing both Origin and Referer on
/// cookie-bearing request" (#676).
///
/// A spec still drives the gate by hand: an `Origin` or `Referer` it passes is
/// sent as given (so a foreign origin is refused as it should be), and an
/// `Origin` set to `""` sends the request with neither header.
fn add_same_origin_headers(headers: &mut HashMap<String, String>, port: u16) {
    if let Some(key) = header_key(headers, "origin") {
        if headers.get(&key).is_some_and(|v| v.trim().is_empty()) {
            headers.remove(&key);
        }
        return;
    }
    if header_key(headers, "referer").is_some() {
        return;
    }
    headers.insert("Origin".to_string(), format!("http://127.0.0.1:{}", port));
}

fn is_form_content_type(content_type: &str) -> bool {
    let content_type = content_type.trim().to_ascii_lowercase();
    content_type.starts_with("application/x-www-form-urlencoded")
        || content_type.starts_with("multipart/form-data")
}

/// A form post (urlencoded or multipart) carries the session's CSRF token as
/// `X-CSRF-Token`, the way a page rendered with `csrf_meta_tag()` would — so a
/// suite runs under `SOLI_CSRF_TOKENS=require`. JSON bodies are never
/// token-gated and get nothing.
///
/// A token the spec supplies itself — the header, or a `_csrf_token` field in
/// the body — is left alone, and `X-CSRF-Token` set to `""` sends the form with
/// no token at all, to test the refusal.
fn add_csrf_token(headers: &mut HashMap<String, String>, body: Option<&str>) -> Result<(), String> {
    if let Some(key) = header_key(headers, "x-csrf-token") {
        if headers.get(&key).is_some_and(|v| v.trim().is_empty()) {
            headers.remove(&key);
        }
        return Ok(());
    }
    let is_form = header_key(headers, "content-type")
        .and_then(|key| headers.get(&key))
        .is_some_and(|ct| is_form_content_type(ct));
    if !is_form || body.is_some_and(|b| b.contains("_csrf_token")) {
        return Ok(());
    }
    if let Some(reply) = test_session_call(serde_json::Map::new(), true)? {
        if let Some(token) = reply.csrf_token {
            headers.insert("X-CSRF-Token".to_string(), token);
        }
    }
    Ok(())
}

/// What a test server answered `/__soli/test/session`.
pub(crate) struct TestSessionReply {
    pub csrf_token: Option<String>,
}

/// Write `fields` into the test server's session store — the one requests
/// read — and point the jar's `session_id` cookie at that session.
///
/// `Ok(None)` when there is no test server this process spawned (a spec run
/// against no controllers, a unit test): the caller then writes locally.
pub(crate) fn test_session_call(
    fields: serde_json::Map<String, serde_json::Value>,
    csrf: bool,
) -> Result<Option<TestSessionReply>, String> {
    let (Some(port), Some(token)) = (
        get_test_server_port(),
        super::test_server::internal_runner_token(),
    ) else {
        return Ok(None);
    };
    let mut headers: HashMap<String, String> = HashMap::new();
    headers.insert("X-Soli-Test-Token".to_string(), token.to_string());
    headers.insert("Content-Type".to_string(), "application/json".to_string());
    let body = serde_json::json!({ "set": fields, "csrf": csrf }).to_string();
    let cookies = current_cookies();
    let (status, _headers, _set_cookies, text) = raw_http_request(
        port,
        "POST",
        "/__soli/test/session",
        &headers,
        &cookies,
        Some(&body),
    )?;
    if status != 200 {
        return Err(format!(
            "the test server refused the session write ({}): {}",
            status,
            text.trim()
        ));
    }
    let reply: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| format!("the test server's session reply is not JSON: {}", e))?;
    if let Some(cookie) = reply.get("cookie").and_then(|c| c.as_str()) {
        if !cookie.is_empty() {
            set_cookie_inner("session_id".to_string(), cookie.to_string());
        }
    }
    Ok(Some(TestSessionReply {
        csrf_token: reply
            .get("csrf_token")
            .and_then(|t| t.as_str())
            .map(str::to_string),
    }))
}

/// Read `args[index]` as a string, or raise.
///
/// The bounds check is the point: these helpers are registered variadic
/// (`arity: None`) so callers can tack on an options hash, which means nothing
/// upstream verifies the count — `patch()` with no arguments, or a template
/// naming one bare, used to index an empty slice and panic the process.
fn arg_string(args: &[Value], index: usize, context: &str) -> Result<String, String> {
    match args.get(index) {
        Some(Value::String(s)) => Ok(s.clone().to_string()),
        Some(_) => Err(format!("{} expects string argument", context)),
        None => Err(format!("{} is missing a required argument", context)),
    }
}

fn value_to_string(value: Value) -> Result<String, String> {
    match value {
        Value::String(s) => Ok(s.to_string()),
        Value::Int(n) => Ok(n.to_string()),
        Value::Float(f) => Ok(f.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Null => Ok("null".to_string()),
        Value::Hash(_) | Value::Array(_) => Ok(value_to_json(&value)),
        _ => Err(format!("Cannot convert {} to string", value.type_name())),
    }
}

fn value_to_json(value: &Value) -> String {
    crate::interpreter::value::stringify_to_string(value)
        .unwrap_or_else(|_| format!("\"{}\"", value))
}

#[allow(clippy::type_complexity)]
fn raw_http_request(
    port: u16,
    method: &str,
    path: &str,
    all_headers: &HashMap<String, String>,
    cookies: &str,
    body: Option<&str>,
) -> Result<(u16, HashMap<String, String>, Vec<String>, SoliStr), String> {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let addr = format!("127.0.0.1:{}", port);
    let stream =
        TcpStream::connect_timeout(&addr.parse().unwrap(), std::time::Duration::from_secs(5))
            .map_err(|e| format!("connect to test server failed: {}", e))?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .ok();
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(10)))
        .ok();
    let mut stream = stream;

    let mut req_headers = String::new();
    req_headers.push_str(&format!("{} {} HTTP/1.1\r\n", method, path));
    req_headers.push_str(&format!("Host: 127.0.0.1:{}\r\n", port));
    req_headers.push_str("Connection: close\r\n");
    req_headers.push_str("User-Agent: soli-test/1.0\r\n");

    let has_ct = all_headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("content-type"));
    if body.is_some() && !has_ct {
        req_headers.push_str("Content-Type: application/json\r\n");
    }
    for (name, value) in all_headers {
        req_headers.push_str(&format!("{}: {}\r\n", name, value));
    }
    if !cookies.is_empty() {
        req_headers.push_str(&format!("Cookie: {}\r\n", cookies));
    }
    let body_bytes = body.unwrap_or("");
    req_headers.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    req_headers.push_str("\r\n");

    stream
        .write_all(req_headers.as_bytes())
        .map_err(|e| format!("write headers failed: {}", e))?;
    if !body_bytes.is_empty() {
        stream
            .write_all(body_bytes.as_bytes())
            .map_err(|e| format!("write body failed: {}", e))?;
    }
    stream.flush().map_err(|e| format!("flush failed: {}", e))?;

    // UN DEPASSEMENT DU DELAI DE LECTURE N'EST PAS UNE LECTURE QUI ECHOUE.
    //
    // La socket porte un delai de 10s pour qu'un serveur muet ne pende pas le
    // worker. Quand il expire, le noyau rend `WouldBlock` — « Resource
    // temporarily unavailable », `os error 11` — et cette boucle l'annoncait
    // comme « read response failed », sans un mot sur le delai. Sur une machine
    // chargee, une reponse qui met onze secondes devenait donc un echec de
    // spec au message trompeur : on y a cherche des jours une machine a bout
    // de ressources.
    //
    // Le delai de socket redevient ce qu'il doit etre — un reveil, pas un
    // verdict — et c'est l'ECHEANCE GLOBALE qui tranche. Une reponse lente a
    // desormais le temps d'arriver ; une reponse qui n'arrive jamais echoue en
    // le disant.
    const RESPONSE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);
    let deadline = web_time::Instant::now() + RESPONSE_DEADLINE;
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 8192];
    // Once the headers are in, the buffer is sized to the announced body, so a
    // large one is read into a single allocation instead of doubling its way
    // up (a doubling holds the old and the new buffer at once).
    let mut sized = false;
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if !sized {
                    if let Some(total) = announced_response_size(&raw) {
                        raw.reserve_exact(total.saturating_sub(raw.len()));
                        sized = true;
                    }
                }
            }
            // Un signal interrompt la lecture sans rien dire du serveur.
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(ref e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if web_time::Instant::now() >= deadline {
                    return Err(format!(
                        "the test server did not answer {} {} in {}s — the request \
                         reached it, the response did not come back",
                        method,
                        path,
                        RESPONSE_DEADLINE.as_secs()
                    ));
                }
                continue;
            }
            Err(e) => return Err(format!("read response failed: {}", e)),
        }
    }

    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed response: no header terminator".to_string())?;
    let (head_bytes, rest) = raw.split_at(header_end + 4);
    let head =
        std::str::from_utf8(head_bytes).map_err(|e| format!("invalid response headers: {}", e))?;
    // One copy, straight into the string the spec reads: the body used to be
    // copied three times on its way there, so a 1.2 GB page cost 3.7 GB.
    let body_text = match std::str::from_utf8(rest) {
        Ok(text) => SoliStr::from(text),
        Err(_) => SoliStr::from(String::from_utf8_lossy(rest).as_ref()),
    };

    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or("missing status line")?;
    let mut status_parts = status_line.splitn(3, ' ');
    status_parts.next();
    let status_code: u16 = status_parts
        .next()
        .ok_or("missing status code")?
        .parse()
        .map_err(|e| format!("bad status code: {}", e))?;

    let mut response_headers: HashMap<String, String> = HashMap::new();
    let mut set_cookies: Vec<String> = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let value = v.trim();
            if key.eq_ignore_ascii_case("set-cookie") {
                // Surfaced by the caller as an Array, never joined: a
                // cookie's `Expires` attribute holds a comma.
                set_cookies.push(value.to_string());
                continue;
            }
            append_header(&mut response_headers, key, value);
            // Hyper lowercases response header names on the wire, but CRM
            // scaffolded tests directly read `response["headers"]["HX-Redirect"]`
            // (case-sensitive hash lookup). Publish a canonical Title-Case
            // alias so both forms work. e.g. `hx-redirect` → also stored
            // as `Hx-Redirect`, and — special-cased — `HX-Redirect` for the
            // `hx-*` family that HTMX docs canonicalize as uppercase prefix.
            let title = canonicalize_header_name(key);
            if title != key {
                append_header(&mut response_headers, &title, value);
            }
            if let Some(upper_alias) = uppercase_prefix_alias(key) {
                if upper_alias != key && upper_alias != title {
                    append_header(&mut response_headers, &upper_alias, value);
                }
            }
        }
    }
    Ok((status_code, response_headers, set_cookies, body_text))
}

/// The whole response's size, headers included, once `raw` holds the headers
/// and they announce a `Content-Length`; `None` before that, or for a body of
/// unknown length (read to the end of the stream).
fn announced_response_size(raw: &[u8]) -> Option<usize> {
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..header_end]).ok()?;
    let length = head.split("\r\n").find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())
            .flatten()
    })?;
    // A Content-Length is the server's claim, not a promise: never reserve
    // more than a gigabyte past what has arrived on its word alone.
    Some(header_end + 4 + length.min(1 << 30))
}

/// Record one header line: a header sent twice reads as both values joined
/// with `", "`, as `HTTP.get` and friends answer it.
fn append_header(headers: &mut HashMap<String, String>, name: &str, value: &str) {
    headers
        .entry(name.to_string())
        .and_modify(|joined| {
            joined.push_str(", ");
            joined.push_str(value);
        })
        .or_insert_with(|| value.to_string());
}

/// Convert an HTTP header name to canonical Title-Case form, e.g.
/// `hx-redirect` → `Hx-Redirect`, `content-type` → `Content-Type`.
fn canonicalize_header_name(name: &str) -> String {
    name.split('-')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(c) => {
                    c.to_ascii_uppercase().to_string() + &chars.as_str().to_ascii_lowercase()
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// For well-known uppercase-prefix families (HTMX uses `HX-*`, WebDAV uses
/// `DAV`, etc.), also expose the uppercase-prefix form so direct hash
/// lookups like `response["headers"]["HX-Redirect"]` hit.
fn uppercase_prefix_alias(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("hx-") {
        let mut out = String::from("HX-");
        out.push_str(&canonicalize_header_name(rest));
        return Some(out);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_response_is_sized_once_its_headers_announce_a_length() {
        let head = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\ncontent-length: 1000\r\n\r\n";
        let mut partial = head.to_vec();
        partial.extend_from_slice(b"<html>");
        assert_eq!(announced_response_size(&partial), Some(head.len() + 1000));
        assert_eq!(
            announced_response_size(b"HTTP/1.1 200 OK\r\nContent-Ty"),
            None,
            "headers not all in yet"
        );
        assert_eq!(
            announced_response_size(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nbody"),
            None,
            "a body read to the end of the stream"
        );
        let huge = b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999\r\n\r\n";
        assert_eq!(announced_response_size(huge), Some(huge.len() + (1 << 30)));
    }

    fn headers(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn only_state_changing_methods_are_unsafe() {
        for method in ["GET", "head", "OPTIONS"] {
            assert!(!is_unsafe_method(method), "{method}");
        }
        for method in ["POST", "put", "PATCH", "DELETE"] {
            assert!(is_unsafe_method(method), "{method}");
        }
    }

    /// A request with no Origin/Referer gets the test server's own origin —
    /// the authority `raw_http_request` puts in `Host`.
    #[test]
    fn same_origin_is_added_when_the_spec_sent_neither_header() {
        let mut h = headers(&[]);
        add_same_origin_headers(&mut h, 4321);
        assert_eq!(
            h.get("Origin").map(String::as_str),
            Some("http://127.0.0.1:4321")
        );
    }

    /// A spec's own Origin or Referer is sent untouched — that is how a
    /// cross-origin refusal is tested.
    #[test]
    fn a_spec_supplied_origin_or_referer_wins() {
        let mut h = headers(&[("origin", "https://evil.test")]);
        add_same_origin_headers(&mut h, 4321);
        assert_eq!(h.len(), 1);
        assert_eq!(
            h.get("origin").map(String::as_str),
            Some("https://evil.test")
        );

        let mut h = headers(&[("Referer", "https://evil.test/x")]);
        add_same_origin_headers(&mut h, 4321);
        assert!(header_key(&h, "origin").is_none());
    }

    /// `"Origin": ""` sends the request with neither header.
    #[test]
    fn an_empty_origin_opts_out() {
        let mut h = headers(&[("Origin", "")]);
        add_same_origin_headers(&mut h, 4321);
        assert!(h.is_empty());
    }

    #[test]
    fn csrf_token_is_left_to_the_spec_when_it_sends_one_or_opts_out() {
        let mut h = headers(&[
            ("X-CSRF-Token", "abc"),
            ("Content-Type", "application/x-www-form-urlencoded"),
        ]);
        add_csrf_token(&mut h, Some("a=1")).unwrap();
        assert_eq!(h.get("X-CSRF-Token").map(String::as_str), Some("abc"));

        let mut h = headers(&[
            ("x-csrf-token", " "),
            ("Content-Type", "application/x-www-form-urlencoded"),
        ]);
        add_csrf_token(&mut h, Some("a=1")).unwrap();
        assert!(header_key(&h, "x-csrf-token").is_none());
    }

    /// JSON is never token-gated, and with no test server there is no
    /// session to read a token from: nothing is added either way.
    #[test]
    fn csrf_token_is_not_added_to_json_or_without_a_test_server() {
        let mut h = headers(&[("Content-Type", "application/json")]);
        add_csrf_token(&mut h, Some("{}")).unwrap();
        assert!(header_key(&h, "x-csrf-token").is_none());

        let mut h = headers(&[("Content-Type", "multipart/form-data; boundary=x")]);
        add_csrf_token(&mut h, Some("--x--")).unwrap();
        assert!(header_key(&h, "x-csrf-token").is_none());
    }

    /// Setting a cookie a second time replaces it: the server keeps the
    /// first of duplicate cookies, so `locale=fr` then `locale=en` must send
    /// `en` alone.
    #[test]
    fn set_request_cookie_twice_sends_only_the_last_value() {
        let mut env = Environment::new();
        register_request_helpers(&mut env);
        let set = match env.get("set_request_cookie") {
            Some(Value::NativeFunction(f)) => f,
            other => panic!("expected set_request_cookie, got {other:?}"),
        };
        let call = |name: &str, value: &str| {
            (set.func)(&[Value::String(name.into()), Value::String(value.into())]).unwrap();
        };

        clear_cookies_inner();
        call("theme", "dark");
        call("locale", "fr");
        call("locale", "en");
        assert_eq!(current_cookies(), "theme=dark; locale=en");
        clear_cookies_inner();
    }

    #[test]
    fn form_content_types_are_recognised() {
        assert!(is_form_content_type("application/x-www-form-urlencoded"));
        assert!(is_form_content_type("Multipart/Form-Data; boundary=x"));
        assert!(!is_form_content_type("application/json"));
    }
}
