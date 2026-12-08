use crate::interpreter::builtins::server::{
    register_route_with_middleware, register_route_with_name,
};
use crate::interpreter::environment::Environment;
use crate::interpreter::value::{NativeFunction, Value};
use std::cell::RefCell;
use std::collections::HashMap;

/// Compose a Rails-style route name from the ancestor chain plus the
/// current segment. `prefix` is the underscore-joined chain of singular
/// ancestor names (empty at the top level).
fn compose_name(prefix: &str, segment: &str) -> String {
    if prefix.is_empty() {
        segment.to_string()
    } else {
        format!("{}_{}", prefix, segment)
    }
}

/// Extract middleware values from a value (array of middleware names).
/// Looks up each middleware name in the global middleware registry.
fn extract_middleware_from_value(value: &Value) -> Vec<Value> {
    let mut middleware = Vec::new();

    if let Value::String(name) = value {
        // Single middleware name as string
        match crate::serve::get_middleware_by_name(name) {
            Some(mw) => {
                if mw.global_only {
                    eprintln!(
                        "Warning: Middleware '{}' is global_only and cannot be scoped",
                        name
                    );
                } else {
                    middleware.push(mw.handler.clone());
                }
            }
            _ => {
                eprintln!("Warning: Middleware '{}' not found", name);
            }
        }
    } else if let Value::Array(arr) = value {
        for item in arr.borrow().iter() {
            if let Value::String(name) = item {
                // Look up the middleware function by name
                match crate::serve::get_middleware_by_name(name) {
                    Some(mw) => {
                        if mw.global_only {
                            eprintln!(
                                "Warning: Middleware '{}' is global_only and cannot be scoped",
                                name
                            );
                        } else {
                            middleware.push(mw.handler.clone());
                        }
                    }
                    _ => {
                        eprintln!("Warning: Middleware '{}' not found", name);
                    }
                }
            } else {
                // If it's already a function value, use it directly
                middleware.push(item.clone());
            }
        }
    }

    middleware
}

/// Extract middleware names from a value (string or array of strings).
fn extract_middleware_names(value: &Value) -> Vec<String> {
    let mut names = Vec::new();
    if let Value::String(name) = value {
        names.push(name.to_string());
    } else if let Value::Array(arr) = value {
        for item in arr.borrow().iter() {
            if let Value::String(name) = item {
                names.push(name.to_string());
            }
        }
    }
    names
}

// Global registries
thread_local! {
    // Map "controller_name" -> "action_name" -> FunctionValue
    #[allow(clippy::missing_const_for_thread_local)]
    pub static CONTROLLERS: RefCell<HashMap<String, HashMap<String, Value>>> = RefCell::new(HashMap::new());

    // Routing context stack
    #[allow(clippy::missing_const_for_thread_local)]
    static ROUTER_CONTEXT: RefCell<Vec<RouterScope>> = RefCell::new(vec![RouterScope::default()]);

    // The `openapi(name, options, block)` document the routes being declared
    // belong to. Kept beside the scope stack rather than in it: documents do
    // not nest, and every other scope (namespace, member, middleware) is
    // simply inside or outside one.
    static OPENAPI_SCOPE: RefCell<Option<std::sync::Arc<crate::interpreter::builtins::server::OpenApiDoc>>> =
        const { RefCell::new(None) };
}

/// The `openapi(...)` document a route registered now belongs to, if any.
pub fn current_openapi_doc(
) -> Option<std::sync::Arc<crate::interpreter::builtins::server::OpenApiDoc>> {
    OPENAPI_SCOPE.with(|scope| scope.borrow().clone())
}

/// `openapi(name, …)`: a new document with default settings. The name
/// becomes a URL segment, so it is kept to letters, digits, `-` and `_`.
fn new_openapi_doc(
    name: &Value,
) -> Result<crate::interpreter::builtins::server::OpenApiDoc, String> {
    let Value::String(name) = name else {
        return Err(format!(
            "openapi: the document name must be a string, got {}",
            name.type_name()
        ));
    };
    let name = name.to_string();
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid {
        return Err(format!(
            "openapi: \"{name}\" is not a document name: use letters, digits, `-` and `_` \
             (it is served at /openapi/<name>.json)"
        ));
    }
    Ok(crate::interpreter::builtins::server::OpenApiDoc {
        title: name.clone(),
        name,
        version: "1.0.0".to_string(),
        description: None,
        public: false,
        servers: Vec::new(),
    })
}

/// `"servers"`: a URL, a list of URLs, or a list of
/// `{"url": …, "description": …}` hashes (a single hash is accepted too).
/// Blank URLs are skipped.
fn parse_openapi_servers(
    value: &Value,
) -> Result<Vec<crate::interpreter::builtins::server::OpenApiServer>, String> {
    use crate::interpreter::builtins::server::OpenApiServer;
    fn one(item: &Value) -> Result<Option<OpenApiServer>, String> {
        match item {
            Value::String(url) => {
                let url = url.trim();
                Ok((!url.is_empty()).then(|| OpenApiServer {
                    url: url.to_string(),
                    description: None,
                }))
            }
            Value::Hash(hash) => {
                let mut url = None;
                let mut description = None;
                for (key, value) in hash.borrow().iter() {
                    let key = match key {
                        crate::interpreter::value::HashKey::String(s) => s.to_string(),
                        other => format!("{other:?}"),
                    };
                    match (key.as_str(), value) {
                        ("url", Value::String(s)) => url = Some(s.trim().to_string()),
                        ("description", Value::String(s)) => {
                            let s = s.trim();
                            if !s.is_empty() {
                                description = Some(s.to_string());
                            }
                        }
                        ("description", Value::Null) => {}
                        ("url" | "description", other) => {
                            return Err(format!(
                                "openapi: a server's \"{key}\" must be a string, got {}",
                                other.type_name()
                            ))
                        }
                        (other, _) => {
                            return Err(format!(
                                "openapi: unknown server key \"{other}\" (known: url, description)"
                            ))
                        }
                    }
                }
                Ok(url
                    .filter(|u| !u.is_empty())
                    .map(|url| OpenApiServer { url, description }))
            }
            Value::Null => Ok(None),
            other => Err(format!(
                "openapi: \"servers\" entries must be URL strings or \
                 {{\"url\": …, \"description\": …}} hashes, got {}",
                other.type_name()
            )),
        }
    }
    match value {
        Value::Array(items) => {
            let mut servers = Vec::new();
            for item in items.borrow().iter() {
                servers.extend(one(item)?);
            }
            Ok(servers)
        }
        other => Ok(one(other)?.into_iter().collect()),
    }
}

