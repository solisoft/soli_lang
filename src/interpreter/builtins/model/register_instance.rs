//! `Model`'s instance methods — the ones called on a record rather than on
//! the class: `user.update()`, `user.delete()`, `user.to_h()` and the rest.
//!
//! Split out of `register_model_class`, which registered the whole ORM surface
//! as inline closures in one 4,329-line function — the largest in the
//! repository, and why `core.rs` was over seven thousand lines. Every ORM
//! change touched that function, so every parallel change conflicted inside it.
//!
//! These files are siblings of `core.rs` rather than a `register/`
//! subdirectory on purpose: the moved code carries 224 `super::` paths to
//! sixteen sibling modules, and a directory would have changed what every one
//! of them means.
//!
//! Nothing here is new. Each `register` fills the same map the one function
//! filled, in the same order — though the order does not matter, since every
//! entry is an independent closure keyed by its own name.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::core::*;
use super::crud::{exec_delete, exec_get, exec_insert, exec_update_row, json_to_value};
use super::query::QueryBuilder;
use crate::interpreter::value::{value_to_json, HashKey, Instance};
use crate::interpreter::value::{NativeFunction, Value};

pub(super) fn register(native_methods: &mut HashMap<String, Rc<NativeFunction>>) {
    // Instance Methods (called on model instances: user.update(), user.delete())
    // ====================================================================

    // instance.to_h() - The instance's user fields as a Hash. Drops the
    // `_`-prefixed framework fields (`_key`, `_id`, `_rev`, `_errors`, …),
    // returning just the user-assigned attributes. Handy for serialization,
    // diffing, and content hashing (e.g. Ledger records).
    native_methods.insert(
        "to_h".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            "Model#to_h",
            None,
            |args| {
                let instance = match &args[0] {
                    Value::Instance(inst) => inst.clone(),
                    _ => return Err("Expected instance".to_string()),
                };
                let inst_ref = instance.borrow();
                Ok(instance_fields_to_hash(&inst_ref))
            },
        )),
    );

    // instance.stale? - Whether the last save was refused because the record
    // changed since it was read (`optimistic_lock`).
    native_methods.insert(
        "stale?".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            "Model#stale?",
            Some(0),
            |args| {
                let Some(Value::Instance(instance)) = args.first() else {
                    return Err("stale? is called on a model instance".to_string());
                };
                let stale = match instance.borrow().fields.get("_errors") {
                    Some(Value::Array(errors)) => errors.borrow().iter().any(|e| match e {
                        Value::Hash(h) => h.borrow().iter().any(|(k, v)| {
                            matches!(k, HashKey::String(s) if s.as_ref() == "field")
                                && matches!(v, Value::String(s) if s.as_ref() == "lock_version")
                        }),
                        _ => false,
                    }),
                    _ => false,
                };
                Ok(Value::Bool(stale))
            },
        )),
    );

    // instance.record_event(event) - Keep a DomainEvent on the record; it is
    // published once the record is saved (see `interpreter::events`).
    native_methods.insert(
        "record_event".to_string(),
        Rc::new(NativeFunction::new(
            "Model#record_event",
            Some(1),
            crate::interpreter::events::record_event,
        )),
    );

    // instance.update() - Persist current instance fields to DB
    // Returns true on success, false on validation/DB error (errors stored in _errors)
    native_methods.insert(
        "update".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            "Model#update",
            None,
            #[allow(clippy::collapsible_match)]
            |args| {
                use super::validation::run_validations;
                use crate::interpreter::builtins::model::get_translated_fields;

                let instance = match &args[0] {
                    Value::Instance(inst) => inst.clone(),
                    _ => return Err("Expected instance".to_string()),
                };

                {
                    let class_name = instance.borrow().class.name.clone();
                    if super::registry::is_timeseries_model(&class_name) {
                        return Err(timeseries_insert_only_error(&class_name, "update"));
                    }
                }

                // Optional hash of attributes: `inst.update({...})`
                // applies the hash to instance fields before running
                // the existing persist pipeline, so no-arg callers keep
                // working unchanged. Hash-applied mutations are kept on
                // the in-memory instance even if validation or the DB
                // call later fails.
                match args.len() {
                    1 => {}
                    2 => apply_hash_to_instance(&instance, &args[1])?,
                    n => {
                        return Err(format!(
                            "update takes 0 or 1 arguments (a hash of attributes), got {}",
                            n - 1
                        ))
                    }
                }

                let inst_ref = instance.borrow();
                let class_name = inst_ref.class.name.clone();
                let collection = class_name_to_collection(&class_name);
                let key = inst_ref
                    .get("_key")
                    .ok_or_else(|| "Instance has no _key field".to_string())?;
                let key_str = match key {
                    Value::String(s) => s,
                    _ => return Err("_key is not a string".to_string()),
                };

                // Handle pending translations before updating
                let translated_field_names = get_translated_fields(&class_name);
                if !translated_field_names.is_empty() {
                    let translated_fields_json =
                        merged_translations(&inst_ref, &translated_field_names);

                    // Update the instance's translated_fields field
                    drop(inst_ref);
                    let mut inst_mut = instance.borrow_mut();
                    inst_mut.fields.insert(
                        "translated_fields".into(),
                        json_to_value(&serde_json::Value::Object(translated_fields_json)),
                    );

                    // Clear pending translations
                    inst_mut.fields.remove("_pending_translations");
                    drop(inst_mut);
                } else {
                    drop(inst_ref);
                }

                // Run validations
                let inst_ref2 = instance.borrow();
                let data_hash = instance_fields_to_hash(&inst_ref2);
                let class = inst_ref2.class.clone();
                let errors =
                    run_validations(&class_name, Some(&class), &data_hash, Some(&key_str))?;
                if !errors.is_empty() {
                    let error_values: Vec<Value> = errors.iter().map(|e| e.to_value()).collect();
                    drop(inst_ref2);
                    instance
                        .borrow_mut()
                        .set("_errors", Value::Array(Rc::new(RefCell::new(error_values))));
                    return Ok(Value::Bool(false));
                }

                let mut map = serde_json::Map::new();
                for (k, v) in &inst_ref2.fields {
                    if !k.starts_with('_') {
                        map.insert(k.to_string(), value_to_json(v)?);
                    }
                }
                drop(inst_ref2);
                let given = given_keys(&class_name, args);
                match write_update(&class_name, &collection, &key_str, &instance, map, &given) {
                    Ok(Persisted::Stale) => {
                        instance
                            .borrow_mut()
                            .set("_errors", stale_errors(&class_name));
                        Ok(Value::Bool(false))
                    }
                    Ok(Persisted::Written(result)) => {
                        let mut inst_mut = instance.borrow_mut();
                        if let serde_json::Value::Object(ref res_map) = result {
                            if let Some(rev) = res_map.get("_rev") {
                                inst_mut.set("_rev", json_to_value(rev));
                            }
                        }
                        // A column-aware update answers with the stored row
                        // (see `adopt_row_fields`): adopting it refreshes
                        // the database's own `updated_at`.
                        let column_schema = super::column_mode::schema_for_collection(&collection);
                        if column_schema.is_some() {
                            super::column_mode::adopt_row_fields(&mut inst_mut, &result);
                        }
                        inst_mut.set("_errors", Value::Null);
                        let changes = super::dirty::finalize_persist(&mut inst_mut);
                        super::counter_cache::bump_for_changes(&inst_mut, &changes);
                        drop(inst_mut);
                        if let Some(schema) = column_schema {
                            super::column_mode::convert_temporal_fields(
                                &schema,
                                Value::Instance(instance.clone()),
                            );
                        }
                        crate::interpreter::events::publish_recorded(&Value::Instance(
                            instance.clone(),
                        ))?;
                        Ok(Value::Bool(true))
                    }
                    Err(e) => {
                        let error_values = build_update_errors(&class_name, e)?;
                        instance
                            .borrow_mut()
                            .set("_errors", Value::Array(Rc::new(RefCell::new(error_values))));
                        Ok(Value::Bool(false))
                    }
                }
            },
        )),
    );

    // instance.save([hash]) - Insert or update depending on whether _key
    // exists. Optional hash argument applies bulk attribute assignments
    // before the persist pipeline, so zero-arg callers keep working.
    // Returns true on success, false on validation/DB error (errors stored in _errors)
    native_methods.insert(
        "save".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            "Model#save",
            None,
            #[allow(clippy::collapsible_match)]
            |args| {
                use super::validation::run_validations;
                use crate::interpreter::builtins::model::get_translated_fields;

                let instance = match &args[0] {
                    Value::Instance(inst) => inst.clone(),
                    _ => return Err("Expected instance".to_string()),
                };

                // Optional hash of attributes: `inst.save({...})` applies
                // the hash to instance fields before running the existing
                // persist pipeline, so no-arg callers keep working.
                // Hash-applied mutations are kept on the in-memory instance
                // even if validation or the DB call later fails.
                match args.len() {
                    1 => {}
                    2 => apply_hash_to_instance(&instance, &args[1])?,
                    n => {
                        return Err(format!(
                            "save takes 0 or 1 arguments (a hash of attributes), got {}",
                            n - 1
                        ))
                    }
                }

                // Edge models: coerce `from`/`to` fields (set via
                // save({from: ..., to: ...}) or plain assignment) into
                // _from/_to before the persisted map is built.
                {
                    let class_name = instance.borrow().class.name.clone();
                    if let Some(edge_spec) = super::registry::get_edge_spec(&class_name) {
                        let mut inst_mut = instance.borrow_mut();
                        for (field, expected, target) in [
                            ("from", &edge_spec.from_collection, "_from"),
                            ("to", &edge_spec.to_collection, "_to"),
                        ] {
                            if let Some(val) = inst_mut.get(field) {
                                match super::graph::edge_ref(&val, expected, field) {
                                    Ok(r) => {
                                        inst_mut.fields.remove(field);
                                        inst_mut.set(target.to_string(), Value::String(r.into()));
                                    }
                                    Err(message) => {
                                        let mut pairs =
                                            crate::interpreter::value::HashPairs::default();
                                        pairs.insert(
                                            HashKey::String("field".into()),
                                            Value::String(field.into()),
                                        );
                                        pairs.insert(
                                            HashKey::String("message".into()),
                                            Value::String(message.into()),
                                        );
                                        let err_hash = Value::Hash(Rc::new(RefCell::new(pairs)));
                                        inst_mut.set(
                                            "_errors",
                                            Value::Array(Rc::new(RefCell::new(vec![err_hash]))),
                                        );
                                        return Ok(Value::Bool(false));
                                    }
                                }
                            }
                        }
                    }
                }

                let inst_ref = instance.borrow();
                let class_name = inst_ref.class.name.clone();
                let collection = class_name_to_collection(&class_name);
                let key_opt = inst_ref.get("_key").and_then(|k| match k {
                    Value::String(s) => Some(s.clone()),
                    _ => None,
                });

                // Timeseries models are insert-only: saving an existing
                // record is an update, which the DB rejects — surface a
                // clear error before any DB round trip.
                if key_opt.is_some() && super::registry::is_timeseries_model(&class_name) {
                    return Err(timeseries_insert_only_error(&class_name, "save"));
                }

                // Fold pending translations into `translated_fields` before
                // the persisted map is built — built first, the merged
                // translations stayed in memory and never reached the row.
                let translated_field_names = get_translated_fields(&class_name);
                if !translated_field_names.is_empty() {
                    let translated_fields_json =
                        merged_translations(&inst_ref, &translated_field_names);
                    drop(inst_ref);
                    let mut inst_mut = instance.borrow_mut();
                    inst_mut.fields.insert(
                        "translated_fields".into(),
                        json_to_value(&serde_json::Value::Object(translated_fields_json)),
                    );
                    inst_mut.fields.remove("_pending_translations");
                } else {
                    drop(inst_ref);
                }
                let inst_ref = instance.borrow();

                // Get data we need before dropping inst_ref
                let data_hash = instance_fields_to_hash(&inst_ref);

                // Build map for DB operation before dropping inst_ref.
                // `_`-prefixed fields are DB-managed and stripped — except
                // _from/_to on edge models, which ARE the edge payload.
                let is_edge = super::registry::is_edge_model(&class_name);
                let mut map = serde_json::Map::new();
                for (k, v) in &inst_ref.fields {
                    if !k.starts_with('_') || (is_edge && matches!(k.as_str(), "_from" | "_to")) {
                        map.insert(k.to_string(), value_to_json(v)?);
                    }
                }

                // Now we can drop inst_ref
                drop(inst_ref);

                // Run validations
                let class = instance.borrow().class.clone();
                let errors =
                    run_validations(&class_name, Some(&class), &data_hash, key_opt.as_deref())?;
                if !errors.is_empty() {
                    let error_values: Vec<Value> = errors.iter().map(|e| e.to_value()).collect();
                    instance
                        .borrow_mut()
                        .set("_errors", Value::Array(Rc::new(RefCell::new(error_values))));
                    return Ok(Value::Bool(false));
                }

                if let Some(ref key_str) = key_opt {
                    // Update existing document
                    let given = given_keys(&class_name, args);
                    match write_update(&class_name, &collection, key_str, &instance, map, &given) {
                        Ok(Persisted::Stale) => {
                            instance
                                .borrow_mut()
                                .set("_errors", stale_errors(&class_name));
                            Ok(Value::Bool(false))
                        }
                        Ok(Persisted::Written(result)) => {
                            let mut inst_mut = instance.borrow_mut();
                            if let serde_json::Value::Object(ref res_map) = result {
                                if let Some(rev) = res_map.get("_rev") {
                                    inst_mut.set("_rev", json_to_value(rev));
                                }
                            }
                            inst_mut.set("_errors", Value::Null);
                            let changes = super::dirty::finalize_persist(&mut inst_mut);
                            super::counter_cache::bump_for_changes(&inst_mut, &changes);
                            drop(inst_mut);
                            crate::interpreter::events::publish_recorded(&Value::Instance(
                                instance.clone(),
                            ))?;
                            Ok(Value::Bool(true))
                        }
                        Err(e) => {
                            let error_values = build_update_errors(&class_name, e)?;
                            instance
                                .borrow_mut()
                                .set("_errors", Value::Array(Rc::new(RefCell::new(error_values))));
                            Ok(Value::Bool(false))
                        }
                    }
                } else {
                    // Insert new document
                    let mut map = map;
                    // STI subclasses stamp their discriminator so rows in
                    // the shared base collection hydrate as the right class.
                    if super::registry::is_sti_subclass(&class_name) {
                        map.insert(
                            "type".to_string(),
                            serde_json::Value::String(class_name.clone()),
                        );
                        instance
                            .borrow_mut()
                            .set("type", Value::String(class_name.as_str().into()));
                    }
                    // `optimistic_lock`: a new record starts at version 0.
                    if super::registry::is_optimistic_lock(&class_name) {
                        map.insert("lock_version".to_string(), serde_json::json!(0));
                        instance.borrow_mut().set("lock_version", Value::Int(0));
                    }
                    match exec_insert(&collection, None, serde_json::Value::Object(map)) {
                        Ok(result) => {
                            let mut inst_mut = instance.borrow_mut();
                            if let serde_json::Value::Object(ref res_map) = result {
                                for field in &["_key", "_id", "_rev", "_created_at", "_updated_at"]
                                {
                                    if let Some(val) = res_map.get(*field) {
                                        inst_mut.set(field.to_string(), json_to_value(val));
                                    }
                                }
                            }
                            super::crud::adopt_assigned_fields(&mut inst_mut, &result);
                            inst_mut.set("_errors", Value::Null);
                            super::dirty::finalize_persist(&mut inst_mut);
                            super::counter_cache::bump_for_instance(&inst_mut, 1);
                            drop(inst_mut);
                            crate::interpreter::events::publish_recorded(&Value::Instance(
                                instance.clone(),
                            ))?;
                            Ok(Value::Bool(true))
                        }
                        Err(e) => {
                            let error_values = build_persistence_errors(&class_name, e)?;
                            instance
                                .borrow_mut()
                                .set("_errors", Value::Array(Rc::new(RefCell::new(error_values))));
                            Ok(Value::Bool(false))
                        }
                    }
                }
            },
        )),
    );

    // instance.delete() - Delete (or soft-delete) the document from DB.
    // `destroy` is what Rails calls it, and what a habit writes. Unknown to
    // the model, it read a field that was never set and "called" nil: the
    // row stayed and the caller was told nothing — a device never
    // unregistered, a record never removed, behind a 204. It says so now.
    native_methods.insert(
        "destroy".to_string(),
        Rc::new(NativeFunction::new("Model#destroy", Some(0), |_args| {
            Err(
                "a model has no `destroy`: use `delete` (it runs the callbacks and \
                 the `dependent:` rules, and returns the deleted record)"
                    .to_string(),
            )
        })),
    );

    // before_delete/after_delete run in the executor interceptor so user
    // methods and closures can execute with `this` bound to the instance.
    native_methods.insert(
        "delete".to_string(),
        Rc::new(NativeFunction::new("Model#delete", Some(0), |args| {
            let instance = match &args[0] {
                Value::Instance(inst) => inst.clone(),
                _ => return Err("Expected instance".to_string()),
            };
            let inst_ref = instance.borrow();
            let class_name = inst_ref.class.name.clone();
            let collection = class_name_to_collection(&class_name);
            let key = inst_ref
                .get("_key")
                .ok_or_else(|| "Instance has no _key field".to_string())?;
            let key_str = match key {
                Value::String(s) => s,
                _ => return Err("_key is not a string".to_string()),
            };
            drop(inst_ref);

            if is_soft_delete(&class_name) {
                // Soft delete: set deleted_at timestamp
                let was_active = matches!(
                    instance.borrow().get("deleted_at"),
                    None | Some(Value::Null)
                );
                let now = chrono::Utc::now().to_rfc3339();
                let mut map = serde_json::Map::new();
                map.insert(
                    "deleted_at".to_string(),
                    serde_json::Value::String(now.clone()),
                );
                match exec_update_row(&collection, &key_str, serde_json::Value::Object(map), true) {
                    Ok(_) => {
                        let mut inst_mut = instance.borrow_mut();
                        inst_mut.set("deleted_at", Value::String(now.into()));
                        super::dirty::sync_snapshot_field(&mut inst_mut, "deleted_at");
                        // Counters track default-scope-visible children:
                        // vanishing from the scope decrements the parent.
                        if was_active {
                            super::counter_cache::bump_for_instance(&inst_mut, -1);
                        }
                        Ok(Value::Bool(true))
                    }
                    // Gone already: the in-band answer a hard delete gives
                    // for the same thing, and the cascade skips. Any other
                    // refusal raises.
                    Err(e) => super::core::in_band_if_no_row(e),
                }
            } else {
                // Hard delete: remove document
                match exec_delete(&collection, &key_str) {
                    Ok(result) => {
                        super::counter_cache::bump_for_instance(&instance.borrow(), -1);
                        Ok(json_to_value(&result))
                    }
                    Err(e) => {
                        // A foreign key that restricts the delete: the
                        // record stays, and says why, as a failed save does.
                        match super::validation::solidb_foreign_key_error(&e) {
                            Some(error) => {
                                instance.borrow_mut().set(
                                    "_errors",
                                    Value::Array(Rc::new(RefCell::new(vec![error.to_value()]))),
                                );
                                Ok(Value::Bool(false))
                            }
                            None => {
                                // Gone already: the in-band answer the
                                // `dependent: "delete"` cascade skips, as it
                                // always was. Any other refusal raises — it
                                // was a truthy string too, and code went on
                                // as if the record were deleted.
                                super::core::in_band_if_no_row(e)
                            }
                        }
                    }
                }
            }
        })),
    );

    // instance.restore() - Restore a soft-deleted record (clear deleted_at)
    native_methods.insert(
        "restore".to_string(),
        Rc::new(NativeFunction::new("Model#restore", Some(0), |args| {
            let instance = match &args[0] {
                Value::Instance(inst) => inst.clone(),
                _ => return Err("Expected instance".to_string()),
            };
            let inst_ref = instance.borrow();
            let collection = class_name_to_collection(&inst_ref.class.name);
            let key = match inst_ref.get("_key") {
                Some(k) => k,
                None => return Ok(Value::Instance(instance.clone())),
            };
            let key_str = match key {
                Value::String(s) => s,
                _ => return Err("_key is not a string".to_string()),
            };
            drop(inst_ref);

            let was_deleted = !matches!(
                instance.borrow().get("deleted_at"),
                None | Some(Value::Null)
            );
            let mut map = serde_json::Map::new();
            map.insert("deleted_at".to_string(), serde_json::Value::Null);
            match exec_update_row(&collection, &key_str, serde_json::Value::Object(map), true) {
                Ok(_) => {
                    let mut inst_mut = instance.borrow_mut();
                    inst_mut.set("deleted_at", Value::Null);
                    super::dirty::sync_snapshot_field(&mut inst_mut, "deleted_at");
                    // Re-entering the default scope re-increments the parent.
                    if was_deleted {
                        super::counter_cache::bump_for_instance(&inst_mut, 1);
                    }
                    Ok(Value::Bool(true))
                }
                Err(e) => Err(format!("restore failed: {}", e)),
            }
        })),
    );

    // instance.increment(field, amount?) - Atomically bump a numeric field.
    // Uses a fetch + If-Match CAS retry loop so concurrent increments cannot
    // lose updates (see crud::cas_field_delta).
    native_methods.insert(
        "increment".to_string(),
        Rc::new(NativeFunction::new("Model#increment", None, |args| {
            apply_field_delta(args, /*sign=*/ 1, "increment")
        })),
    );

    // instance.decrement(field, amount?) - Atomically subtract from a numeric field.
    native_methods.insert(
        "decrement".to_string(),
        Rc::new(NativeFunction::new("Model#decrement", None, |args| {
            apply_field_delta(args, /*sign=*/ -1, "decrement")
        })),
    );

    // instance.push_to(field, value) / add_to_set(field, value) /
    // pull_from(field, value) - change a list field in one statement on the
    // database, so concurrent requests each keep their change (see
    // `apply_list_op`).
    for (name, op) in [
        ("push_to", ListOp::Push),
        ("add_to_set", ListOp::AddToSet),
        ("pull_from", ListOp::Pull),
    ] {
        native_methods.insert(
            name.to_string(),
            Rc::new(NativeFunction::new(
                format!("Model#{name}"),
                None,
                move |args| apply_list_op(args, op),
            )),
        );
    }

    // instance.touch() - Update the _updated_at timestamp
    native_methods.insert(
        "touch".to_string(),
        Rc::new(NativeFunction::new("Model#touch", Some(0), |args| {
            let instance = match &args[0] {
                Value::Instance(inst) => inst.clone(),
                _ => return Err("Expected instance".to_string()),
            };
            let inst_ref = instance.borrow();
            let collection = class_name_to_collection(&inst_ref.class.name);
            let key = match inst_ref.get("_key") {
                Some(k) => k,
                None => return Ok(Value::Instance(instance.clone())),
            };
            let key_str = match key {
                Value::String(s) => s,
                _ => return Err("_key is not a string".to_string()),
            };
            drop(inst_ref);

            let now = chrono::Utc::now().to_rfc3339();
            let mut map = serde_json::Map::new();
            map.insert(
                "_updated_at".to_string(),
                serde_json::Value::String(now.clone()),
            );
            match exec_update_row(&collection, &key_str, serde_json::Value::Object(map), true) {
                Ok(_) => {
                    instance
                        .borrow_mut()
                        .set("_updated_at", Value::String(now.into()));
                    Ok(Value::Instance(instance))
                }
                Err(e) => Err(format!("touch failed: {}", e)),
            }
        })),
    );

    // instance.errors - Return the list of errors from last save/update
    native_methods.insert(
        "errors".to_string(),
        Rc::new(NativeFunction::new("Model#errors", Some(0), |args| {
            let instance = match &args[0] {
                Value::Instance(inst) => inst.clone(),
                _ => return Err("Expected instance".to_string()),
            };
            let inst_ref = instance.borrow();
            match inst_ref.get("_errors") {
                // `_errors` is nil on a record without an error.
                None | Some(Value::Null) => Ok(Value::Array(Rc::new(RefCell::new(vec![])))),
                Some(errors) => Ok(errors),
            }
        })),
    );

    // instance.valid? / invalid? - Run the validations without saving; the
    // messages are in `errors`, as after a refused save.
    for (name, label, when_valid) in [
        ("valid?", "Model#valid?", true),
        ("invalid?", "Model#invalid?", false),
    ] {
        native_methods.insert(
            name.to_string(),
            Rc::new(NativeFunction::new_auto_invocable(
                label,
                Some(0),
                move |args| {
                    let Some(Value::Instance(instance)) = args.first() else {
                        return Err("Expected instance".to_string());
                    };
                    Ok(Value::Bool(validate_instance(instance)? == when_valid))
                },
            )),
        );
    }

    // instance.translation("title", "fr") — that locale's value of a
    // translated field, staged or stored (the column for the default
    // locale); nil when it has none (no chain).
    native_methods.insert(
        "translation".to_string(),
        Rc::new(NativeFunction::new("Model#translation", Some(2), |args| {
            let (instance, field) = translated_receiver(args, "translation")?;
            let locale = match &args[2] {
                Value::String(s) | Value::Symbol(s) => s.to_string(),
                other => {
                    return Err(format!(
                        "translation(field, locale) expects a locale string, got {}",
                        other.type_name()
                    ))
                }
            };
            let inst = instance.borrow();
            let staged = super::translated::translation_in(
                inst.get("_pending_translations").as_ref(),
                &field,
                &locale,
            );
            // The default locale's value is the column.
            let column = || {
                (locale == crate::interpreter::builtins::i18n::helpers::default_locale())
                    .then(|| inst.get(&field))
                    .flatten()
            };
            Ok(staged
                .or_else(|| {
                    super::translated::translation_in(
                        inst.get("translated_fields").as_ref(),
                        &field,
                        &locale,
                    )
                })
                .or_else(column)
                .unwrap_or(Value::Null))
        })),
    );

    // instance.translations("title") — every locale's value of a translated
    // field, stored and staged, the default locale's from the column:
    // {en => "Hello", fr => "Bonjour", es => "Hola"}.
    native_methods.insert(
        "translations".to_string(),
        Rc::new(NativeFunction::new("Model#translations", Some(1), |args| {
            let (instance, field) = translated_receiver(args, "translations")?;
            let inst = instance.borrow();
            let mut merged = crate::interpreter::value::HashPairs::default();
            // The default locale's value is the column; an entry written
            // before that rule still wins, as it does for a reader.
            if let Some(column) = inst.get(&field).filter(|v| !matches!(v, Value::Null)) {
                merged.insert(
                    HashKey::String(
                        crate::interpreter::builtins::i18n::helpers::default_locale().into(),
                    ),
                    column,
                );
            }
            for source in ["translated_fields", "_pending_translations"] {
                if let Some(Value::Hash(by_field)) = inst.get(source) {
                    let by_locale = by_field
                        .borrow()
                        .get(&HashKey::String(field.clone().into()))
                        .cloned();
                    if let Some(Value::Hash(by_locale)) = by_locale {
                        for (locale, value) in by_locale.borrow().iter() {
                            merged.insert(locale.clone(), value.clone());
                        }
                    }
                }
            }
            Ok(Value::Hash(Rc::new(RefCell::new(merged))))
        })),
    );

    // instance.set_translation("title", "de", "Hallo") — stage a translation
    // for another locale than the request's; `save` / `update` write it.
    native_methods.insert(
        "set_translation".to_string(),
        Rc::new(NativeFunction::new(
            "Model#set_translation",
            Some(3),
            |args| {
                let (instance, field) = translated_receiver(args, "set_translation")?;
                let locale = match &args[2] {
                    Value::String(s) | Value::Symbol(s) => s.to_string(),
                    other => {
                        return Err(format!(
                            "set_translation(field, locale, value) expects a locale string, got {}",
                            other.type_name()
                        ))
                    }
                };
                super::translated::stage_translation(
                    &mut instance.borrow_mut(),
                    &field,
                    &locale,
                    args[3].clone(),
                );
                Ok(args[3].clone())
            },
        )),
    );

    // instance.full_messages - each error as a sentence naming its field,
    // in the current locale: ["Title can't be blank", …]. A `_base` error is
    // its message alone.
    native_methods.insert(
        "full_messages".to_string(),
        Rc::new(NativeFunction::new(
            "Model#full_messages",
            Some(0),
            |args| {
                let Value::Instance(instance) = &args[0] else {
                    return Err("Expected instance".to_string());
                };
                let inst_ref = instance.borrow();
                let class_name = inst_ref.class.name.clone();
                Ok(Value::Array(Rc::new(RefCell::new(
                    full_messages_of(&class_name, inst_ref.get("_errors").as_ref())
                        .into_iter()
                        .map(|m| Value::String(m.into()))
                        .collect(),
                ))))
            },
        )),
    );

    // instance.reload - Re-fetch from DB and refresh all fields
    native_methods.insert(
        "reload".to_string(),
        Rc::new(NativeFunction::new("Model#reload", Some(0), |args| {
            let instance = match &args[0] {
                Value::Instance(inst) => inst.clone(),
                _ => return Err("Expected instance".to_string()),
            };
            let inst_ref = instance.borrow();
            let collection = class_name_to_collection(&inst_ref.class.name);
            let key = inst_ref
                .get("_key")
                .ok_or_else(|| "Instance has no _key field, cannot reload".to_string())?;
            let key_str = match key {
                Value::String(s) => s,
                _ => return Err("_key is not a string".to_string()),
            };
            drop(inst_ref);
            match exec_get(&collection, &key_str) {
                Ok(doc) => {
                    if let serde_json::Value::Object(map) = &doc {
                        let mut inst_mut = instance.borrow_mut();
                        for (k, v) in map {
                            inst_mut.set(k.clone(), json_to_value(v));
                        }
                        // As a row read by a query is: decrypted, its typed,
                        // enum and value fields rebuilt, its dirty-tracking
                        // baseline taken.
                        let class = inst_mut.class.clone();
                        super::crud::apply_instance_post_load(&class, &mut inst_mut);
                        inst_mut.previous_changes = None;
                        drop(inst_mut);
                        if let Some(schema) = super::column_mode::schema_for_collection(&collection)
                        {
                            super::column_mode::convert_temporal_fields(
                                &schema,
                                Value::Instance(instance.clone()),
                            );
                        }
                    }
                    Ok(Value::Instance(instance))
                }
                Err(e) => Err(format!("reload failed: {}", e)),
            }
        })),
    );

    // Dirty tracking. The baseline snapshot is seeded on DB load /
    // successful persist (see model::dirty); these natives compare the
    // live fields against it lazily. All are auto-invocable so bare
    // `record.changed?` works.
    native_methods.insert(
        "changed?".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            "Model#changed?",
            Some(0),
            |args| {
                let instance = match &args[0] {
                    Value::Instance(inst) => inst.clone(),
                    _ => return Err("Expected instance".to_string()),
                };
                let inst_ref = instance.borrow();
                Ok(Value::Bool(
                    !super::dirty::compute_changes(&inst_ref).is_empty(),
                ))
            },
        )),
    );

    // instance.changed - array of changed attribute names, sorted.
    native_methods.insert(
        "changed".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            "Model#changed",
            Some(0),
            |args| {
                let instance = match &args[0] {
                    Value::Instance(inst) => inst.clone(),
                    _ => return Err("Expected instance".to_string()),
                };
                let inst_ref = instance.borrow();
                let names: Vec<Value> = super::dirty::compute_changes(&inst_ref)
                    .into_iter()
                    .map(|(name, _, _)| Value::String(name))
                    .collect();
                Ok(Value::Array(Rc::new(RefCell::new(names))))
            },
        )),
    );

    // instance.changes - { "name": [old, new] } for unsaved changes.
    native_methods.insert(
        "changes".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            "Model#changes",
            Some(0),
            |args| {
                let instance = match &args[0] {
                    Value::Instance(inst) => inst.clone(),
                    _ => return Err("Expected instance".to_string()),
                };
                let inst_ref = instance.borrow();
                Ok(super::dirty::changes_to_hash(
                    &super::dirty::compute_changes(&inst_ref),
                ))
            },
        )),
    );

    // instance.previous_changes - what the last successful save/update/
    // create persisted, as { "name": [old, new] }. Empty hash when the
    // record has never been persisted by this instance.
    native_methods.insert(
        "previous_changes".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            "Model#previous_changes",
            Some(0),
            |args| {
                let instance = match &args[0] {
                    Value::Instance(inst) => inst.clone(),
                    _ => return Err("Expected instance".to_string()),
                };
                let inst_ref = instance.borrow();
                let changes = inst_ref
                    .previous_changes
                    .as_deref()
                    .cloned()
                    .unwrap_or_default();
                Ok(super::dirty::changes_to_hash(&changes))
            },
        )),
    );

    // instance.attribute_was("name") - the baseline value of one
    // attribute (null on a new record or unknown attribute).
    native_methods.insert(
        "attribute_was".to_string(),
        Rc::new(NativeFunction::new(
            "Model#attribute_was",
            Some(1),
            |args| {
                let instance = match &args[0] {
                    Value::Instance(inst) => inst.clone(),
                    _ => return Err("Expected instance".to_string()),
                };
                let name = match args.get(1) {
                    Some(Value::String(s)) => s.to_string(),
                    _ => return Err("attribute_was() expects a string attribute name".to_string()),
                };
                let inst_ref = instance.borrow();
                let value = inst_ref
                    .fields
                    .loaded()
                    .filter(|_| !name.starts_with('_'))
                    .and_then(|original| original.get(name.as_str()).cloned())
                    .unwrap_or(Value::Null);
                Ok(value)
            },
        )),
    );

    // instance.traverse(EdgeModel[, {direction:, depth:}]) — graph
    // traversal from this record. Returns a chainable QueryBuilder whose
    // vertex variable is `doc`, so .where/.order/.limit/.count compose
    // exactly like a collection query.
    native_methods.insert(
        "traverse".to_string(),
        Rc::new(NativeFunction::new("Model#traverse", None, |args| {
            let instance = match &args[0] {
                Value::Instance(inst) => inst.clone(),
                _ => return Err("Expected instance".to_string()),
            };
            let own_class_name = instance.borrow().class.name.clone();
            let own_collection = class_name_to_collection(&own_class_name);
            let start_id = super::graph::edge_ref(
                &Value::Instance(instance.clone()),
                &own_collection,
                "traverse()",
            )
            .map_err(|_| {
                format!(
                    "traverse() requires a saved record ({} instance has no _key)",
                    own_class_name
                )
            })?;

            let spec = super::graph::parse_traverse_options(&args[1..])?;

            // The result class: follow the edge declaration in the walk
            // direction; per-document _id resolution corrects mixed
            // results at materialization time.
            let target_collection = match (&spec.edge_spec, spec.direction) {
                (Some(es), super::graph::TraversalDirection::Out) => es.to_collection.clone(),
                (Some(es), super::graph::TraversalDirection::In) => es.from_collection.clone(),
                _ => own_collection.clone(),
            };
            let target_class_name = super::relations::classify(&target_collection);
            let target_class = super::registry::get_model_class(&target_class_name)
                .or_else(|| super::registry::get_model_class(&own_class_name));

            let mut qb = match target_class {
                Some(class) => QueryBuilder::new_with_class(
                    target_class_name,
                    spec.edge_collection.clone(),
                    class,
                ),
                None => QueryBuilder::new(target_class_name, spec.edge_collection.clone()),
            };
            qb.bind_vars.insert(
                super::graph::TRAVERSE_START_BIND.to_string(),
                serde_json::Value::String(start_id),
            );
            qb.traversal = Some(super::graph::TraversalClause {
                edge_collection: spec.edge_collection,
                direction: spec.direction,
                min_depth: spec.min_depth,
                max_depth: spec.max_depth,
            });
            // Starts at a loaded record: the tenant anchor (`tenant_guard`).
            qb.tenant_anchored = true;
            Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)))
        })),
    );

    // instance.shortest_path(target, via: EdgeModel[, direction: "any"])
    // — BFS shortest path. Executes immediately; returns the Array of
    // vertices in path order (start → target), or [] when unconnected.
    native_methods.insert(
        "shortest_path".to_string(),
        Rc::new(NativeFunction::new("Model#shortest_path", None, |args| {
            let instance = match &args[0] {
                Value::Instance(inst) => inst.clone(),
                _ => return Err("Expected instance".to_string()),
            };
            let own_class = instance.borrow().class.clone();
            let own_class_name = own_class.name.clone();
            let own_collection = class_name_to_collection(&own_class_name);
            let start_id = super::graph::edge_ref(
                &Value::Instance(instance.clone()),
                &own_collection,
                "shortest_path()",
            )
            .map_err(|_| {
                format!(
                    "shortest_path() requires a saved record ({} instance has no _key)",
                    own_class_name
                )
            })?;

            let target = args.get(1).cloned().ok_or_else(|| {
                "shortest_path(target, via: EdgeModel) requires a target record".to_string()
            })?;

            // Options: via: (required), direction: (default "any").
            let mut via: Option<Value> = None;
            let mut direction = super::graph::TraversalDirection::Any;
            if let Some(opts) = args.get(2) {
                let hash = match opts {
                    Value::Hash(h) => h.clone(),
                    other => {
                        return Err(format!(
                            "shortest_path() options must be a hash, got {}",
                            other.type_name()
                        ))
                    }
                };
                for (k, v) in hash.borrow().iter() {
                    let key = match k {
                        HashKey::String(s) => s.to_string(),
                        _ => continue,
                    };
                    match key.as_str() {
                        "via" => via = Some(v.clone()),
                        "direction" => {
                            let dir = match v {
                                Value::String(s) => s.to_string(),
                                Value::Symbol(s) => s.to_string(),
                                other => {
                                    return Err(format!(
                                        "shortest_path() direction must be a string, got {}",
                                        other.type_name()
                                    ))
                                }
                            };
                            direction = super::graph::TraversalDirection::parse(&dir)?;
                        }
                        other => {
                            return Err(format!(
                                "shortest_path() unknown option '{}': expected via: or \
                                     direction:",
                                other
                            ))
                        }
                    }
                }
            }
            let via = via.ok_or_else(|| {
                "shortest_path() requires via: an edge model, e.g. \
                     shortest_path(other, via: Follow)"
                    .to_string()
            })?;

            let (edge_collection, edge_spec) = match &via {
                Value::Class(c) => {
                    let name = c.name.to_string();
                    let spec = super::registry::get_edge_spec(&name)
                        .ok_or_else(|| format!("{} has no `edge` declaration", name))?;
                    (class_name_to_collection(&name), Some(spec))
                }
                Value::String(s) => (s.to_string(), None),
                other => {
                    return Err(format!(
                        "shortest_path() via: expects an edge model class or collection \
                             name, got {}",
                        other.type_name()
                    ))
                }
            };
            super::graph::validate_collection_ident(&edge_collection, "shortest_path")?;

            // Coerce the target to a full "coll/key" id. Bare keys need a
            // declared edge spec to know the collection; walking OUT ends
            // on to_collection, IN on from_collection, ANY defaults to
            // the receiver's own collection.
            let end_expected = match (&edge_spec, direction) {
                (Some(es), super::graph::TraversalDirection::Out) => es.to_collection.clone(),
                (Some(es), super::graph::TraversalDirection::In) => es.from_collection.clone(),
                _ => own_collection.clone(),
            };
            let end_id = super::graph::any_vertex_ref(&target, &end_expected, "shortest_path()")?;

            let (query, binds) =
                super::graph::shortest_path_query(&edge_collection, direction, &start_id, &end_id);
            super::crud::exec_auto_collection_as_instances_with_binds(
                query,
                binds,
                &edge_collection,
                &own_class,
            )
        })),
    );
}

