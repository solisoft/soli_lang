//! Per-VM 2-way set-associative inline cache for instance field reads and
//! writes (`Op::GetProperty`, `Op::GetLocalProperty`, `Op::GetPropertyOrNull`,
//! `Op::SetProperty`).
//!
//! Maps `(site: *const Op, class: Rc<Class>)` → `(slot: usize, raw_read_ok: bool)`.
//! Because [`Class::field_layout`] assigns slot indices monotonically (append-only,
//! never renumbered), a cached `(class, slot)` entry never goes stale even when
//! later instances add new fields to the class.
//!
//! Each entry keeps its `Rc<Class>` and `Arc<FunctionProto>` alive so neither
//! pointer address can be reused while the entry lives in the cache.

use std::rc::Rc;
use std::sync::Arc;

use crate::interpreter::value::{Class, SoliStr};
use crate::vm::chunk::FunctionProto;
use crate::vm::opcode::Op;

const SET_BITS: u32 = 7;
const SETS: usize = 1 << SET_BITS;
const WAYS: usize = 2;

struct Entry {
    site: *const Op,
    class: Rc<Class>,
    slot: usize,
    /// `true` when `class` is not a model subclass and `name` is not a
    /// universal instance member (`class`, `to_s`, …), so a raw slot read can
    /// skip `field_hit_is_raw`. Always `false` for models so model resolution
    /// stays sound across registry reloads.
    raw_read_ok: bool,
    _code: Arc<FunctionProto>,
}

/// Per-VM instance field inline cache (`SETS` sets × `WAYS` entries, lazily
/// allocated on first fill).
#[derive(Default)]
pub(crate) struct FieldCache {
    sets: Option<Box<[[Option<Entry>; WAYS]; SETS]>>,
}

#[inline]
fn set_of(site: *const Op, class: &Rc<Class>) -> usize {
    let key = (site as usize) ^ (Rc::as_ptr(class) as usize).rotate_left(17);
    (key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) as usize >> (usize::BITS - SET_BITS)
}

#[inline]
fn is_raw_read_ok(class: &Class, name: &str) -> bool {
    !class.is_model_subclass()
        && !crate::interpreter::executor::access::member::is_universal_instance_member(name)
}

impl FieldCache {
    /// Look up the cached `(slot, raw_read_ok)` for reading `name` on `class`
    /// at bytecode `site`. Returns `None` if `class` has never stored `name`.
    #[inline]
    pub(crate) fn lookup_read(
        &mut self,
        site: *const Op,
        class: &Rc<Class>,
        name: &str,
        code: impl FnOnce() -> Arc<FunctionProto>,
    ) -> Option<(usize, bool)> {
        if let Some(sets) = &self.sets {
            for entry in sets[set_of(site, class)].iter().flatten() {
                if entry.site == site && Rc::ptr_eq(&entry.class, class) {
                    return Some((entry.slot, entry.raw_read_ok));
                }
            }
        }
        self.fill_read(site, class, name, code)
    }

    #[cold]
    #[inline(never)]
    fn fill_read(
        &mut self,
        site: *const Op,
        class: &Rc<Class>,
        name: &str,
        code: impl FnOnce() -> Arc<FunctionProto>,
    ) -> Option<(usize, bool)> {
        let slot = class.field_slot(name)?;
        let raw_read_ok = is_raw_read_ok(class, name);
        self.insert(site, class, slot, raw_read_ok, code());
        Some((slot, raw_read_ok))
    }

    /// Look up (or register) the slot index for writing `name` on `class` at
    /// bytecode `site`. Returns `None` once the class layout is capped at
    /// `MAX_FIELD_SLOTS` (caller writes into the instance's overflow map).
    #[inline]
    pub(crate) fn lookup_write(
        &mut self,
        site: *const Op,
        class: &Rc<Class>,
        name: &SoliStr,
        code: impl FnOnce() -> Arc<FunctionProto>,
    ) -> Option<usize> {
        if let Some(sets) = &self.sets {
            for entry in sets[set_of(site, class)].iter().flatten() {
                if entry.site == site && Rc::ptr_eq(&entry.class, class) {
                    return Some(entry.slot);
                }
            }
        }
        self.fill_write(site, class, name, code)
    }

    #[cold]
    #[inline(never)]
    fn fill_write(
        &mut self,
        site: *const Op,
        class: &Rc<Class>,
        name: &SoliStr,
        code: impl FnOnce() -> Arc<FunctionProto>,
    ) -> Option<usize> {
        let slot = class.ensure_field_slot(name)?;
        let raw_read_ok = is_raw_read_ok(class, name.as_str());
        self.insert(site, class, slot, raw_read_ok, code());
        Some(slot)
    }

