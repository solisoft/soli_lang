//! Validate service contracts and detach mutable data at the construction boundary.
use super::vm::Vm;
use crate::ast::constraint::{Number, Sample};
use crate::ast::{Constraint, TypeAnnotation, TypeKind};
use crate::error::RuntimeError;
use crate::interpreter::{
    domain,
    value::{Class, HashKey, HashPairs, Instance, Value},
};
use crate::span::Span;
use std::{cell::RefCell, rc::Rc};

/// What `value`, already of the right type, breaks of `constraint`.
fn broken(constraint: &Constraint, value: &Value) -> Result<Option<String>, String> {
    let sample = match value {
        Value::Int(n) => Sample::Number(Number::Int(*n)),
        Value::Float(n) => Sample::Number(Number::Float(*n)),
        Value::String(text) => Sample::Text(text),
        Value::Array(items) => Sample::List(items.borrow().len()),
        _ => return Ok(None),
    };
    if let Some(message) = constraint.refusal(sample) {
        return Ok(Some(message));
    }
    if let (Some(pattern), Value::String(text)) = (&constraint.format, value) {
        if !crate::regex_cache::get_safe_regex(pattern)?.is_match(text) {
            return Ok(Some(format!("match {pattern}")));
        }
    }
    Ok(None)
}

impl Vm {
    pub(super) fn prepare_contract(
        &mut self,
        class: &Rc<Class>,
        instance: &Rc<RefCell<Instance>>,
        path: &str,
        depth: usize,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let fields = class
            .field_init
            .borrow()
            .as_ref()
            .and_then(|init| init.contract.clone());
        let Some(fields) = fields else { return Ok(()) };
        for (name, ty) in fields.iter() {
            let value = instance
                .borrow()
                .fields
                .get(name)
                .cloned()
                .unwrap_or(Value::Null);
            let value = self.contract_value(
                class,
                Some(ty),
                value,
                &format!("{path}.{name}"),
                depth,
                span,
            )?;
            instance.borrow_mut().set(name.clone(), value);
        }
        Ok(())
    }

