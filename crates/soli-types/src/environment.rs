//! Type environment for the type checker.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use crate::layered::Layered;
use crate::type_repr::{
    ClassType, EnumType, FieldInfo, InterfaceType, MethodInfo, MethodSignature, Type,
};

/// Read-only static base environment shared across all [`TypeEnvironment`]
/// instances in the process. Built lazily on first lookup so programs that
/// never reference a builtin (or processes that construct many checkers, like
/// `soli check` and `soli lsp`) pay zero per-instance setup cost.
struct BaseTypeEnv {
    globals: HashMap<String, Type>,
    classes: HashMap<String, ClassType>,
    functions: HashMap<String, Type>,
}

/// Overlay derived lazily from `crate::hooks::runtime_globals()`. Kept
/// separate from [`BaseTypeEnv`] so scripts that only touch statically
/// modelled builtins (`print`, `len`, `str`, …) never trigger a runtime
/// `register_builtins()` pass just to type-check.
struct RuntimeOverlay {
    globals: HashSet<String>,
    enriched_classes: HashMap<String, ClassType>,
}

static STATIC_BASE: OnceLock<BaseTypeEnv> = OnceLock::new();
static RUNTIME_OVERLAY: OnceLock<RuntimeOverlay> = OnceLock::new();
static EMPTY_OVERLAY: OnceLock<RuntimeOverlay> = OnceLock::new();

fn static_base() -> &'static BaseTypeEnv {
    STATIC_BASE.get_or_init(|| {
        let mut env = TypeEnvironment::new();

        // Register built-in functions and modelled classes
        env.register_builtins();

        // Built-in globals injected at request time by the server (see call_handler).
        env.define("params".to_string(), Type::Any);

        // Class-object globals for primitive types — used for metaprogramming
        // (e.g. `Int.class_eval do define_method(:double) { ... } end`). Typed
        // as Any here so that `.method_name` access doesn't fail type-checking;
        // the runtime resolves the actual Class object via `register_builtins`
        // / `register_primitive_classes`.
        for name in [
            "Int", "Float", "Bool", "Decimal", "String", "Array", "Hash", "Null", "Symbol",
        ] {
            env.define(name.to_string(), Type::Any);
        }

        // Engine-embedded classes whose methods are not modelled here. Without
        // these the checker rejects the documented examples outright — every
        // script using them failed with `Undefined variable 'Money'` unless it
        // was run with `--no-type-check`, even though `register_builtins`
        // installs the class at runtime. Typed as Any for the same reason as
        // the primitive class objects above: member access must not fail the
        // check. Add a real `ClassType` when a class's surface is worth
        // checking.
        for name in [
            "Money",
            "Url",
            "Logger",
            "Toml",
            "Yaml",
            "CircuitBreaker",
            "Semaphore",
            "Retry",
            // Registered unconditionally by `register_builtins`
            // (image.rs:426, file.rs:355-356) but missing here, so any script
            // touching them failed the check — the very problem this list
            // exists to solve.
            "Image",
            "File",
            "Trusted",
        ] {
            env.define(name.to_string(), Type::Any);
        }

        BaseTypeEnv {
            globals: env.scopes.pop().unwrap_or_default(),
            classes: env.classes.into_own(),
            functions: env.functions.into_own(),
        }
    })
}

/// Learn the runtime's global namespace from the runtime, once per process.
///
/// Two effects, both narrow. A global with no type in [`static_base`] becomes
/// `Any` — what is known is that the name exists, and claiming more would mean
/// inventing it. A global that *is* a class modelled in [`static_base`] keeps
/// its modelled verbs and gains the native ones it was missing, so a
/// misspelling is still an error while `I18n.cache_table(...)` stops being one.
///
/// Nothing here overwrites a precise type: a name already defined, or a verb
/// already modelled, wins.
fn runtime_overlay() -> &'static RuntimeOverlay {
    if let Some(overlay) = RUNTIME_OVERLAY.get() {
        return overlay;
    }
    let runtime_globals = crate::hooks::runtime_globals();
    if runtime_globals.is_empty() {
        // Hooks not installed yet (e.g. soli-types unit tests): return an
        // empty overlay without latching `RUNTIME_OVERLAY` so a later
        // `install_runtime_hooks()` still takes effect.
        return EMPTY_OVERLAY.get_or_init(|| RuntimeOverlay {
            globals: HashSet::new(),
            enriched_classes: HashMap::new(),
        });
    }
    RUNTIME_OVERLAY.get_or_init(|| {
        let base = static_base();
        let mut globals = HashSet::new();
        let mut enriched_classes: HashMap<String, ClassType> = HashMap::new();
        for global in runtime_globals {
            if let Some(verbs) = &global.class_verbs {
                if let Some(base_class) = base.classes.get(&global.name) {
                    let mut class_copy: Option<ClassType> = None;
                    for verb in verbs {
                        if base_class.methods.contains_key(verb) {
                            continue;
                        }
                        let c = class_copy.get_or_insert_with(|| base_class.clone());
                        c.methods.insert(
                            verb.clone(),
                            MethodInfo {
                                name: verb.clone(),
                                // No parameters and `Any` back: the arity and
                                // the shape live in the native function, which
                                // enforces them at run time. Modelling the
                                // name is what stops the false error; guessing
                                // the signature would start a different one.
                                params: Vec::new(),
                                return_type: Type::Any,
                                is_private: false,
                                is_protected: false,
                                is_static: true,
                            },
                        );
                    }
                    if let Some(c) = class_copy {
                        enriched_classes.insert(global.name.clone(), c);
                    }
                    continue;
                }
            }

            if !base.globals.contains_key(&global.name)
                && !base.functions.contains_key(&global.name)
                && !base.classes.contains_key(&global.name)
            {
                globals.insert(global.name.clone());
            }
        }
        RuntimeOverlay {
            globals,
            enriched_classes,
        }
    })
}

/// A saved array method needs its name as well as its function type:
/// the element and index parameters depend on the call's arity.
#[derive(Debug, Clone, Copy)]
pub(crate) enum CollectionAlias {
    Value,
    Method(&'static str),
}

/// A type environment tracking types of variables and declarations.
#[derive(Debug, Clone)]
pub struct TypeEnvironment {
    scopes: Vec<HashMap<String, Type>>,
    /// Per scope, whether it is a block of the one around it (a branch, a
    /// loop, a `try`) rather than a function: a bare assignment that makes a
    /// variable there makes it in the function, as at run time.
    blocks: Vec<bool>,
    /// Per scope, the bindings whose type was written down (`let x: Int`, a
    /// parameter): a reassignment may widen any other binding, not these.
    annotated: Vec<HashSet<String>>,
    // Collection contracts follow aliases without turning the alias itself
    // into an annotated binding. Keep them scoped like the variable names.
    function_aliases: Vec<HashMap<String, String>>,
    collection_aliases: Vec<HashMap<String, CollectionAlias>>,
    classes: Layered<ClassType>,
    enums: Layered<EnumType>,
    interfaces: Layered<InterfaceType>,
    functions: Layered<Type>,
    current_class: Option<String>,
    current_function_return: Option<Type>,
}

impl TypeEnvironment {
    pub fn new() -> Self {
        Self {
            scopes: vec![HashMap::new()],
            blocks: vec![false],
            annotated: vec![HashSet::new()],
            function_aliases: vec![HashMap::new()],
            collection_aliases: vec![HashMap::new()],
            classes: Layered::default(),
            enums: Layered::default(),
            interfaces: Layered::default(),
            functions: Layered::default(),
            current_class: None,
            current_function_return: None,
        }
    }

    fn register_builtins(&mut self) {
        // print(...) -> Void
        self.functions.insert(
            "print".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Void),
            },
        );

