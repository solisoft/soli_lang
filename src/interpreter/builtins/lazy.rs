//! Optional builtin modules registered on first use.
//!
//! Every interpreter, template scope and worker used to register all ~70
//! optional modules ([`register_gated`]): PDF, S3, SAML, Markdown, UUID… A
//! served app pays for each on each worker thread whether it uses it or not.
//! Instead, a global scope made by [`super::register_builtins`] asks
//! [`resolve`] for a name it does not hold: the module defining it is
//! registered once on the thread, and its values are shared by every scope
//! on the thread from then on.
//!
//! A name is never missed: the index of what each module defines is built
//! by registering each one, not written by hand.

use std::cell::RefCell;
use std::sync::OnceLock;

use ahash::AHashMap;

use super::{register_gated, Gated, GATED_MODULES};
use crate::interpreter::environment::Environment;
use crate::interpreter::value::Value;

thread_local! {
    /// The values of the modules registered on this thread, by name.
    static LOADED: RefCell<AHashMap<String, Value>> = RefCell::new(AHashMap::new());
    /// Set while this thread builds the index: a module looking a name up as
    /// it registers then finds nothing, rather than waiting on the index.
    static INDEXING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether optional modules wait for first use (`SOLI_LAZY_BUILTINS=0`
/// registers them all up front, as before).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            crate::platform::env::var("SOLI_LAZY_BUILTINS").as_deref(),
            Ok("0") | Ok("off") | Ok("false")
        )
    })
}

/// Make the global scopes resolve through [`resolve`].
pub(crate) fn install() {
    crate::interpreter::environment::set_lazy_global_resolver(resolve);
}

/// The module defining each name: the last to define it, as registering
/// them all in order leaves it. Built once per process, by registering each
/// module alone into a scratch scope.
fn index() -> &'static AHashMap<String, u16> {
    static INDEX: OnceLock<AHashMap<String, u16>> = OnceLock::new();
    INDEX.get_or_init(|| {
        INDEXING.with(|flag| flag.set(true));
        let mut index = AHashMap::new();
        for module in 0..GATED_MODULES {
            let mut scratch = Environment::new();
            register_gated(&mut scratch, Gated::Only(module));
            for (name, _) in scratch.own_bindings() {
                index.insert(name, module);
            }
        }
        INDEXING.with(|flag| flag.set(false));
        index
    })
}

/// Every name the optional modules define, for "did you mean" suggestions.
pub(crate) fn names() -> impl Iterator<Item = &'static str> {
    index().keys().map(String::as_str)
}

/// The value of the optional builtin `name` on this thread, its module
/// registered first if it was not yet; `None` when no module defines it.
///
/// A name no module defines costs one lookup in the index: a bare call of a
/// method on self asks here first, as it used to find no such global.
pub(crate) fn resolve(name: &str) -> Option<Value> {
    if INDEXING.with(std::cell::Cell::get) {
        return None;
    }
    let index = index();
    let module = *index.get(name)?;
    if let Some(value) = LOADED.with(|loaded| loaded.borrow().get(name).cloned()) {
        return Some(value);
    }
    // No borrow is held while registering: a module may look another one
    // up as it registers, through this scratch scope.
    let mut scratch = Environment::new();
    scratch.enable_lazy_builtins();
    register_gated(&mut scratch, Gated::Only(module));
    let bindings = scratch.own_bindings();
    LOADED.with(|loaded| {
        let mut loaded = loaded.borrow_mut();
        for (key, value) in bindings {
            if index.get(&key) == Some(&module) {
                loaded.entry(key).or_insert(value);
            }
        }
        loaded.get(name).cloned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every global the eager registration binds, a lazy scope resolves to
    /// the same builtin; and it binds nothing the eager one lacks. (The
    /// framework classes, registered last either way, wrap some optional
    /// globals under the same names: the lazy root then holds those.)
    #[test]
    fn a_lazy_scope_resolves_every_global_as_the_eager_one_binds_it() {
        install();
        let mut eager = Environment::new();
        super::super::register_builtins_eager(&mut eager, false);
        let mut lazy = Environment::new();
        super::super::register_builtins_in(&mut lazy, false, None, Gated::Lazy);
        let eager_names = eager.get_all_bindings();
        for (name, value) in &eager_names {
            let got = lazy.get(name).map(|v| format!("{v}"));
            assert_eq!(got, Some(format!("{value}")), "{name}");
        }
        for (name, _) in lazy.own_bindings() {
            assert!(
                eager_names.contains_key(&name),
                "only the lazy scope binds {name}"
            );
        }
        for name in names() {
            assert!(
                eager_names.contains_key(name),
                "{name} is not an eager builtin"
            );
        }
    }

    #[test]
    fn an_unknown_name_stays_unknown() {
        install();
        let mut lazy = Environment::new();
        super::super::register_builtins_in(&mut lazy, false, None, Gated::Lazy);
        assert!(lazy.get("no_such_builtin_anywhere").is_none());
        assert!(resolve("no_such_builtin_anywhere").is_none());
    }
}
