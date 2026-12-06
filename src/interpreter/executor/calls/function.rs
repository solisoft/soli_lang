//! Function call evaluation.

use crate::ast::expr::Argument;
use crate::ast::{Expr, ExprKind};
use crate::error::RuntimeError;
use crate::interpreter::environment::Environment;
use crate::interpreter::executor::{Interpreter, RuntimeResult};
use crate::interpreter::value::{HashKey, Instance, Value};
use crate::span::Span;

use std::cell::RefCell;
use std::collections::HashMap;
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

/// Member names handled inline by `instance_member_access` before any
/// field/method lookup (the "universal methods" match at its top). The
/// direct instance-method call fast path must never claim these. Keep in
/// sync with that match — a name missing here would shadow the universal
/// behavior with a user method of the same name (which the slow path
/// resolves the other way around).
fn is_universal_instance_member(name: &str) -> bool {
    matches!(
        name,
        "inspect"
            | "class"
            | "is_a?"
            | "nil?"
            | "blank?"
            | "present?"
            | "respond_to?"
            | "send"
            | "instance_variables"
            | "instance_variable_get"
            | "instance_variable_set"
            | "define_method"
            | "alias_method"
            | "instance_eval"
            | "methods"
    )
}

/// Universal members that take no arguments, in the sense the VM's dispatchers
/// enforce. Kept beside [`is_universal_instance_member`] so the two lists are
/// read together; this one exists only to turn a wrong call into a wrong-arity
/// error rather than a confusing "cannot call non-function value".
fn is_universal_zero_arg_member(name: &str) -> bool {
    // `to_s`/`to_string` are deliberately absent: on an Int they take an
    // optional radix (`255.to_s(16)` is `"ff"`), so they are not universally
    // zero-argument and must not be reported as such.
    matches!(name, "class" | "nil?" | "blank?" | "present?" | "inspect")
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

/// A call's positional, named and block arguments.
type CallArguments = (Vec<Value>, HashMap<String, Value>, Option<Value>);

impl Interpreter {
    /// Direct invocation of a user-defined instance method: same
    /// arity/default handling as `call_value`'s `Function` arm, then
    /// `call_function_with_this` binds the receiver and executes the
    /// method body in place — no bound-`Function` allocation and no deep
    /// clone of the body AST (the dominant cost of the old route).
    pub(crate) fn invoke_instance_method(
        &mut self,
        inst: &Rc<RefCell<Instance>>,
        method: &Rc<crate::interpreter::value::Function>,
        mut arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        let required_arity = method.arity();
        let full_arity = method.full_arity();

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
        while arguments.len() < full_arity {
            if let Some(default_expr) = method.param_default_value(arguments.len()) {
                let this = Value::Instance(inst.clone());
                let default_value =
                    self.evaluate_param_default(method, default_expr, Some(this), &arguments)?;
                arguments.push(default_value);
            } else {
                return Err(RuntimeError::wrong_arity(full_arity, arguments.len(), span));
            }
        }

        self.call_function_with_this(method, Some(Value::Instance(inst.clone())), arguments)
    }

    /// Evaluate a function call expression.
    pub(crate) fn evaluate_call(
        &mut self,
        callee: &Expr,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Value> {
        // Variable-callee interceptor: `respond_to(req, block)` runs through
        // a custom dispatcher that can invoke user lambdas (a NativeFunction
        // can't reach `&mut Interpreter`). Intentionally checked before
        // `evaluate_callee` so a local `respond_to` can't shadow the magic.
        if let ExprKind::Variable(name) = &callee.kind {
            if name == "respond_to" {
                if let Some(result) = self.try_evaluate_respond_to(arguments, span)? {
                    return Ok(result);
                }
            }
            // SEC-013b: `render_json(instance)` auto-dispatches through a
            // user-defined `def as_json` on the instance's class. Without
            // this interceptor, the native `render_json` closure has no
            // interpreter handle and can't call user methods, so the
            // override only worked for `render_json(user.as_json())`.
            if name == "render_json" {
                if let Some(result) = self.try_evaluate_render_json_with_as_json(arguments, span)? {
                    return Ok(result);
                }
            }
            // `grouped(fn() { ... })` runs the block with a request-coalescing
            // batch active so DB reads inside are combined into one round-trip.
            // Like `respond_to`, the block must run with `&mut Interpreter`, so
            // it's dispatched here rather than through the native placeholder.
            if name == "grouped" {
                if let Some(result) = self.try_evaluate_grouped(arguments, span)? {
                    return Ok(result);
                }
            }
            if name == "with_transaction" {
                if let Some(result) = self.try_evaluate_with_transaction(arguments, span)? {
                    return Ok(result);
                }
            }
            if name == "after_commit" {
                if let Some(result) = self.try_evaluate_after_commit(arguments, span)? {
                    return Ok(result);
                }
            }
            // `with_tenant(key) do … end` runs its block under that tenant.
            if name == "with_tenant" {
                if let Some(result) = self.try_evaluate_with_tenant(arguments, span)? {
                    return Ok(result);
                }
            }
            // `across_tenants("why") do … end`: the block's queries may cross
            // the tenants of `tenant_owned` models.
            if name == "across_tenants" {
                if let Some(result) = self.try_evaluate_across_tenants(arguments, span)? {
                    return Ok(result);
                }
            }
            // `with_role("reading") do … end`: the block's reads may use a replica.
            if name == "with_role" {
                if let Some(result) = self.try_evaluate_with_role(arguments, span)? {
                    return Ok(result);
                }
            }
            // `assert_raises(...)` runs its block and judges the error, so it
            // needs `&mut Interpreter` like `with_transaction`.
            if name == "assert_raises" {
                if let Some(result) = self.try_evaluate_assert_raises(arguments, span)? {
                    return Ok(result);
                }
            }
            // `event :name do … end` inside a `state_machine` block. Scoped to an
            // active builder so a stray `event(...)` elsewhere falls through to
            // the native placeholder (which raises a clear error). The block must
            // run with `&mut Interpreter`, hence the interceptor.
            if name == "event"
                && crate::interpreter::builtins::model::state_machine::builder_active()
            {
                if let Some(result) = self.try_evaluate_sm_event(arguments, span)? {
                    return Ok(result);
                }
            }
        }

        // Factory.create / create_with / create_list / insert need the
        // interpreter to invoke callable factory templates and persist via
        // Model.create — handled here before member dispatch.
        if let ExprKind::Member { object, name } = &callee.kind {
            if let ExprKind::Variable(prefix) = &object.kind {
                if prefix == "Factory"
                    && matches!(
                        name.as_str(),
                        "create" | "create_with" | "create_list" | "insert"
                    )
                {
                    if let Some(result) = self.try_evaluate_factory_call(name, arguments, span)? {
                        return Ok(result);
                    }
                }
            }
        }

        // Member-callee interceptor: `<ModelClass>.transaction(fn() { ... })`
        // (or a trailing `do … end` / `{ … }` block) runs the block inside a DB
        // transaction (begin → run → commit, or rollback + re-raise on throw).
        // A NativeFunction can't reach `&mut Interpreter` to invoke the block,
        // so — like `respond_to` — it's handled here. Keyed on a *block*
        // argument, so the string (AQL) and no-arg (handle) forms, and any
        // unrelated `.transaction` call, fall through to normal dispatch with no
        // double evaluation.
        if let ExprKind::Member { object, name } = &callee.kind {
            if name == "transaction" && arguments.len() == 1 {
                // A bare identifier is accepted alongside the literal forms so
                // `Order.transaction(run_it)` opens a transaction here too. The
                // VM intercepts on the *runtime value* (any callable), so
                // keying purely on a literal lambda meant that call committed a
                // real transaction in production while `--dev` fell through to
                // plain native dispatch and ran the block untransacted.
                //
                // Only re-evaluable shapes qualify: when the value turns out not
                // to be callable, `try_evaluate_model_transaction` returns
                // `Ok(None)` and normal dispatch evaluates the argument again —
                // harmless for a lambda literal or a variable read, not for an
                // arbitrary expression. A computed callee (`transaction(make())`)
                // therefore still differs between the engines.
                let block_expr = match &arguments[0] {
                    Argument::Block(e) => Some(e),
                    Argument::Positional(e)
                        if matches!(e.kind, ExprKind::Lambda { .. } | ExprKind::Variable(_)) =>
                    {
                        Some(e)
                    }
                    _ => None,
                };
                if let Some(block_expr) = block_expr {
                    if let Some(result) =
                        self.try_evaluate_model_transaction(object, block_expr, span)?
                    {
                        return Ok(result);
                    }
                    // Not a model class → fall through to normal dispatch.
                }
            }
        }

        // Member-callee interceptor: `<ModelClass>.find_each(fn(r) { ... })`.
        // Same reason as `.transaction` above — the block has to be invoked with
        // `&mut Interpreter`, which a registered `NativeFunction` static cannot
        // reach. The chained form (`Model.where(...).find_each(...)`) needs
        // nothing here; it already arrives as a QueryBuilder method.
        //
        // Keyed on a bare-identifier receiver (`User.find_each(...)`), which is
        // how a model class is always named. Declining re-evaluates `object`
        // under normal dispatch, and re-evaluating a variable read is free —
        // an arbitrary computed receiver would not be, so it is left alone.
        if let ExprKind::Member { object, name } = &callee.kind {
            if matches!(object.kind, ExprKind::Variable(_))
                && matches!(
                    name.as_str(),
                    "find_each" | "in_batches" | "find_in_batches"
                )
            {
                if let Some(result) =
                    self.try_evaluate_model_batch_iterate(object, name, arguments, span)?
                {
                    return Ok(result);
                }
                // Not a model class → fall through to normal dispatch.
            }
        }

        // Controller static-block DSL is declarative. `this.layout(...)`,
        // `this.before_action(...)` and `this.after_action(...)` are parsed
        // out of the source into the controller registry — they are not
        // executed for effect. Inside a `static {}` block `this` is the class,
        // so when one of these is *called* on a `Value::Class` we treat it as
        // a no-op. Without this, `this.layout("x", only: [...])` would try to
        // invoke the string that `this.layout = "..."` assigned to the field
        // ("string is not callable"), and the filtered-hook call form would
        // spuriously invoke whatever function the field happens to hold.
        if let ExprKind::Member { object, name } | ExprKind::SafeMember { object, name } =
            &callee.kind
        {
            if matches!(object.kind, ExprKind::This)
                && matches!(name.as_str(), "layout" | "before_action" | "after_action")
            {
                if let Ok(Value::Class(_)) = self.evaluate(object) {
                    return Ok(Value::Null);
                }
            }
        }

        // Unified Member/SafeMember call dispatch.
        //
        // The receiver expression is evaluated EXACTLY ONCE here, then every
        // interceptor and fast path works on the evaluated value. The old
        // design (separate model / hash / string interceptors that each
        // evaluated the object and returned None on a type mismatch) ran a
        // side-effectful receiver expression twice — `make().map(f)` called
        // `make()` two times.
        //
        // Direct dispatch by receiver type:
        // - Hash / String / Array with a known builtin method name → the
        //   `call_*_method_on_rc` / string method dispatchers, skipping the
        //   member-access route (which boxes a ValueMethod per call).
        // - Non-model Instance with a user-defined method → direct
        //   `invoke_instance_method` (binds `this` in the call env; no bound
        //   `Function`, no method-body AST clone).
        // - Model receivers first get the callback interceptors, then the
        //   regular member route.
        // Anything else falls through to member resolution on the
        // already-evaluated value, then the generic call path below.
        let mut missing_hash_member: Option<String> = None;
        let mut member_call_name: Option<String> = None;
        // A spied method called with named arguments: the real method takes
        // them by name, and the spy's record of the call is written below.
        let mut spied: Option<(Value, String)> = None;
        let callee_val = match &callee.kind {
            ExprKind::Member { object, name } | ExprKind::SafeMember { object, name }
                // Mirror `evaluate_member`'s template-lenient `@ivar`
                // special case: that path must stay on the slow route.
                if !(matches!(object.kind, ExprKind::This)
                    && crate::interpreter::executor::template_lenient_vars_enabled()
                    && self.environment.borrow().get("this").is_none()) =>
            {
                let safe_navigation = matches!(callee.kind, ExprKind::SafeMember { .. });
                let obj_val = self.evaluate(object)?;
                if safe_navigation && matches!(obj_val, Value::Null) {
                    return Ok(Value::Null);
                }
                self.check_private_access(object, &obj_val, name, span)?;

                // `Klass.new(args)`: the constructor, as `new Klass(args)` —
                // or, for no arguments / one hash, the attribute form.
                if name == "new" {
                    if let Value::Class(class) = &obj_val {
                        if crate::interpreter::executor::access::member::intercepts_new(class) {
                            let class = class.clone();
                            return self.class_new(&class, arguments, span);
                        }
                    }
                }

                // `obj.send("name", args…)` is `obj.name(args…)`.
                if name == "send" && !arguments.is_empty() && has_universal_send(&obj_val) {
                    return self.evaluate_send(obj_val, arguments, span);
                }

                // `amount.with(cents: 600)` on a value object with no `with`
                // of its own: rebuilt through its constructor.
                if name == "with" && crate::interpreter::domain::value_objects_declared() {
                    if let Value::Instance(inst) = &obj_val {
                        let class = inst.borrow().class.clone();
                        if class.is_value_object() && class.find_method("with").is_none() {
                            let inst = inst.clone();
                            return self.value_object_with(&inst, arguments, span);
                        }
                    }
                }

                // Model callback interceptors (Class.create/update, instance
                // save/update/delete chains). Cheap name filters up front;
                // they consume the evaluated receiver, never re-evaluate it.
                //
                // A stubbed model method answers from its Mock, so the
                // interceptors — which run the real persistence — must not see
                // the call. A spy still runs them (the real method, callbacks
                // included) and records the call on its Mock.
                if !safe_navigation {
                    if let Some(result) =
                        self.run_model_call_hooks(&obj_val, name, arguments, span)?
                    {
                        return Ok(result);
                    }
                    if let Value::Super(superclass) = &obj_val {
                        let superclass = superclass.clone();
                        if let Some(result) =
                            self.run_model_super_hooks(&superclass, name, arguments, span)?
                        {
                            return Ok(result);
                        }
                    }
                }

                let all_positional = arguments
                    .iter()
                    .all(|a| matches!(a, Argument::Positional(_)));

                if all_positional {
                    match &obj_val {
                        Value::Hash(hash) if is_direct_hash_method(name) => {
                            let hash = hash.clone();
                            let mut arg_values = Vec::with_capacity(arguments.len());
                            for arg in arguments {
                                if let Argument::Positional(expr) = arg {
                                    arg_values.push(self.evaluate(expr)?);
                                }
                            }
                            return super::super::stop_on_block_break(
                                self.call_hash_method_on_rc(&hash, name, arg_values, span),
                            );
                        }
                        Value::Array(arr) if is_direct_array_method(name) => {
                            let arr = arr.clone();
                            let mut arg_values = Vec::with_capacity(arguments.len());
                            for arg in arguments {
                                if let Argument::Positional(expr) = arg {
                                    arg_values.push(self.evaluate(expr)?);
                                }
                            }
                            return super::super::stop_on_block_break(
                                self.call_array_method_on_rc(&arr, name, arg_values, span),
                            );
                        }
                        Value::String(s) if is_direct_string_method(name) => {
                            let s = s.clone();
                            let mut arg_values = Vec::with_capacity(arguments.len());
                            for arg in arguments {
                                if let Argument::Positional(expr) = arg {
                                    arg_values.push(self.evaluate(expr)?);
                                }
                            }
                            if let Some(result) =
                                self.call_string_method_borrowed(&s, name, &arg_values, span)
                            {
                                return super::super::stop_on_block_break(result);
                            }
                            return super::super::stop_on_block_break(
                                self.call_string_method(&s, name, arg_values, span),
                            );
                        }
                        Value::Instance(inst)
                            if !is_universal_instance_member(name)
                                && !(crate::interpreter::builtins::mock::stubs_active()
                                    && crate::interpreter::builtins::mock::lookup_stub(
                                        &inst.borrow().class,
                                        name,
                                        true,
                                    )
                                    .is_some()) =>
                        {
                            // Prefer native instance methods (same order as
                            // instance_member_access: fields → native → user).
                            // Natives apply to models too (`save`, `update`, …);
                            // user-method direct call stays non-model only so
                            // relation/translated-field access keeps the slow path.
                            let direct_native = {
                                let inst_ref = inst.borrow();
                                if inst_ref.fields.contains_key(name.as_str()) {
                                    None
                                } else {
                                    inst_ref.class.find_native_method_unshadowed(name)
                                }
                            };
                            if let Some(native) = direct_native {
                                let inst = inst.clone();
                                let mut arg_values = Vec::with_capacity(arguments.len());
                                for arg in arguments {
                                    if let Argument::Positional(expr) = arg {
                                        arg_values.push(self.evaluate(expr)?);
                                    }
                                }
                                // `node.add("x", fn(c) { … })`: the XML block builder.
                                if crate::interpreter::builtins::xml::block::takes_block(
                                    &native.name,
                                ) {
                                    let mut args = Vec::with_capacity(arg_values.len() + 1);
                                    args.push(Value::Instance(inst));
                                    args.extend(arg_values);
                                    return self.call_xml_block_native(&native, args, span);
                                }
                                if let Some(expected) = native.arity {
                                    if arg_values.len() != expected {
                                        return Err(RuntimeError::wrong_arity(
                                            expected,
                                            arg_values.len(),
                                            span,
                                        ));
                                    }
                                }
                                let _native_span =
                                    crate::serve::span_log::maybe_instrument_native(&native.name);
                                let result = crate::interpreter::executor::access::member::call_native_instance_method(
                                    &inst, &native, &arg_values,
                                )
                                .map_err(|msg| RuntimeError::from_native(msg, span))?;
                                drop(_native_span);
                                return Ok(result);
                            }
                            let direct_method = {
                                let inst_ref = inst.borrow();
                                if !inst_ref.class.is_model_subclass()
                                    && !inst_ref.fields.contains_key(name.as_str())
                                {
                                    inst_ref.class.find_method(name)
                                } else {
                                    None
                                }
                            };
                            if let Some(method) = direct_method {
                                let inst = inst.clone();
                                let mut arg_values = Vec::with_capacity(arguments.len());
                                for arg in arguments {
                                    if let Argument::Positional(expr) = arg {
                                        arg_values.push(self.evaluate(expr)?);
                                    }
                                }
                                return self
                                    .invoke_instance_method(&inst, &method, arg_values, span);
                            }
                        }
                        _ => {}
                    }
                }
                // A lazy receiver is forced here by the VM's own helper, as
                // its CallMethod forces one before it looks at the name: an
                // HTTP `Future` (`HTTP.get_json` with no tokio runtime) or a
                // `grouped` `Deferred`. A hash it resolves to then follows the
                // rules below like a literal one: `body.size()` is the entry
                // count even when the body has a `size` key, and
                // `body.lenght()` raises. `evaluate_member_on_value` used to
                // force it at this same point, by the bare-read rule.
                let obj_val = if matches!(obj_val, Value::Future(_) | Value::Deferred(_)) {
                    crate::vm::Vm::force_lazy_receiver(&obj_val, callee.span)?
                } else {
                    obj_val
                };
                // Remember an absent hash key so the zero-arg fallback below
                // can tell "this member resolved to null" from "there is no
                // such member at all" — see the check after this match.
                if let Value::Hash(h) = &obj_val {
                    if !h
                        .borrow()
                        .contains_key(&crate::interpreter::value::HashKey::String(name.into()))
                    {
                        missing_hash_member = Some(name.to_string());
                    }
                }
                member_call_name = Some(name.to_string());
                match obj_val {
                    // A call names the method: `row.key("abc")` is `Hash#key`
                    // even on a row with a `key` field, which the bare
                    // `row.key` reads (`hash_member_value`). The VM's
                    // CallMethod resolves a builtin name the same way.
                    Value::Hash(ref hash) => Self::hash_callee_value(hash, name, obj_val.clone()),
                    other => {
                        if !all_positional && crate::interpreter::builtins::mock::stubs_active() {
                            spied = crate::interpreter::builtins::mock::stub_for(&other, name)
                                .filter(|(_, spy)| *spy)
                                .map(|(mock, _)| (mock, name.to_string()));
                        }
                        if spied.is_some() {
                            crate::interpreter::builtins::mock::with_stubs_bypassed(|| {
                                self.evaluate_member_on_value(other, name, callee.span)
                            })?
                        } else {
                            self.evaluate_member_on_value(other, name, callee.span)?
                        }
                    }
                }
            }
            _ => self.evaluate_callee(callee)?,
        };

        // Safe navigation: if &.method() and object was null, propagate null
        if matches!(callee.kind, ExprKind::SafeMember { .. }) && matches!(callee_val, Value::Null) {
            return Ok(Value::Null);
        }

        // `n.abs()` / `x.to_f()` — explicit empty parens on a member whose
        // access already evaluated to a plain value (primitive zero-arg
        // builtins return their result directly). Treat the parens form
        // like the bare form, Ruby-style, instead of "cannot call
        // non-function value". Only member callees: `5()` stays an error.
        // A hash member access is a key lookup, so a typo — `h.lenght()` —
        // resolves to null and the fallback below would hand that null straight
        // back, silently. The VM raises, and `soli serve` runs the VM while
        // `soli test` runs this interpreter, so the typo passed the whole suite
        // and failed only in production. Raise the same error the VM does.
        //
        // Checked here rather than before the member access so that anything the
        // member access *can* resolve — `shift`, methods added by
        // `define_method`, universal members like `nil?` — still wins. Only a
        // name that is neither a key nor resolvable to anything is an error.
        // `x.nil?("junk")` — a universal zero-argument method handed an
        // argument. Member access already resolved it to its answer, so calling
        // that answer reports "cannot call non-function value", which says
        // nothing about the actual mistake. The VM reports a wrong-arity error;
        // say the same thing here so a wrong call reads identically whichever
        // engine ran it.
        if !arguments.is_empty() && !callee_val.is_callable() {
            if let Some(name) = &member_call_name {
                if is_universal_zero_arg_member(name) {
                    return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                }
            }
        }

        if let Some(name) = &missing_hash_member {
            if matches!(callee_val, Value::Null) {
                return Err(RuntimeError::no_such_property(
                    "Hash".to_string(),
                    name.clone(),
                    span,
                ));
            }
        }

        if arguments.is_empty()
            && matches!(
                callee.kind,
                ExprKind::Member { .. } | ExprKind::SafeMember { .. }
            )
            && !callee_val.is_callable()
        {
            return Ok(callee_val);
        }

        // Common fast path: all-positional arguments (no named, no block),
        // and the callee is a value `call_value` can dispatch (Function,
        // NativeFunction, Class, Method). Value::Super is specifically
        // handled only in `call_value_with_named`, so exclude it here.
        let all_positional = arguments
            .iter()
            .all(|a| matches!(a, Argument::Positional(_)));
        let fast_path_callable = !matches!(callee_val, Value::Super(_));
        if all_positional && fast_path_callable {
            let mut arg_values = Vec::with_capacity(arguments.len());
            for arg in arguments {
                if let Argument::Positional(expr) = arg {
                    arg_values.push(self.evaluate(expr)?);
                }
            }
            return self.call_value(callee_val, arg_values, span);
        }

        let (arg_values, named_args, block_arg) = self.evaluate_arguments(Vec::new(), arguments)?;

        if let Some((mock, name)) = spied {
            crate::interpreter::builtins::mock::record_labelled_call(
                &mock,
                &name,
                &arg_values,
                named_args.iter().map(|(k, v)| (k.as_str(), v.clone())),
                block_arg.as_ref(),
            );
        }
        self.call_value_with_named(callee_val, arg_values, named_args, block_arg, span)
    }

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

    /// A call's positional, named and block arguments, after the `arg_values`
    /// that are already there (the left side of a pipe).
    pub(crate) fn evaluate_arguments(
        &mut self,
        mut arg_values: Vec<Value>,
        arguments: &[Argument],
    ) -> RuntimeResult<CallArguments> {
        let mut named_args = HashMap::new();
        let mut block_arg: Option<Value> = None;

        for arg in arguments {
            match arg {
                Argument::Positional(expr) => {
                    arg_values.push(self.evaluate(expr)?);
                }
                Argument::Named(named) => {
                    if named_args.contains_key(&named.name) {
                        return Err(RuntimeError::type_error(
                            format!("duplicate named argument '{}'", named.name),
                            named.span,
                        ));
                    }
                    named_args.insert(named.name.clone(), self.evaluate(&named.value)?);
                }
                Argument::Block(expr) => {
                    block_arg = Some(self.evaluate(expr)?);
                }
            }
        }

        Ok((arg_values, named_args, block_arg))
    }

    /// `obj.send("name", args…)` / `Klass.send(…)`: the call `name` would be,
    /// callbacks, stubs and `method_missing` included, private methods too.
    fn evaluate_send(
        &mut self,
        receiver: Value,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Value> {
        let target = match &arguments[0] {
            Argument::Positional(expr) => self.evaluate(expr)?,
            _ => Value::Null,
        };
        let (Value::String(target) | Value::Symbol(target)) = target else {
            return Err(RuntimeError::new(
                "send expects a method name as first argument",
                span,
            ));
        };

        // Evaluated once; the callback interceptors read the values back
        // through variables bound in a scope of their own.
        let mut scope = Environment::with_enclosing(self.environment.clone());
        let mut bound = Vec::with_capacity(arguments.len() - 1);
        for (i, argument) in arguments[1..].iter().enumerate() {
            let variable = format!("__soli_send_arg_{i}");
            let read = Expr::new(ExprKind::Variable(variable.clone()), span);
            let (value, argument) = match argument {
                Argument::Positional(expr) => (self.evaluate(expr)?, Argument::Positional(read)),
                Argument::Block(expr) => (self.evaluate(expr)?, Argument::Block(read)),
                Argument::Named(named) => {
                    let mut argument = named.clone();
                    argument.value = read;
                    (self.evaluate(&named.value)?, Argument::Named(argument))
                }
            };
            scope.define(variable, value);
            bound.push(argument);
        }
        let outer = std::mem::replace(&mut self.environment, Rc::new(RefCell::new(scope)));
        let result = self.call_member(receiver, &target, &bound, span);
        self.environment = outer;
        result
    }

    /// `receiver.name(arguments)` with the arguments read from variables.
    pub(crate) fn call_member(
        &mut self,
        receiver: Value,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Value> {
        if let Some(result) = self.run_model_call_hooks(&receiver, name, arguments, span)? {
            return Ok(result);
        }
        let member = self.evaluate_member_on_value(receiver, name, span)?;
        // A field's value, or a method already called by the read.
        if arguments.is_empty() && !member.is_callable() {
            return Ok(member);
        }
        let mut positional = Vec::new();
        let mut named = HashMap::new();
        let mut block = None;
        for argument in arguments {
            match argument {
                Argument::Positional(expr) => positional.push(self.evaluate_callee(expr)?),
                Argument::Block(expr) => block = Some(self.evaluate_callee(expr)?),
                Argument::Named(argument) => {
                    named.insert(
                        argument.name.clone(),
                        self.evaluate_callee(&argument.value)?,
                    );
                }
            }
        }
        self.call_value_with_named(member, positional, named, block, span)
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
        arguments: &[Argument],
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
        arguments: &[Argument],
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

    /// `super.save()` / `super.delete()` from a model's override of that
    /// method: the persistence the override defers to, with its callbacks,
    /// veto and cascades — the interceptors `record.save()` runs when nothing
    /// overrides it. `None` when the call is not that, or no hook claims it
    /// (the superclass's native then runs as for any `super.name()`).
    pub(crate) fn run_model_super_hooks(
        &mut self,
        superclass: &Rc<crate::interpreter::value::Class>,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        if !is_model_instance_mutator(name)
            || superclass.find_native_method_unshadowed(name).is_none()
        {
            return Ok(None);
        }
        let this = self.environment.borrow().get("this");
        match this {
            Some(this @ Value::Instance(_)) if is_model_instance(&this) => {
                self.run_model_interceptors(&this, name, arguments, span)
            }
            _ => Ok(None),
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
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        let mut values = Vec::with_capacity(arguments.len());
        for argument in arguments {
            let Argument::Positional(expr) = argument else {
                return Ok(None);
            };
            values.push(self.evaluate(expr)?);
        }
        crate::interpreter::builtins::mock::record_call(mock, name, &values);

        let mut scope = Environment::with_enclosing(self.environment.clone());
        let mut bound = Vec::with_capacity(values.len());
        for (i, value) in values.iter().enumerate() {
            let variable = format!("__soli_spy_arg_{i}");
            scope.define(variable.clone(), value.clone());
            bound.push(Argument::Positional(Expr::new(
                ExprKind::Variable(variable),
                span,
            )));
        }
        let outer = std::mem::replace(&mut self.environment, Rc::new(RefCell::new(scope)));
        let intercepted = if overrides_model_native(obj_val, name) {
            Ok(None)
        } else {
            self.run_model_interceptors(obj_val, name, &bound, span)
        };
        self.environment = outer;
        if let Some(result) = intercepted? {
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
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        use crate::interpreter::builtins::model::get_or_create_metadata;

        if !matches!(method_name, "create" | "update") {
            return Ok(None);
        }

        // All-positional args only (the common case).
        let all_positional = arguments
            .iter()
            .all(|a| matches!(a, Argument::Positional(_)));
        if !all_positional {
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

        // Evaluate all arguments upfront.
        let mut arg_values: Vec<Value> = Vec::with_capacity(arguments.len());
        for arg in arguments {
            if let Argument::Positional(expr) = arg {
                arg_values.push(self.evaluate(expr)?);
            }
        }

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
        arguments: &[Argument],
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
        arguments: &[Argument],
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
        // From here on we own the call: arguments are evaluated exactly once.
        let id_val = match &arguments[0] {
            Argument::Positional(expr) => self.evaluate(expr)?,
            _ => return Ok(None),
        };
        let id = match &id_val {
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
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        use crate::interpreter::builtins::model::get_or_create_metadata;

        if !matches!(
            method_name,
            "update" | "save" | "restore" | "increment" | "decrement" | "touch"
        ) {
            return Ok(None);
        }
        // Named args / blocks: defer to default dispatch. We don't want to
        // half-run before-callbacks and then bail.
        if arguments
            .iter()
            .any(|a| !matches!(a, Argument::Positional(_)))
        {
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

        // Evaluate the original arguments and dispatch the native method on
        // the already-evaluated receiver.
        let callee_val = self.model_persistence_callee(&instance, method_name, span)?;
        let mut arg_values = Vec::with_capacity(arguments.len());
        for arg in arguments {
            if let Argument::Positional(expr) = arg {
                arg_values.push(self.evaluate(expr)?);
            }
        }
        let result = self.call_value(callee_val, arg_values, span)?;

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

    /// Define a state machine declared in a model class body. Pushes a builder,
    /// runs the `do … end` block (its `initial`/`event`/`transition`/`guard`/
    /// `before_transition`/`after_transition` calls record onto it), then
    /// finalizes + registers it. Tears the builder down on any error so a failed
    /// declaration can't leak a frame onto the per-worker stack.
    pub(crate) fn define_state_machine(
        &mut self,
        class: Rc<crate::interpreter::value::Class>,
        field_expr: &Expr,
        block_expr: &Expr,
        span: Span,
    ) -> RuntimeResult<()> {
        use crate::interpreter::builtins::model::state_machine as sm;

        let field = match self.evaluate(field_expr)? {
            Value::Symbol(s) => s.to_string(),
            Value::String(s) => s.to_string(),
            other => {
                return Err(RuntimeError::type_error(
                    format!(
                        "state_machine expects a field name symbol, got {}",
                        other.type_name()
                    ),
                    span,
                ))
            }
        };
        let block = self.evaluate(block_expr)?;
        if !matches!(
            block,
            Value::Function(_) | Value::NativeFunction(_) | Value::VmClosure(_)
        ) {
            return Err(RuntimeError::type_error(
                "state_machine expects a `do … end` block".to_string(),
                span,
            ));
        }

        sm::push_builder(field);
        if let Err(e) = self.call_value(block, Vec::new(), span) {
            sm::abort_builder();
            return Err(e);
        }
        sm::finalize(&class.name).map_err(|e| RuntimeError::General { message: e, span })
    }

    /// Handle `event :name do … end` inside a `state_machine` block: open an
    /// event frame, run the block (its `transition`/`guard` calls record onto
    /// it), then close it. Returns `Ok(None)` when the argument shape doesn't
    /// match so the call falls through to the native placeholder.
    fn try_evaluate_sm_event(
        &mut self,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        use crate::interpreter::builtins::model::state_machine as sm;

        let block = arguments.iter().find_map(|a| match a {
            Argument::Block(e) => Some(e),
            Argument::Positional(e) if matches!(e.kind, ExprKind::Lambda { .. }) => Some(e),
            _ => None,
        });
        let name_expr = arguments.iter().find_map(|a| match a {
            Argument::Positional(e) if !matches!(e.kind, ExprKind::Lambda { .. }) => Some(e),
            _ => None,
        });
        let (Some(name_expr), Some(block_expr)) = (name_expr, block) else {
            return Ok(None);
        };
        if arguments.len() > 2 {
            return Err(RuntimeError::type_error(
                format!(
                    "event takes a name and a block, got {} arguments",
                    arguments.len()
                ),
                span,
            ));
        }

        let event_name = match self.evaluate(name_expr)? {
            Value::Symbol(s) => s.to_string(),
            Value::String(s) => s.to_string(),
            other => {
                return Err(RuntimeError::type_error(
                    format!("event expects a name symbol, got {}", other.type_name()),
                    span,
                ))
            }
        };
        let block = self.evaluate(block_expr)?;
        sm::begin_event(event_name).map_err(|e| RuntimeError::General { message: e, span })?;
        // On block error, leave the half-built event; the enclosing
        // define_state_machine aborts the whole builder. Surface the error.
        self.call_value(block, Vec::new(), span)?;
        sm::end_event().map_err(|e| RuntimeError::General { message: e, span })?;
        Ok(Some(Value::Null))
    }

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
            self.call_member(Value::Instance(inst.clone()), "save", &[], span)?;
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

    /// Run the block form `<ModelClass>.transaction(fn() { ... })`: begin a DB
    /// transaction, execute the block, commit on success, or roll back and
    /// **re-raise the original error** if the block throws. The block's value is
    /// the call's value.
    ///
    /// Nested calls *join* the outer transaction: only the outermost
    /// `transaction` begins/commits/rolls back (SolidB has no savepoints). After
    /// a commit/rollback that itself errors, the thread-local tx state is force-
    /// cleared so a half-finished transaction can't leak into the next request
    /// on a reused worker thread.
    ///
    /// Called from `evaluate_call` only when the sole argument is a block (an
    /// `fn` literal or a trailing `do … end` / `{ … }`). Returns `Ok(None)` when
    /// the receiver isn't a model class so an unrelated `.transaction(block)`
    /// method falls through to normal dispatch; the AQL-string and no-arg handle
    /// forms never reach here.
    fn try_evaluate_model_transaction(
        &mut self,
        object: &Expr,
        block_expr: &Expr,
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        // Only a model class gets the transaction-block treatment; anything else
        // is some unrelated `.transaction` method → let normal dispatch handle it.
        let receiver = self.evaluate(object)?;
        let class_name = match &receiver {
            Value::Class(class) if class.is_model_subclass() => class.name.clone(),
            _ => return Ok(None),
        };

        let block = self.evaluate(block_expr)?;
        if !matches!(
            block,
            Value::Function(_) | Value::NativeFunction(_) | Value::VmClosure(_)
        ) {
            return Ok(None);
        }

        crate::interpreter::builtins::model::crud::with_model_transaction(
            &class_name,
            || self.call_value(block, Vec::new(), span),
            |e| RuntimeError::General {
                message: format!("transaction: failed to begin: {}", e),
                span,
            },
            |e| RuntimeError::General {
                message: format!("transaction: commit failed: {}", e),
                span,
            },
            |e| e,
        )
        .and_then(|value| {
            for block in crate::interpreter::events::take_after_commit() {
                self.call_value(block, Vec::new(), span)?;
            }
            Ok(Some(value))
        })
    }

    /// `after_commit { … }`: queued for the outermost commit inside a
    /// transaction, run now outside one.
    fn try_evaluate_after_commit(
        &mut self,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        let [Argument::Block(block_expr) | Argument::Positional(block_expr)] = arguments else {
            return Ok(None);
        };
        let block = self.evaluate(block_expr)?;
        if !matches!(block, Value::Function(_) | Value::VmClosure(_)) {
            return Ok(None);
        }
        if crate::interpreter::builtins::model::crud::has_active_tx() {
            crate::interpreter::events::queue_after_commit(block)
                .map_err(|message| RuntimeError::new(message, span))?;
        } else {
            self.call_value(block, Vec::new(), span)?;
        }
        Ok(Some(Value::Null))
    }

    /// `<ModelClass>.find_each(...)` / `.in_batches(...)`: build the same
    /// unfiltered QueryBuilder the class-level statics would, then hand it to
    /// the ordinary query-builder path so both spellings share one
    /// implementation.
    ///
    /// `Ok(None)` when the receiver is not a model class, so an unrelated
    /// `.find_each` on some other value falls through to normal dispatch.
    fn try_evaluate_model_batch_iterate(
        &mut self,
        object: &Expr,
        method_name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        let receiver = self.evaluate(object)?;
        let Value::Class(class) = &receiver else {
            return Ok(None);
        };
        if !class.is_model_subclass() {
            return Ok(None);
        }
        let qb = model_batch_builder(class, method_name, span)?;

        // Positional and trailing-block arguments only; `find_each(x: 1)` is a
        // usage error rather than something to forward.
        let mut args = Vec::with_capacity(arguments.len());
        for argument in arguments {
            match argument {
                Argument::Positional(expr) | Argument::Block(expr) => {
                    args.push(self.evaluate(expr)?)
                }
                Argument::Named(_) => {
                    return Err(RuntimeError::General {
                        message: format!("{}() does not take named arguments", method_name),
                        span,
                    })
                }
            }
        }

        self.call_query_builder_method(qb, method_name, args, span)
            .map(Some)
    }

    /// Implement `grouped(fn() { ... })` — run the block with a request-
    /// coalescing batch active. DB reads inside the block register themselves
    /// instead of firing, and are combined into a single round-trip when the
    /// batch flushes: at block end, or the first time one of the deferred
    /// results is read inside the block (auto-flush).
    ///
    /// Returns `Ok(None)` when the sole argument isn't a callable block, so the
    /// call falls through to the native `grouped` placeholder (which raises a
    /// clear usage error). A nested `grouped` joins the outer batch; only the
    /// outermost call begins/flushes it.
    fn try_evaluate_with_transaction(
        &mut self,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        use crate::interpreter::builtins::model::crud::{
            begin_transaction, clear_current_tx, has_active_tx, rollback_transaction,
        };

        if arguments.len() != 1 {
            return Ok(None);
        }
        let block_expr = match &arguments[0] {
            Argument::Block(e) | Argument::Positional(e) => e,
            _ => return Ok(None),
        };
        let block = self.evaluate(block_expr)?;
        if !matches!(
            block,
            Value::Function(_) | Value::NativeFunction(_) | Value::VmClosure(_)
        ) {
            return Ok(None);
        }

        if has_active_tx() {
            return self.call_value(block, Vec::new(), span).map(Some);
        }

        begin_transaction(None).map_err(|e| RuntimeError::General {
            message: format!("with_transaction: failed to begin: {}", e),
            span,
        })?;

        match self.call_value(block, Vec::new(), span) {
            Ok(value) => {
                if let Err(e) = rollback_transaction() {
                    clear_current_tx();
                    return Err(RuntimeError::General {
                        message: format!("with_transaction: rollback failed: {}", e),
                        span,
                    });
                }
                Ok(Some(value))
            }
            Err(err) => {
                // ignored: the block's own error is raised
                let _ = rollback_transaction();
                clear_current_tx();
                Err(err)
            }
        }
    }

    /// `with_tenant(key, options?) do … end`: the block under that tenant, then
    /// the tenant before it. `Ok(None)` without a block, so the call reaches
    /// the native and its usage error.
    fn try_evaluate_with_tenant(
        &mut self,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        let Some((last, leading)) = arguments.split_last() else {
            return Ok(None);
        };
        let block_expr = match last {
            Argument::Block(e) | Argument::Positional(e) => e,
            _ => return Ok(None),
        };
        let mut values = Vec::with_capacity(leading.len());
        for argument in leading {
            match argument {
                Argument::Positional(e) => values.push(self.evaluate(e)?),
                _ => return Ok(None),
            }
        }
        let block = self.evaluate(block_expr)?;
        if !matches!(
            block,
            Value::Function(_) | Value::NativeFunction(_) | Value::VmClosure(_)
        ) {
            return Ok(None);
        }
        let general = |message: String| RuntimeError::General { message, span };
        let tenant =
            crate::interpreter::builtins::tenancy::tenant_from_args(&values, "with_tenant")
                .map_err(general)?;
        crate::interpreter::builtins::tenancy::with_tenant(
            tenant,
            || self.call_value(block, Vec::new(), span),
            general,
        )
        .map(Some)
    }

    /// `across_tenants("why") do … end`: the block's queries on `tenant_owned`
    /// models may read every tenant, for that reason. `Ok(None)` without a
    /// block, so the call reaches the native and its usage error.
    fn try_evaluate_across_tenants(
        &mut self,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        let [Argument::Positional(reason), Argument::Block(block_expr) | Argument::Positional(block_expr)] =
            arguments
        else {
            return Ok(None);
        };
        let reason = self.evaluate(reason)?;
        let block = self.evaluate(block_expr)?;
        if !matches!(
            block,
            Value::Function(_) | Value::NativeFunction(_) | Value::VmClosure(_)
        ) {
            return Ok(None);
        }
        let reason = crate::interpreter::builtins::model::tenant_guard::reason_from(Some(&reason))
            .map_err(|message| RuntimeError::General { message, span })?;
        let _bypass = crate::interpreter::builtins::model::tenant_guard::BlockBypass::enter(reason);
        self.call_value(block, Vec::new(), span).map(Some)
    }

    /// `with_role(role) do … end`: the block under that database role, then the
    /// role before it. `Ok(None)` without a block, so the call reaches the
    /// native and its usage error.
    fn try_evaluate_with_role(
        &mut self,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        let Some((last, leading)) = arguments.split_last() else {
            return Ok(None);
        };
        let block_expr = match last {
            Argument::Block(e) | Argument::Positional(e) => e,
            _ => return Ok(None),
        };
        let mut values = Vec::with_capacity(leading.len());
        for argument in leading {
            match argument {
                Argument::Positional(e) => values.push(self.evaluate(e)?),
                _ => return Ok(None),
            }
        }
        let block = self.evaluate(block_expr)?;
        if !matches!(
            block,
            Value::Function(_) | Value::NativeFunction(_) | Value::VmClosure(_)
        ) {
            return Ok(None);
        }
        let general = |message: String| RuntimeError::General { message, span };
        let role =
            crate::interpreter::builtins::db_roles::role_from_args(&values).map_err(general)?;
        crate::interpreter::builtins::db_roles::with_role(
            role,
            || self.call_value(block, Vec::new(), span),
            general,
        )
        .map(Some)
    }

    /// `assert_raises(fn() { ... })` / `assert_raises("fragment") do ... end`.
    ///
    /// Returns `Ok(None)` when the arguments are not one of those shapes, so the
    /// call falls through to the native placeholder and its usage error.
    fn try_evaluate_assert_raises(
        &mut self,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        use crate::interpreter::builtins::assertions;

        let mut values = Vec::with_capacity(arguments.len());
        for argument in arguments {
            match argument {
                Argument::Positional(expr) | Argument::Block(expr) => {
                    values.push(self.evaluate(expr)?)
                }
                Argument::Named(_) => return Ok(None),
            }
        }
        let Some((fragment, block)) = assertions::assert_raises_args(values) else {
            return Ok(None);
        };
        assertions::clear_assertion_failed();
        let outcome = self.call_value(block, Vec::new(), span);
        assertions::judge_raised(outcome, fragment.as_deref(), span).map(Some)
    }

    fn try_evaluate_factory_call(
        &mut self,
        method: &str,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        use crate::interpreter::builtins::factories;

        let mut arg_values = Vec::new();
        for arg in arguments {
            match arg {
                Argument::Positional(expr) | Argument::Block(expr) => {
                    arg_values.push(self.evaluate(expr)?);
                }
                Argument::Named(_) => return Ok(None),
            }
        }

        factories::call(method, &arg_values, span, &mut |callee, args| {
            self.call_value(callee, args, span)
        })
        .transpose()
    }

    fn try_evaluate_grouped(
        &mut self,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        use crate::interpreter::builtins::model::batch;

        if arguments.len() != 1 {
            return Ok(None);
        }
        let block_expr = match &arguments[0] {
            Argument::Block(e) | Argument::Positional(e) => e,
            _ => return Ok(None),
        };
        let block = self.evaluate(block_expr)?;
        if !matches!(
            block,
            Value::Function(_) | Value::NativeFunction(_) | Value::VmClosure(_)
        ) {
            return Ok(None);
        }

        let coalesce = batch::should_coalesce(
            crate::interpreter::builtins::template::is_dev_mode(),
            crate::interpreter::builtins::test_server::is_test_runner_process(),
        );
        batch::with_grouped_block(
            coalesce,
            || self.call_value(block, Vec::new(), span),
            |e| RuntimeError::General {
                message: format!("grouped: failed to flush queries: {}", e),
                span,
            },
        )
        .map(Some)
    }

    /// Implement `respond_to(req, block_or_hash)` — Ruby-style content negotiation.
    ///
    /// Two argument forms:
    /// - DSL:  `respond_to(req, fn(format) { format.html(...); ... })`
    /// - Hash: `respond_to(req, {"html": fn() ..., "json": fn() ...})`
    ///
    /// Returns `Ok(Some(response))` on success, `Ok(None)` if signature doesn't
    /// match (so the caller can fall through to normal dispatch).
    fn try_evaluate_respond_to(
        &mut self,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        // Anything but `(request, block or hash)` is the placeholder's to refuse.
        let [Argument::Positional(req), Argument::Positional(second) | Argument::Block(second)] =
            arguments
        else {
            return Ok(None);
        };
        let req = self.evaluate(req)?;
        let second = self.evaluate(second)?;
        crate::interpreter::builtins::respond_to::run(&req, &second, span, |callee, args| {
            self.call_value(callee, args, span)
        })
        .map(Some)
    }

    /// SEC-013b: when `render_json` is called with an `Instance` whose class
    /// declares its own `def as_json`, dispatch the user method first and
    /// forward the resulting Hash to `render_json` instead of the raw
    /// instance. This is the auto-dispatch the SEC-013a documented
    /// convention couldn't deliver — the native `render_json` closure has
    /// no `&mut Interpreter` handle, so this interception lives at the
    /// call-evaluation layer where one is in scope.
    ///
    /// Returns `Ok(None)` to fall through to the default builtin in three
    /// cases: no arguments, first arg isn't a Soli `Value::Instance`, or
    /// the instance's class doesn't define `as_json`. Existing
    /// `render_json(hash_or_array)` callers and `render_json(user)`
    /// callers on classes without an override are untouched.
    fn try_evaluate_render_json_with_as_json(
        &mut self,
        arguments: &[Argument],
        span: Span,
    ) -> RuntimeResult<Option<Value>> {
        if arguments.is_empty() {
            return Ok(None);
        }
        // Bail out *before* evaluating anything if this isn't a shape we
        // handle. Named/spread/block arguments fall through to normal
        // dispatch, which will evaluate them itself.
        if !arguments
            .iter()
            .all(|a| matches!(a, Argument::Positional(_)))
        {
            return Ok(None);
        }

        // From here on the arguments are evaluated exactly once and this
        // function MUST return `Some(..)`. Returning `None` after evaluating
        // would send `evaluate_call` down the normal dispatch path, which
        // evaluates the same expressions a second time — and when the first
        // argument is a query builder (`render_json(Post.pluck(...).all)`)
        // that means the database query is issued twice per request. That is
        // exactly what this used to do: it evaluated the first argument to
        // test whether it was an instance, then discarded the value and
        // returned None for everything that wasn't.
        let mut args = Vec::with_capacity(arguments.len());
        for arg in arguments {
            if let Argument::Positional(e) = arg {
                args.push(self.evaluate(e)?);
            }
        }

        // SEC-013b: `render_json(instance)` dispatches through a user-defined
        // `def as_json` on the instance's class when there is one.
        let as_json_method = match &args[0] {
            Value::Instance(instance) => instance.borrow().class.find_method("as_json"),
            _ => None,
        };
        if let (Some(as_json_method), Value::Instance(instance)) = (as_json_method, args[0].clone())
        {
            let mut bound_env = Environment::for_call(as_json_method.closure.clone());
            bound_env.define("this".to_string(), Value::Instance(instance));
            let bound = crate::interpreter::value::Function {
                name: as_json_method.name.clone(),
                params: as_json_method.params.clone(),
                body: as_json_method.body.clone(),
                closure: Rc::new(RefCell::new(bound_env)),
                is_method: true,
                span: as_json_method.span,
                defined_at: as_json_method.defined_at,
                ..Default::default()
            };
            args[0] = self.call_value(Value::Function(Rc::new(bound)), Vec::new(), span)?;
        }

        let render_json_val = self
            .environment
            .borrow()
            .get("render_json")
            .ok_or_else(|| RuntimeError::General {
                message: "render_json builtin missing from environment".to_string(),
                span,
            })?;
        let result = self.call_value(render_json_val, args, span)?;
        Ok(Some(result))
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

    /// Call a value with both positional and named arguments.
    pub(crate) fn call_value_with_named(
        &mut self,
        callee: Value,
        positional_args: Vec<Value>,
        mut named_args: HashMap<String, Value>,
        mut block_arg: Option<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        match callee {
            Value::Function(func) => {
                // Filter out block parameters from the regular params for arity calculation
                let non_block_params: Vec<_> =
                    func.params.iter().filter(|p| !p.is_block_param).collect();
                let required_arity = non_block_params
                    .iter()
                    .filter(|p| p.default_value.is_none())
                    .count();
                let full_arity = non_block_params.len();

                let param_names: Vec<String> =
                    non_block_params.iter().map(|p| p.name.clone()).collect();

                // Find block parameter if any
                let block_param_index = func.params.iter().position(|p| p.is_block_param);
                let block_param_name = block_param_index.map(|i| func.params[i].name.clone());

                // Check for unknown named arguments
                for name in named_args.keys() {
                    if !param_names.contains(name) {
                        return Err(RuntimeError::undefined_variable_hinted(
                            name.clone(),
                            span,
                            crate::error::Hint::ready(crate::error::suggest::best_match(
                                name,
                                &param_names,
                            )),
                        ));
                    }
                }

                // Without a `&block` parameter, a block fills the last
                // parameter when no argument did, and is dropped otherwise:
                // the VM's rule too (`vm_calls::block_parameter`). It used to
                // be dropped always, so `with_cb() do … end` on
                // `def with_cb(cb)` was an arity error here and ran there.
                if block_param_name.is_none() {
                    if let Some(block_val) = block_arg.take() {
                        let target = crate::vm::vm_calls::block_parameter(
                            param_names.len(),
                            None,
                            positional_args.len(),
                            |index| named_args.contains_key(&param_names[index]),
                        );
                        if let Some(index) = target {
                            named_args.insert(param_names[index].clone(), block_val);
                        }
                    }
                }

                // Build final argument list
                let mut final_args = Vec::new();
                let mut used_params = std::collections::HashSet::new();

                // Add positional arguments
                for (i, arg_val) in positional_args.iter().enumerate() {
                    if i < param_names.len() {
                        final_args.push(arg_val.clone());
                        used_params.insert(param_names[i].clone());
                    } else {
                        return Err(RuntimeError::wrong_arity(
                            full_arity,
                            positional_args.len() + named_args.len(),
                            span,
                        ));
                    }
                }

                // Fill in named arguments and defaults
                for (i, param_name) in param_names.iter().enumerate() {
                    if used_params.contains(param_name) {
                        continue;
                    }

                    if let Some(named_val) = named_args.get(param_name) {
                        final_args.push(named_val.clone());
                    } else if let Some(default_expr) = func.param_default_value(i) {
                        let default_value =
                            self.evaluate_param_default(&func, default_expr, None, &final_args)?;
                        final_args.push(default_value);
                    } else {
                        return Err(RuntimeError::wrong_arity(
                            required_arity,
                            final_args.len(),
                            span,
                        ));
                    }
                }

                // Handle block argument - bind to block parameter if exists
                if let Some(ref block_param) = block_param_name {
                    if let Some(block_val) = block_arg {
                        // Add block as a named argument for the block parameter
                        let block_idx = func
                            .params
                            .iter()
                            .position(|n| n.name == *block_param)
                            .unwrap();
                        if block_idx < final_args.len() {
                            final_args[block_idx] = block_val;
                        } else {
                            final_args.push(block_val);
                        }
                    } else if !named_args.contains_key(block_param) {
                        // Block param exists but no block was passed
                        // This is OK - block will be nil/null
                        final_args.push(Value::Null);
                    }
                }

                self.call_function(&func, final_args)
            }

            Value::NativeFunction(native) => {
                let mut all_args = positional_args.clone();

                // Ruby-style: trailing named arguments collapse into a single
                // trailing hash positional arg. This lets native DSL helpers
                // accept keyword-style calls (`transition from: X, to: Y`),
                // mirroring the class-body desugaring in `execute_class`. Keys
                // are accessed by name by the receiver, so HashMap order is fine.
                if !named_args.is_empty() {
                    let mut pairs = crate::interpreter::value::HashPairs::default();
                    for (key, value) in &named_args {
                        pairs.insert(HashKey::String(key.clone().into()), value.clone());
                    }
                    all_args.push(Value::Hash(Rc::new(RefCell::new(pairs))));
                }

                // Add block argument as last positional arg for native functions
                if let Some(block_val) = block_arg {
                    all_args.push(block_val);
                }

                // `Xml.build(…) do |root| … end`, `node.add(…) do |child| … end`.
                if crate::interpreter::builtins::xml::block::takes_block(&native.name) {
                    return self.call_xml_block_native(&native, all_args, span);
                }

                // `step("Given …") do … end` in a spec. Matched on the value, not
                // the name: an application's own `step` is called as written.
                if native.vm_special == crate::interpreter::value::NativeSpecial::Step {
                    if let Some((text, block)) =
                        crate::interpreter::builtins::test_report::step_args(all_args.clone())
                    {
                        return crate::interpreter::builtins::test_report::run_step(
                            text,
                            block,
                            |block| self.call_value(block, Vec::new(), span),
                        );
                    }
                }

                if all_args.len() != native.arity.unwrap_or(all_args.len()) {
                    return Err(RuntimeError::wrong_arity(
                        native.arity.unwrap_or(0),
                        all_args.len(),
                        span,
                    ));
                }

                // Set current env so `defined()` can inspect the scope chain
                let _current_env = crate::interpreter::executor::variables::set_current_env(
                    self.environment.clone(),
                );
                // Wrap the call in a flamegraph `Fn` span when the native
                // is on the request-path whitelist (render, redirect, …).
                // Otherwise no-op so cheap builtins (`len`, `str`, …) don't
                // flood the chart from inside iteration loops.
                let _native_span = crate::serve::span_log::maybe_instrument_native(&native.name);
                let all_args = self.native_text_args(&native, all_args, span)?;
                let result =
                    (native.func)(&all_args).map_err(|msg| RuntimeError::from_native(msg, span))?;
                drop(_native_span);

                Ok(result)
            }

            Value::Class(class) => {
                self.instantiate_class(&class, positional_args, named_args, span)
            }

            Value::Instance(inst) => {
                // Callable instance. The method is taken out first: matching
                // on `inst.borrow()` would keep the instance borrowed while
                // `call` runs, and a `call` that sets a field would panic.
                let call = inst.borrow().get_method("call");
                match call {
                    Some(method) => match method {
                        Value::Function(func) => {
                            let required_arity = func.arity();
                            let full_arity = func.full_arity();

                            let param_names: Vec<String> =
                                func.params.iter().map(|p| p.name.clone()).collect();

                            for name in named_args.keys() {
                                if !param_names.contains(name) {
                                    return Err(RuntimeError::undefined_variable_hinted(
                                        name.clone(),
                                        span,
                                        crate::error::Hint::ready(
                                            crate::error::suggest::best_match(name, &param_names),
                                        ),
                                    ));
                                }
                            }

                            let mut method_args = vec![Value::Instance(inst.clone())];
                            let mut used_params = std::collections::HashSet::new();

                            for (i, arg_val) in positional_args.iter().enumerate() {
                                if i + 1 < param_names.len() {
                                    method_args.push(arg_val.clone());
                                    used_params.insert(param_names[i + 1].clone());
                                } else {
                                    return Err(RuntimeError::wrong_arity(
                                        full_arity,
                                        positional_args.len() + named_args.len() + 1,
                                        span,
                                    ));
                                }
                            }

                            for (i, param_name) in param_names.iter().enumerate() {
                                if i == 0 {
                                    continue;
                                }
                                if used_params.contains(param_name) {
                                    continue;
                                }
                                if let Some(named_val) = named_args.get(param_name) {
                                    method_args.push(named_val.clone());
                                } else if let Some(default_expr) = func.param_default_value(i) {
                                    let this = Value::Instance(inst.clone());
                                    let default_value = self.evaluate_param_default(
                                        &func,
                                        default_expr,
                                        Some(this),
                                        &method_args,
                                    )?;
                                    method_args.push(default_value);
                                } else {
                                    return Err(RuntimeError::wrong_arity(
                                        required_arity,
                                        method_args.len() - 1,
                                        span,
                                    ));
                                }
                            }

                            self.call_function(&func, method_args)
                        }
                        _ => Err(RuntimeError::type_error(
                            "callable object method is not a function",
                            span,
                        )),
                    },
                    _ => Err(RuntimeError::type_error("instance is not callable", span)),
                }
            }

            Value::Super(superclass) => {
                // Super constructor call
                let this_val =
                    self.environment.borrow().get("this").ok_or_else(|| {
                        RuntimeError::type_error("'super' outside of class", span)
                    })?;

                let instance = match this_val {
                    Value::Instance(inst) => inst,
                    _ => return Err(RuntimeError::type_error("'super' outside of class", span)),
                };

                // The nearest constructor up from the superclass, native ones
                // included — `super(message)` in an `Error` subclass reaches
                // `Error`'s.
                self.run_constructor(&instance, &superclass, positional_args, named_args, span)?;

                Ok(Value::Null)
            }

            Value::Method(method) => {
                let mut args = positional_args;
                // Ruby-style: trailing named arguments collapse into a single
                // trailing hash positional arg, mirroring the NativeFunction
                // arm above. Built-in method receivers (QueryBuilder chaining,
                // `.time_bucket("1h", avg: "value")`, …) read the keys by name.
                if !named_args.is_empty() {
                    let mut pairs = crate::interpreter::value::HashPairs::default();
                    for (key, value) in &named_args {
                        pairs.insert(HashKey::String(key.clone().into()), value.clone());
                    }
                    args.push(Value::Hash(Rc::new(RefCell::new(pairs))));
                }
                // Forward block argument as last positional arg for method calls
                if let Some(block_val) = block_arg {
                    args.push(block_val);
                }
                self.call_method(method, args, span)
            }

            _ => Err(RuntimeError::type_error(
                format!("{} is not callable", callee.type_name()),
                span,
            )),
        }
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

                while arguments.len() < full_arity {
                    if block_index == Some(arguments.len()) {
                        arguments.push(Value::Null);
                    } else if let Some(default_expr) = func.param_default_value(arguments.len()) {
                        let default_value =
                            self.evaluate_param_default(&func, default_expr, None, &arguments)?;
                        arguments.push(default_value);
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
                // See call_value_with_named above — same whitelist gating.
                let _native_span = crate::serve::span_log::maybe_instrument_native(&native.name);
                let arguments = self.native_text_args(&native, arguments, span)?;
                let result = (native.func)(&arguments)
                    .map_err(|msg| RuntimeError::from_native(msg, span))?;
                drop(_native_span);

                Ok(result)
            }

            Value::Class(class) => {
                self.instantiate_class(&class, arguments, std::collections::HashMap::new(), span)
            }

            Value::Method(method) => self.call_method(method, arguments, span),

            // A bytecode function reached from a tree-walked AST fragment —
            // a concern hook body calling an application helper under `--vm`.
            // Run it in a VM seeded with the same globals the fragment sees.
            // Only reachable when this interpreter was built by
            // `for_vm_fragment`; a standalone interpreter never holds one.
            Value::VmClosure(closure) => {
                let Some(globals) = self.vm_globals.clone() else {
                    // A function the VM built (an app file it loaded): run
                    // on the thread's pooled VM, which holds the worker's
                    // globals.
                    return crate::vm::ambient::with_vm(|vm| {
                        vm.call_value_direct(Value::VmClosure(closure), &arguments, span)
                    });
                };
                let mut vm = crate::vm::Vm::new();
                vm.globals = (*globals).clone().into();
                vm.call_value_direct(Value::VmClosure(closure), &arguments, span)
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

fn is_model_instance(value: &Value) -> bool {
    matches!(value, Value::Instance(inst) if inst.borrow().class.is_model_subclass())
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