/// Apply `{"title": …, "version": …, "description": …, "public": …, "servers": …}`.
fn apply_openapi_options(
    doc: &mut crate::interpreter::builtins::server::OpenApiDoc,
    options: &Value,
) -> Result<(), String> {
    let Value::Hash(options) = options else {
        return Err(format!(
            "openapi: options must be a hash, got {}",
            options.type_name()
        ));
    };
    for (key, value) in options.borrow().iter() {
        let key = match key {
            crate::interpreter::value::HashKey::String(s) => s.to_string(),
            other => format!("{other:?}"),
        };
        match (key.as_str(), value) {
            ("title", Value::String(s)) => doc.title = s.to_string(),
            ("version", Value::String(s)) => doc.version = s.to_string(),
            ("description", Value::String(s)) => doc.description = Some(s.to_string()),
            ("public", Value::Bool(b)) => doc.public = *b,
            ("servers", value) => doc.servers = parse_openapi_servers(value)?,
            ("title" | "version" | "description", other) => {
                return Err(format!(
                    "openapi: \"{key}\" must be a string, got {}",
                    other.type_name()
                ))
            }
            ("public", other) => {
                return Err(format!(
                    "openapi: \"public\" must be true or false, got {}",
                    other.type_name()
                ))
            }
            (other, _) => {
                return Err(format!(
                "openapi: unknown option \"{other}\" (known: title, version, description, public, servers)"
            ))
            }
        }
    }
    Ok(())
}

/// Run `routes` with every path under `prefix`: an engine's, under its mount.
pub fn with_path_prefix<T>(prefix: &str, routes: impl FnOnce() -> T) -> T {
    let prefix = prefix.trim_matches('/');
    let depth = ROUTER_CONTEXT.with(|ctx| {
        let mut stack = ctx.borrow_mut();
        let depth = stack.len();
        stack.push(RouterScope {
            path_prefix: format!("/{prefix}"),
            ..RouterScope::default()
        });
        depth
    });
    let result = routes();
    ROUTER_CONTEXT.with(|ctx| ctx.borrow_mut().truncate(depth));
    result
}

/// Reset router context for hot reload.
/// Clears the context stack and reinitializes with a default scope.
pub fn reset_router_context() {
    ROUTER_CONTEXT.with(|ctx| {
        let mut stack = ctx.borrow_mut();
        stack.clear();
        stack.push(RouterScope::default());
    });
    OPENAPI_SCOPE.with(|scope| *scope.borrow_mut() = None);
}

#[derive(Clone)]
struct RouterScope {
    path_prefix: String,           // Current URL prefix (e.g. "/users/:user_id")
    controller: Option<String>,    // Current controller context
    is_member: bool,               // Are we inside a member block?
    is_collection: bool,           // Are we inside a collection block?
    middleware: Vec<Value>,        // Active middleware
    middleware_names: Vec<String>, // Middleware names for worker thread transfer
    /// Underscore-joined chain of singular ancestor resource names — used to
    /// build Rails-style route names for nested resources (e.g. `post_comment`
    /// from `resources("posts") do resources("comments") end`).
    name_prefix: String,
    /// Slash-joined chain of enclosing `namespace` names ("api/v1"): the
    /// controller directory `resources` inside them route to
    /// (`api/v1/posts#index`).
    module_prefix: String,
}

impl Default for RouterScope {
    fn default() -> Self {
        Self {
            path_prefix: "/".to_string(),
            controller: None,
            is_member: false,
            is_collection: false,
            middleware: Vec::new(),
            middleware_names: Vec::new(),
            name_prefix: String::new(),
            module_prefix: String::new(),
        }
    }
}

/// Register a controller action for lookup.
pub fn register_controller_action(controller: &str, action: &str, handler: Value) {
    CONTROLLERS.with(|c| {
        c.borrow_mut()
            .entry(controller.to_string())
            .or_default()
            .insert(action.to_string(), handler);
    });
}

/// Get all controller actions (for propagating to workers).
pub fn get_controllers() -> HashMap<String, HashMap<String, Value>> {
    CONTROLLERS.with(|c| c.borrow().clone())
}

/// Set controller actions in current thread (for worker initialization).
pub fn set_controllers(controllers: HashMap<String, HashMap<String, Value>>) {
    CONTROLLERS.with(|c| *c.borrow_mut() = controllers);
}

/// Resolve "controller#action" or "action" to a function value.
/// This is used by WebSocket handlers to look up the handler function.
pub fn resolve_handler(
    action_str: &str,
    current_controller: Option<&str>,
) -> Result<Value, String> {
    let (controller, action) = if let Some((c, a)) = action_str.split_once('#') {
        (c, a)
    } else if let Some(c) = current_controller {
        (c, action_str)
    } else {
        return Err(format!(
            "No controller specified for action '{}'",
            action_str
        ));
    };

    CONTROLLERS.with(|c| {
        let controllers = c.borrow();
        if let Some(actions) = controllers.get(controller) {
            if let Some(handler) = actions.get(action) {
                return Ok(handler.clone());
            }
        }
        Err(format!(
            "Action '{}' not found in controller '{}'",
            action, controller
        ))
    })
}

