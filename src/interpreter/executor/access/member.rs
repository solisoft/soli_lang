//! Member access evaluation (obj.property).

use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::Expr;
use crate::error::RuntimeError;
use crate::interpreter::builtins::i18n::helpers as i18n_helpers;
use crate::interpreter::builtins::model::crud::json_doc_to_instance;
use crate::interpreter::builtins::model::get_relation;
use crate::interpreter::builtins::model::is_translated_field;
use crate::interpreter::builtins::model::relations::RelationType;
use crate::interpreter::builtins::model::uploaders::get_uploader;
use crate::interpreter::builtins::model::value_to_json;
use crate::interpreter::environment::Environment;
use crate::interpreter::executor::{Interpreter, RuntimeResult};
use crate::interpreter::value::{Class, Function, Instance, NativeFunction, Value, ValueMethod};
use crate::span::Span;

/// Wrap a user-defined Soli function as a NativeFunction bound to a receiver
/// value. Used to dispatch `Int.class_eval do define_method(:foo) { ... } end`-
/// style methods on primitive types: when `3.foo` is evaluated, the per-type
/// accessor in this file looks up the method in the user-method overlay and
/// returns one of these wrappers so the existing call pipeline can invoke it.
///
/// The wrapper builds a fresh environment parented to the function's closure,
/// binds `this` and `self` to the receiver, binds positional args to params,
/// then runs the body via a default `Interpreter`.
/// The names a bare `hash.name` reads as a builtin method when the hash has no
/// such key (a key always wins: `{"size": 2048}.size` is 2048). Any other
/// absent name is `null`. A call `hash.name(…)` resolves these names to the
/// method even when the key exists (`hash_callee_value`). The ONE list,
/// shared by the tree-walker (`hash_member_access`) and the VM
/// (`op_get_property`): the VM used to answer a method for every absent key,
/// so `if record._errors` was true on a hash with no `_errors` and a
/// successful update took the error branch (2.6.2).
pub(crate) fn is_hash_method_name(name: &str) -> bool {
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
            | "shift"
            | "flatten"
            | "values_at"
            | "key"
            | "has_value?"
            | "value?"
            | "to_h"
            | "keep_if"
            | "delete_if"
            | "update"
            | "all?"
            | "any?"
            | "assoc"
            | "rassoc"
            | "fetch_values"
            | "each_key"
            | "each_value"
    )
}

pub(crate) fn bind_user_method_to_receiver(receiver: Value, func: Rc<Function>) -> Value {
    let name = format!("primitive::{}", func.name);
    // Arity is set from the user function's param count so the auto-invoke
    // logic (`is_zero_arg_builtin_method` / `try_auto_invoke`) treats a 0-arg
    // user method as "callable without parens" — matching the existing builtin
    // auto-invoke semantics for `.upcase`, `.length`, etc.
    let arity = Some(func.params.len());
    Value::NativeFunction(NativeFunction::new(
        name,
        arity,
        move |args: &[Value]| -> Result<Value, String> {
            let call_env = Environment::for_call_of(&func);
            let mut env_inner = call_env;
            env_inner.define("this".to_string(), receiver.clone());
            env_inner.define("self".to_string(), receiver.clone());
            for (param, value) in func.params.iter().zip(args) {
                env_inner.define(param.name.clone(), value.clone());
            }
            let env_rc = Rc::new(RefCell::new(env_inner));
            let env_clone = env_rc.borrow().clone();

            let mut interp = Interpreter::for_bound_body();
            // COUVERTURE : ce corps appartient au fichier QUI LE DECLARE.
            //
            // L'interpreteur cree ici est NEUF — pile d'appel vide,
            // `current_source_path` a `None`. Sans ce report, aucune ligne
            // d'un corps de scope (`scope("for_x", fn(...) { ... })`) n'etait
            // jamais imputee a quoi que ce soit : le scope pouvait etre appele
            // des centaines de fois et ses lignes restaient a zero hit, dans
            // tous les modeles et tous les projets.
            if let Some(ref declaring_file) = func.source_path {
                interp.current_source_path = Some(std::path::PathBuf::from(declaring_file));
            }
            match interp.execute_block(&func.body, env_clone) {
                Ok(crate::interpreter::executor::ControlFlow::Return(v)) => Ok(v),
                Ok(crate::interpreter::executor::ControlFlow::Normal(v)) => Ok(v),
                Ok(crate::interpreter::executor::ControlFlow::Continue)
                | Ok(crate::interpreter::executor::ControlFlow::Break) => Ok(Value::Null),
                Ok(crate::interpreter::executor::ControlFlow::Throw(e)) => {
                    Err(format!("Exception in user method: {}", e))
                }
                Err(e) => Err(format!("Error in user method: {}", e)),
            }
        },
    ))
}

/// Bind a class's native method to an instance: the returned wrapper
/// prepends the receiver as the first argument before delegating, which is
/// the calling convention native instance methods expect (e.g.
/// `DateTime.year` reads `args[0]` as the instance). Shared by the
/// tree-walker (`instance_member_access`) and the VM (`op_get_property`).
///
/// The underlying method's auto-invoke flag is preserved so variadic
/// zero-or-optional-arg methods (e.g. `save`, which is `None`-arity to
/// allow `save({...})`) still fire on bare `inst.save`. Without this the
/// wrapper defaults to non-auto-invocable and `c.save` returns the function
/// value instead of calling it.
pub(crate) fn bind_native_method_to_instance(
    inst: &Rc<RefCell<Instance>>,
    class_name: &str,
    name: &str,
    native_method: &Rc<NativeFunction>,
) -> Value {
    let native_method_clone = native_method.clone();
    let instance_clone = inst.clone();
    let wrapper = NativeFunction::new_with_auto(
        format!("{}.{}", class_name, name),
        native_method.arity,
        native_method.is_auto_invocable,
        move |args| {
            let mut new_args = vec![Value::Instance(instance_clone.clone())];
            new_args.extend(args.iter().cloned());
            (native_method_clone.func)(&new_args)
        },
    );
    Value::NativeFunction(wrapper)
}

/// Invoke a native instance method with the receiver prepended, without
/// allocating a bound `NativeFunction` wrapper.
///
/// Native instance methods use the calling convention `args[0] = receiver`
/// (see `bind_native_method_to_instance`). Direct call sites
/// (`obj.method(args)`, `super.method(args)`) go through this helper so they
/// skip the per-call wrapper allocation; method-as-value access
/// (`m = obj.method`) still uses the binder above.
///
/// Arity is **not** checked here — callers validate the user-facing argc
/// (excluding the receiver) against `native.arity`, matching the bound
/// wrapper's arity semantics.
#[inline]
/// Native instance methods receive the receiver as `args[0]`, so the call has to
/// materialise `[this, ..user_args]` somewhere.
///
/// That "somewhere" used to be a fresh heap allocation on **every** instance
/// method call — `dt.year()`, `s.upcase()`, `d.total_seconds()`. Since
/// `NativeFn` now takes a slice, the common case can build the argument list in
/// a stack array instead and hand out a borrow of it. 560 of the 565
/// fixed-arity natives take three arguments or fewer, so the spill path below
/// is genuinely rare.
pub(crate) fn call_native_instance_method(
    inst: &Rc<RefCell<Instance>>,
    native: &NativeFunction,
    user_args: &[Value],
) -> Result<Value, String> {
    const INLINE_ARGS: usize = 3;
    if user_args.len() <= INLINE_ARGS {
        let n = user_args.len();
        // `Value::Null` is a unit variant, so this initialiser is free and the
        // overwrites below drop nothing.
        let mut buf = [Value::Null, Value::Null, Value::Null, Value::Null];
        buf[0] = Value::Instance(inst.clone());
        for (slot, arg) in buf[1..=n].iter_mut().zip(user_args) {
            *slot = arg.clone();
        }
        return (native.func)(&buf[..=n]);
    }
    let mut args = Vec::with_capacity(user_args.len() + 1);
    args.push(Value::Instance(inst.clone()));
    args.extend_from_slice(user_args);
    (native.func)(&args)
}

/// Bind a Model subclass's native static method to the class value: model
/// statics (`User.create`, `User.where`, …) expect the class as `args[0]`
/// so they can resolve the collection. Shared by the tree-walker
/// (`class_member_access`) and the VM (`op_get_property`).
pub(crate) fn bind_native_static_to_model_class(
    class_val: &Value,
    name: &str,
    native_method: &Rc<NativeFunction>,
) -> Value {
    let class_val = class_val.clone();
    let original_func = native_method.func.clone();
    let method_name = name.to_string();
    let bound_func = NativeFunction::new_with_auto(
        format!("bound_{}", name),
        None, // Variadic - don't check arity at VM level
        native_method.is_auto_invocable,
        move |args| {
            // Columnar models have no document API — reject the inherited
            // document statics here (the one choke point shared by the
            // tree-walker and the VM) with an honest pointer at the
            // columnar surface.
            if let Value::Class(c) = &class_val {
                if crate::interpreter::builtins::model::columnar::is_document_api_method(
                    &method_name,
                ) && crate::interpreter::builtins::model::is_columnar_model(&c.name)
                {
                    return Err(
                        crate::interpreter::builtins::model::columnar::
                            columnar_no_document_api_error(&c.name, &method_name),
                    );
                }
            }
            let mut full_args = vec![class_val.clone()];
            full_args.extend_from_slice(args);
            original_func(&full_args)
        },
    );
    Value::NativeFunction(bound_func)
}

/// Class-level `method_missing` as a bound native so `UserMailer.welcome(user)`
/// works from both engines. The body still runs on a fresh tree-walker (it
/// needs `&mut Interpreter`); the important part is the VM no longer demotes
/// the whole handler just to reach this wrapper.
/// Bind an instance `method_missing`'s parameters. The first is the method
/// name. A last parameter named `args` (after at least the name) receives every
/// remaining argument as an array, like the class-level form, so a catch-all can
/// take any arity. Any other parameter the call did not supply is `nil` rather
/// than left unbound.
fn bind_instance_method_missing_params(
    env: &mut Environment,
    params: &[crate::ast::stmt::Parameter],
    mm_args: &[Value],
) {
    for (i, param) in params.iter().enumerate() {
        let value = if i > 0 && i + 1 == params.len() && param.name == "args" {
            Value::Array(Rc::new(RefCell::new(
                mm_args[1.min(mm_args.len())..].to_vec(),
            )))
        } else {
            mm_args.get(i).cloned().unwrap_or(Value::Null)
        };
        env.define(param.name.clone(), value);
    }
}

pub(crate) fn bind_class_method_missing(
    class: &Class,
    class_val: &Value,
    name: &str,
) -> Option<Value> {
    let mm_method = class.find_static_method("method_missing")?;
    let class_val = class_val.clone();
    let class_name = class.name.clone();
    let method_name = name.to_string();
    Some(Value::NativeFunction(NativeFunction::new(
        format!("{}.method_missing", class_name),
        None,
        move |args: &[Value]| -> Result<Value, String> {
            let mm_args = [
                Value::String(method_name.clone().into()),
                Value::Array(Rc::new(RefCell::new(args.to_vec()))),
            ];
            let mut env_inner = Environment::for_call_of(&mm_method);
            env_inner.define("this".to_string(), class_val.clone());
            env_inner.define("self".to_string(), class_val.clone());
            for (i, param) in mm_method.params.iter().enumerate() {
                let value = mm_args.get(i).cloned().unwrap_or(Value::Null);
                env_inner.define(param.name.clone(), value);
            }
            let env_clone = env_inner.clone();
            let mut interpreter = Interpreter::for_bound_body();
            // COUVERTURE : reporter le fichier QUI DECLARE la fonction.
            // L'interpreteur cree ici est neuf — pile vide, `current_source_path`
            // a `None` — si bien qu'aucune ligne de ce corps n'etait imputee a un
            // fichier, quel que soit le nombre d'appels.
            if let Some(ref declaring_file) = mm_method.source_path {
                interpreter.current_source_path = Some(std::path::PathBuf::from(declaring_file));
            }
            match interpreter.execute_block(&mm_method.body, env_clone) {
                Ok(crate::interpreter::executor::ControlFlow::Return(v)) => Ok(v),
                Ok(crate::interpreter::executor::ControlFlow::Normal(v)) => Ok(v),
                Ok(crate::interpreter::executor::ControlFlow::Continue)
                | Ok(crate::interpreter::executor::ControlFlow::Break) => Ok(Value::Null),
                Ok(crate::interpreter::executor::ControlFlow::Throw(e)) => {
                    Err(format!("Exception in method_missing: {}", e))
                }
                Err(e) => Err(format!("Error in method_missing: {}", e)),
            }
        },
    )))
}

/// Auto-generated method on a model with `uploader(field, ...)`. Maps a
/// member name like `attach_photo` to `(UploaderMethod::Attach, "photo")`,
/// `photo_url` to `(UploaderMethod::Url, "photo")`, etc. Returns `None` if
/// the name doesn't fit any uploader-method pattern.
///
/// We don't validate the field exists here — the caller does that with
/// `get_uploader(class_name, field)` so a method like `attach_xyz` on a
/// model with no `xyz` uploader falls through to normal lookup.
#[derive(Debug, Clone, Copy)]
pub(crate) enum UploaderMethod {
    Attach,
    Detach,
    Url,
    Urls,
}

/// `hash[key]` when `hash` is a Hash holding that string key.
fn hash_at(hash: &Value, key: &str) -> Option<Value> {
    match hash {
        Value::Hash(pairs) => pairs
            .borrow()
            .get(&crate::interpreter::value::HashKey::String(key.into()))
            .cloned(),
        _ => None,
    }
}

pub(crate) fn parse_uploader_method_name(name: &str) -> Option<(UploaderMethod, &str)> {
    if let Some(field) = name.strip_prefix("attach_") {
        return Some((UploaderMethod::Attach, field));
    }
    if let Some(field) = name.strip_prefix("detach_") {
        return Some((UploaderMethod::Detach, field));
    }
    if let Some(field) = name.strip_suffix("_urls") {
        return Some((UploaderMethod::Urls, field));
    }
    if let Some(field) = name.strip_suffix("_url") {
        return Some((UploaderMethod::Url, field));
    }
    None
}

/// A model instance's uploader method, as a call to the app helper it
/// forwards to: `attach_<field>(file)` → `attach_upload`, `detach_<field>`
/// → `detach_upload`, `<field>_url` / `<field>_urls` → `upload_url`. Returns
/// the kind, the field and the helper's name; the engine looks the helper up
/// in its own globals (see [`uploader_helper_missing`]) and calls it with
/// [`uploader_helper_args`].
pub(crate) fn uploader_call(
    method_name: &str,
    span: Span,
) -> RuntimeResult<(UploaderMethod, &str, &'static str)> {
    let (kind, field) = parse_uploader_method_name(method_name).ok_or_else(|| {
        RuntimeError::type_error(
            format!("'{}' is not a recognized uploader method", method_name),
            span,
        )
    })?;
    let helper_name = match kind {
        UploaderMethod::Attach => "attach_upload",
        UploaderMethod::Detach => "detach_upload",
        UploaderMethod::Url | UploaderMethod::Urls => "upload_url",
    };
    Ok((kind, field, helper_name))
}

/// The error for an uploader method whose app helper is not defined.
pub(crate) fn uploader_helper_missing(
    method_name: &str,
    helper_name: &str,
    span: Span,
) -> RuntimeError {
    RuntimeError::type_error(
        format!(
            "uploader method '{}' requires the '{}' helper to be defined \
             (see app/controllers/support.sl)",
            method_name, helper_name
        ),
        span,
    )
}

/// The arguments an uploader method passes its helper: the record, the
/// field, then the file (`attach_`, required) or the optional blob id.
pub(crate) fn uploader_helper_args(
    kind: UploaderMethod,
    field: &str,
    record: Value,
    arguments: Vec<Value>,
    span: Span,
) -> RuntimeResult<Vec<Value>> {
    let mut forwarded: Vec<Value> = Vec::with_capacity(arguments.len() + 2);
    forwarded.push(record);
    forwarded.push(Value::String(field.to_string().into()));
    match kind {
        UploaderMethod::Attach => {
            if arguments.len() != 1 {
                return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
            }
            forwarded.extend(arguments);
        }
        UploaderMethod::Detach | UploaderMethod::Url | UploaderMethod::Urls => {
            if arguments.len() > 1 {
                return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
            }
            forwarded.push(arguments.into_iter().next().unwrap_or(Value::Null));
        }
    }
    Ok(forwarded)
}

pub(crate) fn parse_dynamic_finder(name: &str) -> Result<(Vec<String>, usize), String> {
    let prefix = "find_by_";
    if !name.starts_with(prefix) {
        return Err("not a dynamic finder".to_string());
    }
    let rest = &name[prefix.len()..];
    if rest.is_empty() {
        return Err("find_by_ requires at least one attribute".to_string());
    }
    let attributes: Vec<String> = rest.split("_and_").map(|s: &str| s.to_string()).collect();
    if attributes.is_empty() {
        return Err("find_by_ requires at least one attribute".to_string());
    }
    Ok((attributes.clone(), attributes.len()))
}