/// The record's `translated_fields`, with each pending translation of
/// `fields` (`_pending_translations.{field}.{locale}`) written under the
/// locale it was assigned in.
fn merged_translations(
    inst: &Instance,
    fields: &[String],
) -> serde_json::Map<String, serde_json::Value> {
    let mut translated = match inst.get("translated_fields").map(|tf| value_to_json(&tf)) {
        Some(Ok(serde_json::Value::Object(obj))) => obj,
        _ => serde_json::Map::new(),
    };
    let pending = match inst.get("_pending_translations").map(|p| value_to_json(&p)) {
        Some(Ok(serde_json::Value::Object(obj))) => obj,
        _ => return translated,
    };
    for field_name in fields {
        let Some(serde_json::Value::Object(pending_by_locale)) = pending.get(field_name) else {
            continue;
        };
        let field_obj = translated
            .entry(field_name.clone())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if !field_obj.is_object() {
            *field_obj = serde_json::Value::Object(serde_json::Map::new());
        }
        if let serde_json::Value::Object(locale_obj) = field_obj {
            for (locale, value) in pending_by_locale {
                locale_obj.insert(locale.clone(), value.clone());
            }
        }
    }
    translated
}

/// Fold the instance's `_pending_translations` into its `translated_fields`,
/// as `save` / `update` do before writing — for `Model.create`, which writes
/// its attributes hash rather than the instance. Returns the merged
/// `translated_fields`; `None` when nothing was staged.
pub(super) fn fold_pending_translations(
    instance: &Rc<RefCell<Instance>>,
) -> Option<serde_json::Value> {
    let class_name = instance.borrow().class.name.clone();
    let names = get_translated_fields(&class_name);
    if names.is_empty() || instance.borrow().get("_pending_translations").is_none() {
        return None;
    }
    let merged = serde_json::Value::Object(merged_translations(&instance.borrow(), &names));
    let mut inst = instance.borrow_mut();
    inst.fields
        .insert("translated_fields".into(), json_to_value(&merged));
    inst.fields.remove("_pending_translations");
    Some(merged)
}

