//! Expression evaluation.
//!
//! This module has been refactored into focused submodules.

use crate::ast::{Expr, ExprKind};
use crate::error::RuntimeError;
use crate::interpreter::builtins::model::is_translated_field;
use crate::interpreter::environment::Environment;
use crate::interpreter::value::{same_string, Value};
use crate::span::Span;

use std::cell::RefCell;
use std::rc::Rc;

use super::{ControlFlow, Interpreter, RuntimeResult};

/// Distinguishes the context in which auto-invoke is triggered.
#[derive(Clone, Copy)]
pub(crate) enum AutoInvokeContext {
    /// Bare variable access: auto-invoke any zero-arg function
    Variable,
    /// Member access (`.method`): only auto-invoke class methods, not lambda fields
    Member,
}

// Pattern matching is still in the main module as it's a cross-cutting concern
impl Interpreter {
    /// Evaluate an expression.
    /// This is the main dispatch method that delegates to specialized evaluators.
    pub(crate) fn evaluate(&mut self, expr: &Expr) -> RuntimeResult<Value> {
        self.record_coverage(expr.span.line_usize());

        match &expr.kind {
            // Literals
            ExprKind::IntLiteral(n) => Ok(Value::Int(*n)),
            ExprKind::FloatLiteral(n) => Ok(Value::Float(*n)),
            ExprKind::DecimalLiteral(s) => crate::interpreter::value::DecimalValue::from_literal(s)
                .map(Value::Decimal)
                .ok_or_else(|| RuntimeError::General {
                    message: format!("Invalid decimal literal: {}", s),
                    span: expr.span,
                }),
            ExprKind::StringLiteral(s) => Ok(Value::String(s.clone().into())),
            ExprKind::CommandSubstitution(cmd) => self.evaluate_system_run(cmd, expr.span),
            ExprKind::BoolLiteral(b) => Ok(Value::Bool(*b)),
            ExprKind::Symbol(s) => Ok(Value::Symbol(s.clone().into())),
            ExprKind::Null => Ok(Value::Null),

            // Variables
            ExprKind::Variable(name) => {
                // `Policy` inside `module Referential` is `Referential::Policy`,
                // ahead of a global of that name — a builtin class added later
                // (2.42's `Policy`) must not take over a name a module uses.
                if let Some(class) = self.resolve_in_current_namespace(name) {
                    return Ok(class);
                }
                match self.evaluate_variable(name, expr) {
                    Ok(val) => self.try_auto_invoke(val, expr.span, AutoInvokeContext::Variable),
                    // A bare method name inside the class reads like `@name`.
                    Err(RuntimeError::UndefinedVariable(..)) if self.implicit_self_method(name) => {
                        let val = self.implicit_self_member(name, expr.span)?;
                        self.try_auto_invoke(val, expr.span, AutoInvokeContext::Member)
                    }
                    Err(e) => Err(e),
                }
            }

            // Grouping
            ExprKind::Grouping(inner) => self.evaluate(inner),

            // Operators
            ExprKind::Binary {
                left,
                operator,
                right,
            } => self.evaluate_binary(left, *operator, right, expr.span),

            ExprKind::Unary { operator, operand } => {
                self.evaluate_unary(*operator, operand, expr.span)
            }

            ExprKind::LogicalAnd { left, right } => self.evaluate_logical_and(left, right),

            ExprKind::LogicalOr { left, right } => self.evaluate_logical_or(left, right),

            ExprKind::NullishCoalescing { left, right } => {
                self.evaluate_nullish_coalescing(left, right)
            }

            // Calls
            ExprKind::Call { callee, arguments } => {
                self.evaluate_call(callee, arguments, expr.span)
            }

            ExprKind::Pipeline { left, right } => self.evaluate_pipeline(left, right, expr.span),

            // Access
            ExprKind::Member { object, name }
                if super::calls::function::is_model_instance_mutator(name) =>
            {
                self.evaluate_bare_model_mutator(object, name, expr.span)
            }
            // `Klass.new` read bare constructs, as `Klass.new()` (#655).
            ExprKind::Member { .. } if expr.is_bare_class_new() => {
                self.evaluate_call(expr, &[], expr.span)
            }
            ExprKind::Member { object, name } => {
                let val = self.evaluate_member(object, name, expr.span)?;
                self.try_auto_invoke(val, expr.span, AutoInvokeContext::Member)
            }

            ExprKind::SafeMember { object, name } => {
                let val = self.evaluate_safe_member(object, name, expr.span)?;
                self.try_auto_invoke(val, expr.span, AutoInvokeContext::Member)
            }

            ExprKind::QualifiedName { qualifier, name } => {
                self.evaluate_qualified_name(qualifier, name, expr.span)
            }

            ExprKind::Index { object, index } => self.evaluate_index(object, index, expr.span),

            // Control/Keywords
            ExprKind::This => self.evaluate_this(expr),

            ExprKind::Super => self.evaluate_super(expr),

            // Object creation
            ExprKind::New {
                class_expr,
                arguments,
            } => self.evaluate_new(class_expr, arguments, expr.span),

            ExprKind::Array(elements) => self.evaluate_array(elements),

            ExprKind::Hash(pairs) => self.evaluate_hash(pairs),

            // Block
            ExprKind::Block(statements) => {
                let env = Environment::with_enclosing(self.environment.clone());
                match self.execute_block(statements, env)? {
                    ControlFlow::Normal(v) => Ok(v),
                    ControlFlow::Return(v) => Ok(v),
                    ControlFlow::Throw(e) => Err(RuntimeError::Thrown {
                        value: e,
                        span: expr.span,
                    }),
                    ControlFlow::Continue | ControlFlow::Break => Ok(Value::Null),
                }
            }

            // Assignment
            ExprKind::Assign { target, value } => self.evaluate_assign(target, value),

            // Compound assignment: +=, -=, *=, /=, %=
            ExprKind::CompoundAssign {
                target,
                operator,
                value,
            } => self.evaluate_compound_assign(target, *operator, value, expr.span),

            // Postfix increment: x++
            ExprKind::PostfixIncrement(target) => {
                self.evaluate_postfix_increment(target, expr.span)
            }

            // Postfix decrement: x--
            ExprKind::PostfixDecrement(target) => {
                self.evaluate_postfix_decrement(target, expr.span)
            }

            // Lambda
            ExprKind::Lambda {
                params,
                body,
                return_type,
            } => self.evaluate_lambda(params, body, return_type, expr.span),

            // Control flow expressions
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond_value = self.evaluate(condition)?;
                if cond_value.is_truthy() {
                    self.evaluate(then_branch)
                } else {
                    match else_branch {
                        Some(else_expr) => self.evaluate(else_expr),
                        None => Ok(Value::Null),
                    }
                }
            }

            // String interpolation
            ExprKind::InterpolatedString(parts) => {
                self.evaluate_interpolated_string(parts, expr.span)
            }

            // SDBQL query block
            ExprKind::SdqlBlock {
                query,
                interpolations,
            } => self.evaluate_sdql_block(query, interpolations, expr.span),

            // Pattern matching
            ExprKind::Match { expression, arms } => {
                self.evaluate_match(expression, arms, expr.span)
            }

            // Comprehensions
            ExprKind::ListComprehension {
                element,
                variable,
                iterable,
                condition,
            } => {
                self.evaluate_list_comprehension(element, variable, iterable, condition.as_deref())
            }

            ExprKind::HashComprehension {
                key,
                value,
                variable,
                iterable,
                condition,
            } => self.evaluate_hash_comprehension(
                key,
                value,
                variable,
                iterable,
                condition.as_deref(),
            ),

            // Spread — only valid inside an array/hash literal, where it is
            // handled during literal evaluation before reaching this dispatch.
            // Reaching here means a spread appeared in an unsupported position;
            // return a clean error instead of panicking. See `spread_eval_tests`.
            ExprKind::Spread(_) => Err(RuntimeError::General {
                message: "spread (...) is only valid inside an array or hash literal".to_string(),
                span: expr.span,
            }),

            // Throw expression
            ExprKind::Throw(value) => {
                let error_value = self.evaluate(value)?;
                Err(RuntimeError::General {
                    message: format!("{}", error_value),
                    span: expr.span,
                })
            }

            // Postfix rescue. An async builtin (`HTTP.request`, `HTTP.get`…)
            // answers with a Future whose failure would only surface at the
            // first read, past this rescue — settle it here so the rescue on
            // the call is the one that catches it.
            ExprKind::Rescue { expr, fallback } => {
                let expr_result = self.evaluate(expr).and_then(|value| {
                    if value.is_future() {
                        value.resolve().map_err(|e| RuntimeError::new(e, expr.span))
                    } else {
                        Ok(value)
                    }
                });
                match expr_result {
                    Ok(value) => Ok(value),
                    Err(_) => self.evaluate(fallback),
                }
            }
        }
    }

    /// Evaluate assignment expression.
    fn evaluate_assign(&mut self, target: &Expr, value: &Expr) -> RuntimeResult<Value> {
        if let Some(appended) = self.try_inplace_string_assign(target, value)? {
            return Ok(appended);
        }
        let new_value = self.evaluate(value)?;

        match &target.kind {
            ExprKind::Variable(name) => self.store_variable(name, new_value, target.span),
            ExprKind::Member { object, name } => {
                let obj_val = self.evaluate(object)?;
                self.check_private_access(object, &obj_val, name, target.span)?;
                match obj_val {
                    Value::Instance(inst) => {
                        set_instance_field(&inst, name, new_value.clone())
                            .map_err(|message| RuntimeError::type_error(message, target.span))?;
                        Ok(new_value)
                    }
                    Value::Hash(hash) => {
                        let key = crate::interpreter::value::HashKey::String(name.clone().into());
                        hash.borrow_mut().insert(key, new_value.clone());
                        Ok(new_value)
                    }
                    Value::Class(class) => {
                        if class.static_const_fields.borrow().contains(name.as_str()) {
                            return Err(RuntimeError::type_error(
                                format!("cannot reassign static const field '{}'", name),
                                target.span,
                            ));
                        }
                        // Set static field on class
                        class
                            .static_fields
                            .borrow_mut()
                            .insert(name.clone(), new_value.clone());
                        Ok(new_value)
                    }
                    _ => Err(RuntimeError::type_error(
                        format!("cannot set property on {}", obj_val.type_name()),
                        target.span,
                    )),
                }
            }
            ExprKind::Index { object, index } => {
                self.evaluate_index_assign(object, index, new_value, target.span)
            }
            _ => Err(RuntimeError::type_error(
                "invalid assignment target",
                target.span,
            )),
        }
    }

    /// Append `rhs` into the string bound to `name`, in place, when the
    /// binding still holds `before` — the value read *before* the right-hand
    /// side ran. Operands keep their left-to-right order: a right-hand side
    /// that reassigned `name` sees the fallback compute `before + rhs`, as a
    /// plain `+` would. `before` is dropped ahead of the append so the
    /// binding is the buffer's only owner and grows without a copy.
    ///
    /// `Ok(Err(before))` means the fast path does not apply; the caller does
    /// the ordinary add with the value it gets back.
    pub(crate) fn append_to_unchanged_binding(
        &mut self,
        name: &str,
        before: Value,
        rhs: &Value,
        span: Span,
    ) -> RuntimeResult<Result<Value, Value>> {
        use crate::interpreter::environment::AppendString;

        let (Value::String(old), Value::String(extra)) = (&before, rhs) else {
            return Ok(Err(before));
        };
        let unchanged = match self.environment.borrow().get(name) {
            Some(Value::String(current)) => same_string(&current, old),
            _ => false,
        };
        if !unchanged {
            return Ok(Err(before));
        }
        drop(before);
        // Its own statement: a `borrow_mut()` in the `match` would live through
        // the arms, and the fallback's `borrow()` below panicked on it ("RefCell
        // already mutably borrowed") for `<% title = title + "!" %>` in a view.
        let appended = self.environment.borrow_mut().append_string(name, extra);
        match appended {
            AppendString::Done(updated) => Ok(Ok(updated)),
            AppendString::IsConst => Err(RuntimeError::type_error(
                format!("cannot reassign constant '{name}'"),
                span,
            )),
            // Bound somewhere `append_string` does not write (a view's data
            // hash). The binding is unchanged, so it is still `before`.
            AppendString::NotFound | AppendString::NotString => Ok(Err(self
                .environment
                .borrow()
                .get(name)
                .unwrap_or(Value::Null))),
        }
    }

    /// `name = name + rhs` when both sides are strings: append into the
    /// binding instead of allocating a new string. Returns `None` when the
    /// shape is not that assignment, so the caller evaluates `value` normally.
    ///
    /// When the shape matches but the values are not both strings, this still
    /// finishes the assignment — the right-hand side has already run, and
    /// evaluating `value` again would repeat its side effects.
    fn try_inplace_string_assign(
        &mut self,
        target: &Expr,
        value: &Expr,
    ) -> RuntimeResult<Option<Value>> {
        let ExprKind::Variable(name) = &target.kind else {
            return Ok(None);
        };
        let ExprKind::Binary {
            left,
            operator,
            right,
        } = &value.kind
        else {
            return Ok(None);
        };
        if *operator != crate::ast::BinaryOp::Add {
            return Ok(None);
        }
        let ExprKind::Variable(left_name) = &left.kind else {
            return Ok(None);
        };
        if left_name != name {
            return Ok(None);
        }

        // The left first, as `+` reads it: an undefined name raises here.
        // Futures resolve as `+` resolves them; the check keeps the call
        // (a large function) off the path of every numeric add.
        let before = self.evaluate(left)?;
        let before = if matches!(before, Value::Future(_)) {
            before
                .resolve()
                .map_err(|e| RuntimeError::new(e, target.span))?
        } else {
            before
        };
        let rhs = self.evaluate(right)?;
        let rhs = if matches!(rhs, Value::Future(_)) {
            rhs.resolve()
                .map_err(|e| RuntimeError::new(e, target.span))?
        } else {
            rhs
        };
        // Only two strings can append; a number skips the call.
        let left_val = if matches!((&before, &rhs), (Value::String(_), Value::String(_))) {
            match self.append_to_unchanged_binding(name, before, &rhs, target.span)? {
                Ok(updated) => return Ok(Some(updated)),
                Err(left_val) => left_val,
            }
        } else {
            before
        };
        let result =
            self.evaluate_binary_values(&left_val, crate::ast::BinaryOp::Add, &rhs, target.span)?;
        self.store_variable(name, result, target.span).map(Some)
    }

    /// `name = value` for a bare variable: assign up the scope chain, or define
    /// it here when no scope has it. Returns the value, as an assignment does.
    fn store_variable(&mut self, name: &str, value: Value, span: Span) -> RuntimeResult<Value> {
        use crate::interpreter::environment::AssignResult;
        // Single chain walk: distinguish reassignment-of-const (error) from
        // not-yet-defined (fall through to define). Avoids a separate
        // is_const pre-check that walked the chain twice.
        // Bound first: a borrow in the `match` head would live through the
        // arms, and the define arm borrows again.
        let assigned = self.environment.borrow_mut().assign(name, value.clone());
        match assigned {
            AssignResult::Assigned => {}
            AssignResult::IsConst => {
                return Err(RuntimeError::type_error(
                    format!("cannot reassign constant '{}'", name),
                    span,
                ));
            }
            AssignResult::NotFound => {
                self.environment
                    .borrow_mut()
                    .define(name.to_string(), value.clone());
            }
        }
        Ok(value)
    }

    /// Evaluate compound assignment (+=, -=, *=, /=, %=).
    fn evaluate_compound_assign(
        &mut self,
        target: &Expr,
        op: crate::ast::expr::CompoundOp,
        value: &Expr,
        span: Span,
    ) -> RuntimeResult<Value> {
        use crate::ast::expr::CompoundOp;

        // `buf += "x"` on a string variable appends in place when the
        // right-hand side left `buf` alone.
        if op == CompoundOp::Add {
            if let ExprKind::Variable(name) = &target.kind {
                // No `resolve` here, as before this path existed: the add
                // below resolves nothing either.
                let before = self.evaluate(target)?;
                let rhs = self.evaluate(value)?;
                // Only two strings can append; a number skips the call.
                let current = if matches!((&before, &rhs), (Value::String(_), Value::String(_))) {
                    match self.append_to_unchanged_binding(name, before, &rhs, span)? {
                        Ok(updated) => return Ok(updated),
                        Err(current) => current,
                    }
                } else {
                    before
                };
                let result =
                    self.evaluate_binary_values(&current, crate::ast::BinaryOp::Add, &rhs, span)?;
                return self.store_variable(name, result, span);
            }
        }

        // `obj.x ||= v` / `&&=` / `??=`: the receiver is evaluated once, as
        // in Ruby — read the member off it, and only when the value is not
        // decided evaluate `v` and write it back to the same receiver. Both
        // engines evaluated `obj` twice, in different orders (#639). A view's
        // `@x` (no `this`, a local) keeps the general path below.
        if matches!(op, CompoundOp::Or | CompoundOp::And | CompoundOp::Coalesce) {
            if let ExprKind::Member { object, name } = &target.kind {
                let view_local = matches!(object.kind, ExprKind::This)
                    && crate::interpreter::executor::template_lenient_vars_enabled()
                    && self.environment.borrow().get("this").is_none();
                if !view_local {
                    let obj_val = self.evaluate(object)?;
                    self.check_private_access(object, &obj_val, name, target.span)?;
                    let current =
                        match self.evaluate_member_on_value(obj_val.clone(), name, target.span) {
                            Err(RuntimeError::NoSuchProperty(ref info))
                                if info.property == *name
                                    && matches!(obj_val, Value::Instance(_)) =>
                            {
                                Value::Null
                            }
                            other => other?,
                        };
                    // A field holding a `grouped {}` read, as `evaluate_member`.
                    let current = match current {
                        Value::Deferred(cell) if matches!(obj_val, Value::Instance(_)) => {
                            crate::interpreter::builtins::model::batch::force(&cell).map_err(
                                |e| RuntimeError::General {
                                    message: e,
                                    span: target.span,
                                },
                            )?
                        }
                        other => other,
                    };
                    let decided = match op {
                        CompoundOp::Or => current.is_truthy(),
                        CompoundOp::And => !current.is_truthy(),
                        _ => !matches!(current, Value::Null),
                    };
                    if decided {
                        return Ok(current);
                    }
                    let rhs = self.evaluate(value)?;
                    self.assign_member_value(object, obj_val, name, rhs.clone(), target.span)?;
                    return Ok(rhs);
                }
            }
        }

        let current = match self.evaluate(target) {
            // `obj.x ||= v` on a property nothing has set yet reads as Null,
            // or `@items ||= []` could never initialise an instance variable.
            // Only for the short-circuit operators — `@n += 1` on an unset
            // field is still an error — and only for an instance: the
            // receiver is re-evaluated to check, on this error path alone.
            // The VM does the same with `Op::GetPropertyOrNull`.
            Err(RuntimeError::NoSuchProperty(ref info))
                if matches!(op, CompoundOp::Or | CompoundOp::And | CompoundOp::Coalesce)
                    && matches!(&target.kind, ExprKind::Member { name, object }
                        if *name == info.property
                            && matches!(self.evaluate(object), Ok(Value::Instance(_)))) =>
            {
                Value::Null
            }
            other => other?,
        };

        // Short-circuit operators: only evaluate RHS and assign when needed.
        match op {
            CompoundOp::Or => {
                if current.is_truthy() {
                    return Ok(current);
                }
                let rhs = self.evaluate(value)?;
                self.assign_to_target(target, rhs.clone(), span)?;
                return Ok(rhs);
            }
            CompoundOp::And => {
                if !current.is_truthy() {
                    return Ok(current);
                }
                let rhs = self.evaluate(value)?;
                self.assign_to_target(target, rhs.clone(), span)?;
                return Ok(rhs);
            }
            CompoundOp::Coalesce => {
                if !matches!(current, Value::Null) {
                    return Ok(current);
                }
                let rhs = self.evaluate(value)?;
                self.assign_to_target(target, rhs.clone(), span)?;
                return Ok(rhs);
            }
            _ => {}
        }

        let rhs = self.evaluate(value)?;
        let result = match op {
            CompoundOp::Add => {
                self.evaluate_binary_values(&current, crate::ast::BinaryOp::Add, &rhs, span)?
            }
            CompoundOp::Subtract => {
                self.evaluate_binary_values(&current, crate::ast::BinaryOp::Subtract, &rhs, span)?
            }
            CompoundOp::Multiply => {
                self.evaluate_binary_values(&current, crate::ast::BinaryOp::Multiply, &rhs, span)?
            }
            CompoundOp::Divide => {
                self.evaluate_binary_values(&current, crate::ast::BinaryOp::Divide, &rhs, span)?
            }
            CompoundOp::Modulo => {
                self.evaluate_binary_values(&current, crate::ast::BinaryOp::Modulo, &rhs, span)?
            }
            CompoundOp::Or | CompoundOp::And | CompoundOp::Coalesce => unreachable!(),
        };

        self.assign_to_target(target, result.clone(), span)?;
        Ok(result)
    }

    /// Evaluate postfix increment (x++): returns old value, increments variable.
    fn evaluate_postfix_increment(&mut self, target: &Expr, span: Span) -> RuntimeResult<Value> {
        let old_value = self.evaluate(target)?;
        let one = Value::Int(1);
        let new_value =
            self.evaluate_binary_values(&old_value, crate::ast::BinaryOp::Add, &one, span)?;
        self.assign_to_target(target, new_value, span)?;
        Ok(old_value)
    }

    /// Evaluate postfix decrement (x--): returns old value, decrements variable.
    fn evaluate_postfix_decrement(&mut self, target: &Expr, span: Span) -> RuntimeResult<Value> {
        let old_value = self.evaluate(target)?;
        let one = Value::Int(1);
        let new_value =
            self.evaluate_binary_values(&old_value, crate::ast::BinaryOp::Subtract, &one, span)?;
        self.assign_to_target(target, new_value, span)?;
        Ok(old_value)
    }

    /// Assign a value to a target expression (variable, member, or index).
    pub(crate) fn assign_to_target(
        &mut self,
        target: &Expr,
        value: Value,
        span: Span,
    ) -> RuntimeResult<()> {
        match &target.kind {
            ExprKind::Variable(name) => {
                use crate::interpreter::environment::AssignResult;
                let value_for_define = value.clone();
                // Bound first: in the scrutinee the borrow would live through
                // the arms, and `NotFound` borrows again (#633: "RefCell
                // already borrowed" on `heading ||= …` in a layout).
                let assigned = self.environment.borrow_mut().assign(name, value);
                match assigned {
                    AssignResult::Assigned => Ok(()),
                    AssignResult::IsConst => Err(RuntimeError::type_error(
                        format!("cannot reassign constant '{}'", name),
                        target.span,
                    )),
                    AssignResult::NotFound => {
                        self.environment
                            .borrow_mut()
                            .define(name.clone(), value_for_define);
                        Ok(())
                    }
                }
            }
            ExprKind::Member { object, name } => {
                let obj_val = self.evaluate(object)?;
                self.assign_member_value(object, obj_val, name, value, target.span)
            }
            ExprKind::Index { object, index } => {
                self.evaluate_index_assign(object, index, value, span)?;
                Ok(())
            }
            _ => Err(RuntimeError::type_error("invalid assignment target", span)),
        }
    }

    /// `object.name = value` with `object` already evaluated to `obj_val`.
    fn assign_member_value(
        &mut self,
        object: &Expr,
        obj_val: Value,
        name: &str,
        value: Value,
        span: Span,
    ) -> RuntimeResult<()> {
        self.check_private_access(object, &obj_val, name, span)?;
        match obj_val {
            Value::Instance(inst) => set_instance_field(&inst, name, value)
                .map_err(|message| RuntimeError::type_error(message, span)),
            Value::Hash(hash) => {
                let key = crate::interpreter::value::HashKey::String(name.into());
                hash.borrow_mut().insert(key, value);
                Ok(())
            }
            Value::Class(class) => {
                if class.static_const_fields.borrow().contains(name) {
                    return Err(RuntimeError::type_error(
                        format!("cannot reassign static const field '{}'", name),
                        span,
                    ));
                }
                class
                    .static_fields
                    .borrow_mut()
                    .insert(name.to_string(), value);
                Ok(())
            }
            _ => Err(RuntimeError::type_error(
                format!("cannot set property on {}", obj_val.type_name()),
                span,
            )),
        }
    }

    /// Evaluate match expression.
    fn evaluate_match(
        &mut self,
        expression: &Expr,
        arms: &Vec<crate::ast::expr::MatchArm>,
        span: Span,
    ) -> RuntimeResult<Value> {
        let input_value = self.evaluate(expression)?;

        for arm in arms {
            if let Some(bindings) = self.match_pattern(&input_value, &arm.pattern)? {
                let env = self.environment.clone();

                for (name, value) in bindings {
                    env.borrow_mut().define(name, value);
                }

                if let Some(guard) = &arm.guard {
                    let guard_value = self.evaluate(guard)?;
                    if !guard_value.is_truthy() {
                        continue;
                    }
                }

                return self.evaluate(&arm.body);
            }
        }

        Err(RuntimeError::type_error(
            "no pattern matched the value",
            span,
        ))
    }

    /// The elements a comprehension walks: a copy of an array's, or for a
    /// range `a..b`, with or without parentheses around it, its integers
    /// counted one at a time as a `for` loop does, with no array built. For a
    /// range it also returns the range's span: the result is then held to
    /// `SOLI_MAX_RANGE_LEN` elements (`limits::check_comprehension_len`),
    /// refused there. The VM's comprehensions do the same.
    fn comprehension_items(
        &mut self,
        iterable: &Expr,
    ) -> RuntimeResult<(Box<dyn Iterator<Item = Value>>, Option<Span>)> {
        let range = iterable.without_parens();
        if let ExprKind::Binary {
            left,
            operator: crate::ast::BinaryOp::Range,
            right,
        } = &range.kind
        {
            let (start, end) = self.evaluate_range_bounds(left, right, range.span)?;
            return Ok((Box::new((start..end).map(Value::Int)), Some(range.span)));
        }
        let value = match self.evaluate(iterable)? {
            // `[p.title for p in Post.where(…)]`: run the query, as `for` does.
            Value::QueryBuilder(qb) => crate::interpreter::builtins::model::query_rows(&qb)
                .map_err(|message| RuntimeError::new(message, iterable.span))?,
            deferred @ Value::Deferred(_) => deferred
                .force_checked()
                .map_err(|message| RuntimeError::new(message, iterable.span))?,
            other => other,
        };
        match value {
            Value::Array(arr) => {
                let items: Vec<Value> = arr.borrow().iter().cloned().collect();
                Ok((Box::new(items.into_iter()), None))
            }
            // A string's characters and a hash's keys, as `for` and the VM
            // iterate them (#639).
            Value::String(s) => {
                let chars: Vec<Value> = s
                    .chars()
                    .map(crate::interpreter::executor::calls::string_methods::char_to_value)
                    .collect();
                Ok((Box::new(chars.into_iter()), None))
            }
            Value::Hash(hash) => {
                let keys: Vec<Value> = hash.borrow().keys().map(|key| key.to_value()).collect();
                Ok((Box::new(keys.into_iter()), None))
            }
            other => Err(crate::interpreter::executor::statements::not_iterable(
                &other,
                iterable.span,
            )),
        }
    }

    /// Evaluate list comprehension.
    fn evaluate_list_comprehension(
        &mut self,
        element: &Expr,
        variable: &str,
        iterable: &Expr,
        condition: Option<&Expr>,
    ) -> RuntimeResult<Value> {
        let (items, capped_at) = self.comprehension_items(iterable)?;

        let mut result = Vec::new();
        for item in items {
            // No statement runs in a comprehension's loop, so the handler
            // budget `execute` checks is checked here, per element.
            if crate::interpreter::deadline::expired() {
                return Err(crate::interpreter::deadline::timeout_error(iterable.span));
            }
            let step = self.in_comprehension_scope(variable, item, |this| {
                if let Some(cond) = condition {
                    if !this.evaluate(cond)?.is_truthy() {
                        return Ok(None);
                    }
                }
                Ok(Some(this.evaluate(element)?))
            })?;

            if let Some(elem_value) = step {
                result.push(elem_value);
                if let Some(span) = capped_at {
                    crate::interpreter::limits::check_comprehension_len(result.len())
                        .map_err(|message| RuntimeError::General { message, span })?;
                }
            }
        }

        Ok(Value::Array(Rc::new(RefCell::new(result))))
    }

    /// Evaluate hash comprehension.
    /// Run `step` with `variable` bound to `item` in a scope of its own, and
    /// put the previous scope back whatever `step` returns. Restored only on
    /// success, an error in the filter or the element left the interpreter
    /// in the loop's scope: after `[…] rescue x`, the enclosing code read the
    /// comprehension's variable instead of its own (#639).
    fn in_comprehension_scope<T>(
        &mut self,
        variable: &str,
        item: Value,
        step: impl FnOnce(&mut Self) -> RuntimeResult<T>,
    ) -> RuntimeResult<T> {
        let mut loop_env = Environment::with_enclosing(self.environment.clone());
        loop_env.define(variable.to_string(), item);
        let prev_env = std::mem::replace(&mut self.environment, Rc::new(RefCell::new(loop_env)));
        let result = step(self);
        self.environment = prev_env;
        result
    }

    fn evaluate_hash_comprehension(
        &mut self,
        key: &Expr,
        value: &Expr,
        variable: &str,
        iterable: &Expr,
        condition: Option<&Expr>,
    ) -> RuntimeResult<Value> {
        let (items, capped_at) = self.comprehension_items(iterable)?;

        let mut result: crate::interpreter::value::HashPairs =
            crate::interpreter::value::HashPairs::default();
        for item in items {
            if crate::interpreter::deadline::expired() {
                return Err(crate::interpreter::deadline::timeout_error(iterable.span));
            }
            let step = self.in_comprehension_scope(variable, item, |this| {
                if let Some(cond) = condition {
                    if !this.evaluate(cond)?.is_truthy() {
                        return Ok(None);
                    }
                }
                Ok(Some((this.evaluate(key)?, this.evaluate(value)?)))
            })?;

            if let Some((key_value, val_value)) = step {
                if let Some(hash_key) = key_value.to_hash_key() {
                    result.insert(hash_key, val_value);
                    if let Some(span) = capped_at {
                        crate::interpreter::limits::check_comprehension_len(result.len())
                            .map_err(|message| RuntimeError::General { message, span })?;
                    }
                } else {
                    return Err(RuntimeError::type_error(
                        format!("Cannot use {} as hash key", key_value.type_name()),
                        key.span,
                    ));
                }
            }
        }

        Ok(Value::Hash(Rc::new(RefCell::new(result))))
    }

    /// Auto-invoke zero-argument functions/methods when accessed without parentheses.
    /// - `Variable` context: auto-invoke any zero-arg function
    /// - `Member` context: only auto-invoke class methods (is_method),
    ///   not lambda/function values stored in fields
    fn try_auto_invoke(
        &mut self,
        val: Value,
        span: Span,
        ctx: AutoInvokeContext,
    ) -> RuntimeResult<Value> {
        // Check built-in type methods (Value::Method)
        if let Value::Method(ref method) = val {
            if is_zero_arg_builtin_method(&method.method_name, &method.receiver) {
                // `method` is already an `Rc<ValueMethod>` — clone the Rc
                // (cheap) instead of deep-copying receiver + name.
                return self.call_method(method.clone(), vec![], span);
            }
            return Ok(val);
        }
        // Check user-defined functions/methods and native functions with 0 required params.
        // Use call_value to properly handle default parameter values.
        let should_auto_invoke = match &val {
            // A lambda is a value: a variable that holds one hands it over, as
            // on the VM (`auto_invocable`). Only a `def` is called by its name.
            Value::Function(func) if func.name == "<lambda>" && !func.is_method => false,
            // For member access, only auto-invoke class methods, not lambda fields
            Value::Function(func) => {
                (matches!(ctx, AutoInvokeContext::Variable) || func.is_method)
                    && can_auto_invoke_with_no_args(&val)
            }
            _ => can_auto_invoke_with_no_args(&val),
        };
        if should_auto_invoke {
            return self.call_value(val, vec![], span);
        }
        Ok(val)
    }

    /// A paren-less `record.save` / `.update` / `.delete` / … : the same
    /// lifecycle callbacks, cascades and stub/spy handling as `record.save()`,
    /// then — for any other receiver, or a method no hook claims — the plain
    /// member read and auto-invoke every bare member gets.
    fn evaluate_bare_model_mutator(
        &mut self,
        object: &Expr,
        name: &str,
        span: Span,
    ) -> RuntimeResult<Value> {
        // `@save` in a view is a lenient local read; leave it to evaluate_member.
        if matches!(object.kind, ExprKind::This)
            && crate::interpreter::executor::template_lenient_vars_enabled()
            && self.environment.borrow().get("this").is_none()
        {
            let val = self.evaluate_member(object, name, span)?;
            return self.try_auto_invoke(val, span, AutoInvokeContext::Member);
        }
        let obj_val = self.evaluate(object)?;
        self.check_private_access(object, &obj_val, name, span)?;
        // A model that overrides `name` keeps the member route: its method
        // is read (and called, when it takes no arguments) like any other.
        let is_model_instance =
            matches!(
                &obj_val,
                Value::Instance(inst) if inst.borrow().class.is_model_subclass()
                    && !inst.borrow().fields.contains_key(name)
            ) && !super::calls::function::overrides_model_native(&obj_val, name);
        if is_model_instance {
            if let Some(result) = self.run_model_call_hooks(&obj_val, name, &[], span)? {
                return Ok(result);
            }
        }
        let was_instance = matches!(obj_val, Value::Instance(_));
        let val = self.evaluate_member_on_value(obj_val, name, span)?;
        if was_instance {
            if let Value::Deferred(cell) = &val {
                return crate::interpreter::builtins::model::batch::force(cell)
                    .map_err(|e| RuntimeError::General { message: e, span });
            }
        }
        self.try_auto_invoke(val, span, AutoInvokeContext::Member)
    }

    /// Auto-invoke a value read as a member (`builder.count`), with the
    /// member-access rules: for the VM, which resolves some members through
    /// the tree-walker and must then apply the same paren-free convention.
    pub(crate) fn auto_invoke_member(&mut self, val: Value, span: Span) -> RuntimeResult<Value> {
        self.try_auto_invoke(val, span, AutoInvokeContext::Member)
    }

    /// Evaluate a callee expression without auto-invoke, so that `func()` gets
    /// the raw function reference rather than the auto-invoked result.
    pub(crate) fn evaluate_callee(&mut self, expr: &Expr) -> RuntimeResult<Value> {
        match &expr.kind {
            ExprKind::Variable(name) => match self.evaluate_variable(name, expr) {
                // `name(args)` for a method of `this` calls it like `@name(args)`.
                Err(RuntimeError::UndefinedVariable(..)) if self.implicit_self_method(name) => {
                    self.implicit_self_member(name, expr.span)
                }
                other => other,
            },
            ExprKind::Member { object, name } => self.evaluate_member(object, name, expr.span),
            ExprKind::SafeMember { object, name } => {
                self.evaluate_safe_member(object, name, expr.span)
            }
            _ => self.evaluate(expr),
        }
    }

    #[allow(clippy::arc_with_non_send_sync)]
    pub(crate) fn evaluate_system_run(&mut self, cmd: &str, _span: Span) -> RuntimeResult<Value> {
        use crate::interpreter::value::HttpFutureKind;
        use std::sync::mpsc::{self, Receiver, Sender};
        use std::sync::{Arc, Mutex};
        use std::thread;

        let (program, args_vec) = crate::interpreter::builtins::system::parse_backtick(cmd);

        let (tx, rx): (Sender<Result<String, String>>, Receiver<_>) = mpsc::channel();

        thread::spawn(move || {
            let result = crate::interpreter::builtins::system::execute_command(&program, &args_vec);
            let json = match result {
                Ok(data) => serde_json::to_string(&data).map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            tx.send(json).ok();
        });

        let future_state = crate::interpreter::value::FutureState::Pending {
            receiver: rx,
            kind: HttpFutureKind::SystemResult,
        };
        crate::interpreter::value::note_future_created();
        Ok(Value::Future(Arc::new(Mutex::new(future_state))))
    }
}