pub fn register_router_builtins(env: &mut Environment) {
    // router_resource_enter(name, options)
    env.define(
        "router_resource_enter".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "router_resource_enter",
            Some(2),
            |args| {
                let name = match &args[0] {
                    Value::String(s) => s.clone(),
                    _ => return Err("Expected string for resource name".to_string()),
                };

                // Options (optional hash) - ignored for now

                ROUTER_CONTEXT.with(|ctx| {
                    let mut stack = ctx.borrow_mut();
                    let current = stack.last().unwrap().clone();

                    let base_path = if current.path_prefix == "/" {
                        format!("/{}", name)
                    } else {
                        format!("{}/{}", current.path_prefix, name)
                    };

                    // The controller is the resource name, in the directory of
                    // any enclosing namespace (`api/v1/posts`).
                    let controller = if current.module_prefix.is_empty() {
                        name.to_string()
                    } else {
                        format!("{}/{}", current.module_prefix, name)
                    };
                    let middleware = current.middleware.clone();
                    let mw_names = current.middleware_names.clone();

                    // Rails-style names. `name` is the plural collection segment
                    // (e.g. "posts"); `singular` is the member segment ("post").
                    // Names compose with any ancestor name_prefix so nested
                    // resources get `post_comment_path` etc. Only the routes
                    // that have a Rails-style helper get a name — the POST/PUT/
                    // PATCH/DELETE variants share the GET name's path so we
                    // intentionally leave them unnamed (calling `post_path(p)`
                    // returns the same string regardless of HTTP verb intent).
                    let singular = crate::inflect::singularize(&name);
                    let collection_name = compose_name(&current.name_prefix, &name);
                    let member_name = compose_name(&current.name_prefix, &singular);
                    let new_name = compose_name(&current.name_prefix, &format!("new_{}", singular));
                    let edit_name =
                        compose_name(&current.name_prefix, &format!("edit_{}", singular));

                    // Register standard routes immediately
                    // Index: GET base_path → `<plural>_path`
                    let handler_name = format!("{}#index", controller);
                    register_route_with_name(
                        "GET",
                        &base_path,
                        handler_name,
                        Some(collection_name),
                        middleware.clone(),
                        mw_names.clone(),
                    );

                    // Create: POST base_path (unnamed — same path as index)
                    let handler_name = format!("{}#create", controller);
                    register_route_with_middleware(
                        "POST",
                        &base_path,
                        handler_name,
                        middleware.clone(),
                        mw_names.clone(),
                    );

                    // New: GET base_path/new → `new_<singular>_path`
                    let handler_name = format!("{}#new", controller);
                    register_route_with_name(
                        "GET",
                        &format!("{}/new", base_path),
                        handler_name,
                        Some(new_name),
                        middleware.clone(),
                        mw_names.clone(),
                    );

                    // Member routes base path
                    let member_path = format!("{}/:id", base_path);

                    // Show: GET member_path → `<singular>_path`
                    let handler_name = format!("{}#show", controller);
                    register_route_with_name(
                        "GET",
                        &member_path,
                        handler_name,
                        Some(member_name),
                        middleware.clone(),
                        mw_names.clone(),
                    );

                    // Update: PUT/PATCH member_path, plus POST member_path/update
                    // alias so HTML forms (which can't natively PUT/PATCH) can reach it.
                    let handler_name = format!("{}#update", controller);
                    register_route_with_middleware(
                        "PUT",
                        &member_path,
                        handler_name.clone(),
                        middleware.clone(),
                        mw_names.clone(),
                    );
                    register_route_with_middleware(
                        "PATCH",
                        &member_path,
                        handler_name.clone(),
                        middleware.clone(),
                        mw_names.clone(),
                    );
                    register_route_with_middleware(
                        "POST",
                        &format!("{}/update", member_path),
                        handler_name,
                        middleware.clone(),
                        mw_names.clone(),
                    );

                    // Destroy: DELETE member_path, plus POST member_path/delete
                    // alias for HTML form compatibility.
                    let handler_name = format!("{}#destroy", controller);
                    register_route_with_middleware(
                        "DELETE",
                        &member_path,
                        handler_name.clone(),
                        middleware.clone(),
                        mw_names.clone(),
                    );
                    register_route_with_middleware(
                        "POST",
                        &format!("{}/delete", member_path),
                        handler_name,
                        middleware.clone(),
                        mw_names.clone(),
                    );

                    // Edit: GET member_path/edit → `edit_<singular>_path`
                    let handler_name = format!("{}#edit", controller);
                    register_route_with_name(
                        "GET",
                        &format!("{}/edit", member_path),
                        handler_name,
                        Some(edit_name),
                        middleware.clone(),
                        mw_names.clone(),
                    );

                    // Push new scope for nested resources
                    // Child base: /users/:user_id
                    // Simple singularization: remove trailing 's' or append '_id' to full name
                    let param_name = format!("{}_id", singular);

                    let child_path = format!("{}/:{}", base_path, param_name);
                    let child_name_prefix = compose_name(&current.name_prefix, &singular);

                    stack.push(RouterScope {
                        path_prefix: child_path,
                        controller: Some(controller.to_string()),
                        is_member: false,
                        is_collection: false,
                        middleware: current.middleware.clone(),
                        middleware_names: current.middleware_names.clone(),
                        name_prefix: child_name_prefix,
                        module_prefix: current.module_prefix.clone(),
                    });
                });

                Ok(Value::Null)
            },
        )),
    );

    // router_resource_exit()
    env.define(
        "router_resource_exit".to_string(),
        Value::NativeFunction(NativeFunction::new("router_resource_exit", Some(0), |_| {
            ROUTER_CONTEXT.with(|ctx| {
                ctx.borrow_mut().pop();
            });
            Ok(Value::Null)
        })),
    );

    // router_match(method, path, action, name?)
    // Variadic so the DSL can pass a 4th `name` arg for `*_path` / `*_url`
    // helper generation while older callers continue to pass 3.
    env.define(
        "router_match".to_string(),
        Value::NativeFunction(NativeFunction::new("router_match", None, |args| {
            if args.len() < 3 || args.len() > 4 {
                return Err(format!(
                    "router_match expects 3 or 4 arguments, got {}",
                    args.len()
                ));
            }
            let method = args[0].to_string().to_uppercase();
            let path = args[1].to_string();
            let action = args[2].to_string();
            let name = match args.get(3) {
                Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
                _ => None,
            };

            ROUTER_CONTEXT.with(|ctx| {
                let stack = ctx.borrow();
                let current = stack.last().unwrap();

                // Calculate full path
                let full_path = if current.path_prefix == "/" {
                    if path.starts_with('/') {
                        path
                    } else {
                        format!("/{}", path)
                    }
                } else if path.is_empty() || path == "/" {
                    // The prefix itself: `/shop/` would answer 404 at `/shop`.
                    current.path_prefix.clone()
                } else if path.starts_with('/') {
                    // Absolute path overrides context? Or appends?
                    // Rails: match 'foo' -> prefix/foo
                    format!("{}/{}", current.path_prefix, path.trim_start_matches('/'))
                } else {
                    format!("{}/{}", current.path_prefix, path)
                };

                let handler = action.clone();
                // Pass scoped middleware from current context
                let middleware = current.middleware.clone();
                let mw_names = current.middleware_names.clone();
                register_route_with_name(
                    &method,
                    &full_path,
                    handler,
                    name.map(|s| s.to_string()),
                    middleware,
                    mw_names,
                );
                Ok(Value::Null)
            })
        })),
    );

    // router_member_enter()
    env.define(
        "router_member_enter".to_string(),
        Value::NativeFunction(NativeFunction::new("router_member_enter", Some(0), |_| {
            ROUTER_CONTEXT.with(|ctx| {
                let mut stack = ctx.borrow_mut();
                let current = stack.last().unwrap().clone();

                // The current prefix is likely the *nested* prefix (e.g. /users/:user_id).
                // We want the member prefix (e.g. /users/:id).
                let new_prefix = if let Some(idx) = current.path_prefix.rfind("/:") {
                    format!("{}/:id", &current.path_prefix[..idx])
                } else {
                    current.path_prefix.clone()
                };

                stack.push(RouterScope {
                    path_prefix: new_prefix,
                    controller: current.controller,
                    is_member: true,
                    is_collection: false,
                    middleware: current.middleware,
                    middleware_names: current.middleware_names,
                    name_prefix: current.name_prefix,
                    module_prefix: current.module_prefix.clone(),
                });
            });
            Ok(Value::Null)
        })),
    );

    // router_member_exit()
    env.define(
        "router_member_exit".to_string(),
        Value::NativeFunction(NativeFunction::new("router_member_exit", Some(0), |_| {
            ROUTER_CONTEXT.with(|ctx| {
                ctx.borrow_mut().pop();
            });
            Ok(Value::Null)
        })),
    );

    // router_collection_enter()
    env.define(
        "router_collection_enter".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "router_collection_enter",
            Some(0),
            |_| {
                ROUTER_CONTEXT.with(|ctx| {
                    let mut stack = ctx.borrow_mut();
                    let current = stack.last().unwrap().clone();

                    // Collection prefix: Remove the param.
                    // /users/:user_id -> /users
                    let new_prefix = if let Some(idx) = current.path_prefix.rfind("/:") {
                        current.path_prefix[..idx].to_string()
                    } else {
                        current.path_prefix.clone()
                    };

                    stack.push(RouterScope {
                        path_prefix: new_prefix,
                        controller: current.controller,
                        is_member: false,
                        is_collection: true,
                        middleware: current.middleware,
                        middleware_names: current.middleware_names,
                        name_prefix: current.name_prefix,
                        module_prefix: current.module_prefix.clone(),
                    });
                });
                Ok(Value::Null)
            },
        )),
    );

    // router_collection_exit()
    env.define(
        "router_collection_exit".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "router_collection_exit",
            Some(0),
            |_| {
                ROUTER_CONTEXT.with(|ctx| {
                    ctx.borrow_mut().pop();
                });
                Ok(Value::Null)
            },
        )),
    );

    // router_namespace_enter(name)
    env.define(
        "router_namespace_enter".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "router_namespace_enter",
            Some(1),
            |args| {
                let name = args[0].to_string();
                ROUTER_CONTEXT.with(|ctx| {
                    let mut stack = ctx.borrow_mut();
                    let current = stack.last().unwrap().clone();

                    let new_prefix = if current.path_prefix == "/" {
                        format!("/{}", name)
                    } else {
                        format!("{}/{}", current.path_prefix, name)
                    };

                    // `resources` inside route to the namespace's controller
                    // directory, and their helpers carry its name
                    // (`api_v1_posts_path`), so they never replace the
                    // top-level resource's.
                    let module_prefix = if current.module_prefix.is_empty() {
                        name.trim_matches('/').to_string()
                    } else {
                        format!("{}/{}", current.module_prefix, name.trim_matches('/'))
                    };
                    let name_prefix = compose_name(
                        &current.name_prefix,
                        &name.trim_matches('/').replace('/', "_"),
                    );

                    stack.push(RouterScope {
                        path_prefix: new_prefix,
                        controller: None,
                        is_member: false,
                        is_collection: false,
                        middleware: current.middleware,
                        middleware_names: current.middleware_names,
                        name_prefix,
                        module_prefix,
                    });
                });
                Ok(Value::Null)
            },
        )),
    );

    // router_middleware_scope(middleware_array)
    // Scopes subsequent routes to run the specified middleware
    env.define(
        "router_middleware_scope".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "router_middleware_scope",
            Some(1),
            |args| {
                // Extract middleware values from the argument (array of names or single name)
                let middleware_values = extract_middleware_from_value(&args[0]);
                let middleware_names_new = extract_middleware_names(&args[0]);

                ROUTER_CONTEXT.with(|ctx| {
                    let mut stack = ctx.borrow_mut();
                    let current = stack.last().unwrap().clone();

                    // Push new scope with middleware added
                    let mut new_middleware = current.middleware.clone();
                    new_middleware.extend(middleware_values);
                    let mut new_names = current.middleware_names.clone();
                    new_names.extend(middleware_names_new);

                    stack.push(RouterScope {
                        path_prefix: current.path_prefix,
                        controller: current.controller,
                        is_member: current.is_member,
                        is_collection: current.is_collection,
                        middleware: new_middleware,
                        middleware_names: new_names,
                        name_prefix: current.name_prefix,
                        module_prefix: current.module_prefix.clone(),
                    });
                });

                Ok(Value::Null)
            },
        )),
    );

    // router_namespace_exit()
    env.define(
        "router_namespace_exit".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "router_namespace_exit",
            Some(0),
            |_| {
                ROUTER_CONTEXT.with(|ctx| {
                    ctx.borrow_mut().pop();
                });
                Ok(Value::Null)
            },
        )),
    );

    // router_openapi_enter(name): the routes declared until
    // router_openapi_exit() belong to that OpenAPI document.
    env.define(
        "router_openapi_enter".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "router_openapi_enter",
            Some(1),
            |args| {
                let doc = new_openapi_doc(&args[0])?;
                OPENAPI_SCOPE.with(|scope| {
                    let mut scope = scope.borrow_mut();
                    if let Some(outer) = scope.as_ref() {
                        return Err(format!(
                            "openapi(\"{}\") inside openapi(\"{}\"): documents do not nest",
                            doc.name, outer.name
                        ));
                    }
                    *scope = Some(std::sync::Arc::new(doc));
                    Ok(Value::Null)
                })
            },
        )),
    );

    // router_openapi_options(options): the open document's settings. `nil`
    // leaves them alone.
    env.define(
        "router_openapi_options".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "router_openapi_options",
            Some(1),
            |args| {
                if matches!(args[0], Value::Null) {
                    return Ok(Value::Null);
                }
                OPENAPI_SCOPE.with(|scope| {
                    let mut scope = scope.borrow_mut();
                    let Some(current) = scope.as_ref() else {
                        return Err("openapi: options outside an openapi(...) block".to_string());
                    };
                    let mut doc = (**current).clone();
                    apply_openapi_options(&mut doc, &args[0])?;
                    *scope = Some(std::sync::Arc::new(doc));
                    Ok(Value::Null)
                })
            },
        )),
    );

    // router_openapi_exit()
    env.define(
        "router_openapi_exit".to_string(),
        Value::NativeFunction(NativeFunction::new("router_openapi_exit", Some(0), |_| {
            OPENAPI_SCOPE.with(|scope| *scope.borrow_mut() = None);
            Ok(Value::Null)
        })),
    );

    // router_middleware_scope_exit()
    env.define(
        "router_middleware_scope_exit".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "router_middleware_scope_exit",
            Some(0),
            |_| {
                ROUTER_CONTEXT.with(|ctx| {
                    ctx.borrow_mut().pop();
                });
                Ok(Value::Null)
            },
        )),
    );

    // router_websocket(path, action) - Register WebSocket route
    env.define(
        "router_websocket".to_string(),
        Value::NativeFunction(NativeFunction::new("router_websocket", Some(2), |args| {
            let path = args[0].to_string();
            let action = args[1].to_string();

            ROUTER_CONTEXT.with(|ctx| {
                let stack = ctx.borrow();
                let current = stack.last().unwrap();

                // Calculate full path
                let full_path = if current.path_prefix == "/" {
                    if path.starts_with('/') {
                        path
                    } else {
                        format!("/{}", path)
                    }
                } else if path.is_empty() || path == "/" {
                    // The prefix itself: `/shop/` would answer 404 at `/shop`.
                    current.path_prefix.clone()
                } else if path.starts_with('/') {
                    format!("{}/{}", current.path_prefix, path.trim_start_matches('/'))
                } else {
                    format!("{}/{}", current.path_prefix, path)
                };

                // Register the WebSocket route with just the path and action string
                // The handler will be looked up from CONTROLLERS when events are processed
                crate::serve::register_websocket_route(&full_path, &action);
                Ok(Value::Null)
            })
        })),
    );

    // router_live(component, action) - Register LiveView route
    // component: name of the component (e.g., "counter")
    // action: controller#action string (e.g., "live#counter")
    env.define(
        "router_live".to_string(),
        Value::NativeFunction(NativeFunction::new("router_live", Some(2), |args| {
            let component = args[0].to_string();
            let action = args[1].to_string();

            // Register the LiveView route
            crate::live::socket::register_liveview_route(&component, &action);
            Ok(Value::Null)
        })),
    );

    // router_eui(component, handler, view) - Register an EUI component: a
    // LiveView handler (`{event, params, state} -> state`) plus a view action
    // (`state -> node tree hash`) served over `/_eui/session/<component>`.
    #[cfg(feature = "eui")]
    env.define(
        "router_eui".to_string(),
        Value::NativeFunction(NativeFunction::new("router_eui", None, |args| {
            if !(3..=4).contains(&args.len()) {
                return Err(
                    "router_eui(component, handler, view, options?) takes 3 or 4 arguments"
                        .to_string(),
                );
            }
            let component = args[0].to_string();
            let handler = args[1].to_string();
            let view = args[2].to_string();
            // {"session": "required"}: refuse the socket to a client with
            // no session cookie, before `connect` runs as nobody.
            //
            // The options are gathered first and applied after, rather than
            // applied as they are read: `{"static": ...}` carries a free-form
            // value the old match could not express, and the two options have
            // to be checked against each other before either takes effect.
            let mut needs_session = false;
            let mut is_static: Option<String> = None;
            if let Some(options) = args.get(3) {
                let Value::Hash(options) = options else {
                    return Err("router_eui: options must be a hash".to_string());
                };
                for (key, value) in options.borrow().iter() {
                    let key = match key {
                        crate::interpreter::value::HashKey::String(s) => s.to_string(),
                        other => format!("{other:?}"),
                    };
                    match (key.as_str(), value.to_string().as_str()) {
                        ("session", "required") => needs_session = true,
                        ("session", "optional") => {}
                        ("session", other) => {
                            return Err(format!(
                                "router_eui: session must be \"required\" or \"optional\", got \"{other}\""
                            ))
                        }
                        // {"default": true}: the component a bare origin
                        // opens. The manifest carries one `entry` (EUI 01
                        // §2.1) and a server here carries many components,
                        // so one of them has to be what `wss://host` means.
                        ("default", "true") => {
                            crate::serve::eui::set_default(&component, false)
                        }
                        ("default", "false") => {}
                        ("default", other) => {
                            return Err(format!(
                                "router_eui: default must be true or false, got \"{other}\""
                            ))
                        }
                        // {"static": "public, max-age=60"}: this component's
                        // first render is the same for everybody, so it may
                        // also be fetched once over `GET /_eui/view/<c>` and
                        // cached — no socket, and nothing resident on this
                        // side for a reader who only reads. The value is the
                        // `Cache-Control` the application wants on it; `true`
                        // means `no-cache`, which still saves the session and
                        // revalidates against the ETag.
                        ("static", "false") => {}
                        ("static", "true") => {
                            is_static = Some("no-cache".to_string())
                        }
                        ("static", cache) => {
                            is_static = Some(
                                crate::serve::eui::snapshot::validate_cache_control(cache)?,
                            )
                        }
                        (other, _) => {
                            return Err(format!("router_eui: unknown option '{other}'"))
                        }
                    }
                }
            }
            if needs_session {
                crate::serve::eui::require_session(&component);
            }
            if let Some(cache) = is_static {
                // Said together, these two contradict each other, and the
                // honest place to say so is the line that wrote both rather
                // than a 404 at request time that nobody connects to it.
                if needs_session {
                    return Err(format!(
                        "router_eui: '{component}' cannot be both {{\"session\": \"required\"}}                          and {{\"static\": ...}}; a static view is rendered for nobody, so a                          component that needs a session has no static first render to serve"
                    ));
                }
                crate::serve::eui::allow_static(&component, &cache);
            }
            crate::live::socket::register_liveview_route(&component, &handler);
            crate::serve::eui::register_view(&component, &view);
            Ok(Value::Null)
        })),
    );

    // eui? — does the caller want frames rather than a page?
    //
    // The question a route answers in two representations has to ask, and
    // the reason it is a builtin rather than a look at `headers["accept"]`
    // in each application: which media type means EUI is the protocol's
    // business, and an application that spelled it itself would be wrong the
    // day it changes.
    #[cfg(feature = "eui")]
    env.define(
        "eui?".to_string(),
        Value::NativeFunction(NativeFunction::new("eui?", None, |_args| {
            let accept = crate::interpreter::builtins::template::current_header("accept");
            Ok(Value::Bool(crate::serve::eui::snapshot::accepts_frames(
                accept.as_deref(),
            )))
        })),
    );

    // eui_render(tree) — one render of a view hash, as a response.
    //
    // For a page that lives on an ordinary route: `/docs/:slug` keeps its
    // own URL, its own cache entry and its own params, and answers a browser
    // with HTML and a client with frames. Nothing is held between requests —
    // the encoder is built, used and dropped inside this call — so a
    // thousand readers cost a thousand cached responses and no sessions.
    //
    // The body rides as `body_base64` because Soli has no bytes type and
    // frames are not text. It is decoded once on the way out.
    #[cfg(feature = "eui")]
    env.define(
        "eui_render".to_string(),
        Value::NativeFunction(NativeFunction::new("eui_render", None, |args| {
            let Some(tree) = args.first() else {
                return Err("eui_render(tree) takes the node tree to render".to_string());
            };
            let version = crate::interpreter::builtins::template::current_query("v")
                .and_then(|v| v.parse::<u32>().ok())
                .filter(|v| (1..=1000).contains(v))
                .unwrap_or(eui_proto::PROTOCOL_VERSION)
                .min(eui_proto::PROTOCOL_VERSION);
            let inm = crate::interpreter::builtins::template::current_header("if-none-match");
            crate::serve::eui::snapshot::render_once(tree, version, inm.as_deref())
        })),
    );

    // eui_capabilities("clipboard.read", ...) — what the EUI manifest asks the
    // client for. The person still has to allow each one; nothing is granted
    // by asking.
    #[cfg(feature = "eui")]
    env.define(
        "eui_capabilities".to_string(),
        Value::NativeFunction(NativeFunction::new("eui_capabilities", None, |args| {
            let mut names = Vec::new();
            for arg in args {
                match arg {
                    Value::Array(items) => {
                        names.extend(items.borrow().iter().map(|i| i.to_string()))
                    }
                    other => names.push(other.to_string()),
                }
            }
            crate::serve::eui::manifest::request_capabilities(&names)?;
            Ok(Value::Null)
        })),
    );

    // eui_name("Demo") — what a client shows for this application: the tab
    // strip, the launcher entry, the dock tile. Without it the manifest's
    // name is the application directory's, which is a path and not a title
    // — an installed app called `demo-app` rather than `Demo`.
    #[cfg(feature = "eui")]
    env.define(
        "eui_name".to_string(),
        Value::NativeFunction(NativeFunction::new("eui_name", Some(1), |args| {
            let name = args.first().map(ToString::to_string).unwrap_or_default();
            crate::serve::eui::manifest::declare_name(&name)?;
            Ok(Value::Null)
        })),
    );

    // eui_icon("public/icon.png") — the PNG a client installs this
    // application as (EUI 01 §2.1). Without one there is nothing to put on
    // a launcher tile, so the client refuses to install the application
    // rather than giving it a picture that is not its own.
    //
    // Only for an application that does not keep its icon where one is
    // looked for anyway: `public/icon.png` and `public/images/icon.png` are
    // found without this being called at all.
    #[cfg(feature = "eui")]
    env.define(
        "eui_icon".to_string(),
        Value::NativeFunction(NativeFunction::new("eui_icon", Some(1), |args| {
            let path = args.first().map(ToString::to_string).unwrap_or_default();
            crate::serve::eui::manifest::declare_icon(&path)?;
            Ok(Value::Null)
        })),
    );

    // eui_stats() — what the previous render of this session cost, for an
    // application's own dev bar: the view and the encode in milliseconds, the
    // ops and bytes that went on the wire, the seq, the node count and the
    // four tables a session interns once. Empty outside `--dev`, and empty
    // before the first render, so a view can compose `dev_bar(eui_stats())`
    // unconditionally and ship it: what is not measured draws nothing.
    #[cfg(feature = "eui")]
    env.define(
        "eui_stats".to_string(),
        Value::NativeFunction(NativeFunction::new("eui_stats", Some(0), |_args| {
            if !crate::interpreter::builtins::template::is_dev_mode() {
                return Ok(crate::interpreter::value::empty_hash());
            }
            let Some(s) = crate::serve::eui::stats::current() else {
                return Ok(crate::interpreter::value::empty_hash());
            };
            let ms = |v: f64| Value::Float((v * 10.0).round() / 10.0);
            let n = |v: usize| Value::Int(v as i64);
            Ok(crate::interpreter::value::hash_from_pairs([
                ("event", Value::String(s.event.clone().into())),
                ("view_ms", ms(s.view_ms)),
                ("encode_ms", ms(s.encode_ms)),
                ("batches", n(s.batches)),
                ("ops", n(s.ops)),
                ("bytes", n(s.bytes)),
                ("seq", Value::Int(s.seq as i64)),
                ("nodes", n(s.nodes)),
                ("atoms", n(s.atoms)),
                ("styles", n(s.styles)),
                ("colors", n(s.colors)),
                ("chunks", n(s.chunks)),
                ("renders", Value::Int(s.renders as i64)),
            ]))
        })),
    );

    // eui_font(name, faces) — declare a font the application supplies, and
    // answer the name a style uses it by.
    //
    // A client ships two faces, sans and mono, and nothing else: it never
    // asks the machine what fonts it has, and it never fetches one from a
    // font service — that is the privacy claim of spec 08 §8, and it is
    // what makes the same text shape the same way on every screen. So a
    // face an application wants is a face the application *serves*: a
    // `.ttf` or `.otf` under `public/` or `app/assets/`, hashed and served
    // immutably from the app's own origin like every other asset.
    //
    //     eui_font("Playfair Display", ["public/fonts/playfair-400.ttf",
    //                                   "public/fonts/playfair-700.ttf"])
    //     text("A heading", {"font": "Playfair Display", "weight": "bold"})
    //
    // Each face is a path, or `{"asset": "<64 hex>"}` from `eui_asset` for
    // bytes with no file. One face per weight: `"weight"` picks among them,
    // at most eight, and the first that fits is the one drawn.
    //
    // A face from a font service — Google Fonts and the like — is
    // downloaded by the *server*, once, into `public/`: `HTTP.download` and
    // a `File.exists` guard is the whole of it. The viewer's address never
    // reaches the third party, and the bytes arrive named by their content.
    //
    // The names "sans" and "mono" replace the client's own faces instead of
    // taking a role of their own, which is what a theme's `font_sans` asset
    // means (05 §3). Declaring a name twice replaces its faces.
    //
    // Declaring any font asks clients for EUI 4; an application that
    // declares none keeps every client it had.
    #[cfg(feature = "eui")]
    env.define(
        "eui_font".to_string(),
        Value::NativeFunction(NativeFunction::new("eui_font", Some(2), |args| {
            let name = match &args[0] {
                Value::String(s) => s.to_string(),
                other => {
                    return Err(format!(
                        "eui_font() expects a name, got {}",
                        other.type_name()
                    ))
                }
            };
            let items = match &args[1] {
                Value::Array(items) => items.borrow().clone(),
                other => {
                    return Err(format!(
                        "eui_font() expects an array of faces, got {}",
                        other.type_name()
                    ))
                }
            };
            let mut faces = Vec::with_capacity(items.len());
            for item in &items {
                faces.push(match item {
                    Value::String(path) => crate::serve::eui::assets::from_file(path)?,
                    Value::Hash(map) => {
                        let hex = map
                            .borrow()
                            .get(&crate::interpreter::value::HashKey::String("asset".into()))
                            .map(|v| v.to_string())
                            .ok_or_else(|| {
                                "eui_font() face object must be {\"asset\": \"<hash>\"}".to_string()
                            })?;
                        crate::serve::eui::assets::parse_hex(&hex).ok_or_else(|| {
                            format!("eui_font() face asset must be 64 hex characters, got '{hex}'")
                        })?
                    }
                    other => {
                        return Err(format!(
                            "eui_font() expects a path or {{\"asset\": \"<hash>\"}}, got {}",
                            other.type_name()
                        ))
                    }
                });
            }
            crate::serve::eui::fonts::declare(&name, faces)?;
            Ok(Value::String(name.into()))
        })),
    );

    // eui_asset(data) — put bytes in the asset store and name them.
    //
    // A picture a view wants to draw does not have to be a file. `src` takes
    // a path under `public/` or `app/assets/` because that is where a view's
    // own pictures live, but an attachment stored in SoliDB or S3 has no path
    // and never should: promoting one back onto the server's disk just to
    // show it undoes the storage choice. This hands the bytes to the same
    // content-addressed store `from_file` fills and answers with the name the
    // client asks for them by — `{"asset": "<64 hex>"}`, which `src` takes in
    // place of a path.
    //
    // A String is read as base64 (the form `read_upload`, `uploaded_file_at`
    // and `Image.to_buffer` all speak); an array is read as raw bytes.
    //
    // Call it on every render rather than remembering what it answered. The
    // store is an LRU (256 MiB) and eviction is silent: a hash kept from an
    // earlier render can name bytes that are no longer there, and the client
    // gets a 404 and a hole where the picture was, with nothing logged. A
    // second `put` of bytes already held is a hash and a map touch.
    #[cfg(feature = "eui")]
    env.define(
        "eui_asset".to_string(),
        Value::NativeFunction(NativeFunction::new("eui_asset", Some(1), |args| {
            let bytes: Vec<u8> = match &args[0] {
                Value::String(b64) => {
                    use base64::Engine;
                    base64::engine::general_purpose::STANDARD
                        .decode(b64.trim())
                        .map_err(|e| format!("eui_asset() data is not base64: {e}"))?
                }
                Value::Array(items) => items
                    .borrow()
                    .iter()
                    .map(|v| match v {
                        Value::Int(n) if (0..=255).contains(n) => Ok(*n as u8),
                        other => Err(format!(
                            "eui_asset() expects bytes (0-255), got {}",
                            other.type_name()
                        )),
                    })
                    .collect::<Result<Vec<u8>, String>>()?,
                Value::Null => return Err("eui_asset() was given nothing to store".to_string()),
                other => {
                    return Err(format!(
                        "eui_asset() expects base64 or an array of bytes, got {}",
                        other.type_name()
                    ))
                }
            };
            let hash = crate::serve::eui::assets::put(bytes)?;
            let mut hex = String::with_capacity(64);
            for b in hash.iter() {
                use std::fmt::Write;
                let _ = write!(hex, "{b:02x}");
            }
            Ok(crate::interpreter::value::hash_from_pairs([(
                "asset",
                Value::String(hex.into()),
            )]))
        })),
    );

    // eui_score_layout / eui_score_bands / eui_score_midi / eui_score_pdf /
    // eui_score_parse —
    // the catalogue's score engraver, native (`serve::eui::score`). The
    // catalogue's `score()` and the score editor call them when they are
    // here and engrave in Soli when they are not; the two draw the same.
    #[cfg(feature = "eui")]
    {
        env.define(
            "eui_score_layout".to_string(),
            Value::NativeFunction(NativeFunction::new(
                "eui_score_layout",
                Some(3),
                crate::serve::eui::score::layout,
            )),
        );
        env.define(
            "eui_score_bands".to_string(),
            Value::NativeFunction(NativeFunction::new(
                "eui_score_bands",
                Some(4),
                crate::serve::eui::score::bands,
            )),
        );
        env.define(
            "eui_score_midi".to_string(),
            Value::NativeFunction(NativeFunction::new(
                "eui_score_midi",
                Some(2),
                crate::serve::eui::score::midi,
            )),
        );
        env.define(
            "eui_score_pdf".to_string(),
            Value::NativeFunction(NativeFunction::new(
                "eui_score_pdf",
                Some(2),
                crate::serve::eui::score::pdf,
            )),
        );
        env.define(
            "eui_score_parse".to_string(),
            Value::NativeFunction(NativeFunction::new(
                "eui_score_parse",
                Some(1),
                crate::serve::eui::score::parse,
            )),
        );
        // eui_math(src, opts) — a formula, typeset by the same module (#1261).
        env.define(
            "eui_math".to_string(),
            Value::NativeFunction(NativeFunction::new(
                "eui_math",
                Some(2),
                crate::serve::eui::score::math,
            )),
        );
    }

    // eui_wake(component) — render every other live session of an EUI
    // component, now.
    //
    // A window sees what someone else did when its own `wake` clock next
    // fires (06 §1.1) — up to a whole period late, and a period of renders
    // spent finding out that nothing happened. This is the other half: the
    // socket is bidirectional, a `Batch` is S→C, and a server that knows
    // something changed can simply say so. Call it where the change is
    // written, not on a timer.
    //
    // The session that calls it is left out: it is already rendering, and its
    // batch is on its way. Returns how many others were woken — each of those
    // is a render, so this belongs where something changed for *other people*
    // and not on every keystroke.
    //
    // The event name is the application's own, the one its `wake` handler
    // already answers: `eui_wake("chat")` posts `tick`, and
    // `eui_wake("chat", "arrived")` posts that instead.
    #[cfg(feature = "eui")]
    env.define(
        "eui_wake".to_string(),
        Value::NativeFunction(NativeFunction::new("eui_wake", None, |args| {
            let Some(component) = args.first().map(Value::to_string) else {
                return Err("eui_wake() expects a component name, e.g. eui_wake(\"chat\")".into());
            };
            let event = args
                .get(1)
                .map_or_else(|| "tick".to_string(), Value::to_string);
            let here = crate::serve::eui::stats::current_session();
            let woken = crate::serve::eui::wake_component(&component, &event, here.as_deref());
            Ok(Value::Int(woken as i64))
        })),
    );

    // eui_notify(title, body, opts) — say one line to the person at this
    // window, through their machine's own notifier (EUI 02 §5.2).
    //
    // Not a node and not a view: a notification is something an application
    // *does* where something happened, so it is a call in a handler — or in
    // the `wake` handler that a background job's `eui_wake` just fired. It
    // reaches the session whose handler is running and no other; the window
    // shows it only if the person granted `notifications`, and neither the
    // grant nor the notification is ever reported back, so this returns
    // whether it was *sent*, not whether anybody saw it.
    //
    //   eui_notify("Nouveau message", "Ana : on déjeune ?", { "tag": "thread-7" })
    //
    // A second notification carrying a tag still on screen replaces it, so
    // ten replies to one thread are one notification and not ten.
    #[cfg(feature = "eui")]
    env.define(
        "eui_notify".to_string(),
        Value::NativeFunction(NativeFunction::new("eui_notify", None, |args| {
            let Some(title) = args.first().map(Value::to_string) else {
                return Err(
                    "eui_notify() expects a title, e.g. eui_notify(\"Nouveau message\", \"Ana : on déjeune ?\")"
                        .into(),
                );
            };
            if title.trim().is_empty() {
                return Err("eui_notify(): the title is empty; a notification with no title is a blank rectangle".into());
            }
            let body = args.get(1).map_or_else(String::new, Value::to_string);
            let mut tag = String::new();
            if let Some(Value::Hash(opts)) = args.get(2) {
                let key = crate::interpreter::value::HashKey::String("tag".into());
                if let Some(v) = opts.borrow().get(&key) {
                    tag = v.to_string();
                }
            }
            // No session on this thread means nothing is rendering: a
            // controller, a job, a `soli run`. There is no window to say it
            // to, and saying so is more use than a line that goes nowhere.
            if crate::serve::eui::stats::current_session().is_none() {
                return Ok(Value::Bool(false));
            }
            crate::serve::eui::notify::queue(&title, &body, &tag);
            Ok(Value::Bool(true))
        })),
    );

    // live_rooms(component, ...) — declare components that may be mounted in a
    // shared room via `?room=<name>` / `data-live-room`.
    //
    // A room instance is shared by every visitor who names it: same state, same
    // rendered HTML, same events. That is exactly right for a public demo board
    // and exactly wrong for a per-user view, so `?room=` used to hand any
    // component's live markup — and the right to drive it — to anyone who
    // guessed a room name. Rooms are opt-in per component.
    env.define(
        "live_rooms".to_string(),
        Value::NativeFunction(NativeFunction::new("live_rooms", None, |args| {
            if args.is_empty() {
                return Err(
                    "live_rooms() expects one or more component names, e.g. live_rooms(\"desk\")"
                        .to_string(),
                );
            }
            for arg in args {
                match arg {
                    Value::String(name) => {
                        crate::live::socket::register_room_component(name);
                    }
                    Value::Array(items) => {
                        for item in items.borrow().iter() {
                            let Value::String(name) = item else {
                                return Err(format!(
                                    "live_rooms() expects component names as strings, got {}",
                                    item.type_name()
                                ));
                            };
                            crate::live::socket::register_room_component(name);
                        }
                    }
                    other => {
                        return Err(format!(
                            "live_rooms() expects component names as strings, got {}",
                            other.type_name()
                        ))
                    }
                }
            }
            Ok(Value::Null)
        })),
    );

    // SEC-014: skip_csrf(path_pattern) — declare a path or path-prefix
    // exempt from the same-origin CSRF check. Call from `config/routes.sl`
    // (or a controller's `static` block) for webhook endpoints, public
    // APIs, or any path that legitimately needs cross-origin POST.
    //
    // Examples:
    //   skip_csrf("/webhooks/stripe")    # exact path
    //   skip_csrf("/api/*")              # everything under /api/
    //
    // Without this, state-changing requests (POST/PUT/PATCH/DELETE) whose
    // Origin or Referer doesn't match the request Host get a 403.
    env.define(
        "skip_csrf".to_string(),
        Value::NativeFunction(NativeFunction::new("skip_csrf", Some(1), |args| {
            let pattern = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "skip_csrf() expects string path pattern, got {}",
                        other.type_name()
                    ))
                }
            };
            crate::serve::register_csrf_skip_pattern(pattern.to_string());
            Ok(Value::Null)
        })),
    );

    // cors(path_pattern, options?) — declare cross-origin access for a path
    // (or `/prefix/*`), handled entirely by the server: preflights are
    // answered before routing, allow headers are stamped on every response
    // of the path, and an allowed Origin passes the same-origin CSRF gate.
    //
    // Examples (config/routes.sl):
    //   cors("/api/*")                                        # any origin, no credentials
    //   cors("/api/*", {"origins": ["https://app.example.com"],
    //                   "credentials": true,
    //                   "expose": ["X-Request-Id"]})
    //
    // Options: origins (String "*" or Array, default "*"), methods (Array,
    // default GET/POST/PUT/PATCH/DELETE), headers (Array; empty echoes the
    // preflight's requested headers), expose (Array), credentials (Bool,
    // default false), max_age (Int seconds, default 86400). Unknown keys
    // raise so a typo can't silently weaken the policy.
    env.define(
        "cors".to_string(),
        Value::NativeFunction(NativeFunction::new("cors", None, |args| {
            let pattern = match args.first() {
                Some(Value::String(s)) => s.to_string(),
                Some(other) => {
                    return Err(format!(
                        "cors() expects string path pattern, got {}",
                        other.type_name()
                    ))
                }
                None => return Err("cors() requires a path pattern".to_string()),
            };

            fn string_list(value: &Value, option: &str) -> Result<Vec<String>, String> {
                match value {
                    Value::String(s) => Ok(vec![s.to_string()]),
                    Value::Array(items) => items
                        .borrow()
                        .iter()
                        .map(|item| match item {
                            Value::String(s) => Ok(s.to_string()),
                            other => Err(format!(
                                "cors() option '{}' expects strings, got {}",
                                option,
                                other.type_name()
                            )),
                        })
                        .collect(),
                    other => Err(format!(
                        "cors() option '{}' expects a string or array of strings, got {}",
                        option,
                        other.type_name()
                    )),
                }
            }

            let mut rule = crate::serve::cors::CorsRule {
                pattern,
                origins: vec!["*".to_string()],
                methods: ["GET", "POST", "PUT", "PATCH", "DELETE"]
                    .iter()
                    .map(|m| m.to_string())
                    .collect(),
                allow_headers: vec![],
                expose_headers: vec![],
                credentials: false,
                max_age: 86400,
            };

            if let Some(options) = args.get(1) {
                let Value::Hash(map) = options else {
                    return Err(format!(
                        "cors() expects an options hash, got {}",
                        options.type_name()
                    ));
                };
                for (key, value) in map.borrow().iter() {
                    let name = key.to_value().to_string();
                    match name.as_str() {
                        "origins" => rule.origins = string_list(value, "origins")?,
                        "methods" => {
                            rule.methods = string_list(value, "methods")?
                                .into_iter()
                                .map(|m| m.to_uppercase())
                                .collect()
                        }
                        "headers" => rule.allow_headers = string_list(value, "headers")?,
                        "expose" => rule.expose_headers = string_list(value, "expose")?,
                        "credentials" => match value {
                            Value::Bool(b) => rule.credentials = *b,
                            other => {
                                return Err(format!(
                                    "cors() option 'credentials' expects a boolean, got {}",
                                    other.type_name()
                                ))
                            }
                        },
                        "max_age" => match value {
                            Value::Int(n) if *n >= 0 => rule.max_age = *n as u64,
                            other => {
                                return Err(format!(
                                    "cors() option 'max_age' expects a non-negative integer, got {}",
                                    other.type_name()
                                ))
                            }
                        },
                        unknown => {
                            return Err(format!(
                                "cors() got unknown option '{}' (expected origins, methods, headers, expose, credentials, max_age)",
                                unknown
                            ))
                        }
                    }
                }
            }

            // `credentials: true` with a wildcard origin is refused, the way
            // rack-cors refuses it. Browsers reject a literal
            // `Access-Control-Allow-Origin: *` alongside
            // `Allow-Credentials: true` — that refusal is the safety net — and
            // Soli sidesteps it by echoing back whatever Origin asked. The
            // result is a cookie-authenticated endpoint readable and writable
            // by every website, and, because a matching rule is treated as an
            // explicit cross-origin opt-in, one exempted from the CSRF gate
            // too. Naming the origins is the whole security boundary here, so
            // it has to be deliberate.
            if rule.credentials && rule.origins.iter().any(|o| o == "*") {
                return Err(
                    "cors(): credentials: true cannot be combined with a wildcard origin.                      List the origins explicitly, e.g.                      cors(\"/api/*\", {\"origins\": [\"https://app.example.com\"], \"credentials\": true})"
                        .to_string(),
                );
            }

            crate::serve::cors::register_cors_rule(rule);
            Ok(Value::Null)
        })),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_name_joins_with_underscore() {
        assert_eq!(compose_name("", "posts"), "posts");
        assert_eq!(compose_name("post", "comments"), "post_comments");
        assert_eq!(compose_name("post_comment", "edit"), "post_comment_edit");
    }
}
