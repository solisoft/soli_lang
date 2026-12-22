//! Method call evaluation (continued) - Hash methods.

use std::cell::RefCell;
use std::rc::Rc;

use crate::error::RuntimeError;
use crate::interpreter::executor::{Interpreter, RuntimeResult};
use crate::interpreter::value::{Function, HashKey, Value};
use crate::span::Span;

use crate::interpreter::value::HashPairs;

impl Interpreter {
    /// Handle hash methods.
    pub(crate) fn call_hash_method(
        &mut self,
        entries: &[(HashKey, Value)],
        method_name: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        match method_name {
            "fetch" if arguments.len() == 2 => {
                let argc = crate::vm::vm_calls::block_argc(&arguments[1], 1);
                self.on_vm(|vm| vm.invoke_callable(arguments[1].clone(), &arguments[..argc], span))
            }
            "map" => self.hash_map(entries, arguments, span),
            "filter" => self.hash_filter(entries, arguments, span),
            "each" => self.hash_each(entries, arguments, span),
            "transform_values" => self.hash_transform_values(entries, arguments, span),
            "transform_keys" => self.hash_transform_keys(entries, arguments, span),
            "select" => self.hash_select(entries, arguments, span),
            "reject" => self.hash_reject(entries, arguments, span),
            "each_key" => self.hash_each_key(entries, arguments, span),
            "each_value" => self.hash_each_value(entries, arguments, span),
            "keep_if" => self.hash_keep_if(entries, arguments, span),
            "delete_if" => self.hash_delete_if(entries, arguments, span),
            "all?" => self.hash_all(entries, arguments, span),
            "any?" => self.hash_any(entries, arguments, span),
            _ => Err(RuntimeError::no_such_property(
                "Hash".to_string(),
                method_name.to_string(),
                span,
            )),
        }
    }

    /// Call a `(key, value)` hash closure on the VM: two arguments when it
    /// declares two parameters or more, else a single `[key, value]` pair.
    #[inline]
    fn invoke_hash_kv(
        &mut self,
        func: &Rc<Function>,
        key_value: Value,
        value: Value,
        span: Span,
    ) -> RuntimeResult<Value> {
        let args = match func.params.len() {
            0 => Vec::new(),
            1 => vec![Value::Array(Rc::new(RefCell::new(vec![key_value, value])))],
            _ => vec![key_value, value],
        };
        crate::tree_log::note_fn(func);
        self.call_function(func, args).map_err(|e| match e {
            RuntimeError::BlockBreak(_) => RuntimeError::BlockBreak(span),
            other => other,
        })
    }

    /// Call a single-argument hash closure (`transform_values`/`transform_keys`/
    /// `each_key`/`each_value`) on the VM with `bound`.
    #[inline]
    fn invoke_hash_single(
        &mut self,
        func: &Rc<Function>,
        bound: Value,
        span: Span,
    ) -> RuntimeResult<Value> {
        let args = if func.params.is_empty() {
            Vec::new()
        } else {
            vec![bound]
        };
        crate::tree_log::note_fn(func);
        self.call_function(func, args).map_err(|e| match e {
            RuntimeError::BlockBreak(_) => RuntimeError::BlockBreak(span),
            other => other,
        })
    }

