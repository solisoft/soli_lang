//! What each `CallMethod` / `CallMethodById` site found on each receiver
//! class it saw: the compiled method and the class that defines it
//! (`Class::find_vm_method_with_class`). The fast tier's method calls (`Vm::fast_method`) ask here
//! instead of walking the class chain and hashing the name at every level on
//! every call.
//!
//! Nearest, not first compiled: a subclass override the VM has not compiled
//! yet hides an ancestor's compiled method of the same name. Taking the
//! first compiled method anywhere up the chain ran `Base#m` for a `Leaf`
//! whose own `m` was still AST, once `Base#m` had run on that worker. Such a
//! lookup is a miss here: the general arm compiles the override
//! (`Vm::resolve_instance_method`), which bumps the epoch.
//!
//! An entry answers for one call site (the op's address, which fixes the
//! name) and one receiver class (which fixes the chain), in one
//! method-definition epoch (`value::vm_methods_epoch`, bumped by every change
//! to some class's `vm_methods` or `methods`). Those three fix what the
//! uncached lookup returns, so a current entry answers exactly what it
//! would. A miss is remembered too: a native method's site then hands its
//! call to the general arm after one probe.
//!
//! An entry keeps its class and the code holding its site alive, so neither
//! address can be reused by another class or op while the entry exists.

use std::rc::Rc;
use std::sync::Arc;

use crate::interpreter::value::{Class, NativeFunction};
use crate::vm::chunk::FunctionProto;
use crate::vm::opcode::Op;
use crate::vm::upvalue::VmClosure;

/// A compiled method and the class that defines it, its frame's class.
pub(crate) type FoundMethod = (Rc<VmClosure>, Rc<Class>);

/// log2 of the number of sets.
const SET_BITS: u32 = 7;
/// Sets in the cache.
const SETS: usize = 1 << SET_BITS;
/// Entries per set.
const WAYS: usize = 2;

struct Entry {
    site: *const Op,
    class: Rc<Class>,
    epoch: u64,
    found: Option<FoundMethod>,
    /// The code `site` points into, kept alive (see the module docs).
    _code: Arc<FunctionProto>,
}

/// The per-VM method cache: `SETS` sets of `WAYS` entries, allocated on the
/// first fill.
#[derive(Default)]
pub(crate) struct MethodCache {
    sets: Option<Box<[[Option<Entry>; WAYS]; SETS]>>,
}

/// The set for `site` and `class`: both addresses, so one polymorphic site
/// spreads its classes over several sets.
#[inline]
fn set_of(site: *const Op, class: &Rc<Class>) -> usize {
    let key = (site as usize) ^ (Rc::as_ptr(class) as usize).rotate_left(17);
    // Fibonacci hashing: the product's top bits mix every bit of the key.
    (key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) as usize >> (usize::BITS - SET_BITS)
}

impl MethodCache {
    /// The compiled nearest definition of `name` on `class` (see the module
    /// docs), for the call at
    /// `site` (whose op names `name`) in `epoch`. `code` gives the code that
    /// holds `site`, asked only on a fill.
    #[inline]
    pub(crate) fn lookup(
        &mut self,
        site: *const Op,
        class: &Rc<Class>,
        name: &str,
        epoch: u64,
        code: impl FnOnce() -> Arc<FunctionProto>,
    ) -> Option<FoundMethod> {
        if let Some(sets) = &self.sets {
            for entry in sets[set_of(site, class)].iter().flatten() {
                if entry.site == site && Rc::ptr_eq(&entry.class, class) && entry.epoch == epoch {
                    return entry.found.clone();
                }
            }
        }
        self.fill(site, class, name, epoch, code())
    }

