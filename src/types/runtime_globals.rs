//! What the runtime defines, read from the runtime.
//!
//! The checker models the names it knows precisely — `len`, `str`, `HTTP`,
//! `I18n`. Everything else the interpreter installs used to be invisible to
//! it, and every reference to one read as `Undefined variable` on code that
//! runs: `describe` in a spec, `RateLimiter` in a model, `middleware` in
//! `config/routes.sl`. On one real application that was 140 of 237 reported
//! errors, all false, which is how `soli check` ends up outside a project's
//! verification gate — and a gate one has learnt to ignore protects nothing.
//!
//! A second hand-written list would drift the same way (`lint::rules::scope`'s
//! `WELL_KNOWN_GLOBALS` is already one, and it too was missing `middleware`
//! and `RateLimiter`). So the list is *derived*: register the builtins into a
//! throwaway environment, ask it what it now holds, and parse the preludes the
//! runtime evaluates as Soli source — the routing DSL, the mailer, the form
//! builder — for what they declare. A builtin added anywhere is known here on
//! the next build, with nothing to maintain.
//!
//! Two sets, not one, because the runtime has two. `register_builtins` takes a
//! flag: a served application does **not** get `describe`, `test`, `expect` or
//! `as_guest`, and a `describe(...)` in a controller is therefore a real error
//! worth reporting. So the served namespace is seeded always, and the test DSL
//! only for a file that `soli test` would run — see `test_dsl_globals`.

use std::sync::OnceLock;

pub use soli_types::RuntimeGlobal;

/// The runtime's global namespace. Computed once per process.
pub(crate) fn runtime_globals() -> &'static [RuntimeGlobal] {
    static GLOBALS: OnceLock<Vec<RuntimeGlobal>> = OnceLock::new();
    GLOBALS.get_or_init(collect)
}

fn collect() -> Vec<RuntimeGlobal> {
    use crate::interpreter::value::Value;

    // `false`: what a served application holds. The test DSL is seeded
    // separately, per file (`test_dsl_globals`).
    let mut globals: Vec<RuntimeGlobal> = registered(false)
        .into_iter()
        .map(|(name, value)| {
            let bare_verbs = match &value {
                Value::Class(class) => (
                    bare_natives(&class.native_static_methods),
                    bare_natives(&class.native_methods),
                ),
                _ => Default::default(),
            };
            let class_verbs = match &value {
                Value::Class(class) => {
                    let mut verbs: Vec<String> = class
                        .native_static_methods
                        .keys()
                        .chain(class.native_methods.keys())
                        .cloned()
                        .collect();
                    verbs.sort();
                    verbs.dedup();
                    Some(verbs)
                }
                _ => None,
            };
            RuntimeGlobal {
                name,
                class_verbs,
                bare_verbs,
            }
        })
        .collect();

    // What the runtime installs as Soli source rather than as Rust: the
    // routing verbs, the mailer prelude (`Mailer`, `Message`), the form
    // builder (`form_with`, `csrf_field`, `button_to`), the upload helpers.
    // Parsed rather than transcribed, for the same reason as everything else
    // here.
    for names in PRELUDE_NAMES {
        globals.extend(names.iter().map(|name| RuntimeGlobal {
            name: name.to_string(),
            class_verbs: None,
            bare_verbs: Default::default(),
        }));
    }

    // Request-scope names are seeded per file, like the test DSL.
    globals.retain(|g| !REQUEST_ONLY.contains(&g.name.as_str()));

    globals
}

/// The natives of `table` that both engines run when read bare: the rule of
/// `op_get_property_member` and the tree-walker's member auto-invoke.
fn bare_natives(
    table: &std::collections::HashMap<
        String,
        std::rc::Rc<crate::interpreter::value::NativeFunction>,
    >,
) -> Vec<String> {
    let mut names: Vec<String> = table
        .iter()
        .filter(|(_, native)| native.is_auto_invocable || native.arity == Some(0))
        .map(|(name, _)| name.clone())
        .collect();
    names.sort();
    names
}

/// Whether `name` is a global the runtime installs in a served application
/// (a builtin function, class or prelude declaration — not a request-scope
/// name). For the diagnostics that tell a reader a local of theirs is
/// shadowing one: `smell/shadowed-builtin` and the checker's message.
pub fn is_runtime_global(name: &str) -> bool {
    runtime_global_names().contains(name)
}

/// [`is_runtime_global`], or a name of the test DSL (`describe`,
/// `page_url`…), which the checker knows everywhere.
pub fn is_builtin_name(name: &str) -> bool {
    is_runtime_global(name) || test_dsl_globals().iter().any(|global| global == name)
}

