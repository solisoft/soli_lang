//! Per-primitive-type user-method overlay.
//!
//! When Soli code does `Int.class_eval do define_method(:double) { this * 2 } end`,
//! the new method is recorded here rather than in `Class.methods`, because
//! primitive types (Int, Float, Bool, Null, Decimal, String, Array, Hash, Symbol)
//! dispatch via Rust match arms in `member.rs` and the VM, not via `Class.methods`.
//!
//! ## Hot-path guarantee
//!
//! `USER_METHOD_FLAGS` is a single process-global `AtomicU16` (one bit per type).
//! When zero — the common case in any program that doesn't extend primitives —
//! `has_user_methods` returns false in one Relaxed load + bit test. Every dispatch
//! hook is gated on this and short-circuits before touching the hashmap.
//!
//! ## Threading
//!
//! Soli uses one `Interpreter` per worker thread. The method tables themselves
//! are `thread_local!` (so we can hold `Rc<Function>`, which is `!Send`). The
//! flags are process-global so that the fast-path test is uniform across threads;
//! a thread that hasn't registered anything will load empty maps and fall through.
//!
//! Under `cfg(test)` the bits are read per thread instead (`TEST_FLAGS`): the
//! tables are per thread anyway, so that changes no lookup, but a test that
//! calls `define_method` on a primitive no longer sends the primitive dispatch
//! of every other test in the binary down the slow path — the tests that count
//! the ops a fast tier hands back would see it.

use crate::interpreter::value::{Function, Value};
pub use crate::interpreter::value::{PrimType, PRIM_TYPE_COUNT};
use ahash::AHashMap;
#[cfg(test)]
use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;

use crate::vm::VmClosure;
use std::sync::atomic::{AtomicU16, Ordering};

/// A method some code gave a primitive type: a function of the tree-walker,
/// which both engines run, or one a compiled function defined, which only the
/// VM can.
#[derive(Clone)]
enum UserMethod {
    Source(Rc<Function>),
    Compiled(Rc<VmClosure>),
}

/// The primitive type of a receiver.
pub fn prim_type_of(receiver: &Value) -> Option<PrimType> {
    Some(match receiver {
        Value::Int(_) => PrimType::Int,
        Value::Float(_) => PrimType::Float,
        Value::Bool(_) => PrimType::Bool,
        Value::Null => PrimType::Null,
        Value::Decimal(_) => PrimType::Decimal,
        Value::String(_) => PrimType::String,
        Value::Array(_) => PrimType::Array,
        Value::Hash(_) => PrimType::Hash,
        Value::Symbol(_) => PrimType::Symbol,
        _ => return None,
    })
}

/// One bit per `PrimType`. Zero means no user methods anywhere; every
/// dispatch hook short-circuits in a single Relaxed load.
pub static USER_METHOD_FLAGS: AtomicU16 = AtomicU16::new(0);

thread_local! {
    static USER_METHOD_TABLES: [RefCell<AHashMap<String, UserMethod>>; PRIM_TYPE_COUNT] =
        std::array::from_fn(|_| RefCell::new(AHashMap::new()));
}

#[cfg(test)]
thread_local! {
    /// The bits this thread has set: what `user_method_flags` reads in tests.
    static TEST_FLAGS: Cell<u16> = const { Cell::new(0) };
}

/// The whole mask, one bit per `PrimType`: zero when no user method exists.
/// Read this rather than `USER_METHOD_FLAGS` itself (see `TEST_FLAGS`).
#[inline(always)]
pub fn user_method_flags() -> u16 {
    #[cfg(not(test))]
    {
        USER_METHOD_FLAGS.load(Ordering::Relaxed)
    }
    #[cfg(test)]
    {
        TEST_FLAGS.with(Cell::get)
    }
}

/// Fast-path test: returns true only if at least one user method has been
/// registered for `t` somewhere in the process. Single Relaxed atomic load + bit test.
#[inline(always)]
pub fn has_user_methods(t: PrimType) -> bool {
    user_method_flags() & (1u16 << t as u16) != 0
}

fn set_user_method_flag(t: PrimType) {
    USER_METHOD_FLAGS.fetch_or(1u16 << t as u16, Ordering::Relaxed);
    #[cfg(test)]
    TEST_FLAGS.with(|flags| flags.set(flags.get() | (1u16 << t as u16)));
}

/// Lookup a user-defined method on a primitive type. Returns None if no user
/// methods exist for this type, or if `name` is not registered.
#[inline]
pub fn lookup_user_method(t: PrimType, name: &str) -> Option<Rc<Function>> {
    if !has_user_methods(t) {
        return None;
    }
    USER_METHOD_TABLES.with(|tables| match tables[t as usize].borrow().get(name) {
        Some(UserMethod::Source(function)) => Some(function.clone()),
        _ => None,
    })
}

/// The method a compiled function gave `receiver`'s type, for the VM.
#[inline]
pub fn lookup_compiled_user_method(receiver: &Value, name: &str) -> Option<Rc<VmClosure>> {
    let t = prim_type_of(receiver)?;
    if !has_user_methods(t) {
        return None;
    }
    USER_METHOD_TABLES.with(|tables| match tables[t as usize].borrow().get(name) {
        Some(UserMethod::Compiled(closure)) => Some(closure.clone()),
        _ => None,
    })
}

/// Register a user method. Sets the appropriate flag bit so future lookups
/// take the slow path. Once set, the bit is never cleared (rare and avoids races).
pub fn register_user_method(t: PrimType, name: String, f: Rc<Function>) {
    register(t, name, UserMethod::Source(f));
}

/// [`register_user_method`] for a function the VM compiled.
pub fn register_compiled_user_method(t: PrimType, name: String, closure: Rc<VmClosure>) {
    register(t, name, UserMethod::Compiled(closure));
}

fn register(t: PrimType, name: String, method: UserMethod) {
    USER_METHOD_TABLES.with(|tables| {
        tables[t as usize].borrow_mut().insert(name, method);
    });
    set_user_method_flag(t);
}

/// Alias an existing user method under a new name. Returns true on success,
/// false if the source method is not registered. Aliases are intra-type only.
pub fn alias_user_method(t: PrimType, new_name: String, old_name: &str) -> bool {
    USER_METHOD_TABLES.with(|tables| {
        let mut table = tables[t as usize].borrow_mut();
        if let Some(f) = table.get(old_name).cloned() {
            table.insert(new_name, f);
            set_user_method_flag(t);
            true
        } else {
            false
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_path_when_empty() {
        // Default empty state: load + bit-test returns false for every type.
        // Note: this test runs on whatever thread cargo gives it. If another
        // test in this module registers a method, the global flag may be set;
        // but on a fresh process with no registrations, all types short-circuit.
        for t in [
            PrimType::Int,
            PrimType::Float,
            PrimType::Bool,
            PrimType::Null,
            PrimType::Decimal,
            PrimType::String,
            PrimType::Array,
            PrimType::Hash,
            PrimType::Symbol,
        ] {
            // Nothing registered yet for this type on this thread — lookup misses.
            assert!(lookup_user_method(t, "definitely_not_a_real_method_xyz").is_none());
        }
    }
}