/// `User.find_by_email(value)` — the same lookup as `User.find_by("email",
/// value)`, including a SQL connection, an STI `type` scope and `grouped()`.
/// `None` when `name` is not a dynamic finder, so the caller falls through to
/// `method_missing`. A static the class defines itself is resolved before this.
pub(crate) fn dynamic_finder_value(
    class: &Rc<crate::interpreter::value::Class>,
    name: &str,
) -> Option<Value> {
    if !class.is_model_subclass() {
        return None;
    }
    let (attributes, arity) = parse_dynamic_finder(name).ok()?;
    let class_rc = Rc::clone(class);
    let finder_name = name.to_string();
    Some(Value::NativeFunction(NativeFunction::new(
        name,
        Some(arity),
        move |args: &[Value]| -> Result<Value, String> {
            if args.len() != attributes.len() {
                return Err(format!(
                    "{finder_name} expects {} value(s), got {}",
                    attributes.len(),
                    args.len()
                ));
            }
            for attr in &attributes {
                crate::interpreter::builtins::model::validate_field_name(attr, &finder_name)?;
            }
            let mut pairs = Vec::with_capacity(attributes.len());
            for (attr, value) in attributes.iter().zip(args.iter()) {
                pairs.push((attr.clone(), value_to_json(value)?));
            }
            crate::interpreter::builtins::model::core::find_first_by_fields(
                &class_rc, &pairs, false,
            )
        },
    )))
}

impl Interpreter {
    /// Evaluate safe navigation: object&.name (returns null if object is null)
    pub(crate) fn evaluate_safe_member(
        &mut self,
        object: &Expr,
        name: &str,
        span: Span,
    ) -> RuntimeResult<Value> {
        let obj_val = self.evaluate(object)?;
        self.check_private_access(object, &obj_val, name, span)?;
        if matches!(obj_val, Value::Null) {
            return Ok(Value::Null);
        }
        self.evaluate_member_on_value(obj_val, name, span)
    }

    /// Evaluate member access expression: object.name
    /// `receiver.name` where `name` is a restricted method. A private one only
    /// `self` may call — `@name`, `this.name`, or the bare `name` inside the
    /// class. A protected one, also code running in an instance of the
    /// declaring class or a subclass, on any receiver. The rest is refused.
    pub(crate) fn check_private_access(
        &self,
        object: &crate::ast::Expr,
        obj_val: &Value,
        name: &str,
        span: Span,
    ) -> RuntimeResult<()> {
        if matches!(object.kind, crate::ast::ExprKind::This) {
            return Ok(());
        }
        if let Value::Instance(inst) = obj_val {
            let inst = inst.borrow();
            if let Some((access, defining)) = inst.class.restricted_method(name) {
                let caller = match self.environment.borrow().get("this") {
                    Some(Value::Instance(this)) => Some(this.borrow().class.clone()),
                    _ => None,
                };
                if !access.allows(defining, false, caller.as_deref()) {
                    let is_field = inst.fields.contains_key(name);
                    return Err(RuntimeError::General {
                        message: access.refusal(name, &inst.class.name, is_field),
                        span,
                    });
                }
            }
        }
        Ok(())
    }

    pub(crate) fn evaluate_member(
        &mut self,
        object: &Expr,
        name: &str,
        span: Span,
    ) -> RuntimeResult<Value> {
        // In views, `@foo` parses to `this.foo`, but a template has no class
        // context. Rather than erroring with "'this' outside of class", let it
        // fall back to the bare `foo` local — controllers expose their `@ivars`
        // as view locals of the same name (see inject_controller_instance_vars),
        // so `<%= @title %>` resolves just like `<%= title %>`. A missing local
        // yields Null, matching how templates treat other absent locals.
        if matches!(object.kind, crate::ast::ExprKind::This)
            && crate::interpreter::executor::template_lenient_vars_enabled()
            && self.environment.borrow().get("this").is_none()
        {
            let v = self.environment.borrow().get(name).unwrap_or(Value::Null);
            // A controller `@ivar` injected as a view local may hold a
            // `grouped {}` deferred — resolve it before handing it to the view.
            if let Value::Deferred(cell) = &v {
                return crate::interpreter::builtins::model::batch::force(cell)
                    .map_err(|e| RuntimeError::General { message: e, span });
            }
            return Ok(v);
        }
        let obj_val = self.evaluate(object)?;
        self.check_private_access(object, &obj_val, name, span)?;
        // Reading a field off an instance that holds a deferred query result
        // (`@posts`, `this.posts`) forces it, so for-loops/indexing/etc. see
        // materialised data. Producing a deferred via a class/QueryBuilder
        // method (`Post.all`, `where().count`) goes through the non-instance
        // branches below and is left unforced — that's the value being stored.
        let was_instance = matches!(obj_val, Value::Instance(_));
        let result = self.evaluate_member_on_value(obj_val, name, span)?;
        if was_instance {
            if let Value::Deferred(cell) = &result {
                return crate::interpreter::builtins::model::batch::force(cell)
                    .map_err(|e| RuntimeError::General { message: e, span });
            }
        }
        Ok(result)
    }

    /// Shared member access logic on an already-evaluated value.
    pub(crate) fn evaluate_member_on_value(
        &mut self,
        obj_val: Value,
        name: &str,
        span: Span,
    ) -> RuntimeResult<Value> {
        if crate::interpreter::builtins::mock::stubs_active() {
            let stub = match &obj_val {
                Value::Class(class) => {
                    crate::interpreter::builtins::mock::lookup_stub(class, name, false)
                }
                Value::Instance(inst) => crate::interpreter::builtins::mock::lookup_stub(
                    &inst.borrow().class,
                    name,
                    true,
                ),
                _ => None,
            };
            if let Some((Value::Instance(mock), spy)) = stub {
                if !spy {
                    return self.instance_member_access(mock, name, span);
                }
                // A spy: the call is recorded on the Mock, then the real method
                // runs. The original is resolved with the hook off, and the
                // wrapper re-enters the interpreter the way `method_missing`
                // does.
                let original = crate::interpreter::builtins::mock::with_stubs_bypassed(|| {
                    self.evaluate_member_on_value(obj_val.clone(), name, span)
                })?;
                let mock_value = Value::Instance(mock);
                let method_name = name.to_string();
                return Ok(Value::NativeFunction(NativeFunction::new(
                    format!("spy.{}", name),
                    None,
                    move |args: &[Value]| -> Result<Value, String> {
                        crate::interpreter::builtins::mock::record_call(
                            &mock_value,
                            &method_name,
                            args,
                        );
                        // The original carries its own environment: no need to
                        // register every builtin again on each spied call.
                        let mut interpreter = Interpreter::with_environment(Rc::new(RefCell::new(
                            Environment::new(),
                        )));
                        interpreter
                            .call_value(original.clone(), args.to_vec(), Span::new(0, 0, 1, 1))
                            .map_err(|e| e.to_string())
                    },
                )));
            }
        }
        match obj_val {
            // Member access on a `grouped {}` deferred receiver (e.g. a chained
            // `User.find(id).posts`) forces it, then dispatches on the result.
            Value::Deferred(ref cell) => {
                let resolved = crate::interpreter::builtins::model::batch::force(cell)
                    .map_err(|e| RuntimeError::General { message: e, span })?;
                self.evaluate_member_on_value(resolved, name, span)
            }
            Value::Future(future) => {
                let value = Value::Future(future);
                let resolved = value.resolve().map_err(|e| RuntimeError::new(e, span))?;
                // Handle the resolved value without recursing on Future
                match resolved {
                    Value::String(s) => self.string_member_access(name, span, Value::String(s)),
                    Value::Array(arr) => self.array_member_access(name, span, Value::Array(arr)),
                    Value::Hash(_) => {
                        // For Hash, clone the Rc to avoid borrow issues
                        let hash_rc = match &resolved {
                            Value::Hash(h) => h.clone(),
                            _ => unreachable!(),
                        };
                        let hash_ref = hash_rc.clone();
                        self.hash_member_access(&hash_ref, name, span, Value::Hash(hash_rc))
                    }
                    Value::Symbol(ref s) => Self::symbol_member_access(s, name, span),
                    Value::DateTime(ts, zone) => Self::datetime_member_access(ts, zone, name, span),
                    Value::Int(n) => Self::int_member_access(n, name, span),
                    Value::Float(n) => Self::float_member_access(n, name, span),
                    Value::Bool(b) => Self::bool_member_access(b, name, span),
                    Value::Null => Self::null_member_access(name, span),
                    Value::Decimal(d) => Self::decimal_member_access(&d, name, span),
                    Value::Instance(inst) => self.instance_member_access(inst, name, span),
                    Value::Class(_) => {
                        if let Value::Class(class) = &resolved {
                            self.class_member_access(class, name, span, &resolved)
                        } else {
                            unreachable!()
                        }
                    }
                    _ => Err(RuntimeError::no_such_property(
                        resolved.type_name(),
                        name.to_string(),
                        span,
                    )),
                }
            }
            Value::Instance(inst) => self.instance_member_access(inst, name, span),
            Value::Class(ref class) => self.class_member_access(class, name, span, &obj_val),
            Value::Super(ref superclass) => self.super_member_access(superclass, name, span),
            Value::Array(ref _arr) => self.array_member_access(name, span, obj_val),
            Value::Hash(ref hash) => self.hash_member_access(hash, name, span, obj_val.clone()),
            Value::QueryBuilder(_) => self.query_builder_member_access(name, span, obj_val),
            Value::String(ref _s) => self.string_member_access(name, span, obj_val),
            Value::Symbol(ref _s) => Self::symbol_member_access(_s, name, span),
            Value::DateTime(ts, zone) => Self::datetime_member_access(ts, zone, name, span),
            Value::Int(n) => Self::int_member_access(n, name, span),
            Value::Float(n) => Self::float_member_access(n, name, span),
            Value::Bool(b) => Self::bool_member_access(b, name, span),
            Value::Null => Self::null_member_access(name, span),
            Value::Decimal(ref d) => Self::decimal_member_access(d, name, span),
            // Universal methods must work on functions too — they're values like
            // anything else. Without this, defensive view-partial patterns like
            // `type(x) != "function" && !x.nil?` crash because short-circuit
            // isn't in play and `.nil?` hits the catch-all NoSuchProperty.
            Value::Function(_) | Value::NativeFunction(_) => {
                Self::function_member_access(name, span, obj_val.type_name().to_string())
            }
            _ => Err(RuntimeError::no_such_property(
                obj_val.type_name().to_string(),
                name.to_string(),
                span,
            )),
        }
    }

    /// Member access on Function/NativeFunction values. Only the universal
    /// "is this thing x?" predicates make sense — a function has no fields.
    fn function_member_access(name: &str, span: Span, type_name: String) -> RuntimeResult<Value> {
        match name {
            "nil?" => Ok(Value::Bool(false)),
            "blank?" => Ok(Value::Bool(false)),
            "present?" => Ok(Value::Bool(true)),
            "class" => Ok(Value::String("Function".into())),
            "inspect" => Ok(Value::String("<function>".into())),
            _ => Err(RuntimeError::no_such_property(
                type_name,
                name.to_string(),
                span,
            )),
        }
    }

    /// Fetch the target of a polymorphic belongs_to: read `{name}_type` +
    /// `{name}_id` off the record, resolve the model class and collection
    /// from the type string at runtime, and hydrate the row (which resolves
    /// its concrete class from `_id`). Either field missing/null → null,
    /// matching a plain belongs_to with a null FK.
    /// A `belongs_to`, `has_one` or has_and_belongs_to_many read on a SQL
    /// adapter, through the adapter, hydrated into the related model.
    fn fetch_relation_sql(
        &mut self,
        owner_class: &Rc<Class>,
        relation: &crate::interpreter::builtins::model::RelationDef,
        fk: &str,
        span: Span,
    ) -> RuntimeResult<Value> {
        use crate::interpreter::builtins::model::{crud, RelationType};
        let related_class =
            crate::interpreter::builtins::model::get_model_class(&relation.class_name)
                .unwrap_or_else(|| owner_class.clone());
        let fail = |e: String| RuntimeError::new(format!("Error fetching relation: {}", e), span);
        match relation.relation_type {
            RelationType::BelongsTo => Ok(
                match crud::exec_get_sql(&relation.collection, fk).map_err(fail)? {
                    Some(doc) => crud::json_doc_to_instance(&related_class, &doc),
                    None => Value::Null,
                },
            ),
            RelationType::HasOne => {
                let mut qb = crate::interpreter::builtins::model::QueryBuilder::new_with_class(
                    relation.class_name.clone(),
                    relation.collection.clone(),
                    related_class,
                );
                crate::interpreter::builtins::model::relations::seed_relation_filter(
                    &mut qb,
                    relation,
                    serde_json::Value::String(fk.to_string()),
                )
                .map_err(fail)?;
                qb.set_limit(1);
                let rows = crate::interpreter::builtins::model::execute_query_builder(&qb)
                    .force_checked()
                    .and_then(crate::interpreter::builtins::model::raise_if_error_value)
                    .map_err(fail)?;
                Ok(match rows {
                    Value::Array(arr) => arr.borrow().first().cloned().unwrap_or(Value::Null),
                    _ => Value::Null,
                })
            }
            RelationType::HasAndBelongsToMany => {
                let docs = crud::habtm_targets_sql(
                    relation.join_table.as_deref().unwrap_or(""),
                    &relation.foreign_key,
                    relation.association_foreign_key.as_deref().unwrap_or(""),
                    fk,
                    &relation.collection,
                )
                .map_err(fail)?;
                let instances = docs
                    .iter()
                    .map(|doc| crud::json_doc_to_instance(&related_class, doc))
                    .collect();
                Ok(Value::Array(Rc::new(RefCell::new(instances))))
            }
            // has_many returns a builder and a polymorphic target is read by
            // `fetch_polymorphic_target`, both before this point.
            RelationType::HasMany | RelationType::Polymorphic => Ok(Value::Null),
        }
    }

    fn fetch_polymorphic_target(
        &mut self,
        inst: &Rc<RefCell<Instance>>,
        relation: &crate::interpreter::builtins::model::RelationDef,
        name: &str,
        span: Span,
    ) -> RuntimeResult<Value> {
        let type_field = relation
            .polymorphic_type_field
            .clone()
            .unwrap_or_else(|| format!("{}_type", name));

        let (type_value, fk) = {
            let inst_ref = inst.borrow();
            let type_value = match inst_ref.get(&type_field) {
                Some(Value::String(s)) if !s.is_empty() => s.to_string(),
                _ => return Ok(Value::Null),
            };
            let fk = match inst_ref.get(&relation.foreign_key) {
                Some(Value::String(s)) if !s.is_empty() => s.to_string(),
                Some(Value::Int(n)) => n.to_string(),
                _ => return Ok(Value::Null),
            };
            (type_value, fk)
        };

        let target_class = crate::interpreter::builtins::model::get_model_class(&type_value)
            .ok_or_else(|| {
                RuntimeError::new(
                    format!(
                        "polymorphic relation \"{}\": {} == \"{}\" does not name a known model class",
                        name, type_field, type_value
                    ),
                    span,
                )
            })?;
        let collection = crate::interpreter::builtins::model::class_name_to_collection(&type_value);

        if crate::interpreter::builtins::model::crud::collection_is_sql(&collection) {
            return match crate::interpreter::builtins::model::crud::exec_get_sql(&collection, &fk) {
                Ok(Some(doc)) => Ok(
                    crate::interpreter::builtins::model::crud::json_doc_to_instance(
                        &target_class,
                        &doc,
                    ),
                ),
                Ok(None) => Ok(Value::Null),
                Err(e) => Err(RuntimeError::new(
                    format!("Error fetching polymorphic relation \"{}\": {}", name, e),
                    span,
                )),
            };
        }

        let sdbql = format!(
            "FOR doc IN {} FILTER doc._key == @fk LIMIT 1 RETURN doc",
            collection
        );
        let mut bind_vars = std::collections::HashMap::new();
        bind_vars.insert("fk".to_string(), serde_json::Value::String(fk));

        use crate::interpreter::builtins::model::crud::exec_with_auto_collection;
        match exec_with_auto_collection(sdbql, Some(bind_vars), &collection) {
            Ok(results) => {
                if results.is_empty() {
                    Ok(Value::Null)
                } else {
                    Ok(
                        crate::interpreter::builtins::model::crud::json_doc_to_instance(
                            &target_class,
                            &results[0],
                        ),
                    )
                }
            }
            Err(e) => Err(RuntimeError::new(
                format!("Error fetching polymorphic relation \"{}\": {}", name, e),
                span,
            )),
        }
    }