/// Check if a built-in method can be called with zero arguments.
/// Write field `name` of an instance: what `inst.name = value` and
/// `inst[name] = value` do, on both engines. Refuses a `const` field and, on
/// a model, the `_`-prefixed metadata (`_key`, `_id`, …; `_errors` excepted);
/// a translated field is staged in `_pending_translations` instead of the raw
/// field. The caller checks private/protected access first.
pub(crate) fn set_instance_field(
    inst: &Rc<RefCell<crate::interpreter::value::Instance>>,
    name: &str,
    value: Value,
) -> Result<(), String> {
    // An XML handle has no fields to write: `node.text = s` and
    // `node.name = s` edit the tree, anything else is refused. Both engines
    // reach this (the handle's `const` field keeps the VM off its fast path).
    if let Some(result) =
        crate::interpreter::builtins::xml::value::field_write(&inst.borrow(), name, &value)
    {
        return result;
    }
    if crate::interpreter::domain::value_objects_declared() {
        let inst_ref = inst.borrow();
        crate::interpreter::domain::check_writable(inst, &inst_ref.class, name)?;
    }
    if inst.borrow().class.const_fields.borrow().contains(name) {
        return Err(format!("cannot reassign const field '{}'", name));
    }
    if name.starts_with('_') && name != "_errors" && inst.borrow().class.is_model_subclass() {
        return Err(format!("cannot assign to read-only field '{}'", name));
    }
    let class_name = inst.borrow().class.name.clone();
    if is_translated_field(&class_name, name) {
        // Staged as `_pending_translations.{field}.{locale}`, the locale of
        // the write — not of the later `save`, which may run in another one.
        let locale = crate::interpreter::builtins::i18n::helpers::get_locale();
        crate::interpreter::builtins::model::translated::stage_translation(
            &mut inst.borrow_mut(),
            name,
            &locale,
            value,
        );
        return Ok(());
    }
    let value =
        crate::interpreter::builtins::model::attributes::cast_field(&class_name, name, value);
    inst.borrow_mut().set(name.to_string(), value);
    Ok(())
}