/// What a model update did.
enum Persisted {
    Written(serde_json::Value),
    /// `optimistic_lock`: the record changed since it was read.
    Stale,
}

/// Update a persisted record with the fields it changed since it was loaded
/// (and the ones `update` / `save` was given): a plain merge, or — on an
/// `optimistic_lock` model — the compare-and-swap on the `lock_version` the
/// instance holds, which it then advances. A record that changed nothing is
/// not written.
fn write_update(
    class_name: &str,
    collection: &str,
    key: &str,
    instance: &Rc<RefCell<Instance>>,
    mut map: serde_json::Map<String, serde_json::Value>,
    given: &[String],
) -> Result<Persisted, String> {
    if narrow_to_changes(instance, &mut map, given) && map.is_empty() {
        return Ok(Persisted::Written(serde_json::Value::Null));
    }
    if !super::registry::is_optimistic_lock(class_name) {
        return exec_update_row(collection, key, serde_json::Value::Object(map), true)
            .map(Persisted::Written);
    }
    let expected = lock_version_value(instance.borrow().fields.get("lock_version"));
    match super::crud::exec_update_locked(
        collection,
        key,
        serde_json::Value::Object(map),
        expected,
    )? {
        super::crud::LockedWrite::Written(result) => {
            instance
                .borrow_mut()
                .set("lock_version", Value::Int(expected + 1));
            Ok(Persisted::Written(result))
        }
        super::crud::LockedWrite::Stale => Ok(Persisted::Stale),
    }
}