    #[allow(clippy::collapsible_match)]
    pub(crate) fn instance_member_access(
        &mut self,
        inst: Rc<RefCell<Instance>>,
        name: &str,
        span: Span,
    ) -> RuntimeResult<Value> {
        // State machine events / predicates on bare access (`order.pay`,
        // `order.pay!`, `order.paid?`, `order.can_pay?`). Handled up front,
        // before any `inst.borrow()` below, because a firing event takes a
        // `borrow_mut()` and the access machinery below holds shared borrows of
        // the same instance in several places. A real field or user method of
        // the same name takes precedence (checked in the guard / dispatcher).
        {
            let dispatch = {
                let inst_ref = inst.borrow();
                inst_ref.class.is_model_subclass()
                    && !inst_ref.fields.contains_key(name)
                    && inst_ref.class.find_method(name).is_none()
                    && !crate::interpreter::builtins::model::state_machine::machines_for(
                        &inst_ref.class.name,
                    )
                    .is_empty()
            };
            if dispatch {
                if let Some(result) = self.sm_dispatch_on_instance(&inst, name, span)? {
                    return Ok(result);
                }
            }
        }

        // Universal methods on instances
        match name {
            "inspect" => {
                let inst_ref = inst.borrow();
                // An XML handle inspects as its compact `to_xml`.
                if let Some(xml) = crate::interpreter::builtins::xml::value::display(&inst_ref) {
                    return Ok(Value::String(xml.into()));
                }
                if inst_ref.fields.is_empty() {
                    return Ok(Value::String(
                        format!("<{} instance>", inst_ref.class.name).into(),
                    ));
                }
                if crate::interpreter::domain::value_objects_declared()
                    && inst_ref.class.is_value_object()
                {
                    return Ok(Value::String(
                        Value::Instance(inst.clone()).to_string().into(),
                    ));
                }
                let mut s = format!("<{}", inst_ref.class.name);
                let mut first = true;
                for (k, v) in inst_ref.fields.iter() {
                    // Hide _errors when empty
                    if k == "_errors" {
                        if let Value::Array(arr) = v {
                            if arr.borrow().is_empty() {
                                continue;
                            }
                        }
                    }
                    if first {
                        s.push(' ');
                        first = false;
                    } else {
                        s.push_str(",\n ");
                    }
                    s.push_str(k);
                    s.push_str(": ");
                    s.push_str(&Self::inspect_compact(v));
                }
                s.push('>');
                return Ok(Value::String(s.into()));
            }
            "class" => {
                let inst_ref = inst.borrow();
                return Ok(Value::String(inst_ref.class.name.clone().into()));
            }
            "is_a?" => {
                let inst_clone = inst.clone();
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "is_a?",
                    Some(1),
                    move |args: &[Value]| -> Result<Value, String> {
                        if args.len() != 1 {
                            return Err("is_a? expects 1 argument".to_string());
                        }
                        let class_name = match &args[0] {
                            Value::String(s) => s.as_ref(),
                            _ => return Err("is_a? expects a string argument".to_string()),
                        };
                        let inst_ref = inst_clone.borrow();
                        Ok(Value::Bool(inst_ref.class.is_a_name(class_name)))
                    },
                )));
            }
            "nil?" => return Ok(Value::Bool(false)),
            "blank?" => return Ok(Value::Bool(false)),
            "present?" => return Ok(Value::Bool(true)),
            // Metaprogramming: respond_to?
            "respond_to?" => {
                let inst_clone = inst.clone();
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "respond_to?",
                    Some(1),
                    move |args: &[Value]| -> Result<Value, String> {
                        let method_name = match args.first() {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Symbol(s)) => s.clone(),
                            _ => {
                                return Err(
                                    "respond_to? expects a string or symbol argument".to_string()
                                )
                            }
                        };
                        let inst_ref = inst_clone.borrow();
                        let has_method = inst_ref.class.find_method(&method_name).is_some()
                            || inst_ref.class.find_vm_method(&method_name).is_some()
                            || inst_ref.class.find_native_method(&method_name).is_some();
                        // Also check universal methods (handled inline, not in class methods)
                        let is_universal = matches!(
                            method_name.as_ref(),
                            "inspect"
                                | "class"
                                | "nil?"
                                | "blank?"
                                | "present?"
                                | "respond_to?"
                                | "send"
                                | "instance_variables"
                                | "instance_variable_get"
                                | "instance_variable_set"
                                | "methods"
                                | "method_missing"
                        );
                        Ok(Value::Bool(has_method || is_universal))
                    },
                )));
            }
            // Metaprogramming: send - calls a method by name
            // Usage: obj.send("method_name", arg1, arg2)
            "send" => {
                let inst_clone = inst.clone();
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "send",
                    None, // Variable arity
                    move |args: &[Value]| -> Result<Value, String> {
                        let method_name = match args.first() {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Symbol(s)) => s.clone(),
                            _ => {
                                return Err(
                                    "send expects a method name as first argument".to_string()
                                )
                            }
                        };
                        let call_args: Vec<Value> = args[1..].to_vec();

                        let inst_ref = inst_clone.borrow();

                        // Native methods first, unless a Soli method overrides one
                        if let Some(native_method) =
                            inst_ref.class.find_native_method_unshadowed(&method_name)
                        {
                            drop(inst_ref);
                            let mut new_args = vec![Value::Instance(inst_clone.clone())];
                            new_args.extend(call_args.iter().cloned());
                            (native_method.func)(&new_args)
                        } else if let Some(method) = inst_ref.class.find_method(&method_name) {
                            // User-defined method - execute it directly
                            drop(inst_ref);
                            let mut bound_env = Environment::for_call(method.closure.clone());
                            bound_env
                                .define("this".to_string(), Value::Instance(inst_clone.clone()));

                            // Bind call arguments to parameters
                            for (i, arg) in call_args.iter().enumerate() {
                                if i < method.params.len() {
                                    bound_env.define(method.params[i].name.clone(), arg.clone());
                                }
                            }

                            let call_env_rc = Rc::new(RefCell::new(bound_env));
                            let env_clone = call_env_rc.borrow().clone();

                            let mut interpreter = Interpreter::for_bound_body();
                            // COUVERTURE : reporter le fichier QUI DECLARE la fonction.
                            // L'interpreteur cree ici est neuf — pile vide, `current_source_path`
                            // a `None` — si bien qu'aucune ligne de ce corps n'etait imputee a un
                            // fichier, quel que soit le nombre d'appels.
                            if let Some(ref declaring_file) = method.source_path {
                                interpreter.current_source_path =
                                    Some(std::path::PathBuf::from(declaring_file));
                            }
                            match interpreter.execute_block(&method.body, env_clone) {
                                Ok(crate::interpreter::executor::ControlFlow::Return(v)) => Ok(v),
                                Ok(crate::interpreter::executor::ControlFlow::Normal(v)) => Ok(v),
                                Ok(crate::interpreter::executor::ControlFlow::Continue)
                                | Ok(crate::interpreter::executor::ControlFlow::Break) => {
                                    Ok(Value::Null)
                                }
                                Ok(crate::interpreter::executor::ControlFlow::Throw(e)) => {
                                    Err(format!("Exception in send: {}", e))
                                }
                                Err(e) => Err(format!("Error in send: {}", e)),
                            }
                        } else if let Some(mm_method) = inst_ref.class.find_method("method_missing")
                        {
                            // Fall back to method_missing
                            drop(inst_ref);
                            let mut mm_args = vec![Value::String(method_name.clone())];
                            mm_args.extend(call_args);

                            let mut bound_env = Environment::for_call_of(&mm_method);
                            bound_env
                                .define("this".to_string(), Value::Instance(inst_clone.clone()));

                            bind_instance_method_missing_params(
                                &mut bound_env,
                                &mm_method.params,
                                &mm_args,
                            );

                            let call_env_rc = Rc::new(RefCell::new(bound_env));
                            let env_clone = call_env_rc.borrow().clone();

                            let mut interpreter = Interpreter::for_bound_body();
                            // COUVERTURE : reporter le fichier QUI DECLARE la fonction.
                            // L'interpreteur cree ici est neuf — pile vide, `current_source_path`
                            // a `None` — si bien qu'aucune ligne de ce corps n'etait imputee a un
                            // fichier, quel que soit le nombre d'appels.
                            if let Some(ref declaring_file) = mm_method.source_path {
                                interpreter.current_source_path =
                                    Some(std::path::PathBuf::from(declaring_file));
                            }
                            match interpreter.execute_block(&mm_method.body, env_clone) {
                                Ok(crate::interpreter::executor::ControlFlow::Return(v)) => Ok(v),
                                Ok(crate::interpreter::executor::ControlFlow::Normal(v)) => Ok(v),
                                Ok(crate::interpreter::executor::ControlFlow::Continue)
                                | Ok(crate::interpreter::executor::ControlFlow::Break) => {
                                    Ok(Value::Null)
                                }
                                Ok(crate::interpreter::executor::ControlFlow::Throw(e)) => {
                                    Err(format!("Exception in method_missing: {}", e))
                                }
                                Err(e) => Err(format!("Error in method_missing: {}", e)),
                            }
                        } else {
                            Err(format!("undefined method `{}`", method_name))
                        }
                    },
                )));
            }
            // Metaprogramming: instance_variables
            "instance_variables" => {
                let inst_ref = inst.borrow();
                let vars: Vec<Value> = inst_ref
                    .fields
                    .keys()
                    .map(|k| Value::String(format!("@{}", k).into()))
                    .collect();
                return Ok(Value::Array(Rc::new(RefCell::new(vars))));
            }
            // Metaprogramming: instance_variable_get
            "instance_variable_get" => {
                let inst_clone = inst.clone();
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "instance_variable_get",
                    Some(1),
                    move |args: &[Value]| -> Result<Value, String> {
                        let var_name = match args.first() {
                            Some(Value::String(s)) => {
                                if let Some(stripped) = s.strip_prefix('@') {
                                    stripped.to_string()
                                } else {
                                    s.clone().to_string()
                                }
                            }
                            Some(Value::Symbol(s)) => s.clone().to_string(),
                            _ => {
                                return Err(
                                    "instance_variable_get expects a string or symbol argument"
                                        .to_string(),
                                )
                            }
                        };
                        let inst_ref = inst_clone.borrow();
                        Ok(inst_ref.get(&var_name).unwrap_or(Value::Null))
                    },
                )));
            }
            // Metaprogramming: instance_variable_set
            // Usage: obj.instance_variable_set("@name", value)
            "instance_variable_set" => {
                let inst_clone = inst.clone();
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "instance_variable_set",
                    Some(2),
                    move |args: &[Value]| -> Result<Value, String> {
                        let var_name = match args.first() {
                            Some(Value::String(s)) => {
                                if let Some(stripped) = s.strip_prefix('@') {
                                    stripped.to_string()
                                } else {
                                    s.clone().to_string()
                                }
                            }
                            Some(Value::Symbol(s)) => s.clone().to_string(),
                            _ => {
                                return Err(
                                    "instance_variable_set expects a string or symbol as first argument"
                                        .to_string(),
                                )
                            }
                        };

                        let value = match args.get(1) {
                            Some(v) => v.clone(),
                            None => {
                                return Err(
                                    "instance_variable_set expects a value as second argument"
                                        .to_string(),
                                )
                            }
                        };

                        // The same rules as `obj.name = value`: no const
                        // field, no model metadata (`_key`, `_id`, …), a
                        // translated field is staged, a value object is
                        // checked.
                        crate::interpreter::executor::expressions::set_instance_field(
                            &inst_clone,
                            &var_name,
                            value.clone(),
                        )?;
                        Ok(value)
                    },
                )));
            }
            // Metaprogramming: define_method - define a method on the instance's class
            // Usage: obj.define_method("method_name", def(args) { body })
            "define_method" => {
                let inst_clone = inst.clone();
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "define_method",
                    Some(2),
                    move |args: &[Value]| -> Result<Value, String> {
                        let method_name = match args.first() {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Symbol(s)) => s.clone(),
                            _ => {
                                return Err("define_method expects method name as first argument"
                                    .to_string())
                            }
                        };

                        let func = match args.get(1) {
                            Some(Value::Function(f)) => f.clone(),
                            _ => {
                                return Err("define_method expects a function as second argument"
                                    .to_string())
                            }
                        };

                        let class = inst_clone.borrow().class.clone();
                        class
                            .methods
                            .borrow_mut()
                            .insert(method_name.to_string(), func);
                        class.invalidate_method_cache();

                        Ok(Value::Null)
                    },
                )));
            }
            // Metaprogramming: alias_method - create an alias for an existing method
            // Usage: obj.alias_method("new_name", "old_name")
            "alias_method" => {
                let inst_clone = inst.clone();
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "alias_method",
                    Some(2),
                    move |args: &[Value]| -> Result<Value, String> {
                        let new_name = match args.first() {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Symbol(s)) => s.clone(),
                            _ => {
                                return Err(
                                    "alias_method expects new name as first argument".to_string()
                                )
                            }
                        };

                        let old_name = match args.get(1) {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Symbol(s)) => s.clone(),
                            _ => {
                                return Err(
                                    "alias_method expects old name as second argument".to_string()
                                )
                            }
                        };

                        let class = inst_clone.borrow().class.clone();
                        let old_method = class.methods.borrow().get(&*old_name).cloned();

                        if let Some(method) = old_method {
                            class
                                .methods
                                .borrow_mut()
                                .insert(new_name.to_string(), method);
                            class.invalidate_method_cache();
                            Ok(Value::Null)
                        } else {
                            Ok(Value::String(
                                format!("alias_method: method '{}' not found", old_name).into(),
                            ))
                        }
                    },
                )));
            }
            // Metaprogramming: instance_eval - execute block with self bound to instance
            // Usage: obj.instance_eval { this.name }
            "instance_eval" => {
                let inst_clone = inst.clone();
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "instance_eval",
                    Some(1),
                    move |args: &[Value]| -> Result<Value, String> {
                        let block = match args.first() {
                            Some(Value::Function(f)) => f.clone(),
                            _ => {
                                return Err(
                                    "instance_eval expects a block/function argument".to_string()
                                )
                            }
                        };

                        // Create environment with self bound to instance
                        let mut eval_env = Environment::for_call(block.closure.clone());
                        eval_env.define("this".to_string(), Value::Instance(inst_clone.clone()));

                        // Also define 'self' as alias for 'this'
                        eval_env.define("self".to_string(), Value::Instance(inst_clone.clone()));

                        let eval_env_rc = Rc::new(RefCell::new(eval_env));
                        let env_clone = eval_env_rc.borrow().clone();

                        let mut interpreter = Interpreter::for_bound_body();
                        // COUVERTURE : reporter le fichier QUI DECLARE la fonction.
                        // L'interpreteur cree ici est neuf — pile vide, `current_source_path`
                        // a `None` — si bien qu'aucune ligne de ce corps n'etait imputee a un
                        // fichier, quel que soit le nombre d'appels.
                        if let Some(ref declaring_file) = block.source_path {
                            interpreter.current_source_path =
                                Some(std::path::PathBuf::from(declaring_file));
                        }
                        match interpreter.execute_block(&block.body, env_clone) {
                            Ok(crate::interpreter::executor::ControlFlow::Return(v)) => Ok(v),
                            Ok(crate::interpreter::executor::ControlFlow::Normal(v)) => Ok(v),
                            Ok(crate::interpreter::executor::ControlFlow::Continue)
                            | Ok(crate::interpreter::executor::ControlFlow::Break) => {
                                Ok(Value::Null)
                            }
                            Ok(crate::interpreter::executor::ControlFlow::Throw(e)) => {
                                Err(format!("Exception in instance_eval: {}", e))
                            }
                            Err(e) => Err(format!("Error in instance_eval: {}", e)),
                        }
                    },
                )));
            }
            // Metaprogramming: methods (lists all accessible method names)
            "methods" => {
                let inst_ref = inst.borrow();
                // Trigger cache building by calling find_method (it calls ensure_methods_cached internally)
                let _ = inst_ref.class.find_method("__methods_dummy__");
                let _ = inst_ref.class.find_native_method("__methods_dummy__");
                let mut method_names: Vec<Value> = Vec::new();
                if let Some(ref cache) = *inst_ref.class.all_methods_cache.borrow() {
                    method_names = cache
                        .keys()
                        .map(|k| Value::String(k.clone().into()))
                        .collect();
                }
                if let Some(ref cache) = *inst_ref.class.all_native_methods_cache.borrow() {
                    for k in cache.keys() {
                        if !method_names
                            .iter()
                            .any(|v| matches!(v, Value::String(s) if **s == **k))
                        {
                            method_names.push(Value::String(k.clone().into()));
                        }
                    }
                }
                // Methods the VM compiled live in `vm_methods` only (the
                // constructor is not one of them: `Class::vm_init`).
                let mut class_in_chain = Some(inst_ref.class.clone());
                while let Some(class) = class_in_chain {
                    for k in class.vm_methods.borrow().keys() {
                        if !method_names
                            .iter()
                            .any(|v| matches!(v, Value::String(s) if **s == **k))
                        {
                            method_names.push(Value::String(k.clone().into()));
                        }
                    }
                    class_in_chain = class.superclass.clone();
                }
                // Add universal methods that are handled inline, not in class methods
                let universal_methods = [
                    "inspect",
                    "class",
                    "nil?",
                    "blank?",
                    "present?",
                    "respond_to?",
                    "send",
                    "instance_variables",
                    "instance_variable_get",
                    "instance_variable_set",
                    "methods",
                    "method_missing",
                ];
                for m in universal_methods {
                    if !method_names
                        .iter()
                        .any(|v| matches!(v, Value::String(s) if **s == *m))
                    {
                        method_names.push(Value::String(m.to_string().into()));
                    }
                }
                return Ok(Value::Array(Rc::new(RefCell::new(method_names))));
            }
            _ => {}
        }

        // If we get here, name didn't match any universal method, proceed to field lookup
        let inst_ref = inst.borrow();

        // Check if this is a model subclass and the name is a relation
        if inst_ref.class.is_model_subclass() {
            let class_name = &inst_ref.class.name;
            if let Some(relation) = get_relation(class_name, name) {
                crate::interpreter::domain::check_relation_target(class_name, &relation.class_name)
                    .map_err(|e| RuntimeError::type_error(e, span))?;
                // has_many through: — resolve the intermediate + source
                // relations lazily and return a QueryBuilder on the target
                // collection whose FOR-head carries the membership subquery.
                if relation.through.is_some() {
                    use crate::interpreter::builtins::model::{
                        get_model_class, resolve_through, QueryBuilder, ThroughClause,
                        THROUGH_FK_BIND,
                    };
                    let resolution = resolve_through(class_name, &relation)
                        .map_err(|e| RuntimeError::new(e, span))?;
                    let target_class = get_model_class(&resolution.target_class_name)
                        .unwrap_or_else(|| inst_ref.class.clone());
                    // Owner key; unpersisted owners get an impossible NUL
                    // sentinel so the query shape stays valid (and empty).
                    let owner_key = match inst_ref.get("_key") {
                        Some(Value::String(s)) => s.to_string(),
                        _ => "\u{0}".to_string(),
                    };
                    drop(inst_ref);

                    let mut qb = QueryBuilder::new_with_class(
                        resolution.target_class_name.clone(),
                        resolution.target_collection.clone(),
                        target_class,
                    );
                    qb.through = Some(ThroughClause {
                        join_collection: resolution.join_collection,
                        owner_fk: resolution.owner_fk,
                        select_field: resolution.select_field,
                        target_field: resolution.target_field,
                        join_soft_delete: resolution.join_soft_delete,
                    });
                    qb.bind_vars.insert(
                        THROUGH_FK_BIND.to_string(),
                        serde_json::Value::String(owner_key),
                    );
                    return Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)));
                }

                // Preload-cache fast path: when .includes(:rel) merged the
                // relation rows into instance.fields[name], serve them from
                // there instead of issuing another query. HasMany is left
                // alone — it always returns a chainable QueryBuilder so
                // callers can do user.posts.where(...).count etc. The
                // labeled block lets us bail out (`break 'fast`) into the
                // existing live-query path on shapes we don't recognise.
                'fast: {
                    if matches!(relation.relation_type, RelationType::HasMany) {
                        break 'fast;
                    }
                    let preloaded = match inst_ref.get(name) {
                        Some(v) => v,
                        None => break 'fast,
                    };
                    // Already converted on a previous access — return as-is.
                    if matches!(&preloaded, Value::Instance(_)) {
                        return Ok(preloaded);
                    }
                    match relation.relation_type {
                        RelationType::BelongsTo
                        | RelationType::HasOne
                        | RelationType::Polymorphic => {
                            // FIRST([]) → null; no row, no query.
                            if matches!(&preloaded, Value::Null) {
                                return Ok(Value::Null);
                            }
                            if matches!(&preloaded, Value::Hash(_)) {
                                let json = match value_to_json(&preloaded) {
                                    Ok(j) => j,
                                    Err(_) => break 'fast,
                                };
                                // For Polymorphic the registered class_name is a
                                // placeholder — rely on json_doc_to_instance's
                                // `_id`-based resolution (owner class is only the
                                // last-resort fallback).
                                let target_class =
                                    if relation.relation_type == RelationType::Polymorphic {
                                        inst_ref.class.clone()
                                    } else {
                                        crate::interpreter::builtins::model::get_model_class(
                                            &relation.class_name,
                                        )
                                        .unwrap_or_else(|| inst_ref.class.clone())
                                    };
                                drop(inst_ref);
                                let converted = json_doc_to_instance(&target_class, &json);
                                inst.borrow_mut().set(name.to_string(), converted.clone());
                                return Ok(converted);
                            }
                        }
                        RelationType::HasAndBelongsToMany => {
                            if let Value::Array(arr) = &preloaded {
                                let needs_conversion =
                                    arr.borrow().iter().any(|v| matches!(v, Value::Hash(_)));
                                if !needs_conversion {
                                    return Ok(preloaded);
                                }
                                let target_class =
                                    crate::interpreter::builtins::model::get_model_class(
                                        &relation.class_name,
                                    )
                                    .unwrap_or_else(|| inst_ref.class.clone());
                                let converted: Vec<Value> = arr
                                    .borrow()
                                    .iter()
                                    .map(|v| {
                                        if matches!(v, Value::Hash(_)) {
                                            if let Ok(json) = value_to_json(v) {
                                                return json_doc_to_instance(&target_class, &json);
                                            }
                                        }
                                        v.clone()
                                    })
                                    .collect();
                                drop(inst_ref);
                                let result = Value::Array(Rc::new(RefCell::new(converted)));
                                inst.borrow_mut().set(name.to_string(), result.clone());
                                return Ok(result);
                            }
                        }
                        RelationType::HasMany => break 'fast,
                    }
                    // Unrecognised preloaded shape — let the live path run.
                }
                drop(inst_ref);

                // Polymorphic belongs_to: the target class/collection are read
                // off the record at runtime (`{name}_type` + `{name}_id`).
                if relation.relation_type == RelationType::Polymorphic {
                    return self.fetch_polymorphic_target(&inst, &relation, name, span);
                }

                // Get the foreign key value based on relation type
                let inst_ref = inst.borrow();
                let fk_value = match relation.relation_type {
                    // For HasMany/HasOne/HABTM, the FK is on the *related*
                    // model (or join table), so we use the owner's _key.
                    RelationType::HasMany
                    | RelationType::HasOne
                    | RelationType::Polymorphic
                    | RelationType::HasAndBelongsToMany => inst_ref.get("_key"),
                    // For BelongsTo, the FK is on this instance
                    RelationType::BelongsTo => inst_ref.get(&relation.foreign_key),
                };
                drop(inst_ref);

                // For HasMany, return a chainable QueryBuilder seeded with
                // the FK filter so callers can do user.posts.delete_all,
                // user.posts.where(...).count, for p in user.posts, etc.
                if matches!(relation.relation_type, RelationType::HasMany) {
                    use crate::interpreter::builtins::model::QueryBuilder;
                    let related_class =
                        crate::interpreter::builtins::model::get_model_class(&relation.class_name)
                            .unwrap_or_else(|| inst.borrow().class.clone());
                    let mut qb = QueryBuilder::new_with_class(
                        relation.class_name.clone(),
                        relation.collection.clone(),
                        related_class,
                    );
                    // Association write seed for `.create(hash)` / `<<`: the
                    // FK (plus the polymorphic type pair on `as:` relations)
                    // stamped onto new children.
                    let build_seed = |owner_key: String| {
                        let mut seed = vec![(relation.foreign_key.clone(), owner_key)];
                        if let (Some(field), Some(value)) = (
                            &relation.polymorphic_type_field,
                            &relation.polymorphic_type_value,
                        ) {
                            seed.push((field.clone(), value.clone()));
                        }
                        seed
                    };
                    let owner_key = match &fk_value {
                        Some(Value::String(s)) => {
                            Some((serde_json::Value::String(s.to_string()), s.to_string()))
                        }
                        Some(Value::Int(n)) => Some((serde_json::Value::from(*n), n.to_string())),
                        _ => None,
                    };
                    match owner_key {
                        Some((json_key, seed_key)) => {
                            crate::interpreter::builtins::model::relations::seed_relation_filter(
                                &mut qb, &relation, json_key,
                            )
                            .map_err(|e| RuntimeError::new(e, span))?;
                            qb.assoc_seed = Some(build_seed(seed_key));
                        }
                        // Owner not yet persisted (or FK missing): build a
                        // QueryBuilder that yields no rows. Chaining still
                        // works (count → 0, delete_all → no-op, iteration
                        // → empty).
                        None => {
                            qb.set_filter("1 == 0".to_string(), std::collections::HashMap::new());
                            qb.never_matches = true;
                        }
                    }
                    return Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb)));
                }

                let fk = match fk_value {
                    Some(Value::String(s)) => s,
                    Some(Value::Int(n)) => n.to_string().into(),
                    // Missing or null FK: collection-typed associations return
                    // an empty array; singular associations return null.
                    _ => {
                        return Ok(match relation.relation_type {
                            RelationType::HasAndBelongsToMany => {
                                Value::Array(Rc::new(RefCell::new(Vec::new())))
                            }
                            _ => Value::Null,
                        });
                    }
                };

                // Build the query based on relation type
                let related_collection = &relation.collection;
                // On a SQL adapter, the same read through the adapter: the
                // SDBQL below is SoliDB's.
                if crate::interpreter::builtins::model::crud::collection_is_sql(related_collection)
                {
                    let owner_class = inst.borrow().class.clone();
                    return self.fetch_relation_sql(&owner_class, &relation, &fk, span);
                }
                let sdbql = match relation.relation_type {
                    RelationType::HasMany => {
                        // Handled above; unreachable here.
                        unreachable!()
                    }
                    RelationType::HasOne => {
                        // `as:` inverse: guard on the polymorphic type field.
                        let type_guard = match (
                            &relation.polymorphic_type_field,
                            &relation.polymorphic_type_value,
                        ) {
                            (Some(field), Some(value)) => {
                                format!(" AND doc.{} == \"{}\"", field, value)
                            }
                            _ => String::new(),
                        };
                        format!(
                            "FOR doc IN {} FILTER doc.{} == @fk{} LIMIT 1 RETURN doc",
                            related_collection, relation.foreign_key, type_guard
                        )
                    }
                    RelationType::BelongsTo => {
                        format!(
                            "FOR doc IN {} FILTER doc._key == @fk LIMIT 1 RETURN doc",
                            related_collection
                        )
                    }
                    // Handled by fetch_polymorphic_target above; unreachable.
                    RelationType::Polymorphic => unreachable!(),
                    RelationType::HasAndBelongsToMany => {
                        let join_table = relation.join_table.as_deref().unwrap_or("");
                        let assoc_fk = relation.association_foreign_key.as_deref().unwrap_or("");
                        format!(
                            "FOR jt IN {jt} FILTER jt.{owner_fk} == @fk \
                             FOR rel IN {coll} FILTER rel._key == jt.{assoc_fk} RETURN rel",
                            jt = join_table,
                            owner_fk = relation.foreign_key,
                            coll = related_collection,
                            assoc_fk = assoc_fk,
                        )
                    }
                };

                let mut bind_vars = std::collections::HashMap::new();
                bind_vars.insert("fk".to_string(), serde_json::Value::String(fk.to_string()));

                use crate::interpreter::builtins::model::crud::exec_with_auto_collection;
                return match exec_with_auto_collection(sdbql, Some(bind_vars), related_collection) {
                    Ok(results) => {
                        match relation.relation_type {
                            RelationType::HasMany | RelationType::HasAndBelongsToMany => {
                                let related_class =
                                    crate::interpreter::builtins::model::get_model_class(
                                        &relation.class_name,
                                    )
                                    .unwrap_or_else(|| inst.borrow().class.clone());
                                let values: Vec<Value> = results
                                .iter()
                                .map(|json| {
                                    crate::interpreter::builtins::model::crud::json_doc_to_instance(&related_class, json)
                                })
                                .collect();
                                Ok(Value::Array(Rc::new(RefCell::new(values))))
                            }
                            _ => {
                                if results.is_empty() {
                                    Ok(Value::Null)
                                } else {
                                    // The related model's class: the owner's
                                    // made `pet.owner` a Pet holding the
                                    // owner's fields, without Owner's methods.
                                    let class =
                                        crate::interpreter::builtins::model::get_model_class(
                                            &relation.class_name,
                                        )
                                        .unwrap_or_else(|| inst.borrow().class.clone());
                                    Ok(
                                    crate::interpreter::builtins::model::crud::json_doc_to_instance(
                                        &class,
                                        &results[0],
                                    ),
                                )
                                }
                            }
                        }
                    }
                    Err(e) => Err(RuntimeError::new(
                        format!("Error fetching relation: {}", e),
                        span,
                    )),
                };
            }
        }

        // Auto-generated HABTM mutators: post.add_tag(...), post.remove_tag(...).
        let inst_ref = inst.borrow();
        if inst_ref.class.is_model_subclass() {
            let class_name = inst_ref.class.name.clone();
            if crate::interpreter::builtins::model::habtm::match_habtm_method(&class_name, name)
                .is_some()
            {
                drop(inst_ref);
                return Ok(Value::method(ValueMethod {
                    receiver: Box::new(Value::Instance(inst.clone())),
                    method_name: name.to_string(),
                }));
            }
        }
        drop(inst_ref);

        // Auto-generated uploader methods (attach_<field>, detach_<field>,
        // <field>_url, <field>_urls). Only kicks in when the model declared
        // `uploader("<field>", { ... })` AND the user hasn't defined a
        // method by this name on the class — class methods resolve before
        // this access path.
        let inst_ref = inst.borrow();
        if inst_ref.class.is_model_subclass() {
            if let Some((kind, candidate_field)) = parse_uploader_method_name(name) {
                let class_name = inst_ref.class.name.clone();
                let candidate = candidate_field.to_string();
                drop(inst_ref);
                let multiple_required = matches!(kind, UploaderMethod::Urls);
                if let Some(config) = get_uploader(&class_name, &candidate) {
                    // `<field>_urls` only exists for `multiple: true`; let
                    // single-mode fall through so a method named like
                    // `payments_urls` on a non-uploader field doesn't shadow.
                    if multiple_required && !config.multiple {
                        // fall through
                    } else if !multiple_required
                        && matches!(kind, UploaderMethod::Url)
                        && config.multiple
                    {
                        // `<field>_url` on a multiple uploader is meaningless
                        // — caller wants `<field>_urls`. Fall through.
                    } else {
                        return Ok(Value::method(ValueMethod {
                            receiver: Box::new(Value::Instance(inst.clone())),
                            method_name: name.to_string(),
                        }));
                    }
                }
            }
        } else {
            drop(inst_ref);
        }

        // Check if this is a translated field
        let inst_ref = inst.borrow();
        if inst_ref.class.is_model_subclass() {
            let class_name = &inst_ref.class.name;
            if is_translated_field(class_name, name) {
                let locale = i18n_helpers::get_locale();

                // A write not yet saved (`_pending_translations`), then the
                // stored one (`translated_fields`), each at
                // `{field_name}.{locale}`: `post.title = "x"` reads back as
                // "x" in that locale before `save`.
                // Along the locale's regional chain (`fr-CA`, its declared
                // fallbacks, `fr`), before the column.
                for candidate in i18n_helpers::regional_chain(&locale) {
                    for source in ["_pending_translations", "translated_fields"] {
                        if let Some(found) = inst_ref
                            .get(source)
                            .and_then(|by_field| hash_at(&by_field, name))
                            .and_then(|by_locale| hash_at(&by_locale, &candidate))
                        {
                            return Ok(found);
                        }
                    }
                }

                // Fallback: return raw field value if locale not found
                if let Some(raw_value) = inst_ref.get(name) {
                    return Ok(raw_value);
                }
            }
        }

        drop(inst_ref);

        // First check for field
        let inst_ref = inst.borrow();
        if let Some(value) = inst_ref.get(name) {
            // Lazy conversion: if field is Hash and name matches a declared relation,
            // convert to proper model instance (cached for subsequent accesses)
            let class_name = inst_ref.class.name.clone();
            if let Value::Hash(_) = &value {
                // Check if this field name is a declared relation
                if let Some(relation) =
                    crate::interpreter::builtins::model::relations::get_relation(&class_name, name)
                {
                    // Get the target class for this relation
                    if let Some(target_class) =
                        crate::interpreter::builtins::model::get_model_class(&relation.class_name)
                    {
                        drop(inst_ref);

                        // Convert Hash to serde_json::Value, then to instance
                        if let Ok(json) = crate::interpreter::value::value_to_json(&value) {
                            let converted =
                                crate::interpreter::builtins::model::crud::json_doc_to_instance(
                                    &target_class,
                                    &json,
                                );

                            // Cache the converted instance in the field
                            let mut inst_mut = inst.borrow_mut();
                            inst_mut.set(name.to_string(), converted);
                            return inst_mut.get(name).ok_or_else(|| {
                                RuntimeError::new(
                                    format!("Failed to get converted relation '{}'", name),
                                    span,
                                )
                            });
                        }
                    }
                }
            }
            return Ok(value);
        }

        // Then the native method, unless a Soli method overrides it
        // (`def delete(force)` on a model is what `post.delete` reads).
        if let Some(native_method) = inst_ref.class.find_native_method_unshadowed(name) {
            let class_name = inst_ref.class.name.clone();
            let native_method = native_method.clone();
            drop(inst_ref);
            return Ok(bind_native_method_to_instance(
                &inst,
                &class_name,
                name,
                &native_method,
            ));
        }

        // Then check for user-defined method
        if let Some(method) = inst_ref.class.find_method(name) {
            drop(inst_ref);

            // Bind 'this'
            let mut bound_env = Environment::for_call(method.closure.clone());
            bound_env.define("this".to_string(), Value::Instance(inst.clone()));

            let bound_method = Function {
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
            return Ok(Value::Function(Rc::new(bound_method)));
        }

        // Method not found - check for method_missing
        let class_name = inst_ref.class.name.clone();
        if let Some(mm_method) = inst_ref.class.find_method("method_missing") {
            drop(inst_ref);
            let inst_clone = inst.clone();
            let method_name = name.to_string();

            // Return a function that will call method_missing when invoked
            return Ok(Value::NativeFunction(NativeFunction::new(
                format!("{}.method_missing", class_name),
                None, // Variable arity
                move |args: &[Value]| -> Result<Value, String> {
                    // Build the method_missing call arguments: [method_name, ...original_args]
                    let mut mm_args = vec![Value::String(method_name.clone().into())];
                    mm_args.extend_from_slice(args);

                    // Build environment for method_missing execution
                    let call_env = Environment::for_call_of(&mm_method);
                    let mut env_inner = call_env;
                    env_inner.define("this".to_string(), Value::Instance(inst_clone.clone()));

                    bind_instance_method_missing_params(
                        &mut env_inner,
                        &mm_method.params,
                        &mm_args,
                    );
                    let call_env_rc = Rc::new(RefCell::new(env_inner));
                    let env_clone = call_env_rc.borrow().clone();

                    let mut interpreter = Interpreter::for_bound_body();
                    let result = match interpreter.execute_block(&mm_method.body, env_clone) {
                        Ok(crate::interpreter::executor::ControlFlow::Return(v)) => Ok(v),
                        Ok(crate::interpreter::executor::ControlFlow::Normal(v)) => Ok(v),
                        Ok(crate::interpreter::executor::ControlFlow::Continue)
                        | Ok(crate::interpreter::executor::ControlFlow::Break) => Ok(Value::Null),
                        Ok(crate::interpreter::executor::ControlFlow::Throw(e)) => {
                            Err(format!("Exception in method_missing: {}", e))
                        }
                        Err(e) => Err(format!("Error in method_missing: {}", e)),
                    };
                    result
                },
            )));
        }

        // For Model subclasses, missing properties default to null rather
        // than erroring — DB rows often lack optional columns, and views
        // written defensively ("<% if !org.industry.nil? %>") expect null
        // for unset attributes instead of a hard error.
        // A name ending in `?` or `!` is never an attribute: it is a method,
        // and a missing one answered nil — `post.save!` saved nothing and
        // `post.persisted?` was always false, without a word.
        if inst_ref.class.is_model_subclass() && !name.ends_with(['?', '!']) {
            return Ok(Value::Null);
        }
        if inst_ref.class.is_model_subclass() {
            if let Some(instead) = model_reflex_hint(name) {
                let message = format!("a model has no `{name}`: {instead}");
                return Err(RuntimeError::General { message, span });
            }
        }

        Err(
            RuntimeError::no_such_property(class_name, name.to_string(), span).with_hint(
                crate::interpreter::value::Class::instance_member_hint(&inst_ref.class, name),
            ),
        )
    }

    fn class_member_access(
        &self,
        class: &crate::interpreter::value::Class,
        name: &str,
        span: Span,
        class_val: &Value,
    ) -> RuntimeResult<Value> {
        // Cache.fetch needs interpreter-level dispatch for block execution
        if class.name == "Cache" && name == "fetch" {
            return Ok(Value::method(ValueMethod {
                receiver: Box::new(class_val.clone()),
                method_name: "fetch".to_string(),
            }));
        }

        // Named scope on a model class. Registered via `Model.add_scope` (or
        // the `scope(...)` DSL). The scope closure takes a QueryBuilder and
        // returns one — we hand it a fresh QB for this class.
        if class.is_model_subclass() {
            if let Some(scope_fn) =
                crate::interpreter::builtins::model::scopes::lookup_scope(&class.name, name)
            {
                let collection =
                    crate::interpreter::builtins::model::class_name_to_collection(&class.name);
                let qb = crate::interpreter::builtins::model::query::QueryBuilder::new_with_class(
                    class.name.clone(),
                    collection,
                    Rc::new(class.clone()),
                );
                let qb_val = Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(qb));
                return Ok(bind_user_method_to_receiver(qb_val, scope_fn));
            }
        }

        // Static method access - search up superclass chain. `this` in its
        // body is the class it was called on (`Sub.build` → `Sub`), as on
        // the VM.
        if let Some(method) = class.find_static_method(name) {
            if !method.binds_this {
                return Ok(Value::Function(method));
            }
            let mut bound_env = Environment::for_call(method.closure.clone());
            bound_env.define("this".to_string(), class_val.clone());
            return Ok(Value::Function(Rc::new(Function {
                name: method.name.clone(),
                params: method.params.clone(),
                body: method.body.clone(),
                closure: Rc::new(RefCell::new(bound_env)),
                is_method: method.is_method,
                span: method.span,
                source_path: method.source_path.clone(),
                defining_superclass: method.defining_superclass.clone(),
                return_type: method.return_type.clone(),
                cached_env: RefCell::new(None),
                jit_cache: RefCell::new(None),
                jit_closure: RefCell::new(None),
                binds_this: false,
                kernel: None,
                defined_at: method.defined_at,
            })));
        }
        if let Some(native_method) = class.find_native_static_method(name) {
            if class.is_model_subclass() {
                return Ok(bind_native_static_to_model_class(
                    class_val,
                    name,
                    &native_method,
                ));
            }
            return Ok(Value::NativeFunction((*native_method).clone()));
        }

        // Check for static field (including inherited static fields)
        if let Some(value) = find_static_field(class, name) {
            return Ok(value);
        }

        // `Organization.Department` — a nested class, as `Organization::Department`
        // and as on the VM.
        if let Some(nested) = class.nested_classes.borrow().get(name) {
            let namespace = self.current_namespace();
            crate::interpreter::domain::check_nested_access(class, name, namespace.as_deref())
                .map_err(|e| RuntimeError::type_error(e, span))?;
            return Ok(Value::Class(nested.clone()));
        }

        // `Amount.new(500, "EUR")` on a value object is `Amount(500, "EUR")`:
        // the class itself, so the call runs its constructor (or binds the
        // fields) and its invariants. The attribute-hash form below would
        // build one around them.
        if name == "new"
            && crate::interpreter::domain::value_objects_declared()
            && class.is_value_object()
        {
            return Ok(class_val.clone());
        }

        // The same on a class with a constructor: `Klass.new(name: x)` reaches
        // here on the VM (named arguments skip the call interceptor), and the
        // call must run the constructor as `new Klass(name: x)` does.
        if name == "new" && intercepts_new(class) && has_constructor(class) {
            return Ok(class_val.clone());
        }

        // ClassName.new() — instantiate, with an optional hash of attributes
        // that are bulk-assigned to the new instance's fields (see
        // `new_with_attributes`). With other arguments the call itself runs
        // the constructor (`Interpreter::class_new`); this is the bare read.
        if name == "new" {
            return Ok(attribute_new_function(class_val));
        }

        // Universal methods on class values
        if let Some(value) = class_universal_constant(name) {
            return Ok(value);
        }
        match name {
            "inspect" => return Ok(Value::String(format!("<class {}>", class.name).into())),
            "to_s" | "to_string" => {
                return Ok(Value::String(format!("<class {}>", class.name).into()))
            }
            // Metaprogramming: respond_to? (checks if class has static method)
            "respond_to?" => {
                let class_clone = class.clone();
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "respond_to?",
                    Some(1),
                    move |args: &[Value]| -> Result<Value, String> {
                        let method_name = match args.first() {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Symbol(s)) => s.clone(),
                            _ => {
                                return Err(
                                    "respond_to? expects a string or symbol argument".to_string()
                                )
                            }
                        };
                        let has_method = class_clone.find_static_method(&method_name).is_some()
                            || class_clone
                                .find_native_static_method(&method_name)
                                .is_some();
                        Ok(Value::Bool(has_method))
                    },
                )));
            }
            // Metaprogramming: send (call static method dynamically)
            "send" => {
                let class_clone = class.clone();
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "send",
                    None,
                    move |args: &[Value]| -> Result<Value, String> {
                        if args.is_empty() {
                            return Err("send expects at least a method name argument".to_string());
                        }
                        let method_name = match &args[0] {
                            Value::String(s) => s.clone(),
                            Value::Symbol(s) => s.clone(),
                            _ => {
                                return Err("send expects method name as first argument".to_string())
                            }
                        };
                        let call_args: Vec<Value> = args[1..].to_vec();

                        // Check static methods
                        if let Some(method) = class_clone.find_static_method(&method_name) {
                            // Build environment for method execution
                            let call_env = Environment::for_call(method.closure.clone());
                            let mut env_inner = call_env;

                            // Bind call arguments to parameters
                            for (i, arg) in call_args.iter().enumerate() {
                                if i < method.params.len() {
                                    env_inner.define(method.params[i].name.clone(), arg.clone());
                                }
                            }
                            let call_env_rc = Rc::new(RefCell::new(env_inner));
                            let env_clone = call_env_rc.borrow().clone();

                            let mut interpreter = Interpreter::for_bound_body();
                            let result = match interpreter.execute_block(&method.body, env_clone) {
                                Ok(crate::interpreter::executor::ControlFlow::Return(v)) => Ok(v),
                                Ok(crate::interpreter::executor::ControlFlow::Normal(v)) => Ok(v),
                                Ok(crate::interpreter::executor::ControlFlow::Continue)
                                | Ok(crate::interpreter::executor::ControlFlow::Break) => {
                                    Ok(Value::Null)
                                }
                                Ok(crate::interpreter::executor::ControlFlow::Throw(e)) => {
                                    Err(format!("Exception in send: {}", e))
                                }
                                Err(e) => Err(format!("Error in send: {}", e)),
                            };
                            result
                        } else if let Some(native_method) =
                            class_clone.find_native_static_method(&method_name)
                        {
                            (native_method.func)(&call_args)
                        } else {
                            Err(format!("undefined method `{}`", method_name))
                        }
                    },
                )));
            }
            // Metaprogramming: define_method on a class. Primitive-tagged classes
            // (Int, Float, etc.) route writes to the per-type USER_METHODS overlay
            // since their dispatch in `member.rs` and the VM doesn't consult
            // `Class.methods`. Regular classes write to `class.methods` and
            // invalidate the flattened cache.
            "define_method" => {
                let class_clone = class.clone();
                let class_name = class.name.clone();
                let prim = class.primitive;
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "define_method",
                    Some(2),
                    move |args: &[Value]| -> Result<Value, String> {
                        let method_name = match args.first() {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Symbol(s)) => s.clone(),
                            _ => {
                                return Err("define_method expects method name as first argument"
                                    .to_string())
                            }
                        };
                        let func = match args.get(1) {
                            Some(Value::Function(f)) => f.clone(),
                            _ => {
                                return Err("define_method expects a function as second argument"
                                    .to_string())
                            }
                        };
                        if let Some(prim_type) = prim {
                            crate::interpreter::executor::calls::user_methods::register_user_method(
                                prim_type,
                                method_name.to_string(),
                                func,
                            );
                        } else {
                            class_clone
                                .methods
                                .borrow_mut()
                                .insert(method_name.to_string(), func);
                            class_clone.invalidate_method_cache();
                        }
                        let _ = class_name;
                        Ok(Value::Null)
                    },
                )));
            }
            "implements?" => {
                return Ok(crate::vm::vm_classes::class_implements_fn(Rc::new(
                    class.clone(),
                )));
            }
            // Metaprogramming: alias_method on a class. Primitive aliases live
            // intra-type in USER_METHODS; regular-class aliases copy within
            // `class.methods`.
            "alias_method" => {
                let class_clone = class.clone();
                let prim = class.primitive;
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "alias_method",
                    Some(2),
                    move |args: &[Value]| -> Result<Value, String> {
                        let new_name = match args.first() {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Symbol(s)) => s.clone(),
                            _ => {
                                return Err(
                                    "alias_method expects new name as first argument".to_string()
                                )
                            }
                        };
                        let old_name = match args.get(1) {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Symbol(s)) => s.clone(),
                            _ => {
                                return Err(
                                    "alias_method expects old name as second argument".to_string()
                                )
                            }
                        };
                        if let Some(prim_type) = prim {
                            if crate::interpreter::executor::calls::user_methods::alias_user_method(
                                prim_type,
                                new_name.to_string(),
                                &old_name,
                            ) {
                                Ok(Value::Null)
                            } else {
                                Err(format!("alias_method: method '{}' not found", old_name))
                            }
                        } else {
                            let old_method = class_clone.methods.borrow().get(&*old_name).cloned();
                            if let Some(method) = old_method {
                                class_clone
                                    .methods
                                    .borrow_mut()
                                    .insert(new_name.to_string(), method);
                                class_clone.invalidate_method_cache();
                                Ok(Value::Null)
                            } else {
                                Err(format!("alias_method: method '{}' not found", old_name))
                            }
                        }
                    },
                )));
            }
            // Metaprogramming: class_eval - execute block with self bound to class
            // Usage: MyClass.class_eval { self.some_method }
            "class_eval" => {
                let class_val_clone = class_val.clone();
                return Ok(Value::NativeFunction(NativeFunction::new(
                    "class_eval",
                    Some(1),
                    move |args: &[Value]| -> Result<Value, String> {
                        let block = match args.first() {
                            Some(Value::Function(f)) => f.clone(),
                            _ => {
                                return Err(
                                    "class_eval expects a block/function argument".to_string()
                                )
                            }
                        };

                        let class_rc = match &class_val_clone {
                            Value::Class(c) => c.clone(),
                            _ => return Err("class_eval requires a class".to_string()),
                        };

                        // Create environment with self bound to class
                        let mut eval_env = Environment::for_call(block.closure.clone());
                        eval_env.define("this".to_string(), Value::Class(class_rc.clone()));
                        eval_env.define("self".to_string(), Value::Class(class_rc.clone()));

                        let eval_env_rc = Rc::new(RefCell::new(eval_env));
                        let env_clone = eval_env_rc.borrow().clone();

                        let mut interpreter = Interpreter::for_bound_body();
                        // COUVERTURE : reporter le fichier QUI DECLARE la fonction.
                        // L'interpreteur cree ici est neuf — pile vide, `current_source_path`
                        // a `None` — si bien qu'aucune ligne de ce corps n'etait imputee a un
                        // fichier, quel que soit le nombre d'appels.
                        if let Some(ref declaring_file) = block.source_path {
                            interpreter.current_source_path =
                                Some(std::path::PathBuf::from(declaring_file));
                        }
                        match interpreter.execute_block(&block.body, env_clone) {
                            Ok(crate::interpreter::executor::ControlFlow::Return(v)) => Ok(v),
                            Ok(crate::interpreter::executor::ControlFlow::Normal(v)) => Ok(v),
                            Ok(crate::interpreter::executor::ControlFlow::Continue)
                            | Ok(crate::interpreter::executor::ControlFlow::Break) => {
                                Ok(Value::Null)
                            }
                            Ok(crate::interpreter::executor::ControlFlow::Throw(e)) => {
                                Err(format!("Exception in class_eval: {}", e))
                            }
                            Err(e) => Err(format!("Error in class_eval: {}", e)),
                        }
                    },
                )));
            }
            // Metaprogramming: methods (lists all static method names)
            "methods" => {
                // Trigger cache building by calling find_method
                let _ = class.find_static_method("__methods_dummy__");
                let _ = class.find_native_static_method("__methods_dummy__");
                let mut method_names: Vec<Value> = Vec::new();
                if let Some(ref cache) = *class.all_methods_cache.borrow() {
                    method_names = cache
                        .keys()
                        .map(|k| Value::String(k.clone().into()))
                        .collect();
                }
                return Ok(Value::Array(Rc::new(RefCell::new(method_names))));
            }
            _ => {}
        }

        if let Value::Class(class_rc) = class_val {
            if let Some(finder) = dynamic_finder_value(class_rc, name) {
                return Ok(finder);
            }
        }

        // Class-level `method_missing` fallback. When no static method, native
        // static method, static field, `new`, universal method, or dynamic
        // finder matched, route the call through a static `method_missing` if
        // the class (or a superclass) defines one. Mirrors the instance
        // `method_missing` path above, but binds `this`/`self` to the class so
        // the handler can introspect and instantiate it — this is what lets
        // `UserMailer.welcome(user)` dispatch through `Mailer.method_missing`.
        // Only fires for classes that opt in by defining the method, so classes
        // without one still hit the `NoSuchProperty` error below unchanged.
        if let Some(bound) = bind_class_method_missing(class, class_val, name) {
            return Ok(bound);
        }

        let hint = match class_val {
            Value::Class(rc) => crate::interpreter::value::Class::static_member_hint(rc, name),
            _ => crate::error::Hint::none(),
        };
        Err(
            RuntimeError::no_such_property(class.name.clone(), name.to_string(), span)
                .with_hint(hint),
        )
    }

    fn super_member_access(
        &self,
        superclass: &crate::interpreter::value::Class,
        name: &str,
        span: Span,
    ) -> RuntimeResult<Value> {
        // Get 'this' instance for field lookup
        let this_val = self
            .environment
            .borrow()
            .get("this")
            .ok_or_else(|| RuntimeError::type_error("'super' outside of class", span))?;

        let instance = match this_val {
            Value::Instance(inst) => inst,
            _ => return Err(RuntimeError::type_error("'super' outside of class", span)),
        };

        // Check for field in the instance
        if let Some(value) = instance.borrow().get(name) {
            return Ok(value);
        }

        // super.method() - look up method in superclass
        if let Some(method) = superclass.find_method(name) {
            let bound_env = Environment::for_call(method.closure.clone());
            let mut bound_env = bound_env;
            bound_env.define("this".to_string(), Value::Instance(instance.clone()));

            let bound_method = Function {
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
            return Ok(Value::Function(Rc::new(bound_method)));
        }

        // Also check for native methods in superclass
        if let Some(native_method) = superclass.find_native_method(name) {
            let instance_clone = instance.clone();
            let native_method_clone = native_method.clone();
            return Ok(Value::NativeFunction(NativeFunction::new(
                format!("{}.{}", superclass.name, name),
                native_method.arity,
                move |args| {
                    let mut new_args = vec![Value::Instance(instance_clone.clone())];
                    new_args.extend(args.iter().cloned());
                    (native_method_clone.func)(&new_args)
                },
            )));
        }
        Err(
            RuntimeError::no_such_property(superclass.name.clone(), name.to_string(), span)
                .with_hint(crate::error::Hint::ready(
                    crate::error::suggest::best_match(name, superclass.instance_member_names()),
                )),
        )
    }

    fn array_member_access(&self, name: &str, span: Span, obj_val: Value) -> RuntimeResult<Value> {
        use crate::interpreter::executor::calls::user_methods::{
            has_user_methods, lookup_user_method, PrimType,
        };
        if has_user_methods(PrimType::Array) {
            if let Some(f) = lookup_user_method(PrimType::Array, name) {
                return Ok(bind_user_method_to_receiver(obj_val, f));
            }
        }
        // Universal methods
        match name {
            "class" => return Ok(Value::String("array".into())),
            "nil?" => return Ok(Value::Bool(false)),
            "inspect" => {
                return Ok(Value::String(Self::inspect_value(&obj_val).into()));
            }
            "blank?" => {
                if let Value::Array(ref arr) = obj_val {
                    return Ok(Value::Bool(arr.borrow().is_empty()));
                }
                unreachable!()
            }
            "present?" => {
                if let Value::Array(ref arr) = obj_val {
                    return Ok(Value::Bool(!arr.borrow().is_empty()));
                }
                unreachable!()
            }
            _ => {}
        }
        match name {
            _ if is_array_method_name(name) => Ok(Value::method(ValueMethod {
                receiver: Box::new(obj_val),
                method_name: name.to_string(),
            })),
            _ => Err(RuntimeError::no_such_property(
                "Array".to_string(),
                name.to_string(),
                span,
            )),
        }
    }

    fn hash_member_access(
        &self,
        hash: &Rc<RefCell<crate::interpreter::value::HashPairs>>,
        name: &str,
        _span: Span,
        obj_val: Value,
    ) -> RuntimeResult<Value> {
        Ok(Self::hash_member_value(hash, name, obj_val))
    }

    /// What `hash.name` reads, on both engines: the tree-walker above and the
    /// VM's `op_get_property`, whose key fast paths answer a hit before it by
    /// the same rule. In order: a user-defined Hash method; the key `"name"`
    /// when the hash has it — `{"size": 2048}.size` is 2048, as
    /// `hash["size"]` is, the way an instance field shadows a method; the
    /// universal members (`class`, `nil?`, `blank?`…); a builtin method name,
    /// as the method (`{"a": 1}.size` is 1); otherwise `null`.
    ///
    /// The tree-walker used to answer the universal members and the builtin
    /// names before the key, so a row with a `size`, `key` or `values` field
    /// read the field under `soli serve` (the VM's fast paths) and the method
    /// under `soli test` — and on the VM too once any Hash user method turned
    /// the fast paths off, or in `row.size ||= 0`, which wrote the entry count
    /// back over the field. Before that the VM skipped the universal members,
    /// so `h.present?` read as an absent key — `null` — and
    /// `if bounce.present? return bounce end` let a non-manager through a
    /// guard (2.6.4).
    pub(crate) fn hash_member_value(
        hash: &Rc<RefCell<crate::interpreter::value::HashPairs>>,
        name: &str,
        obj_val: Value,
    ) -> Value {
        Self::hash_member(hash, name, obj_val, true)
    }

    /// The callee of a call `hash.name(…)` on the tree-walker. A call names
    /// the method, so a builtin method or a universal member is resolved as
    /// one even when the hash has that key — `{"key": "abc"}.key("abc")` calls
    /// `Hash#key`, as the VM's `CallMethod` does — and any other name is the
    /// key's value (a function stored there is then called) or `null`.
    pub(crate) fn hash_callee_value(
        hash: &Rc<RefCell<crate::interpreter::value::HashPairs>>,
        name: &str,
        obj_val: Value,
    ) -> Value {
        Self::hash_member(hash, name, obj_val, false)
    }

    /// `hash_member_value` (`key_first`) and `hash_callee_value` (not): the
    /// same steps, the key probed before or after the method names.
    fn hash_member(
        hash: &Rc<RefCell<crate::interpreter::value::HashPairs>>,
        name: &str,
        obj_val: Value,
        key_first: bool,
    ) -> Value {
        use crate::interpreter::executor::calls::user_methods::{
            has_user_methods, lookup_user_method, PrimType,
        };
        // User-defined methods on Hash win over the key and the builtins
        // alike. This matches Ruby's monkey-patching precedence.
        if has_user_methods(PrimType::Hash) {
            if let Some(f) = lookup_user_method(PrimType::Hash, name) {
                return bind_user_method_to_receiver(obj_val, f);
            }
        }
        // StrKey: a zero-allocation lookup (hashes as HashKey::String does).
        let key = crate::interpreter::value::StrKey(name);
        if key_first {
            let hit = hash.borrow().get(&key).cloned();
            if let Some(value) = hit {
                return value;
            }
        }
        // Universal methods
        match name {
            "class" => return Value::String("hash".into()),
            "nil?" => return Value::Bool(false),
            "inspect" => {
                return Value::String(Self::inspect_value(&obj_val).into());
            }
            "blank?" => return Value::Bool(hash.borrow().is_empty()),
            "present?" => return Value::Bool(!hash.borrow().is_empty()),
            _ => {}
        }
        if is_hash_method_name(name) {
            return Value::method(ValueMethod {
                receiver: Box::new(obj_val),
                method_name: name.to_string(),
            });
        }
        if key_first {
            // Probed above: the hash has no such key.
            return Value::Null;
        }
        hash.borrow().get(&key).cloned().unwrap_or(Value::Null)
    }

    pub(crate) fn query_builder_member_access(
        &mut self,
        name: &str,
        span: Span,
        obj_val: Value,
    ) -> RuntimeResult<Value> {
        // Universal methods
        match name {
            "class" => return Ok(Value::String("query_builder".into())),
            "nil?" => return Ok(Value::Bool(false)),
            "inspect" => return Ok(Value::String(format!("{}", obj_val).into())),
            "blank?" => return Ok(Value::Bool(false)),
            "present?" => return Ok(Value::Bool(true)),
            _ => {}
        }

        // Scope chaining: `Post.published.recent` → after `.published` returns
        // a QB, `.recent` looks up the scope on the QB's underlying model class
        // and invokes the closure with `this` bound to the *current* (already
        // filtered) QB so further refinements compose. Without this, scopes
        // can only be applied as the first step in a chain.
        if let Value::QueryBuilder(ref qb) = obj_val {
            let class_name_id = qb
                .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                .class_name;
            if let Some(class_name) = crate::interpreter::symbol::symbol_string(class_name_id) {
                if let Some(scope_fn) =
                    crate::interpreter::builtins::model::scopes::lookup_scope(class_name, name)
                {
                    return Ok(bind_user_method_to_receiver(obj_val.clone(), scope_fn));
                }
            }
        }
        // Handle QueryBuilder methods for chaining
        match name {
            "where" | "order" | "reorder" | "limit" | "offset" | "timeout" | "includes" | "includes_count" | "join" | "select" | "fields"
            | "where_translated" | "order_translated"
            | "all" | "first" | "count" | "paginate" | "create" | "delete_all" | "update_all" | "to_query" | "is_a?" | "pluck" | "sum"
            | "avg" | "min" | "max" | "group_by" | "time_bucket" | "similar"
            | "aggregate" | "having" | "median" | "stddev" | "variance" | "count_distinct"
            // Batch iteration — streams the result set instead of materializing it.
            | "find_each" | "in_batches" | "find_in_batches"
            // Key and field lookups within the chain.
            | "find_by"
            // Enumerable-style array passthrough — materializes on call.
            | "length" | "len" | "size" | "each" | "map" | "filter" | "reduce" | "find"
            | "any?" | "all?" | "sort" | "sort_by" | "reverse" | "uniq" | "compact"
            | "compact_blank" | "flatten" | "last" | "empty?" | "includes?" | "contains" | "contains?"
            | "sample" | "shuffle" | "take" | "drop" | "slice" | "zip" | "to_string" | "to_json"
            | "to_a" | "to_array" => Ok(Value::method(ValueMethod {
                receiver: Box::new(obj_val),
                method_name: name.to_string(),
            })),
            // exists sets exists_mode on QB and returns new QB (chain with .first to execute)
            "exists" => {
                if let Value::QueryBuilder(qb) = obj_val {
                    let mut new_qb = qb
                        .borrow_as::<crate::interpreter::builtins::model::QueryBuilder>()
                        .clone();
                    new_qb.exists_mode = true;
                    Ok(Value::QueryBuilder(soli_core::opaque::OpaqueCell::new(new_qb)))
                } else {
                    unreachable!()
                }
            }
            _ => Err(RuntimeError::no_such_property("QueryBuilder".to_string(), name.to_string(), span)),
        }
    }

    fn string_member_access(&self, name: &str, span: Span, obj_val: Value) -> RuntimeResult<Value> {
        use crate::interpreter::executor::calls::user_methods::{
            has_user_methods, lookup_user_method, PrimType,
        };
        if has_user_methods(PrimType::String) {
            if let Some(f) = lookup_user_method(PrimType::String, name) {
                return Ok(bind_user_method_to_receiver(obj_val, f));
            }
        }
        // Handle string methods and properties
        match name {
            // Universal methods
            "class" => return Ok(Value::String("string".into())),
            "nil?" => return Ok(Value::Bool(false)),
            "inspect" => {
                if let Value::String(ref s) = obj_val {
                    return Ok(Value::String(format!("\"{}\"", s).into()));
                }
                unreachable!()
            }
            "blank?" => {
                if let Value::String(ref s) = obj_val {
                    return Ok(Value::Bool(s.trim().is_empty()));
                }
                unreachable!()
            }
            "present?" => {
                if let Value::String(ref s) = obj_val {
                    return Ok(Value::Bool(!s.trim().is_empty()));
                }
                unreachable!()
            }
            _ => {}
        }
        match name {
            _ if is_string_method_name(name) => Ok(Value::method(ValueMethod {
                receiver: Box::new(obj_val),
                method_name: name.to_string(),
            })),
            _ => Err(RuntimeError::no_such_property(
                "String".to_string(),
                name.to_string(),
                span,
            )),
        }
    }

    /// Member access on a native `DateTime`.
    ///
    /// Every DateTime member is a method, so this either invokes it (zero-arg,
    /// which is how `d.year` and `d.year()` both work) or hands back a bound
    /// method for the call path to invoke with its arguments.
    pub(crate) fn datetime_member_access(
        ts: i64,
        zone: crate::interpreter::value::DtZone,
        name: &str,
        span: Span,
    ) -> RuntimeResult<Value> {
        use crate::interpreter::builtins::datetime_class::datetime_method;
        match datetime_method(name) {
            Some(f) if f.arity == Some(0) => {
                // Arity excludes the receiver (`DateTime.year` is registered
                // `Some(0)` yet reads `args[0]` as the instant), so 0 means
                // "takes no user arguments" and bare access invokes it.
                crate::interpreter::executor::calls::datetime_methods::call_datetime_method_impl(
                    ts,
                    zone,
                    name,
                    &[],
                    span,
                )
            }
            Some(_) => Ok(Value::method(crate::interpreter::value::ValueMethod {
                receiver: Box::new(Value::DateTime(ts, zone)),
                method_name: name.to_string(),
            })),
            // Universal members every other value answers. A DateTime answered
            // only its own registered methods, so `inspect`, `to_s`, `class`,
            // `nil?`, `blank?` and `present?` were all hard errors — which is
            // why the REPL's result echo (it calls `inspect`) failed on
            // `DateTime.now()`. Checked after `datetime_method` so a registered
            // method of the same name still wins.
            None => match name {
                "class" => Ok(Value::String("datetime".into())),
                "nil?" | "blank?" => Ok(Value::Bool(false)),
                "present?" => Ok(Value::Bool(true)),
                // Lowercase names, as every other type's `is_a?` matches (and
                // as `.class` above reports). Omitting it meant generic
                // dispatch — `if v.is_a?("string") { … }` — raised on a
                // DateTime instead of answering false.
                "is_a?" => Ok(Value::method(crate::interpreter::value::ValueMethod {
                    receiver: Box::new(Value::DateTime(ts, zone)),
                    method_name: name.to_string(),
                })),
                "inspect" | "to_s" => {
                    crate::interpreter::executor::calls::datetime_methods::call_datetime_method_impl(
                        ts,
                        zone,
                        "to_string",
                        &[],
                        span,
                    )
                }
                _ => Err(RuntimeError::no_such_property(
                    "DateTime".to_string(),
                    name.to_string(),
                    span,
                )),
            },
        }
    }

    pub(crate) fn int_member_access(n: i64, name: &str, span: Span) -> RuntimeResult<Value> {
        // User-defined methods registered via `Int.class_eval { define_method ... }`
        // win over builtins. Gated by an atomic bit so this is a no-op when no
        // user methods exist anywhere in the process.
        use crate::interpreter::executor::calls::user_methods::{
            has_user_methods, lookup_user_method, PrimType,
        };
        if has_user_methods(PrimType::Int) {
            if let Some(f) = lookup_user_method(PrimType::Int, name) {
                return Ok(bind_user_method_to_receiver(Value::Int(n), f));
            }
        }
        match name {
            // Zero-arg methods (return value directly)
            "class" => Ok(Value::String("int".into())),
            "nil?" => Ok(Value::Bool(false)),
            "blank?" => Ok(Value::Bool(false)),
            "present?" => Ok(Value::Bool(true)),
            // Itself. Every other type answers `to_i` -- a string parses, a
            // float truncates, nil is 0 -- so the one type that already *is*
            // an int was the only one on which `x.to_i` could fail, which is
            // exactly where a caller reaching for it would never expect it
            // to. It is what lets `params["n"].to_i` be written once,
            // whether what arrives is "3", 3, or nothing at all.
            "to_i" | "to_int" => Ok(Value::Int(n)),
            "to_f" | "to_float" => Ok(Value::Float(n as f64)),
            "inspect" => Ok(Value::String(n.to_string().into())),
            "abs" => crate::interpreter::executor::calls::int_methods::int_abs(n, span),
            "sqrt" => Ok(Value::Float((n as f64).sqrt())),
            // An int is already whole: Float's rounding family answers it
            // unchanged, so a value that may be either (`price.round`) does
            // not need a type test first (#679). `round(digits)` below.
            "floor" | "ceil" | "truncate" => Ok(Value::Int(n)),
            "even?" => Ok(Value::Bool(n % 2 == 0)),
            "odd?" => Ok(Value::Bool(n % 2 != 0)),
            "zero?" => Ok(Value::Bool(n == 0)),
            "positive?" => Ok(Value::Bool(n > 0)),
            "negative?" => Ok(Value::Bool(n < 0)),
            "chr" => {
                if (0..=0x10FFFF).contains(&n) {
                    if let Some(c) = char::from_u32(n as u32) {
                        return Ok(
                            crate::interpreter::executor::calls::string_methods::char_to_value(c),
                        );
                    }
                }
                Err(RuntimeError::type_error(
                    format!("{} is not a valid character code", n),
                    span,
                ))
            }
            "sleep" => {
                if n >= 0 {
                    std::thread::sleep(std::time::Duration::from_secs(n as u64));
                }
                Ok(Value::Null)
            }
            // Zero-arg sugar (auto-invoked)
            "succ" | "next" => crate::interpreter::executor::calls::int_methods::int_succ(n, span),
            "pred" => crate::interpreter::executor::calls::int_methods::int_pred(n, span),
            // Methods with args (return ValueMethod).
            // `to_s`/`to_string` with 0 args is auto-invoked via
            // is_zero_arg_builtin_method; with 1 arg it's a radix conversion.
            // `round` with 0 args is auto-invoked via is_zero_arg_builtin_method.
            "times" | "upto" | "downto" | "pow" | "gcd" | "lcm" | "between?" | "clamp"
            | "is_a?" | "divmod" | "to_s" | "to_string" | "round" => {
                Ok(Value::method(ValueMethod {
                    receiver: Box::new(Value::Int(n)),
                    method_name: name.to_string(),
                }))
            }
            _ => Err(RuntimeError::no_such_property(
                "int".to_string(),
                name.to_string(),
                span,
            )),
        }
    }

    pub(crate) fn float_member_access(n: f64, name: &str, span: Span) -> RuntimeResult<Value> {
        use crate::interpreter::executor::calls::user_methods::{
            has_user_methods, lookup_user_method, PrimType,
        };
        if has_user_methods(PrimType::Float) {
            if let Some(f) = lookup_user_method(PrimType::Float, name) {
                return Ok(bind_user_method_to_receiver(Value::Float(n), f));
            }
        }
        match name {
            // Zero-arg methods (returned directly)
            "class" => Ok(Value::String("float".into())),
            "nil?" => Ok(Value::Bool(false)),
            "blank?" => Ok(Value::Bool(false)),
            "present?" => Ok(Value::Bool(true)),
            "to_s" | "to_string" => Ok(Value::String(format!("{}", n).into())),
            "to_i" | "to_int" => Ok(Value::Int(n as i64)),
            // The same gap, mirrored: a float was the one type on which
            // `to_f` was missing.
            "to_f" | "to_float" => Ok(Value::Float(n)),
            "inspect" => Ok(Value::String(format!("{}", n).into())),
            "abs" => Ok(Value::Float(n.abs())),
            "sqrt" => Ok(Value::Float(n.sqrt())),
            "ceil" => Ok(Value::Int(n.ceil() as i64)),
            "floor" => Ok(Value::Int(n.floor() as i64)),
            "truncate" => Ok(Value::Int(n.trunc() as i64)),
            "zero?" => Ok(Value::Bool(n == 0.0)),
            "positive?" => Ok(Value::Bool(n > 0.0)),
            "negative?" => Ok(Value::Bool(n < 0.0)),
            "infinite?" => Ok(Value::Bool(n.is_infinite())),
            "nan?" => Ok(Value::Bool(n.is_nan())),
            "finite?" => Ok(Value::Bool(n.is_finite())),
            "sleep" => {
                if n.is_finite() && n >= 0.0 {
                    std::thread::sleep(std::time::Duration::from_secs_f64(n));
                }
                Ok(Value::Null)
            }
            // Methods that support both 0-arg (auto-invoked) and with-arg forms,
            // or methods that always require args — all go through ValueMethod.
            // `round` with 0 args is auto-invoked via is_zero_arg_builtin_method.
            "round" | "between?" | "clamp" | "is_a?" | "divmod" => Ok(Value::method(ValueMethod {
                receiver: Box::new(Value::Float(n)),
                method_name: name.to_string(),
            })),
            _ => Err(RuntimeError::no_such_property(
                "float".to_string(),
                name.to_string(),
                span,
            )),
        }
    }

    pub(crate) fn bool_member_access(b: bool, name: &str, span: Span) -> RuntimeResult<Value> {
        use crate::interpreter::executor::calls::user_methods::{
            has_user_methods, lookup_user_method, PrimType,
        };
        if has_user_methods(PrimType::Bool) {
            if let Some(f) = lookup_user_method(PrimType::Bool, name) {
                return Ok(bind_user_method_to_receiver(Value::Bool(b), f));
            }
        }
        match name {
            "class" => Ok(Value::String("bool".into())),
            "nil?" => Ok(Value::Bool(false)),
            "blank?" => Ok(Value::Bool(!b)),
            "present?" => Ok(Value::Bool(b)),
            "to_s" | "to_string" => Ok(Value::String(b.to_string().into())),
            "to_i" | "to_int" => Ok(Value::Int(if b { 1 } else { 0 })),
            "inspect" => Ok(Value::String(b.to_string().into())),
            // Method with args
            "is_a?" => Ok(Value::method(ValueMethod {
                receiver: Box::new(Value::Bool(b)),
                method_name: name.to_string(),
            })),
            _ => Err(RuntimeError::no_such_property(
                "bool".to_string(),
                name.to_string(),
                span,
            )),
        }
    }

    pub(crate) fn null_member_access(name: &str, span: Span) -> RuntimeResult<Value> {
        use crate::interpreter::executor::calls::user_methods::{
            has_user_methods, lookup_user_method, PrimType,
        };
        if has_user_methods(PrimType::Null) {
            if let Some(f) = lookup_user_method(PrimType::Null, name) {
                return Ok(bind_user_method_to_receiver(Value::Null, f));
            }
        }
        match name {
            "class" => Ok(Value::String("null".into())),
            "nil?" => Ok(Value::Bool(true)),
            "blank?" => Ok(Value::Bool(true)),
            "present?" => Ok(Value::Bool(false)),
            "to_s" | "to_string" => Ok(Value::String(String::new().into())),
            "to_a" | "to_array" => Ok(Value::Array(Rc::new(RefCell::new(Vec::new())))),
            "to_i" | "to_int" => Ok(Value::Int(0)),
            "to_f" | "to_float" => Ok(Value::Float(0.0)),
            "inspect" => Ok(Value::String("null".into())),
            // Method with args
            "is_a?" => Ok(Value::method(ValueMethod {
                receiver: Box::new(Value::Null),
                method_name: name.to_string(),
            })),
            _ => Err(RuntimeError::no_such_property(
                "null".to_string(),
                name.to_string(),
                span,
            )),
        }
    }

    fn symbol_member_access(s: &str, name: &str, span: Span) -> RuntimeResult<Value> {
        use crate::interpreter::executor::calls::user_methods::{
            has_user_methods, lookup_user_method, PrimType,
        };
        if has_user_methods(PrimType::Symbol) {
            if let Some(f) = lookup_user_method(PrimType::Symbol, name) {
                return Ok(bind_user_method_to_receiver(
                    Value::Symbol(s.to_string().into()),
                    f,
                ));
            }
        }
        match name {
            "class" => Ok(Value::String("symbol".into())),
            "nil?" => Ok(Value::Bool(false)),
            "blank?" => Ok(Value::Bool(false)),
            "present?" => Ok(Value::Bool(true)),
            "to_s" | "to_string" => Ok(Value::String(s.to_string().into())),
            "inspect" => Ok(Value::String(format!(":{}", s).into())),
            "is_a?" => Ok(Value::method(ValueMethod {
                receiver: Box::new(Value::Symbol(s.to_string().into())),
                method_name: name.to_string(),
            })),
            _ => Err(RuntimeError::no_such_property(
                "symbol".to_string(),
                name.to_string(),
                span,
            )),
        }
    }

    pub(crate) fn decimal_member_access(
        d: &crate::interpreter::value::DecimalValue,
        name: &str,
        span: Span,
    ) -> RuntimeResult<Value> {
        use crate::interpreter::executor::calls::user_methods::{
            has_user_methods, lookup_user_method, PrimType,
        };
        if has_user_methods(PrimType::Decimal) {
            if let Some(f) = lookup_user_method(PrimType::Decimal, name) {
                return Ok(bind_user_method_to_receiver(Value::Decimal(d.clone()), f));
            }
        }
        use rust_decimal::prelude::*;
        let val = d.0;
        match name {
            // Zero-arg methods
            "class" => Ok(Value::String("decimal".into())),
            "nil?" => Ok(Value::Bool(false)),
            "blank?" => Ok(Value::Bool(false)),
            "present?" => Ok(Value::Bool(true)),
            "to_s" | "to_string" => Ok(Value::String(val.to_string().into())),
            "to_i" | "to_int" => Ok(Value::Int(val.to_i64().unwrap_or(0))),
            "to_f" | "to_float" => Ok(Value::Float(d.to_f64())),
            "inspect" => Ok(Value::String(format!("Decimal({})", val).into())),
            "abs" => Ok(Value::Decimal(crate::interpreter::value::DecimalValue(
                val.abs(),
                d.1,
            ))),
            "sqrt" => Ok(Value::Float(d.to_f64().sqrt())),
            "ceil" => Ok(Value::Int(val.ceil().to_i64().unwrap_or(0))),
            "floor" => Ok(Value::Int(val.floor().to_i64().unwrap_or(0))),
            "truncate" => Ok(Value::Int(val.trunc().to_i64().unwrap_or(0))),
            "zero?" => Ok(Value::Bool(val.is_zero())),
            "positive?" => Ok(Value::Bool(val.is_sign_positive() && !val.is_zero())),
            "negative?" => Ok(Value::Bool(val.is_sign_negative() && !val.is_zero())),
            // Methods with args (round supports both 0-arg and 1-arg)
            "round" | "between?" | "clamp" | "is_a?" => Ok(Value::method(ValueMethod {
                receiver: Box::new(Value::Decimal(d.clone())),
                method_name: name.to_string(),
            })),
            _ => Err(RuntimeError::no_such_property(
                "decimal".to_string(),
                name.to_string(),
                span,
            )),
        }
    }

    /// Produce a Soli-native inspect string (like Ruby's `p` / `.inspect`).
    /// Pretty-prints with indentation when the compact form exceeds 80 chars.
    /// Shared with the VM, which used to render `inspect` with the *display*
    /// form and so dropped the quotes on strings nested in arrays and hashes —
    /// `[1, "a"]` came out as `[1, a]`, which is exactly the ambiguity `inspect`
    /// exists to remove.
    pub(crate) fn inspect_value(val: &Value) -> String {
        let compact = Self::inspect_compact(val);
        if compact.len() <= 80 {
            compact
        } else {
            Self::inspect_pretty(val, 0)
        }
    }

    /// Compact single-line inspect (used for short values and leaf nodes).
    fn inspect_compact(val: &Value) -> String {
        match val {
            Value::String(s) => format!("\"{}\"", s),
            Value::Symbol(s) => format!(":{}", s),
            Value::Null => "null".to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Int(n) => n.to_string(),
            Value::Float(n) => format!("{}", n),
            Value::Decimal(d) => format!("Decimal({})", d.0),
            Value::Instance(inst) => Self::inspect_instance_compact(inst),
            Value::Array(arr) => {
                let arr = arr.borrow();
                let items: Vec<String> = arr.iter().map(Self::inspect_compact).collect();
                format!("[{}]", items.join(", "))
            }
            Value::Hash(hash) => {
                let hash = hash.borrow();
                let items: Vec<String> = hash
                    .iter()
                    .map(|(k, v)| format!("{}: {}", Self::inspect_key(k), Self::inspect_compact(v)))
                    .collect();
                format!("{{{}}}", items.join(", "))
            }
            _ => format!("{}", val),
        }
    }

    /// One-line compact representation of an instance, showing only key identifier fields.
    fn inspect_instance_compact(inst: &Rc<RefCell<Instance>>) -> String {
        let inst_ref = inst.borrow();
        if let Some(xml) = crate::interpreter::builtins::xml::value::display(&inst_ref) {
            return xml;
        }
        if inst_ref.fields.is_empty() {
            return format!("<{} instance>", inst_ref.class.name);
        }
        let mut s = format!("<{}", inst_ref.class.name);
        // Show _key first if present, then a few meaningful fields (skip internal _ fields)
        let mut shown = 0;
        if let Some(key) = inst_ref.fields.get("_key") {
            s.push_str(&format!(" _key: {}", Self::inspect_compact(key)));
            shown += 1;
        }
        for (k, v) in &inst_ref.fields {
            if shown >= 3 {
                s.push_str(", ...");
                break;
            }
            if k == "_key" || k.starts_with('_') {
                continue;
            }
            s.push_str(if shown > 0 { ", " } else { " " });
            s.push_str(k);
            s.push_str(": ");
            let val_str = Self::inspect_compact(v);
            if val_str.len() > 30 {
                s.push_str(&val_str[..27]);
                s.push_str("...");
            } else {
                s.push_str(&val_str);
            }
            shown += 1;
        }
        s.push('>');
        s
    }

    /// Pretty-print with newlines and indentation.
    fn inspect_pretty(val: &Value, depth: usize) -> String {
        let indent = "  ".repeat(depth + 1);
        let closing_indent = "  ".repeat(depth);
        match val {
            Value::Array(arr) => {
                let arr = arr.borrow();
                if arr.is_empty() {
                    return "[]".to_string();
                }
                let max_display = 10;
                let total = arr.len();
                let items: Vec<String> = arr
                    .iter()
                    .take(max_display)
                    .map(|v| {
                        let compact = Self::inspect_compact(v);
                        if compact.len() <= 80 {
                            format!("{}{}", indent, compact)
                        } else {
                            format!("{}{}", indent, Self::inspect_pretty(v, depth + 1))
                        }
                    })
                    .collect();
                if total > max_display {
                    format!(
                        "[\n{},\n{}... ({} more)\n{}]",
                        items.join(",\n"),
                        indent,
                        total - max_display,
                        closing_indent
                    )
                } else {
                    format!("[\n{}\n{}]", items.join(",\n"), closing_indent)
                }
            }
            Value::Hash(hash) => {
                let hash = hash.borrow();
                if hash.is_empty() {
                    return "{}".to_string();
                }
                let items: Vec<String> = hash
                    .iter()
                    .map(|(k, v)| {
                        let key_str = Self::inspect_key(k);
                        let val_compact = Self::inspect_compact(v);
                        if val_compact.len() <= 60 {
                            format!("{}{}: {}", indent, key_str, val_compact)
                        } else {
                            format!(
                                "{}{}: {}",
                                indent,
                                key_str,
                                Self::inspect_pretty(v, depth + 1)
                            )
                        }
                    })
                    .collect();
                format!("{{\n{}\n{}}}", items.join(",\n"), closing_indent)
            }
            _ => Self::inspect_compact(val),
        }
    }

    /// Format a hash key for inspect output.
    fn inspect_key(key: &crate::interpreter::value::HashKey) -> String {
        match key {
            crate::interpreter::value::HashKey::String(s) => format!("\"{}\"", s),
            crate::interpreter::value::HashKey::Int(n) => n.to_string(),
            crate::interpreter::value::HashKey::Decimal(d) => format!("{}", d),
            crate::interpreter::value::HashKey::Bool(b) => b.to_string(),
            crate::interpreter::value::HashKey::Null => "null".to_string(),
            crate::interpreter::value::HashKey::Symbol(s) => format!(":{}", s),
            crate::interpreter::value::HashKey::ValueObject(key) => key.to_value().to_string(),
        }
    }
}

