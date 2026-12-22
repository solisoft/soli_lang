//! Rails-style named route helpers (`*_path` and `*_url`).
//!
//! Routes registered via `resources()` (and `get/post/...` with an `as:` arg)
//! get tagged with a Rails-style name. At worker boot we walk those routes
//! and define one `<name>_path` and one `<name>_url` `NativeFunction` in the
//! worker's interpreter env.
//!
//! `*_url` resolves scheme + host from the per-request thread-local set in
//! `serve/mod.rs`, falling back to `SOLI_DEFAULT_URL_HOST` (and
//! `SOLI_DEFAULT_URL_SCHEME`, default `http`) for use outside a request.

use crate::interpreter::builtins::server::{get_routes, Route};
use crate::interpreter::environment::Environment;
use crate::interpreter::value::{HashKey, NativeFunction, Value};
use std::cell::RefCell;
use std::collections::HashMap;

#[derive(Clone)]
pub struct NamedRouteEntry {
    pub method: String,
    pub path_pattern: String,
}

thread_local! {
    static NAMED_ROUTES: RefCell<HashMap<String, NamedRouteEntry>> = RefCell::new(HashMap::new());
}

crate::request_local! {
    static CURRENT_REQUEST_HOST: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// True when at least one named route (`resources`, `name:`) is registered.
/// The serve path skips stashing scheme/host when nothing can call `*_url`.
#[inline]
pub fn any_named_routes() -> bool {
    NAMED_ROUTES.with(|n| !n.borrow().is_empty())
}

/// Set the (scheme, host) pair for the current request. Called by the server
/// just before dispatching to the action so `*_url` helpers can read it.
pub fn set_current_request_host(scheme: String, host: String) {
    CURRENT_REQUEST_HOST.with(|c| {
        *c.borrow_mut() = Some((scheme, host));
    });
}

/// Clear the per-request host (called after the response is built).
pub fn clear_current_request_host() {
    CURRENT_REQUEST_HOST.with(|c| {
        *c.borrow_mut() = None;
    });
}

fn get_current_request_host() -> Option<(String, String)> {
    soli_ctx::render_reads::note_request();
    CURRENT_REQUEST_HOST.with(|c| c.borrow().clone())
}

/// Public accessor for the per-request (scheme, host). Used by `redirect(:back)`
/// to validate that the Referer points at our own host before honoring it.
pub fn current_request_host() -> Option<(String, String)> {
    get_current_request_host()
}

/// Rebuild the named-route lookup table from the current ROUTES list.
/// Called from `RouteIndex::rebuild` so the name index stays in lock-step
/// with the route table on initial load and on hot reload.
pub fn rebuild_named_routes(routes: &[Route]) {
    NAMED_ROUTES.with(|n| {
        let mut map = n.borrow_mut();
        map.clear();
        for r in routes {
            if let Some(name) = &r.name {
                map.insert(
                    name.clone(),
                    NamedRouteEntry {
                        method: r.method.clone(),
                        path_pattern: r.path_pattern.clone(),
                    },
                );
            }
        }
    });
}

fn lookup(name: &str) -> Option<NamedRouteEntry> {
    NAMED_ROUTES.with(|n| n.borrow().get(name).cloned())
}

/// Read field `:id` (or another param name) off a Soli class instance.
///
/// `:id` falls back to `_key`: a SoliDB document has no `id` field, so a
/// record loaded by `find`/`all` carries only `_key` — only `create` sets
/// `id` — and `post_path(Post.find(k))` failed with "missing param :id".
fn read_instance_field(value: &Value, field: &str) -> Option<String> {
    if let Value::Instance(inst) = value {
        let inst = inst.borrow();
        let found = inst
            .get(field)
            .filter(|v| !matches!(v, Value::Null))
            .or_else(|| (field == "id").then(|| inst.get("_key")).flatten())
            .filter(|v| !matches!(v, Value::Null));
        if let Some(v) = found {
            return Some(value_to_path_segment(&v));
        }
    }
    None
}

/// Read a key off a Soli hash. Tries the bare param name; falls back to
/// the `:`-prefixed symbol form some users write, and `:id` to `_key` (a
/// SoliDB document read as a hash, or `to_h` of a loaded record).
fn read_hash_key(value: &Value, key: &str) -> Option<String> {
    if let Value::Hash(h) = value {
        let pairs = h.borrow();
        let lookup = |k: &str| {
            pairs
                .get(&HashKey::String(k.to_string().into()))
                .or_else(|| pairs.get(&HashKey::Symbol(k.to_string().into())))
                .filter(|v| !matches!(v, Value::Null))
                .cloned()
        };
        let found = lookup(key).or_else(|| (key == "id").then(|| lookup("_key")).flatten());
        if let Some(v) = found {
            return Some(value_to_path_segment(&v));
        }
    }
    None
}

/// Convert a value to its URL path segment representation, percent-encoded.
///
/// Route parameters routinely carry record ids and slugs that came from a
/// request, and they were interpolated raw: `post_path("../admin?x=1#y")`
/// returned that string unchanged, so a link pointed somewhere else on the same
/// origin and a `?` started a query string the route never meant to have.
/// Encoding each value as a single path segment makes the placeholder mean one
/// segment, which is what the pattern says.
fn value_to_path_segment(value: &Value) -> String {
    let raw = match value {
        Value::String(s) => s.clone().to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Decimal(d) => d.to_string(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    };
    urlencoding::encode(&raw).into_owned()
}

/// Split a pattern segment into its placeholders and literal text:
/// `:id` → one param, `photo.:fmt` → literal `photo.` then param `fmt`,
/// `:id.:fmt` → param, literal `.`, param.
fn segment_pieces(seg: &str) -> Vec<(bool, &str)> {
    if let Some((head, ext)) = super::server::split_format_segment(seg) {
        let mut pieces = match head.strip_prefix(':') {
            Some(name) => vec![(true, name), (false, ".")],
            None => vec![(false, &seg[..head.len() + 1])],
        };
        pieces.push((true, ext));
        return pieces;
    }
    match seg.strip_prefix(':') {
        Some(name) => vec![(true, name)],
        None => vec![(false, seg)],
    }
}

/// Extract `:param`-style placeholders from a path pattern in declaration order.
fn extract_param_names(pattern: &str) -> Vec<String> {
    pattern
        .split('/')
        .flat_map(segment_pieces)
        .filter(|(is_param, _)| *is_param)
        .map(|(_, name)| name.to_string())
        .collect()
}

/// Build the relative path for a named route by substituting params.
fn build_path_for_name(name: &str, args: &[Value]) -> Result<String, String> {
    let entry =
        lookup(name).ok_or_else(|| format!("{}: no route registered with this name", name))?;
    let param_names = extract_param_names(&entry.path_pattern);

    if param_names.is_empty() {
        // Static route — ignore any args silently to match Rails (`root_path()`).
        return Ok(entry.path_pattern);
    }

    // Resolve each :param in declaration order.
    let mut values: HashMap<String, String> = HashMap::new();

    // Strategy 1: single arg that is an Instance or Hash — pull every param off it.
    if args.len() == 1 {
        let arg = &args[0];
        let mut all_resolved = true;
        for p in &param_names {
            if let Some(v) = read_instance_field(arg, p).or_else(|| read_hash_key(arg, p)) {
                values.insert(p.clone(), v);
            } else {
                all_resolved = false;
                break;
            }
        }
        // Strategy 1b: single arg, single param, primitive — assign directly.
        if !all_resolved && param_names.len() == 1 && is_primitive(arg) {
            values.insert(param_names[0].clone(), value_to_path_segment(arg));
        } else if !all_resolved {
            // Fall through to per-param error below.
            values.clear();
        }
    } else {
        // Strategy 2: positional primitives in declaration order.
        if args.len() == param_names.len() {
            for (p, a) in param_names.iter().zip(args.iter()) {
                values.insert(p.clone(), value_to_path_segment(a));
            }
        }
    }

    // Substitute into the pattern.
    let mut out = String::with_capacity(entry.path_pattern.len() + 8);
    let mut first = true;
    for seg in entry.path_pattern.split('/') {
        if !first {
            out.push('/');
        }
        first = false;
        for (is_param, piece) in segment_pieces(seg) {
            if !is_param {
                out.push_str(piece);
                continue;
            }
            match values.get(piece) {
                Some(v) => out.push_str(v),
                None => {
                    return Err(format!(
                        "{}: missing param :{} (pattern: {})",
                        name, piece, entry.path_pattern
                    ));
                }
            }
        }
    }
    Ok(out)
}

fn is_primitive(value: &Value) -> bool {
    matches!(
        value,
        Value::String(_) | Value::Int(_) | Value::Float(_) | Value::Decimal(_) | Value::Bool(_)
    )
}

/// Build the absolute URL for a named route. Pulls scheme+host from the
/// current request, or from `SOLI_DEFAULT_URL_HOST` env if set.
fn build_url_for_name(name: &str, args: &[Value]) -> Result<String, String> {
    let path = build_path_for_name(name, args)?;
    let (scheme, host) = match get_current_request_host() {
        Some(pair) => pair,
        None => {
            let host = crate::platform::env::var("SOLI_DEFAULT_URL_HOST").map_err(|_| {
                format!(
                    "{}: cannot resolve host (no active request and SOLI_DEFAULT_URL_HOST not set)",
                    name
                )
            })?;
            let scheme = crate::platform::env::var("SOLI_DEFAULT_URL_SCHEME")
                .unwrap_or_else(|_| "http".to_string());
            (scheme, host)
        }
    };
    Ok(format!("{}://{}{}", scheme, host, path))
}

/// Iterate the current thread's routes and define a `<name>_path` and
/// `<name>_url` `NativeFunction` in `env` for each named route.
///
/// Idempotent: re-registering the same name overwrites the previous binding,
/// which is exactly what hot-reload wants.
pub fn register_named_route_helpers(env: &mut Environment) {
    let routes = get_routes();
    let mut seen = std::collections::HashSet::new();
    for r in &routes {
        let Some(base) = &r.name else { continue };
        if !seen.insert(base.clone()) {
            continue;
        }
        define_helpers_for(env, base);
    }
}

fn define_helpers_for(env: &mut Environment, base: &str) {
    let path_name = format!("{}_path", base);
    let url_name = format!("{}_url", base);
    let base_owned = base.to_string();
    let path_base = base_owned.clone();
    env.define(
        path_name.clone(),
        Value::NativeFunction(NativeFunction::new(path_name, None, move |args| {
            build_path_for_name(&path_base, args).map(|s| Value::String(s.into()))
        })),
    );
    let url_base = base_owned;
    env.define(
        url_name.clone(),
        Value::NativeFunction(NativeFunction::new(url_name, None, move |args| {
            build_url_for_name(&url_base, args).map(|s| Value::String(s.into()))
        })),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::value::HashPairs;
    use std::rc::Rc;
    use std::sync::Mutex;

    // Tests that read or write `SOLI_DEFAULT_URL_*` share the process's env
    // and must serialize against each other; otherwise one test's
    // remove_var races another's set_var.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// RAII guard that snapshots an env var on entry and restores it on
    /// drop, even if the test panics. Use together with `ENV_LOCK` to
    /// serialize tests that touch the same variable.
    struct EnvVarGuard {
        key: &'static str,
        prev: Option<String>,
    }

    impl EnvVarGuard {
        fn capture(key: &'static str) -> Self {
            Self {
                key,
                prev: crate::platform::env::var(key).ok(),
            }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn entry(method: &str, pattern: &str) -> NamedRouteEntry {
        NamedRouteEntry {
            method: method.to_string(),
            path_pattern: pattern.to_string(),
        }
    }

    fn install(routes: Vec<(&str, NamedRouteEntry)>) {
        NAMED_ROUTES.with(|n| {
            let mut map = n.borrow_mut();
            map.clear();
            for (k, v) in routes {
                map.insert(k.to_string(), v);
            }
        });
    }

    fn hash(pairs: Vec<(&str, Value)>) -> Value {
        let mut p = HashPairs::default();
        for (k, v) in pairs {
            p.insert(HashKey::String(k.to_string().into()), v);
        }
        Value::Hash(Rc::new(std::cell::RefCell::new(p)))
    }

    #[test]
    fn collection_path_takes_no_params() {
        install(vec![("posts", entry("GET", "/posts"))]);
        assert_eq!(build_path_for_name("posts", &[]).unwrap(), "/posts");
        // Static routes ignore extra args (Rails behavior).
        assert_eq!(
            build_path_for_name("posts", &[Value::Int(99)]).unwrap(),
            "/posts"
        );
    }

    #[test]
    fn member_path_with_primitive_int() {
        install(vec![("post", entry("GET", "/posts/:id"))]);
        assert_eq!(
            build_path_for_name("post", &[Value::Int(42)]).unwrap(),
            "/posts/42"
        );
    }

    #[test]
    fn format_segments_take_their_extension_as_a_param() {
        install(vec![
            ("cover", entry("GET", "/posts/:id/cover.:fmt")),
            ("file", entry("GET", "/files/:name.:fmt")),
        ]);
        assert_eq!(
            build_path_for_name("cover", &[Value::Int(3), Value::String("webp".into())]).unwrap(),
            "/posts/3/cover.webp"
        );
        assert_eq!(
            build_path_for_name(
                "file",
                &[Value::String("a".into()), Value::String("pdf".into())]
            )
            .unwrap(),
            "/files/a.pdf"
        );
    }

    #[test]
    fn member_path_with_string_id() {
        install(vec![("post", entry("GET", "/posts/:id"))]);
        assert_eq!(
            build_path_for_name("post", &[Value::String("abc-123".into())]).unwrap(),
            "/posts/abc-123"
        );
    }

    #[test]
    fn member_path_falls_back_to_key_for_a_loaded_document() {
        use crate::interpreter::value::{Class, Instance};
        install(vec![("post", entry("GET", "/posts/:id"))]);
        // What `Post.find(k)` returns from SoliDB: `_key`, no `id`.
        let mut loaded = Instance::new(Rc::new(Class::default()));
        loaded.set("_key", Value::String("k-1".into()));
        loaded.set("title", Value::String("t".into()));
        let loaded = Value::Instance(Rc::new(std::cell::RefCell::new(loaded)));
        assert_eq!(
            build_path_for_name("post", &[loaded]).unwrap(),
            "/posts/k-1"
        );
        let doc = hash(vec![("_key", Value::String("k-2".into()))]);
        assert_eq!(build_path_for_name("post", &[doc]).unwrap(), "/posts/k-2");
        // A real `id` wins over `_key`; a null one does not.
        let both = hash(vec![
            ("id", Value::Int(7)),
            ("_key", Value::String("k-3".into())),
        ]);
        assert_eq!(build_path_for_name("post", &[both]).unwrap(), "/posts/7");
        let null_id = hash(vec![
            ("id", Value::Null),
            ("_key", Value::String("k-4".into())),
        ]);
        assert_eq!(
            build_path_for_name("post", &[null_id]).unwrap(),
            "/posts/k-4"
        );
    }

    #[test]
    fn member_path_with_hash() {
        install(vec![("post", entry("GET", "/posts/:id"))]);
        let h = hash(vec![("id", Value::Int(7))]);
        assert_eq!(build_path_for_name("post", &[h]).unwrap(), "/posts/7");
    }

    #[test]
    fn edit_member_path() {
        install(vec![("edit_post", entry("GET", "/posts/:id/edit"))]);
        assert_eq!(
            build_path_for_name("edit_post", &[Value::Int(3)]).unwrap(),
            "/posts/3/edit"
        );
    }

    #[test]
    fn missing_param_is_a_clear_error() {
        install(vec![("post", entry("GET", "/posts/:id"))]);
        let err = build_path_for_name("post", &[]).unwrap_err();
        assert!(err.contains("missing param :id"), "got: {}", err);
    }

    #[test]
    fn unknown_helper_name_is_a_clear_error() {
        install(vec![]);
        let err = build_path_for_name("ghost", &[]).unwrap_err();
        assert!(err.contains("no route registered"), "got: {}", err);
    }

    #[test]
    fn nested_route_with_hash_resolves_both_params() {
        install(vec![(
            "post_comment",
            entry("GET", "/posts/:post_id/comments/:id"),
        )]);
        let h = hash(vec![("post_id", Value::Int(5)), ("id", Value::Int(9))]);
        assert_eq!(
            build_path_for_name("post_comment", &[h]).unwrap(),
            "/posts/5/comments/9"
        );
    }

    #[test]
    fn nested_route_with_positional_primitives() {
        install(vec![(
            "post_comment",
            entry("GET", "/posts/:post_id/comments/:id"),
        )]);
        assert_eq!(
            build_path_for_name("post_comment", &[Value::Int(5), Value::Int(9)]).unwrap(),
            "/posts/5/comments/9"
        );
    }

    #[test]
    fn url_uses_request_host_when_set() {
        install(vec![("post", entry("GET", "/posts/:id"))]);
        set_current_request_host("https".to_string(), "example.com".to_string());
        assert_eq!(
            build_url_for_name("post", &[Value::Int(42)]).unwrap(),
            "https://example.com/posts/42"
        );
        clear_current_request_host();
    }

    #[test]
    fn url_falls_back_to_env_default_host() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _g_host = EnvVarGuard::capture("SOLI_DEFAULT_URL_HOST");
        let _g_scheme = EnvVarGuard::capture("SOLI_DEFAULT_URL_SCHEME");

        install(vec![("posts", entry("GET", "/posts"))]);
        clear_current_request_host();
        std::env::set_var("SOLI_DEFAULT_URL_HOST", "default.test");
        std::env::remove_var("SOLI_DEFAULT_URL_SCHEME");

        assert_eq!(
            build_url_for_name("posts", &[]).unwrap(),
            "http://default.test/posts"
        );
    }

    #[test]
    fn url_uses_env_default_scheme_when_set() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _g_host = EnvVarGuard::capture("SOLI_DEFAULT_URL_HOST");
        let _g_scheme = EnvVarGuard::capture("SOLI_DEFAULT_URL_SCHEME");

        install(vec![("posts", entry("GET", "/posts"))]);
        clear_current_request_host();
        std::env::set_var("SOLI_DEFAULT_URL_HOST", "default.test");
        std::env::set_var("SOLI_DEFAULT_URL_SCHEME", "https");

        assert_eq!(
            build_url_for_name("posts", &[]).unwrap(),
            "https://default.test/posts"
        );
    }

    #[test]
    fn duplicate_name_registration_last_wins() {
        // Two routes claim the same name. `rebuild_named_routes` walks the
        // route list in order and `map.insert` overwrites, so the LAST
        // route registered with a given name owns the helper's pattern.
        // This is the contract documented in `www/docs/routing.md` — if a
        // user defines `name: "about"` twice, only the later one resolves.
        let routes = vec![
            Route {
                method: "GET".to_string(),
                path_pattern: "/about".to_string(),
                handler_name: "pages#about".to_string(),
                name: Some("about".to_string()),
                middleware: vec![],
                middleware_names: vec![],
                openapi: None,
            },
            Route {
                method: "GET".to_string(),
                path_pattern: "/about-us".to_string(),
                handler_name: "pages#about_us".to_string(),
                name: Some("about".to_string()),
                middleware: vec![],
                middleware_names: vec![],
                openapi: None,
            },
        ];
        rebuild_named_routes(&routes);
        assert_eq!(build_path_for_name("about", &[]).unwrap(), "/about-us");
    }

    #[test]
    fn rebuild_clears_routes_removed_by_hot_reload() {
        // Hot reload re-runs `rebuild_named_routes` with a smaller list.
        // The named-route lookup must drop stale entries — otherwise
        // `<name>_path` would resolve to a route that no longer exists.
        let routes = vec![Route {
            method: "GET".to_string(),
            path_pattern: "/old".to_string(),
            handler_name: "pages#old".to_string(),
            name: Some("old".to_string()),
            middleware: vec![],
            middleware_names: vec![],
            openapi: None,
        }];
        rebuild_named_routes(&routes);
        assert_eq!(build_path_for_name("old", &[]).unwrap(), "/old");

        rebuild_named_routes(&[]);
        let err = build_path_for_name("old", &[]).unwrap_err();
        assert!(err.contains("no route registered"), "got: {}", err);
    }

    #[test]
    fn url_errors_when_no_host_available() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _g_host = EnvVarGuard::capture("SOLI_DEFAULT_URL_HOST");

        install(vec![("posts", entry("GET", "/posts"))]);
        clear_current_request_host();
        std::env::remove_var("SOLI_DEFAULT_URL_HOST");

        let err = build_url_for_name("posts", &[]).unwrap_err();
        assert!(err.contains("cannot resolve host"), "got: {}", err);
    }
}

#[cfg(test)]
mod segment_encoding_tests {
    use super::*;

    /// A route parameter is one path segment. Interpolated raw, an id from a
    /// request could add segments, a query string or a fragment.
    #[test]
    fn traversal_and_query_characters_are_encoded() {
        assert_eq!(
            value_to_path_segment(&Value::String("../admin?x=1#y".into())),
            "..%2Fadmin%3Fx%3D1%23y"
        );
        assert_eq!(value_to_path_segment(&Value::String("a b".into())), "a%20b");
    }

    /// Ordinary ids and slugs are unchanged, so existing links keep working.
    #[test]
    fn ordinary_values_are_unchanged() {
        assert_eq!(value_to_path_segment(&Value::Int(42)), "42");
        assert_eq!(
            value_to_path_segment(&Value::String("hello-world".into())),
            "hello-world"
        );
        assert_eq!(
            value_to_path_segment(&Value::String("019329ab-7c4d-7e00".into())),
            "019329ab-7c4d-7e00"
        );
    }
}
