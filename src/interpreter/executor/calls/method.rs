//! Method call evaluation for Array, Hash, QueryBuilder, and String.

use std::cell::RefCell;
use std::rc::Rc;

use crate::error::RuntimeError;
use crate::interpreter::executor::{Interpreter, RuntimeResult};
use crate::interpreter::value::{HashKey, HashPairs, Value, ValueMethod};
use crate::span::Span;

/// A block-taking array method, run by the VM's implementation: the block
/// (a tree `Function` too) is called on the VM.
fn block_method_on_vm(
    arr: &Rc<RefCell<Vec<Value>>>,
    method_name: &str,
    arguments: &[Value],
    span: Span,
) -> RuntimeResult<Value> {
    crate::vm::ambient::with_vm(|vm| vm.vm_call_array_method(arr, method_name, arguments, span))
}

impl Interpreter {
    pub(crate) fn call_hash_method_on_rc(
        &mut self,
        hash: &Rc<RefCell<HashPairs>>,
        method_name: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        match method_name {
            "set" | "delete" | "clear" | "shift" => match method_name {
                "set" => {
                    if arguments.len() != 2 {
                        return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
                    }
                    let key = &arguments[0];
                    let value = arguments[1].clone();
                    if !crate::interpreter::value::hash_set_value(
                        &mut hash.borrow_mut(),
                        key,
                        value.clone(),
                    ) {
                        return Err(RuntimeError::type_error(
                            format!("Cannot use {} as hash key", key.type_name()),
                            span,
                        ));
                    }
                    Ok(value)
                }
                "delete" => {
                    if arguments.len() != 1 {
                        return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
                    }
                    let key = &arguments[0];
                    let deleted_value = match key {
                        Value::String(s) => hash
                            .borrow_mut()
                            .shift_remove(&crate::interpreter::value::StrKey(s)),
                        _ => {
                            let hash_key = match key.to_hash_key() {
                                Some(k) => k,
                                None => return Ok(Value::Null),
                            };
                            hash.borrow_mut().shift_remove(&hash_key)
                        }
                    };
                    Ok(deleted_value.unwrap_or(Value::Null))
                }
                "clear" => {
                    if !arguments.is_empty() {
                        return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                    }
                    hash.borrow_mut().clear();
                    Ok(Value::Null)
                }
                "shift" => {
                    if !arguments.is_empty() {
                        return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                    }
                    let mut hash_ref = hash.borrow_mut();
                    if hash_ref.is_empty() {
                        return Ok(Value::Null);
                    }
                    let (key, value) =
                        hash_ref
                            .shift_remove_index(0)
                            .ok_or_else(|| RuntimeError::General {
                                message: "unexpected error in hash shift".to_string(),
                                span,
                            })?;
                    Ok(Value::Array(Rc::new(RefCell::new(vec![
                        key.to_value(),
                        value,
                    ]))))
                }
                _ => unreachable!(),
            },
            _ => {
                {
                    let entries = hash.borrow();
                    if let Some(result) = super::hash_pure::hash_method_borrowed(
                        &entries,
                        method_name,
                        &arguments,
                        span,
                    ) {
                        return result;
                    }
                }
                let entries: Vec<(HashKey, Value)> = hash
                    .borrow()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                self.call_hash_method(&entries, method_name, arguments, span)
            }
        }
    }