/// A static field of `class` or of an ancestor, the nearest first.
fn find_static_field(class: &crate::interpreter::value::Class, name: &str) -> Option<Value> {
    if let Some(value) = class.static_fields.borrow().get(name) {
        return Some(value.clone());
    }
    class
        .superclass
        .as_ref()
        .and_then(|superclass| find_static_field(superclass, name))
}

/// The bare `Klass.new` of the attribute form: a native that builds the
/// instance with [`new_with_attributes`]. What `class_member_access` answers
/// for `new` once nothing declared on the class has claimed the name.
pub(crate) fn attribute_new_function(class_val: &Value) -> Value {
    let class_val = class_val.clone();
    Value::NativeFunction(NativeFunction::new(
        "new",
        None,
        move |args| match &class_val {
            Value::Class(class) => new_with_attributes(class, args),
            _ => unreachable!(),
        },
    ))
}

/// The universal members a class value answers with a constant, whatever
/// the class: `class`, `nil?`, `blank?`, `present?`.
fn class_universal_constant(name: &str) -> Option<Value> {
    Some(match name {
        "class" => Value::String("class".into()),
        "nil?" | "blank?" => Value::Bool(false),
        "present?" => Value::Bool(true),
        _ => return None,
    })
}

/// Whether nothing declared on `class` claims `name` ahead of the built-in
/// answers of `class_member_access` (`new`, the universal members): no
/// scope, no static method (Soli, VM-compiled or native), no static field
/// and no nested class of that name on the chain, and no test stub, which
/// only the tree-walker's member access consults.
fn class_member_unclaimed(class: &crate::interpreter::value::Class, name: &str) -> bool {
    !crate::interpreter::builtins::mock::stubs_active()
        && !(class.is_model_subclass()
            && crate::interpreter::builtins::model::scopes::has_scope(&class.name, name))
        && class.find_static_method(name).is_none()
        && class.find_vm_static_method(name).is_none()
        && class.find_native_static_method(name).is_none()
        && find_static_field(class, name).is_none()
        && !class.nested_classes.borrow().contains_key(name)
}

