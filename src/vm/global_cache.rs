//! Epoch-tracked [`GlobalsTable`] and per-VM direct-mapped [`GlobalCache`]
//! inline cache for `Op::GetGlobal` and `Op::HashGetGlobalConst`.
//!
//! Every mutation to [`GlobalsTable`] bumps its monotonic `epoch: u64`, so a
//! cached `(site, epoch, value)` entry in [`GlobalCache`] is guaranteed to be
//! current without manually invalidating call sites. On a hit, `Op::GetGlobal`
//! resolves in a single array probe and pointer/epoch compare — no string
//! hashing and no `HashMap` lookup.
//!
//! The names a request brings ([`is_of_a_request`]) are the exception, on both
//! sides: never cached, and rebound without a new epoch.

use std::cell::Cell;
use std::ops::Deref;
use std::sync::Arc;

use ahash::AHashMap;

use crate::interpreter::value::Value;
use crate::vm::chunk::FunctionProto;
use crate::vm::opcode::Op;

/// Monotonic thread-local epoch generator so reassigning `vm.globals = other`
/// never collides with a previous `GlobalCache` entry's epoch.
#[inline]
fn next_globals_epoch() -> u64 {
    thread_local! {
        static NEXT_EPOCH: Cell<u64> = const { Cell::new(1) };
    }
    NEXT_EPOCH.with(|cell| {
        let mut e = cell.get();
        if e == 0 {
            e = 1;
        }
        cell.set(e.wrapping_add(1));
        e
    })
}

/// Whether `name` is one of those a request brings, each time with a value of
/// its own.
///
/// [`GlobalCache`] does not keep them. An epoch change prevents stale reads but
/// leaves the old value alive until this bytecode site (or a collision) runs
/// again: a rarely used route could keep an entire POST body alive on each
/// worker. Nor does rebinding one move the epoch, which would have every
/// request look up again each function and class its code names.
fn is_of_a_request(name: &str) -> bool {
    matches!(
        name,
        "req" | "params" | "cookies" | "session" | "headers" | "flash" | "res" | "response"
    )
}

/// VM global variable table backed by `ahash::AHashMap` with an automatic
/// mutation epoch.
///
/// Implements `Deref<Target = AHashMap<String, Value>>` so every read-only
/// `&AHashMap<String, Value>` consumer works directly, while all mutating
/// methods bump [`GlobalsTable::epoch`] so [`GlobalCache`] stays coherent.
#[derive(Debug)]
pub struct GlobalsTable {
    map: AHashMap<String, Value>,
    epoch: u64,
}

impl Default for GlobalsTable {
    fn default() -> Self {
        Self::new()
    }
}

impl From<AHashMap<String, Value>> for GlobalsTable {
    fn from(map: AHashMap<String, Value>) -> Self {
        Self {
            map,
            epoch: next_globals_epoch(),
        }
    }
}

impl Deref for GlobalsTable {
    type Target = AHashMap<String, Value>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl Clone for GlobalsTable {
    fn clone(&self) -> Self {
        Self {
            map: self.map.clone(),
            epoch: next_globals_epoch(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.map.clone_from(&source.map);
        self.bump_epoch();
    }
}

impl GlobalsTable {
    pub fn new() -> Self {
        Self {
            map: AHashMap::new(),
            epoch: next_globals_epoch(),
        }
    }

    #[inline(always)]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    #[inline(always)]
    pub fn as_map(&self) -> &AHashMap<String, Value> {
        &self.map
    }

    #[inline(always)]
    pub fn as_map_mut(&mut self) -> &mut AHashMap<String, Value> {
        self.bump_epoch();
        &mut self.map
    }

    #[inline(always)]
    fn bump_epoch(&mut self) {
        self.epoch = next_globals_epoch();
    }

    #[inline]
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.bump_epoch();
        self.map.get_mut(key)
    }

    #[inline]
    pub fn entry(&mut self, key: String) -> std::collections::hash_map::Entry<'_, String, Value> {
        self.bump_epoch();
        self.map.entry(key)
    }

    /// Reuse an existing key on a worker, still invalidating cached reads of it.
    #[inline]
    pub(crate) fn define_or_update(&mut self, key: &str, value: Value) {
        if let Some(value) = self.rebind(key, value) {
            self.insert(key.to_owned(), value);
        }
    }

    /// Let go of what `key` holds: the name stays, with nothing in it.
    pub(crate) fn release(&mut self, key: &str) {
        self.rebind(key, Value::Null);
    }

    /// Another value for `key`, or that value back when there is no such name.
    #[inline]
    fn rebind(&mut self, key: &str, value: Value) -> Option<Value> {
        let Some(slot) = self.map.get_mut(key) else {
            return Some(value);
        };
        *slot = value;
        if !is_of_a_request(key) {
            self.bump_epoch();
        }
        None
    }

    #[inline]
    pub fn insert(&mut self, key: String, value: Value) -> Option<Value> {
        self.bump_epoch();
        self.map.insert(key, value)
    }

    #[inline]
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.bump_epoch();
        self.map.remove(key)
    }

