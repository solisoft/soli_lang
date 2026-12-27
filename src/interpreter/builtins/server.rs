//! HTTP server built-in functions.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;

use crate::interpreter::environment::Environment;
use crate::interpreter::value::{
    stringify_to_string, HashKey, HashPairs, NativeFunction, SoliStr, Value,
};

/// Coerce a WebSocket message argument to a transport string.
/// Strings pass through unchanged; anything else is JSON-serialized. This lets
/// handlers call `ws_send(id, { ... })` / `ws_broadcast({ ... })` without
/// manually stringifying.
fn ws_message_to_string(value: &Value, fn_name: &str) -> Result<String, String> {
    match value {
        Value::String(s) => Ok(s.clone().to_string()),
        other if soli_bytes::contents(other).is_some() => Err(format!(
            "{fn_name}() sends text; Channel.send() and a handler's \"send\" take a Bytes"
        )),
        other => stringify_to_string(other)
            .map_err(|e| format!("{}() could not serialize payload to JSON: {}", fn_name, e)),
    }
}
use bytes::Bytes;
use soli_stdlib::bytes as soli_bytes;

/// An OpenAPI document declared in `config/routes.sl` with
/// `openapi(name, options, block)`. Every route registered inside the block
/// carries it, which is how it reaches the workers with the route table and
/// how the generator knows which routes a document holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenApiDoc {
    /// The URL segment: `/openapi/<name>.json`, `/openapi/<name>`.
    pub name: String,
    pub title: String,
    pub version: String,
    pub description: Option<String>,
    /// Served in production without `SOLI_OPENAPI` (`{"public": true}`).
    pub public: bool,
    /// The top-level `servers` array (`{"servers": …}`); empty leaves the
    /// key out of the document.
    pub servers: Vec<OpenApiServer>,
}

/// One entry of an OpenAPI document's `servers` array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenApiServer {
    pub url: String,
    pub description: Option<String>,
}

/// A registered route with its handler.
/// For worker threads, we use a separate struct without middleware Values.
#[derive(Clone)]
pub struct Route {
    pub method: String,
    pub path_pattern: String,
    pub handler_name: String, // Store function name instead of Value
    /// Rails-style name (e.g. "post" for /posts/:id show, "posts" for index).
    /// `None` for unnamed routes. Used to generate `*_path` / `*_url` helpers.
    pub name: Option<String>,
    pub middleware: Vec<Value>,
    pub middleware_names: Vec<String>,
    /// The `openapi(...)` document the route was declared in, if any.
    pub openapi: Option<std::sync::Arc<OpenApiDoc>>,
}

/// A worker-safe route struct without middleware Values.
/// Used to pass routes to worker threads.
#[derive(Clone)]
pub struct WorkerRoute {
    pub method: String,
    pub path_pattern: String,
    pub handler_name: String,
    pub name: Option<String>,
    pub middleware_names: Vec<String>,
    pub openapi: Option<std::sync::Arc<OpenApiDoc>>,
}