    /// Look `name` up on `class` and remember the answer. A stale or empty
    /// first way is overwritten; otherwise the first way moves to the second.
    #[cold]
    #[inline(never)]
    fn fill(
        &mut self,
        site: *const Op,
        class: &Rc<Class>,
        name: &str,
        epoch: u64,
        code: Arc<FunctionProto>,
    ) -> Option<FoundMethod> {
        // No such method: the general arm decides.
        let found = class.find_vm_method_with_class(name);
        let sets = self
            .sets
            .get_or_insert_with(|| Box::new(std::array::from_fn(|_| [None, None])));
        let set = &mut sets[set_of(site, class)];
        let first_is_current = set[0].as_ref().is_some_and(|entry| entry.epoch == epoch);
        if first_is_current {
            set[1] = set[0].take();
        }
        set[0] = Some(Entry {
            site,
            class: class.clone(),
            epoch,
            found: found.clone(),
            _code: code,
        });
        found
    }
}

/// What each call site found on a class that holds functions compiled by Zeus,
/// for the fast tier's calls of them (`Vm::fast_leaf`). Without it each call
/// hashes the name, and goes through all that a class can answer with.
///
/// The natives of a class never change once it is behind an `Rc`, so an entry
/// needs no epoch: [`only_natives`] refuses a class where something else could
/// answer.
#[derive(Default)]
pub(crate) struct LeafCache {
    entries: Option<Box<[Option<LeafEntry>; LEAVES]>>,
}

/// Entries of a [`LeafCache`], one for each slot.
const LEAVES: usize = 64;

struct LeafEntry {
    site: *const Op,
    class: Rc<Class>,
    /// `None` for a native that is not a leaf: the general arm calls it.
    found: Option<NativeFunction>,
    /// The code `site` points into, kept alive (see the module docs).
    _code: Arc<FunctionProto>,
}

/// Whether the natives of `class` are all that a call on it can reach: no
/// parent, and nothing added to it since.
#[inline]
pub(crate) fn only_natives(class: &Class) -> bool {
    class.superclass.is_none()
        && class.static_fields.borrow().is_empty()
        && class.vm_static_methods.borrow().is_empty()
}

impl LeafCache {
    /// The function of `class` that the call at `site` names, when it is a leaf.
    /// The caller has checked [`only_natives`].
    #[inline]
    pub(crate) fn lookup(
        &mut self,
        site: *const Op,
        class: &Rc<Class>,
        name: &str,
        code: impl FnOnce() -> Arc<FunctionProto>,
    ) -> Option<NativeFunction> {
        let slot = set_of(site, class) % LEAVES;
        if let Some(Some(entry)) = self.entries.as_ref().map(|entries| &entries[slot]) {
            if entry.site == site && Rc::ptr_eq(&entry.class, class) {
                return entry.found.clone();
            }
        }
        self.fill(slot, site, class, name, code())
    }

