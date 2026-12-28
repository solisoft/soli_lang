//! Array/Hash/Class and other object type checking.

use crate::ast::expr::Argument;
use crate::ast::*;
use crate::environment::CollectionAlias;
use crate::error::TypeError;
use crate::span::Span;
use crate::type_repr::Type;

use super::{TypeChecker, TypeResult};

impl TypeChecker {
    /// Check array expression.
    pub(crate) fn check_array_expr(&mut self, _span: Span, elements: &[Expr]) -> TypeResult<Type> {
        if elements.is_empty() {
            return Ok(Type::Array(Box::new(Type::Unknown)));
        }

        let mut result_type = self.check_expr(&elements[0])?;
        for elem in elements.iter().skip(1) {
            let elem_type = self.check_expr(elem)?;
            // Assignability accepts a dynamic value for every target. It
            // cannot prove that [label, dynamic_row] contains only strings.
            if matches!(elem_type, Type::Any | Type::Unknown) {
                result_type = Type::Any;
            }
            // Widen to Any if types are inconsistent instead of erroring
            if !elem_type.is_assignable_to(&result_type)
                && !result_type.is_assignable_to(&elem_type)
            {
                result_type = Type::Any;
            }
        }
        Ok(Type::Array(Box::new(result_type)))
    }

    /// Check hash expression.
    pub(crate) fn check_hash_expr(
        &mut self,
        _span: Span,
        pairs: &[(Expr, Expr)],
    ) -> TypeResult<Type> {
        if pairs.is_empty() {
            return Ok(Type::Hash {
                key_type: Box::new(Type::Any),
                value_type: Box::new(Type::Any),
            });
        }

        let (first_key, first_val) = &pairs[0];
        let mut key_type = self.check_expr(first_key)?;
        let mut value_type = self.check_expr(first_val)?;

        // Check that key is a valid hashable type
        if !matches!(
            key_type,
            Type::Int
                | Type::Float
                | Type::String
                | Type::Symbol
                | Type::Bool
                | Type::Any
                | Type::Unknown
        ) {
            return Err(TypeError::General {
                message: format!("Cannot use {} as hash key", key_type),
                span: first_key.span,
            });
        }

        // Check remaining pairs - widen to Any if types don't match (Ruby-like behavior)
        for (key_expr, val_expr) in pairs.iter().skip(1) {
            let k_type = self.check_expr(key_expr)?;
            let v_type = self.check_expr(val_expr)?;

            // If key types don't match, widen to Any
            if !k_type.is_assignable_to(&key_type) && !key_type.is_assignable_to(&k_type) {
                key_type = Type::Any;
            }
            // If value types don't match, widen to Any
            if !v_type.is_assignable_to(&value_type) && !value_type.is_assignable_to(&v_type) {
                value_type = Type::Any;
            }
        }

        Ok(Type::Hash {
            key_type: Box::new(key_type),
            value_type: Box::new(value_type),
        })
    }

    /// Check new expression (constructor call).
    pub(crate) fn check_new_expr(
        &mut self,
        _span: Span,
        class_expr: &Expr,
        arguments: &[Argument],
    ) -> TypeResult<Type> {
        let positional = self.check_constructor_arguments(arguments)?;
        // A class this pass knows builds an instance of it — `Box<Int>` for
        // a generic `Box` built from an Int; anything else (a nested class, a
        // qualified name) is left to the runtime.
        Ok(match self.constructed_instance(class_expr) {
            Some(Type::Class(class)) => {
                crate::generics::instance_from_constructor(&class, &positional)
            }
            Some(other) => other,
            None => Type::Unknown,
        })
    }

    /// Check a construction's arguments as expressions, returning the types
    /// of the positional ones (from which a generic class is bound).
    pub(crate) fn check_constructor_arguments(
        &mut self,
        arguments: &[Argument],
    ) -> TypeResult<Vec<Type>> {
        let mut positional = Vec::new();
        for arg in arguments {
            match arg {
                Argument::Positional(expr) => positional.push(self.check_stored(expr)?),
                Argument::Named(named) => {
                    self.check_expr(&named.value)?;
                }
                Argument::Block(expr) => {
                    self.check_expr(expr)?;
                }
            }
        }
        Ok(positional)
    }