        // println(...) -> Void
        self.functions.insert(
            "println".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Void),
            },
        );

        // puts(...) -> Void (alias for println)
        self.functions.insert(
            "puts".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Void),
            },
        );

        // switch_tenant(key, options?), with_tenant(key, options?) { … } and
        // current_tenant(): one database per tenant. Any, for the optional
        // options hash and the block.
        for name in ["switch_tenant", "with_tenant", "current_tenant"] {
            self.functions.insert(name.to_string(), Type::Any);
        }
        // across_tenants("why") { … }: row-level multi-tenancy.
        self.functions
            .insert("across_tenants".to_string(), Type::Any);
        // with_role(role) { … } and current_role(): read replicas.
        for name in ["with_role", "current_role"] {
            self.functions.insert(name.to_string(), Type::Any);
        }

        // Domain events and after-commit work: publish(event),
        // subscribe(EventClass, handler), after_commit { … }.
        for name in ["publish", "subscribe", "after_commit"] {
            self.functions.insert(name.to_string(), Type::Any);
        }

        // grouped(fn() { ... }) -> Any — request-coalescing batch; runs the
        // block and returns its value (the DB reads inside are combined into a
        // single round-trip).
        self.functions.insert(
            "grouped".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // broadcast(channel, payload, opts?) -> Int — pub/sub fan-out to the WS
        // channel and SSE topic of the same name (and to the other processes
        // through a configured realtime bus, unless `{"local": true}`); returns
        // this process's SSE subscriber count.
        self.functions.insert(
            "broadcast".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Any, Type::Any],
                return_type: Box::new(Type::Int),
            },
        );

        // input(String?) -> String
        self.functions.insert(
            "input".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // len(Array|String) -> Int
        self.functions.insert(
            "len".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Int),
            },
        );

        // str(Any) -> String
        self.functions.insert(
            "str".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // int(Any) -> Int
        self.functions.insert(
            "int".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Int),
            },
        );

        // float(Any) -> Float
        self.functions.insert(
            "float".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Float),
            },
        );

        // type(Any) -> String
        self.functions.insert(
            "type".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // clock() -> Float
        self.functions.insert(
            "clock".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::Float),
            },
        );

        // debug() -> Any — trigger a breakpoint (dev-mode REPL); no-op in production.
        self.functions.insert(
            "debug".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::Any),
            },
        );

        // const_get(String) -> Any — resolve a name (class/function/var) at runtime.
        // Used by the auth Policy layer (`const_get(record.class + "Policy")`).
        self.functions.insert(
            "const_get".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::Any),
            },
        );

        // current_action() -> String — the controller action name for the
        // in-flight request (e.g. "update"). Empty string outside a request.
        // Lets `authorize(record)` infer the policy method without an argument.
        self.functions.insert(
            "current_action".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::String),
            },
        );

        // forbidden(message?) -> Void — raise a 403 authorization error.
        self.functions.insert(
            "forbidden".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Void),
            },
        );

        // __sync_model_indexes() -> String[] — run the declared-index
        // reconciler (dev boot / `soli db:indexes` sweep); returns report
        // lines. Internal surface used by tests and setup scripts.
        self.functions.insert(
            "__sync_model_indexes".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::Array(Box::new(Type::String))),
            },
        );

        // range(Int, Int) -> Int[]
        self.functions.insert(
            "range".to_string(),
            Type::Function {
                params: vec![Type::Int, Type::Int],
                return_type: Box::new(Type::Array(Box::new(Type::Int))),
            },
        );

        // abs(Int|Float) -> Int|Float
        self.functions.insert(
            "abs".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // min, max, sqrt, pow
        for name in ["min", "max", "pow"] {
            self.functions.insert(
                name.to_string(),
                Type::Function {
                    params: vec![Type::Any, Type::Any],
                    return_type: Box::new(Type::Any),
                },
            );
        }

        self.functions.insert(
            "sqrt".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Float),
            },
        );

        // push, pop
        self.functions.insert(
            "push".to_string(),
            Type::Function {
                params: vec![Type::Any, Type::Any],
                return_type: Box::new(Type::Void),
            },
        );

        self.functions.insert(
            "pop".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // Hash functions
        // keys(Hash) -> Array
        self.functions.insert(
            "keys".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Array(Box::new(Type::Any))),
            },
        );

        // values(Hash) -> Array
        self.functions.insert(
            "values".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Array(Box::new(Type::Any))),
            },
        );

        // has_key(Hash, Any) -> Bool
        self.functions.insert(
            "has_key".to_string(),
            Type::Function {
                params: vec![Type::Any, Type::Any],
                return_type: Box::new(Type::Bool),
            },
        );

        // delete(Hash, Any) -> Any
        self.functions.insert(
            "delete".to_string(),
            Type::Function {
                params: vec![Type::Any, Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // merge(Hash, Hash) -> Hash
        self.functions.insert(
            "merge".to_string(),
            Type::Function {
                params: vec![Type::Any, Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // entries(Hash) -> Array
        self.functions.insert(
            "entries".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Array(Box::new(Type::Any))),
            },
        );

        // clear(Hash|Array) -> Void
        self.functions.insert(
            "clear".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Void),
            },
        );

        // await(Any) -> Any - Explicitly resolve a Future
        self.functions.insert(
            "await".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // defined(String) -> Bool - Check if a variable is defined
        self.functions.insert(
            "defined".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::Bool),
            },
        );

        // HTTP client functions are exposed via the `HTTP` class
        // (HTTP.get, HTTP.post, HTTP.request, etc.) — see http_class.rs.

        // JSON functions
        // json_parse(String) -> Any
        self.functions.insert(
            "json_parse".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::Any),
            },
        );

        // json_stringify(Any) -> String
        self.functions.insert(
            "json_stringify".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // url_encode(String) -> String
        self.functions.insert(
            "url_encode".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // url_decode(String) -> String
        self.functions.insert(
            "url_decode".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // HTTP status check functions
        // http_ok(Hash|Int) -> Bool
        self.functions.insert(
            "http_ok".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Bool),
            },
        );

        // http_success(Hash|Int) -> Bool
        self.functions.insert(
            "http_success".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Bool),
            },
        );

        // http_redirect(Hash|Int) -> Bool
        self.functions.insert(
            "http_redirect".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Bool),
            },
        );

        // http_client_error(Hash|Int) -> Bool
        self.functions.insert(
            "http_client_error".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Bool),
            },
        );

        // http_server_error(Hash|Int) -> Bool
        self.functions.insert(
            "http_server_error".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Bool),
            },
        );

        // Cryptographic functions
        // argon2_hash(String) -> String
        self.functions.insert(
            "argon2_hash".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // argon2_verify(String, String) -> Bool
        self.functions.insert(
            "argon2_verify".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::Bool),
            },
        );

        // JWT functions. Each takes a trailing optional `options` hash, so the
        // single `Type::Any` param lifts the arity cap (see calls.rs) rather than
        // pinning a count these would fail.
        // jwt_sign(payload, secret, options?) -> String
        self.functions.insert(
            "jwt_sign".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // jwt_verify(token, secret, options?) -> Hash (claims, or {error: true, ...})
        self.functions.insert(
            "jwt_verify".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // jwt_decode_unsafe(token) -> Hash
        self.functions.insert(
            "jwt_decode_unsafe".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // uuid_v4() / uuid_v7() -> String
        self.functions.insert(
            "uuid_v4".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::String),
            },
        );
        self.functions.insert(
            "uuid_v7".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::String),
            },
        );

        // raw_body() -> Bytes | nil
        self.functions.insert(
            "raw_body".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::Any),
            },
        );

        // raw_query() -> String | nil
        self.functions.insert(
            "raw_query".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::Any),
            },
        );

        // csrf_token() -> String
        self.functions.insert(
            "csrf_token".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::String),
            },
        );

        // cors(pattern, options?) -> Void
        self.functions.insert(
            "cors".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Any],
                return_type: Box::new(Type::Void),
            },
        );

        // permit(params, shape) -> Hash
        self.functions.insert(
            "permit".to_string(),
            Type::Function {
                params: vec![Type::Any, Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // ulid() -> String
        self.functions.insert(
            "ulid".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::String),
            },
        );

        // nanoid(size?, alphabet?) -> String
        // Variadic 0-2 args; params use Any so the type checker accepts all forms.
        self.functions.insert(
            "nanoid".to_string(),
            Type::Function {
                params: vec![Type::Any, Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // AI primitives (SOLI_EMBEDDING_* / SOLI_LLM_* config)
        // embed(String) -> Array<Float>
        self.functions.insert(
            "embed".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::Array(Box::new(Type::Float))),
            },
        );
        // embed_batch(Array<String>) -> Array<Array<Float>>
        self.functions.insert(
            "embed_batch".to_string(),
            Type::Function {
                params: vec![Type::Array(Box::new(Type::String))],
                return_type: Box::new(Type::Array(Box::new(Type::Array(Box::new(Type::Float))))),
            },
        );

        // rerank(query, documents) -> Array (documents by relevance).
        // Sibling of embed/embed_batch/llm_generate, and the only one of the
        // four that was missing here.
        self.functions.insert(
            "rerank".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Array(Box::new(Type::Any))],
                return_type: Box::new(Type::Array(Box::new(Type::Any))),
            },
        );
        // llm_generate(String, String) -> String
        self.functions.insert(
            "llm_generate".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // Browser test helpers (`soli test --browser`).
        //
        // Registered here even though `soli test` does not type-check: `soli
        // check` and `soli -e` do, and they walk spec files too. Without these
        // a browser spec is a wall of "undefined variable" before it ever runs.
        //
        // Params are Any because every one of these takes an optional trailing
        // options hash, and an Any param switches off the arity check.
        for (name, returns) in [
            ("visit", Type::Void),
            ("by_role", Type::String),
            ("mock_response", Type::Void),
            ("assert_screenshot", Type::Int),
            ("tab_count", Type::Int),
            ("new_tab", Type::Void),
            ("switch_tab", Type::Void),
            ("switch_frame", Type::Void),
            ("main_frame", Type::Void),
            ("click", Type::Void),
            ("click_link", Type::Void),
            ("click_button", Type::Void),
            ("fill_in", Type::Void),
            ("select_option", Type::Void),
            ("check", Type::Void),
            ("uncheck", Type::Void),
            ("choose", Type::Void),
            ("press", Type::Void),
            ("screenshot", Type::String),
            ("viewport", Type::Any),
            ("wait_for", Type::Void),
            ("wait_for_text", Type::Void),
            ("page_path", Type::String),
            ("page_url", Type::String),
            ("page_title", Type::String),
            ("page_text", Type::String),
            ("page_html", Type::String),
            ("page_errors", Type::Array(Box::new(Type::String))),
            ("evaluate", Type::Any),
            ("close_browser", Type::Void),
            ("virtual_authenticator", Type::String),
            ("virtual_credentials", Type::Array(Box::new(Type::Any))),
            ("remove_virtual_authenticator", Type::Void),
            ("assert_text", Type::Any),
            ("assert_no_text", Type::Any),
            ("assert_selector", Type::Any),
            ("assert_no_selector", Type::Any),
            ("assert_page_path", Type::Any),
            ("assert_no_page_errors", Type::Any),
        ] {
            self.functions.insert(
                name.to_string(),
                Type::Function {
                    params: vec![Type::Any, Type::Any],
                    return_type: Box::new(returns),
                },
            );
        }

        // Environment access
        // getenv(String) -> String|Null  (Any so callers can compare against null)
        self.functions.insert(
            "getenv".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::Any),
            },
        );
        // hasenv(String) -> Bool
        self.functions.insert(
            "hasenv".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::Bool),
            },
        );

        // File I/O functions
        // barf(String, String|Array<Int>) -> Void
        self.functions.insert(
            "barf".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Any],
                return_type: Box::new(Type::Void),
            },
        );

        // slurp(String, String?) -> String|Array<Int>
        // Note: Function type doesn't easily support overloads, so we use Any for params
        self.functions.insert(
            "slurp".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // --- General-purpose builtins that were registered at run time but
        // --- unknown here, so `soli check` rejected valid code that used them.

        // sha256(text) -> String (hex digest)
        self.functions.insert(
            "sha256".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // sha512(text) -> String (hex digest)
        self.functions.insert(
            "sha512".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // md5(text) -> String (hex digest)
        self.functions.insert(
            "md5".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // hmac(key, message) -> String (hex)
        self.functions.insert(
            "hmac".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // secure_compare(a, b) -> Bool (constant time)
        self.functions.insert(
            "secure_compare".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::Bool),
            },
        );

        // password_hash(plain) -> String (argon2id)
        self.functions.insert(
            "password_hash".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // password_verify(plain, hash) -> Bool
        self.functions.insert(
            "password_verify".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::Bool),
            },
        );

        // html_escape(text) -> String
        self.functions.insert(
            "html_escape".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // html_unescape(text) -> String
        self.functions.insert(
            "html_unescape".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // strip_html(html) -> String (tags removed)
        self.functions.insert(
            "strip_html".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // sanitize_html(html) -> String (safe subset kept)
        self.functions.insert(
            "sanitize_html".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // qr_svg(text, size?) -> String (inline SVG). One Any param: the
        // size is optional.
        self.functions.insert(
            "qr_svg".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // file_exists(path) -> Bool
        self.functions.insert(
            "file_exists".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::Bool),
            },
        );

        // mkdir_p(path) -> Bool (creates parents)
        self.functions.insert(
            "mkdir_p".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::Bool),
            },
        );

        // time_ago(timestamp) -> String ("5 minutes ago")
        self.functions.insert(
            "time_ago".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // setenv(name, value) -> Void
        self.functions.insert(
            "setenv".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::Void),
            },
        );

        // unsetenv(name) -> Void
        self.functions.insert(
            "unsetenv".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::Void),
            },
        );

        // sleep(seconds) -> Void
        self.functions.insert(
            "sleep".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Void),
            },
        );

        // datetime_now() -> Int (epoch)
        self.functions.insert(
            "datetime_now".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::Int),
            },
        );

        // file_write_bytes(path, bytes) -> Bool
        self.functions.insert(
            "file_write_bytes".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Any],
                return_type: Box::new(Type::Bool),
            },
        );

        // ed25519_keypair() -> Hash {private, public}
        self.functions.insert(
            "ed25519_keypair".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::Any),
            },
        );

        // x25519_keypair() -> Hash {private, public}
        self.functions.insert(
            "x25519_keypair".to_string(),
            Type::Function {
                params: vec![],
                return_type: Box::new(Type::Any),
            },
        );

        // x25519_public_key(private) -> String
        self.functions.insert(
            "x25519_public_key".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // x25519_shared_secret(private, peer_public) -> String
        self.functions.insert(
            "x25519_shared_secret".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // x25519(private, peer_public) -> String (alias)
        self.functions.insert(
            "x25519".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // file_write_base64(path, base64_data) -> Bool (decodes + writes bytes)
        self.functions.insert(
            "file_write_base64".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::Bool),
            },
        );

        // uploaded_file_at(path, name?) -> Hash — a file on disk in the shape
        // the uploader API takes ({name, filename, content_type, size, data}).
        self.functions.insert(
            "uploaded_file_at".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // content_type_for(name) -> String — the MIME type a filename implies.
        self.functions.insert(
            "content_type_for".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // pdf_render(template_json, data_json, options?) -> String (base64 PDF)
        self.functions.insert(
            "pdf_render".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String, Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // pdf_facturx(template_json, data_json, xml, options?) -> String (base64 PDF/A-3b)
        self.functions.insert(
            "pdf_facturx".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String, Type::String, Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // pdf_facturx_from_invoice(template_json, invoice_json, options?) -> String (base64 PDF/A-3b)
        self.functions.insert(
            "pdf_facturx_from_invoice".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String, Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // pdf_invoice_data(invoice_json) -> Hash (the typed invoice's render data)
        self.functions.insert(
            "pdf_invoice_data".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::Hash {
                    key_type: Box::new(Type::String),
                    value_type: Box::new(Type::Any),
                }),
            },
        );

        // pdf_from_markdown(markdown, options?) -> String (base64 PDF)
        self.functions.insert(
            "pdf_from_markdown".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // pdf_fill(pdf, data, options?) -> String (base64 filled PDF)
        self.functions.insert(
            "pdf_fill".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Any, Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // pdf_merge(pdfs) -> String (base64 merged PDF)
        self.functions.insert(
            "pdf_merge".to_string(),
            Type::Function {
                params: vec![Type::Array(Box::new(Type::String))],
                return_type: Box::new(Type::String),
            },
        );

        // pdf_pages(pdf, selection) -> String (base64 page subset)
        self.functions.insert(
            "pdf_pages".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // pdf_stamp(pdf, text, options?) -> String (base64 stamped PDF)
        self.functions.insert(
            "pdf_stamp".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String, Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // pdf_sign(pdf, options) -> String (base64 signed PDF)
        self.functions.insert(
            "pdf_sign".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Any],
                return_type: Box::new(Type::String),
            },
        );

        // pdf_response(template, data, options?) -> Hash (an application/pdf response)
        self.functions.insert(
            "pdf_response".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String, Type::Any],
                return_type: Box::new(Type::Hash {
                    key_type: Box::new(Type::String),
                    value_type: Box::new(Type::Any),
                }),
            },
        );

        // pdf_preview(template, data, options?) -> Array<String>
        // Base64 PNGs, one per page — or the written paths, with `out_dir`.
        self.functions.insert(
            "pdf_preview".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String, Type::Any],
                return_type: Box::new(Type::Array(Box::new(Type::String))),
            },
        );

        // pdf_preview_from_markdown(markdown, options?) -> Array<String>
        self.functions.insert(
            "pdf_preview_from_markdown".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Any],
                return_type: Box::new(Type::Array(Box::new(Type::String))),
            },
        );

        // pdf_preview_response(template, data, options?) -> Hash (an image/png response)
        self.functions.insert(
            "pdf_preview_response".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String, Type::Any],
                return_type: Box::new(Type::Hash {
                    key_type: Box::new(Type::String),
                    value_type: Box::new(Type::Any),
                }),
            },
        );

        // pdf_layout_map(template, data, options?) -> Array (one hash per drawn element)
        self.functions.insert(
            "pdf_layout_map".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String, Type::Any],
                return_type: Box::new(Type::Array(Box::new(Type::Any))),
            },
        );

        // pdf_verify(pdf) -> Array (one hash per embedded signature)
        self.functions.insert(
            "pdf_verify".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::Array(Box::new(Type::Any))),
            },
        );

        // pdf_extract_facturx(pdf) -> String | Null (embedded invoice XML)
        self.functions.insert(
            "pdf_extract_facturx".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // pdf_text(pdf, options?) -> String, or an Array of page texts with
        // `per_page`
        self.functions.insert(
            "pdf_text".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // pdf_attachments(pdf) -> Array (embedded files: name/mime/size/base64)
        self.functions.insert(
            "pdf_attachments".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::Array(Box::new(Type::Any))),
            },
        );

        // String functions
        // split(String, String) -> Array
        self.functions.insert(
            "split".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::Array(Box::new(Type::String))),
            },
        );

        // join(Array, String) -> String
        self.functions.insert(
            "join".to_string(),
            Type::Function {
                params: vec![Type::Any, Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // contains(String, String) -> Bool
        self.functions.insert(
            "contains".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::Bool),
            },
        );

        // index_of(String, String) -> Int
        self.functions.insert(
            "index_of".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::Int),
            },
        );

        // substring(String, Int, Int) -> String
        self.functions.insert(
            "substring".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Int, Type::Int],
                return_type: Box::new(Type::String),
            },
        );

        // upcase(String) -> String
        self.functions.insert(
            "upcase".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // downcase(String) -> String
        self.functions.insert(
            "downcase".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // trim(String) -> String
        self.functions.insert(
            "trim".to_string(),
            Type::Function {
                params: vec![Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // lpad(String, Int, String?) -> String
        self.functions.insert(
            "lpad".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Int, Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // rpad(String, Int, String?) -> String
        self.functions.insert(
            "rpad".to_string(),
            Type::Function {
                params: vec![Type::String, Type::Int, Type::String],
                return_type: Box::new(Type::String),
            },
        );

        // Cache global functions
        for name in &[
            "cache_set",
            "cache_get",
            "cache_delete",
            "cache_has",
            "cache_clear",
            "cache_clear_expired",
            "cache_keys",
            "cache_size",
            "cache_ttl",
            "cache_touch",
            "cache_config",
            "cache",
        ] {
            self.functions.insert(
                name.to_string(),
                Type::Function {
                    params: vec![Type::Any],
                    return_type: Box::new(Type::Any),
                },
            );
        }

        // SoliDB: `Solidb(host, database)` returns a Solidb instance, plus
        // the standalone `solidb_*` helpers used by migrations and scripts.
        self.functions.insert(
            "Solidb".to_string(),
            Type::Function {
                params: vec![Type::String, Type::String],
                return_type: Box::new(Type::Any),
            },
        );
        for name in &[
            "solidb_connect",
            "solidb_ping",
            "solidb_auth",
            "solidb_query",
        ] {
            self.functions.insert(
                name.to_string(),
                Type::Function {
                    params: vec![Type::Any],
                    return_type: Box::new(Type::Any),
                },
            );
        }

        // Streaming responses: `sse(req) do |out|` and
        // `stream(req, content_type) do |out|`. Both take the request and a
        // block and return a response, so the block is `Any` rather than a
        // spelled-out function type.
        for name in &["sse", "stream"] {
            self.functions.insert(
                name.to_string(),
                Type::Function {
                    params: vec![Type::Any, Type::Any],
                    return_type: Box::new(Type::Any),
                },
            );
        }

        // `next` — the loop-continue sentinel, in both spellings (`next` bare
        // via zero-arg auto-invoke, and `next()`). It is implemented in both
        // engines and compiled by the VM, but was reachable only from a server
        // handler, because `serve` does not type-check and every other entry
        // point rejected the program before running it. It may give a value
        // (`next 0`); read bare, see `check_variable_value`.
        self.functions.insert(
            "next".to_string(),
            Type::Function {
                params: vec![Type::Any],
                return_type: Box::new(Type::Any),
            },
        );

        // EUI. Registered under the same `eui` feature that installs them at
        // runtime, so a build without it keeps a checker that agrees with what
        // the binary can actually do.
        //
        // Params are `Any` throughout: these take node-tree hashes, options
        // hashes and variadic name lists, and spelling those out here would buy
        // arity false-positives rather than safety.
        #[cfg(feature = "eui")]
        {
            // `router_eui(component, handler, view, options?)` registers a
            // component; `eui_render(tree)` answers one render as a response;
            // `eui?` says whether the caller asked for frames rather than a
            // page.
            self.functions.insert(
                "router_eui".to_string(),
                Type::Function {
                    params: vec![Type::Any, Type::Any, Type::Any, Type::Any],
                    return_type: Box::new(Type::Any),
                },
            );
            // `eui_window(name, handler, view, options?)` opens a script's
            // own window on that pair of its `def`s.
            self.functions.insert(
                "eui_window".to_string(),
                Type::Function {
                    params: vec![Type::Any, Type::Any, Type::Any, Type::Any],
                    return_type: Box::new(Type::Any),
                },
            );
            self.functions.insert(
                "eui_render".to_string(),
                Type::Function {
                    params: vec![Type::Any],
                    return_type: Box::new(Type::Any),
                },
            );
            self.functions.insert(
                "eui?".to_string(),
                Type::Function {
                    params: vec![],
                    return_type: Box::new(Type::Bool),
                },
            );
            // `eui_stats()` is the previous render's cost, as a hash — empty
            // outside `--dev` and before the first render, so a view can
            // compose it unconditionally.
            self.functions.insert(
                "eui_stats".to_string(),
                Type::Function {
                    params: vec![],
                    return_type: Box::new(Type::Any),
                },
            );
            // `eui_asset(base64)` returns the handle a node refers to the
            // bytes by; `eui_wake(component, event?)` returns how many
            // sessions were woken.
            self.functions.insert(
                "eui_asset".to_string(),
                Type::Function {
                    params: vec![Type::Any],
                    return_type: Box::new(Type::String),
                },
            );
            // The native score engraver: a hash, the bands, the MIDI
            // file's bytes, the PDF and a source read back.
            for (name, arity) in [
                ("eui_score_layout", 3),
                ("eui_score_bands", 4),
                ("eui_score_midi", 2),
                ("eui_score_pdf", 2),
                ("eui_score_parse", 1),
                ("eui_math", 2),
            ] {
                self.functions.insert(
                    name.to_string(),
                    Type::Function {
                        params: vec![Type::Any; arity],
                        return_type: Box::new(Type::Any),
                    },
                );
            }
            self.functions.insert(
                "eui_wake".to_string(),
                Type::Function {
                    params: vec![Type::Any, Type::Any],
                    return_type: Box::new(Type::Int),
                },
            );
            // Manifest declarations and the notification: called for their
            // effect, so each answers null.
            for name in &[
                "eui_notify",
                "eui_font",
                "eui_icon",
                "eui_name",
                "eui_capabilities",
            ] {
                self.functions.insert(
                    name.to_string(),
                    Type::Function {
                        params: vec![Type::Any, Type::Any, Type::Any],
                        return_type: Box::new(Type::Null),
                    },
                );
            }
        }

        // Register built-in classes
        self.register_builtin_classes();
    }

    /// `Error` and the built-in errors: a `message` and `details` set by the
    /// native constructor, and `to_s`. `message` is `Any` — an error thrown
    /// without one carries `nil`.
    fn register_error_classes(&mut self) {
        let mut error = ClassType::new("Error".to_string());
        for name in ["message", "details"] {
            error.fields.insert(
                name.to_string(),
                FieldInfo {
                    name: name.to_string(),
                    ty: Type::Any,
                    is_private: false,
                    is_protected: false,
                    is_static: false,
                },
            );
        }
        error.methods.insert(
            "to_s".to_string(),
            MethodInfo {
                name: "to_s".to_string(),
                params: vec![],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        let subclass = |name: &str, superclass: &ClassType| {
            let mut class = ClassType::new(name.to_string());
            class.superclass = Some(Box::new(superclass.clone()));
            class
        };
        for name in [
            "ValueError",
            "TypeError",
            "KeyError",
            "IndexError",
            "RuntimeError",
        ] {
            self.classes
                .insert(name.to_string(), subclass(name, &error));
        }
        let domain_error = subclass("DomainError", &error);
        self.classes.insert(
            "InvariantViolation".to_string(),
            subclass("InvariantViolation", &domain_error),
        );
        for name in ["StaleRecord", "MalformedJson"] {
            self.classes
                .insert(name.to_string(), subclass(name, &domain_error));
        }
        self.classes.insert("DomainError".to_string(), domain_error);
        self.classes.insert("Error".to_string(), error);
    }

    fn register_builtin_classes(&mut self) {
        // DateTime class
        let mut datetime_class = ClassType::new("DateTime".to_string());
        datetime_class.methods.insert(
            "now".to_string(),
            MethodInfo {
                name: "now".to_string(),
                params: vec![],
                return_type: Type::Class(ClassType::new("DateTime".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        datetime_class.methods.insert(
            "utc".to_string(),
            MethodInfo {
                name: "utc".to_string(),
                params: vec![],
                return_type: Type::Class(ClassType::new("DateTime".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        datetime_class.methods.insert(
            "parse".to_string(),
            MethodInfo {
                name: "parse".to_string(),
                params: vec![("s".to_string(), Type::String)],
                return_type: Type::Class(ClassType::new("DateTime".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        datetime_class.methods.insert(
            "epoch".to_string(),
            MethodInfo {
                name: "epoch".to_string(),
                params: vec![],
                return_type: Type::Class(ClassType::new("DateTime".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        datetime_class.methods.insert(
            "from_unix".to_string(),
            MethodInfo {
                name: "from_unix".to_string(),
                params: vec![("ts".to_string(), Type::union([Type::Int, Type::Float]))],
                return_type: Type::Class(ClassType::new("DateTime".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        // Instance methods
        datetime_class.methods.insert(
            "year".to_string(),
            MethodInfo {
                name: "year".to_string(),
                params: vec![],
                return_type: Type::Int,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "month".to_string(),
            MethodInfo {
                name: "month".to_string(),
                params: vec![],
                return_type: Type::Int,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "day".to_string(),
            MethodInfo {
                name: "day".to_string(),
                params: vec![],
                return_type: Type::Int,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "hour".to_string(),
            MethodInfo {
                name: "hour".to_string(),
                params: vec![],
                return_type: Type::Int,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "minute".to_string(),
            MethodInfo {
                name: "minute".to_string(),
                params: vec![],
                return_type: Type::Int,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "second".to_string(),
            MethodInfo {
                name: "second".to_string(),
                params: vec![],
                return_type: Type::Int,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "millisecond".to_string(),
            MethodInfo {
                name: "millisecond".to_string(),
                params: vec![],
                return_type: Type::Int,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "weekday".to_string(),
            MethodInfo {
                name: "weekday".to_string(),
                params: vec![],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "to_unix".to_string(),
            MethodInfo {
                name: "to_unix".to_string(),
                params: vec![],
                return_type: Type::Int,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "to_iso".to_string(),
            MethodInfo {
                name: "to_iso".to_string(),
                params: vec![],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "to_string".to_string(),
            MethodInfo {
                name: "to_string".to_string(),
                params: vec![],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "add_days".to_string(),
            MethodInfo {
                name: "add_days".to_string(),
                params: vec![("days".to_string(), Type::Int)],
                return_type: Type::Class(ClassType::new("DateTime".to_string())),
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "add_hours".to_string(),
            MethodInfo {
                name: "add_hours".to_string(),
                params: vec![("hours".to_string(), Type::Int)],
                return_type: Type::Class(ClassType::new("DateTime".to_string())),
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "add_minutes".to_string(),
            MethodInfo {
                name: "add_minutes".to_string(),
                params: vec![("minutes".to_string(), Type::Int)],
                return_type: Type::Class(ClassType::new("DateTime".to_string())),
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "subtract_days".to_string(),
            MethodInfo {
                name: "subtract_days".to_string(),
                params: vec![("days".to_string(), Type::Int)],
                return_type: Type::Class(ClassType::new("DateTime".to_string())),
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        datetime_class.methods.insert(
            "format".to_string(),
            MethodInfo {
                name: "format".to_string(),
                params: vec![
                    ("fmt".to_string(), Type::String),
                    ("locale".to_string(), Type::String),
                ],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        // Instance view toggles (same name "utc" as the static constructor is fine
        // for type-checking — both are zero-arg → DateTime).
        datetime_class.methods.insert(
            "local".to_string(),
            MethodInfo {
                name: "local".to_string(),
                params: vec![],
                return_type: Type::Class(ClassType::new("DateTime".to_string())),
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        // Period-boundary helpers — zero-arg, return a new DateTime.
        // Keep in sync with `datetime_class.rs` registrations.
        for name in [
            "beginning_of_day",
            "beginning_of_hour",
            "beginning_of_minute",
            "beginning_of_month",
            "beginning_of_year",
            "end_of_day",
            "end_of_hour",
            "end_of_minute",
            "end_of_month",
            "end_of_year",
        ] {
            datetime_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: vec![],
                    return_type: Type::Class(ClassType::new("DateTime".to_string())),
                    is_private: false,
                    is_protected: false,
                    is_static: false,
                },
            );
        }
        self.classes.insert("DateTime".to_string(), datetime_class);

        self.register_error_classes();

        // Duration class
        let mut duration_class = ClassType::new("Duration".to_string());
        duration_class.methods.insert(
            "between".to_string(),
            MethodInfo {
                name: "between".to_string(),
                params: vec![
                    (
                        "start".to_string(),
                        Type::Class(ClassType::new("DateTime".to_string())),
                    ),
                    (
                        "end".to_string(),
                        Type::Class(ClassType::new("DateTime".to_string())),
                    ),
                ],
                return_type: Type::Class(ClassType::new("Duration".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        duration_class.methods.insert(
            "of_seconds".to_string(),
            MethodInfo {
                name: "of_seconds".to_string(),
                params: vec![("seconds".to_string(), Type::Float)],
                return_type: Type::Class(ClassType::new("Duration".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        duration_class.methods.insert(
            "of_minutes".to_string(),
            MethodInfo {
                name: "of_minutes".to_string(),
                params: vec![("minutes".to_string(), Type::Float)],
                return_type: Type::Class(ClassType::new("Duration".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        duration_class.methods.insert(
            "of_hours".to_string(),
            MethodInfo {
                name: "of_hours".to_string(),
                params: vec![("hours".to_string(), Type::Float)],
                return_type: Type::Class(ClassType::new("Duration".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        duration_class.methods.insert(
            "of_days".to_string(),
            MethodInfo {
                name: "of_days".to_string(),
                params: vec![("days".to_string(), Type::Float)],
                return_type: Type::Class(ClassType::new("Duration".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        duration_class.methods.insert(
            "of_weeks".to_string(),
            MethodInfo {
                name: "of_weeks".to_string(),
                params: vec![("weeks".to_string(), Type::Float)],
                return_type: Type::Class(ClassType::new("Duration".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        // Aliases: seconds, minutes, hours, days, weeks
        duration_class.methods.insert(
            "seconds".to_string(),
            MethodInfo {
                name: "seconds".to_string(),
                params: vec![("seconds".to_string(), Type::Float)],
                return_type: Type::Class(ClassType::new("Duration".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        duration_class.methods.insert(
            "minutes".to_string(),
            MethodInfo {
                name: "minutes".to_string(),
                params: vec![("minutes".to_string(), Type::Float)],
                return_type: Type::Class(ClassType::new("Duration".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        duration_class.methods.insert(
            "hours".to_string(),
            MethodInfo {
                name: "hours".to_string(),
                params: vec![("hours".to_string(), Type::Float)],
                return_type: Type::Class(ClassType::new("Duration".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        duration_class.methods.insert(
            "days".to_string(),
            MethodInfo {
                name: "days".to_string(),
                params: vec![("days".to_string(), Type::Float)],
                return_type: Type::Class(ClassType::new("Duration".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        duration_class.methods.insert(
            "weeks".to_string(),
            MethodInfo {
                name: "weeks".to_string(),
                params: vec![("weeks".to_string(), Type::Float)],
                return_type: Type::Class(ClassType::new("Duration".to_string())),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        // Duration instance methods
        duration_class.methods.insert(
            "total_seconds".to_string(),
            MethodInfo {
                name: "total_seconds".to_string(),
                params: vec![],
                return_type: Type::Float,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        duration_class.methods.insert(
            "total_minutes".to_string(),
            MethodInfo {
                name: "total_minutes".to_string(),
                params: vec![],
                return_type: Type::Float,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        duration_class.methods.insert(
            "total_hours".to_string(),
            MethodInfo {
                name: "total_hours".to_string(),
                params: vec![],
                return_type: Type::Float,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        duration_class.methods.insert(
            "total_days".to_string(),
            MethodInfo {
                name: "total_days".to_string(),
                params: vec![],
                return_type: Type::Float,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        duration_class.methods.insert(
            "to_string".to_string(),
            MethodInfo {
                name: "to_string".to_string(),
                params: vec![],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        duration_class.methods.insert(
            "humanize".to_string(),
            MethodInfo {
                name: "humanize".to_string(),
                params: vec![],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        self.classes.insert("Duration".to_string(), duration_class);

        // Regex class
        let mut regex_class = ClassType::new("Regex".to_string());
        regex_class.methods.insert(
            "matches".to_string(),
            MethodInfo {
                name: "matches".to_string(),
                params: vec![
                    ("pattern".to_string(), Type::String),
                    ("string".to_string(), Type::String),
                ],
                return_type: Type::Bool,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        regex_class.methods.insert(
            "find".to_string(),
            MethodInfo {
                name: "find".to_string(),
                params: vec![
                    ("pattern".to_string(), Type::String),
                    ("string".to_string(), Type::String),
                ],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        regex_class.methods.insert(
            "find_all".to_string(),
            MethodInfo {
                name: "find_all".to_string(),
                params: vec![
                    ("pattern".to_string(), Type::String),
                    ("string".to_string(), Type::String),
                ],
                return_type: Type::Array(Box::new(Type::Any)),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        regex_class.methods.insert(
            "replace".to_string(),
            MethodInfo {
                name: "replace".to_string(),
                params: vec![
                    ("pattern".to_string(), Type::String),
                    ("string".to_string(), Type::String),
                    ("replacement".to_string(), Type::String),
                ],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        regex_class.methods.insert(
            "replace_all".to_string(),
            MethodInfo {
                name: "replace_all".to_string(),
                params: vec![
                    ("pattern".to_string(), Type::String),
                    ("string".to_string(), Type::String),
                    ("replacement".to_string(), Type::String),
                ],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        regex_class.methods.insert(
            "split".to_string(),
            MethodInfo {
                name: "split".to_string(),
                params: vec![
                    ("pattern".to_string(), Type::String),
                    ("string".to_string(), Type::String),
                ],
                return_type: Type::Array(Box::new(Type::String)),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        regex_class.methods.insert(
            "capture".to_string(),
            MethodInfo {
                name: "capture".to_string(),
                params: vec![
                    ("pattern".to_string(), Type::String),
                    ("string".to_string(), Type::String),
                ],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        regex_class.methods.insert(
            "escape".to_string(),
            MethodInfo {
                name: "escape".to_string(),
                params: vec![("string".to_string(), Type::String)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("Regex".to_string(), regex_class);

        // I18n class
        let mut i18n_class = ClassType::new("I18n".to_string());
        i18n_class.methods.insert(
            "locale".to_string(),
            MethodInfo {
                name: "locale".to_string(),
                params: vec![],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        i18n_class.methods.insert(
            "set_locale".to_string(),
            MethodInfo {
                name: "set_locale".to_string(),
                params: vec![("locale".to_string(), Type::String)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        i18n_class.methods.insert(
            "translate".to_string(),
            MethodInfo {
                name: "translate".to_string(),
                params: vec![
                    ("key".to_string(), Type::String),
                    ("locale".to_string(), Type::Any),
                    ("translations".to_string(), Type::Any),
                ],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        i18n_class.methods.insert(
            "plural".to_string(),
            MethodInfo {
                name: "plural".to_string(),
                params: vec![
                    ("key".to_string(), Type::String),
                    ("n".to_string(), Type::Int),
                    ("locale".to_string(), Type::Any),
                    ("translations".to_string(), Type::Any),
                ],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        i18n_class.methods.insert(
            "format_number".to_string(),
            MethodInfo {
                name: "format_number".to_string(),
                params: vec![
                    ("n".to_string(), Type::Any),
                    ("locale".to_string(), Type::Any),
                ],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        i18n_class.methods.insert(
            "format_currency".to_string(),
            MethodInfo {
                name: "format_currency".to_string(),
                params: vec![
                    ("amount".to_string(), Type::Any),
                    ("currency".to_string(), Type::String),
                    ("locale".to_string(), Type::Any),
                ],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        i18n_class.methods.insert(
            "format_date".to_string(),
            MethodInfo {
                name: "format_date".to_string(),
                params: vec![
                    ("ts".to_string(), Type::Int),
                    ("locale".to_string(), Type::Any),
                ],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("I18n".to_string(), i18n_class);

        // SOAP class
        let mut soap_class = ClassType::new("SOAP".to_string());
        soap_class.methods.insert(
            "call".to_string(),
            MethodInfo {
                name: "call".to_string(),
                params: vec![
                    ("url".to_string(), Type::String),
                    ("action".to_string(), Type::String),
                    ("envelope".to_string(), Type::String),
                ],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        soap_class.methods.insert(
            "wrap".to_string(),
            MethodInfo {
                name: "wrap".to_string(),
                params: vec![("body".to_string(), Type::String)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        soap_class.methods.insert(
            "parse".to_string(),
            MethodInfo {
                name: "parse".to_string(),
                params: vec![("xml".to_string(), Type::String)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        soap_class.methods.insert(
            "xml_escape".to_string(),
            MethodInfo {
                name: "xml_escape".to_string(),
                params: vec![("text".to_string(), Type::String)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        soap_class.methods.insert(
            "to_xml".to_string(),
            MethodInfo {
                name: "to_xml".to_string(),
                params: vec![("hash".to_string(), Type::Any)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("SOAP".to_string(), soap_class);

        // Xml, XmlNode, XmlDocument (< XmlNode) and XmlReader: every native,
        // typed (`types::xml_classes`).
        for class in crate::xml_classes::xml_classes() {
            self.classes.insert(class.name.clone(), class);
        }

        // Metrics (`builtins/metrics.sl`): app metrics. Values and tags are
        // `Any` — a number or, for `increment`, the tags hash in the value's
        // place; tags a Hash or named (`tags: {…}`). `time` takes its block
        // last.
        let mut metrics_class = ClassType::new("Metrics".to_string());
        let metric_methods: [(&str, &[&str], Type); 8] = [
            ("increment", &["name", "value", "tags"], Type::Null),
            ("gauge", &["name", "value", "tags"], Type::Null),
            ("histogram", &["name", "value", "tags"], Type::Null),
            ("distribution", &["name", "value", "tags"], Type::Null),
            ("time", &["name", "tags", "block"], Type::Any),
            ("value", &["name", "tags"], Type::Any),
            ("enabled?", &[], Type::Bool),
            ("reset", &[], Type::Null),
        ];
        for (name, params, return_type) in metric_methods {
            metrics_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: params
                        .iter()
                        .enumerate()
                        .map(|(i, p)| {
                            let ty = if i == 0 { Type::String } else { Type::Any };
                            (p.to_string(), ty)
                        })
                        .collect(),
                    return_type,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("Metrics".to_string(), metrics_class);

        // JSON class
        let mut json_class = ClassType::new("JSON".to_string());
        json_class.methods.insert(
            "parse".to_string(),
            MethodInfo {
                name: "parse".to_string(),
                params: vec![("json".to_string(), Type::String)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        json_class.methods.insert(
            "stringify".to_string(),
            MethodInfo {
                name: "stringify".to_string(),
                params: vec![("value".to_string(), Type::Any)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        json_class.methods.insert(
            "parse_jsonp".to_string(),
            MethodInfo {
                name: "parse_jsonp".to_string(),
                params: vec![("jsonp".to_string(), Type::String)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("JSON".to_string(), json_class);

        // Crypto class — hashing/signing/encoding primitives. Registered so
        // `Crypto.*` type-checks in scripts (not just in models/controllers,
        // which aren't type-checked). Every method takes one `Any` param, which
        // keeps the arity check flexible (methods have varied/optional args).
        let mut crypto_class = ClassType::new("Crypto".to_string());
        let crypto_string_methods = [
            "sha256",
            "sha512",
            "sha1",
            "md5",
            "hmac",
            "canonical_json",
            "merkle_root",
            "ledger_hash",
            "encrypt",
            "decrypt",
            "argon2_hash",
            "password_hash",
            "modexp",
            "pkcs1_pad",
            "pkcs1_unpad",
            "totp_generate",
            "totp_secret",
            "totp_uri",
            "x25519_public_key",
            "x25519_shared_secret",
            "random_hex",
            "random_token",
        ];
        let crypto_bool_methods = [
            "secure_compare",
            "argon2_verify",
            "password_verify",
            "totp_verify",
        ];
        let crypto_any_methods = [
            "ed25519_keypair",
            "x25519_keypair",
            "random_bytes",
            "totp_step",
        ];
        for (names, ret) in [
            (&crypto_string_methods[..], Type::String),
            (&crypto_bool_methods[..], Type::Bool),
            (&crypto_any_methods[..], Type::Any),
        ] {
            for name in names {
                crypto_class.methods.insert(
                    name.to_string(),
                    MethodInfo {
                        name: name.to_string(),
                        params: vec![("args".to_string(), Type::Any)],
                        return_type: ret.clone(),
                        is_private: false,
                        is_protected: false,
                        is_static: true,
                    },
                );
            }
        }
        self.classes.insert("Crypto".to_string(), crypto_class);

        // Paseto class — PASETO v4 tokens (feature `paseto`, on by default).
        // Keys and tokens are PASERK strings (`k4.local.…`, `k4.secret.…`,
        // `k4.public.…`), so the key helpers and the two producers return
        // String; the three consumers return the claims as a Hash. Params are
        // `Any` for the same reason as Crypto's: the methods take (claims, key)
        // or (token, key) plus an optional options hash, and spelling that out
        // here would only add arity false-positives.
        #[cfg(feature = "paseto")]
        {
            let mut paseto_class = ClassType::new("Paseto".to_string());
            let paseto_string_methods = [
                "generate_local_key",
                "public_key",
                "key_id",
                "encrypt",
                "sign",
            ];
            let paseto_hash_methods = ["generate_key_pair", "decrypt", "verify", "decode_unsafe"];
            for (names, ret) in [
                (&paseto_string_methods[..], Type::String),
                (&paseto_hash_methods[..], Type::Any),
            ] {
                for name in names {
                    paseto_class.methods.insert(
                        name.to_string(),
                        MethodInfo {
                            name: name.to_string(),
                            params: vec![("args".to_string(), Type::Any)],
                            return_type: ret.clone(),
                            is_private: false,
                            is_protected: false,
                            is_static: true,
                        },
                    );
                }
            }
            self.classes.insert("Paseto".to_string(), paseto_class);
        }

        // WebAuthn class — server-side passkey ceremonies. Each method takes
        // one or two Hashes and returns a Hash (`{options, challenge}` or the
        // verified credential), so every return type is `Any` like Paseto's
        // hash-returning methods; `Any` params keep the arity check out of it.
        {
            let mut webauthn_class = ClassType::new("WebAuthn".to_string());
            for name in [
                "registration_options",
                "verify_registration",
                "authentication_options",
                "verify_authentication",
            ] {
                webauthn_class.methods.insert(
                    name.to_string(),
                    MethodInfo {
                        name: name.to_string(),
                        params: vec![("args".to_string(), Type::Any)],
                        return_type: Type::Any,
                        is_private: false,
                        is_protected: false,
                        is_static: true,
                    },
                );
            }
            self.classes.insert("WebAuthn".to_string(), webauthn_class);
        }

        // Saml class — SAML 2.0 single sign-on, service-provider side. Hashes
        // in, a Hash or a String out: `Any`, as for WebAuthn.
        {
            let mut saml_class = ClassType::new("Saml".to_string());
            for name in [
                "auth_request",
                "verify_response",
                "logout_request",
                "logout_response",
                "verify_logout_request",
                "verify_logout_response",
                "metadata",
                "parse_metadata",
                "test_response",
            ] {
                saml_class.methods.insert(
                    name.to_string(),
                    MethodInfo {
                        name: name.to_string(),
                        params: vec![("args".to_string(), Type::Any)],
                        return_type: Type::Any,
                        is_private: false,
                        is_protected: false,
                        is_static: true,
                    },
                );
            }
            self.classes.insert("Saml".to_string(), saml_class);
        }

        // Base64 class — `encode` returns a String; `decode` returns a String when
        // the bytes are valid UTF-8 and an Array of byte ints otherwise, so it is
        // typed `Any`. Both accept a String or a byte array, hence the `Any` param.
        let mut base64_class = ClassType::new("Base64".to_string());
        base64_class.methods.insert(
            "encode".to_string(),
            MethodInfo {
                name: "encode".to_string(),
                params: vec![("data".to_string(), Type::Any)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        base64_class.methods.insert(
            "decode".to_string(),
            MethodInfo {
                name: "decode".to_string(),
                params: vec![("data".to_string(), Type::Any)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        base64_class.methods.insert(
            "urlsafe_encode".to_string(),
            MethodInfo {
                name: "urlsafe_encode".to_string(),
                params: vec![("data".to_string(), Type::Any)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        base64_class.methods.insert(
            "urlsafe_decode".to_string(),
            MethodInfo {
                name: "urlsafe_decode".to_string(),
                params: vec![("data".to_string(), Type::String)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("Base64".to_string(), base64_class);

        // Hex class — same encode/decode shape as Base64.
        let mut hex_class = ClassType::new("Hex".to_string());
        hex_class.methods.insert(
            "encode".to_string(),
            MethodInfo {
                name: "encode".to_string(),
                params: vec![("data".to_string(), Type::Any)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        hex_class.methods.insert(
            "decode".to_string(),
            MethodInfo {
                name: "decode".to_string(),
                params: vec![("hex".to_string(), Type::String)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("Hex".to_string(), hex_class);

        // RsaKey / X509 — key-material readers. Both return component hashes.
        let mut rsa_key_class = ClassType::new("RsaKey".to_string());
        rsa_key_class.methods.insert(
            "private_from_pem".to_string(),
            MethodInfo {
                name: "private_from_pem".to_string(),
                params: vec![("pem".to_string(), Type::String)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        rsa_key_class.methods.insert(
            "public_from_pem".to_string(),
            MethodInfo {
                name: "public_from_pem".to_string(),
                params: vec![("pem".to_string(), Type::String)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        // verify(public_pem, message, signature, algorithm?) — one `Any`
        // param, like Crypto's, for the optional algorithm.
        rsa_key_class.methods.insert(
            "verify".to_string(),
            MethodInfo {
                name: "verify".to_string(),
                params: vec![("args".to_string(), Type::Any)],
                return_type: Type::Bool,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("RsaKey".to_string(), rsa_key_class);

        let mut x509_class = ClassType::new("X509".to_string());
        x509_class.methods.insert(
            "public_key".to_string(),
            MethodInfo {
                name: "public_key".to_string(),
                params: vec![("cert".to_string(), Type::Any)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        x509_class.methods.insert(
            "fingerprint".to_string(),
            MethodInfo {
                name: "fingerprint".to_string(),
                params: vec![("args".to_string(), Type::Any)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        x509_class.methods.insert(
            "spki_pin".to_string(),
            MethodInfo {
                name: "spki_pin".to_string(),
                params: vec![("args".to_string(), Type::Any)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        x509_class.methods.insert(
            "info".to_string(),
            MethodInfo {
                name: "info".to_string(),
                params: vec![("cert".to_string(), Type::Any)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        x509_class.methods.insert(
            "peer_certificate".to_string(),
            MethodInfo {
                name: "peer_certificate".to_string(),
                params: vec![("args".to_string(), Type::Any)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("X509".to_string(), x509_class);

        // TCP.check(host, port, timeout?) -> {"open", "latency_ms", "error"}.
        // One `Any` param: the timeout is positional or `timeout:`.
        let mut tcp_class = ClassType::new("TCP".to_string());
        tcp_class.methods.insert(
            "check".to_string(),
            MethodInfo {
                name: "check".to_string(),
                params: vec![("args".to_string(), Type::Any)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("TCP".to_string(), tcp_class);

        // HTTP class
        // HTTP client. Every verb takes a trailing optional options hash
        // (`headers`, `timeout`), so each signature ends in an `Any` param:
        // that lifts the arity cap (see checker/expressions/calls.rs) instead
        // of pinning a count the optional argument would fail. The list must
        // mirror `register_http_class` in interpreter/builtins/http_class.rs
        // — a verb missing here is a "Cannot access member" type error at
        // `soli check` / `soli -e` time even though it runs fine.
        let mut http_class = ClassType::new("HTTP".to_string());
        let url = || ("url".to_string(), Type::String);
        let body = || ("body".to_string(), Type::Any);
        let options = || ("options".to_string(), Type::Any);
        let urls = || ("urls".to_string(), Type::Array(Box::new(Type::String)));
        let future_string = || Type::Future(Box::new(Type::String));
        let future_any = || Type::Future(Box::new(Type::Any));
        type HttpMethodSig = (&'static str, Vec<(String, Type)>, Type);
        let http_methods: Vec<HttpMethodSig> = vec![
            // A String, or an Array<Int> under `{"response": "binary"}`.
            ("get", vec![url(), options()], future_any()),
            ("post", vec![url(), body(), options()], future_any()),
            ("put", vec![url(), body(), options()], future_any()),
            ("patch", vec![url(), body(), options()], future_any()),
            ("delete", vec![url(), options()], future_any()),
            ("head", vec![url(), options()], future_string()),
            (
                "download",
                vec![url(), ("path".to_string(), Type::String), options()],
                Type::Int,
            ),
            ("get_json", vec![url(), options()], future_any()),
            ("get_jsonp", vec![url(), options()], future_any()),
            ("post_json", vec![url(), body(), options()], future_any()),
            ("put_json", vec![url(), body(), options()], future_any()),
            ("patch_json", vec![url(), body(), options()], future_any()),
            (
                "request",
                vec![
                    ("method".to_string(), Type::String),
                    url(),
                    ("headers".to_string(), Type::Any),
                    body(),
                ],
                future_any(),
            ),
            (
                "get_all",
                vec![urls(), options()],
                Type::Array(Box::new(Type::Any)),
            ),
            (
                "get_all_json",
                vec![urls(), options()],
                Type::Array(Box::new(Type::Any)),
            ),
            (
                "parallel",
                vec![("requests".to_string(), Type::Any)],
                Type::Array(Box::new(Type::Any)),
            ),
            (
                "json_parse",
                vec![("text".to_string(), Type::String)],
                Type::Any,
            ),
            (
                "json_stringify",
                vec![("value".to_string(), Type::Any)],
                Type::String,
            ),
        ];
        for (name, params, return_type) in http_methods {
            http_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params,
                    return_type,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("HTTP".to_string(), http_class);

        // Pop3 email-reading class: `Pop3.new(host, user, pass, opts?)` returns
        // a client instance (typed Any, so its `.stat()/.list()/.fetch()/…`
        // calls are permissive, matching the Solidb instance pattern).
        let mut pop3_class = ClassType::new("Pop3".to_string());
        pop3_class.methods.insert(
            "new".to_string(),
            MethodInfo {
                name: "new".to_string(),
                params: vec![
                    ("host".to_string(), Type::String),
                    ("user".to_string(), Type::String),
                    ("password".to_string(), Type::String),
                    // Optional opts hash; `Any` also makes the arg count lenient.
                    ("opts".to_string(), Type::Any),
                ],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("Pop3".to_string(), pop3_class);

        // Imap email-reading class: `Imap.new(host, user, pass, opts?)` returns
        // a client instance (typed Any, so its `.select()/.search()/.fetch()/…`
        // calls are permissive, matching the Pop3/Solidb instance pattern).
        let mut imap_class = ClassType::new("Imap".to_string());
        imap_class.methods.insert(
            "new".to_string(),
            MethodInfo {
                name: "new".to_string(),
                params: vec![
                    ("host".to_string(), Type::String),
                    ("user".to_string(), Type::String),
                    ("password".to_string(), Type::String),
                    // Optional opts hash; `Any` also makes the arg count lenient.
                    ("opts".to_string(), Type::Any),
                ],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("Imap".to_string(), imap_class);

        // System class
        let mut system_class = ClassType::new("System".to_string());
        // `Any`, not `String`: `parse_argv` takes either a command line or
        // an argv array, and the array is the form that needs no shell and
        // no quoting — the one a caller should reach for. Declaring
        // `String` here refused it before it ran, and a caller who wrapped
        // the call in `rescue` saw nothing happen at all.
        system_class.methods.insert(
            "run".to_string(),
            MethodInfo {
                name: "run".to_string(),
                params: vec![("command".to_string(), Type::Any)],
                return_type: Type::Future(Box::new(Type::Any)),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        system_class.methods.insert(
            "run_sync".to_string(),
            MethodInfo {
                name: "run_sync".to_string(),
                params: vec![("command".to_string(), Type::Any)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        system_class.methods.insert(
            "argv".to_string(),
            MethodInfo {
                name: "argv".to_string(),
                params: vec![],
                return_type: Type::Array(Box::new(Type::String)),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("System".to_string(), system_class);

        // Markdown class
        let mut markdown_class = ClassType::new("Markdown".to_string());
        markdown_class.methods.insert(
            "to_html".to_string(),
            MethodInfo {
                name: "to_html".to_string(),
                params: vec![("markdown".to_string(), Type::String)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        markdown_class.methods.insert(
            "to_safe_html".to_string(),
            MethodInfo {
                name: "to_safe_html".to_string(),
                params: vec![("markdown".to_string(), Type::String)],
                return_type: Type::String,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        // Markdown.to_spans(markdown) -> Array of span hashes for PDF inline rich text.
        markdown_class.methods.insert(
            "to_spans".to_string(),
            MethodInfo {
                name: "to_spans".to_string(),
                params: vec![("markdown".to_string(), Type::String)],
                return_type: Type::Array(Box::new(Type::Any)),
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("Markdown".to_string(), markdown_class);

        // Cache class
        let mut cache_class = ClassType::new("Cache".to_string());
        for name in &[
            "set",
            "get",
            "delete",
            "has",
            "clear",
            "clear_expired",
            "keys",
            "size",
            "ttl",
            "touch",
            "configure",
        ] {
            cache_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: vec![("args".to_string(), Type::Any)],
                    return_type: Type::Any,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("Cache".to_string(), cache_class);

        // KV class
        let mut kv_class = ClassType::new("KV".to_string());
        for name in &[
            "set",
            "get",
            "delete",
            "exists",
            "keys",
            "ttl",
            "expire",
            "persist",
            "rename",
            "type",
            "incr",
            "decr",
            "incrby",
            "decrby",
            "incrbyfloat",
            "setnx",
            "getset",
            "getdel",
            "append",
            "strlen",
            "mget",
            "mset",
            "pexpire",
            "pttl",
            "expireat",
            "touch",
            "unlink",
            "lpush",
            "rpush",
            "lpop",
            "rpop",
            "lrange",
            "llen",
            "lindex",
            "lset",
            "lrem",
            "ltrim",
            "rpoplpush",
            "sadd",
            "srem",
            "smembers",
            "sismember",
            "scard",
            "spop",
            "srandmember",
            "sinter",
            "sunion",
            "sdiff",
            "smismember",
            "smove",
            "hset",
            "hget",
            "hdel",
            "hgetall",
            "hexists",
            "hkeys",
            "hlen",
            "hsetnx",
            "hincrby",
            "hincrbyfloat",
            "hmget",
            "hvals",
            "zadd",
            "zrem",
            "zscore",
            "zincrby",
            "zrank",
            "zrevrank",
            "zcard",
            "zcount",
            "zrange",
            "zrevrange",
            "zrangebyscore",
            "setbit",
            "getbit",
            "bitcount",
            "pfadd",
            "pfcount",
            "pfmerge",
            "ping",
            "dbsize",
            "flushdb",
            "cmd",
            "configure",
        ] {
            kv_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: vec![("args".to_string(), Type::Any)],
                    return_type: Type::Any,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("KV".to_string(), kv_class);

        // ES — the es driver. Static methods only, arguments checked at run
        // time (options hashes and either-typed records).
        #[cfg(feature = "es")]
        {
            let mut es_class = ClassType::new("ES".to_string());
            for name in crate::hooks::es_methods() {
                es_class.methods.insert(
                    name.to_string(),
                    MethodInfo {
                        name: name.to_string(),
                        params: vec![("args".to_string(), Type::Any)],
                        return_type: Type::Any,
                        is_private: false,
                        is_protected: false,
                        is_static: true,
                    },
                );
            }
            self.classes.insert("ES".to_string(), es_class);
        }

        // Native class — Native.notify(channel, payload) -> Int (clients
        // reached), Native.subscribers(channel) -> Int,
        // Native.channel_token(channel) -> String.
        let mut native_class = ClassType::new("Native".to_string());
        for (name, return_type) in [
            ("notify", Type::Int),
            ("subscribers", Type::Int),
            ("channel_token", Type::String),
        ] {
            native_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: vec![("args".to_string(), Type::Any)],
                    return_type,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("Native".to_string(), native_class);

        // Apns class — Apns.send(device_token, payload, options) -> Hash
        // {status, reason}; Apns.token(key, key_id, team_id) -> String.
        let mut apns_class = ClassType::new("Apns".to_string());
        for (name, return_type) in [("send", Type::Any), ("token", Type::String)] {
            apns_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: vec![("args".to_string(), Type::Any)],
                    return_type,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("Apns".to_string(), apns_class);

        // Fcm class — Fcm.send(device_token, payload, options) -> Hash
        // {status, reason}; Fcm.access_token(service_account_json) -> String.
        let mut fcm_class = ClassType::new("Fcm".to_string());
        for (name, return_type) in [("send", Type::Any), ("access_token", Type::String)] {
            fcm_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: vec![("args".to_string(), Type::Any)],
                    return_type,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("Fcm".to_string(), fcm_class);

        // Geo class — distance/bearing return Float, bounding_box and
        // geohash_decode return hashes, geohash returns a String.
        let mut geo_class = ClassType::new("Geo".to_string());
        for (name, return_type) in [
            ("distance", Type::Float),
            ("bearing", Type::Float),
            ("bounding_box", Type::Any),
            ("geohash", Type::String),
            ("geohash_decode", Type::Any),
        ] {
            geo_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: vec![("args".to_string(), Type::Any)],
                    return_type,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("Geo".to_string(), geo_class);

        // Push class — Push.deliver(channel, payload, options) -> Hash
        // {reached_live, transport, sent, failed, prune}.
        let mut push_class = ClassType::new("Push".to_string());
        push_class.methods.insert(
            "deliver".to_string(),
            MethodInfo {
                name: "deliver".to_string(),
                params: vec![("args".to_string(), Type::Any)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("Push".to_string(), push_class);

        // Updater class — Updater.version()/check()/apply() for artifact
        // auto-update (soli build --update-url).
        let mut updater_class = ClassType::new("Updater".to_string());
        for name in ["version", "check", "apply"] {
            updater_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: vec![],
                    return_type: Type::Any,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("Updater".to_string(), updater_class);

        // Zeus class — Zeus.load(name) -> a class whose static methods are the
        // functions of a compiled library, known only once it is loaded.
        let mut zeus_class = ClassType::new("Zeus".to_string());
        zeus_class.methods.insert(
            "load".to_string(),
            MethodInfo {
                name: "load".to_string(),
                params: vec![("name".to_string(), Type::String)],
                return_type: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: true,
            },
        );
        self.classes.insert("Zeus".to_string(), zeus_class);

        // AppLinks class — AppLinks.android/apple/android_origin(...) -> String (the
        // association-file JSON).
        let mut app_links_class = ClassType::new("AppLinks".to_string());
        for name in ["android", "apple", "android_origin"] {
            app_links_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: vec![("args".to_string(), Type::Any)],
                    return_type: Type::String,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("AppLinks".to_string(), app_links_class);

        // UUID class — UUID.v4() / UUID.v7() -> String
        let mut uuid_class = ClassType::new("UUID".to_string());
        for name in &["v4", "v7"] {
            uuid_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: vec![],
                    return_type: Type::String,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("UUID".to_string(), uuid_class);

        // ULID class — ULID.generate() / ULID.new() -> String
        let mut ulid_class = ClassType::new("ULID".to_string());
        for name in &["generate", "new"] {
            ulid_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: vec![],
                    return_type: Type::String,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("ULID".to_string(), ulid_class);

        // NanoID class — NanoID.generate(size?, alphabet?) / NanoID.new(...) -> String
        let mut nanoid_class = ClassType::new("NanoID".to_string());
        for name in &["generate", "new"] {
            nanoid_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: vec![
                        ("size".to_string(), Type::Any),
                        ("alphabet".to_string(), Type::Any),
                    ],
                    return_type: Type::String,
                    is_private: false,
                    is_protected: false,
                    is_static: true,
                },
            );
        }
        self.classes.insert("NanoID".to_string(), nanoid_class);

        // `PDF` and `JWT` are the class form of the `pdf_*` and `jwt_*`
        // functions. One `Any` parameter lifts the arity check (the native
        // reports a wrong count). `absorb_runtime_globals` leaves a verb that
        // is already here alone, so these stay variadic.
        let mut static_any = |name: &str, methods: &[&str]| {
            let mut class = ClassType::new(name.to_string());
            for method in methods {
                class.methods.insert(
                    (*method).to_string(),
                    MethodInfo {
                        name: (*method).to_string(),
                        params: vec![("args".to_string(), Type::Any)],
                        return_type: Type::Any,
                        is_private: false,
                        is_protected: false,
                        is_static: true,
                    },
                );
            }
            self.classes.insert(name.to_string(), class);
        };
        static_any(
            "PDF",
            &[
                "render",
                "preview",
                "layout_map",
                "from_markdown",
                "preview_from_markdown",
                "fill",
                "merge",
                "text",
                "pages",
                "stamp",
                "sign",
                "verify",
                "extract_facturx",
                "attachments",
                "response",
                "preview_response",
                "facturx",
                "facturx_from_invoice",
                "invoice_data",
            ],
        );
        static_any("JWT", &["sign", "verify", "decode_unsafe"]);
        static_any(
            "Session",
            &[
                "get",
                "set",
                "delete",
                "has",
                "destroy",
                "regenerate",
                "id",
                "driver",
                "configure",
                "config",
                "flash",
                "flash_now",
                "flashes",
            ],
        );
        static_any("Cookie", &["set", "read", "signed", "encrypted"]);
        static_any(
            "Channel",
            &[
                "join",
                "leave",
                "send",
                "close",
                "broadcast_all",
                "broadcast_room",
                "broadcast",
                "clients",
                "clients_in",
                "count",
                "list_presence",
                "presence_count",
                "get_presence",
                "subscribe",
                "sse_broadcast",
                "subscribers",
            ],
        );
        static_any("Path", &["join", "dirname", "basename", "extname"]);
        static_any("Zip", &["entries", "read", "read_text", "create"]);
        static_any("Component", &[]);

        // `Bytes`: three constructors, and the instance methods a value
        // built by them answers. Typed, so `data: Bytes` then `data.length`
        // reads as an Int, as it runs.
        let bytes_type = || Type::Class(ClassType::new("Bytes".to_string()));
        let mut bytes_class = ClassType::new("Bytes".to_string());
        type Signature = (&'static str, bool, Vec<(String, Type)>, Type);
        let methods: [Signature; 8] = [
            (
                "from_base64",
                true,
                vec![("encoded".to_string(), Type::String)],
                bytes_type(),
            ),
            (
                "from_string",
                true,
                vec![("text".to_string(), Type::String)],
                bytes_type(),
            ),
            (
                "from_array",
                true,
                vec![("bytes".to_string(), Type::Array(Box::new(Type::Int)))],
                bytes_type(),
            ),
            ("length", false, Vec::new(), Type::Int),
            (
                "slice",
                false,
                vec![
                    ("start".to_string(), Type::Int),
                    ("end".to_string(), Type::Int),
                ],
                bytes_type(),
            ),
            ("to_base64", false, Vec::new(), Type::String),
            ("to_string", false, Vec::new(), Type::String),
            (
                "to_array",
                false,
                Vec::new(),
                Type::Array(Box::new(Type::Int)),
            ),
        ];
        for (name, is_static, params, return_type) in methods {
            bytes_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params,
                    return_type,
                    is_private: false,
                    is_protected: false,
                    is_static,
                },
            );
        }
        self.classes.insert("Bytes".to_string(), bytes_class);

        // `Floats`: an array of numbers that a compiled library reads in place.
        let floats_type = || Type::Class(ClassType::new("Floats".to_string()));
        let numbers = || Type::Array(Box::new(Type::Float));
        let mut floats_class = ClassType::new("Floats".to_string());
        for (name, is_static, param, return_type) in [
            ("new", true, Some(("length", Type::Int)), floats_type()),
            (
                "from_array",
                true,
                Some(("numbers", numbers())),
                floats_type(),
            ),
            ("length", false, None, Type::Int),
            ("fill", false, Some(("number", Type::Float)), floats_type()),
            ("to_array", false, None, numbers()),
        ] {
            floats_class.methods.insert(
                name.to_string(),
                MethodInfo {
                    name: name.to_string(),
                    params: param
                        .into_iter()
                        .map(|(name, ty): (&str, Type)| (name.to_string(), ty))
                        .collect(),
                    return_type,
                    is_private: false,
                    is_protected: false,
                    is_static,
                },
            );
        }
        self.classes.insert("Floats".to_string(), floats_class);

        let mut policy = ClassType::new("Policy".to_string());
        policy.fields.insert(
            "user".to_string(),
            FieldInfo {
                name: "user".to_string(),
                ty: Type::Any,
                is_private: false,
                is_protected: false,
                is_static: false,
            },
        );
        for method in [
            "index?",
            "show?",
            "create?",
            "new?",
            "update?",
            "edit?",
            "destroy?",
            "signed_in?",
        ] {
            policy.methods.insert(
                method.to_string(),
                MethodInfo {
                    name: method.to_string(),
                    params: Vec::new(),
                    return_type: Type::Any,
                    is_private: false,
                    is_protected: false,
                    is_static: false,
                },
            );
        }
        self.classes.insert("Policy".to_string(), policy);
    }

    /// Enter a new scope.
    pub fn push_scope(&mut self) {
        self.push_scope_of(false);
    }

    /// Enter the body of a branch, a loop or a `try`. A `let` lives and dies
    /// there; what a bare assignment makes outlives it
    /// ([`Self::define_assigned`]).
    pub fn push_block_scope(&mut self) {
        self.push_scope_of(true);
    }

    fn push_scope_of(&mut self, block: bool) {
        self.scopes.push(HashMap::new());
        self.blocks.push(block);
        self.annotated.push(HashSet::new());
        self.function_aliases.push(HashMap::new());
        self.collection_aliases.push(HashMap::new());
    }

    /// Exit the current scope.
    pub fn pop_scope(&mut self) {
        self.scopes.pop();
        self.blocks.pop();
        self.annotated.pop();
        self.function_aliases.pop();
        self.collection_aliases.pop();
    }

    pub(crate) fn function_origin<'a>(&'a self, name: &'a str) -> &'a str {
        self.function_aliases
            .get(self.binding_depth(name))
            .and_then(|aliases| aliases.get(name))
            .map_or(name, String::as_str)
    }

    pub(crate) fn set_function_origin(&mut self, name: &str, origin: Option<String>) {
        let depth = self.binding_depth(name);
        if let Some(aliases) = self.function_aliases.get_mut(depth) {
            if let Some(key) = origin {
                aliases.insert(name.to_owned(), key);
            } else {
                aliases.remove(name);
            }
        }
    }

    pub(crate) fn collection_alias(&self, name: &str) -> Option<CollectionAlias> {
        let i = self
            .scopes
            .iter()
            .rposition(|scope| scope.contains_key(name))?;
        self.collection_aliases[i].get(name).copied()
    }

    pub(crate) fn set_collection_alias(&mut self, name: &str, alias: Option<CollectionAlias>) {
        if let Some(i) = self
            .scopes
            .iter()
            .rposition(|scope| scope.contains_key(name))
        {
            if let Some(alias) = alias {
                self.collection_aliases[i].insert(name.to_owned(), alias);
            } else {
                self.collection_aliases[i].remove(name);
            }
        }
    }

    pub(crate) fn binding_depth(&self, name: &str) -> usize {
        self.scopes
            .iter()
            .rposition(|s| s.contains_key(name))
            .unwrap_or_default()
    }

    pub(crate) fn has_contract(&self, name: &str) -> bool {
        self.scopes
            .iter()
            .rposition(|scope| scope.contains_key(name))
            .is_some_and(|i| {
                self.annotated[i].contains(name)
                    || matches!(
                        self.collection_aliases[i].get(name),
                        Some(CollectionAlias::Value)
                    )
            })
    }

    /// Define a variable in the current scope.
    pub fn define(&mut self, name: String, ty: Type) {
        self.define_at(self.scopes.len().saturating_sub(1), name, ty);
    }

    /// Define the variable a bare `name = value` makes: in the function (or
    /// the top level) around the branches and loops it is written in.
    pub fn define_assigned(&mut self, name: String, ty: Type) {
        let function = self.blocks.iter().rposition(|block| !block);
        self.define_at(function.unwrap_or_default(), name, ty);
    }

    fn define_at(&mut self, depth: usize, name: String, ty: Type) {
        if let Some(functions) = self.function_aliases.get_mut(depth) {
            functions.remove(&name);
        }
        if let Some(aliases) = self.collection_aliases.get_mut(depth) {
            aliases.remove(&name);
        }
        if let Some(annotated) = self.annotated.get_mut(depth) {
            annotated.remove(&name);
        }
        if let Some(scope) = self.scopes.get_mut(depth) {
            scope.insert(name, ty);
        }
    }

    /// Define a variable whose type was declared (`let x: Int`, a parameter),
    /// which a reassignment must then respect rather than widen.
    pub fn define_annotated(&mut self, name: String, ty: Type) {
        if let Some(functions) = self.function_aliases.last_mut() {
            functions.remove(&name);
        }
        if let Some(aliases) = self.collection_aliases.last_mut() {
            aliases.remove(&name);
        }
        if let Some(annotated) = self.annotated.last_mut() {
            annotated.insert(name.clone());
        }
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, ty);
        }
    }

    /// Whether `name` is a variable of some scope that nobody annotated, so
    /// a reassignment of another type may widen it.
    pub fn is_widenable(&self, name: &str) -> bool {
        if let Some((_, annotated)) = self
            .scopes
            .iter()
            .zip(&self.annotated)
            .rev()
            .find(|(scope, _)| scope.contains_key(name))
        {
            return !annotated.contains(name);
        }
        static_base().globals.contains_key(name) || runtime_overlay().globals.contains(name)
    }

    /// Whether `name` is a variable of some scope (rather than only a
    /// function, a class, or nothing).
    pub fn is_variable(&self, name: &str) -> bool {
        self.scopes.iter().any(|scope| scope.contains_key(name))
            || static_base().globals.contains_key(name)
            || runtime_overlay().globals.contains(name)
    }

    /// Whether `name` is a variable of a scope inside the global one: a
    /// local of the function being checked or of one around it.
    pub fn is_local(&self, name: &str) -> bool {
        self.scopes
            .iter()
            .skip(1)
            .any(|scope| scope.contains_key(name))
    }

    /// Replace the type of the variable `name` in the scope that holds it.
    pub fn widen(&mut self, name: &str, ty: Type) {
        if let Some(scope) = self
            .scopes
            .iter_mut()
            .rev()
            .find(|scope| scope.contains_key(name))
        {
            scope.insert(name.to_string(), ty);
        } else if (static_base().globals.contains_key(name)
            || runtime_overlay().globals.contains(name))
            && !self.scopes.is_empty()
        {
            self.scopes[0].insert(name.to_string(), ty);
        }
    }

    /// Look up a variable's type.
    pub fn get(&self, name: &str) -> Option<Type> {
        // Search scopes from innermost to outermost
        for scope in self.scopes.iter().rev() {
            if let Some(ty) = scope.get(name) {
                return Some(ty.clone());
            }
        }

        // Check user-defined functions and classes first
        if let Some(ty) = self.functions.get(name) {
            return Some(ty.clone());
        }
        if let Some(class) = self.classes.get(name) {
            return Some(Type::Class(class.clone()));
        }
        // An interface read as a value (`implements?(PaymentGateway)`): the
        // engines declare one, which has no member the checker models.
        if self.interfaces.contains_key(name) {
            return Some(Type::Any);
        }

        // Fall back to the shared static base environment
        let base = static_base();
        if let Some(ty) = base.globals.get(name) {
            return Some(ty.clone());
        }
        if let Some(ty) = base.functions.get(name) {
            return Some(ty.clone());
        }
        if let Some(class) = base.classes.get(name) {
            let class = runtime_overlay()
                .enriched_classes
                .get(name)
                .unwrap_or(class);
            return Some(Type::Class(class.clone()));
        }

        // Finally, runtime-installed globals not statically modelled
        if runtime_overlay().globals.contains(name) {
            return Some(Type::Any);
        }

        None
    }

    /// Every name visible here, one list per scope, innermost first (the
    /// class's members, then the globals last), for a "did you mean" that
    /// prefers a nearer name.
    pub fn visible_name_scopes(&self) -> Vec<Vec<String>> {
        let mut out: Vec<Vec<String>> = self
            .scopes
            .iter()
            .rev()
            .map(|scope| scope.keys().cloned().collect())
            .collect();
        if let Some(class) = self.current_class_type() {
            out.push(class.member_names());
        }
        let base = static_base();
        let overlay = runtime_overlay();
        let mut globals: Vec<String> = self.functions.keys().cloned().collect();
        globals.extend(self.classes.keys().cloned());
        globals.extend(self.enums.keys().cloned());
        globals.extend(self.interfaces.keys().cloned());
        globals.extend(base.globals.keys().cloned());
        globals.extend(base.functions.keys().cloned());
        globals.extend(base.classes.keys().cloned());
        globals.extend(overlay.globals.iter().cloned());
        out.push(globals);
        out
    }

    /// Share what is declared so far with every copy made from here on.
    pub(crate) fn share_declarations(&mut self) {
        self.classes.share();
        self.enums.share();
        self.interfaces.share();
        self.functions.share();
    }

    /// Define a class type.
    pub fn define_class(&mut self, class: ClassType) {
        self.classes.insert(class.name.clone(), class);
    }

    /// Get a class type.
    pub fn get_class(&self, name: &str) -> Option<&ClassType> {
        if let Some(class) = self.classes.get(name) {
            return Some(class);
        }
        let base = static_base();
        if let Some(class) = base.classes.get(name) {
            return Some(
                runtime_overlay()
                    .enriched_classes
                    .get(name)
                    .unwrap_or(class),
            );
        }
        None
    }

    /// Define an enum type (its variant set, for exhaustiveness checking).
    pub fn define_enum(&mut self, enum_type: EnumType) {
        self.enums.insert(enum_type.name.clone(), enum_type);
    }

    /// Get an enum type.
    pub fn get_enum(&self, name: &str) -> Option<&EnumType> {
        self.enums.get(name)
    }

    /// Define an interface type.
    pub fn define_interface(&mut self, iface: InterfaceType) {
        self.interfaces.insert(iface.name.clone(), iface);
    }

    /// Settle `extends` between the declared interfaces: each takes the
    /// signatures of its ancestors it does not declare itself, and each
    /// ancestor learns who extends it (`extended_by`). Run once every
    /// interface is declared; running it again changes nothing.
    pub fn resolve_interfaces(&mut self) {
        let names: Vec<String> = self.interfaces.keys().cloned().collect();
        let mut ancestry: Vec<(String, Vec<String>)> = Vec::new();
        for name in &names {
            let mut seen: Vec<String> = Vec::new();
            let mut seen_set = HashSet::new();
            let mut queue: Vec<String> = self
                .interfaces
                .get(name)
                .map(|i| i.parents.clone())
                .unwrap_or_default();
            while let Some(parent) = queue.pop() {
                if &parent == name || !seen_set.insert(parent.clone()) {
                    continue;
                }
                if let Some(iface) = self.interfaces.get(&parent) {
                    queue.extend(iface.parents.iter().cloned());
                }
                seen.push(parent);
            }
            ancestry.push((name.clone(), seen));
        }
        for (name, ancestors) in &ancestry {
            for ancestor in ancestors {
                let inherited: Vec<(String, MethodSignature)> = self
                    .interfaces
                    .get(ancestor)
                    .map(|a| {
                        a.methods
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(iface) = self.interfaces.get_mut(name) {
                    for (method, signature) in inherited {
                        iface.methods.entry(method).or_insert(signature);
                    }
                }
                if let Some(parent) = self.interfaces.get_mut(ancestor) {
                    if !parent.extended_by.contains(name) {
                        parent.extended_by.push(name.clone());
                    }
                }
            }
        }
    }

    /// Get an interface type.
    pub fn get_interface(&self, name: &str) -> Option<&InterfaceType> {
        self.interfaces.get(name)
    }

    /// Whether a function `name` was defined here, builtins left out.
    pub(crate) fn has_function(&self, name: &str) -> bool {
        self.functions.contains_key(name)
    }

    /// Define a function type.
    pub fn define_function(&mut self, name: String, ty: Type) {
        self.functions.insert(name, ty);
    }

    /// Set the current class context.
    pub fn set_current_class(&mut self, name: Option<String>) {
        self.current_class = name;
    }

    /// Get the current class context.
    pub fn current_class(&self) -> Option<&str> {
        self.current_class.as_deref()
    }

    /// Get the current class type.
    pub fn current_class_type(&self) -> Option<&ClassType> {
        self.current_class
            .as_deref()
            .and_then(|n| self.get_class(n))
    }

    /// Set the expected return type for the current function.
    pub fn set_return_type(&mut self, ty: Option<Type>) {
        self.current_function_return = ty;
    }

    /// Get the expected return type for the current function.
    pub fn return_type(&self) -> Option<&Type> {
        self.current_function_return.as_ref()
    }
}

impl Default for TypeEnvironment {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::type_repr::{ClassType, InterfaceType, MethodSignature};

    fn fresh() -> TypeEnvironment {
        TypeEnvironment::new()
    }

    // ---------- builtin pre-registration ----------

    #[test]
    fn new_registers_request_global_params() {
        let env = fresh();
        assert!(matches!(env.get("params"), Some(Type::Any)));
    }

    #[test]
    fn new_registers_print_as_function_to_void() {
        let env = fresh();
        let ty = env.get("print").expect("print should be registered");
        match ty {
            Type::Function { return_type, .. } => assert_eq!(*return_type, Type::Void),
            other => panic!("expected Function, got {other:?}"),
        }
    }

    #[test]
    fn new_registers_str_int_float_conversions() {
        let env = fresh();
        for (name, expected_ret) in &[
            ("str", Type::String),
            ("int", Type::Int),
            ("float", Type::Float),
        ] {
            let ty = env
                .get(name)
                .unwrap_or_else(|| panic!("{name} should be registered"));
            match ty {
                Type::Function { return_type, .. } => assert_eq!(&*return_type, expected_ret),
                other => panic!("{name}: expected Function, got {other:?}"),
            }
        }
    }

    #[test]
    fn default_equals_new_for_builtin_visibility() {
        // Default::default() must surface the same builtins as ::new().
        let env = TypeEnvironment::default();
        assert!(env.get("print").is_some());
        assert!(env.get("params").is_some());
    }

    // ---------- scopes / define / get ----------

    #[test]
    fn define_in_top_scope_is_visible_to_get() {
        let mut env = fresh();
        env.define("x".to_string(), Type::Int);
        assert_eq!(env.get("x"), Some(Type::Int));
    }

    #[test]
    fn get_returns_none_for_unknown_name() {
        let env = fresh();
        assert!(env.get("definitely_does_not_exist_xyz").is_none());
    }

    #[test]
    fn inner_scope_shadows_outer() {
        let mut env = fresh();
        env.define("x".to_string(), Type::Int);
        env.push_scope();
        env.define("x".to_string(), Type::String);
        assert_eq!(env.get("x"), Some(Type::String));
    }

    #[test]
    fn pop_scope_restores_outer_binding() {
        let mut env = fresh();
        env.define("x".to_string(), Type::Int);
        env.push_scope();
        env.define("x".to_string(), Type::String);
        env.pop_scope();
        assert_eq!(env.get("x"), Some(Type::Int));
    }

    #[test]
    fn lookup_walks_outward_for_inner_scope_misses() {
        let mut env = fresh();
        env.define("outer".to_string(), Type::Bool);
        env.push_scope();
        // No "outer" defined here — the walk falls back to the outer scope.
        assert_eq!(env.get("outer"), Some(Type::Bool));
        env.pop_scope();
    }

    #[test]
    fn pop_scope_is_silent_when_only_root_scope_left() {
        // Defensive: pop_scope shouldn't panic if called more times than
        // push_scope. It empties the scope stack — and a subsequent
        // define() then silently no-ops (per the docs on define).
        let mut env = fresh();
        env.pop_scope();
        // No panic. After this, define silently no-ops; get still finds
        // builtins and classes via the function/class fallbacks.
        env.define("x".to_string(), Type::Int);
        assert!(env.get("x").is_none());
        // builtins still resolve via the functions map.
        assert!(env.get("print").is_some());
    }

    #[test]
    fn function_lookup_falls_through_when_no_local_binding() {
        let mut env = fresh();
        env.define_function(
            "my_fn".to_string(),
            Type::Function {
                params: vec![Type::Int],
                return_type: Box::new(Type::Bool),
            },
        );
        match env.get("my_fn") {
            Some(Type::Function { return_type, .. }) => assert_eq!(*return_type, Type::Bool),
            other => panic!("expected Function, got {other:?}"),
        }
    }

    #[test]
    fn local_variable_shadows_builtin_function() {
        // If a user defines `let print = 1`, the local should shadow the
        // builtin `print` function on lookup.
        let mut env = fresh();
        env.define("print".to_string(), Type::Int);
        assert_eq!(env.get("print"), Some(Type::Int));
    }

    // ---------- classes ----------

    #[test]
    fn define_and_get_class_round_trip() {
        let mut env = fresh();
        env.define_class(ClassType::new("Foo".to_string()));
        let c = env.get_class("Foo").expect("class should be registered");
        assert_eq!(c.name, "Foo");
    }

    #[test]
    fn get_class_returns_none_for_unknown_name() {
        let env = fresh();
        assert!(env.get_class("Nope").is_none());
    }

    #[test]
    fn class_is_also_resolvable_via_get_as_type() {
        let mut env = fresh();
        env.define_class(ClassType::new("User".to_string()));
        match env.get("User") {
            Some(Type::Class(c)) => assert_eq!(c.name, "User"),
            other => panic!("expected Class type, got {other:?}"),
        }
    }

    #[test]
    fn redefining_class_overwrites_previous_entry() {
        let mut env = fresh();
        let mut a = ClassType::new("X".to_string());
        a.interfaces.push("OldIface".to_string());
        env.define_class(a);

        let mut b = ClassType::new("X".to_string());
        b.interfaces.push("NewIface".to_string());
        env.define_class(b);

        let c = env.get_class("X").unwrap();
        assert_eq!(c.interfaces, vec!["NewIface".to_string()]);
    }

    // ---------- interfaces ----------

    #[test]
    fn define_and_get_interface_round_trip() {
        let mut env = fresh();
        let mut iface = InterfaceType::new("Greeter".to_string());
        iface.methods.insert(
            "greet".to_string(),
            MethodSignature {
                name: "greet".to_string(),
                params: vec![],
                return_type: Type::String,
            },
        );
        env.define_interface(iface);

        let i = env
            .get_interface("Greeter")
            .expect("interface should be registered");
        assert_eq!(i.name, "Greeter");
        assert!(i.methods.contains_key("greet"));
    }

    #[test]
    fn get_interface_returns_none_for_unknown_name() {
        assert!(fresh().get_interface("Nope").is_none());
    }

    #[test]
    fn an_interface_read_as_a_value_is_any() {
        // `implements?(OnlyIface)`: the engines declare a value for an
        // interface (#1303), which get() reads as `Any`. Its type, for an
        // annotation, still comes from get_interface.
        let mut env = fresh();
        env.define_interface(InterfaceType::new("OnlyIface".to_string()));
        assert_eq!(env.get("OnlyIface"), Some(Type::Any));
        assert!(env.get_interface("OnlyIface").is_some());
    }

    // ---------- current class context ----------

    #[test]
    fn current_class_starts_none() {
        let env = fresh();
        assert!(env.current_class().is_none());
        assert!(env.current_class_type().is_none());
    }

    #[test]
    fn set_and_read_current_class() {
        let mut env = fresh();
        env.define_class(ClassType::new("Cat".to_string()));
        env.set_current_class(Some("Cat".to_string()));
        assert_eq!(env.current_class(), Some("Cat"));
        assert_eq!(
            env.current_class_type().map(|c| c.name.clone()),
            Some("Cat".to_string())
        );
    }

    #[test]
    fn current_class_type_is_none_when_class_not_registered() {
        // current_class points at a name; current_class_type only resolves
        // it if the class was actually defined. Pin that this is silent.
        let mut env = fresh();
        env.set_current_class(Some("MissingClass".to_string()));
        assert_eq!(env.current_class(), Some("MissingClass"));
        assert!(env.current_class_type().is_none());
    }

    #[test]
    fn clearing_current_class_returns_none() {
        let mut env = fresh();
        env.define_class(ClassType::new("X".to_string()));
        env.set_current_class(Some("X".to_string()));
        env.set_current_class(None);
        assert!(env.current_class().is_none());
        assert!(env.current_class_type().is_none());
    }

    // ---------- return type tracking ----------

    #[test]
    fn return_type_round_trip() {
        let mut env = fresh();
        assert!(env.return_type().is_none());
        env.set_return_type(Some(Type::Int));
        assert_eq!(env.return_type(), Some(&Type::Int));
        env.set_return_type(None);
        assert!(env.return_type().is_none());
    }
}
