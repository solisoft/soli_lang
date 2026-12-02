//! Pipeline operator evaluation (|>).

use crate::ast::{Expr, ExprKind};
use crate::error::RuntimeError;
use crate::interpreter::executor::{Interpreter, RuntimeResult};
use crate::interpreter::value::Value;
use crate::span::Span;

impl Interpreter {
    /// Evaluate pipeline expression: left |> right
    /// x |> foo() becomes foo(x)
    /// x |> f becomes f(x)
    pub(crate) fn evaluate_pipeline(
        &mut self,
        left: &Expr,
        right: &Expr,
        span: Span,
    ) -> RuntimeResult<Value> {
        let left_val = self.evaluate(left)?;

        match &right.kind {
            ExprKind::Call { callee, arguments } => {
                // Check for array methods: map, filter, each
                if let ExprKind::Variable(name) = &callee.kind {
                    if matches!(name.as_str(), "map" | "filter" | "each") {
                        let resolved = left_val
                            .resolve()
                            .map_err(|e| RuntimeError::type_error(e, span))?;
                        let (mut args, named, block) =
                            self.evaluate_arguments(Vec::new(), arguments)?;
                        if let (Value::Array(arr), true) = (&resolved, named.is_empty()) {
                            args.extend(block);
                            let items: Vec<Value> = arr.borrow().clone();
                            return super::super::stop_on_block_break(
                                self.call_array_method(&items, name, args, span),
                            );
                        }
                        // The same call on anything else: `hash.map(f)`.
                        let method = self.evaluate_member_on_value(resolved, name, span)?;
                        return self.call_value_with_named(method, args, named, block, span);
                    }
                }

                let (args, named, block) = self.evaluate_arguments(vec![left_val], arguments)?;
                // Bypass auto-invoke for callees in pipelines
                let callee_val = self.evaluate_callee(callee)?;
                self.call_value_with_named(callee_val, args, named, block, span)
            }
            _ => {
                // Try evaluating right as a function value (bypass auto-invoke)
                let right_val = self.evaluate_callee(right)?;
                self.call_value(right_val, vec![left_val], span)
            }
        }
    }
}