    #[inline]
    pub fn clear(&mut self) {
        self.bump_epoch();
        self.map.clear();
    }

    #[inline]
    pub fn iter_mut(&mut self) -> std::collections::hash_map::IterMut<'_, String, Value> {
        self.bump_epoch();
        self.map.iter_mut()
    }
}

impl FromIterator<(String, Value)> for GlobalsTable {
    fn from_iter<T: IntoIterator<Item = (String, Value)>>(iter: T) -> Self {
        Self {
            map: AHashMap::from_iter(iter),
            epoch: next_globals_epoch(),
        }
    }
}

impl Extend<(String, Value)> for GlobalsTable {
    fn extend<T: IntoIterator<Item = (String, Value)>>(&mut self, iter: T) {
        self.bump_epoch();
        self.map.extend(iter);
    }
}

impl<'a> IntoIterator for &'a GlobalsTable {
    type Item = (&'a String, &'a Value);
    type IntoIter = std::collections::hash_map::Iter<'a, String, Value>;

    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}

const SLOTS_BITS: u32 = 7;
const SLOTS: usize = 1 << SLOTS_BITS;

struct Entry {
    site: *const Op,
    epoch: u64,
    value: Value,
    _code: Arc<FunctionProto>,
}

/// Per-VM direct-mapped inline cache for `Op::GetGlobal` and
/// `Op::HashGetGlobalConst` (`SLOTS` entries, lazily allocated on first fill).
#[derive(Default)]
pub(crate) struct GlobalCache {
    slots: Option<Box<[Option<Entry>; SLOTS]>>,
}

#[inline]
fn slot_of(site: *const Op) -> usize {
    ((site as usize) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) as usize
        >> (usize::BITS - SLOTS_BITS)
}

#[inline(always)]
fn clone_value_fast(v: &Value) -> Value {
    match v {
        Value::Int(n) => Value::Int(*n),
        Value::Float(f) => Value::Float(*f),
        Value::Bool(b) => Value::Bool(*b),
        Value::Null => Value::Null,
        other => other.clone(),
    }
}

impl GlobalCache {
    /// Look up the global named `name` at bytecode `site`. On hit, avoids
    /// string hashing and `HashMap` lookup completely.
    #[inline]
    pub(crate) fn lookup(
        &mut self,
        site: *const Op,
        globals: &GlobalsTable,
        name: &str,
        code: impl FnOnce() -> Arc<FunctionProto>,
    ) -> Option<Value> {
        let epoch = globals.epoch();
        if let Some(slots) = &self.slots {
            if let Some(entry) = &slots[slot_of(site)] {
                if entry.site == site && entry.epoch == epoch {
                    return Some(clone_value_fast(&entry.value));
                }
            }
        }
        self.fill(site, globals, name, epoch, code)
    }