/// Whether a bare assignment to `name` inside a function, method, lambda or
/// block defines a local rather than rebinding a global: `name` is a builtin
/// (served, view or test DSL), so rebinding it would replace it for every
/// later request on the worker. Both engines ask this — the tree-walker's
/// `Environment::assign`, the VM's `Compiler::hoist_locals` — and the checker
/// types the assignment the same way.
///
/// Computing the set registers the builtins into throwaway environments; a
/// registration that itself assigned from a function would ask again on the
/// same thread before the set exists, so that inner call answers `false`
/// rather than wait on itself.
pub fn is_shadowable_builtin(name: &str) -> bool {
    static NAMES: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    if let Some(names) = NAMES.get() {
        return names.contains(name);
    }
    if COMPUTING_SHADOWABLE.with(|computing| computing.replace(true)) {
        return false;
    }
    let names = NAMES.get_or_init(|| {
        let mut names = runtime_global_names().clone();
        names.extend(view_globals().iter().cloned());
        names.extend(test_dsl_globals().iter().cloned());
        names
    });
    COMPUTING_SHADOWABLE.with(|computing| computing.set(false));
    names.contains(name)
}

thread_local! {
    /// Set while this thread computes [`is_shadowable_builtin`]'s set.
    static COMPUTING_SHADOWABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`is_runtime_global`], restricted to the builtin *classes*.
pub fn is_runtime_class(name: &str) -> bool {
    runtime_globals()
        .iter()
        .any(|global| global.name == name && global.class_verbs.is_some())
}

fn runtime_global_names() -> &'static std::collections::HashSet<String> {
    static NAMES: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| runtime_globals().iter().map(|g| g.name.clone()).collect())
}

/// Does the runtime run `class.name` when it is read bare (`doc.to_xml`,
/// `Xml.document`)? `is_static` picks the static or the instance table.
///
/// The checker types a bare read of such a method as the call, even when its
/// signature lists optional parameters — the rule 2.29.6 gave the String,
/// Array and Hash methods through `method_registry`, here for the native
/// classes, whose registry is their method table.
pub(crate) fn runtime_calls_bare(class: &str, name: &str, is_static: bool) -> bool {
    runtime_globals()
        .iter()
        .find(|global| global.name == class && global.class_verbs.is_some())
        .is_some_and(|global| {
            let (statics, methods) = &global.bare_verbs;
            let table = if is_static { statics } else { methods };
            table
                .binary_search_by(|verb| verb.as_str().cmp(name))
                .is_ok()
        })
}

/// Names that only mean something while a request is being served.
///
/// Two kinds, one rule. The server injects the first kind into the handler's
/// scope just before it runs (`call_handler`'s `define_or_update` calls in
/// `serve::mod`), so they exist in no table to read — this is the one list in
/// this module that is not derived, because there is nothing to derive it
/// from. The second kind is `render` and `redirect`: they *are* registered
/// builtins, and are deliberately kept out of the served namespace anyway,
/// because a standalone script that calls them cannot work — a decision pinned
/// by `render_and_redirect_stay_unknown_to_the_checker` in
/// `tests/type_check_test.rs`. The same argument covers their cousins
/// (`render_template`, `res_redirect`); the decision names these two, so the
/// set does too.
///
/// Seeded for a file that belongs to an application — under `app/`, `config/`
/// or `stdlib/` — and for a spec, and for nothing else. A loose script still
/// gets `Undefined variable 'render'`, which is the point.
const REQUEST_ONLY: &[&str] = &[
    "req",
    "request",
    "response",
    "params",
    "query",
    "body",
    "headers",
    "cookies",
    "session",
    "current_user",
    "errors",
    "render",
    "redirect",
];

/// The request-scope names, for a checker that knows it is reading
/// application code. See [`REQUEST_ONLY`].
pub fn request_scope_globals() -> &'static [&'static str] {
    REQUEST_ONLY
}

/// What a migration runs with besides the served namespace: the runner
/// appends a prelude that opens `_db` (with `_db_host` and `_db_name`) and
/// wraps it in a `MigrationDb` handed to `up(db)` / `down(db)` — see
/// `migration::execute_migration`.
pub fn migration_globals() -> &'static [&'static str] {
    &["_db", "_db_host", "_db_name", "db", "MigrationDb"]
}

/// Every global `register_builtins` installs, with its value.
fn registered(include_test_builtins: bool) -> Vec<(String, crate::interpreter::value::Value)> {
    use crate::interpreter::environment::Environment;

    let mut env = Environment::with_builtins_capacity();
    crate::interpreter::builtins::register_builtins_eager(&mut env, include_test_builtins);
    env.get_all_bindings().into_iter().collect()
}