/// Whether `Model.new(...)` on `class` is the attribute form
/// ([`new_with_attributes`]) — what `class_member_access` answers for a
/// model's `new` — so an engine can build the instance without asking the
/// tree-walker's member access for the native first. A model never runs a
/// constructor for `.new` (`intercepts_new` is false for every model).
pub(crate) fn model_attribute_new(class: &crate::interpreter::value::Class) -> bool {
    class.is_model_subclass() && !class.is_value_object() && class_member_unclaimed(class, "new")
}

/// What `class_member_access` answers for a universal member (`class`,
/// `nil?`, `blank?`, `present?`) of `class`, when nothing declared on the
/// class claims the name; `None` otherwise.
/// The members every instance answers before its fields: what
/// `instance_member_access` matches first. A field of the same name (a
/// model's `class` column) does not shadow them, on either engine — the VM
/// read the field first, so `widget.class` was "btn" there and `Widget` here.
pub(crate) fn is_universal_instance_member(name: &str) -> bool {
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

/// What to write instead of an ActiveRecord method a model does not have.
fn model_reflex_hint(name: &str) -> Option<&'static str> {
    Some(match name {
        "save!" | "update!" => {
            "`save` and `update` return false when validation refuses the record; `errors` says why"
        }
        "destroy!" | "delete!" => "use `delete`, which raises when the database refuses it",
        "persisted?" => "a saved record has a key: `!record._key.nil?`",
        "new_record?" => "a record not yet saved has no key: `record._key.nil?`",
        _ => return None,
    })
}