    // None denotes an arbitrary JSON value inside a bare Array or Hash.
    fn contract_value(
        &mut self,
        owner: &Rc<Class>,
        ty: Option<&TypeAnnotation>,
        value: Value,
        path: &str,
        depth: usize,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        if depth >= 32 {
            return Err(RuntimeError::new(
                format!("{path}: struct nesting exceeds 32 levels"),
                span,
            ));
        }
        let refused = |message: String| RuntimeError::Thrown {
            value: domain::violation_for(
                owner,
                &domain::Invariant {
                    method: String::new(),
                    message: format!("{path} must {message}"),
                    field: Some(path.rsplit('.').next().unwrap_or(path).to_string()),
                },
            ),
            span,
        };
        let fail = || {
            let expected = ty.map_or_else(|| "a JSON value".into(), ToString::to_string);
            refused(format!("be {expected}"))
        };
        let kind = ty.map(|t| &t.kind);
        if let Some(TypeKind::Constrained(ty)) = kind {
            let check = |value: &Value| match broken(&ty.constraint, value) {
                Ok(None) => Ok(()),
                Ok(Some(message)) => Err(refused(message)),
                Err(e) => Err(RuntimeError::new(format!("{path}: {e}"), span)),
            };
            // A list is measured before its items are read one by one.
            let list = !matches!(&ty.base.kind, TypeKind::Named(n) if n != "Array");
            let measured = list && matches!(value, Value::Array(_));
            if measured {
                check(&value)?;
            }
            let value = self.contract_value(owner, Some(&ty.base), value, path, depth, span)?;
            if !measured {
                check(&value)?;
            }
            return Ok(value);
        }
        if let Some(TypeKind::Nullable(inner)) = kind {
            if matches!(value, Value::Null) {
                return Ok(value);
            }
            return self.contract_value(owner, Some(inner), value, path, depth, span);
        }
        let name = match kind {
            Some(TypeKind::Named(n)) => Some(n.as_str()),
            _ => None,
        };
        match name {
            Some("String" | "Bool" | "Float" | "Int") => {
                return if matches!(
                    (name, &value),
                    (Some("String"), Value::String(_))
                        | (Some("Bool"), Value::Bool(_))
                        | (Some("Float" | "Int"), Value::Int(_))
                        | (Some("Float"), Value::Float(_))
                ) {
                    Ok(value)
                } else {
                    Err(fail())
                }
            }
            Some("Hash" | "Array") | None => {}
            Some(n) => {
                let mut parts = n.split("::");
                let first = parts.next().unwrap_or(n);
                let found = domain::resolve_in_namespace(&owner.name, first, |key| {
                    self.globals.get(key).cloned()
                })
                .or_else(|| self.globals.get(first).cloned());
                let unknown = || {
                    RuntimeError::new(
                        format!("{path}: expected a declared struct named {n}"),
                        span,
                    )
                };
                let Some(Value::Class(mut class)) = found else {
                    return Err(unknown());
                };
                for part in parts {
                    class = domain::nested_class(&class, part).ok_or_else(unknown)?
                }
                if !class
                    .field_init
                    .borrow()
                    .as_ref()
                    .is_some_and(|init| init.contract.is_some())
                {
                    return Err(unknown());
                }
                if let Value::Instance(inst) = &value {
                    if Rc::ptr_eq(&inst.borrow().class, &class) {
                        return Ok(value);
                    }
                    return Err(fail());
                }
                if !matches!(value, Value::Hash(_)) {
                    return Err(fail());
                }
                let named = domain::changes_from(Some(&value), path)
                    .map_err(|e| RuntimeError::new(e, span))?;
                if let Some(value) = domain::undeclared_key(&class, &named, &format!("{path}: ")) {
                    return Err(RuntimeError::Thrown { value, span });
                }
                let child = Rc::new(RefCell::new(Instance::new(class.clone())));
                {
                    let _constructing = domain::begin_construction(&child);
                    self.init_fields(&class, &child, span)?;
                    domain::bind_fields(&child, Vec::new(), &named)
                        .map_err(|e| RuntimeError::new(format!("{path}: {e}"), span))?;
                    domain::fill_declared_fields(&child);
                    self.prepare_contract(&class, &child, path, depth + 1, span)?;
                }
                self.run_invariants(&class, &child, span)?;
                return Ok(Value::Instance(child));
            }
        }
        match value {
            Value::Array(items) => {
                let inner = match kind {
                    Some(TypeKind::Array(t)) => Some(t.as_ref()),
                    None => None,
                    _ if name == Some("Array") => None,
                    _ => return Err(fail()),
                };
                let items = items.borrow().clone();
                let mut out = Vec::with_capacity(items.len());
                for (i, item) in items.into_iter().enumerate() {
                    out.push(self.contract_value(
                        owner,
                        inner,
                        item,
                        &format!("{path}[{i}]"),
                        depth + 1,
                        span,
                    )?);
                }
                Ok(Value::Array(Rc::new(RefCell::new(out))))
            }
            Value::Hash(pairs) => {
                let inner = match kind {
                    Some(TypeKind::Hash { value_type, .. }) => Some(value_type.as_ref()),
                    None => None,
                    _ if name == Some("Hash") => None,
                    _ => return Err(fail()),
                };
                let entries = pairs.borrow().clone();
                let mut out = HashPairs::default();
                for (key, item) in entries.iter() {
                    let (HashKey::String(k) | HashKey::Symbol(k)) = key else {
                        return Err(RuntimeError::new(
                            format!("{path}: Hash keys must be String"),
                            span,
                        ));
                    };
                    out.insert(
                        HashKey::String(k.clone()),
                        self.contract_value(
                            owner,
                            inner,
                            item.clone(),
                            &format!("{path}.{k}"),
                            depth + 1,
                            span,
                        )?,
                    );
                }
                Ok(Value::Hash(Rc::new(RefCell::new(out))))
            }
            Value::String(_) | Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::Null
                if ty.is_none() =>
            {
                Ok(value)
            }
            _ => Err(fail()),
        }
    }
}