    /// Call an array method on the receiver's `Rc<RefCell<Vec<Value>>>`:
    /// mutating methods operate on the cell, the borrowed/pure tiers run on
    /// a live borrow, and only closure-taking iterators pay the snapshot
    /// clone. Shared by `call_method` (Value::Method dispatch) and the
    /// direct `arr.method(args)` fast path in `evaluate_call`.
    pub(crate) fn call_array_method_on_rc(
        &mut self,
        arr: &Rc<RefCell<Vec<Value>>>,
        method_name: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        match method_name {
            "push" | "pop" | "clear" | "concat" => {
                // Mutating methods need the original Rc<RefCell>
                match method_name {
                    "push" => {
                        if arguments.len() != 1 {
                            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
                        }
                        arr.borrow_mut().push(arguments[0].clone());
                        // Return the array, not null. The VM compiles
                        // `arr.push(x)` to `Op::ArrayPush`, which leaves the
                        // array on the stack, so `a.push(1).push(2)` chained
                        // under `soli serve` and returned null under
                        // `soli test`. Ruby returns the array too.
                        Ok(Value::Array(arr.clone()))
                    }
                    "pop" => {
                        if !arguments.is_empty() {
                            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                        }
                        // Empty array pops to null, like `shift`, `first`, `last`, `min` and
                        // `max` already do in both engines — and like Ruby. Raising here made
                        // `pop` the only one of that family that could blow up, and only in the
                        // tree-walking interpreter: the VM's method table answered `pop` with
                        // null, so the same code raised in `soli test` and ran in `soli serve`.
                        Ok(arr.borrow_mut().pop().unwrap_or(Value::Null))
                    }
                    "clear" => {
                        if !arguments.is_empty() {
                            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                        }
                        arr.borrow_mut().clear();
                        Ok(Value::Null)
                    }
                    "concat" => {
                        // Validate every argument before mutating so a
                        // bad arg (or `arr.concat(arr)`) doesn't leave
                        // the receiver in a half-extended state.
                        let mut to_append: Vec<Value> = Vec::new();
                        for arg in arguments.iter() {
                            let other = match arg {
                                Value::Array(other_arr) => other_arr.borrow().clone(),
                                Value::Instance(inst) => {
                                    match inst.borrow().fields.get("__value").cloned() {
                                        Some(Value::Array(other_arr)) => other_arr.borrow().clone(),
                                        _ => {
                                            return Err(RuntimeError::type_error(
                                                "Array.concat() argument must be an Array",
                                                span,
                                            ))
                                        }
                                    }
                                }
                                _ => {
                                    return Err(RuntimeError::type_error(
                                        "Array.concat() argument must be an Array",
                                        span,
                                    ))
                                }
                            };
                            to_append.extend(other);
                        }
                        arr.borrow_mut().extend(to_append);
                        Ok(Value::Array(arr.clone()))
                    }
                    _ => unreachable!(),
                }
            }
            _ => {
                {
                    let items = arr.borrow();
                    if let Some(result) =
                        self.call_array_method_borrowed(&items, method_name, &arguments, span)
                    {
                        return result;
                    }
                    // Methods that never run user code can work
                    // directly on the live borrow — no re-entrant
                    // mutation of `arr` is possible, so the O(n)
                    // snapshot clone below is only needed for the
                    // closure-taking iterators.
                    if !Self::array_method_runs_user_code(method_name) {
                        return self.call_array_method(&items, method_name, arguments, span);
                    }
                }
                // Live, like the VM. The length is captured inside each
                // method; the borrow is dropped before the callback runs, so
                // a push or pop in the closure cannot double-borrow.
                self.call_array_user_method(arr, method_name, arguments, span)
            }
        }
    }

    /// Closure-taking array methods against the live receiver. Anything not
    /// listed still runs on a snapshot (a comparator that sorts a copy).
    fn call_array_user_method(
        &mut self,
        arr: &Rc<RefCell<Vec<Value>>>,
        method_name: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        match method_name {
            "map" | "filter" | "select" | "each" | "each_with_index" | "reduce" | "fold"
            | "find" | "any?" | "all?" | "sort_by" => {
                block_method_on_vm(arr, method_name, &arguments, span)
            }
            _ => {
                let items = arr.borrow().clone();
                self.call_array_method(&items, method_name, arguments, span)
            }
        }
    }

    /// Call a method on a Value.
    pub(crate) fn call_method(
        &mut self,
        method: Rc<ValueMethod>,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        crate::interpreter::executor::stop_on_block_break(
            self.call_method_on_receiver(method, arguments, span),
        )
    }

    fn call_method_on_receiver(
        &mut self,
        method: Rc<ValueMethod>,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        match *method.receiver {
            Value::Array(ref arr) => {
                self.call_array_method_on_rc(arr, &method.method_name, arguments, span)
            }
            Value::Hash(ref hash) => {
                self.call_hash_method_on_rc(hash, &method.method_name, arguments, span)
            }
            Value::QueryBuilder(ref qb) => {
                self.call_query_builder_method(qb.clone(), &method.method_name, arguments, span)
            }
            Value::String(ref s) => {
                if let Some(result) =
                    self.call_string_method_borrowed(s, &method.method_name, &arguments, span)
                {
                    result
                } else {
                    self.call_string_method(s, &method.method_name, arguments, span)
                }
            }
            // A DateTime is a native value, not an object, so it dispatches
            // like the other primitives rather than through a class.
            Value::DateTime(ts, zone) => {
                crate::interpreter::executor::calls::datetime_methods::call_datetime_method_impl(
                    ts,
                    zone,
                    &method.method_name,
                    &arguments,
                    span,
                )
            }
            Value::Int(n) => self.call_int_method(n, &method.method_name, arguments, span),
            Value::Float(n) => self.call_float_method(n, &method.method_name, arguments, span),
            Value::Bool(b) => self.call_bool_method(b, &method.method_name, arguments, span),
            Value::Null => self.call_null_method(&method.method_name, arguments, span),
            Value::Symbol(_) => {
                super::bool_methods::call_symbol_method_impl(&method.method_name, &arguments, span)
            }
            Value::Decimal(ref d) => {
                self.call_decimal_method(d.clone(), &method.method_name, arguments, span)
            }
            Value::Class(ref class) => match (class.name.as_str(), method.method_name.as_str()) {
                ("Cache", "fetch") => self.cache_fetch(arguments, span),
                _ => Err(RuntimeError::type_error(
                    format!("{}.{}() is not supported", class.name, method.method_name),
                    span,
                )),
            },
            Value::Instance(ref inst) => {
                let class_name = inst.borrow().class.name.clone();
                if let Some(matched) =
                    crate::interpreter::builtins::model::habtm::match_habtm_method(
                        &class_name,
                        &method.method_name,
                    )
                {
                    use crate::interpreter::builtins::model::habtm::{
                        habtm_add, habtm_remove, HabtmAction,
                    };
                    let result = match matched.action {
                        HabtmAction::Add => habtm_add(inst, &matched.relation, &arguments),
                        HabtmAction::Remove => habtm_remove(inst, &matched.relation, &arguments),
                    };
                    return result.map_err(|e| RuntimeError::new(e, span));
                }
                self.call_uploader_method(inst.clone(), &method.method_name, arguments, span)
            }
            _ => Err(RuntimeError::type_error(
                format!("{} does not support methods", method.receiver.type_name()),
                span,
            )),
        }
    }

