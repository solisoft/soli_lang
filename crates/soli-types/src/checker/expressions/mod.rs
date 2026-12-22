//! Expression type checking modules.

mod access;
mod calls;
mod control;
mod literals;
mod objects;
mod operators;
mod variables;
mod xml;

use crate::ast::*;
use crate::type_repr::Type;

use super::{TypeChecker, TypeResult};

/// A flat literal whose entries have the same primitive type can be
/// inferred without widening. Report its complete collection type and span.
/// Mixed, nested and computed entries still need contextual checking.
fn homogeneous_literal(expr: &Expr) -> bool {
    fn same_scalar(first: &Expr, next: &Expr) -> bool {
        matches!(
            first.kind,
            ExprKind::IntLiteral(_)
                | ExprKind::FloatLiteral(_)
                | ExprKind::StringLiteral(_)
                | ExprKind::BoolLiteral(_)
                | ExprKind::Symbol(_)
                | ExprKind::DecimalLiteral(_)
                | ExprKind::Null
        ) && std::mem::discriminant(&first.kind) == std::mem::discriminant(&next.kind)
    }
    match &expr.kind {
        ExprKind::Array(items) => items
            .first()
            .is_some_and(|first| items.iter().all(|item| same_scalar(first, item))),
        ExprKind::Hash(pairs) => pairs.first().is_some_and(|(key, value)| {
            pairs
                .iter()
                .all(|(k, v)| same_scalar(key, k) && same_scalar(value, v))
        }),
        _ => false,
    }
}

impl TypeChecker {
    fn may_be_nil(&self, expr: &Expr, ty: &Type) -> bool {
        self.strict
            && matches!(ty, Type::Nullable(_))
            && !matches!(
                &expr.without_parens().kind, ExprKind::Variable(name)
                if self.non_nil.contains(&(name.clone(), self.env.binding_depth(name)))
            )
    }

    fn nullable_error(expr: &Expr) -> crate::error::TypeError {
        let subject = match &expr.without_parens().kind {
            ExprKind::Variable(name) => format!("'{name}'"),
            _ => "this expression".to_owned(),
        };
        crate::error::TypeError::NullableAccess {
            message: format!("{subject} may be nil; guard it or provide a fallback"),
            span: expr.span,
        }
    }

    fn non_nil_shape(mut ty: &Type) -> &Type {
        while let Type::Nullable(inner) = ty {
            ty = inner;
        }
        ty
    }

    fn check_entry(&mut self, item: &Expr, ty: &Type) -> TypeResult<()> {
        let actual = self.stored_as(item, ty)?;
        if !actual.is_assignable_to(ty) {
            return Err(crate::error::TypeError::mismatch(
                ty.to_string(),
                actual.to_string(),
                item.span,
            ));
        }
        Ok(())
    }

    /// Validate each literal entry before heterogeneous inference widens
    /// the element type to Any. Untyped literals keep their normal inference.
    pub(crate) fn stored_as(&mut self, expr: &Expr, expected: &Type) -> TypeResult<Type> {
        // A nullable collection still constrains every entry of a non-nil literal.
        let shape = Self::non_nil_shape(expected);
        if matches!(shape, Type::Array(_) | Type::Hash { .. }) && homogeneous_literal(expr) {
            return self.check_stored(expr);
        }
        match (&expr.without_parens().kind, shape) {
            (ExprKind::NullishCoalescing { left, right }, _)
                if !matches!(
                    shape,
                    Type::Any | Type::Unknown | Type::Void | Type::Param(_)
                ) =>
            {
                // Nil on the left selects the fallback. Every other value
                // reaches the destination unchanged.
                self.check_entry(left, &Type::Nullable(Box::new(shape.clone())))?;
                self.check_entry(right, expected)?;
                return Ok(expected.clone());
            }
            (
                ExprKind::If {
                    condition,
                    then_branch,
                    else_branch: Some(other),
                },
                _,
            ) if !matches!(
                shape,
                Type::Any | Type::Unknown | Type::Void | Type::Param(_)
            ) =>
            {
                self.check_expr(condition)?;
                // Check before inference widens incompatible branches to Any.
                let before = self.non_nil.clone();
                let mut retained = before.clone();
                for (truth, branch) in [(true, then_branch), (false, other)] {
                    for name in super::statements::nil_guards(condition, truth) {
                        self.non_nil
                            .insert((name.to_owned(), self.env.binding_depth(name)));
                    }
                    let result = self.check_entry(branch, expected);
                    let after = std::mem::replace(&mut self.non_nil, before.clone());
                    result?;
                    retained.retain(|key| after.contains(key));
                }
                self.non_nil = retained;
                return Ok(expected.clone());
            }
            (
                ExprKind::Binary {
                    left,
                    operator: BinaryOp::Add,
                    right,
                },
                Type::Array(_),
            ) => {
                self.check_entry(left, shape)?;
                self.check_entry(right, shape)?;
            }
            (ExprKind::Array(items), Type::Array(inner)) => {
                for item in items {
                    if let ExprKind::Spread(values) = &item.kind {
                        self.check_entry(values, shape)?;
                    } else {
                        self.check_entry(item, inner)?;
                    }
                }
            }
            (
                ExprKind::Hash(pairs),
                Type::Hash {
                    key_type,
                    value_type,
                },
            ) if !pairs
                .iter()
                .any(|(k, _)| matches!(k.kind, ExprKind::Spread(_))) =>
            {
                for (key, value) in pairs {
                    self.check_entry(key, key_type)?;
                    self.check_entry(value, value_type)?;
                }
            }
            _ => {
                let actual = self.check_expr_slot(expr)?;
                if self.may_be_nil(expr, &actual)
                    && !matches!(
                        expected,
                        Type::Any | Type::Unknown | Type::Nullable(_) | Type::Param(_) | Type::Void
                    )
                {
                    return Err(Self::nullable_error(expr));
                }
                return Ok(match actual {
                    Type::Nullable(inner) => *inner,
                    other => other,
                });
            }
        }
        Ok(shape.clone())
    }