    /// The instance `new C(…)` / `C.new(…)` builds, `class_expr` being `C`:
    /// a class this pass declared (in this file or, in a project, in
    /// another), not shadowed by a local of that name, and without a
    /// `static def new` of its own that may return anything.
    pub(crate) fn constructed_instance(&self, class_expr: &Expr) -> Option<Type> {
        let ExprKind::Variable(name) = &class_expr.kind else {
            return None;
        };
        let class = self.env.get_class(name)?;
        match self.env.get(name) {
            None => {}
            Some(Type::Class(bound)) if bound.name == class.name => {}
            Some(_) => return None,
        }
        if class.methods.get("new").is_some_and(|m| m.is_static) {
            return None;
        }
        Some(Type::Class(class.clone()))
    }

    /// Check block expression.
    /// `{ let a = 1 … a + 5 }` as a value: the type of its last statement.
    /// A branch's (`if … end`, `try … end`) is not worked out: `Any`.
    pub(crate) fn check_block_expr(&mut self, statements: &[Stmt]) -> TypeResult<Type> {
        let Some((last, before)) = statements.split_last() else {
            return Ok(Type::Null);
        };
        for stmt in before {
            self.check_stmt(stmt)?;
        }
        if let StmtKind::Expression(expr) = &last.kind {
            return self.check_expr(expr);
        }
        self.check_stmt(last)?;
        Ok(match last.kind {
            StmtKind::Block(_)
            | StmtKind::If { .. }
            | StmtKind::Unless { .. }
            | StmtKind::Case { .. }
            | StmtKind::Try { .. } => Type::Any,
            _ => Type::Null,
        })
    }