    /// Dispatch an auto-generated uploader method on a model instance:
    /// `attach_<field>(file)` → `attach_upload(self, "<field>", file)`,
    /// `detach_<field>(blob_id?)` → `detach_upload(self, "<field>", blob_id)`,
    /// `<field>_url(blob_id?)` → `upload_url(self, "<field>", blob_id)`.
    /// The Soli helpers live in the app's `support.sl`; this function looks
    /// them up in the global environment and forwards through `call_value`.
    fn call_uploader_method(
        &mut self,
        inst: Rc<RefCell<crate::interpreter::value::Instance>>,
        method_name: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        use crate::interpreter::executor::access::member::{
            uploader_call, uploader_helper_args, uploader_helper_missing,
        };

        let (kind, field, helper_name) = uploader_call(method_name, span)?;
        let helper = self
            .environment
            .borrow()
            .get(helper_name)
            .ok_or_else(|| uploader_helper_missing(method_name, helper_name, span))?;
        let forwarded = uploader_helper_args(kind, field, Value::Instance(inst), arguments, span)?;
        self.call_value(helper, forwarded, span)
    }

    /// Array methods that invoke a user-supplied closure while iterating.
    /// They walk the live receiver one index at a time (the VM's rule): the
    /// length is captured up front, the borrow is dropped before the
    /// callback, and a shrink past the current index ends the loop. A method
    /// missing from this list and from `call_array_user_method` still runs
    /// on a snapshot. Keep both lists in step with `call_array_method`.
    fn array_method_runs_user_code(name: &str) -> bool {
        matches!(
            name,
            "map"
                | "filter"
                | "select"
                | "each"
                | "each_with_index"
                | "reduce"
                | "fold"
                | "find"
                | "any?"
                | "all?"
                | "none?"
                | "one?"
                | "count"
                | "reject"
                | "sort"
                | "sort_by"
        )
    }