    fn insert(
        &mut self,
        site: *const Op,
        class: &Rc<Class>,
        slot: usize,
        raw_read_ok: bool,
        code: Arc<FunctionProto>,
    ) {
        let sets = self
            .sets
            .get_or_insert_with(|| Box::new(std::array::from_fn(|_| [None, None])));
        let set = &mut sets[set_of(site, class)];
        set[1] = set[0].take();
        set[0] = Some(Entry {
            site,
            class: class.clone(),
            slot,
            raw_read_ok,
            _code: code,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::value::Instance;

    fn dummy_proto() -> Arc<FunctionProto> {
        let mut proto = FunctionProto::new("test".into());
        proto.chunk.emit(Op::GetProperty(0, 0, 0), 1);
        proto.chunk.emit(Op::SetProperty(0), 1);
        Arc::new(proto)
    }

    fn dummy_class(name: &str) -> Rc<Class> {
        Rc::new(Class {
            name: name.into(),
            ..Default::default()
        })
    }

    #[test]
    fn field_cache_hits_for_monomorphic_and_polymorphic_sites() {
        let proto = dummy_proto();
        let site = proto.chunk.code.as_ptr();
        let class_a = dummy_class("A");
        let class_b = dummy_class("B");

        let mut a = Instance::new(class_a.clone());
        let mut b = Instance::new(class_b.clone());
        a.set("x", crate::interpreter::value::Value::Int(10));
        b.set("y", crate::interpreter::value::Value::Int(20));
        b.set("x", crate::interpreter::value::Value::Int(30));

        let mut cache = FieldCache::default();
        let (slot_a, raw_a) = cache
            .lookup_read(site, &class_a, "x", || proto.clone())
            .expect("slot for A.x");
        let (slot_b, raw_b) = cache
            .lookup_read(site, &class_b, "x", || proto.clone())
            .expect("slot for B.x");

        assert_eq!(slot_a, 0);
        assert_eq!(slot_b, 1);
        assert!(raw_a && raw_b);
        assert_eq!(
            a.fields.get_slot(slot_a),
            Some(&crate::interpreter::value::Value::Int(10))
        );
        assert_eq!(
            b.fields.get_slot(slot_b),
            Some(&crate::interpreter::value::Value::Int(30))
        );

        // Second probes must hit the 2-way cache without invoking the `code` closure.
        let (slot_a2, _) = cache
            .lookup_read(site, &class_a, "x", || panic!("expected cache hit for A"))
            .unwrap();
        let (slot_b2, _) = cache
            .lookup_read(site, &class_b, "x", || panic!("expected cache hit for B"))
            .unwrap();
        assert_eq!(slot_a2, slot_a);
        assert_eq!(slot_b2, slot_b);
    }

    #[test]
    fn field_cache_write_registers_and_grows_older_instances() {
        let proto = dummy_proto();
        let site = unsafe { proto.chunk.code.as_ptr().add(1) };
        let class = dummy_class("Point");

        let mut p1 = Instance::new(class.clone());
        let mut p2 = Instance::new(class.clone());

        let mut cache = FieldCache::default();
        let name: SoliStr = "x".into();
        let slot = cache
            .lookup_write(site, &class, &name, || proto.clone())
            .expect("slot for Point.x");
        p1.fields
            .set_slot(slot, crate::interpreter::value::Value::Int(1));
        p2.fields
            .set_slot(slot, crate::interpreter::value::Value::Int(2));

        assert_eq!(p1.get("x"), Some(crate::interpreter::value::Value::Int(1)));
        assert_eq!(p2.get("x"), Some(crate::interpreter::value::Value::Int(2)));
        assert_eq!(p1.fields.len(), 1);
        assert_eq!(p2.fields.len(), 1);
    }

    #[test]
    fn field_layout_caps_at_max_slots_and_spills_to_per_instance_overflow() {
        use crate::interpreter::value::{Value, MAX_FIELD_SLOTS};

        let class = dummy_class("SchemalessRow");
        let mut big = Instance::new(class.clone());
        for i in 0..(MAX_FIELD_SLOTS + 40) {
            big.set(format!("k_{i}"), Value::Int(i as i64));
        }

        // Class layout is strictly bounded by MAX_FIELD_SLOTS.
        assert_eq!(class.field_layout.borrow().names.len(), MAX_FIELD_SLOTS);
        assert_eq!(big.fields.len(), MAX_FIELD_SLOTS + 40);
        assert_eq!(big.get("k_0"), Some(Value::Int(0)));
        assert_eq!(
            big.get(&format!("k_{}", MAX_FIELD_SLOTS + 39)),
            Some(Value::Int((MAX_FIELD_SLOTS + 39) as i64))
        );

        // Removing an overflow key decrements len and clears it cleanly.
        assert_eq!(
            big.fields.remove(&format!("k_{}", MAX_FIELD_SLOTS + 39)),
            Some(Value::Int((MAX_FIELD_SLOTS + 39) as i64))
        );
        assert_eq!(big.fields.len(), MAX_FIELD_SLOTS + 39);

        // A fresh instance does not inherit any of the overflow keys.
        let fresh = Instance::new(class);
        assert_eq!(fresh.fields.len(), 0);
        assert_eq!(fresh.get(&format!("k_{}", MAX_FIELD_SLOTS)), None);
    }
}
