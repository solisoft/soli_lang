//! Function call evaluation.

use crate::error::RuntimeError;
use crate::interpreter::environment::Environment;
use crate::interpreter::executor::{Interpreter, RuntimeResult};
use crate::interpreter::value::{HashKey, Instance, Value};
use crate::span::Span;

use std::cell::RefCell;
use std::rc::Rc;

/// SEC-086a: stamp `_errors = [{"message": "...callback aborted persistence"}]`
/// onto an instance when a `before_*` callback returns `false`. Mirrors the
/// validation-failure / DB-failure shape (`Array<Hash>`) that
/// `instance.update`, `Model.create`, etc. already use, so callers
/// inspecting `instance._errors` see a single uniform contract.
pub(crate) fn set_callback_aborted_error(instance: &Rc<RefCell<Instance>>, callback_kind: &str) {
    let mut entry = crate::interpreter::value::HashPairs::default();
    entry.insert(
        HashKey::String("message".into()),
        Value::String(
            format!(
                "{} callback returned false; persistence aborted",
                callback_kind
            )
            .into(),
        ),
    );
    let error_hash = Value::Hash(Rc::new(RefCell::new(entry)));
    instance.borrow_mut().set(
        "_errors",
        Value::Array(Rc::new(RefCell::new(vec![error_hash]))),
    );
}

/// SEC-086: pick the (before-events, after-events) pair the persist
/// interceptor should fire for `method_name`. `instance.save` branches on
/// whether the instance is already persisted (`has_key == true`) — new
/// records run the create chain, persisted records run the update chain.
/// All other instance mutators (`update`, `restore`, `increment`,
/// `decrement`, `touch`) run the update chain regardless. Returns
/// `None` for method names this interceptor doesn't handle.
pub(crate) fn persist_events_for(
    method_name: &str,
    has_key: bool,
) -> Option<(&'static [&'static str], &'static [&'static str])> {
    match method_name {
        "save" => {
            if has_key {
                Some((
                    &["before_save", "before_update"],
                    &["after_update", "after_save"],
                ))
            } else {
                Some((
                    &["before_save", "before_create"],
                    &["after_create", "after_save"],
                ))
            }
        }
        "update" | "restore" | "increment" | "decrement" | "touch" => Some((
            &["before_save", "before_update"],
            &["after_update", "after_save"],
        )),
        _ => None,
    }
}

/// The record the after-callbacks of a `Model.create(data)` /
/// `Model.update(id, data)` run against, or `None` when the write did not
/// land (no after-callback fires then).
///
/// `Model.create` answers with an instance whose `_errors` stays unset on
/// success. `Model.update` answers with the stored document's metadata (a
/// hash) on success, a `{"_errors": [...]}` hash when validation refused it,
/// and an `"Error: ..."` string when the write failed; its record is the
/// staged instance the before-callbacks already saw, stamped with the id and
/// the metadata the database returned. These callbacks used to wait for a
/// `{"valid": true, "record": ...}` hash neither method returns any more, so
/// they never ran.
pub(crate) fn persisted_record_for_after_callbacks(
    result: &Value,
    staged: &Rc<RefCell<Instance>>,
    updated_id: Option<&Value>,
) -> Option<Rc<RefCell<Instance>>> {
    match result {
        Value::Instance(record) => {
            let failed = record
                .borrow()
                .get("_errors")
                .is_some_and(|errors| !matches!(errors, Value::Null));
            (!failed).then(|| record.clone())
        }
        Value::Hash(stored) => {
            let stored = stored.borrow();
            if stored.contains_key(&HashKey::String("_errors".into())) {
                return None;
            }
            let mut record = staged.borrow_mut();
            if let Some(id) = updated_id {
                record.set("_key", id.clone());
                record.set("id", id.clone());
            }
            for (key, value) in stored.iter() {
                if let HashKey::String(name) = key {
                    record.set(name.clone(), value.clone());
                }
            }
            drop(record);
            Some(staged.clone())
        }
        _ => None,
    }
}

/// Method-name callbacks registered for `events` on `class_name`.
pub(crate) fn callback_names_for(class_name: &str, events: &[&str]) -> Vec<String> {
    use crate::interpreter::builtins::model::get_or_create_metadata;
    let metadata = get_or_create_metadata(class_name);
    events
        .iter()
        .flat_map(|ev| match *ev {
            "before_save" => metadata.callbacks.before_save.clone(),
            "before_create" => metadata.callbacks.before_create.clone(),
            "before_update" => metadata.callbacks.before_update.clone(),
            "after_save" => metadata.callbacks.after_save.clone(),
            "after_create" => metadata.callbacks.after_create.clone(),
            "after_update" => metadata.callbacks.after_update.clone(),
            "before_delete" => metadata.callbacks.before_delete.clone(),
            "after_delete" => metadata.callbacks.after_delete.clone(),
            _ => Vec::new(),
        })
        .collect()
}

/// Hash method names eligible for the direct `h.method(args)` dispatch in
/// `evaluate_call`. These resolve as METHODS even when the hash stores a
/// value under the same string key, as every call does; any other name (and
/// any call with a block or named arguments) resolves through
/// `hash_callee_value`, where a builtin name is still the method and any other
/// name is the key, so a stored callable is called.
fn is_direct_hash_method(name: &str) -> bool {
    matches!(
        name,
        "length"
            | "len"
            | "size"
            | "map"
            | "filter"
            | "each"
            | "get"
            | "fetch"
            | "invert"
            | "transform_values"
            | "transform_keys"
            | "select"
            | "reject"
            | "slice"
            | "except"
            | "compact"
            | "dig"
            | "to_string"
            | "to_s"
            | "to_json"
            | "keys"
            | "values"
            | "has_key"
            | "delete"
            | "merge"
            | "entries"
            | "clear"
            | "set"
            | "empty?"
            | "is_a?"
    )
}