    fn call_array_method_borrowed(
        &self,
        items: &[Value],
        method_name: &str,
        arguments: &[Value],
        span: Span,
    ) -> Option<RuntimeResult<Value>> {
        match method_name {
            "reverse" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                let mut result = items.to_vec();
                result.reverse();
                Some(Ok(Value::Array(Rc::new(RefCell::new(result)))))
            }
            "uniq" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                // Shared with the VM and `array_uniq` below — this borrowed
                // fast path is the one a plain `[...].uniq()` actually reaches,
                // so an inline copy here silently kept the quadratic behaviour
                // after the shared helper was fixed.
                let result = super::array_ops::uniq_values(items);
                Some(Ok(Value::Array(Rc::new(RefCell::new(result)))))
            }
            "compact" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                let result: Vec<Value> = items
                    .iter()
                    .filter(|v| !matches!(v, Value::Null))
                    .cloned()
                    .collect();
                Some(Ok(Value::Array(Rc::new(RefCell::new(result)))))
            }
            "first" | "last" => Some(
                super::array_ops::first_or_last(items, method_name == "last", arguments)
                    .map_err(|e| RuntimeError::type_error(e, span)),
            ),
            "empty?" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                Some(Ok(Value::Bool(items.is_empty())))
            }
            "includes?" | "include?" | "contains" | "contains?" => {
                if arguments.len() != 1 {
                    return Some(Err(RuntimeError::wrong_arity(1, arguments.len(), span)));
                }
                Some(Ok(Value::Bool(items.contains(&arguments[0]))))
            }
            "index_of" => {
                if arguments.len() != 1 {
                    return Some(Err(RuntimeError::wrong_arity(1, arguments.len(), span)));
                }
                let idx = items
                    .iter()
                    .position(|v| v == &arguments[0])
                    .map(|i| i as i64)
                    .unwrap_or(-1);
                Some(Ok(Value::Int(idx)))
            }
            "get" => {
                if arguments.len() != 1 {
                    return Some(Err(RuntimeError::wrong_arity(1, arguments.len(), span)));
                }
                let idx = match &arguments[0] {
                    Value::Int(n) => *n,
                    _ => {
                        return Some(Err(RuntimeError::type_error(
                            "get expects an integer index",
                            span,
                        )))
                    }
                };
                let idx_usize = if idx < 0 {
                    (items.len() as i64 + idx) as usize
                } else {
                    idx as usize
                };
                // Out of range reads as null, matching the VM and the rest of
                // the family — `hash.get`, `first`, `last`, `pop` and `shift`
                // all answer null rather than raising. Bracket indexing keeps
                // raising; `get` is the deliberately forgiving form.
                Some(Ok(items.get(idx_usize).cloned().unwrap_or(Value::Null)))
            }
            "length" | "len" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                Some(Ok(Value::Int(items.len() as i64)))
            }
            "to_string" => {
                if !arguments.is_empty() {
                    return Some(Err(RuntimeError::wrong_arity(0, arguments.len(), span)));
                }
                let mut total_len = 2;
                for (i, value) in items.iter().enumerate() {
                    total_len += value.display_len();
                    if i > 0 {
                        total_len += 2;
                    }
                }
                let mut result = String::with_capacity(total_len);
                result.push('[');
                for (i, value) in items.iter().enumerate() {
                    if i > 0 {
                        result.push_str(", ");
                    }
                    value.write_to_string(&mut result);
                }
                result.push(']');
                Some(Ok(Value::String(result.into())))
            }
            "join" => {
                // The general path writes an instance by its own `to_s`.
                if items.iter().any(Value::has_user_to_s) {
                    return None;
                }
                if arguments.len() > 1 {
                    return Some(Err(RuntimeError::wrong_arity(1, arguments.len(), span)));
                }
                let delim = match arguments.first() {
                    None => "",
                    Some(Value::String(d)) => d.as_ref(),
                    Some(_) => {
                        return Some(Err(RuntimeError::type_error(
                            "join expects a string delimiter",
                            span,
                        )))
                    }
                };
                Some(Ok(Value::String(
                    super::array_ops::join_values(items, delim).into(),
                )))
            }
            _ => None,
        }
    }

    /// Handle array methods.
    pub(crate) fn call_array_method(
        &mut self,
        items: &[Value],
        method_name: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        match method_name {
            "map" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "filter" | "select" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "each" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "each_with_index" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "index_of" => {
                if arguments.len() != 1 {
                    return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
                }
                let idx = items
                    .iter()
                    .position(|v| v == &arguments[0])
                    .map(|i| i as i64)
                    .unwrap_or(-1);
                Ok(Value::Int(idx))
            }
            "reduce" | "fold" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "find" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "any?" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "all?" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "sort" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "sort_by" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "reverse" => self.array_reverse(items, arguments, span),
            "uniq" => self.array_uniq(items, arguments, span),
            "intersection" => self.array_intersection(items, arguments, span),
            "union" => self.array_union(items, arguments, span),
            "difference" => self.array_difference(items, arguments, span),
            "compact" => self.array_compact(items, arguments, span),
            "compact_blank" => self.array_compact_blank(items, arguments, span),
            "flatten" => self.array_flatten(items, arguments, span),
            "first" => self.array_first(items, arguments, span),
            "last" => self.array_last(items, arguments, span),
            "empty?" => self.array_empty(items, arguments, span),
            "includes?" | "include?" | "contains" | "contains?" => {
                self.array_include(items, arguments, span)
            }
            "sample" => self.array_sample(items, arguments, span),
            "shuffle" => self.array_shuffle(items, arguments, span),
            "take" => self.array_take(items, arguments, span),
            "drop" => self.array_drop(items, arguments, span),
            "slice" => self.array_slice(items, arguments, span),
            "zip" => self.array_zip(items, arguments, span),
            "sum" => self.array_sum(items, arguments, span),
            "min" => self.array_min(items, arguments, span),
            "max" => self.array_max(items, arguments, span),
            "push" => self.array_push(items, arguments, span),
            "pop" => self.array_pop(items, arguments, span),
            "clear" => self.array_clear(items, arguments, span),
            "delete" => self.array_delete(items, arguments, span),
            "delete_at" => self.array_delete_at(items, arguments, span),
            "shift" => self.array_shift(items, arguments, span),
            "unshift" => self.array_unshift(items, arguments, span),
            "insert" => self.array_insert(items, arguments, span),
            "rotate" => self.array_rotate(items, arguments, span),
            "reject" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "none?" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "one?" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "values_at" => self.array_values_at(items, arguments, span),
            "count" => block_method_on_vm(
                &Rc::new(RefCell::new(items.to_vec())),
                method_name,
                &arguments,
                span,
            ),
            "get" => self.array_get(items, arguments, span),
            "dig" => self.array_dig(items, arguments, span),
            "pluck" => Self::array_pluck(items, arguments, span),
            "sum_by" | "group_by" | "index_by" | "count_by" | "avg_by" | "uniq_by" | "max_by"
            | "min_by" => {
                if arguments.len() != 1 {
                    return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
                }
                let f = &arguments[0];
                super::array_ops::check_field_arg(method_name, f)
                    .map_err(|msg| RuntimeError::type_error(&msg, span))?;
                Ok(match method_name {
                    "sum_by" => super::array_ops::sum_by(items, f, span)?,
                    "group_by" => super::array_ops::group_by_field(items, f),
                    "index_by" => super::array_ops::index_by(items, f),
                    "avg_by" => super::array_ops::avg_by(items, f),
                    "max_by" => super::array_ops::max_by(items, f),
                    "min_by" => super::array_ops::min_by(items, f),
                    "uniq_by" => {
                        Value::Array(Rc::new(RefCell::new(super::array_ops::uniq_by(items, f))))
                    }
                    _ => super::array_ops::count_by(items, f),
                })
            }
            "filter_by" | "find_by" => {
                if arguments.len() != 2 {
                    return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
                }
                let (f, wanted) = (&arguments[0], &arguments[1]);
                super::array_ops::check_field_arg(method_name, f)
                    .map_err(|msg| RuntimeError::type_error(&msg, span))?;
                Ok(if method_name == "find_by" {
                    super::array_ops::find_by(items, f, wanted)
                } else {
                    Value::Array(Rc::new(RefCell::new(super::array_ops::filter_by(
                        items, f, wanted,
                    ))))
                })
            }
            "tally" | "avg" => {
                if !arguments.is_empty() {
                    return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
                }
                Ok(if method_name == "avg" {
                    super::array_ops::avg(items)
                } else {
                    super::array_ops::tally(items)
                })
            }
            "pick" => Self::array_pick(items, arguments, span),
            "length" | "len" | "size" => self.array_length(items, arguments, span),
            // `to_s` is the Ruby-conventional alias. The VM answered it and the
            // interpreter did not, so `[1, 2].to_s()` worked in production and
            // raised in tests — the same gap that hashes had.
            "to_string" | "to_s" => self.array_to_string(items, arguments, span),
            "to_json" => match crate::interpreter::value::stringify_array_to_string(items) {
                Ok(json) => Ok(Value::String(json.into())),
                Err(e) => Err(RuntimeError::General { message: e, span }),
            },
            "join" => self.array_join(items, arguments, span),
            // ActiveRecord-style chainable query methods that also work on a
            // materialized array (has_many/has_one accessors return arrays).
            // Controllers written with Rails habits do
            // `org.contacts.order(...).all()`, which should succeed on the
            // preloaded array rather than error.
            "all" => Ok(Value::Array(Rc::new(RefCell::new(items.to_vec())))),
            "includes" => Ok(Value::Array(Rc::new(RefCell::new(items.to_vec())))),
            // Shared with the VM so the two cannot order differently.
            "order" | "reorder" => super::array_ops::order_array(items, &arguments)
                .map(|sorted| Value::Array(Rc::new(RefCell::new(sorted))))
                .map_err(|e| RuntimeError::type_error(e, span)),
            "is_a?" => {
                if arguments.len() != 1 {
                    return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
                }
                let class_name = match &arguments[0] {
                    Value::String(s) => s.as_ref(),
                    _ => {
                        return Err(RuntimeError::type_error(
                            "is_a? expects a string argument",
                            span,
                        ))
                    }
                };
                Ok(Value::Bool(class_name == "array" || class_name == "object"))
            }
            _ => Err(RuntimeError::no_such_property(
                "Array".to_string(),
                method_name.to_string(),
                span,
            )),
        }
    }

    fn array_reverse(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        // Clone-then-reverse, deliberately: it looks like two passes where
        // `iter().rev().cloned().collect()` is one, but it measures 12-15% faster
        // (20k and 200k elements). The clone is a forward vectorized memcpy and the
        // reverse is a vectorized two-pointer swap, while collecting from a reversed
        // iterator is a backwards scalar walk that defeats the prefetcher.
        let mut result = items.to_vec();
        result.reverse();
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_uniq(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let result = super::array_ops::uniq_values(items);
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_intersection(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let other = extract_array_arg(&arguments[0], "intersection", span)?;
        let result = super::array_ops::intersection_values(items, &other);
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_union(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let other = extract_array_arg(&arguments[0], "union", span)?;
        let result = super::array_ops::union_values(items, &other);
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_difference(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let other = extract_array_arg(&arguments[0], "difference", span)?;
        let result = super::array_ops::difference_values(items, &other);
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_compact(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let result = super::array_ops::compact_values(items);
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_compact_blank(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let result: Vec<Value> = items
            .iter()
            .filter(|v| !Self::is_blank(v))
            .cloned()
            .collect();
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn is_blank(value: &Value) -> bool {
        match value {
            Value::Null => true,
            Value::String(s) => s.trim().is_empty(),
            Value::Array(a) => a.borrow().is_empty(),
            Value::Hash(h) => h.borrow().is_empty(),
            _ => false,
        }
    }

    fn array_flatten(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        let depth = match arguments.len() {
            0 => None,
            1 => match &arguments[0] {
                Value::Int(n) if *n >= 0 => Some(*n as usize),
                _ => {
                    return Err(RuntimeError::type_error(
                        "flatten expects a non-negative integer",
                        span,
                    ))
                }
            },
            _ => return Err(RuntimeError::wrong_arity(1, arguments.len(), span)),
        };
        let result = super::array_ops::flatten_values(items, depth);
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_first(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        super::array_ops::first_or_last(items, false, &arguments)
            .map_err(|e| RuntimeError::type_error(e, span))
    }

    fn array_last(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        super::array_ops::first_or_last(items, true, &arguments)
            .map_err(|e| RuntimeError::type_error(e, span))
    }

    fn array_empty(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        Ok(Value::Bool(items.is_empty()))
    }

    fn array_include(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        Ok(Value::Bool(items.contains(&arguments[0])))
    }

    fn array_sample(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        if items.is_empty() {
            return Ok(Value::Null);
        }
        use rand::seq::SliceRandom;
        use rand::thread_rng;
        soli_ctx::render_reads::note_outside();
        let mut rng = thread_rng();
        Ok(items.choose(&mut rng).cloned().unwrap_or(Value::Null))
    }

    fn array_shuffle(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        use rand::seq::SliceRandom;
        use rand::thread_rng;
        let mut result = items.to_vec();
        soli_ctx::render_reads::note_outside();
        let mut rng = thread_rng();
        result.shuffle(&mut rng);
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_take(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let n = match &arguments[0] {
            Value::Int(n) if *n >= 0 => *n as usize,
            _ => {
                return Err(RuntimeError::type_error(
                    "take expects a non-negative integer",
                    span,
                ))
            }
        };
        let result: Vec<Value> = items.iter().take(n).cloned().collect();
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_drop(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let n = match &arguments[0] {
            Value::Int(n) if *n >= 0 => *n as usize,
            _ => {
                return Err(RuntimeError::type_error(
                    "drop expects a non-negative integer",
                    span,
                ))
            }
        };
        let result: Vec<Value> = items.iter().skip(n).cloned().collect();
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_slice(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        _span: Span,
    ) -> RuntimeResult<Value> {
        let start = if !arguments.is_empty() {
            match &arguments[0] {
                Value::Int(n) => Some(*n),
                _ => None,
            }
        } else {
            None
        };
        let end = if arguments.len() >= 2 {
            match &arguments[1] {
                Value::Int(n) => Some(*n),
                _ => None,
            }
        } else {
            None
        };
        let len = items.len() as i64;
        let start_idx = match start {
            Some(s) if s < 0 => (len + s).max(0) as usize,
            Some(s) => (s as usize).min(len as usize),
            None => 0,
        };
        let end_idx = match end {
            Some(e) if e < 0 => (len + e).max(0) as usize,
            Some(e) => (e as usize).min(len as usize),
            None => len as usize,
        };
        let result: Vec<Value> = items
            .iter()
            .skip(start_idx)
            .take(end_idx.saturating_sub(start_idx))
            .cloned()
            .collect();
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_zip(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let other = match &arguments[0] {
            Value::Array(arr) => arr.borrow().clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "zip expects an array argument",
                    span,
                ))
            }
        };

        let result: Vec<Value> = items
            .iter()
            .zip(other.iter())
            .map(|(a, b)| Value::Array(Rc::new(RefCell::new(vec![a.clone(), b.clone()]))))
            .collect();
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_sum(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        super::array_ops::sum(items, span)
    }

    fn array_min(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        Ok(super::array_ops::min_or_max(items, false))
    }

    fn array_max(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        Ok(super::array_ops::min_or_max(items, true))
    }

    fn array_push(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let mut new_arr = items.to_vec();
        new_arr.push(arguments[0].clone());
        Ok(Value::Array(Rc::new(RefCell::new(new_arr))))
    }

    fn array_pop(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let mut new_arr = items.to_vec();
        new_arr.pop();
        Ok(Value::Array(Rc::new(RefCell::new(new_arr))))
    }

    fn array_clear(
        &mut self,
        _items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        Ok(Value::Array(Rc::new(RefCell::new(Vec::new()))))
    }

    fn array_get(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let idx = match &arguments[0] {
            Value::Int(n) => *n,
            _ => {
                return Err(RuntimeError::type_error(
                    "get expects an integer index",
                    span,
                ))
            }
        };
        let idx_usize = if idx < 0 {
            (items.len() as i64 + idx) as usize
        } else {
            idx as usize
        };
        items
            .get(idx_usize)
            .cloned()
            .ok_or(RuntimeError::IndexOutOfBounds {
                index: idx,
                length: items.len(),
                span,
            })
    }

    fn array_dig(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }

        let mut current: Option<Value> = Some(Value::Array(Rc::new(RefCell::new(items.to_vec()))));
        for key in arguments {
            current = match current.take() {
                Some(Value::Hash(hash)) => {
                    let hash_key = key.to_hash_key();
                    if let Some(hash_key) = hash_key {
                        let hash_ref = hash.borrow();
                        hash_ref.get(&hash_key).cloned()
                    } else {
                        None
                    }
                }
                Some(Value::Array(arr)) => {
                    if let Value::Int(idx) = key {
                        let arr_ref = arr.borrow();
                        let idx = if idx < 0 {
                            arr_ref.len() as i64 + idx
                        } else {
                            idx
                        };
                        let idx = idx as usize;
                        if idx < arr_ref.len() {
                            Some(arr_ref[idx].clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if current.is_none() {
                return Ok(Value::Null);
            }
        }
        Ok(current.unwrap_or(Value::Null))
    }

    fn array_pluck(items: &[Value], arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.is_empty() {
            return Err(RuntimeError::new(
                "pluck() requires at least one field name or index",
                span,
            ));
        }

        let mut result = Vec::with_capacity(items.len());

        for item in items {
            if arguments.len() == 1 {
                let v = Self::extract_pluck_field(item, &arguments[0]);
                result.push(v);
            } else {
                let row: Vec<Value> = arguments
                    .iter()
                    .map(|k| Self::extract_pluck_field(item, k))
                    .collect();
                result.push(Value::Array(Rc::new(RefCell::new(row))));
            }
        }

        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn array_pick(items: &[Value], arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        if arguments.is_empty() {
            return Err(RuntimeError::new(
                "pick() requires at least one field name or index",
                span,
            ));
        }

        if items.is_empty() {
            return Ok(Value::Null);
        }

        let first = &items[0];

        if arguments.len() == 1 {
            return Ok(Self::extract_pluck_field(first, &arguments[0]));
        }

        let row: Vec<Value> = arguments
            .iter()
            .map(|k| Self::extract_pluck_field(first, k))
            .collect();

        Ok(Value::Array(Rc::new(RefCell::new(row))))
    }

    /// Delegates to the shared accessor so `pluck`, `pick` and every
    /// field-keyed method read a record identically — including instances,
    /// which is what rows from the ORM are.
    fn extract_pluck_field(value: &Value, key: &Value) -> Value {
        super::array_ops::field_of(value, key)
    }

    fn array_length(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        Ok(Value::Int(items.len() as i64))
    }

    fn array_to_string(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        let parts: Vec<String> = items.iter().map(|v| format!("{}", v)).collect();
        Ok(Value::String(format!("[{}]", parts.join(", ")).into()))
    }

    fn array_join(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() > 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let items = &self.items_as_text(items, span)?[..];
        let delim = match arguments.first() {
            None => "",
            Some(Value::String(d)) => d.as_ref(),
            Some(_) => {
                return Err(RuntimeError::type_error(
                    "join expects a string delimiter",
                    span,
                ))
            }
        };
        Ok(Value::String(
            super::array_ops::join_values(items, delim).into(),
        ))
    }

    fn array_delete(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let val = &arguments[0];
        if items.contains(val) {
            let new_arr: Vec<Value> = items.iter().filter(|v| *v != val).cloned().collect();
            Ok(Value::Array(Rc::new(RefCell::new(new_arr))))
        } else {
            Ok(Value::Null)
        }
    }

    fn array_delete_at(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let idx = match &arguments[0] {
            Value::Int(i) => {
                if *i >= 0 {
                    *i as usize
                } else {
                    items.len().saturating_sub((-*i) as usize)
                }
            }
            _ => {
                return Err(RuntimeError::type_error(
                    "delete_at expects an integer index",
                    span,
                ))
            }
        };
        if idx < items.len() {
            let _removed = items[idx].clone();
            let mut new_arr = items.to_vec();
            new_arr.remove(idx);
            Ok(Value::Array(Rc::new(RefCell::new(new_arr))))
        } else {
            Ok(Value::Null)
        }
    }

    fn array_shift(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if !arguments.is_empty() {
            return Err(RuntimeError::wrong_arity(0, arguments.len(), span));
        }
        if items.is_empty() {
            return Ok(Value::Null);
        }
        let mut new_arr = items.to_vec();
        new_arr.remove(0);
        Ok(Value::Array(Rc::new(RefCell::new(new_arr))))
    }

    fn array_unshift(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        _span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.is_empty() {
            return Ok(Value::Array(Rc::new(RefCell::new(items.to_vec()))));
        }
        let mut new_arr = arguments.clone();
        new_arr.extend(items.iter().cloned());
        Ok(Value::Array(Rc::new(RefCell::new(new_arr))))
    }

    fn array_insert(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() < 2 {
            return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
        }
        let idx = match &arguments[0] {
            Value::Int(i) => {
                if *i >= 0 {
                    *i as usize
                } else {
                    items.len().saturating_sub((-*i) as usize)
                }
            }
            _ => {
                return Err(RuntimeError::type_error(
                    "insert expects an integer index",
                    span,
                ))
            }
        };
        let mut new_arr = items.to_vec();
        let vals = &arguments[1..];
        let insert_at = idx.min(new_arr.len());
        let mut tail = new_arr.split_off(insert_at);
        new_arr.extend(vals.iter().cloned());
        new_arr.append(&mut tail);
        Ok(Value::Array(Rc::new(RefCell::new(new_arr))))
    }

    fn array_rotate(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() > 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let count = match arguments.first() {
            Some(Value::Int(n)) => *n,
            None => 1,
            _ => return Err(RuntimeError::type_error("rotate expects an integer", span)),
        };
        if items.is_empty() {
            return Ok(Value::Array(Rc::new(RefCell::new(Vec::new()))));
        }
        let len = items.len() as i64;
        let normalized = ((count % len) + len) % len;
        let split_at = normalized as usize;
        let rotated: Vec<Value> = items[split_at..]
            .iter()
            .chain(items[..split_at].iter())
            .cloned()
            .collect();
        Ok(Value::Array(Rc::new(RefCell::new(rotated))))
    }

    fn array_values_at(
        &mut self,
        items: &[Value],
        arguments: Vec<Value>,
        _span: Span,
    ) -> RuntimeResult<Value> {
        let mut result = Vec::new();
        for arg in &arguments {
            match arg {
                Value::Int(i) => {
                    let idx = if *i >= 0 {
                        *i as usize
                    } else {
                        items.len().saturating_sub((-*i) as usize)
                    };
                    if idx < items.len() {
                        result.push(items[idx].clone());
                    } else {
                        result.push(Value::Null);
                    }
                }
                Value::Array(indices) => {
                    for i in indices.borrow().iter() {
                        if let Value::Int(n) = i {
                            let idx = if *n >= 0 {
                                *n as usize
                            } else {
                                items.len().saturating_sub((-*n) as usize)
                            };
                            if idx < items.len() {
                                result.push(items[idx].clone());
                            } else {
                                result.push(Value::Null);
                            }
                        }
                    }
                }
                _ => {
                    result.push(Value::Null);
                }
            }
        }
        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    fn cache_fetch(&mut self, arguments: Vec<Value>, span: Span) -> RuntimeResult<Value> {
        crate::interpreter::builtins::cache::fetch(&arguments, span, |block| {
            self.call_value(block, Vec::new(), span)
        })
    }
}

fn extract_array_arg(
    value: &crate::interpreter::value::Value,
    method_name: &str,
    span: Span,
) -> RuntimeResult<Vec<crate::interpreter::value::Value>> {
    use crate::interpreter::value::Value;
    match value {
        Value::Array(arr) => Ok(arr.borrow().clone()),
        Value::Instance(inst) => match inst.borrow().fields.get("__value").cloned() {
            Some(Value::Array(arr)) => Ok(arr.borrow().clone()),
            _ => Err(RuntimeError::type_error(
                format!("Array.{}() argument must be an Array", method_name),
                span,
            )),
        },
        _ => Err(RuntimeError::type_error(
            format!("Array.{}() argument must be an Array", method_name),
            span,
        )),
    }
}