    #[cold]
    #[inline(never)]
    fn fill(
        &mut self,
        slot: usize,
        site: *const Op,
        class: &Rc<Class>,
        name: &str,
        code: Arc<FunctionProto>,
    ) -> Option<NativeFunction> {
        // `new` and the members of a model mean something else to the general arm.
        let found = class
            .native_static_methods
            .get(name)
            .filter(|native| native.leaf && name != "new" && !class.is_model_subclass())
            .map(|native| (**native).clone());
        let entries = self
            .entries
            .get_or_insert_with(|| Box::new(std::array::from_fn(|_| None)));
        entries[slot] = Some(LeafEntry {
            site,
            class: class.clone(),
            found: found.clone(),
            _code: code,
        });
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::value::{vm_methods_epoch, Value};

    /// One site seeing two classes calls the function of each, a native that is
    /// not a leaf is left to the general arm, and so is a class that got a
    /// static field or a static method of its own.
    #[test]
    fn a_leaf_is_found_by_class_and_only_where_natives_decide() {
        let library = |answer: i64| {
            let leaf = NativeFunction::new_leaf("L.one", 0, true, move |_| Ok(Value::Int(answer)));
            let plain = NativeFunction::new("L.two", Some(0), |_| Ok(Value::Null));
            let other = NativeFunction::new_leaf("L.new", 0, true, |_| Ok(Value::Null));
            let natives = [("one", leaf), ("two", plain), ("new", other)];
            Rc::new(Class {
                name: "L".to_string(),
                native_static_methods: natives
                    .into_iter()
                    .map(|(name, native)| (name.to_string(), Rc::new(native)))
                    .collect(),
                ..Default::default()
            })
        };
        let (first, second) = (library(1), library(2));
        let code = proto_with_ops(200);
        let site = site_of(&code);
        let mut cache = LeafCache::default();
        let mut answer = |site, class: &Rc<Class>, name: &str| {
            let found = cache.lookup(site, class, name, || code.clone())?;
            (found.func)(&[]).ok()
        };
        for _ in 0..3 {
            assert_eq!(answer(site, &first, "one"), Some(Value::Int(1)));
            assert_eq!(answer(site, &second, "one"), Some(Value::Int(2)));
            assert_eq!(answer(code.chunk.code[1..].as_ptr(), &first, "two"), None);
            assert_eq!(answer(code.chunk.code[2..].as_ptr(), &first, "new"), None);
            assert_eq!(answer(code.chunk.code[3..].as_ptr(), &first, "none"), None);
            // More sites than entries.
            for i in 4..200 {
                let site = code.chunk.code[i..].as_ptr();
                assert_eq!(answer(site, &first, "one"), Some(Value::Int(1)));
            }
        }

        assert!(only_natives(&first));
        first
            .static_fields
            .borrow_mut()
            .insert("one".to_string(), Value::Null);
        assert!(!only_natives(&first));
        second
            .vm_static_methods
            .borrow_mut()
            .insert("one".to_string(), method());
        assert!(!only_natives(&second));
        assert!(!only_natives(&class("Child", Some(library(3)))));
    }

    fn proto() -> Arc<FunctionProto> {
        Arc::new(FunctionProto::new("site".to_string()))
    }

    fn class(name: &str, superclass: Option<Rc<Class>>) -> Rc<Class> {
        Rc::new(Class {
            name: name.to_string(),
            superclass,
            ..Default::default()
        })
    }

    fn method() -> Rc<VmClosure> {
        Rc::new(VmClosure::new(proto(), Vec::new()))
    }

    /// The first op of `code`: a site whose address `code` keeps.
    fn site_of(code: &Arc<FunctionProto>) -> *const Op {
        code.chunk.code.as_ptr()
    }

    fn proto_with_ops(n: usize) -> Arc<FunctionProto> {
        let mut proto = FunctionProto::new("site".to_string());
        for _ in 0..n {
            proto.chunk.code.push(Op::Nop);
        }
        Arc::new(proto)
    }

    /// The answer of a lookup, as (closure address, defining class name).
    fn shape(found: Option<FoundMethod>) -> Option<(*const VmClosure, String)> {
        found.map(|(closure, defining)| (Rc::as_ptr(&closure), defining.name.clone()))
    }

    /// A first lookup walks the chain; a second at the same site, class and
    /// epoch answers from the entry, without reading the map again: here the
    /// map is edited behind the cache's back, with no epoch change, and the
    /// entry still answers what it found.
    #[test]
    fn a_current_entry_answers_without_a_lookup() {
        let base = class("Base", None);
        let derived = class("Derived", Some(base.clone()));
        let greet = method();
        base.vm_methods
            .borrow_mut()
            .insert("greet".into(), greet.clone());
        let code = proto_with_ops(1);
        let site = site_of(&code);
        let mut cache = MethodCache::default();
        let first = cache.lookup(site, &derived, "greet", 7, || code.clone());
        assert_eq!(shape(first), Some((Rc::as_ptr(&greet), "Base".to_string())));
        derived
            .vm_methods
            .borrow_mut()
            .insert("greet".into(), method());
        let again = cache.lookup(site, &derived, "greet", 7, || panic!("no fill"));
        assert_eq!(shape(again), Some((Rc::as_ptr(&greet), "Base".to_string())));
    }

    /// A new epoch refills: the entry found the parent's method, the class
    /// now has its own.
    #[test]
    fn a_new_epoch_refills() {
        let base = class("Base", None);
        let derived = class("Derived", Some(base.clone()));
        base.vm_methods
            .borrow_mut()
            .insert("greet".into(), method());
        let code = proto_with_ops(1);
        let site = site_of(&code);
        let mut cache = MethodCache::default();
        cache.lookup(site, &derived, "greet", 1, || code.clone());
        let own = method();
        derived
            .vm_methods
            .borrow_mut()
            .insert("greet".into(), own.clone());
        let found = cache.lookup(site, &derived, "greet", 2, || code.clone());
        assert_eq!(
            shape(found),
            Some((Rc::as_ptr(&own), "Derived".to_string()))
        );
    }

    /// One site seeing two classes keeps an answer for each, and a miss is
    /// remembered and staled like a hit.
    #[test]
    fn one_site_keeps_each_class_and_remembers_a_miss() {
        let circle = class("Circle", None);
        let square = class("Square", None);
        let blank = class("Blank", None);
        let (round, flat) = (method(), method());
        circle
            .vm_methods
            .borrow_mut()
            .insert("area".into(), round.clone());
        square
            .vm_methods
            .borrow_mut()
            .insert("area".into(), flat.clone());
        let code = proto_with_ops(1);
        let site = site_of(&code);
        let mut cache = MethodCache::default();
        for _ in 0..3 {
            let a = cache.lookup(site, &circle, "area", 3, || code.clone());
            let b = cache.lookup(site, &square, "area", 3, || code.clone());
            assert_eq!(shape(a).unwrap().0, Rc::as_ptr(&round));
            assert_eq!(shape(b).unwrap().0, Rc::as_ptr(&flat));
        }
        assert!(cache
            .lookup(site, &blank, "area", 3, || code.clone())
            .is_none());
        blank
            .vm_methods
            .borrow_mut()
            .insert("area".into(), method());
        // Same epoch: the remembered miss answers.
        assert!(cache
            .lookup(site, &blank, "area", 3, || panic!("no fill"))
            .is_none());
        // A new one: the method is found.
        assert!(cache
            .lookup(site, &blank, "area", 4, || code.clone())
            .is_some());
    }

    /// An entry keeps its class and its site's code alive, so their
    /// addresses cannot come back as another class's or op's.
    #[test]
    fn an_entry_keeps_its_class_and_code_alive() {
        let shape_class = class("Shape", None);
        let code = proto_with_ops(1);
        let site = site_of(&code);
        let mut cache = MethodCache::default();
        cache.lookup(site, &shape_class, "area", 1, || code.clone());
        assert_eq!(Rc::strong_count(&shape_class), 2);
        assert_eq!(Arc::strong_count(&code), 2);
        drop(cache);
        assert_eq!(Rc::strong_count(&shape_class), 1);
        assert_eq!(Arc::strong_count(&code), 1);
    }

    /// Many sites in one cache: every lookup still answers what the chain
    /// gives, whatever was evicted on the way.
    #[test]
    fn a_crowded_cache_still_answers_right() {
        let classes: Vec<Rc<Class>> = (0..8)
            .map(|i| {
                let c = class(&format!("C{i}"), None);
                if i % 2 == 0 {
                    c.vm_methods.borrow_mut().insert("m".into(), method());
                }
                c
            })
            .collect();
        let code = proto_with_ops(600);
        let mut cache = MethodCache::default();
        for round in 0..3 {
            for i in 0..600 {
                let site = code.chunk.code[i..].as_ptr();
                for (k, c) in classes.iter().enumerate() {
                    let found = cache.lookup(site, c, "m", 9, || code.clone());
                    assert_eq!(found.is_some(), k % 2 == 0, "round {round}, site {i}, C{k}");
                }
            }
        }
    }

    /// Every way a class's `vm_methods` changes moves the epoch:
    /// `insert_vm_method` and `include_module`. (Other test threads move it
    /// too, so only "it moved" is asserted.)
    #[test]
    fn changing_vm_methods_moves_the_epoch() {
        let before = vm_methods_epoch();
        class("A", None).insert_vm_method("m".into(), method());
        let after_insert = vm_methods_epoch();
        assert!(after_insert > before);
        let module = Rc::new(Class {
            name: "Mixin".to_string(),
            is_module: true,
            ..Default::default()
        });
        module.vm_methods.borrow_mut().insert("n".into(), method());
        class("B", None).include_module(&module).expect("include");
        assert!(vm_methods_epoch() > after_insert);
    }
}