/// The attribute names `update(hash)` / `save(hash)` was given, past
/// mass-assignment filtering.
fn given_keys(class_name: &str, args: &[Value]) -> Vec<String> {
    let Some(hash @ Value::Hash(_)) = args.get(1) else {
        return Vec::new();
    };
    match filter_mass_assign(class_name, hash) {
        Value::Hash(pairs) => pairs
            .borrow()
            .keys()
            .filter_map(|key| match key {
                HashKey::String(name) if !name.starts_with('_') => Some(name.to_string()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Keep in `map` only the fields that changed since the record was loaded,
/// its lists and hashes, and the ones `update` / `save` was given; a field
/// removed since is sent as nil. Writing it whole put back every field it read: a request saving one
/// field undid what another had saved in between to the others (and, after a
/// read replica, the primary's newer values). Both engines merge what they
/// are sent (SoliDB's document PUT, the SQL row update). Whether it narrowed:
/// a record with no baseline (never loaded) is written whole, as before.
fn narrow_to_changes(
    instance: &Rc<RefCell<Instance>>,
    map: &mut serde_json::Map<String, serde_json::Value>,
    given: &[String],
) -> bool {
    let inst = instance.borrow();
    if inst.fields.loaded().is_none() {
        return false;
    }
    let changed: std::collections::HashSet<String> = super::dirty::compute_changes(&inst)
        .into_iter()
        .map(|(name, _, _)| name.to_string())
        .collect();
    // A list or a hash shares its storage with the baseline: changed in
    // place (`post.tags.push("x")`), it is no change to dirty tracking, and
    // was written only because every field was. It still is.
    let containers: std::collections::HashSet<String> = inst
        .fields
        .iter()
        .filter(|(_, value)| matches!(value, Value::Array(_) | Value::Hash(_)))
        .map(|(name, _)| name.to_string())
        .collect();
    map.retain(|name, _| {
        changed.contains(name) || containers.contains(name) || given.iter().any(|g| g == name)
    });
    for name in changed.into_iter().filter(|name| !name.starts_with('_')) {
        map.entry(name).or_insert(serde_json::Value::Null);
    }
    true
}

/// A `lock_version` as a record or a form carries it: an Int, or its digits
/// (a hidden form field); nothing is version 0.
pub(super) fn lock_version_value(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Int(n)) => *n,
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// The record and the field name of `record.<method>(field, …)`, the field
/// being one the model declared with `translate`.
fn translated_receiver(
    args: &[Value],
    method: &str,
) -> Result<(Rc<RefCell<crate::interpreter::value::Instance>>, String), String> {
    let Value::Instance(instance) = &args[0] else {
        return Err("Expected instance".to_string());
    };
    let field = match args.get(1) {
        Some(Value::String(s)) | Some(Value::Symbol(s)) => s.to_string(),
        other => {
            return Err(format!(
                "{method}() expects a field name first, got {}",
                other.map_or_else(|| "nothing".to_string(), |v| v.type_name())
            ))
        }
    };
    let class_name = instance.borrow().class.name.clone();
    if !super::is_translated_field(&class_name, &field) {
        return Err(format!(
            "{method}(): \"{field}\" is not a translated field of {class_name} \
             (declare it with translate \"{field}\")"
        ));
    }
    Ok((instance.clone(), field))
}

/// `errors` (a record's `_errors`) as full sentences: each `{field,
/// message}` hash through `i18n::helpers::full_message`, a bare String
/// error as it is. `class_name` names the fields (`models.<model>.
/// attributes.<field>`); `None` reads them as words.
pub(crate) fn full_messages_of(class_name: &str, errors: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(entries)) = errors else {
        return Vec::new();
    };
    let model = (!class_name.is_empty()).then_some(class_name);
    entries
        .borrow()
        .iter()
        .filter_map(|entry| match entry {
            Value::Hash(hash) => {
                let hash = hash.borrow();
                let text = |key: &str| match hash.get(&HashKey::String(key.into())) {
                    Some(Value::String(s)) => s.to_string(),
                    Some(Value::Null) | None => String::new(),
                    Some(other) => other.to_string(),
                };
                Some(crate::interpreter::builtins::i18n::helpers::full_message(
                    model,
                    &text("field"),
                    &text("message"),
                ))
            }
            Value::String(message) => Some(message.to_string()),
            _ => None,
        })
        .collect()
}

/// `_errors` for a stale write of a `class_name` record: `lock_version`
/// with the `stale` message, in the current locale.
pub(super) fn stale_errors(class_name: &str) -> Value {
    let mut error = super::validation::ValidationError::coded("lock_version", "stale", Vec::new());
    error.localize(class_name);
    Value::Array(Rc::new(RefCell::new(vec![error.to_value()])))
}

/// Run a record's validations and leave their messages in `_errors`.
fn validate_instance(instance: &Rc<RefCell<Instance>>) -> Result<bool, String> {
    let (class, data, key) = {
        let inst = instance.borrow();
        let key = match inst.get("_key") {
            Some(Value::String(key)) => Some(key.to_string()),
            _ => None,
        };
        (inst.class.clone(), instance_fields_to_hash(&inst), key)
    };
    let errors =
        super::validation::run_validations(&class.name, Some(&class), &data, key.as_deref())?;
    let valid = errors.is_empty();
    let errors = if valid {
        Value::Null
    } else {
        Value::Array(Rc::new(RefCell::new(
            errors.iter().map(|e| e.to_value()).collect(),
        )))
    };
    instance.borrow_mut().set("_errors", errors);
    Ok(valid)
}