    fn hash_map(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "map expects a function argument",
                    span,
                ))
            }
        };

        let mut result: HashPairs = HashPairs::default();
        for (key, value) in entries {
            let v = self.invoke_hash_kv(&func, key.to_value(), value.clone(), span)?;
            if let Value::Array(arr) = v {
                let arr = arr.borrow();
                if arr.len() == 2 {
                    let hash_key = arr[0].to_hash_key().ok_or_else(|| {
                        RuntimeError::type_error("hash key must be hashable", span)
                    })?;
                    result.insert(hash_key, arr[1].clone());
                }
            }
        }

        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    fn hash_filter(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "filter expects a function argument",
                    span,
                ))
            }
        };

        let mut result: HashPairs = HashPairs::default();
        for (key, value) in entries {
            let result_value = self.invoke_hash_kv(&func, key.to_value(), value.clone(), span)?;
            if result_value.is_truthy() {
                result.insert(key.clone(), value.clone());
            }
        }

        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    fn hash_each(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "each expects a function argument",
                    span,
                ))
            }
        };

        for (key, value) in entries {
            self.invoke_hash_kv(&func, key.to_value(), value.clone(), span)?;
        }

        let result: HashPairs = entries.iter().cloned().collect();
        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    fn hash_transform_values(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "transform_values expects a function argument",
                    span,
                ))
            }
        };

        let mut result: HashPairs = HashPairs::default();
        for (key, value) in entries {
            let new_value = self.invoke_hash_single(&func, value.clone(), span)?;
            result.insert(key.clone(), new_value);
        }

        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    fn hash_transform_keys(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "transform_keys expects a function argument",
                    span,
                ))
            }
        };

        let mut result: HashPairs = HashPairs::default();
        for (key, value) in entries {
            let new_key = self.invoke_hash_single(&func, key.to_value(), span)?;
            let new_hash_key = new_key.to_hash_key().ok_or_else(|| {
                RuntimeError::type_error("transformed key must be hashable", span)
            })?;
            result.insert(new_hash_key, value.clone());
        }

        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    fn hash_select(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "select expects a function argument",
                    span,
                ))
            }
        };

        let mut result: HashPairs = HashPairs::default();
        for (key, value) in entries {
            let result_value = self.invoke_hash_kv(&func, key.to_value(), value.clone(), span)?;
            if result_value.is_truthy() {
                result.insert(key.clone(), value.clone());
            }
        }

        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    fn hash_reject(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "reject expects a function argument",
                    span,
                ))
            }
        };

        let mut result: HashPairs = HashPairs::default();
        for (key, value) in entries {
            let result_value = self.invoke_hash_kv(&func, key.to_value(), value.clone(), span)?;
            if !result_value.is_truthy() {
                result.insert(key.clone(), value.clone());
            }
        }

        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    fn hash_each_key(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "each_key expects a function argument",
                    span,
                ))
            }
        };

        for (key, _value) in entries {
            self.invoke_hash_single(&func, key.to_value(), span)?;
        }

        let result: HashPairs = entries.iter().cloned().collect();
        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    fn hash_each_value(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "each_value expects a function argument",
                    span,
                ))
            }
        };

        for (_key, value) in entries {
            self.invoke_hash_single(&func, value.clone(), span)?;
        }

        let result: HashPairs = entries.iter().cloned().collect();
        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    fn hash_keep_if(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "keep_if expects a function argument",
                    span,
                ))
            }
        };

        let mut result: HashPairs = HashPairs::default();
        for (key, value) in entries {
            let result_value = self.invoke_hash_kv(&func, key.to_value(), value.clone(), span)?;
            if result_value.is_truthy() {
                result.insert(key.clone(), value.clone());
            }
        }

        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    fn hash_delete_if(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "delete_if expects a function argument",
                    span,
                ))
            }
        };

        let mut result: HashPairs = HashPairs::default();
        for (key, value) in entries {
            let result_value = self.invoke_hash_kv(&func, key.to_value(), value.clone(), span)?;
            if !result_value.is_truthy() {
                result.insert(key.clone(), value.clone());
            }
        }

        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    fn hash_all(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.is_empty() {
            return Ok(Value::Bool(true));
        }
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "all? expects a function argument",
                    span,
                ))
            }
        };

        for (key, value) in entries {
            let result_value = self.invoke_hash_kv(&func, key.to_value(), value.clone(), span)?;
            if !result_value.is_truthy() {
                return Ok(Value::Bool(false));
            }
        }

        Ok(Value::Bool(true))
    }

    fn hash_any(
        &mut self,
        entries: &[(HashKey, Value)],
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        if arguments.is_empty() {
            return Ok(Value::Bool(!entries.is_empty()));
        }
        if arguments.len() != 1 {
            return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
        }
        let func = match &arguments[0] {
            Value::Function(f) => f.clone(),
            _ => {
                return Err(RuntimeError::type_error(
                    "any? expects a function argument",
                    span,
                ))
            }
        };

        for (key, value) in entries {
            let result_value = self.invoke_hash_kv(&func, key.to_value(), value.clone(), span)?;
            if result_value.is_truthy() {
                return Ok(Value::Bool(true));
            }
        }

        Ok(Value::Bool(false))
    }
}