// Route registry stored in thread-local storage.
// Routes contain handler names that are looked up in each worker's interpreter.
//
// Left as a plain thread-local rather than moved behind `serve::tenant`, on
// purpose. `Route` holds `Vec<Value>` for its middleware, and `Value` is
// `Rc`-based, so this can never live in the process-wide tenant registry — it
// would have to become a `TenantLocal`. Under the pinning rule that worker
// threads serve one application for their whole life, a thread-local *is* per
// application, and keying it would add a hash lookup to the route index on
// every request for no behavioural gain.
//
// What that rule does not cover is boot: a host that mounted two applications
// from one thread would have the second overwrite the first here. It is
// harmless today — the boot interpreter populates this, the worker routes are
// extracted from it immediately, and the interpreter is dropped — but a host
// that mounts tenants concurrently has to either keep mounting serialised or
// make this a `TenantLocal` then.
thread_local! {
    pub static ROUTES: RefCell<Vec<Route>> = const { RefCell::new(Vec::new()) };
    // Method-indexed route cache for O(1) method lookup + O(m) route search
    // where m = routes for that method, instead of O(n) for all routes
    static ROUTE_INDEX: RefCell<RouteIndex> = RefCell::new(RouteIndex::new());
    // Bumped whenever this thread's route table or its index changes, so a
    // cache keyed by route position (the usage recorder's) knows when the
    // positions it saw mean something else.
    static ROUTES_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn bump_routes_generation() {
    ROUTES_GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
}

/// Changes whenever this thread's route table does: a position returned by
/// [`find_route`] names the same route for as long as this stays the same.
pub fn routes_generation() -> u64 {
    ROUTES_GENERATION.with(|g| g.get())
}

/// `GET /posts/:id`: the method and the pattern of the route at `index`, as
/// [`find_route`] returned it.
pub fn route_label(index: usize) -> Option<String> {
    ROUTES.with(|routes| {
        routes
            .borrow()
            .get(index)
            .map(|route| format!("{} {}", route.method, route.path_pattern))
    })
}

/// What [`find_route`] hands back: the handler name, the route's own
/// middleware, the captured params, and the route's position in the table.
pub type FoundRoute = (String, Vec<Value>, HashMap<String, String>, usize);

/// Method-indexed route cache for faster lookups.
/// Groups routes by HTTP method and provides fast exact-match lookup.
#[derive(Clone, Default)]
pub struct RouteIndex {
    /// Dynamic (`:param` / `*splat`) routes grouped by HTTP method.
    /// Only the pattern-matching fallback uses this. Exact routes are
    /// deliberately excluded: any static path is resolved by `exact_matches`,
    /// so re-testing static routes here would be wasted `match_path` calls
    /// (each allocating part vectors only to fail on a literal mismatch).
    dynamic_by_method: HashMap<String, Vec<usize>>, // method -> indices into ROUTES
    /// Exact path matches for fast lookup: method -> (path -> route index).
    /// Two-level HashMap avoids format!("{}:{}", method, path) allocation per request.
    exact_matches: HashMap<String, HashMap<String, usize>>,
    /// Version counter to detect stale index
    version: u64,
}

impl RouteIndex {
    fn new() -> Self {
        Self::default()
    }

    /// Rebuild the index from the current routes.
    fn rebuild(&mut self, routes: &[Route]) {
        self.dynamic_by_method.clear();
        self.exact_matches.clear();

        for (idx, route) in routes.iter().enumerate() {
            let is_dynamic = route.path_pattern.contains(':') || route.path_pattern.contains('*');
            if is_dynamic {
                // Only dynamic routes need the pattern-matching fallback.
                self.dynamic_by_method
                    .entry(route.method.clone())
                    .or_default()
                    .push(idx);
            } else {
                // Static route: O(1) exact lookup, no pattern matching needed.
                self.exact_matches
                    .entry(route.method.clone())
                    .or_default()
                    .insert(route.path_pattern.clone(), idx);
            }
        }

        self.version += 1;

        // Keep the named-route lookup table in lock-step with the route table
        // so `*_path` / `*_url` helpers always see the latest patterns
        // (including after hot-reload).
        crate::interpreter::builtins::named_routes::rebuild_named_routes(routes);
    }
}

/// Clear all registered routes (useful for testing or restarting).
pub fn clear_routes() {
    bump_routes_generation();
    ROUTES.with(|routes| routes.borrow_mut().clear());
    ROUTE_INDEX.with(|index| *index.borrow_mut() = RouteIndex::new());
}

/// Take all routes (consumes and returns them), leaving empty routes.
/// Used for hot reload to save routes before reloading.
pub fn take_routes() -> Vec<Route> {
    bump_routes_generation();
    ROUTES.with(|routes| {
        let mut r = routes.borrow_mut();
        std::mem::take(&mut *r)
    })
}

/// Restore routes from a previous state (after failed reload).
pub fn restore_routes(routes: Vec<Route>) {
    bump_routes_generation();
    ROUTES.with(|r| *r.borrow_mut() = routes);
    ROUTE_INDEX.with(|index| *index.borrow_mut() = RouteIndex::new());
}

/// Register a route with a handler name.
/// Used by the MVC framework to register derived routes.
pub fn register_route_with_handler(method: &str, path: &str, handler_name: String) {
    register_route(method, path, handler_name, None, Vec::new(), Vec::new());
}

/// Register a route with a handler and scoped middleware.
pub fn register_route_with_middleware(
    method: &str,
    path: &str,
    handler_name: String,
    middleware: Vec<Value>,
    middleware_names: Vec<String>,
) {
    register_route(
        method,
        path,
        handler_name,
        None,
        middleware,
        middleware_names,
    );
}

/// Register a route with a handler, scoped middleware, and a Rails-style name.
/// The name is what powers the auto-generated `<name>_path` / `<name>_url` helpers
/// each worker registers from its `WorkerRoute` table at boot.
pub fn register_route_with_name(
    method: &str,
    path: &str,
    handler_name: String,
    name: Option<String>,
    middleware: Vec<Value>,
    middleware_names: Vec<String>,
) {
    register_route(
        method,
        path,
        handler_name,
        name,
        middleware,
        middleware_names,
    );
}

/// Get all registered routes.
pub fn get_routes() -> Vec<Route> {
    ROUTES.with(|routes| routes.borrow().clone())
}

/// Rebuild the route index from current routes.
/// Call this after modifying routes to enable fast lookups.
pub fn rebuild_route_index() {
    bump_routes_generation();
    ROUTES.with(|routes| {
        ROUTE_INDEX.with(|index| {
            index.borrow_mut().rebuild(&routes.borrow());
        });
    });
}

/// Find a matching route by method and path using the index.
/// Returns only the needed fields (handler_name, middleware, params, and the
/// route's position) to avoid cloning the entire Route struct (which includes
/// method and path_pattern we don't need).
pub fn find_route(method: &str, path: &str) -> Option<FoundRoute> {
    ROUTES.with(|routes| {
        ROUTE_INDEX.with(|index| {
            let routes = routes.borrow();
            let index = index.borrow();

            // Normalize path: remove trailing slash except for root
            let path_had_trailing_slash = path != "/" && path.ends_with('/');
            let normalized_path = if path_had_trailing_slash {
                &path[..path.len() - 1]
            } else {
                path
            };

            // Helper to try finding a route with given method maps
            let try_method = |routes: &Vec<Route>,
                              exact_map: Option<&std::collections::HashMap<String, usize>>,
                              pattern_indices: Option<&Vec<usize>>,
                              path: &str|
             -> Option<FoundRoute> {
                if let Some(result) = try_find_route(routes, exact_map, pattern_indices, path) {
                    return Some(result);
                }
                // If path had trailing slash, try original path as fallback
                if path != normalized_path {
                    if let Some(result) =
                        try_find_route(routes, exact_map, pattern_indices, normalized_path)
                    {
                        return Some(result);
                    }
                }
                None
            };

            // Get method-specific indices for requested method
            let method_exact_map = index.exact_matches.get(method);
            let method_pattern_indices = index.dynamic_by_method.get(method);

            // Try requested method first
            if let Some(result) = try_method(
                &routes,
                method_exact_map,
                method_pattern_indices,
                normalized_path,
            ) {
                return Some(result);
            }

            // For HEAD requests, fallback to GET if no HEAD route found (HTTP spec compliance)
            if method == "HEAD" {
                let get_exact_map = index.exact_matches.get("GET");
                let get_pattern_indices = index.dynamic_by_method.get("GET");
                if let Some(result) =
                    try_method(&routes, get_exact_map, get_pattern_indices, normalized_path)
                {
                    return Some(result);
                }
            }

            None
        })
    })
}

/// Helper function to try finding a route with exact and pattern matching.
fn try_find_route(
    routes: &[Route],
    exact_map: Option<&std::collections::HashMap<String, usize>>,
    pattern_indices: Option<&Vec<usize>>,
    path: &str,
) -> Option<FoundRoute> {
    // Fast path: nested HashMap lookup for exact matches
    if let Some(path_map) = exact_map {
        if let Some(&idx) = path_map.get(path) {
            if let Some(route) = routes.get(idx) {
                let middleware = resolve_middleware(route);
                return Some((route.handler_name.clone(), middleware, HashMap::new(), idx));
            }
        }
    }

    // Fall back to method-indexed search with pattern matching
    if let Some(indices) = pattern_indices {
        for &idx in indices {
            if let Some(route) = routes.get(idx) {
                if let Some(params) = match_path(&route.path_pattern, path) {
                    let middleware = resolve_middleware(route);
                    return Some((route.handler_name.clone(), middleware, params, idx));
                }
            }
        }
    }

    None
}

/// Resolve middleware for a route.
/// If the route has middleware Values (main thread), use them directly.
/// If empty but has names (worker thread), look up middleware by name.
fn resolve_middleware(route: &Route) -> Vec<Value> {
    if !route.middleware.is_empty() {
        return route.middleware.clone();
    }
    if route.middleware_names.is_empty() {
        return Vec::new();
    }
    // Worker thread: resolve middleware by name from the registry
    let mut middleware = Vec::new();
    for name in &route.middleware_names {
        if let Some(mw) = crate::serve::get_middleware_by_name(name) {
            middleware.push(mw.handler.clone());
        }
    }
    middleware
}

/// Expand a wildcard action pattern using matched path parameters.
///
/// Handles patterns like:
/// - "docs#*" with {path: "/routing"} → "docs#routing"
/// - "api#*" with {version: "/v1", action: "/users"} → "api#users"
/// - "controller#action" (no wildcard) → unchanged
///
/// Returns None if wildcard can't be expanded.
pub fn expand_wildcard_action(
    handler_name: &str,
    params: &HashMap<String, String>,
) -> Option<String> {
    let expanded = expand_wildcard_action_unchecked(handler_name, params)?;
    // The action of a `controller#*` route comes from the URL. A helper —
    // a `_`-prefixed method, which is not an action anywhere else — is not
    // reachable through it either.
    if handler_name.ends_with("#*") {
        let action = expanded.split_once('#').map_or("", |(_, action)| action);
        if action.split('/').any(|segment| segment.starts_with('_')) {
            return None;
        }
    }
    Some(expanded)
}

fn expand_wildcard_action_unchecked(
    handler_name: &str,
    params: &HashMap<String, String>,
) -> Option<String> {
    // Check if handler_name contains # (controller#action format)
    if let Some((controller, action)) = handler_name.split_once('#') {
        if action == "*" {
            // Try to expand from splat params
            // Look for common splat param names
            if let Some(splat) = params.get("splat") {
                let action_name = splat.trim_start_matches('/');
                if !action_name.is_empty() {
                    return Some(format!("{}#{}", controller, action_name));
                }
            }
            // Look for first splat param (any param starting with * in pattern becomes captured without *)
            for (key, value) in params.iter() {
                if key == "path"
                    || key == "filepath"
                    || key == "filename"
                    || key == "action"
                    || key == "resource"
                {
                    let action_name = value.trim_start_matches('/');
                    if !action_name.is_empty() {
                        return Some(format!("{}#{}", controller, action_name));
                    }
                }
            }
            // Look for any param that could be the action
            for value in params.values() {
                let action_name = value.trim_start_matches('/');
                if !action_name.is_empty() && !action_name.contains('/') {
                    // Prefer non-nested paths as action names
                    return Some(format!("{}#{}", controller, action_name));
                }
            }
            None
        } else {
            // No wildcard, return as-is
            Some(handler_name.to_string())
        }
    } else {
        // No controller#action format, check if it's just "*"
        if handler_name == "*" {
            for value in params.values() {
                let action_name = value.trim_start_matches('/');
                if !action_name.is_empty() {
                    return Some(action_name.to_string());
                }
            }
            None
        } else {
            Some(handler_name.to_string())
        }
    }
}

/// Convert routes to worker-safe routes (without middleware Values).
pub fn routes_to_worker_routes(routes: &[Route]) -> Vec<WorkerRoute> {
    routes
        .iter()
        .map(|r| WorkerRoute {
            method: r.method.clone(),
            path_pattern: r.path_pattern.clone(),
            handler_name: r.handler_name.clone(),
            name: r.name.clone(),
            middleware_names: r.middleware_names.clone(),
            openapi: r.openapi.clone(),
        })
        .collect()
}

/// Set worker routes in the current thread's storage (for worker threads).
pub fn set_worker_routes(routes: Vec<WorkerRoute>) {
    // Convert WorkerRoute back to Route.
    // Middleware Values are resolved by name at request time.
    let routes: Vec<Route> = routes
        .into_iter()
        .map(|r| Route {
            method: r.method,
            path_pattern: r.path_pattern,
            handler_name: r.handler_name,
            name: r.name,
            middleware: Vec::new(),
            middleware_names: r.middleware_names,
            openapi: r.openapi,
        })
        .collect();
    ROUTES.with(|r| *r.borrow_mut() = routes);
    rebuild_route_index();
}

/// Register a route.
fn register_route(
    method: &str,
    path: &str,
    handler_name: String,
    name: Option<String>,
    middleware: Vec<Value>,
    middleware_names: Vec<String>,
) {
    bump_routes_generation();
    ROUTES.with(|routes| {
        routes.borrow_mut().push(Route {
            method: method.to_string(),
            path_pattern: path.to_string(),
            handler_name,
            name,
            middleware,
            middleware_names,
            openapi: crate::interpreter::builtins::router::current_openapi_doc(),
        });
    });
}

/// A segment that ends in a format extension — `photo.:fmt` or `:id.:fmt` —
/// split into the part before the dot and the extension's param name.
pub(crate) fn split_format_segment(seg: &str) -> Option<(&str, &str)> {
    let (head, ext) = seg.rsplit_once(".:")?;
    (!head.is_empty() && !ext.is_empty()).then_some((head, ext))
}

/// Match one path segment against one non-splat pattern segment, inserting
/// any params it binds. `photo.:fmt` takes `photo.webp`; `:id.:fmt` splits at
/// the last dot, so `a.b.png` gives `id = a.b`, `fmt = png`. Neither takes a
/// segment with nothing after the dot.
fn match_segment(pat: &str, actual: &str, params: &mut HashMap<String, String>) -> bool {
    if let Some(format) = split_format_segment(pat) {
        return match_format_segment(format, actual, params);
    }
    if let Some(param_name) = pat.strip_prefix(':') {
        params.insert(param_name.to_string(), actual.to_string());
        return true;
    }
    pat == actual
}

fn match_format_segment(
    (head, ext_name): (&str, &str),
    actual: &str,
    params: &mut HashMap<String, String>,
) -> bool {
    let split = match head.strip_prefix(':') {
        Some(_) => actual.rsplit_once('.'),
        None => actual
            .strip_prefix(head)
            .and_then(|rest| rest.strip_prefix('.'))
            .map(|ext| (head, ext)),
    };
    let Some((value, ext)) = split else {
        return false;
    };
    if value.is_empty() || ext.is_empty() {
        return false;
    }
    if let Some(param_name) = head.strip_prefix(':') {
        params.insert(param_name.to_string(), value.to_string());
    }
    params.insert(ext_name.to_string(), ext.to_string());
    true
}

/// Match a path against a pattern and extract parameters.
/// Pattern format: "/users/:id" matches "/users/123" with params {"id": "123"}
/// Splat format: "/files/*path" matches "/files/a/b" with params {"path": "/a/b"}
/// Format segment: "/users/:id/photo.:fmt" matches "/users/1/photo.webp" with
/// params {"id": "1", "fmt": "webp"}
pub fn match_path(pattern: &str, path: &str) -> Option<HashMap<String, String>> {
    // Fast path: exact match (no params)
    if pattern == path {
        return Some(HashMap::new());
    }

    let pattern_parts: Vec<&str> = pattern.split('/').collect();
    let path_parts: Vec<&str> = path.split('/').collect();

    // Count splat segments in pattern
    let splat_count = pattern_parts.iter().filter(|p| p.starts_with('*')).count();

    // If splats exist, pattern can have fewer parts than path
    // Otherwise, parts must match exactly
    if splat_count == 0 && pattern_parts.len() != path_parts.len() {
        return None;
    }

    // With splats, pattern parts must be <= path parts
    if splat_count > 0 && pattern_parts.len() > path_parts.len() {
        return None;
    }

    let mut params = HashMap::new();

    // Find indices of splat segments in pattern
    let splat_indices: Vec<usize> = pattern_parts
        .iter()
        .enumerate()
        .filter(|(_, p)| p.starts_with('*'))
        .map(|(i, _)| i)
        .collect();

    if splat_indices.is_empty() {
        // No splats - exact part matching
        for (pat, actual) in pattern_parts.iter().zip(path_parts.iter()) {
            if !match_segment(pat, actual, &mut params) {
                return None;
            }
        }
    } else {
        // Has splats - handle multiple splats
        // All splats except the last consume exactly one segment
        // The last splat consumes all remaining segments (if there are no literals after it)
        let mut path_idx = 0;
        let last_splat_idx = *splat_indices.last().unwrap_or(&0);

        for (pat_idx, pat) in pattern_parts.iter().enumerate() {
            if pat.starts_with('*') {
                let param_name = pat.strip_prefix('*').unwrap();
                // Check if there are literal segments after this splat
                let has_literals_after = pattern_parts[pat_idx + 1..]
                    .iter()
                    .any(|p| !p.starts_with(':') && !p.starts_with('*'));

                if pat_idx == last_splat_idx && !has_literals_after {
                    // Last splat with no literals after - consume all remaining path parts
                    let remaining_parts = &path_parts[path_idx..];
                    let captured = remaining_parts.join("/");
                    let with_leading_slash = format!("/{}", captured);
                    params.insert(param_name.to_string(), with_leading_slash);
                    path_idx = path_parts.len();
                } else {
                    // Non-last splat or splat followed by literals - consume exactly one segment
                    if path_idx >= path_parts.len() {
                        return None;
                    }
                    let segment = path_parts[path_idx];
                    params.insert(param_name.to_string(), format!("/{}", segment));
                    path_idx += 1;
                }
            } else {
                // Non-splat segment
                if path_idx >= path_parts.len() {
                    return None;
                }
                if !match_segment(pat, path_parts[path_idx], &mut params) {
                    return None;
                }
                path_idx += 1;
            }
        }

        // Verify we consumed all path parts
        if path_idx != path_parts.len() {
            return None;
        }
    }

    Some(params)
}

#[cfg(test)]
mod match_path_tests {
    use super::*;

    #[test]
    fn test_exact_match() {
        assert_eq!(match_path("/users", "/users"), Some(HashMap::new()));
        assert_eq!(match_path("/api/v1", "/api/v1"), Some(HashMap::new()));
    }

    #[test]
    fn test_param_match() {
        let result = match_path("/users/:id", "/users/123");
        assert!(result.is_some());
        let params = result.unwrap();
        assert_eq!(params.get("id"), Some(&"123".to_string()));
    }

    #[test]
    fn test_multiple_params() {
        let result = match_path("/users/:user_id/posts/:post_id", "/users/456/posts/789");
        assert!(result.is_some());
        let params = result.unwrap();
        assert_eq!(params.get("user_id"), Some(&"456".to_string()));
        assert_eq!(params.get("post_id"), Some(&"789".to_string()));
    }

    #[test]
    fn test_splat_basic() {
        let result = match_path("/files/*path", "/files/a/b/c");
        assert!(result.is_some());
        let params = result.unwrap();
        assert_eq!(params.get("path"), Some(&"/a/b/c".to_string()));
    }

    #[test]
    fn test_splat_single_segment() {
        let result = match_path("/files/*path", "/files/document.pdf");
        assert!(result.is_some());
        let params = result.unwrap();
        assert_eq!(params.get("path"), Some(&"/document.pdf".to_string()));
    }

    #[test]
    fn test_splat_with_prefix() {
        let result = match_path("/api/*version/users", "/api/v1/users");
        assert!(result.is_some());
        let params = result.unwrap();
        assert_eq!(params.get("version"), Some(&"/v1".to_string()));
    }

    #[test]
    fn test_splat_combined_with_params() {
        let result = match_path("/users/:id/*action", "/users/123/edit/delete");
        assert!(result.is_some());
        let params = result.unwrap();
        assert_eq!(params.get("id"), Some(&"123".to_string()));
        assert_eq!(params.get("action"), Some(&"/edit/delete".to_string()));
    }

    #[test]
    fn test_multiple_splats() {
        let result = match_path("/api/*version/*resource", "/api/v1/users/list");
        assert!(result.is_some());
        let params = result.unwrap();
        assert_eq!(params.get("version"), Some(&"/v1".to_string()));
        assert_eq!(params.get("resource"), Some(&"/users/list".to_string()));
    }

    #[test]
    fn test_splat_no_match_different_prefix() {
        assert!(match_path("/files/*path", "/documents/a/b").is_none());
    }

    #[test]
    fn test_splat_at_root() {
        let result = match_path("/*splat", "/anything/here/goes");
        assert!(result.is_some());
        let params = result.unwrap();
        assert_eq!(
            params.get("splat"),
            Some(&"/anything/here/goes".to_string())
        );
    }

    #[test]
    fn test_param_no_match() {
        assert!(match_path("/users/:id", "/posts/123").is_none());
    }

    #[test]
    fn test_literal_no_match() {
        assert!(match_path("/users", "/admins").is_none());
    }

    #[test]
    fn test_empty_path() {
        assert_eq!(match_path("/", "/"), Some(HashMap::new()));
    }

    #[test]
    fn test_format_segment_after_literal() {
        let params = match_path("/users/:id/photo.:fmt", "/users/7/photo.webp").unwrap();
        assert_eq!(params.get("id"), Some(&"7".to_string()));
        assert_eq!(params.get("fmt"), Some(&"webp".to_string()));
        assert!(match_path("/users/:id/photo.:fmt", "/users/7/photo").is_none());
        assert!(match_path("/users/:id/photo.:fmt", "/users/7/photo.").is_none());
        assert!(match_path("/users/:id/photo.:fmt", "/users/7/photos.png").is_none());
    }

    #[test]
    fn test_format_segment_after_param_splits_at_last_dot() {
        let params = match_path("/files/:name.:fmt", "/files/a.b.png").unwrap();
        assert_eq!(params.get("name"), Some(&"a.b".to_string()));
        assert_eq!(params.get("fmt"), Some(&"png".to_string()));
        assert!(match_path("/files/:name.:fmt", "/files/noext").is_none());
        assert!(match_path("/files/:name.:fmt", "/files/.png").is_none());
    }

    #[test]
    fn test_format_segment_next_to_a_splat() {
        let params = match_path("/*scope/logo.:fmt", "/acme/logo.svg").unwrap();
        assert_eq!(params.get("scope"), Some(&"/acme".to_string()));
        assert_eq!(params.get("fmt"), Some(&"svg".to_string()));
    }

    #[test]
    fn test_three_splats() {
        let result = match_path("/*a/*b/*c", "/one/two/three/four");
        assert!(result.is_some());
        let params = result.unwrap();
        assert_eq!(params.get("a"), Some(&"/one".to_string()));
        assert_eq!(params.get("b"), Some(&"/two".to_string()));
        assert_eq!(params.get("c"), Some(&"/three/four".to_string()));
    }
}

#[cfg(test)]
mod expand_wildcard_action_tests {
    use super::*;

    #[test]
    fn test_no_wildcard_returns_unchanged() {
        let params = HashMap::new();
        assert_eq!(
            expand_wildcard_action("docs#index", &params),
            Some("docs#index".to_string())
        );
        assert_eq!(
            expand_wildcard_action("users#show", &params),
            Some("users#show".to_string())
        );
    }

    #[test]
    fn test_wildcard_with_splat_param() {
        let mut params = HashMap::new();
        params.insert("splat".to_string(), "/routing".to_string());
        assert_eq!(
            expand_wildcard_action("docs#*", &params),
            Some("docs#routing".to_string())
        );
    }

    #[test]
    fn test_wildcard_with_path_param() {
        let mut params = HashMap::new();
        params.insert("path".to_string(), "/installation".to_string());
        assert_eq!(
            expand_wildcard_action("docs#*", &params),
            Some("docs#installation".to_string())
        );
    }

    #[test]
    fn test_wildcard_with_filepath_param() {
        let mut params = HashMap::new();
        params.insert("filepath".to_string(), "/guide/quickstart".to_string());
        assert_eq!(
            expand_wildcard_action("docs#*", &params),
            Some("docs#guide/quickstart".to_string())
        );
    }

    #[test]
    fn test_wildcard_with_action_param() {
        let mut params = HashMap::new();
        params.insert("action".to_string(), "/edit".to_string());
        assert_eq!(
            expand_wildcard_action("users#*", &params),
            Some("users#edit".to_string())
        );
    }

    #[test]
    fn test_wildcard_with_multiple_splats() {
        let mut params = HashMap::new();
        params.insert("version".to_string(), "/v1".to_string());
        params.insert("action".to_string(), "/users".to_string());
        assert_eq!(
            expand_wildcard_action("api#*", &params),
            Some("api#users".to_string())
        );
    }

    #[test]
    fn a_wildcard_route_does_not_reach_a_helper() {
        for value in ["_load_posts", "/_load_posts", "guide/_private"] {
            let mut params = HashMap::new();
            params.insert("action".to_string(), value.to_string());
            assert_eq!(expand_wildcard_action("posts#*", &params), None, "{value}");
        }
        let mut params = HashMap::new();
        params.insert("action".to_string(), "load_posts".to_string());
        assert_eq!(
            expand_wildcard_action("posts#*", &params),
            Some("posts#load_posts".to_string())
        );
    }

    #[test]
    fn test_wildcard_with_nested_path() {
        let mut params = HashMap::new();
        params.insert(
            "resource".to_string(),
            "/users/profile/settings".to_string(),
        );
        // Should use the resource param (has / but we accept nested paths)
        assert_eq!(
            expand_wildcard_action("api#*", &params),
            Some("api#users/profile/settings".to_string())
        );
    }

    #[test]
    fn test_wildcard_returns_none_when_no_expansion() {
        let params = HashMap::new();
        assert_eq!(expand_wildcard_action("docs#*", &params), None);
    }

    #[test]
    fn test_standalone_wildcard() {
        let mut params = HashMap::new();
        params.insert("path".to_string(), "/some/action".to_string());
        assert_eq!(
            expand_wildcard_action("*", &params),
            Some("some/action".to_string())
        );
    }
}

/// Parse an `application/x-www-form-urlencoded` string into **ordered**
/// key/value pairs. Order matters for bracket-array keys (`tags[]=a&tags[]=b`
/// must keep submission order, and repeated keys must not collapse the way
/// they do in a HashMap).
/// Maximum number of `key=value` pairs parsed out of a query string or an
/// urlencoded body.
///
/// Bounded only by the 8 MiB body cap, `a=&a=&a=…` yielded around 2.7 million
/// `(String, String)` pairs — roughly thirty times the request's own size in
/// allocations, per request, per worker — before the nester deduplicated them.
/// Rack caps this the same way. `SOLI_MAX_PARAM_PAIRS` overrides it.
pub(crate) fn max_param_pairs() -> usize {
    static PAIRS: OnceLock<usize> = OnceLock::new();
    crate::serve::server_constants::read_once(&PAIRS, || {
        crate::platform::env::var("SOLI_MAX_PARAM_PAIRS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(4096)
    })
}

pub fn parse_query_pairs<T>(query: &str) -> Vec<(T, T)>
where
    T: for<'a> From<&'a str>,
{
    let mut result = Vec::new();
    if query.is_empty() {
        return result;
    }
    let max_pairs = max_param_pairs();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        // Stop rather than error: a truncated parameter list degrades one
        // request, where refusing it outright would turn a long-but-legitimate
        // form into a failure.
        if result.len() >= max_pairs {
            break;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        result.push((decode_param(key), decode_param(value)));
    }
    result
}

/// One side of a `key=value` pair with its `+` and `%XX` decoded, or as it was
/// sent when they do not make text.
fn decode_param<T>(raw: &str) -> T
where
    T: for<'a> From<&'a str>,
{
    if !raw.bytes().any(|byte| matches!(byte, b'+' | b'%')) {
        return raw.into();
    }
    match urlencoding::decode(&raw.replace('+', " ")) {
        Ok(text) => (*text).into(),
        Err(_) => raw.into(),
    }
}

/// Rack-style parameter nesting depth cap: a hostile key like `a[b][b][b]…`
/// nested thousands deep would otherwise build a pathological tree.
const MAX_PARAM_DEPTH: usize = 32;

/// Intermediate owned tree for nesting — built with plain ownership, then
/// converted to `Value` once at the end (mutating `Rc<RefCell<…>>` trees
/// in place would fight the borrow checker for no gain).
enum ParamNode {
    Str(SoliStr),
    Map(indexmap::IndexMap<String, ParamNode>),
    List(Vec<ParamNode>),
}

/// One parsed segment of a bracket key: `post[author][]` →
/// `[Key("post"), Key("author"), Append]`.
enum ParamSeg {
    Key(String),
    Append,
}

/// Split a bracket key into segments. `None` when the key isn't bracket
/// syntax (no '['), is malformed (unbalanced/misplaced brackets), or exceeds
/// the depth cap — the caller then keeps it as a flat literal key.
fn parse_bracket_key(key: &str) -> Option<Vec<ParamSeg>> {
    let open = key.find('[')?;
    if open == 0 {
        return None; // no base name — keep flat
    }
    let mut segs = vec![ParamSeg::Key(key[..open].to_string())];
    let mut rest = &key[open..];
    while !rest.is_empty() {
        if !rest.starts_with('[') {
            return None;
        }
        // Refused as soon as it is too deep, not once every segment is built:
        // an 8 MiB `a[][][]…` key used to allocate four million segments
        // (100+ MB) before being turned down.
        if segs.len() >= MAX_PARAM_DEPTH {
            return None;
        }
        let close = rest.find(']')?;
        let inner = &rest[1..close];
        segs.push(if inner.is_empty() {
            ParamSeg::Append
        } else {
            ParamSeg::Key(inner.to_string())
        });
        rest = &rest[close + 1..];
    }
    Some(segs)
}

/// Insert one value at a segment path, Rack-style. On a type conflict
/// (`a=1&a[b]=2`) the later assignment replaces the earlier value.
fn insert_param(node: &mut ParamNode, segs: &[ParamSeg], value: SoliStr) {
    let Some(seg) = segs.first() else {
        *node = ParamNode::Str(value);
        return;
    };
    match seg {
        ParamSeg::Key(name) => {
            if !matches!(node, ParamNode::Map(_)) {
                *node = ParamNode::Map(indexmap::IndexMap::new());
            }
            let ParamNode::Map(map) = node else {
                unreachable!()
            };
            let child = map
                .entry(name.clone())
                .or_insert_with(|| ParamNode::Str(SoliStr::new()));
            insert_param(child, &segs[1..], value);
        }
        ParamSeg::Append => {
            if !matches!(node, ParamNode::List(_)) {
                *node = ParamNode::List(Vec::new());
            }
            let ParamNode::List(list) = node else {
                unreachable!()
            };
            match segs.get(1) {
                // Trailing `[]`: push the scalar.
                None => list.push(ParamNode::Str(value)),
                // `a[][b]…`: fill the last hash element until it already
                // has the next key, then start a new element (Rack's rule
                // for arrays of hashes).
                Some(ParamSeg::Key(next_key)) => {
                    let reuse_last = matches!(
                        list.last(),
                        Some(ParamNode::Map(m)) if !m.contains_key(next_key)
                    );
                    if !reuse_last {
                        list.push(ParamNode::Map(indexmap::IndexMap::new()));
                    }
                    let last = list.last_mut().expect("just ensured non-empty");
                    insert_param(last, &segs[1..], value);
                }
                // `a[][]` — ambiguous; treat like a trailing append.
                Some(ParamSeg::Append) => list.push(ParamNode::Str(value)),
            }
        }
    }
}

fn param_node_to_value(node: ParamNode) -> Value {
    match node {
        ParamNode::Str(s) => Value::String(s),
        ParamNode::Map(map) => {
            let mut pairs = HashPairs::with_capacity(map.len());
            for (k, v) in map {
                pairs.insert(HashKey::String(k.into()), param_node_to_value(v));
            }
            Value::Hash(Rc::new(RefCell::new(pairs)))
        }
        ParamNode::List(list) => Value::Array(Rc::new(RefCell::new(
            list.into_iter().map(param_node_to_value).collect(),
        ))),
    }
}

/// Nest ordered pairs into a params hash: bracket keys (`post[title]`,
/// `tags[]`, `items[][sku]`) become nested hashes/arrays, Rack-style.
/// Numeric segments are hash keys ("0", "1"), not array indices — arrays
/// come only from `[]`. Keys without brackets (or with malformed /
/// over-deep bracket syntax) stay flat literal keys.
pub fn nest_query_pairs<T>(pairs: Vec<(T, T)>) -> HashPairs
where
    T: AsRef<str> + Into<SoliStr>,
{
    if !pairs.iter().any(|(key, _)| key.as_ref().contains('[')) {
        let flat = pairs
            .into_iter()
            .map(|(key, value)| (HashKey::String(key.into()), Value::String(value.into())));
        return flat.collect();
    }
    let mut root: indexmap::IndexMap<String, ParamNode> = indexmap::IndexMap::new();
    for (key, value) in pairs {
        match parse_bracket_key(key.as_ref()) {
            Some(segs) => {
                let ParamSeg::Key(base) = &segs[0] else {
                    unreachable!("parse_bracket_key guarantees a Key base");
                };
                let child = root
                    .entry(base.clone())
                    .or_insert_with(|| ParamNode::Str(SoliStr::new()));
                insert_param(child, &segs[1..], value.into());
            }
            None => {
                root.insert(key.as_ref().to_string(), ParamNode::Str(value.into()));
            }
        }
    }
    let mut result = HashPairs::with_capacity(root.len());
    for (k, v) in root {
        result.insert(HashKey::String(k.into()), param_node_to_value(v));
    }
    result
}

/// Parse query string into a hash map.
pub fn parse_query_string(query: &str) -> HashMap<String, String> {
    let mut result = HashMap::new();
    if query.is_empty() {
        return result;
    }

    let max_pairs = max_param_pairs();
    for pair in query.split('&') {
        if result.len() >= max_pairs {
            break;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        result.insert(decode_param(key), decode_param(value));
    }

    result
}

// Pre-allocated hash keys for request hash construction.
// Using a single struct with one thread_local access instead of 10 nested .with() calls.
struct RequestHashKeys {
    method: HashKey,
    path: HashKey,
    params: HashKey,
    query: HashKey,
    headers: HashKey,
    body: HashKey,
    json: HashKey,
    form: HashKey,
    files: HashKey,
    all: HashKey,
    /// SEC-030: actual TCP peer IP (no port). Always populated when the
    /// request comes from the HTTP server.
    remote_addr: HashKey,
    cookies: HashKey,
}

/// Process-wide keys so building `req` does not touch thread-local storage
/// (the previous `thread_local!` showed up as `_tlv_get_addr` in profiles).
/// Short `EcoString` clones are inline; the win is skipping TLS.
fn request_keys() -> &'static RequestHashKeys {
    static KEYS: OnceLock<RequestHashKeys> = OnceLock::new();
    KEYS.get_or_init(|| RequestHashKeys {
        method: HashKey::String("method".into()),
        path: HashKey::String("path".into()),
        params: HashKey::String("params".into()),
        query: HashKey::String("query".into()),
        headers: HashKey::String("headers".into()),
        body: HashKey::String("body".into()),
        json: HashKey::String("json".into()),
        form: HashKey::String("form".into()),
        files: HashKey::String("files".into()),
        all: HashKey::String("all".into()),
        remote_addr: HashKey::String("remote_addr".into()),
        cookies: HashKey::String("cookies".into()),
    })
}

/// Pre-built response data for fast-path rendering (avoids Value::Hash round-trip).
/// Set by render_json/render_text, consumed by extract_response.
pub struct FastPathResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

crate::request_local! {
    static FAST_PATH_RESPONSE: RefCell<Option<FastPathResponse>> = const { RefCell::new(None) };
}

/// Set a fast-path response (called from render_json/render_text).
pub fn set_fast_path_response(resp: FastPathResponse) {
    FAST_PATH_RESPONSE.with(|cell| {
        *cell.borrow_mut() = Some(resp);
    });
}

/// Whether `render_json` / `render_text` / `render_jsonp` already answered
/// this request. The action's return value is then not a response: the
/// auto-render of the action's default view is skipped.
pub fn has_fast_path_response() -> bool {
    FAST_PATH_RESPONSE.with(|cell| cell.borrow().is_some())
}

/// Take the fast-path response if set (called from extract_response).
pub fn take_fast_path_response() -> Option<FastPathResponse> {
    FAST_PATH_RESPONSE.with(|cell| cell.borrow_mut().take())
}

/// The body of the current request as it came, for `raw_body()`.
pub enum RawBody {
    /// Valid UTF-8: the string `req["body"]` shares.
    Text(SoliStr),
    /// Anything else. `req["body"]` is its text, with U+FFFD for what is not.
    Binary(Bytes),
}

crate::request_local! {
    static RAW_BODY: RefCell<Option<RawBody>> = const { RefCell::new(None) };
}

/// `*slot = value`, without a write when it is nothing in place of nothing: a
/// value moved right after it was made is read back before its bytes are there,
/// which the processor waits for.
fn put<T>(slot: &RefCell<Option<T>>, value: Option<T>) {
    if value.is_some() || slot.borrow().is_some() {
        *slot.borrow_mut() = value;
    }
}

/// Set what `raw_body()` answers. `None` when there is no body to give: outside
/// a request, or when it was read as files.
pub fn set_raw_body(body: Option<RawBody>) {
    RAW_BODY.with(|cell| put(cell, body));
}

fn raw_body() -> Result<Value, String> {
    RAW_BODY.with(|cell| match &*cell.borrow() {
        None => Ok(Value::Null),
        Some(RawBody::Text(text)) => soli_bytes::from_slice(text.as_bytes()),
        Some(RawBody::Binary(bytes)) => soli_bytes::from_slice(bytes),
    })
}

crate::request_local! {
    static RAW_QUERY: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Set what `raw_query()` answers. `None` when there is no query to give.
pub fn set_raw_query(query: Option<String>) {
    RAW_QUERY.with(|cell| put(cell, query));
}

fn raw_query() -> Value {
    RAW_QUERY.with(|cell| match cell.borrow().as_deref() {
        Some(query) => Value::String(query.into()),
        None => Value::Null,
    })
}

/// Parsed request body data.
#[derive(Default)]
pub struct ParsedBody {
    /// Parsed JSON body (if Content-Type is application/json)
    pub json: Option<Value>,
    /// Parsed form body (if Content-Type is application/x-www-form-urlencoded)
    pub form: Option<Value>,
    /// Uploaded files (if Content-Type is multipart/form-data)
    pub files: Option<Value>,
}

/// Parse a JSON string into a Soli Value using sonic-rs SIMD-accelerated parser.
pub fn parse_json_body(body: &str) -> Option<Value> {
    if body.is_empty() {
        return None;
    }
    crate::interpreter::value::parse_json(body).ok()
}

/// Parse a URL-encoded form body into a Soli Value (Hash).
pub fn parse_form_urlencoded_body(body: &str) -> Option<Value> {
    if body.is_empty() {
        return None;
    }
    let form_data: Vec<(SoliStr, SoliStr)> = parse_query_pairs(body);
    if form_data.is_empty() {
        return None;
    }
    Some(Value::Hash(Rc::new(RefCell::new(nest_query_pairs(
        form_data,
    )))))
}

/// Build a request hash from HTTP request data.
/// Uses thread-local cached keys to avoid repeated String allocations.
pub fn build_request_hash(
    method: &str,
    path: &str,
    params: HashMap<String, String>,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: &str,
) -> Value {
    // Compat wrapper for callers that still hold String-map headers: parse
    // cookies here, then hand HashPairs to the single-pass builder.
    let raw_cookie = headers.get("cookie").map(|s| s.as_str());
    let cookie_pairs = crate::interpreter::builtins::session::parse_cookie_pairs(raw_cookie);
    let cookies = Value::Hash(Rc::new(RefCell::new(cookie_pairs)));
    let mut header_pairs = HashPairs::with_capacity(headers.len());
    for (k, v) in headers {
        header_pairs.insert(HashKey::String(k.into()), Value::String(v.into()));
    }
    let (request_hash, _all) = build_request_hash_with_parsed(
        method,
        path,
        params,
        query
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect(),
        header_pairs,
        cookies,
        body,
        ParsedBody::default(),
        "",
    );
    request_hash
}

/// Build a request hash with parsed body data.
/// `params`, `query`, `all` and `cookies` are always hashes, empty when the
/// request has none, so `req["query"]["page"]` is nil and not an error. The
/// other fields are left out when there is nothing to put in them: a missing
/// key reads as nil.
///
/// `headers` arrives as ready-made `HashPairs` (built straight off the wire,
/// no intermediate `HashMap` pass) and `cookies` as an already-parsed
/// `Value::Hash` — the Cookie header is parsed exactly once per request, by
/// the caller, which also derives the session ID from the same parse.
///
/// Returns `(request_hash, all_params)`: `all_params` is the same `Value`
/// inserted under `"all"`, handed back so the caller can publish the `params`
/// global without re-probing the request hash by string key.
///
/// `peer_ip` is the actual TCP peer address as a string (no port). Empty
/// string when called from a non-server context (e.g. test harness).
#[allow(clippy::too_many_arguments)]
pub fn build_request_hash_with_parsed(
    method: &str,
    path: impl Into<SoliStr>,
    params: HashMap<String, String>,
    query: Vec<(SoliStr, SoliStr)>,
    headers: HashPairs,
    cookies: Value,
    body: impl Into<SoliStr>,
    parsed: ParsedBody,
    peer_ip: impl Into<SoliStr>,
) -> (Value, Value) {
    let (path, body, peer_ip) = (path.into(), body.into(), peer_ip.into());
    let mut route_pairs = HashPairs::with_capacity(params.len());
    for (k, v) in params {
        route_pairs.insert(HashKey::String(k.into()), Value::String(v.into()));
    }
    let route_params = Rc::new(RefCell::new(route_pairs));

    // Ordered pairs → nested hash: bracket keys (`filter[status]`, `tags[]`)
    // nest the same way form bodies do.
    let query_params = Rc::new(RefCell::new(nest_query_pairs(query)));

    // Cookies were parsed once by the caller; always a hash (never Null) so
    // callers can safely index into it.
    let cookies_value = cookies;

    // Headers arrive as HashPairs built straight off the wire — wrap, don't copy.
    let header_value = if headers.is_empty() {
        None
    } else {
        Some(Value::Hash(Rc::new(RefCell::new(headers))))
    };

    let all_value = unified_params_value(&route_params, &query_params, &parsed);

    let request_pairs = {
        let keys = request_keys();
        // Count how many fields we'll actually insert
        let capacity = 6 // method, path, params, query, all and cookies: always
            + if header_value.is_some() { 1 } else { 0 }
            + if !body.is_empty() { 1 } else { 0 }
            + if parsed.json.is_some() { 1 } else { 0 }
            + if parsed.form.is_some() { 1 } else { 0 }
            + if parsed.files.is_some() { 1 } else { 0 }
            + if !peer_ip.is_empty() { 1 } else { 0 };
        let mut pairs = Vec::with_capacity(capacity);
        pairs.push((keys.method.clone(), Value::String(method.into())));
        pairs.push((keys.path.clone(), Value::String(path)));
        pairs.push((keys.params.clone(), Value::Hash(route_params)));
        pairs.push((keys.query.clone(), Value::Hash(query_params)));
        if let Some(v) = header_value {
            pairs.push((keys.headers.clone(), v));
        }
        if !body.is_empty() {
            pairs.push((keys.body.clone(), Value::String(body)));
        }
        if let Some(json) = parsed.json {
            pairs.push((keys.json.clone(), json));
        }
        if let Some(form) = parsed.form {
            pairs.push((keys.form.clone(), form));
        }
        if let Some(files) = parsed.files {
            pairs.push((keys.files.clone(), files));
        }
        pairs.push((keys.all.clone(), all_value.clone()));
        if !peer_ip.is_empty() {
            pairs.push((keys.remote_addr.clone(), Value::String(peer_ip)));
        }
        pairs.push((keys.cookies.clone(), cookies_value));
        HashPairs::from_distinct_pairs(pairs)
    };

    (Value::Hash(Rc::new(RefCell::new(request_pairs))), all_value)
}

/// `req["all"]` / the `params` global: the hash of the route or of the query
/// itself (same Rc) when the other sources are empty, instead of cloning every
/// key into a new map; a merged map when two sources meet.
fn unified_params_value(
    route_params: &Rc<RefCell<HashPairs>>,
    query_params: &Rc<RefCell<HashPairs>>,
    parsed: &ParsedBody,
) -> Value {
    let is_hash = |body: &Option<Value>| matches!(body, Some(Value::Hash(_)));
    let has_body_params = is_hash(&parsed.json) || is_hash(&parsed.form);
    if !has_body_params && query_params.borrow().is_empty() {
        return Value::Hash(route_params.clone());
    }
    if !has_body_params && route_params.borrow().is_empty() {
        return Value::Hash(query_params.clone());
    }
    Value::Hash(Rc::new(RefCell::new(build_unified_params_refs(
        &route_params.borrow(),
        &query_params.borrow(),
        parsed,
    ))))
}

/// Build unified params from borrowed IndexMap references.
/// Body params take precedence, followed by query params, then route params.
fn build_unified_params_refs(
    route_params: &HashPairs,
    query_params: &HashPairs,
    parsed: &ParsedBody,
) -> HashPairs {
    let mut all: HashPairs = HashPairs::with_capacity(route_params.len() + query_params.len());

    // Start with route params
    for (k, v) in route_params {
        all.insert(k.clone(), v.clone());
    }

    // Add query params (override route params)
    for (k, v) in query_params {
        all.insert(k.clone(), v.clone());
    }

    // Add body params from JSON (highest priority)
    if let Some(Value::Hash(hash)) = parsed.json.as_ref() {
        for (k, v) in hash.borrow().iter() {
            all.insert(k.clone(), v.clone());
        }
    }

    // Add body params from form (if no JSON)
    if parsed.json.is_none() {
        if let Some(Value::Hash(hash)) = parsed.form.as_ref() {
            for (k, v) in hash.borrow().iter() {
                all.insert(k.clone(), v.clone());
            }
        }
    }

    all
}

/// Convert a Soli Value representing a response body into raw bytes.
/// - `Value::String(s)` → UTF-8 bytes of `s` (covers HTML, JSON, text).
/// - `Value::Array` of `Int` (0..=255) → the byte sequence itself, used for
///   binary payloads (image/file bytes served back to the client). Any entry
///   outside that range is clamped via `as u8`.
/// - Anything else → `format!("{}", v)` as UTF-8 bytes (fallback).
///
/// What a handler gave as its body, and whether it is binary (a `Bytes`).
fn response_body(value: Value) -> (Bytes, bool) {
    match soli_bytes::contents(&value) {
        Some(bytes) => (bytes.into(), true),
        None => (body_value_to_bytes(value), false),
    }
}

/// A string body is shared, not copied: the `Bytes` holds the reference-counted
/// string, so a page served from the response cache goes out without a copy.
fn body_value_to_bytes(v: Value) -> Bytes {
    match v {
        Value::String(s) => Bytes::from_owner(StrBody(s)),
        Value::Array(arr) => {
            let borrowed = arr.borrow();
            let mut out = Vec::with_capacity(borrowed.len());
            let mut all_bytes = true;
            for item in borrowed.iter() {
                if let Value::Int(n) = item {
                    out.push(*n as u8);
                } else {
                    all_bytes = false;
                    break;
                }
            }
            if all_bytes {
                out.into()
            } else {
                drop(borrowed);
                format!("{}", Value::Array(arr)).into()
            }
        }
        other => format!("{}", other).into(),
    }
}

/// A string body lent to [`Bytes::from_owner`], which wants raw bytes.
struct StrBody(SoliStr);

impl AsRef<[u8]> for StrBody {
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// Extract response data from a response hash returned by a handler.
/// Checks fast-path thread-local first (set by render_json/render_text).
/// Returns Vec instead of HashMap since all callers need Vec<(String, String)>.
pub fn extract_response(response: Value) -> (u16, Vec<(String, String)>, Bytes) {
    // Fast path: if render_json/render_text set a pre-built response, use it directly
    if let Some(fast) = take_fast_path_response() {
        return (fast.status, fast.headers, fast.body.into());
    }

    let mut status = 200u16;
    let mut headers = Vec::new();
    let mut body = Bytes::new();
    let mut binary = false;
    // A `body_base64` key carries a BINARY body (PDFs, images…) as base64, as
    // a `Bytes` under `body` does. Decoded after the loop so it
    // deterministically wins over a plain `body` regardless of hash iteration
    // order.
    let mut body_b64: Option<String> = None;

    if let Value::Hash(hash) = response {
        // Try to take sole ownership of the inner map to avoid cloning
        let map = match Rc::try_unwrap(hash) {
            Ok(cell) => cell.into_inner(),
            Err(rc) => {
                // Shared reference — must clone values
                let borrowed = rc.borrow();
                for (k, v) in borrowed.iter() {
                    if let HashKey::String(key) = k {
                        match key.as_ref() {
                            "status" => {
                                if let Value::Int(s) = v {
                                    status = *s as u16;
                                }
                            }
                            "headers" => {
                                if let Value::Hash(h) = v {
                                    for (hk, hv) in h.borrow().iter() {
                                        if let (HashKey::String(k), Value::String(v)) = (hk, hv) {
                                            headers.push((k.to_string(), v.to_string()));
                                        }
                                    }
                                }
                            }
                            "body" => {
                                (body, binary) = response_body(v.clone());
                            }
                            "body_base64" => {
                                if let Value::String(s) = v {
                                    body_b64 = Some(s.to_string());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if let Some(b64) = body_b64 {
                    body = decode_body_base64(&b64).into();
                }
                default_content_type(&mut headers, &body, binary);
                return (status, headers, body);
            }
        };
        // Sole owner — can move values out without cloning
        for (k, v) in map {
            if let HashKey::String(key) = k {
                match key.as_ref() {
                    "status" => {
                        if let Value::Int(s) = v {
                            status = s as u16;
                        }
                    }
                    "headers" => {
                        if let Value::Hash(h) = v {
                            match Rc::try_unwrap(h) {
                                Ok(cell) => {
                                    for (hk, hv) in cell.into_inner() {
                                        if let (HashKey::String(k), Value::String(v)) = (hk, hv) {
                                            headers.push((k.to_string(), v.to_string()));
                                        }
                                    }
                                }
                                Err(rc) => {
                                    for (hk, hv) in rc.borrow().iter() {
                                        if let (HashKey::String(k), Value::String(v)) = (hk, hv) {
                                            headers.push((k.to_string(), v.to_string()));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    "body" => {
                        (body, binary) = response_body(v);
                    }
                    "body_base64" => {
                        if let Value::String(s) = v {
                            body_b64 = Some(s.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }
    } else {
        (body, binary) = response_body(response);
    }

    if let Some(b64) = body_b64 {
        body = decode_body_base64(&b64).into();
    }
    default_content_type(&mut headers, &body, binary);
    (status, headers, body)
}

/// Give a handler-built response a `Content-Type` when it set none.
///
/// A hash response like `{"status": 422, "body": json_stringify(errors)}` — the
/// idiom the docs show — went out with no `Content-Type` at all, leaving the
/// browser to sniff. Combined with the baseline `nosniff` header not actually
/// being emitted, a string body starting with user-supplied text could be
/// sniffed as HTML and executed. Guessing from the body's first byte is enough
/// here: JSON is the only structured thing these handlers produce.
///
/// `binary` is a body given as a `Bytes`: there is no text to look at.
fn default_content_type(headers: &mut Vec<(String, String)>, body: &[u8], binary: bool) {
    if headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        return;
    }
    if body.is_empty() {
        return;
    }
    if binary {
        headers.push((
            "Content-Type".to_string(),
            "application/octet-stream".to_string(),
        ));
        return;
    }
    let looks_like_json = body
        .iter()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|b| *b == b'{' || *b == b'[');
    let content_type = if looks_like_json {
        "application/json; charset=utf-8"
    } else {
        // Deliberately not text/html: a handler that means to return markup
        // says so, and defaulting to HTML is what makes an unlabelled body
        // dangerous in the first place.
        "text/plain; charset=utf-8"
    };
    headers.push(("Content-Type".to_string(), content_type.to_string()));
}

/// Decode a `body_base64` response body. Invalid base64 is a handler bug —
/// there is no error channel here, so log it and send an empty body rather
/// than serving the undecoded text as if it were the binary payload.
fn decode_body_base64(b64: &str) -> Vec<u8> {
    use base64::Engine as _;
    match base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("body_base64: invalid base64 in response body: {e}");
            Vec::new()
        }
    }
}

/// Register URL utility functions (url_encode, url_decode) in the given environment.
pub fn register_server_builtins(env: &mut Environment) {
    // raw_body() -> Bytes | nil
    // The request body byte for byte: `req["body"]` is text, and replaces what
    // is not UTF-8. nil outside a request, and for a body read as files.
    env.define(
        "raw_body".to_string(),
        Value::NativeFunction(NativeFunction::new("raw_body", Some(0), |_args| raw_body())),
    );

    // raw_query() -> String | nil
    // The query string as it was sent, still encoded: `params` are decoded,
    // and encoding them again need not give what a signature was made over.
    env.define(
        "raw_query".to_string(),
        Value::NativeFunction(NativeFunction::new("raw_query", Some(0), |_args| {
            Ok(raw_query())
        })),
    );

    // url_encode(s) -> String
    // Strict RFC 3986 component encoding: percent-encodes every reserved char,
    // including `/`, `?`, `&`, `=`, `#`, space. Use this for query values,
    // path segments, or any other URL component you're splicing in by hand.
    env.define(
        "url_encode".to_string(),
        Value::NativeFunction(NativeFunction::new("url_encode", Some(1), |args| {
            let s = match &args[0] {
                Value::String(s) => s.clone(),
                Value::Int(n) => n.to_string().into(),
                Value::Float(f) => f.to_string().into(),
                Value::Bool(b) => b.to_string().into(),
                Value::Null => String::new().into(),
                other => {
                    return Err(format!(
                        "url_encode() expects string, got {}",
                        other.type_name()
                    ))
                }
            };
            Ok(Value::String(urlencoding::encode(&s).into_owned().into()))
        })),
    );

    // url_decode(s) -> String
    // Form-style decode: `+` becomes space, `%xx` becomes the byte. Invalid
    // `%xx` sequences (e.g. `%ZZ`) pass through literally. Errors only when
    // the percent-decoded bytes are not valid UTF-8 — caller can wrap with
    // `rescue` for a fallback.
    env.define(
        "url_decode".to_string(),
        Value::NativeFunction(NativeFunction::new("url_decode", Some(1), |args| {
            let s = match &args[0] {
                Value::String(s) => s.clone(),
                Value::Null => return Ok(Value::String(String::new().into())),
                other => {
                    return Err(format!(
                        "url_decode() expects string, got {}",
                        other.type_name()
                    ))
                }
            };
            // Form-style: rewrite `+` to space first, then percent-decode.
            let plus_to_space: String = s.chars().map(|c| if c == '+' { ' ' } else { c }).collect();
            match urlencoding::decode(&plus_to_space) {
                Ok(decoded) => Ok(Value::String(decoded.into_owned().into())),
                Err(e) => Err(format!("url_decode() invalid percent-encoding: {}", e)),
            }
        })),
    );
}

// Get a reference to the global WebSocket registry from the websocket module.
pub fn get_ws_registry() -> std::sync::Arc<crate::serve::websocket::WebSocketRegistry> {
    crate::serve::websocket::get_ws_registry()
}

/// Fan an already-serialized `message` out to both the WebSocket channel and
/// the SSE topic named `channel`, here and — when a realtime bus is configured
/// and `local_only` is false — on every other process. Shared by the
/// `broadcast(...)` builtin and `Model.broadcast`. WS delivery is async; SSE is
/// synchronous. Returns the number of SSE subscribers *in this process* the
/// message was delivered to.
pub fn broadcast_message(channel: &str, message: &str, local_only: bool) -> usize {
    crate::serve::realtime::fanout(
        crate::serve::realtime::Target::Broadcast {
            channel: channel.to_string(),
        },
        message,
        local_only,
    )
}

/// Serialize a broadcast payload to a wire string (strings pass through; other
/// values JSON-encode), shared by `broadcast` / `Model.broadcast`.
pub fn broadcast_payload_to_string(value: &Value, fn_name: &str) -> Result<String, String> {
    ws_message_to_string(value, fn_name)
}

/// The options hash the broadcast builtins take last: `{"local": true}` keeps
/// the message in this process even when a realtime bus is configured.
/// Returns whether to stay local.
pub fn broadcast_local_only(options: Option<&Value>, fn_name: &str) -> Result<bool, String> {
    bool_option(options, fn_name, "local")
}

/// The one boolean option `key` of an options hash; any other key raises.
fn bool_option(options: Option<&Value>, fn_name: &str, key: &str) -> Result<bool, String> {
    let hash = match options {
        None | Some(Value::Null) => return Ok(false),
        Some(Value::Hash(hash)) => hash,
        Some(other) => {
            return Err(format!(
                "{}() options must be a hash, got {}",
                fn_name,
                other.type_name()
            ))
        }
    };
    let mut set = false;
    for (name, value) in hash.borrow().iter() {
        match name {
            HashKey::String(name) if name.as_ref() == key => set = value.is_truthy(),
            other => {
                return Err(format!(
                    "{}() unknown option \"{}\" ({})",
                    fn_name, other, key
                ))
            }
        }
    }
    Ok(set)
}

/// Whether `id` is a connection of this process. `false` outside a server.
fn connection_is_here(id: uuid::Uuid) -> bool {
    crate::serve::websocket::block_on_registry(move |registry| async move {
        registry.get(&id).await.is_some()
    })
    .unwrap_or(false)
}

fn string_arg(args: &[Value], index: usize, fn_name: &str, what: &str) -> Result<String, String> {
    match args.get(index) {
        Some(Value::String(s)) => Ok(s.to_string()),
        Some(other) => Err(format!(
            "{}() expects string {}, got {}",
            fn_name,
            what,
            other.type_name()
        )),
        None => Err(format!(
            "{}() expects string {}, got nothing",
            fn_name, what
        )),
    }
}

fn arity_between(args: &[Value], min: usize, max: usize, usage: &str) -> Result<(), String> {
    if args.len() < min || args.len() > max {
        return Err(format!(
            "{} takes {} to {} arguments, got {}",
            usage,
            min,
            max,
            args.len()
        ));
    }
    Ok(())
}

/// The connection whose WebSocket handler is running, for `ws_join` /
/// `ws_leave`.
fn current_ws_connection(fn_name: &str) -> Result<uuid::Uuid, String> {
    crate::serve::websocket::current_connection().ok_or_else(|| {
        format!(
            "{}() only works inside a WebSocket handler (it acts on the connection whose \
             event is being handled); return {{\"join\": channel}} from the handler instead",
            fn_name
        )
    })
}

fn strings_to_array(items: impl IntoIterator<Item = String>) -> Value {
    let values: Vec<Value> = items
        .into_iter()
        .map(|item| Value::String(item.into()))
        .collect();
    Value::Array(Rc::new(RefCell::new(values)))
}

/// `{user_id, metas: [{connection_id, phx_ref, state, online_at, ...extra}]}`.
fn presence_to_value(presence: &crate::serve::websocket::UserPresence) -> Value {
    let metas: Vec<Value> = presence
        .metas
        .iter()
        .map(|m| {
            let mut meta_map: HashPairs = HashPairs::default();
            meta_map.insert(
                HashKey::String("connection_id".into()),
                Value::String(m.connection_id.to_string().into()),
            );
            meta_map.insert(
                HashKey::String("phx_ref".into()),
                Value::String(m.phx_ref.clone().into()),
            );
            meta_map.insert(
                HashKey::String("state".into()),
                Value::String(m.state.clone().into()),
            );
            meta_map.insert(
                HashKey::String("online_at".into()),
                Value::Int(m.online_at as i64),
            );
            for (k, v) in &m.extra {
                meta_map.insert(
                    HashKey::String(k.clone().into()),
                    Value::String(v.clone().into()),
                );
            }
            Value::Hash(Rc::new(RefCell::new(meta_map)))
        })
        .collect();

    let mut user_map: HashPairs = HashPairs::default();
    user_map.insert(
        HashKey::String("user_id".into()),
        Value::String(presence.user_id.clone().into()),
    );
    user_map.insert(
        HashKey::String("metas".into()),
        Value::Array(Rc::new(RefCell::new(metas))),
    );
    Value::Hash(Rc::new(RefCell::new(user_map)))
}

/// `realtime_bus()`: which bus carries broadcasts to other processes, and how
/// it is doing.
fn realtime_bus_value() -> Value {
    let (backend, connected, status) = crate::serve::realtime::status();
    let mut map: HashPairs = HashPairs::default();
    let mut put = |key: &str, value: Value| {
        map.insert(HashKey::String(key.into()), value);
    };
    put("backend", Value::String(backend.name().into()));
    put("connected", Value::Bool(connected));
    put("published", Value::Int(status.published as i64));
    put("received", Value::Int(status.received as i64));
    put("dropped", Value::Int(status.dropped as i64));
    put(
        "last_rx_at",
        status.last_rx_at.map(Value::Int).unwrap_or(Value::Null),
    );
    Value::Hash(Rc::new(RefCell::new(map)))
}

/// Register WebSocket server functions in the given environment.
///
/// Every helper works outside a running server too — a script, a spec, the
/// standalone `soli worker` — where there are no local sockets: the senders
/// skip the local delivery (and still publish to a configured realtime bus),
/// and the readers answer empty.
pub fn register_websocket_builtins(env: &mut Environment) {
    // Note: The websocket() DSL function is defined in routes.sl via router_websocket()
    // WebSocket routes are registered using the DSL: websocket("/path", "controller#handler")

    // ws_send(connection_id, message) - Send message to a specific client.
    // A connection held by another process is reached through the realtime
    // bus, when one is configured. Non-string payloads are auto-serialized to
    // JSON.
    env.define(
        "ws_send".to_string(),
        Value::NativeFunction(NativeFunction::new("ws_send", Some(2), |args| {
            let connection_id = string_arg(args, 0, "ws_send", "connection_id")?;
            let uuid: uuid::Uuid = connection_id.parse().map_err(|_| "Invalid UUID format")?;
            if let Some(bytes) = soli_bytes::contents(&args[1]) {
                // The realtime bus carries text.
                if !connection_is_here(uuid) {
                    return Err(
                        "Channel.send() cannot send a Bytes to a connection held by another process"
                            .to_string(),
                    );
                }
                let registry = crate::serve::websocket::get_ws_registry();
                crate::serve::websocket::run_in_order(async move {
                    registry.send_binary(&uuid, bytes).await;
                });
                return Ok(Value::Null);
            }
            let message = ws_message_to_string(&args[1], "ws_send")?;

            if connection_is_here(uuid) {
                crate::serve::realtime::deliver_local(
                    &crate::serve::realtime::Target::WsSend {
                        conn: connection_id,
                    },
                    &message,
                );
            } else {
                crate::serve::realtime::publish(
                    crate::serve::realtime::Target::WsSend {
                        conn: connection_id,
                    },
                    &message,
                );
            }
            Ok(Value::Null)
        })),
    );

    // ws_broadcast(message, opts?) - Broadcast message to every client.
    // Non-string payloads are auto-serialized to JSON.
    env.define(
        "ws_broadcast".to_string(),
        Value::NativeFunction(NativeFunction::new("ws_broadcast", None, |args| {
            arity_between(args, 1, 2, "ws_broadcast(message, opts?)")?;
            let message = ws_message_to_string(&args[0], "ws_broadcast")?;
            let local_only = broadcast_local_only(args.get(1), "ws_broadcast")?;
            crate::serve::realtime::fanout(
                crate::serve::realtime::Target::WsAll,
                &message,
                local_only,
            );
            Ok(Value::Null)
        })),
    );

    // ws_broadcast_room(channel, message, opts?) - Broadcast message to a channel.
    // Non-string payloads are auto-serialized to JSON.
    env.define(
        "ws_broadcast_room".to_string(),
        Value::NativeFunction(NativeFunction::new("ws_broadcast_room", None, |args| {
            arity_between(args, 2, 3, "ws_broadcast_room(channel, message, opts?)")?;
            let channel = string_arg(args, 0, "ws_broadcast_room", "channel")?;
            let message = ws_message_to_string(&args[1], "ws_broadcast_room")?;
            let local_only = broadcast_local_only(args.get(2), "ws_broadcast_room")?;
            crate::serve::realtime::fanout(
                crate::serve::realtime::Target::WsChannel { channel },
                &message,
                local_only,
            );
            Ok(Value::Null)
        })),
    );

    // broadcast(channel, payload, opts?) - Unified pub/sub: fan `payload` out
    // to every WebSocket connection in the channel AND every SSE subscriber of
    // the topic of the same name — on every process when a realtime bus is
    // configured, unless `{"local": true}`. Non-string payloads auto-serialize
    // to JSON. Returns the SSE subscriber count delivered to in this process
    // (WS fan-out is async).
    env.define(
        "broadcast".to_string(),
        Value::NativeFunction(NativeFunction::new("broadcast", None, |args| {
            arity_between(args, 2, 3, "broadcast(channel, payload, opts?)")?;
            let channel = string_arg(args, 0, "broadcast", "channel")?;
            let message = ws_message_to_string(&args[1], "broadcast")?;
            let local_only = broadcast_local_only(args.get(2), "broadcast")?;
            Ok(Value::Int(
                broadcast_message(&channel, &message, local_only) as i64,
            ))
        })),
    );

    // realtime_bus() - {backend, connected, published, received, dropped,
    // last_rx_at}: which bus carries broadcasts to the other processes.
    env.define(
        "realtime_bus".to_string(),
        Value::NativeFunction(NativeFunction::new("realtime_bus", Some(0), |_args| {
            Ok(realtime_bus_value())
        })),
    );

    // ws_join(channel) - Join the connection whose handler is running to a
    // channel. Returns once the join has landed, so a `ws_clients_in` or a
    // broadcast right after it sees the connection.
    env.define(
        "ws_join".to_string(),
        Value::NativeFunction(NativeFunction::new("ws_join", Some(1), |args| {
            let channel = string_arg(args, 0, "ws_join", "channel")?;
            let connection = current_ws_connection("ws_join")?;
            crate::serve::websocket::block_on_registry(move |registry| async move {
                registry.join_channel(&connection, &channel).await
            });
            Ok(Value::Null)
        })),
    );

    // ws_leave(channel) - Remove the connection whose handler is running from
    // a channel.
    env.define(
        "ws_leave".to_string(),
        Value::NativeFunction(NativeFunction::new("ws_leave", Some(1), |args| {
            let channel = string_arg(args, 0, "ws_leave", "channel")?;
            let connection = current_ws_connection("ws_leave")?;
            crate::serve::websocket::block_on_registry(move |registry| async move {
                registry.leave_channel(&connection, &channel).await
            });
            Ok(Value::Null)
        })),
    );

    // ws_clients() - Ids of every connection on this process.
    env.define(
        "ws_clients".to_string(),
        Value::NativeFunction(NativeFunction::new("ws_clients", Some(0), |_args| {
            let ids = crate::serve::websocket::block_on_registry(|registry| async move {
                registry.connection_ids().await
            })
            .unwrap_or_default();
            Ok(strings_to_array(ids.into_iter().map(|id| id.to_string())))
        })),
    );

    // ws_clients_in(channel) - Ids of the connections on this process that
    // joined `channel`.
    env.define(
        "ws_clients_in".to_string(),
        Value::NativeFunction(NativeFunction::new("ws_clients_in", Some(1), |args| {
            let channel = string_arg(args, 0, "ws_clients_in", "channel")?;
            let ids = crate::serve::websocket::block_on_registry(move |registry| async move {
                registry.get_channel_ids(&channel).await
            })
            .unwrap_or_default();
            Ok(strings_to_array(ids.into_iter().map(|id| id.to_string())))
        })),
    );

    // ws_close(connection_id, reason) - Close a specific connection, on this
    // process or (through the realtime bus) on the one that holds it.
    env.define(
        "ws_close".to_string(),
        Value::NativeFunction(NativeFunction::new("ws_close", Some(2), |args| {
            let connection_id = string_arg(args, 0, "ws_close", "connection_id")?;
            let reason = string_arg(args, 1, "ws_close", "reason")?;
            let uuid: uuid::Uuid = connection_id.parse().map_err(|_| "Invalid UUID format")?;
            let target = crate::serve::realtime::Target::WsClose {
                conn: connection_id,
            };
            if connection_is_here(uuid) {
                crate::serve::realtime::deliver_local(&target, &reason);
            } else {
                crate::serve::realtime::publish(target, &reason);
            }
            Ok(Value::Null)
        })),
    );

    // ws_count(opts?) - Number of connections on this process; with
    // {"cluster": true}, plus those the other instances reported at their
    // last heartbeat.
    env.define(
        "ws_count".to_string(),
        Value::NativeFunction(NativeFunction::new_auto_invocable(
            "ws_count",
            None,
            |args| {
                arity_between(args, 0, 1, "ws_count(opts?)")?;
                let cluster = bool_option(args.first(), "ws_count", "cluster")?;
                let count =
                    crate::serve::websocket::block_on_registry(move |registry| async move {
                        if cluster {
                            registry.cluster_connection_count().await
                        } else {
                            registry.connection_count().await
                        }
                    })
                    .unwrap_or(0);
                Ok(Value::Int(count as i64))
            },
        )),
    );

    // ws_list_presence(channel) - Get all users in a room
    // Returns: [{ user_id, metas: [{ connection_id, state, phx_ref, online_at, ...extra }] }, ...]
    env.define(
        "ws_list_presence".to_string(),
        Value::NativeFunction(NativeFunction::new("ws_list_presence", Some(1), |args| {
            let channel = string_arg(args, 0, "ws_list_presence", "channel")?;
            let presences =
                crate::serve::websocket::block_on_registry(move |registry| async move {
                    registry.list_presence(&channel).await
                })
                .unwrap_or_default();
            let result: Vec<Value> = presences.iter().map(presence_to_value).collect();
            Ok(Value::Array(Rc::new(RefCell::new(result))))
        })),
    );

    // ws_presence_count(channel) - Get user count in a room (unique users, not connections)
    env.define(
        "ws_presence_count".to_string(),
        Value::NativeFunction(NativeFunction::new("ws_presence_count", Some(1), |args| {
            let channel = string_arg(args, 0, "ws_presence_count", "channel")?;
            let count = crate::serve::websocket::block_on_registry(move |registry| async move {
                registry.presence_count(&channel).await
            })
            .unwrap_or(0);
            Ok(Value::Int(count as i64))
        })),
    );

    // ws_get_presence(channel, user_id) - Get specific user's presence in a room
    // Returns: { user_id, metas: [...] } or nil
    env.define(
        "ws_get_presence".to_string(),
        Value::NativeFunction(NativeFunction::new("ws_get_presence", Some(2), |args| {
            let channel = string_arg(args, 0, "ws_get_presence", "channel")?;
            let user_id = string_arg(args, 1, "ws_get_presence", "user_id")?;
            let presence = crate::serve::websocket::block_on_registry(move |registry| async move {
                registry.get_user_presence(&channel, &user_id).await
            })
            .flatten();
            Ok(presence
                .as_ref()
                .map(presence_to_value)
                .unwrap_or(Value::Null))
        })),
    );
}

#[cfg(test)]
mod body_base64_tests {
    use super::*;

    fn hash(pairs: Vec<(&str, Value)>) -> Value {
        let mut map = crate::interpreter::value::HashPairs::default();
        for (k, v) in pairs {
            map.insert(HashKey::String(k.into()), v);
        }
        Value::Hash(Rc::new(RefCell::new(map)))
    }

    #[test]
    fn body_base64_decodes_to_binary() {
        use base64::Engine as _;
        let payload = b"%PDF-1.7 \x00\x01\x02 binary";
        let b64 = base64::engine::general_purpose::STANDARD.encode(payload);
        let response = hash(vec![
            ("status", Value::Int(200)),
            ("body_base64", Value::String(b64.into())),
        ]);
        let (status, _, body) = extract_response(response);
        assert_eq!(status, 200);
        assert_eq!(&body[..], payload);
    }

    #[test]
    fn body_base64_wins_over_plain_body() {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"BIN");
        let response = hash(vec![
            ("body", Value::String("text".into())),
            ("body_base64", Value::String(b64.into())),
        ]);
        let (_, _, body) = extract_response(response);
        assert_eq!(&body[..], b"BIN", "body_base64 deterministically wins");
    }

    #[test]
    fn a_bytes_body_goes_out_as_it_is() -> Result<(), String> {
        soli_bytes::register_bytes_class(&mut Environment::new());
        let payload: Vec<u8> = (0..=255).collect();
        let bytes = soli_bytes::from_slice(&payload)?;

        // Alone, in a hash, and in a hash something else still holds.
        let shared = hash(vec![("body", bytes.clone())]);
        for response in [bytes.clone(), hash(vec![("body", bytes)]), shared.clone()] {
            let (_, headers, body) = extract_response(response);
            assert_eq!(&body[..], payload);
            assert_eq!(
                headers,
                [(
                    "Content-Type".to_string(),
                    "application/octet-stream".to_string()
                )]
            );
        }
        drop(shared);
        Ok(())
    }

    #[test]
    fn raw_body_is_the_request_byte_for_byte() -> Result<(), String> {
        soli_bytes::register_bytes_class(&mut Environment::new());
        let sent = Bytes::from_static(b"\x00\xff\xfe");
        set_raw_body(Some(RawBody::Binary(sent.clone())));
        assert_eq!(soli_bytes::contents(&raw_body()?), Some(sent.to_vec()));
        set_raw_body(Some(RawBody::Text("é".into())));
        assert_eq!(
            soli_bytes::contents(&raw_body()?),
            Some("é".as_bytes().to_vec())
        );
        // An empty body is a Bytes of no byte, not nil.
        set_raw_body(Some(RawBody::Text(SoliStr::new())));
        assert_eq!(soli_bytes::contents(&raw_body()?), Some(Vec::new()));
        set_raw_body(None);
        assert_eq!(raw_body()?, Value::Null);
        Ok(())
    }

    #[test]
    fn invalid_base64_yields_empty_body() {
        let response = hash(vec![(
            "body_base64",
            Value::String("not!!valid@@base64".into()),
        )]);
        let (_, _, body) = extract_response(response);
        assert!(body.is_empty());
    }
}

#[cfg(test)]
mod nested_param_tests {
    use super::*;

    fn nested(query: &str) -> Value {
        let pairs = parse_query_pairs::<SoliStr>(query);
        Value::Hash(Rc::new(RefCell::new(nest_query_pairs(pairs))))
    }

    fn get(value: &Value, key: &str) -> Value {
        let Value::Hash(h) = value else {
            panic!("expected hash, got {:?}", value)
        };
        h.borrow()
            .get(&crate::interpreter::value::StrKey(key))
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn as_str(value: &Value) -> String {
        match value {
            Value::String(s) => s.to_string(),
            other => panic!("expected string, got {:?}", other),
        }
    }

    #[test]
    fn flat_keys_stay_flat() {
        let v = nested("title=Hello&body=World");
        assert_eq!(as_str(&get(&v, "title")), "Hello");
        assert_eq!(as_str(&get(&v, "body")), "World");
    }

    /// Without a bracket in any key, the pairs skip the tree. They read as they
    /// would through it, in the same order.
    #[test]
    fn flat_keys_read_the_same_without_the_tree() {
        let query = "b=1&a=2&b=3&c&d=%2B+x&e=%ff+y&=f&%C3%A9=g";
        let read = |query: &str| -> Vec<String> {
            let nested = nest_query_pairs(parse_query_pairs::<SoliStr>(query));
            let entries = nested.iter();
            entries.map(|(k, v)| format!("{k:?} = {v:?}")).collect()
        };
        let flat = read(query);
        assert_eq!(flat.len(), 7, "{flat:?}");
        let mut through_the_tree = read(&format!("{query}&z[y]=1"));
        assert_eq!(through_the_tree.len(), 8);
        through_the_tree.pop();
        assert_eq!(flat, through_the_tree);

        let v = nested(query);
        assert_eq!(as_str(&get(&v, "b")), "3", "the last one wins");
        assert_eq!(as_str(&get(&v, "c")), "");
        assert_eq!(as_str(&get(&v, "d")), "+ x");
        assert_eq!(as_str(&get(&v, "e")), "%ff+y", "not text: as it was sent");
        assert_eq!(as_str(&get(&v, "é")), "g");
    }

    #[test]
    fn bracket_keys_nest_into_hashes() {
        let v = nested("post%5Btitle%5D=Hi&post%5Bauthor%5D%5Bname%5D=Ada");
        let post = get(&v, "post");
        assert_eq!(as_str(&get(&post, "title")), "Hi");
        assert_eq!(as_str(&get(&get(&post, "author"), "name")), "Ada");
    }

    #[test]
    fn empty_brackets_build_ordered_arrays() {
        let v = nested("tags%5B%5D=a&tags%5B%5D=b&tags%5B%5D=c");
        let Value::Array(items) = get(&v, "tags") else {
            panic!("expected array")
        };
        let items: Vec<String> = items.borrow().iter().map(as_str).collect();
        assert_eq!(items, vec!["a", "b", "c"]);
    }

    #[test]
    fn array_of_hashes_rack_grouping() {
        // items[][sku]=a&items[][qty]=1&items[][sku]=b → two hashes.
        let v = nested("items%5B%5D%5Bsku%5D=a&items%5B%5D%5Bqty%5D=1&items%5B%5D%5Bsku%5D=b");
        let Value::Array(items) = get(&v, "items") else {
            panic!("expected array")
        };
        let items = items.borrow();
        assert_eq!(items.len(), 2);
        assert_eq!(as_str(&get(&items[0], "sku")), "a");
        assert_eq!(as_str(&get(&items[0], "qty")), "1");
        assert_eq!(as_str(&get(&items[1], "sku")), "b");
    }

    #[test]
    fn numeric_segments_are_hash_keys() {
        let v = nested("items%5B0%5D%5Bsku%5D=a&items%5B1%5D%5Bsku%5D=b");
        let items = get(&v, "items");
        assert_eq!(as_str(&get(&get(&items, "0"), "sku")), "a");
        assert_eq!(as_str(&get(&get(&items, "1"), "sku")), "b");
    }

    #[test]
    fn malformed_and_overdeep_keys_stay_flat() {
        // Unbalanced bracket.
        let v = nested("a%5Bb=1");
        assert_eq!(as_str(&get(&v, "a[b")), "1");
        // Leading bracket (no base name).
        let v = nested("%5Bb%5D=1");
        assert_eq!(as_str(&get(&v, "[b]")), "1");
        // Over the depth cap.
        let deep = format!("a{}=x", "%5Bb%5D".repeat(40));
        let v = nested(&deep);
        let flat_key = format!("a{}", "[b]".repeat(40));
        assert_eq!(as_str(&get(&v, &flat_key)), "x");
    }

    #[test]
    fn an_overdeep_key_is_refused_without_building_its_segments() {
        // Four million `[]` in an 8 MiB body: refused at the cap, where it used
        // to build every segment first.
        let hostile = format!("a{}", "[]".repeat(1_000_000));
        assert!(parse_bracket_key(&hostile).is_none());
        // The cap itself is unchanged: base + 31 brackets nest, one more stays flat.
        let at_cap = format!("a{}", "[b]".repeat(MAX_PARAM_DEPTH - 1));
        assert_eq!(
            parse_bracket_key(&at_cap).map(|segs| segs.len()),
            Some(MAX_PARAM_DEPTH)
        );
        let past_cap = format!("a{}", "[b]".repeat(MAX_PARAM_DEPTH));
        assert!(parse_bracket_key(&past_cap).is_none());
    }

    #[test]
    fn type_conflict_last_wins() {
        let v = nested("a=1&a%5Bb%5D=2");
        assert_eq!(as_str(&get(&get(&v, "a"), "b")), "2");
    }

    #[test]
    fn request_hash_shares_the_large_body_with_the_worker_until_mutation() {
        let body = SoliStr::from("é".repeat(4096));
        let (req, _) = build_request_hash_with_parsed(
            "POST",
            "/upload",
            HashMap::new(),
            vec![],
            HashPairs::default(),
            crate::interpreter::value::empty_hash(),
            body.clone(),
            ParsedBody::default(),
            "",
        );
        let Value::String(mut text) = get(&req, "body") else {
            panic!("missing body")
        };
        assert_eq!(text.as_ptr(), body.as_ptr());
        text.push('!');
        assert_eq!(body.len(), 8192);
        assert_eq!(get(&req, "body"), Value::String(body));
    }

    #[test]
    fn all_params_shares_rc_when_only_route_params() {
        let mut route = HashMap::new();
        route.insert("id".into(), "42".into());
        let (req, all) = build_request_hash_with_parsed(
            "GET",
            "/show/42",
            route,
            vec![],
            HashPairs::default(),
            Value::Hash(Rc::new(RefCell::new(HashPairs::default()))),
            "",
            ParsedBody::default(),
            "",
        );
        let Value::Hash(req_h) = req else {
            panic!("req")
        };
        let params = req_h
            .borrow()
            .get(&crate::interpreter::value::StrKey("params"))
            .cloned()
            .expect("params");
        match (&all, &params) {
            (Value::Hash(a), Value::Hash(b)) => assert!(
                Rc::ptr_eq(a, b),
                "all should be the same hash as route params"
            ),
            _ => panic!("expected hashes"),
        }
        assert_eq!(as_str(&get(&all, "id")), "42");
    }

    #[test]
    fn all_params_merges_route_and_query() {
        let mut route = HashMap::new();
        route.insert("id".into(), "42".into());
        let (_req, all) = build_request_hash_with_parsed(
            "GET",
            "/show/42",
            route,
            vec![("q".into(), "hello".into())],
            HashPairs::default(),
            Value::Hash(Rc::new(RefCell::new(HashPairs::default()))),
            "",
            ParsedBody::default(),
            "",
        );
        assert_eq!(as_str(&get(&all, "id")), "42");
        assert_eq!(as_str(&get(&all, "q")), "hello");
    }

    /// `req["query"]["page"]`, as the docs write it, on a URL without a query.
    #[test]
    fn a_request_without_params_has_empty_hashes_to_read_them_from() {
        let (req, all) = build_request_hash_with_parsed(
            "GET",
            "/",
            HashMap::new(),
            vec![],
            HashPairs::default(),
            crate::interpreter::value::empty_hash(),
            "",
            ParsedBody::default(),
            "",
        );
        for field in ["params", "query", "all"] {
            let Value::Hash(pairs) = get(&req, field) else {
                panic!("req[{field:?}] is not a hash")
            };
            assert!(pairs.borrow().is_empty(), "{field}");
        }
        assert!(matches!(all, Value::Hash(_)));
    }
}

#[cfg(test)]
mod default_content_type_tests {
    use super::*;

    /// The documented idiom `{"status": 422, "body": json_stringify(errors)}`
    /// used to go out with no `Content-Type` at all.
    #[test]
    fn a_json_body_gets_a_json_content_type() {
        let mut headers = Vec::new();
        default_content_type(&mut headers, br#"{"errors":[]}"#, false);
        assert_eq!(
            headers,
            vec![(
                "Content-Type".to_string(),
                "application/json; charset=utf-8".to_string()
            )]
        );
    }

    #[test]
    fn an_array_body_is_json_too() {
        let mut headers = Vec::new();
        default_content_type(&mut headers, b"  [1, 2, 3]", false);
        assert!(headers[0].1.starts_with("application/json"));
    }

    /// Plain text, not HTML: defaulting an unlabelled body to HTML is exactly
    /// what makes a sniffed response dangerous.
    #[test]
    fn a_non_json_body_defaults_to_plain_text() {
        let mut headers = Vec::new();
        default_content_type(&mut headers, b"<script>alert(1)</script>", false);
        assert_eq!(headers[0].1, "text/plain; charset=utf-8");
    }

    /// A handler that set its own type keeps it.
    #[test]
    fn an_explicit_content_type_is_never_overridden() {
        let mut headers = vec![("content-type".to_string(), "text/html".to_string())];
        default_content_type(&mut headers, b"<h1>hi</h1>", false);
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].1, "text/html");
    }

    /// An empty body needs no type (204s, HEAD responses).
    #[test]
    fn an_empty_body_gets_no_header() {
        let mut headers = Vec::new();
        default_content_type(&mut headers, b"", false);
        assert!(headers.is_empty());
    }
}

#[cfg(test)]
mod parse_json_body_tests {
    use super::parse_json_body;

    /// A hostile request body must not abort the worker: the parser rejects
    /// it, and the request path turns that error into `None`. (Moved here
    /// from value.rs when the parser went to soli-core, which cannot see
    /// this module.)
    #[test]
    fn a_deeply_nested_body_is_none_not_an_abort() {
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        assert!(parse_json_body(&deep).is_none());
        assert!(parse_json_body("{\"a\":[1,{\"b\":[2,3]}]}").is_some());
    }
}