pub(crate) fn class_universal_member(
    class: &crate::interpreter::value::Class,
    name: &str,
) -> Option<Value> {
    let value = class_universal_constant(name)?;
    class_member_unclaimed(class, name).then_some(value)
}

/// `Klass.new` / `Klass.new({...})` / `Klass.new(nil)`: an instance with the
/// hash's entries assigned to its fields — no constructor runs. Framework-
/// internal `_`-prefixed keys are skipped. The shape `Klass.new(args)` with
/// other arguments runs the constructor instead (`Interpreter::class_new`).
///
/// A model's `Model.new(attrs)` sets only its literal defaults
/// ([`start_literal_defaults`]): a declared field it is not given and that
/// has no default stays unset, so `save` neither validates nor writes a
/// `nil` nobody assigned, and a column's own default applies. Any other
/// class's fields start as [`start_declared_fields`] sets them: this path
/// has no engine to evaluate a default that is not a literal. The engines'
/// own `class_new` start them in full, as `new Klass()` does, then assign
/// the attributes with [`assign_attributes`].
pub fn new_with_attributes(
    class: &Rc<crate::interpreter::value::Class>,
    args: &[Value],
) -> Result<Value, String> {
    check_attribute_args(class, args)?;
    let instance = Rc::new(RefCell::new(crate::interpreter::value::Instance::new(
        class.clone(),
    )));
    if class.is_model_subclass() {
        start_literal_defaults(class, &mut instance.borrow_mut());
    } else {
        start_declared_fields(class, &mut instance.borrow_mut());
    }
    assign_attributes(&instance, args);
    if class.is_model_subclass() {
        crate::interpreter::builtins::model::hydrate_value_fields(
            &class.name,
            &mut instance.borrow_mut(),
        );
    }
    Ok(Value::Instance(instance))
}