    #[cold]
    #[inline(never)]
    fn fill(
        &mut self,
        site: *const Op,
        globals: &GlobalsTable,
        name: &str,
        epoch: u64,
        code: impl FnOnce() -> Arc<FunctionProto>,
    ) -> Option<Value> {
        let value = clone_value_fast(globals.get(name)?);
        if is_of_a_request(name) {
            return Some(value);
        }
        let slots = self
            .slots
            .get_or_insert_with(|| Box::new(std::array::from_fn(|_| None)));
        slots[slot_of(site)] = Some(Entry {
            site,
            epoch,
            value: clone_value_fast(&value),
            _code: code(),
        });
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_proto() -> Arc<FunctionProto> {
        let mut proto = FunctionProto::new("test".into());
        proto.chunk.emit(Op::GetGlobal(0), 1);
        Arc::new(proto)
    }

    #[test]
    fn replacing_request_globals_releases_them_even_if_the_route_never_runs_again() {
        let proto = dummy_proto();
        let site = proto.chunk.code.as_ptr();
        let mut globals = GlobalsTable::new();
        let mut cache = GlobalCache::default();
        for name in ["req", "params", "cookies"] {
            let Value::Hash(hash) = crate::interpreter::value::empty_hash() else {
                unreachable!()
            };
            let old = std::rc::Rc::downgrade(&hash);
            globals.insert(name.into(), Value::Hash(hash));
            let read = cache.lookup(site, &globals, name, || proto.clone());
            assert!(matches!(read, Some(Value::Hash(_))));
            drop(read);
            globals.insert(name.into(), Value::Null);
            assert!(old.upgrade().is_none(), "{name} retained by global cache");
        }
    }

    #[test]
    fn a_request_leaves_what_is_kept_of_the_other_globals() {
        // A place in the code names one global.
        let (names_helper, names_req) = (dummy_proto(), dummy_proto());
        let mut globals = GlobalsTable::new();
        let mut cache = GlobalCache::default();
        globals.insert("helper".into(), Value::Int(1));
        globals.insert("req".into(), Value::Null);
        // The code is asked for when what was looked up is to be kept.
        let mut read = |globals: &GlobalsTable, name: &str, to_keep: bool| {
            let code = match name {
                "req" => &names_req,
                _ => &names_helper,
            };
            let mut kept = false;
            let value = cache.lookup(code.chunk.code.as_ptr(), globals, name, || {
                kept = true;
                code.clone()
            });
            assert_eq!(kept, to_keep, "{name}");
            value
        };
        assert_eq!(read(&globals, "helper", true), Some(Value::Int(1)));
        for request in 0..3 {
            globals.define_or_update("req", Value::Int(request));
            let current = read(&globals, "req", false);
            assert_eq!(current, Some(Value::Int(request)), "never an old one");
            assert_eq!(read(&globals, "helper", false), Some(Value::Int(1)));
            globals.release("req");
            assert_eq!(read(&globals, "req", false), Some(Value::Null));
        }
        globals.define_or_update("helper", Value::Int(2));
        assert_eq!(read(&globals, "helper", true), Some(Value::Int(2)));
        globals.release("never defined");
        assert_eq!(globals.get("never defined"), None);
    }

    #[test]
    fn global_cache_hits_and_invalidates_on_write() {
        let proto = dummy_proto();
        let site = proto.chunk.code.as_ptr();
        let mut globals = GlobalsTable::new();
        globals.insert("PI".into(), Value::Int(3));

        let mut cache = GlobalCache::default();
        assert_eq!(
            cache.lookup(site, &globals, "PI", || proto.clone()),
            Some(Value::Int(3))
        );
        // Hit: must not call `code` closure.
        assert_eq!(
            cache.lookup(site, &globals, "PI", || panic!("expected cache hit")),
            Some(Value::Int(3))
        );

        // Mutation bumps epoch and invalidates cache automatically.
        globals.insert("PI".into(), Value::Int(4));
        assert_eq!(
            cache.lookup(site, &globals, "PI", || proto.clone()),
            Some(Value::Int(4))
        );

        // Reassigning a brand-new GlobalsTable gets a distinct epoch so cached
        // entries from the old table can never collide.
        let mut replacement = AHashMap::new();
        replacement.insert("PI".into(), Value::Int(99));
        let globals2 = GlobalsTable::from(replacement);
        assert_ne!(globals2.epoch(), globals.epoch());
        assert_eq!(
            cache.lookup(site, &globals2, "PI", || proto.clone()),
            Some(Value::Int(99))
        );
    }
}