    pub(crate) fn array_method(&self, expr: &Expr) -> Option<&'static str> {
        match &expr.without_parens().kind {
            ExprKind::Variable(name) => match self.env.collection_alias(name) {
                Some(CollectionAlias::Method(method)) => Some(method),
                _ => None,
            },
            ExprKind::Member { object, name } | ExprKind::SafeMember { object, name }
                if self.declared_collection(object) =>
            {
                match name.as_str() {
                    "push" => Some("push"),
                    "unshift" => Some("unshift"),
                    "insert" => Some("insert"),
                    "concat" => Some("concat"),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub(crate) fn collection_binding(&self, expr: &Expr) -> Option<CollectionAlias> {
        if self.declared_collection(expr) {
            Some(CollectionAlias::Value)
        } else {
            self.array_method(expr).map(CollectionAlias::Method)
        }
    }

    pub(crate) fn declared_collection(&self, expr: &Expr) -> bool {
        match &expr.without_parens().kind {
            ExprKind::Variable(name) => {
                self.env.has_contract(name)
                    && self.env.get(name).is_some_and(|ty| {
                        matches!(Self::non_nil_shape(&ty), Type::Array(_) | Type::Hash { .. })
                    })
            }
            ExprKind::Index { object, .. } => self.declared_collection(object),
            ExprKind::Binary {
                left,
                operator: BinaryOp::Shovel,
                ..
            } => self.declared_collection(left),
            ExprKind::Call { callee, .. } => self.array_method(callee).is_some(),
            ExprKind::Member { object, name } => {
                let class = match &object.kind {
                    ExprKind::This => self.env.current_class_type(),
                    ExprKind::Variable(n) => match self.env.get(n) {
                        Some(Type::Class(ty)) => self.env.get_class(&ty.name),
                        _ => None,
                    },
                    _ => None,
                };
                class
                    .and_then(|c| c.find_field_with_owner(name))
                    .is_some_and(|(f, _)| {
                        matches!(
                            Self::non_nil_shape(&f.ty),
                            Type::Array(_) | Type::Hash { .. }
                        )
                    })
            }
            _ => false,
        }
    }

    pub(crate) fn function_source(&self, value: &Expr) -> Option<String> {
        let ExprKind::Variable(source) = &value.without_parens().kind else {
            return None;
        };
        let key = self.env.function_origin(source);
        self.function_arities
            .contains_key(key)
            .then(|| key.to_owned())
    }

    /// Check assignment expression.
    pub(crate) fn check_assign_expr(
        &mut self,
        span: Span,
        target: &Expr,
        value: &Expr,
    ) -> TypeResult<Type> {
        // Validate nested literals before inference can widen mixed entries to Any.
        if let ExprKind::Index { object, .. } = &target.kind {
            if self.declared_collection(object) {
                let slot = self.check_expr_slot(target)?;
                self.check_entry(value, &slot)?;
                return Ok(slot);
            }
        }
        let value_type = if let ExprKind::Variable(name) = &target.kind {
            self.fresh_array = None;
            if let Some(expected) = self
                .env
                .get(name)
                .filter(|_| self.env.is_variable(name) && !self.env.is_widenable(name))
            {
                self.stored_as(value, &expected)?
            } else {
                self.inferred_binding(value)?
            }
        } else {
            self.check_expr(value)?
        };

        // In a view, `@title = …` sets a template value and `page_url = …` a
        // template local, whatever a global of that name is.
        if self.view {
            match &target.kind {
                ExprKind::Member { object, .. } if matches!(object.kind, ExprKind::This) => {
                    return Ok(value_type);
                }
                ExprKind::Variable(name)
                    if matches!(self.env.get(name), Some(Type::Function { .. })) =>
                {
                    self.env.define(name.clone(), value_type.clone());
                    return Ok(value_type);
                }
                _ => {}
            }
        }

        // Auto-define: if target is an undefined variable, define it with the RHS type
        if let ExprKind::Variable(name) = &target.kind {
            self.non_nil
                .remove(&(name.clone(), self.env.binding_depth(name)));
            // A name the checker knows only as a function the runtime does not
            // install — a stale model of an old global (`push`), or a sibling
            // file's `def` — is a fresh local here, not a rebinding the value
            // must fit: `push = 0.0` in a method was refused as
            // "expected (Any, Any) -> Void, found Float". A `def` of this
            // file is installed, though, and a bare assignment rebinds it.
            let shadows_a_non_builtin = !self.declared_functions.contains(name)
                && !self.env.is_variable(name)
                && self.env.get_class(name).is_none()
                && !crate::hooks::is_builtin_name(name);
            // Inside a function, method, lambda or block, a builtin's name is
            // a fresh local too: both engines define one there rather than
            // rebind the worker's global (`Environment::assign`,
            // `Compiler::hoist_locals`). A local of an enclosing function
            // keeps its binding.
            let shadows_a_builtin = self.env.return_type().is_some()
                && !self.env.is_local(name)
                && crate::hooks::is_shadowable_builtin(name);
            if self.env.get(name).is_none() || shadows_a_non_builtin || shadows_a_builtin {
                // Same reading as `let x = nil` (see `statements.rs`): a bare
                // `x = nil` says nothing is known yet. Defining it as `Null`
                // refused the next `x = records` as "expected Null, found …"
                // — and the bare form is the one the conventions recommend.
                let defined_type = match value_type {
                    Type::Null => Type::Any,
                    ref other => other.clone(),
                };
                let alias = self.collection_binding(value);
                let origin = self.function_source(value);
                self.env.define_assigned(name.clone(), defined_type);
                if origin.is_some() {
                    self.env.set_function_origin(name, origin);
                }
                self.env.set_collection_alias(name, alias);
                self.note_constructed_class(name, Some(value));
                return Ok(value_type);
            }
            if matches!(value_type, Type::Function { .. }) || self.env.function_origin(name) != name
            {
                let origin = self.function_source(value);
                self.env.set_function_origin(name, origin);
            }
            self.note_constructed_class(name, Some(value));
            if self.env.is_widenable(name) {
                let alias = self.collection_binding(value);
                // Replacing a typed method with a dynamic one also replaces
                // its parameter types, even when both functions are assignable.
                let was_method = matches!(
                    self.env.collection_alias(name),
                    Some(CollectionAlias::Method(_))
                );
                self.env.set_collection_alias(name, alias);
                if alias.is_some() || was_method {
                    self.env.widen(name, value_type.clone());
                }
            }
        }

        // A literal's initial contents do not constrain later writes. An
        // array still needs an integer index, and both keys must be checked
        // as expressions even when there is no declared element type.
        if let ExprKind::Index { object, index } = &target.kind {
            match self.check_expr(object)? {
                Type::Hash { .. } => {
                    self.check_expr(index)?;
                    return Ok(value_type);
                }
                Type::Array(_) => {
                    self.check_expr_slot(target)?;
                    return Ok(value_type);
                }
                _ => {}
            }
        }

        // Writing `@errors` sets a field. When the class declares no field of
        // that name but has a method of it (`static def errors(…)`), the member
        // lookup answers the method's type, and the write was refused as
        // "expected (Hash, Bool) -> Any[], found Any[]".
        if let ExprKind::Member { object, name } = &target.kind {
            let receiver = self.check_expr(object)?;
            self.check_xml_property_write(&receiver, name, &value_type, span)?;
            if let Type::Class(class) = receiver {
                if let Some(class_def) = self.env.get_class(&class.name) {
                    if class_def.find_field_with_owner(name).is_none()
                        && class_def.find_method_with_owner(name).is_some()
                    {
                        return Ok(value_type);
                    }
                }
            }
        }

        // The slot as declared, `?` included: `x = nil` into an `x: Int?`
        // parameter is allowed, and reading the target as a value would have
        // stripped the `?`.
        let target_type = match &target.kind {
            ExprKind::Variable(name) => match self.env.get(name) {
                Some(ty) => ty,
                None => self.check_expr(target)?,
            },
            _ => self.check_expr_slot(target)?,
        };

        if !value_type.is_assignable_to(&target_type) {
            // A local nobody annotated holds whatever was last put in it, so a
            // reassignment that changes its type widens it instead of being
            // refused: `total = 0` then `total = total * 1.5` is ordinary
            // Soli. An annotated binding (`let x: Int`, a typed parameter)
            // still refuses, and so does a builtin (the message below).
            if let ExprKind::Variable(name) = &target.kind {
                if !self.rebinds_a_function(name, &target_type) && self.env.is_widenable(name) {
                    let widened = match (&target_type, &value_type) {
                        (Type::Int, Type::Float) | (Type::Float, Type::Int) => Type::Float,
                        _ => Type::Any,
                    };
                    self.env.widen(name, widened);
                    return Ok(value_type);
                }
            }
            // `page_url = "x"` inside a method: the name is a builtin, so the
            // assignment reads as rebinding it, and the bare mismatch
            // ("expected (Any, Any) -> String, found String") named neither
            // the builtin nor the way out.
            if let ExprKind::Variable(name) = &target.kind {
                if matches!(target_type, Type::Function { .. })
                    && !crate::hooks::is_builtin_name(name)
                    && self.declared_functions.contains(name)
                {
                    return Err(TypeError::General {
                        message: format!(
                            "`{name} = …` assigns a {value_type} to the function {name}() this \
                             file defines, which a bare assignment rebinds rather than shadows; \
                             rename the local (or declare it with `let {name} = …`)"
                        ),
                        span,
                    });
                }
                if matches!(target_type, Type::Function { .. })
                    && crate::hooks::is_builtin_name(name)
                {
                    return Err(TypeError::General {
                        message: format!(
                            "`{name} = …` assigns a {value_type} to the builtin {name}(), \
                             which a bare assignment rebinds rather than shadows; rename the \
                             local (or declare it with `let {name} = …`)"
                        ),
                        span,
                    });
                }
            }
            return Err(TypeError::mismatch(
                format!("{}", target_type),
                format!("{}", value_type),
                span,
            ));
        }

        Ok(target_type)
    }

    /// Whether `name = …` would rebind a function the runtime installs — a
    /// builtin or a `def` of this file — rather than set a local: such a
    /// reassignment is reported, never widened.
    fn rebinds_a_function(&self, name: &str, target_type: &Type) -> bool {
        matches!(target_type, Type::Function { .. })
            && (crate::hooks::is_builtin_name(name) || self.declared_functions.contains(name))
    }

    /// Check if expression.
    pub(crate) fn check_if_expr(
        &mut self,
        condition: &Expr,
        then_branch: &Expr,
        else_branch: Option<&Expr>,
    ) -> TypeResult<Type> {
        // Any value is a condition, as for an `if` *statement* (see
        // `statements.rs`): Soli's truthiness takes any value, so demanding
        // `Bool` refused working code.
        self.check_expr(condition)?;

        let then_type = self.check_expr(then_branch)?;

        if let Some(else_branch) = else_branch {
            let else_type = self.check_expr(else_branch)?;
            Ok(self.widen_types(&then_type, &else_type))
        } else {
            Ok(then_type)
        }
    }

    /// Check match expression.
    pub(crate) fn check_match_expr(
        &mut self,
        expression: &Expr,
        arms: &[MatchArm],
    ) -> TypeResult<Type> {
        let input_type = self.check_expr(expression)?;

        let mut arm_types = Vec::new();
        for arm in arms {
            let arm_type = self.check_match_arm(&input_type, arm)?;
            arm_types.push(arm_type);
        }

        self.check_match_exhaustiveness(&input_type, arms, expression.span);

        self.common_type(&arm_types)
    }

    /// Best-effort exhaustiveness check: when the scrutinee's static type is a
    /// known enum and the arms cover neither all variants nor a `_`/binding
    /// catch-all, record a non-blocking [`TypeError::ExhaustivenessWarning`].
    /// Only fires when the enum type is statically inferable (dynamic Soli code
    /// where the type is unknown is left alone).
    fn check_match_exhaustiveness(&mut self, input_type: &Type, arms: &[MatchArm], span: Span) {
        let enum_name = match input_type {
            Type::Class(class) => class.name.clone(),
            _ => return,
        };
        let all_variants = match self.env.get_enum(&enum_name) {
            Some(enum_type) => enum_type.variants.clone(),
            None => return,
        };

        // An unguarded `_` or bare-variable arm covers everything. A guarded
        // arm guarantees nothing, so it doesn't count toward coverage.
        let has_catch_all = arms.iter().any(|arm| {
            arm.guard.is_none()
                && matches!(
                    arm.pattern,
                    MatchPattern::Wildcard | MatchPattern::Variable(_)
                )
        });
        if has_catch_all {
            return;
        }

        let mut covered = std::collections::HashSet::new();
        for arm in arms {
            if arm.guard.is_some() {
                continue;
            }
            if let MatchPattern::EnumVariant {
                enum_name: arm_enum,
                variant_name,
                ..
            } = &arm.pattern
            {
                if *arm_enum == enum_name {
                    covered.insert(variant_name.clone());
                }
            }
        }

        let missing: Vec<String> = all_variants
            .into_iter()
            .filter(|variant| !covered.contains(variant))
            .collect();
        if !missing.is_empty() {
            self.warnings.push(TypeError::ExhaustivenessWarning {
                enum_name,
                missing: missing.join(", "),
                span,
            });
        }
    }

    /// Check match arm.
    fn check_match_arm(&mut self, input_type: &Type, arm: &MatchArm) -> TypeResult<Type> {
        self.check_match_pattern(input_type, &arm.pattern)?;

        if let Some(guard) = &arm.guard {
            let guard_type = self.check_expr(guard)?;
            if !matches!(guard_type, Type::Bool) {
                return Err(TypeError::mismatch(
                    "Bool".to_string(),
                    format!("{}", guard_type),
                    guard.span,
                ));
            }
        }

        self.check_expr(&arm.body)
    }

    /// Check match pattern.
    fn check_match_pattern(&mut self, input_type: &Type, pattern: &MatchPattern) -> TypeResult<()> {
        match pattern {
            MatchPattern::Wildcard => Ok(()),

            MatchPattern::Variable(name) => {
                self.env.define(name.clone(), input_type.clone());
                Ok(())
            }

            MatchPattern::Typed { name, type_name } => {
                let expected_type = match type_name.as_str() {
                    "Int" => Type::Int,
                    "Float" => Type::Float,
                    "Bool" => Type::Bool,
                    "String" => Type::String,
                    "Void" => Type::Void,
                    _ => {
                        if let Some(class) = self.env.get_class(type_name).cloned() {
                            Type::Class(class)
                        } else {
                            return Err(TypeError::UndefinedType(
                                type_name.clone(),
                                Span::default(),
                            ));
                        }
                    }
                };

                if !input_type.is_assignable_to(&expected_type) {
                    return Err(TypeError::mismatch(
                        type_name.clone(),
                        format!("{}", input_type),
                        Span::default(),
                    ));
                }

                self.env.define(name.clone(), input_type.clone());
                Ok(())
            }

            MatchPattern::Literal(literal) => {
                let literal_type = match literal {
                    ExprKind::IntLiteral(_) => Type::Int,
                    ExprKind::FloatLiteral(_) => Type::Float,
                    ExprKind::DecimalLiteral(_) => Type::Decimal(0),
                    ExprKind::StringLiteral(_) => Type::String,
                    ExprKind::BoolLiteral(_) => Type::Bool,
                    ExprKind::Null => Type::Null,
                    _ => Type::Any,
                };

                if !literal_type.is_assignable_to(input_type)
                    && !input_type.is_assignable_to(&literal_type)
                {
                    return Err(TypeError::mismatch(
                        format!("{}", input_type),
                        format!("{}", literal_type),
                        Span::default(),
                    ));
                }
                Ok(())
            }

            MatchPattern::Array { elements, rest } => {
                // Allow Type::Any to match array patterns (e.g., untyped function parameters)
                if !matches!(input_type, Type::Array(_) | Type::Any) {
                    return Err(TypeError::mismatch(
                        "Array".to_string(),
                        format!("{}", input_type),
                        Span::default(),
                    ));
                }

                for element_pattern in elements {
                    self.check_match_pattern(input_type, element_pattern)?;
                }
                // `...rest` is the leftover slice: an array of the same kind.
                // Left undefined, any use of it was an "Undefined variable".
                if let Some(rest_name) = rest {
                    self.env.define(rest_name.clone(), input_type.clone());
                }
                Ok(())
            }

            MatchPattern::Hash { fields, rest } => {
                // Allow Type::Any to match hash patterns (e.g., untyped function parameters)
                if !matches!(input_type, Type::Hash { .. } | Type::Any) {
                    return Err(TypeError::mismatch(
                        "Hash".to_string(),
                        format!("{}", input_type),
                        Span::default(),
                    ));
                }

                for (_, field_pattern) in fields {
                    self.check_match_pattern(input_type, field_pattern)?;
                }
                // `...rest` is the hash minus the named keys.
                if let Some(rest_name) = rest {
                    self.env.define(rest_name.clone(), input_type.clone());
                }
                Ok(())
            }

            MatchPattern::Destructuring { name, type_name } => {
                let built_in = match type_name.as_str() {
                    "Int" => Some(Type::Int),
                    "Float" => Some(Type::Float),
                    "Bool" => Some(Type::Bool),
                    "String" => Some(Type::String),
                    "Void" => Some(Type::Null),
                    "Array" | "Hash" => Some(Type::Any),
                    _ => None,
                };
                if let Some(bound) = built_in {
                    self.env.define(name.clone(), bound);
                    Ok(())
                } else if let Some(class) = self.env.get_class(type_name).cloned() {
                    if !input_type.is_assignable_to(&Type::Class(class.clone())) {
                        return Err(TypeError::mismatch(
                            type_name.clone(),
                            format!("{}", input_type),
                            Span::default(),
                        ));
                    }
                    self.env.define(name.clone(), Type::Class(class));
                    Ok(())
                } else {
                    Err(TypeError::UndefinedType(type_name.clone(), Span::default()))
                }
            }

            MatchPattern::EnumVariant { bindings, .. } => {
                // Best-effort: bind each payload sub-pattern as Any. Full
                // enum-aware checking + exhaustiveness lands with enum type
                // registration (see `declare_enum`).
                for binding in bindings {
                    self.check_match_pattern(&Type::Any, binding)?;
                }
                Ok(())
            }
        }
    }

    /// Check list comprehension expression.
    pub(crate) fn check_list_comprehension(
        &mut self,
        _element: &Expr,
        variable: &str,
        iterable: &Expr,
        condition: Option<&Expr>,
    ) -> TypeResult<Type> {
        // Type check the iterable
        let _iter_type = self.check_expr(iterable)?;

        // Define the loop variable in the environment (as Any type)
        self.env.define(variable.to_string(), Type::Any);

        // Type check the condition if present
        if let Some(cond) = condition {
            let cond_type = self.check_expr(cond)?;
            if !matches!(cond_type, Type::Bool) {
                return Err(TypeError::mismatch(
                    "Bool".to_string(),
                    format!("{}", cond_type),
                    cond.span,
                ));
            }
        }

        // Return Array of the element type
        Ok(Type::Array(Box::new(Type::Any)))
    }

    /// Check hash comprehension expression.
    pub(crate) fn check_hash_comprehension(
        &mut self,
        _key: &Expr,
        _value: &Expr,
        variable: &str,
        iterable: &Expr,
        condition: Option<&Expr>,
    ) -> TypeResult<Type> {
        // Type check the iterable
        let _iter_type = self.check_expr(iterable)?;

        // Define the loop variable in the environment (as Any type)
        self.env.define(variable.to_string(), Type::Any);

        // Type check the condition if present
        if let Some(cond) = condition {
            let cond_type = self.check_expr(cond)?;
            if !matches!(cond_type, Type::Bool) {
                return Err(TypeError::mismatch(
                    "Bool".to_string(),
                    format!("{}", cond_type),
                    cond.span,
                ));
            }
        }

        // Return Hash with Any key and value types
        Ok(Type::Hash {
            key_type: Box::new(Type::Any),
            value_type: Box::new(Type::Any),
        })
    }

    /// Check spread expression.
    pub(crate) fn check_spread_expr(&mut self, inner: &Expr) -> TypeResult<Type> {
        // Spread takes an array and returns its element type (in context)
        // For now, just check the inner expression and return Array type
        let _inner_type = self.check_expr(inner)?;
        // In array context, spread returns the element type of the array
        // We return Any since we can't easily determine the element type
        Ok(Type::Any)
    }
}