/// The declared fields of `class` and its ancestors that have a literal
/// default, set to it — the farthest class first, so a subclass's wins. A
/// model's `Model.new(attrs)` starts these and no other: a field without a
/// default, or with one that is not a literal, is left unset, as through
/// 2.29.3. Setting it to `nil` made `save` validate that `nil` (a
/// `numericality` rule failed on a field nobody assigned) and write it,
/// replacing a column's SQL `DEFAULT` with `NULL`.
pub(crate) fn start_literal_defaults(
    class: &crate::interpreter::value::Class,
    instance: &mut crate::interpreter::value::Instance,
) {
    if let Some(superclass) = &class.superclass {
        start_literal_defaults(superclass, instance);
    }
    if class.fields.is_empty() {
        // A model the VM compiled keeps its starts in `field_init`, where a
        // field without a literal default starts as `nil`.
        if let Some(init) = class.field_init.borrow().as_ref() {
            init.start_literals(instance);
        }
        return;
    }
    for name in declared_field_order(class) {
        if let Some(value) = class
            .fields
            .get(&name)
            .and_then(Option::as_ref)
            .and_then(literal_value)
        {
            instance.set(name, value);
        }
    }
}

/// The attribute form's arguments: none, `nil` or one hash, on a class.
pub fn check_attribute_args(
    class: &crate::interpreter::value::Class,
    args: &[Value],
) -> Result<(), String> {
    if let Some(refusal) = class.instantiation_refusal() {
        return Err(refusal);
    }
    match args {
        [] | [Value::Null] | [Value::Hash(_)] => Ok(()),
        [other] => Err(format!(
            "new() expects a Hash of attributes, got {}",
            other.type_name()
        )),
        _ => Err(format!(
            "new() expects 0 or 1 arguments, got {}",
            args.len()
        )),
    }
}