/// Names installed by `register_builtins(&mut env, false)`, computed once
/// and shared by `test_dsl_globals` and `view_globals` so they don't each run
/// an extra `register_builtins` pass.
fn served_builtin_names() -> &'static std::collections::HashSet<String> {
    static SERVED: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    SERVED.get_or_init(|| {
        let mut names: std::collections::HashSet<String> =
            runtime_globals().iter().map(|g| g.name.clone()).collect();
        for name in REQUEST_ONLY {
            names.insert((*name).to_string());
        }
        names
    })
}

/// The test DSL: what the runtime installs **only** when it is about to run
/// tests — `describe`, `test`, `expect`, the session helpers (`as_guest`,
/// `login`), the factories, the browser verbs.
///
/// Derived as the difference between the two registration modes, so it needs
/// no list of its own either. Seeded by the checker for a file `soli test`
/// would run, and for no other — that is what keeps `describe(...)` in a
/// controller an error.
pub fn test_dsl_globals() -> &'static [String] {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let served = served_builtin_names();
        let mut names: Vec<String> = registered(true)
            .into_iter()
            .map(|(n, _)| n)
            .filter(|n| !served.contains(n))
            .collect();
        names.sort();
        names
    })
}

/// What a view sees beyond a served application's globals: the template
/// helpers (`h`, `t`, `link_to`, `partial`, `content_for?`, `datetime_format`…)
/// and the form builder. Derived from the registration functions the
/// template engine calls, like everything else here.
pub fn view_globals() -> &'static [String] {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        use crate::interpreter::environment::Environment;
        // The form builder is compiled to bytecode, and the compiler asks
        // `is_shadowable_builtin`, whose set includes this one: it must
        // answer `false` rather than wait on this initialisation.
        let was_computing = COMPUTING_SHADOWABLE.with(|computing| computing.replace(true));
        let served = served_builtin_names();
        let mut env = Environment::with_builtins_capacity();
        crate::interpreter::builtins::template::register_template_builtins(&mut env);
        crate::interpreter::builtins::template::register_static_template_helpers(&mut env);
        let env = std::rc::Rc::new(std::cell::RefCell::new(env));
        let _ = crate::interpreter::builtins::template::register_form_builder(&env);
        let mut names: Vec<String> = env
            .borrow()
            .get_all_bindings()
            .into_keys()
            .filter(|n| !served.contains(n))
            .collect();
        // Engine words the template parser turns into nodes, and what
        // `yield` / `component` blocks bind.
        names.extend(
            [
                "yield",
                "content_for",
                "component",
                "partial",
                "render",
                "slot",
                // Bound by LiveView into a live template's data.
                "live_component",
            ]
            .iter()
            .map(|n| n.to_string()),
        );
        names.sort();
        names.dedup();
        COMPUTING_SHADOWABLE.with(|computing| computing.set(was_computing));
        names
    })
}

/// What each of [`SOLI_PRELUDES`] declares at the top level, in the same
/// order.
///
/// Written out because finding them means parsing 58 KB of Soli, and that took
/// a millisecond of every script's start — half of the type checker's first
/// use. `prelude_names_match_the_preludes` parses them and fails when a
/// prelude gains or loses a declaration, so the list cannot drift.
const PRELUDE_NAMES: &[&[&str]] = &[
    &[
        "resources",
        "namespace",
        "member",
        "collection",
        "middleware",
        "openapi",
        "get",
        "post",
        "put",
        "delete",
        "patch",
        "websocket",
        "uploads",
    ],
    &["Mailer", "Message", "__MailDelivery", "__mail_send"],
    &[
        "_form_safe_url",
        "_safe_attr_name",
        "FormBuilder",
        "form_with",
        "csrf_field",
        "csrf_meta_tag",
        "button_to",
    ],
    &["Retry"],
    &["Metrics"],
    &["Mock", "MockAllowance", "MockReceive"],
    &[
        "__soli_default_solidb_client",
        "__soli_resolve_solidb_client",
    ],
    &[
        "__soli_bucket_service",
        "attach_upload",
        "__soli_link_blob",
        "direct_upload_start",
        "direct_upload_finish",
        "detach_upload",
        "read_upload",
        "detach_all_uploads",
        "AttachmentsController",
    ],
    &["SoliEventStoreRecord", "SoliEventSnapshot", "EventSourced"],
    &["Policy"],
];

/// Preludes the runtime evaluates as Soli source.
#[cfg(test)]
const SOLI_PRELUDES: &[&str] = &[
    crate::serve::app_loader::ROUTES_DSL_SOURCE,
    crate::interpreter::builtins::mailer::MAILER_PRELUDE,
    crate::interpreter::builtins::template::FORM_BUILDER_SOURCE,
    crate::interpreter::builtins::retry::RETRY_SOURCE,
    crate::interpreter::builtins::metrics::METRICS_SOURCE,
    crate::interpreter::builtins::mock::MOCK_SOURCE,
    crate::serve::uploads_prelude::UPLOADS_PRELUDE_SOURCE,
    crate::serve::uploads_prelude::UPLOADS_HELPERS_SOURCE,
    crate::interpreter::events::EVENT_SOURCED_PRELUDE,
    crate::interpreter::builtins::policy::POLICY_PRELUDE,
];