fn is_zero_arg_builtin_method(method_name: &str, receiver: &Value) -> bool {
    super::calls::method_registry::is_zero_arg_method(method_name, receiver)
}

/// Whether `value` is a callable that can be invoked with **no arguments** —
/// the paren-free `<%= now.to_iso %>` / bare-name form.
///
/// A variadic native (`arity: None`) is deliberately *not* included: variadic
/// only means "the runtime does not check the count", and most such natives
/// read `args[0]` directly, so calling one with an empty slice panics. The
/// template renderer used to auto-call every callable unconditionally, which is
/// how `<%= patch %>` reached `patch`'s body with zero arguments and indexed
/// out of bounds. Keep this the single definition of the rule so the renderer
/// and [`Interpreter::try_auto_invoke`] cannot drift apart.
pub(crate) fn can_auto_invoke_with_no_args(value: &Value) -> bool {
    match value {
        Value::Method(method) => is_zero_arg_builtin_method(&method.method_name, &method.receiver),
        Value::Function(func) => func.arity() == 0,
        Value::NativeFunction(func) => func.is_auto_invocable || func.arity == Some(0),
        _ => false,
    }
}

#[cfg(test)]
mod spread_eval_tests {
    use super::*;

    // `ExprKind::Spread` is produced by the parser only inside array/hash
    // literals, where it's consumed during literal evaluation. If it ever
    // reaches the generic expression dispatch it must return a clean error,
    // NOT panic (it used to be `unimplemented!()`, which aborted the worker).
    #[test]
    fn spread_in_unsupported_position_errors_instead_of_panicking() {
        let span = Span::new(0, 0, 1, 0);
        let spread = Expr::new(
            ExprKind::Spread(Box::new(Expr::new(ExprKind::Null, span))),
            span,
        );
        let mut interpreter = Interpreter::new();
        assert!(
            interpreter.evaluate(&spread).is_err(),
            "a spread in an unsupported position must return an error, not panic"
        );
    }
}