/// The attribute hash, if `args` holds one, assigned to the instance's
/// fields: string keys only, `_`-prefixed ones skipped. Checked first by
/// [`check_attribute_args`].
pub fn assign_attributes(
    instance: &Rc<RefCell<crate::interpreter::value::Instance>>,
    args: &[Value],
) {
    use crate::interpreter::value::HashKey;
    let Some(given @ Value::Hash(_)) = args.first() else {
        return;
    };
    let mut inst_mut = instance.borrow_mut();
    // A model's typed fields are cast, as `create` casts them.
    let attributes = if inst_mut.class.is_model_subclass() {
        crate::interpreter::builtins::model::attributes::cast_attributes(
            &inst_mut.class.name,
            given.clone(),
        )
    } else {
        given.clone()
    };
    let Value::Hash(pairs) = &attributes else {
        return;
    };
    for (k, v) in pairs.borrow().iter() {
        if let HashKey::String(field) = k {
            if field.starts_with('_') {
                continue;
            }
            inst_mut.set(field.clone(), v.clone());
        }
    }
}

/// Every declared instance field of `class` and its ancestors — the farthest
/// first, so a subclass's default wins — set to its literal default, or to
/// `nil`. The part of field initialization that needs no engine: a default
/// that is not a literal starts as `nil` here. The engines evaluate it
/// (`Interpreter::initialize_instance_fields`, `Vm::init_fields`).
pub(crate) fn start_declared_fields(
    class: &crate::interpreter::value::Class,
    instance: &mut crate::interpreter::value::Instance,
) {
    if let Some(superclass) = &class.superclass {
        start_declared_fields(superclass, instance);
    }
    // A class the VM compiled keeps its literal defaults here.
    if let Some(init) = class.field_init.borrow().as_ref() {
        init.start(instance);
        return;
    }
    for (name, default) in &class.fields {
        let value = default
            .as_ref()
            .and_then(literal_value)
            .unwrap_or(Value::Null);
        instance.set(name.clone(), value);
    }
}

/// The instance fields `class` itself declares, in declaration order, then
/// any it lists without declaring them in order (sorted) — the order both
/// engines start them and evaluate their defaults in.
pub(crate) fn declared_field_order(class: &crate::interpreter::value::Class) -> Vec<String> {
    let declared = class.declared_fields.borrow();
    let mut names: Vec<String> = declared
        .iter()
        .filter(|name| class.fields.contains_key(*name))
        .cloned()
        .collect();
    let mut rest: Vec<String> = class
        .fields
        .keys()
        .filter(|name| !declared.contains(*name))
        .cloned()
        .collect();
    rest.sort();
    names.extend(rest);
    names
}

/// Whether a field's default is a literal (see [`literal_value`]): a value
/// computed once and copied into each instance, not an expression the
/// engine evaluates for each one.
pub(crate) fn is_literal_default(expr: &crate::ast::Expr) -> bool {
    literal_value(expr).is_some()
}

/// The value of a literal expression — numbers (negative ones too, and
/// Decimals), strings, symbols, booleans, `nil`, and arrays and hashes of
/// literals — evaluated without an interpreter.
pub(crate) fn literal_value(expr: &crate::ast::Expr) -> Option<Value> {
    use crate::ast::{ExprKind, UnaryOp};
    use crate::interpreter::value::{HashKey, HashPairs};
    Some(match &expr.kind {
        ExprKind::IntLiteral(n) => Value::Int(*n),
        ExprKind::FloatLiteral(f) => Value::Float(*f),
        ExprKind::Unary {
            operator: UnaryOp::Negate,
            operand,
        } => match &operand.kind {
            ExprKind::IntLiteral(n) => Value::Int(n.checked_neg()?),
            ExprKind::FloatLiteral(f) => Value::Float(-*f),
            _ => return None,
        },
        ExprKind::StringLiteral(s) => Value::String(s.clone().into()),
        ExprKind::Symbol(s) => Value::Symbol(s.clone().into()),
        ExprKind::DecimalLiteral(s) => {
            Value::Decimal(crate::interpreter::value::DecimalValue::from_literal(s)?)
        }
        ExprKind::BoolLiteral(b) => Value::Bool(*b),
        ExprKind::Null => Value::Null,
        ExprKind::Array(items) => Value::Array(Rc::new(RefCell::new(
            items
                .iter()
                .map(literal_value)
                .collect::<Option<Vec<_>>>()?,
        ))),
        ExprKind::Hash(pairs) => {
            let mut hash = HashPairs::default();
            for (key, value) in pairs {
                hash.insert(
                    HashKey::from_value(&literal_value(key)?)?,
                    literal_value(value)?,
                );
            }
            Value::Hash(Rc::new(RefCell::new(hash)))
        }
        _ => return None,
    })
}

/// Whether `Klass.new(...)` with these arguments is the attribute-hash form
/// rather than a constructor call: no arguments, one hash or `nil`, or named
/// arguments only (which arrive as one hash). A class with a constructor
/// still runs it (see `has_constructor`).
pub fn is_attribute_new(positional: &[Value], has_named: bool) -> bool {
    match positional {
        [] => true,
        [Value::Hash(_) | Value::Null] => !has_named,
        _ => false,
    }
}

/// Whether `class` (or an ancestor) declares a constructor, on either
/// engine: a class with one builds every `Klass.new(...)` through it, as
/// `new Klass(...)` does — the attribute form is for classes without.
pub fn has_constructor(class: &crate::interpreter::value::Class) -> bool {
    class.has_vm_init() || class.find_constructor().is_some()
}

/// Whether `Klass.new(...)` on `class` is answered by the engines' call
/// interceptors: not a model (its `new` is the ORM's), not a class with its
/// own static `new`. Memoized per class ([`Class::intercepts_new`]).
///
/// [`Class::intercepts_new`]: crate::interpreter::value::Class::intercepts_new
pub fn intercepts_new(class: &crate::interpreter::value::Class) -> bool {
    class.intercepts_new()
}

/// Whether `name` is a built-in String method, by the tree-walker's member
/// table or the method registry. A bare `"s".name` binds it; any other name
/// is an unknown property — on both engines (the VM asks this too, so a typo
/// like `"s".upcse` errors instead of binding a method that never runs).
pub(crate) fn is_string_method_name(name: &str) -> bool {
    matches!(
        name,
        // Core string methods
        "length" | "len" | "size" | "to_s" | "to_string" | "to_i" | "to_int" | "to_f" | "to_float"
            | "upcase" | "uppercase" | "downcase" | "lowercase" | "trim" | "strip" | "contains" | "contains?" | "starts_with"
            | "ends_with" | "split" | "index_of" | "substring" | "replace" | "lpad"
            | "rpad" | "join" | "empty?"
            // Ruby-style methods
            | "starts_with?" | "ends_with?" | "includes?" | "include?" | "chomp" | "lstrip" | "rstrip" | "squeeze"
            | "count" | "gsub" | "replace_all" | "sub" | "match" | "scan" | "tr" | "center" | "ljust"
            | "rjust" | "ord" | "chr" | "bytes" | "chars" | "lines" | "bytesize"
            | "capitalize" | "swapcase" | "insert" | "delete" | "delete_prefix"
            | "delete_suffix" | "partition" | "rpartition" | "reverse" | "hex" | "oct"
            | "truncate" | "parse_json" | "to_h" | "to_sym" | "slugify" | "html_entities" | "camelize"
            | "casecmp" | "casecmp?" | "prepend" | "chop" | "ascii_only?" | "succ" | "next"
            // Universal method with args
            | "is_a?"
    ) || is_registry_method("string", name)
}

/// Whether `name` is a built-in Array method (see [`is_string_method_name`]).
pub(crate) fn is_array_method_name(name: &str) -> bool {
    matches!(
        name,
        "set"
            | "to_s"
            | "length"
            | "len"
            | "size"
            | "map"
            | "filter"
            | "select"
            | "each"
            | "each_with_index"
            | "reduce"
            | "fold"
            | "find"
            | "index_of"
            | "any?"
            | "all?"
            | "sort"
            | "sort_by"
            | "reverse"
            | "uniq"
            | "compact"
            | "compact_blank"
            | "concat"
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
            | "push"
            | "pop"
            | "clear"
            | "get"
            | "dig"
            | "pluck"
            | "pick"
            | "to_string"
            | "sum_by"
            | "group_by"
            | "index_by"
            | "count_by"
            | "tally"
            | "avg"
            | "avg_by"
            | "uniq_by"
            | "max_by"
            | "min_by"
            | "filter_by"
            | "find_by"
            | "to_json"
            | "join"
            | "is_a?"
            | "all"
            | "includes"
            | "order"
            | "reorder"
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
            | "intersection"
            | "union"
            | "difference"
    ) || is_registry_method("array", name)
}

fn is_registry_method(type_name: &str, name: &str) -> bool {
    crate::interpreter::executor::calls::method_registry::known_methods(type_name)
        .iter()
        .any(|m| m.name == name)
}

#[cfg(test)]
mod hash_member_tests {
    use super::*;
    use crate::interpreter::value::{HashKey, HashPairs};

    /// A row whose keys are named like a builtin method and a universal member.
    fn row() -> (Rc<RefCell<HashPairs>>, Value) {
        let mut pairs = HashPairs::default();
        pairs.insert(HashKey::String("size".into()), Value::Int(2048));
        pairs.insert(HashKey::String("key".into()), Value::String("abc".into()));
        pairs.insert(HashKey::String("class".into()), Value::String("btn".into()));
        pairs.insert(HashKey::String("values".into()), Value::Null);
        pairs.insert(HashKey::String("title".into()), Value::String("x".into()));
        let hash = Rc::new(RefCell::new(pairs));
        (hash.clone(), Value::Hash(hash))
    }

    fn method_name(value: &Value) -> Option<&str> {
        match value {
            Value::Method(method) => Some(method.method_name.as_str()),
            _ => None,
        }
    }

    /// A bare `row.size` is the key, as production's VM fast paths always
    /// answered; the tree-walker answered the method (`soli test` read 5).
    #[test]
    fn a_bare_read_answers_a_key_named_like_a_method() {
        let (hash, row) = row();
        let read = |name: &str| Interpreter::hash_member_value(&hash, name, row.clone());
        assert_eq!(read("size"), Value::Int(2048));
        assert_eq!(read("key"), Value::String("abc".into()));
        assert_eq!(read("class"), Value::String("btn".into()));
        // A key holding nil is nil, not the method of that name.
        assert_eq!(read("values"), Value::Null);
        assert_eq!(read("title"), Value::String("x".into()));
        // Without the key: the builtin method, the universal answer, or nil.
        assert_eq!(method_name(&read("keys")), Some("keys"));
        assert_eq!(method_name(&read("length")), Some("length"));
        assert_eq!(read("nil?"), Value::Bool(false));
        assert_eq!(read("present?"), Value::Bool(true));
        assert_eq!(read("missing"), Value::Null);
    }

    /// `row.key("abc")` calls `Hash#key` even on a row with a `key` field, as
    /// the VM's CallMethod does; a name that is no method is still the key.
    #[test]
    fn a_call_resolves_a_method_name_to_the_method() {
        let (hash, row) = row();
        let callee = |name: &str| Interpreter::hash_callee_value(&hash, name, row.clone());
        assert_eq!(method_name(&callee("size")), Some("size"));
        assert_eq!(method_name(&callee("key")), Some("key"));
        assert_eq!(method_name(&callee("values")), Some("values"));
        assert_eq!(callee("class"), Value::String("hash".into()));
        assert_eq!(callee("title"), Value::String("x".into()));
        assert_eq!(callee("missing"), Value::Null);
    }

    /// The same rules end to end on the tree-walker: a bare read is the key,
    /// parentheses (with arguments, a block, or none) are the method, and a
    /// compound assignment reads — and writes back — the key.
    #[test]
    fn the_tree_walker_reads_the_key_and_calls_the_method() {
        let source = r#"
row = {"size": 2048, "key": "abc", "update": 5}
counts = {"size": nil}
counts.size ||= 7
row.size ||= 0
result = [row.size, row.key, row.size(), row.key("abc"), row.update({"z": 1}).length, row.key { |v| v }, counts.size, {"a": 1}.size]
"#;
        let tokens = crate::lexer::Scanner::new(source).scan_tokens().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let mut interpreter = Interpreter::new();
        interpreter.interpret(&program).unwrap();
        let result = interpreter.environment.borrow().get("result");
        let items = match result {
            Some(Value::Array(items)) => items,
            other => panic!("expected an array, got {other:?}"),
        };
        assert_eq!(
            *items.borrow(),
            vec![
                Value::Int(2048),
                Value::String("abc".into()),
                Value::Int(3),
                Value::String("key".into()),
                Value::Int(4),
                Value::Null,
                Value::Int(7),
                Value::Int(1),
            ]
        );
    }
}