/// The top-level functions and classes one Soli prelude declares.
#[cfg(test)]
///
/// A prelude that stops parsing contributes nothing rather than failing the
/// check: it is the runtime's own source, and if it were broken the server
/// would not start.
fn prelude_names(source: &str) -> Vec<String> {
    use crate::ast::stmt::StmtKind;

    let Ok(tokens) = crate::lexer::Scanner::new(source).scan_tokens() else {
        return Vec::new();
    };
    let Ok(program) = crate::parser::Parser::new(tokens).parse() else {
        return Vec::new();
    };
    program
        .statements
        .iter()
        .filter_map(|stmt| match &stmt.kind {
            StmtKind::Function(decl) => Some(decl.name.clone()),
            StmtKind::Class(decl) => Some(decl.name.clone()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prelude_names_match_the_preludes() {
        assert_eq!(PRELUDE_NAMES.len(), SOLI_PRELUDES.len());
        for (source, written) in SOLI_PRELUDES.iter().zip(PRELUDE_NAMES) {
            if source.is_empty() {
                // Feature-gated prelude omitted in this build (e.g. `mail`).
                continue;
            }
            let parsed = prelude_names(source);
            assert!(!parsed.is_empty(), "a prelude no longer parses");
            assert_eq!(
                parsed,
                written.iter().map(|n| n.to_string()).collect::<Vec<_>>(),
                "PRELUDE_NAMES is out of date with a prelude's declarations"
            );
        }
    }

    fn has(name: &str) -> bool {
        runtime_globals().iter().any(|g| g.name == name)
    }

    #[test]
    fn the_test_dsl_is_held_apart_from_the_served_namespace() {
        // `describe` alone accounted for one error per spec file: the outer
        // call failed, and its body — every `test`, every assertion — went
        // unchecked behind it. It belongs to a spec, though, not to a served
        // application, so it is not in the always-seeded set.
        assert!(!has("describe"));
        let dsl = test_dsl_globals();
        assert!(dsl.iter().any(|n| n == "describe"));
        assert!(dsl.iter().any(|n| n == "test"));
        assert!(dsl.iter().any(|n| n == "as_guest"));
        // And nothing a served application needs leaked into it. `res_body`
        // reads a response and is registered unconditionally — a spec is where
        // it is *used*, not where it comes from.
        assert!(!dsl.iter().any(|n| n == "render"));
        assert!(!dsl.iter().any(|n| n == "len"));
        assert!(has("res_body"));
    }

    #[test]
    fn covers_the_routing_verbs() {
        // Declared in Soli, not in Rust: without parsing the DSL source,
        // `middleware(...)` in config/routes.sl is an undefined variable.
        assert!(has("middleware"));
        assert!(has("resources"));
        assert!(has("uploads"));
    }

    #[test]
    fn a_builtin_class_carries_its_verbs() {
        let i18n = runtime_globals()
            .iter()
            .find(|g| g.name == "I18n")
            .expect("I18n is registered by register_builtins");
        let verbs = i18n
            .class_verbs
            .as_ref()
            .expect("a class global reports its verbs");
        assert!(verbs.iter().any(|v| v == "translate"));
        // The two the hand-written surface was missing.
        assert!(verbs.iter().any(|v| v == "cache_table"));
        assert!(verbs.iter().any(|v| v == "cached_table"));
    }

    #[test]
    fn covers_the_preludes_written_in_soli() {
        // `Mailer.deliver(...)` is called from jobs and controllers; the class
        // is a Soli prelude the server evaluates at boot.
        assert!(has("Mailer"));
        assert!(has("Message"));
        assert!(has("form_with"));
        assert!(has("csrf_field"));
    }

    #[test]
    fn the_request_scope_is_held_apart_too() {
        // Every controller action reads `req`; helpers read `cookies`. They
        // mean nothing outside a request, so they are seeded for application
        // code and not for a loose script.
        assert!(!has("req"));
        assert!(!has("render"));
        let scope = request_scope_globals();
        assert!(scope.contains(&"req"));
        assert!(scope.contains(&"cookies"));
        assert!(scope.contains(&"current_user"));
        // The decision `render_and_redirect_stay_unknown_to_the_checker` pins.
        assert!(scope.contains(&"render"));
        assert!(scope.contains(&"redirect"));
    }

    #[test]
    fn a_plain_function_reports_no_verbs() {
        let len = runtime_globals()
            .iter()
            .find(|g| g.name == "len")
            .expect("len is a builtin");
        assert!(len.class_verbs.is_none());
    }
}