    /// Main expression type checker - dispatches to specialized checkers.
    ///
    /// A value read from a `T?` slot is typed `T` (see [`Type::Nullable`]);
    /// [`check_expr_slot`](Self::check_expr_slot) keeps the `?` for the
    /// target of an assignment.
    pub(crate) fn check_expr(&mut self, expr: &Expr) -> TypeResult<Type> {
        Ok(self.check_expr_slot(expr)?.strip_nullable())
    }

    pub(super) fn inferred_binding(&mut self, expr: &Expr) -> TypeResult<Type> {
        let slot = self.check_expr_slot(expr)?;
        if self.may_be_nil(expr, &slot) {
            Ok(slot)
        } else {
            Ok(slot.strip_nullable())
        }
    }

    /// The type of a value about to be stored in a typed slot — an argument,
    /// an annotated `let`, a `return`: a `T?` read as `T`, as everywhere, but
    /// a union kept, so `let n: Int = int_or_string` is refused while reading
    /// it elsewhere is not.
    pub(crate) fn check_stored(&mut self, expr: &Expr) -> TypeResult<Type> {
        Ok(match self.check_expr_slot(expr)? {
            Type::Nullable(inner) => *inner,
            other => other,
        })
    }

    /// [`check_expr`](Self::check_expr), a nullable type left as declared.
    pub(crate) fn check_expr_slot(&mut self, expr: &Expr) -> TypeResult<Type> {
        match &expr.kind {
            // Literals
            ExprKind::IntLiteral(_)
            | ExprKind::FloatLiteral(_)
            | ExprKind::DecimalLiteral(_)
            | ExprKind::StringLiteral(_)
            | ExprKind::CommandSubstitution(_)
            | ExprKind::BoolLiteral(_)
            | ExprKind::Symbol(_)
            | ExprKind::Null => self.check_literal(&expr.kind),

            // Variables and references
            ExprKind::Variable(name) => self.check_variable_value(name, expr.span),
            ExprKind::QualifiedName { .. } => self.check_qualified_name(expr.span),
            ExprKind::Grouping(inner) => self.check_grouping(inner),

            // Operators
            ExprKind::Binary {
                left,
                operator,
                right,
            } => self.check_binary_expr(expr.span, left, operator, right),
            ExprKind::Unary { operator, operand } => {
                self.check_unary_expr(expr.span, operator, operand)
            }
            ExprKind::LogicalAnd { left, right } | ExprKind::LogicalOr { left, right } => self
                .check_logical(
                    left,
                    right,
                    matches!(expr.kind, ExprKind::LogicalAnd { .. }),
                ),
            ExprKind::NullishCoalescing { left, right } => {
                self.check_nullish_coalescing(left, right)
            }

            // Calls
            ExprKind::Call { callee, arguments } => {
                self.check_call_expr(expr.span, callee, arguments)
            }
            ExprKind::Pipeline { left, right } => self.check_pipeline_expr(left, right),

            // Access. A bare `Klass.new` constructs, as `Klass.new()` (#655).
            ExprKind::Member { object, .. } if expr.is_bare_class_new() => {
                match self.constructed_instance(object) {
                    Some(instance) => Ok(instance),
                    None => {
                        self.check_expr(object)?;
                        Ok(Type::Any)
                    }
                }
            }
            ExprKind::Member { object, name } | ExprKind::SafeMember { object, name } => {
                self.check_member_expr(expr, object, name)
            }
            ExprKind::Index { object, index } => self.check_index_expr(expr.span, object, index),

            // Objects and collections
            ExprKind::New {
                class_expr,
                arguments,
            } => self.check_new_expr(expr.span, class_expr, arguments),
            ExprKind::Array(elements) => self.check_array_expr(expr.span, elements),
            ExprKind::Hash(pairs) => self.check_hash_expr(expr.span, pairs),
            ExprKind::Block(statements) => self.check_block_expr(statements),
            ExprKind::Assign { target, value } => self.check_assign_expr(expr.span, target, value),
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.check_if_expr(condition, then_branch, else_branch.as_deref()),
            ExprKind::Match { expression, arms } => self.check_match_expr(expression, arms),
            ExprKind::ListComprehension {
                element,
                variable,
                iterable,
                condition,
            } => self.check_list_comprehension(element, variable, iterable, condition.as_deref()),
            ExprKind::HashComprehension {
                key,
                value,
                variable,
                iterable,
                condition,
            } => {
                self.check_hash_comprehension(key, value, variable, iterable, condition.as_deref())
            }
            ExprKind::Spread(inner) => self.check_spread_expr(inner),

            // Control flow
            ExprKind::This => self.check_this_expr(expr.span),
            ExprKind::Super => self.check_super_expr(expr.span),
            ExprKind::Lambda {
                params,
                return_type,
                body,
            } => self.check_lambda_expr(body, params, return_type, None),
            ExprKind::Throw(inner) => self.check_throw_expr(inner),
            // `expr rescue fallback` yields either side, so its type is the
            // two widened together — as the branches of a ternary are. Typing
            // it as the fallback alone made `v = embed_batch(t) rescue null`
            // a `Null`, and the `v[0]` that follows a nil check was refused
            // as "cannot index Null": the whole script failed before its
            // first line ran.
            ExprKind::Rescue { expr, fallback } => {
                let expr_type = self.check_expr(expr)?;
                let fallback_type = self.check_expr(fallback)?;
                Ok(self.widen_types(&expr_type, &fallback_type))
            }

            // String interpolation
            ExprKind::InterpolatedString(parts) => self.check_interpolated_string(parts),

            // SDBQL query block - returns array of documents
            ExprKind::SdqlBlock { .. } => Ok(Type::Any),

            // Compound assignment returns the computed value type
            ExprKind::CompoundAssign {
                target,
                value,
                operator,
            } => {
                let target_type = self.check_expr(target)?;
                if matches!(target.without_parens().kind, ExprKind::Index { .. })
                    && self.declared_collection(target)
                {
                    let op = match operator {
                        CompoundOp::Add => BinaryOp::Add,
                        CompoundOp::Subtract => BinaryOp::Subtract,
                        CompoundOp::Multiply => BinaryOp::Multiply,
                        CompoundOp::Divide => BinaryOp::Divide,
                        CompoundOp::Modulo => BinaryOp::Modulo,
                        CompoundOp::Or | CompoundOp::And | CompoundOp::Coalesce => {
                            self.check_entry(value, &target_type)?;
                            return Ok(target_type);
                        }
                    };
                    let result =
                        self.binary_result(expr.span, target, target_type.clone(), &op, value)?;
                    if !result.is_assignable_to(&target_type) {
                        return Err(crate::error::TypeError::mismatch(
                            target_type.to_string(),
                            result.to_string(),
                            value.span,
                        ));
                    }
                    return Ok(target_type);
                }
                if matches!(operator, CompoundOp::Add)
                    && matches!(target_type, Type::Array(_))
                    && self.declared_collection(target)
                {
                    self.check_entry(value, &target_type)?;
                    return Ok(target_type);
                }
                self.check_expr(value)
            }

            // Postfix increment/decrement returns the original numeric type
            ExprKind::PostfixIncrement(target) | ExprKind::PostfixDecrement(target) => {
                self.check_expr(target)
            }
        }
    }

    /// Compute common type from a list of types.
    fn common_type(&self, types: &[Type]) -> TypeResult<Type> {
        if types.is_empty() {
            return Ok(Type::Any);
        }

        let mut result = types[0].clone();
        for t in &types[1..] {
            result = self.widen_types(&result, t);
        }

        Ok(result)
    }

    /// Widen two types to a common supertype.
    #[allow(clippy::only_used_in_recursion)]
    fn widen_types(&self, a: &Type, b: &Type) -> Type {
        if a == b {
            return a.clone();
        }

        match (a, b) {
            (Type::Any, _) | (_, Type::Any) => Type::Any,
            (Type::Int, Type::Float) | (Type::Float, Type::Int) => Type::Float,
            (Type::Array(a_elem), Type::Array(b_elem)) => {
                Type::Array(Box::new(self.widen_types(a_elem, b_elem)))
            }
            (
                Type::Hash {
                    key_type: a_key,
                    value_type: a_val,
                },
                Type::Hash {
                    key_type: b_key,
                    value_type: b_val,
                },
            ) => Type::Hash {
                key_type: Box::new(self.widen_types(a_key, b_key)),
                value_type: Box::new(self.widen_types(a_val, b_val)),
            },
            _ => Type::Any,
        }
    }
}
