//! Dirty tracking for model instances.
//!
//! The baseline (`Instance::original_fields`) is a shallow clone of the
//! fields taken when a record is loaded from or persisted to the
//! database; `None` means a new record. Diffs are computed lazily by the
//! `changed?`/`changed`/`changes` natives — the attribute-assignment path
//! stays untouched. Because the snapshot shares `Rc`s with the live values,
//! in-place mutation of a nested Hash/Array is invisible to tracking
//! (documented: reassign the attribute to record such a change).

use crate::interpreter::value::{enum_aware_equal, Instance, SoliStr, Value};

/// Reset the dirty baseline to the instance's current fields. The whole
/// storage is copied, the `_` fields with it: picking them out hashed every
/// name of every loaded row. [`compute_changes`] leaves them out.
pub fn seed_snapshot(inst: &mut Instance) {
    inst.original_fields = Some(Box::new(inst.fields.clone()));
}

/// Compute `(name, old, new)` for every attribute whose current value
/// differs from the baseline, sorted by name. A `None` baseline (new
/// record) reports every non-`_` field as `[null, value]`.
pub fn compute_changes(inst: &Instance) -> Vec<(SoliStr, Value, Value)> {
    let original = inst.original_fields.as_deref();
    let mut names: Vec<&SoliStr> = inst
        .fields
        .keys()
        .chain(original.into_iter().flat_map(|original| original.keys()))
        .filter(|name| !name.starts_with('_'))
        .collect();
    names.sort();
    names.dedup();

    let mut changes = Vec::new();
    for name in names {
        let old = original.and_then(|original| original.get(name.as_str()));
        let old = old.cloned().unwrap_or(Value::Null);
        let new = inst
            .fields
            .get(name.as_str())
            .cloned()
            .unwrap_or(Value::Null);
        if !enum_aware_equal(&old, &new) {
            changes.push((name.clone(), old, new));
        }
    }
    changes
}

/// After a successful create/save/update: record what the persist changed
/// into `previous_changes`, reseed the baseline, and return the changes
/// (counter caches consume the return value for FK reassignment).
pub fn finalize_persist(inst: &mut Instance) -> Vec<(SoliStr, Value, Value)> {
    // A `value_field` assigned as a hash (`order.update({"label": {…}})`) is
    // a value object from here on, as it is on the record read back.
    let class_name = inst.class.name.clone();
    super::register_crud::hydrate_value_fields(&class_name, inst);
    let changes = compute_changes(inst);
    inst.previous_changes = Some(Box::new(changes.clone()));
    seed_snapshot(inst);
    changes
}

/// Sync a single field into the baseline after a write that persisted just
/// that field (soft-delete/restore `deleted_at`, `increment`/`decrement`).
pub fn sync_snapshot_field(inst: &mut Instance, name: &str) {
    if name.starts_with('_') {
        return;
    }
    let live = inst.fields.get(name).cloned();
    if let Some(original) = inst.original_fields.as_deref_mut() {
        match live {
            Some(value) => {
                original.insert(name.into(), value);
            }
            None => {
                original.remove(name);
            }
        }
    }
}

/// Build the `{ name: [old, new] }` hash the `changes`/`previous_changes`
/// natives return.
pub fn changes_to_hash(changes: &[(SoliStr, Value, Value)]) -> Value {
    use crate::interpreter::value::{HashKey, HashPairs};
    use std::cell::RefCell;
    use std::rc::Rc;

    let mut map = HashPairs::default();
    for (name, old, new) in changes {
        let pair = Value::Array(Rc::new(RefCell::new(vec![old.clone(), new.clone()])));
        map.insert(HashKey::String(name.as_str().into()), pair);
    }
    Value::Hash(Rc::new(RefCell::new(map)))
}
