//! Lambda/anonymous function evaluation.

use std::rc::Rc;

use crate::ast::Parameter;
use crate::ast::TypeAnnotation;
use crate::interpreter::executor::{Interpreter, RuntimeResult};
use crate::interpreter::value::{Function, Value};
use crate::span::Span;

impl Interpreter {
    /// Evaluate lambda expression.
    pub(crate) fn evaluate_lambda(
        &mut self,
        params: &[Parameter],
        body: &crate::ast::Body,
        return_type: &Option<Box<TypeAnnotation>>,
        span: Span,
    ) -> RuntimeResult<Value> {
        let func = Function {
            name: "<lambda>".to_string(),
            params: params.to_vec().into(),
            // A refcount bump: the body is the parsed AST's own (`Body`).
            body: Rc::new(body.clone()),
            closure: self.environment.clone(),
            is_method: false,
            span: Some(span),
            // The file the lambda is written in: the calling frame's, not
            // `current_source_path`, which is the entry script (the spec, the
            // request's controller). Stamped with the entry script, a lambda
            // built in a service had every line keyed to its caller and
            // reported as never run (tests/coverage_lambda_test.rs).
            source_path: self
                .current_file_path()
                .map(|p| p.to_string_lossy().to_string()),
            defining_superclass: None,
            return_type: return_type.as_deref().cloned(),
            cached_env: std::cell::RefCell::new(None),
            jit_cache: std::cell::RefCell::new(None),
            jit_closure: std::cell::RefCell::new(None),
            binds_this: false,
            kernel: None,
            defined_at: crate::interpreter::environment::next_generation(),
        };
        Ok(Value::Function(Rc::new(func)))
    }
}
