//! Host runtime hooks installed by `solilang` so `soli-types` can query the
//! runtime's registered builtins, preludes, and EUI/ES metadata without
//! depending on `interpreter::builtins` or `serve`.

use std::sync::OnceLock;

use soli_syntax::ast::Program;

/// One global the runtime installs.
#[derive(Debug, Clone)]
pub struct RuntimeGlobal {
    /// The name the global is bound to.
    pub name: String,
    /// When the global is a class, the verbs reachable on it — native statics
    /// and native instance methods. `None` for anything that is not a class.
    pub class_verbs: Option<Vec<String>>,
    /// When the global is a class, the native verbs the engines *run* when
    /// they are read bare (`is_auto_invocable` or zero arity) — statics first,
    /// then instance methods. Empty for anything that is not a class.
    pub bare_verbs: (Vec<String>, Vec<String>),
}

/// Callbacks supplied by the host runtime (`solilang`).
#[derive(Clone, Copy)]
pub struct TypesHooks {
    pub runtime_globals: fn() -> &'static [RuntimeGlobal],
    pub is_builtin_name: fn(&str) -> bool,
    pub is_shadowable_builtin: fn(&str) -> bool,
    pub is_runtime_class: fn(&str) -> bool,
    pub is_runtime_global: fn(&str) -> bool,
    pub runtime_calls_bare: fn(&str, &str, bool) -> bool,
    pub view_globals: fn() -> &'static [String],
    pub test_dsl_globals: fn() -> &'static [String],
    pub request_scope_globals: fn() -> &'static [&'static str],
    pub migration_globals: fn() -> &'static [&'static str],
    pub is_bare_call_builtin: fn(&str) -> bool,
    pub eui_ambient_names: fn(&Program) -> &'static [String],
    pub es_methods: fn() -> &'static [&'static str],
}

static HOOKS: OnceLock<TypesHooks> = OnceLock::new();

/// Install host runtime hooks. First call wins.
pub fn set(hooks: TypesHooks) {
    let _ = HOOKS.set(hooks);
}

#[inline]
pub fn runtime_globals() -> &'static [RuntimeGlobal] {
    HOOKS
        .get()
        .map(|h| (h.runtime_globals)())
        .unwrap_or(&[])
}

#[inline]
pub fn is_builtin_name(name: &str) -> bool {
    HOOKS.get().is_some_and(|h| (h.is_builtin_name)(name))
}

#[inline]
pub fn is_shadowable_builtin(name: &str) -> bool {
    HOOKS.get().is_some_and(|h| (h.is_shadowable_builtin)(name))
}

#[inline]
pub fn is_runtime_class(name: &str) -> bool {
    HOOKS.get().is_some_and(|h| (h.is_runtime_class)(name))
}

#[inline]
pub fn is_runtime_global(name: &str) -> bool {
    HOOKS.get().is_some_and(|h| (h.is_runtime_global)(name))
}

#[inline]
pub fn runtime_calls_bare(class_name: &str, member: &str, is_static: bool) -> bool {
    HOOKS
        .get()
        .is_some_and(|h| (h.runtime_calls_bare)(class_name, member, is_static))
}

#[inline]
pub fn view_globals() -> &'static [String] {
    HOOKS.get().map(|h| (h.view_globals)()).unwrap_or(&[])
}

#[inline]
pub fn test_dsl_globals() -> &'static [String] {
    HOOKS.get().map(|h| (h.test_dsl_globals)()).unwrap_or(&[])
}

#[inline]
pub fn request_scope_globals() -> &'static [&'static str] {
    HOOKS
        .get()
        .map(|h| (h.request_scope_globals)())
        .unwrap_or(&[])
}

#[inline]
pub fn migration_globals() -> &'static [&'static str] {
    HOOKS
        .get()
        .map(|h| (h.migration_globals)())
        .unwrap_or(&[])
}

#[inline]
pub fn is_bare_call_builtin(name: &str) -> bool {
    HOOKS.get().is_some_and(|h| (h.is_bare_call_builtin)(name))
}

#[inline]
pub fn eui_ambient_names(program: &Program) -> &'static [String] {
    HOOKS
        .get()
        .map(|h| (h.eui_ambient_names)(program))
        .unwrap_or(&[])
}

#[inline]
pub fn es_methods() -> &'static [&'static str] {
    HOOKS.get().map(|h| (h.es_methods)()).unwrap_or(&[])
}