/// String method names eligible for the direct `s.method(args)` dispatch.
/// Names outside this list go through member access so user extensions
/// (`class_eval` on String) and universal members keep their behavior.
fn is_direct_string_method(name: &str) -> bool {
    matches!(
        name,
        "length"
            | "len"
            | "size"
            | "to_s"
            | "to_string"
            | "upcase"
            | "uppercase"
            | "downcase"
            | "lowercase"
            | "trim"
            | "strip"
            | "lstrip"
            | "rstrip"
            | "reverse"
            | "empty?"
            | "contains"
            | "contains?"
            | "includes?"
            | "starts_with"
            | "starts_with?"
            | "ends_with"
            | "ends_with?"
            | "split"
            | "replace"
            | "join"
            | "slugify"
    )
}

/// Array method names eligible for the direct `arr.method(args)` dispatch —
/// the union of the mutating set, the borrowed tier, and everything
/// `call_array_method` handles. A name missing here takes the member-access
/// route (ValueMethod boxing) and still dispatches correctly, but the list is
/// not only a speed matter: see [`builtin_outranks_user_method`].
fn is_direct_array_method(name: &str) -> bool {
    matches!(
        name,
        "push"
            | "pop"
            | "clear"
            | "concat"
            | "map"
            | "filter"
            | "select"
            | "each"
            | "each_with_index"
            | "index_of"
            | "reduce"
            | "fold"
            | "find"
            | "any?"
            | "all?"
            | "sort"
            | "sort_by"
            | "reverse"
            | "uniq"
            | "intersection"
            | "union"
            | "difference"
            | "compact"
            | "compact_blank"
            | "flatten"
            | "first"
            | "last"
            | "empty?"
            | "includes?"
            | "include?"
            | "contains"
            | "contains?"
            | "sample"
            | "shuffle"
            | "take"
            | "drop"
            | "slice"
            | "zip"
            | "sum"
            | "min"
            | "max"
            | "delete"
            | "delete_at"
            | "shift"
            | "unshift"
            | "insert"
            | "rotate"
            | "reject"
            | "none?"
            | "one?"
            | "values_at"
            | "count"
            | "get"
            | "dig"
            | "pluck"
            | "pick"
            | "length"
            | "len"
            | "size"
            | "to_string"
            | "to_s"
            | "to_json"
            | "join"
            | "all"
            | "includes"
            | "order"
            | "reorder"
            | "is_a?"
    )
}

/// Whether `receiver.name(args)` — parentheses, positional arguments only,
/// no block — runs the builtin even when `define_method` gave the receiver's
/// primitive type a method of the same name.
///
/// That is what `evaluate_call`'s direct dispatch does: a Hash, Array or
/// String receiver with a name in its direct list goes straight to the
/// builtin, before member access (where user methods are consulted first) is
/// ever reached. Every other paren call — another receiver type, a name off
/// the list, a block or a named argument — resolves through member access, so
/// the user method wins. The VM's `CallMethod`/`CallMethodById` ask this same
/// question, so the two engines cannot disagree about which one runs.
pub(crate) fn builtin_outranks_user_method(receiver: &Value, name: &str) -> bool {
    match receiver {
        Value::Hash(_) => is_direct_hash_method(name),
        Value::Array(_) => is_direct_array_method(name),
        Value::String(_) => is_direct_string_method(name),
        _ => false,
    }
}

impl Interpreter {
    /// The arguments of `str`, `print`, `puts` and `println`, as text.
    fn native_text_args(
        &mut self,
        native: &crate::interpreter::value::NativeFunction,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Vec<Value>> {
        if native.vm_special != crate::interpreter::value::NativeSpecial::Text
            || !arguments.iter().any(Value::has_user_to_s)
        {
            return Ok(arguments);
        }
        self.items_as_text(&arguments, span)
    }

    /// `receiver.name` called with no arguments, through the model hooks.
    pub(crate) fn call_member(
        &mut self,
        receiver: Value,
        name: &str,
        span: Span,
    ) -> RuntimeResult<Value> {
        if let Some(result) = self.run_model_call_hooks(&receiver, name, &[], span)? {
            return Ok(result);
        }
        let member = self.evaluate_member_on_value(receiver, name, span)?;
        // A field's value, or a method already called by the read.
        if !member.is_callable() {
            return Ok(member);
        }
        self.call_value(member, Vec::new(), span)
    }

    /// Intercept `SomeModel.create(data)` / `SomeModel.update(id, data)` when
    /// the model has before_save / before_create / before_update callbacks
    /// registered via `before_save("normalize_email")` etc. Builds a temp
    /// instance from the data hash, invokes each callback with `this` bound
    /// to it, extracts the modified fields back to the hash, then delegates
    /// to the underlying native function with the transformed data.
    ///
    /// Returns Ok(None) if this call is not a model create/update needing
    /// callbacks — the caller falls through to the normal dispatch.
    /// The callback interceptors and state-machine dispatch a call on a model
    /// receiver goes through before the regular member route. `None` when none
    /// of them claims the call.
    fn run_model_interceptors(
        &mut self,
        obj_val: &Value,
        name: &str,
        arguments: &[Value],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        if let Some(result) = self.try_run_model_before_save(obj_val, name, arguments, span)? {
            return Ok(Some(result));
        }
        if let Some(result) = self.try_run_model_class_delete(obj_val, name, arguments, span)? {
            return Ok(Some(result));
        }
        if let Some(result) = self.try_run_model_delete_callbacks(obj_val, name, arguments, span)? {
            return Ok(Some(result));
        }
        if let Some(result) =
            self.try_run_model_persist_callbacks(obj_val, name, arguments, span)?
        {
            return Ok(Some(result));
        }
        // State machine event call: `order.pay()`, `order.pay!()`,
        // `order.can_pay?()`, `order.paid?()`. Only fires for empty-arg
        // calls on a model instance whose class has a machine and whose
        // method name maps to an event/predicate (user methods win).
        if arguments.is_empty() {
            if let Value::Instance(inst) = obj_val {
                return self.sm_dispatch_on_instance(inst, name, span);
            }
        }
        Ok(None)
    }

    /// The model hooks a method call on `obj_val` goes through before the
    /// regular member route: the callback interceptors, or the spy when a
    /// test spies on the method; nothing when a test stubbed it (the stub
    /// answers from its Mock instead of running the real persistence).
    ///
    /// Shared by `record.save()` and the paren-less `record.save`, which used
    /// to bypass every lifecycle callback — a bare `record.delete` deleted
    /// through a `before_delete` veto.
    pub(crate) fn run_model_call_hooks(
        &mut self,
        obj_val: &Value,
        name: &str,
        arguments: &[Value],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        match model_stub_for_call(obj_val, name) {
            Some((_, false)) => Ok(None),
            Some((mock, true)) => self.call_model_spy(obj_val, &mock, name, arguments, span),
            // `def delete(force)` on the model: the call is the override's, and
            // the callbacks run if it calls `super.delete()`.
            None if overrides_model_native(obj_val, name) => Ok(None),
            None => self.run_model_interceptors(obj_val, name, arguments, span),
        }
    }

    /// What a callback interceptor calls once its `before_*` callbacks pass:
    /// the member `name` of `instance` — the `Model` native itself when the
    /// model overrides it, which only happens under `super.name()`, since the
    /// interceptors otherwise leave an overridden method alone. Through the
    /// member route the override would answer, and call itself again.
    fn model_persistence_callee(
        &mut self,
        instance: &Rc<RefCell<Instance>>,
        name: &str,
        span: Span,
    ) -> RuntimeResult<Value> {
        let native = {
            let inst = instance.borrow();
            if inst.class.user_method_overrides_native(name) {
                inst.class
                    .find_native_method(name)
                    .map(|native| (inst.class.name.clone(), native))
            } else {
                None
            }
        };
        match native {
            Some((class_name, native)) => Ok(
                crate::interpreter::executor::access::member::bind_native_method_to_instance(
                    instance,
                    &class_name,
                    name,
                    &native,
                ),
            ),
            None => self.evaluate_member_on_value(Value::Instance(instance.clone()), name, span),
        }
    }

    /// A spied model method: record the call on `mock`, then run the real one
    /// — through the callback interceptors when they claim it, so a spy on
    /// `save` still runs `before_save`. Each argument is evaluated once: the
    /// interceptors read the values back through variables bound in a scope of
    /// their own. `None` for named or block arguments, which the member route's
    /// spy wrapper handles.
    fn call_model_spy(
        &mut self,
        obj_val: &Value,
        mock: &Value,
        name: &str,
        arguments: &[Value],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        let values = arguments.to_vec();
        crate::interpreter::builtins::mock::record_call(mock, name, &values);

        let intercepted = if overrides_model_native(obj_val, name) {
            None
        } else {
            self.run_model_interceptors(obj_val, name, &values, span)?
        };
        if let Some(result) = intercepted {
            return Ok(Some(result));
        }

        let original = crate::interpreter::builtins::mock::with_stubs_bypassed(|| {
            self.evaluate_member_on_value(obj_val.clone(), name, span)
        })?;
        self.call_value(original, values, span).map(Some)
    }

    fn try_run_model_before_save(
        &mut self,
        obj_val: &Value,
        method_name: &str,
        arguments: &[Value],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        use crate::interpreter::builtins::model::get_or_create_metadata;

        if !matches!(method_name, "create" | "update") {
            return Ok(None);
        }

        let class = match obj_val {
            Value::Class(c) if c.is_model_subclass() => c.clone(),
            _ => return Ok(None),
        };

        let metadata = get_or_create_metadata(&class.name);
        let callback_names: Vec<String> = if method_name == "create" {
            metadata
                .callbacks
                .before_save
                .iter()
                .chain(metadata.callbacks.before_create.iter())
                .cloned()
                .collect()
        } else {
            metadata
                .callbacks
                .before_save
                .iter()
                .chain(metadata.callbacks.before_update.iter())
                .cloned()
                .collect()
        };
        // Intercept when EITHER the before or the after set is non-empty.
        //
        // Gating on before-callbacks alone silently skipped an `after_create`-
        // only model's callback here, while the VM path (which gates on either)
        // ran it — so the same model behaved differently under `--dev` and in
        // production. The after-callback block further down already handles
        // this case; it was just never reached.
        let after_events_gate: &[&str] = if method_name == "create" {
            &["after_create", "after_save"]
        } else {
            &["after_update", "after_save"]
        };
        if callback_names.is_empty()
            && callback_names_for(&class.name, after_events_gate).is_empty()
        {
            return Ok(None);
        }

        let mut arg_values = arguments.to_vec();

        // For `create(data)` the data is args[0]; for `update(id, data)` it's args[1].
        let data_index = if method_name == "create" { 0 } else { 1 };
        let Some(original_data) = arg_values.get(data_index).cloned() else {
            return Ok(None);
        };
        let data_hash = match &original_data {
            Value::Hash(h) => h.clone(),
            _ => return Ok(None),
        };

        // Build a temp Instance populated with the data-hash's fields so the
        // callback methods can read/write via `this.email = ...`.
        let mut instance = Instance::new(class.clone());
        for (k, v) in data_hash.borrow().iter() {
            if let HashKey::String(name) = k {
                instance.set(name.clone().to_string(), v.clone());
            }
        }
        let inst_rc = Rc::new(RefCell::new(instance));

        // SEC-086a: a `before_*` callback that returns `false` vetoes the
        // operation. Subsequent callbacks don't run, the native isn't
        // dispatched, and we hand back a Model.create-shaped instance with
        // `_errors` populated so callers see a uniform "persistence
        // failed" contract (same shape as a validation failure).
        if !self.run_model_callbacks(&class, &inst_rc, &callback_names, span)? {
            let kind = if method_name == "create" {
                "before_create / before_save"
            } else {
                "before_update / before_save"
            };
            set_callback_aborted_error(&inst_rc, kind);
            return Ok(Some(Value::Instance(inst_rc)));
        }

        // Copy the instance's fields back into a new hash — preserving any
        // extra fields callbacks added, and picking up the mutations.
        let inst_ref = inst_rc.borrow();
        let mut new_pairs = crate::interpreter::value::HashPairs::default();
        for (k, v) in &inst_ref.fields {
            new_pairs.insert(HashKey::String(k.clone()), v.clone());
        }
        drop(inst_ref);
        arg_values[data_index] = Value::Hash(Rc::new(RefCell::new(new_pairs)));

        // Dispatch to the class's native static method (Model.create / Model.update)
        // with the transformed data. Resolve the member on the already-evaluated
        // class so the native fn closure gets the class as `args[0]` like the
        // normal path — without re-evaluating the receiver expression.
        let callee_val =
            self.evaluate_member_on_value(Value::Class(class.clone()), method_name, span)?;
        let updated_id = (method_name == "update").then(|| arg_values[0].clone());
        let result = self.call_value(callee_val, arg_values, span)?;

        // Run after_create / after_update, then after_save, with `this` bound
        // to the persisted record. Only a write that landed fires them.
        let after_events: &[&str] = if method_name == "create" {
            &["after_create", "after_save"]
        } else {
            &["after_update", "after_save"]
        };
        let after_names = callback_names_for(&class.name, after_events);
        if !after_names.is_empty() {
            if let Some(record) =
                persisted_record_for_after_callbacks(&result, &inst_rc, updated_id.as_ref())
            {
                self.run_model_callbacks(&class, &record, &after_names, span)?;
            }
        }

        Ok(Some(result))
    }

    /// Intercept `record.delete()` for model instances so before_delete /
    /// after_delete callbacks can execute with access to the current
    /// interpreter. Native methods cannot invoke user-defined Soli methods on
    /// their own because they only receive evaluated values.
    pub(crate) fn try_run_model_delete_callbacks(
        &mut self,
        obj_val: &Value,
        method_name: &str,
        arguments: &[Value],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        use crate::interpreter::builtins::model::get_or_create_metadata;

        if method_name != "delete" {
            return Ok(None);
        }
        if !arguments.is_empty() {
            return Ok(None);
        }

        let instance = match obj_val {
            Value::Instance(inst) if inst.borrow().class.is_model_subclass() => inst.clone(),
            _ => return Ok(None),
        };
        let class = instance.borrow().class.clone();
        let metadata = get_or_create_metadata(&class.name);
        let before_names = metadata.callbacks.before_delete.clone();
        let after_names = metadata.callbacks.after_delete.clone();

        let has_dependents = super::cascade::class_declares_dependents(&class.name);
        let has_attachments =
            !crate::interpreter::builtins::model::get_uploaders(&class.name).is_empty();

        if before_names.is_empty() && after_names.is_empty() && !has_dependents && !has_attachments
        {
            return Ok(None);
        }

        // Cycle guard for `dependent:` cascades: a document already being
        // deleted higher up the chain is treated as handled.
        let mut _cascade_guard = None;
        if has_dependents {
            let (collection, key) = {
                let inst_ref = instance.borrow();
                let collection = crate::interpreter::builtins::model::class_name_to_collection(
                    &inst_ref.class.name,
                );
                let key = match inst_ref.get("_key") {
                    Some(Value::String(s)) => Some(s.to_string()),
                    _ => None,
                };
                (collection, key)
            };
            if let Some(key) = key {
                match super::cascade::enter_cascade(&collection, &key) {
                    Some(guard) => _cascade_guard = Some(guard),
                    None => return Ok(Some(Value::Bool(true))),
                }
            }
        }

        // SEC-086a: a `before_delete` callback returning `false` vetoes
        // the deletion. Skip the native call, the cascades, and the
        // after-callbacks; the instance keeps its DB-side state. Surface
        // `_errors` and return `Bool(false)` so callers can branch.
        if !self.run_model_callbacks(&class, &instance, &before_names, span)? {
            set_callback_aborted_error(&instance, "before_delete");
            return Ok(Some(Value::Bool(false)));
        }

        // `dependent:` cascades run on hard deletes only, after the veto
        // and before the owner row is removed (Rails ordering). A
        // soft-deleting owner keeps its children.
        if has_dependents && !crate::interpreter::builtins::model::is_soft_delete(&class.name) {
            self.run_dependent_cascades(&instance, span)?;
        }

        if has_attachments {
            let helper = self.environment.borrow().get("detach_all_uploads");
            if let Some(helper) = helper {
                let _ = self.call_value(helper, vec![Value::Instance(instance.clone())], span)?;
            }
        }

        let callee_val = self.model_persistence_callee(&instance, method_name, span)?;
        let result = self.call_value(callee_val, Vec::new(), span)?;

        let failed = matches!(&result, Value::String(s) if s.starts_with("Error:"))
            || matches!(&result, Value::Bool(false));
        if !failed {
            self.run_model_callbacks(&class, &instance, &after_names, span)?;
        }

        Ok(Some(result))
    }

    /// Intercept the class form `Model.delete(id)` when the class declares
    /// `dependent:` relations: load the document and route through the full
    /// instance-delete flow so cascades (and, as a documented side effect,
    /// delete callbacks) run. Classes without dependents keep the plain
    /// native behavior.
    fn try_run_model_class_delete(
        &mut self,
        obj_val: &Value,
        method_name: &str,
        arguments: &[Value],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        use crate::interpreter::builtins::model::{
            class_name_to_collection, crud, get_model_class,
        };

        if method_name != "delete" || arguments.len() != 1 {
            return Ok(None);
        }
        let class = match obj_val {
            Value::Class(c) if c.is_model_subclass() => c.clone(),
            _ => return Ok(None),
        };
        let has_dependents = super::cascade::class_declares_dependents(&class.name);
        let has_attachments =
            !crate::interpreter::builtins::model::get_uploaders(&class.name).is_empty();
        if !has_dependents && !has_attachments {
            return Ok(None);
        }
        let id = match &arguments[0] {
            Value::String(s) => s.to_string(),
            other => {
                return Err(RuntimeError::new(
                    format!(
                        "Model.delete() expects string id, got {}",
                        other.type_name()
                    ),
                    span,
                ))
            }
        };

        let collection = class_name_to_collection(&class.name);
        let doc = match crud::exec_get(&collection, &id) {
            Ok(doc) => doc,
            // As the native answers: in band when the row is not there, a
            // raise for any other refusal (it was a truthy string for a
            // database that did not answer, and the action went on).
            Err(e) => {
                return crate::interpreter::builtins::model::in_band_if_no_row(e)
                    .map(Some)
                    .map_err(|message| RuntimeError::General { message, span })
            }
        };
        // STI: a subclass deletes rows of its own hierarchy only, as the
        // native answers — the shared collection's other rows are not its.
        if !crate::interpreter::builtins::model::core::sti_row_matches(&class.name, &doc) {
            return Ok(Some(Value::String(
                format!("Error: {} with id '{}' not found", class.name, id).into(),
            )));
        }
        let model_class = get_model_class(&class.name).unwrap_or(class);
        let instance_value = crud::json_doc_to_instance(&model_class, &doc);
        let result = self.delete_model_instance(&instance_value, span)?;
        Ok(Some(result))
    }

    /// SEC-086: intercept persistence-side instance mutators on Model
    /// instances so user-defined `before_*` / `after_*` callbacks fire
    /// the same way they do for `Model.create` / `Model.update` at the
    /// class level. Covers `instance.update`, `instance.save`,
    /// `instance.restore`, `instance.increment`, `instance.decrement`,
    /// and `instance.touch`. `instance.delete` keeps its dedicated
    /// `try_run_model_delete_callbacks` interceptor (above).
    ///
    /// Per-method callback set (Rails-style: `_save` callbacks fire on
    /// every persistence path, plus the matching specific event):
    ///
    /// - `update(attrs)` / `restore()` / `increment(...)` / `decrement(...)`
    ///   / `touch()` → before_save → before_update → DB write →
    ///   after_update → after_save.
    /// - `save([attrs])` branches on whether the instance has a `_key`
    ///   field: persisted instances run the update chain; brand-new
    ///   instances run the create chain (before_save → before_create →
    ///   DB write → after_create → after_save).
    ///
    /// Falls through to default dispatch (returns Ok(None)) when:
    /// - The callee shape doesn't match (not a Member access).
    /// - The method name isn't one of the six mutators above.
    /// - The receiver isn't a Model-subclass instance.
    /// - No callbacks are registered for any of the matched events
    ///   (cheap path — keeps the existing native dispatch fast).
    /// - Any argument is non-positional (named args / blocks fall
    ///   through to the regular dispatcher).
    pub(crate) fn try_run_model_persist_callbacks(
        &mut self,
        obj_val: &Value,
        method_name: &str,
        arguments: &[Value],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        use crate::interpreter::builtins::model::get_or_create_metadata;

        if !matches!(
            method_name,
            "update" | "save" | "restore" | "increment" | "decrement" | "touch"
        ) {
            return Ok(None);
        }
        let instance = match obj_val {
            Value::Instance(inst) if inst.borrow().class.is_model_subclass() => inst.clone(),
            _ => return Ok(None),
        };
        let class = instance.borrow().class.clone();
        let metadata = get_or_create_metadata(&class.name);

        // For `save()`, the create-vs-update branch is decided at runtime
        // by the presence of `_key` on the instance — match the native
        // method's logic. Other mutators always run the update chain.
        let has_key = matches!(instance.borrow().get("_key"), Some(Value::String(_)));
        let (before_events, after_events) = match persist_events_for(method_name, has_key) {
            Some(pair) => pair,
            None => return Ok(None),
        };

        let collect_names = |evs: &[&str]| -> Vec<String> {
            evs.iter()
                .flat_map(|ev| match *ev {
                    "before_save" => metadata.callbacks.before_save.clone(),
                    "before_create" => metadata.callbacks.before_create.clone(),
                    "before_update" => metadata.callbacks.before_update.clone(),
                    "after_save" => metadata.callbacks.after_save.clone(),
                    "after_create" => metadata.callbacks.after_create.clone(),
                    "after_update" => metadata.callbacks.after_update.clone(),
                    _ => Vec::new(),
                })
                .collect()
        };
        let before_names = collect_names(before_events);
        let after_names = collect_names(after_events);

        // No callbacks registered for any matched event → fall through so
        // the native method runs at the usual cost.
        if before_names.is_empty() && after_names.is_empty() {
            return Ok(None);
        }

        // SEC-086a: a `before_*` callback returning `false` vetoes the
        // persistence. The native (which is what triggers `exec_update` /
        // `exec_insert`) does NOT run; the instance keeps its DB-side
        // state, picks up `_errors`, and we surface `Bool(false)` —
        // matching the existing failure signal used by
        // `instance.save` / `update` / `restore`.
        if !self.run_model_callbacks(&class, &instance, &before_names, span)? {
            let kind = if before_events.contains(&"before_create") {
                "before_create / before_save"
            } else {
                "before_update / before_save"
            };
            set_callback_aborted_error(&instance, kind);
            return Ok(Some(Value::Bool(false)));
        }

        // Dispatch the native method on the receiver with the arguments.
        let callee_val = self.model_persistence_callee(&instance, method_name, span)?;
        let result = self.call_value(callee_val, arguments.to_vec(), span)?;

        // Native methods that report failure return `Bool(false)` (update,
        // save, restore on validation/DB error). `increment`/`decrement`/
        // `touch` either return the instance on success or propagate Err.
        // After-callbacks run only on success — Bool(false) suppresses them.
        let failed = matches!(&result, Value::Bool(false));
        if !failed {
            self.run_model_callbacks(&class, &instance, &after_names, span)?;
        }

        Ok(Some(result))
    }

    /// Run a list of model callbacks, by method name, with
    /// `this` bound to `instance`. SEC-086a: returns `Ok(false)` as soon
    /// as any callback returns `Value::Bool(false)`, signalling an abort.
    /// Subsequent callbacks in the chain are NOT run on abort — the first
    /// `false` is the veto. Returns `Ok(true)` if every callback either
    /// ran cleanly or returned a non-`Bool(false)` value (the historical
    /// "discard return value" behaviour for non-veto cases).
    fn run_model_callbacks(
        &mut self,
        class: &Rc<crate::interpreter::value::Class>,
        instance: &Rc<RefCell<Instance>>,
        callback_names: &[String],
        span: Span,
    ) -> RuntimeResult<bool> {
        for cb_name in callback_names {
            let Some(method) = class.find_method(cb_name) else {
                continue;
            };
            let mut bound_env = Environment::for_call(method.closure.clone());
            bound_env.define("this".to_string(), Value::Instance(instance.clone()));
            let bound_method = crate::interpreter::value::Function {
                name: method.name.clone(),
                params: method.params.clone(),
                body: method.body.clone(),
                closure: Rc::new(RefCell::new(bound_env)),
                is_method: true,
                span: method.span,
                source_path: method.source_path.clone(),
                defining_superclass: None,
                return_type: method.return_type.clone(),
                cached_env: RefCell::new(None),
                jit_cache: RefCell::new(None),
                jit_closure: RefCell::new(None),
                binds_this: false,
                kernel: None,
                defined_at: method.defined_at,
            };
            let result =
                self.call_value(Value::Function(Rc::new(bound_method)), Vec::new(), span)?;
            if matches!(result, Value::Bool(false)) {
                return Ok(false);
            }
        }

        Ok(true)
    }

    // ----- State machine DSL -------------------------------------------------

    /// Map a zero-arg method name on a model instance to a state machine
    /// event / predicate and run it. Returns `Ok(None)` when the class has no
    /// machine, a real user method shadows the name, or the name matches no
    /// event/predicate (so normal dispatch proceeds).
    pub(crate) fn sm_dispatch_on_instance(
        &mut self,
        inst: &Rc<RefCell<Instance>>,
        name: &str,
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        use crate::interpreter::builtins::model::state_machine as sm;

        let class = inst.borrow().class.clone();
        if !class.is_model_subclass() {
            return Ok(None);
        }
        let machines = sm::machines_for(&class.name);
        if machines.is_empty() {
            return Ok(None);
        }
        // A real user-defined method of the same name always wins.
        if class.find_method(name).is_some() {
            return Ok(None);
        }

        for machine in &machines {
            if let Some(stem) = name.strip_suffix('?') {
                // can_<event>?
                if let Some(event) = stem.strip_prefix("can_") {
                    if machine.event(event).is_some() {
                        let ok = self.sm_can(inst, machine, event, span)?;
                        return Ok(Some(Value::Bool(ok)));
                    }
                }
                // <state>? predicate
                if let Some(tag) = machine.states.iter().find(|t| sm::snake_case(t) == stem) {
                    let current = machine.current_tag(inst);
                    return Ok(Some(Value::Bool(current.as_deref() == Some(tag.as_str()))));
                }
            }
            // Event mutator: `pay` (in-memory) or `pay!` (also persists).
            let (event_name, persist) = match name.strip_suffix('!') {
                Some(stem) => (stem, true),
                None => (name, false),
            };
            if machine.event(event_name).is_some() {
                let result = self.sm_fire_event(inst, machine, event_name, persist, span)?;
                return Ok(Some(result));
            }
        }
        Ok(None)
    }

    /// `can_<event>?` — legal from the current state and the guard (if any) passes.
    fn sm_can(
        &mut self,
        inst: &Rc<RefCell<Instance>>,
        machine: &crate::interpreter::builtins::model::state_machine::StateMachineDef,
        event: &str,
        span: Span,
    ) -> RuntimeResult<bool> {
        use crate::interpreter::builtins::model::state_machine as sm;
        let Some(current) = machine.current_tag(inst) else {
            return Ok(false);
        };
        if machine.target_for(event, &current).is_none() {
            return Ok(false);
        }
        let class_name = inst.borrow().class.name.clone();
        if let Some(guard) = sm::lookup_guard(&class_name, event) {
            let v = self.run_sm_closure(inst, &guard, span)?;
            return Ok(!matches!(v, Value::Bool(false) | Value::Null));
        }
        Ok(true)
    }

    /// Fire `event`: check legality + guard, run before hooks, set the new
    /// state, optionally persist, run after hooks. Raises on illegal transition,
    /// guard failure, or a `before_transition` veto.
    fn sm_fire_event(
        &mut self,
        inst: &Rc<RefCell<Instance>>,
        machine: &crate::interpreter::builtins::model::state_machine::StateMachineDef,
        event: &str,
        persist: bool,
        span: Span,
    ) -> RuntimeResult<Value> {
        use crate::interpreter::builtins::model::state_machine as sm;

        let class_name = inst.borrow().class.name.clone();
        let current = machine
            .current_tag(inst)
            .ok_or_else(|| RuntimeError::General {
                message: format!(
                    "{}: state field '{}' is unset and the machine has no initial state",
                    class_name, machine.field
                ),
                span,
            })?;
        let to_tag = match machine.target_for(event, &current) {
            Some(t) => t.to_string(),
            None => {
                return Err(RuntimeError::General {
                    message: format!(
                        "{}: cannot '{}' from state '{}'",
                        class_name, event, current
                    ),
                    span,
                })
            }
        };

        if let Some(guard) = sm::lookup_guard(&class_name, event) {
            let v = self.run_sm_closure(inst, &guard, span)?;
            if matches!(v, Value::Bool(false) | Value::Null) {
                return Err(RuntimeError::General {
                    message: format!("{}: guard for '{}' failed", class_name, event),
                    span,
                });
            }
        }

        for hook in sm::lookup_before(&class_name, &to_tag) {
            let r = self.run_sm_closure(inst, &hook, span)?;
            if matches!(r, Value::Bool(false)) {
                return Err(RuntimeError::General {
                    message: format!(
                        "{}: before_transition to '{}' vetoed '{}'",
                        class_name, to_tag, event
                    ),
                    span,
                });
            }
        }

        let new_value =
            sm::build_state_value(&class_name, &machine.field, &to_tag).ok_or_else(|| {
                RuntimeError::General {
                    message: format!(
                        "{}: state_machine field '{}' is not declared with enum_field",
                        class_name, machine.field
                    ),
                    span,
                }
            })?;
        inst.borrow_mut().set(machine.field.clone(), new_value);

        if persist {
            // `record.save()`: its callbacks run.
            self.call_member(Value::Instance(inst.clone()), "save", span)?;
        }

        for hook in sm::lookup_after(&class_name, &to_tag) {
            self.run_sm_closure(inst, &hook, span)?;
        }

        Ok(Value::Bool(true))
    }

    /// Invoke a guard/before/after closure with `this`/`self` bound to the
    /// instance (the same binding `run_model_callbacks` uses).
    pub(crate) fn run_sm_closure(
        &mut self,
        inst: &Rc<RefCell<Instance>>,
        closure: &Value,
        span: Span,
    ) -> RuntimeResult<Value> {
        let closure = match closure {
            Value::Function(f) => f,
            Value::VmClosure(vm_closure) => {
                let mut vm = crate::vm::Vm::new();
                if let Some(globals) = self.vm_globals.clone() {
                    vm.globals = (*globals).clone().into();
                } else if let Some(worker_globals) =
                    crate::template::vm_template::copy_worker_globals()
                {
                    vm.globals = worker_globals.into();
                } else {
                    for (name, value) in self.global_env().borrow().get_all_bindings() {
                        vm.globals.insert(name, value);
                    }
                }
                return vm.run_sm_vm_closure(vm_closure.clone(), inst.clone());
            }
            other => {
                return Err(RuntimeError::type_error(
                    format!(
                        "state machine closure must be a function, got {}",
                        other.type_name()
                    ),
                    span,
                ));
            }
        };
        let mut bound_env = Environment::for_call(closure.closure.clone());
        bound_env.define("this".to_string(), Value::Instance(inst.clone()));
        bound_env.define("self".to_string(), Value::Instance(inst.clone()));
        let bound = crate::interpreter::value::Function {
            name: closure.name.clone(),
            params: closure.params.clone(),
            body: closure.body.clone(),
            closure: Rc::new(RefCell::new(bound_env)),
            is_method: true,
            span: closure.span,
            source_path: closure.source_path.clone(),
            defining_superclass: None,
            return_type: closure.return_type.clone(),
            cached_env: RefCell::new(None),
            jit_cache: RefCell::new(None),
            jit_closure: RefCell::new(None),
            binds_this: false,
            kernel: None,
            defined_at: closure.defined_at,
        };
        self.call_value(Value::Function(Rc::new(bound)), Vec::new(), span)
    }

    /// A block-taking XML native (`Xml.build`, `node.add`): the native runs,
    /// then the block with the root or the new child. See
    /// `builtins::xml::block`.
    fn call_xml_block_native(
        &mut self,
        native: &crate::interpreter::value::NativeFunction,
        args: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        crate::interpreter::builtins::xml::block::run(
            &native.name,
            args,
            |args| (native.func)(args),
            |block, subject| self.call_value(block, vec![subject], span),
            span,
        )
    }

    /// Call a value with positional arguments only.
    pub(crate) fn call_value(
        &mut self,
        callee: Value,
        mut arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        match callee {
            Value::Function(func) => {
                // A `&block` parameter is nil when no block is passed (#667),
                // as for a labelled call: it is not required.
                let block_index = func.params.iter().position(|p| p.is_block_param);
                let required_arity = func.arity()
                    - usize::from(
                        block_index.is_some_and(|i| func.params[i].default_value.is_none()),
                    );
                let full_arity = func.full_arity();

                if arguments.len() < required_arity {
                    return Err(RuntimeError::wrong_arity(
                        required_arity,
                        arguments.len(),
                        span,
                    ));
                }

                if arguments.len() > full_arity {
                    return Err(RuntimeError::wrong_arity(full_arity, arguments.len(), span));
                }

                // The VM's prologue runs the defaults of the parameters left
                // out; a `&block` reached first is nil.
                while arguments.len() < full_arity {
                    if block_index == Some(arguments.len()) {
                        arguments.push(Value::Null);
                    } else if func.param_default_value(arguments.len()).is_some() {
                        break;
                    } else {
                        return Err(RuntimeError::wrong_arity(full_arity, arguments.len(), span));
                    }
                }

                self.call_function(&func, arguments)
            }

            Value::NativeFunction(native) => {
                if let Some(arity) = native.arity {
                    if arguments.len() != arity {
                        return Err(RuntimeError::wrong_arity(arity, arguments.len(), span));
                    }
                }
                // `node.add("x", fn(c) { … })` / `Xml.build("r", &blk)`.
                if crate::interpreter::builtins::xml::block::takes_block(&native.name) {
                    return self.call_xml_block_native(&native, arguments, span);
                }
                let _current_env = crate::interpreter::executor::variables::set_current_env(
                    self.environment.clone(),
                );
                // A native on the span log's whitelist gets a span.
                let _native_span = crate::serve::span_log::maybe_instrument_native(&native.name);
                let arguments = self.native_text_args(&native, arguments, span)?;
                let result = (native.func)(&arguments)
                    .map_err(|msg| RuntimeError::from_native(msg, span))?;
                drop(_native_span);

                Ok(result)
            }

            Value::Class(class) => {
                self.on_vm(|vm| vm.call_value_direct(Value::Class(class), &arguments, span))
            }

            Value::Method(method) => self.call_method(method, arguments, span),

            // A function the VM built (an app file it loaded).
            Value::VmClosure(closure) => {
                self.on_vm(|vm| vm.call_value_direct(Value::VmClosure(closure), &arguments, span))
            }

            _ => Err(RuntimeError::not_callable(span)),
        }
    }
}

/// The model instance methods whose call runs lifecycle callbacks (and, for
/// `delete`, the `before_delete` veto and `dependent:` cascades). Read bare,
/// they must run them too; every other member keeps the plain path.
pub(crate) fn is_model_instance_mutator(name: &str) -> bool {
    matches!(
        name,
        "save" | "update" | "delete" | "restore" | "touch" | "increment" | "decrement"
    )
}

/// Does the model instance `obj_val` override the native `name` with a method
/// of its own? Then a call is the override's: the callback interceptors stay
/// out of it until it calls `super.name()`.
pub(crate) fn overrides_model_native(obj_val: &Value, name: &str) -> bool {
    match obj_val {
        Value::Instance(inst) => {
            let inst = inst.borrow();
            inst.class.is_model_subclass()
                && !inst.fields.contains_key(name)
                && inst.class.user_method_overrides_native(name)
        }
        _ => false,
    }
}

/// The query `Model.find_each` / `.in_batches` walks: the class's whole
/// collection.
pub(crate) fn model_batch_builder(
    class: &Rc<crate::interpreter::value::Class>,
    method_name: &str,
    span: Span,
) -> RuntimeResult<soli_core::opaque::OpaqueCell> {
    // This path bypasses `bind_native_static_to_model_class`, which is where
    // the columnar document-API gate normally fires, so apply it here too.
    // A columnar store has no `_key` to page on.
    if crate::interpreter::builtins::model::is_columnar_model(&class.name) {
        return Err(RuntimeError::General {
            message: crate::interpreter::builtins::model::columnar::columnar_no_document_api_error(
                &class.name,
                method_name,
            ),
            span,
        });
    }
    // `new_with_class` (not `new`) so soft-delete mode, STI discriminators
    // and the model's named connection are picked up, exactly as they are
    // for `Model.all` / `Model.where`.
    let collection = crate::interpreter::builtins::model::class_name_to_collection(&class.name);
    let qb = crate::interpreter::builtins::model::query::QueryBuilder::new_with_class(
        class.name.clone(),
        collection,
        Rc::new((**class).clone()),
    );
    Ok(soli_core::opaque::OpaqueCell::new(qb))
}

/// Does `receiver.send(…)` reach the universal `send`? A class may define its
/// own.
pub(crate) fn has_universal_send(receiver: &Value) -> bool {
    match receiver {
        Value::Instance(inst) => {
            let inst = inst.borrow();
            !inst.fields.contains_key("send")
                && inst.class.find_method("send").is_none()
                && inst.class.find_vm_method("send").is_none()
                && inst.class.find_native_method("send").is_none()
        }
        Value::Class(class) => {
            class.find_static_method("send").is_none()
                && class.find_vm_static_method("send").is_none()
                && class.find_native_static_method("send").is_none()
                && !class.static_fields.borrow().contains_key("send")
        }
        _ => false,
    }
}

/// The stub standing in for `name` on a model receiver (class or instance),
/// if a test put one there: `(mock, spy)`.
fn model_stub_for_call(obj_val: &Value, name: &str) -> Option<(Value, bool)> {
    use crate::interpreter::builtins::mock::{lookup_stub, stubs_active};
    if !stubs_active() {
        return None;
    }
    match obj_val {
        Value::Class(class) if class.is_model_subclass() => lookup_stub(class, name, false),
        Value::Instance(inst) if inst.borrow().class.is_model_subclass() => {
            lookup_stub(&inst.borrow().class, name, true)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::persist_events_for;

    // SEC-086 — `persist_events_for` regression coverage.

    #[test]
    fn persist_events_save_with_key_runs_update_chain() {
        // A persisted instance (has _key) running save() goes through the
        // update path: before_save → before_update → DB → after_update → after_save.
        let (before, after) = persist_events_for("save", true).unwrap();
        assert_eq!(before, &["before_save", "before_update"]);
        assert_eq!(after, &["after_update", "after_save"]);
    }

    #[test]
    fn persist_events_save_without_key_runs_create_chain() {
        // A brand-new instance (no _key) running save() goes through the
        // create path: before_save → before_create → DB → after_create → after_save.
        let (before, after) = persist_events_for("save", false).unwrap();
        assert_eq!(before, &["before_save", "before_create"]);
        assert_eq!(after, &["after_create", "after_save"]);
    }

    #[test]
    fn persist_events_update_runs_update_chain() {
        let (before, after) = persist_events_for("update", true).unwrap();
        assert_eq!(before, &["before_save", "before_update"]);
        assert_eq!(after, &["after_update", "after_save"]);
        // `update` ignores `has_key` — it's defined as an update-only path.
        let (before2, after2) = persist_events_for("update", false).unwrap();
        assert_eq!(before, before2);
        assert_eq!(after, after2);
    }

    #[test]
    fn persist_events_restore_increment_decrement_touch_run_update_chain() {
        // SEC-086: all four mutate an existing record's fields; they fire
        // the update + save callbacks (Rails-style, not bespoke
        // `after_increment` / `after_touch` events).
        for method in ["restore", "increment", "decrement", "touch"] {
            let (before, after) = persist_events_for(method, true).unwrap();
            assert_eq!(
                before,
                &["before_save", "before_update"],
                "{method}: before-events"
            );
            assert_eq!(
                after,
                &["after_update", "after_save"],
                "{method}: after-events"
            );
        }
    }

    #[test]
    fn persist_events_returns_none_for_non_persist_methods() {
        // The persist interceptor must not claim methods that have their
        // own dedicated handler (`delete`) or that aren't persist-related
        // at all (`find`, `where`, etc.). Returning `None` here lets the
        // call fall through to the default dispatcher.
        for method in [
            "delete", "find", "where", "create", "all", "reload", "errors",
        ] {
            assert!(
                persist_events_for(method, true).is_none(),
                "expected None for {method}"
            );
            assert!(
                persist_events_for(method, false).is_none(),
                "expected None for {method}"
            );
        }
    }
}
