//! `Stats = @zeus{ … }` seen from Soli: a class whose static methods are the
//! functions of the block, with the types they declare.

use crate::ast::{Expr, ExprKind, Stmt, StmtKind};
use crate::type_repr::{ClassType, MethodInfo, Type};
use soli_syntax::lexer::zeus_functions;

use super::TypeChecker;

/// `Stats = @zeus{ … }` at the top level of a file: a class of the whole
/// application, as `class Stats` would be.
pub fn zeus_class_of(stmt: &Stmt) -> Option<(&str, &Expr)> {
    let (name, value) = match &stmt.kind {
        StmtKind::Let {
            name,
            initializer: Some(value),
            ..
        }
        | StmtKind::Const {
            name,
            initializer: value,
            ..
        } => (name, value),
        StmtKind::Expression(expr) => match &expr.kind {
            ExprKind::Assign { target, value } => match &target.kind {
                ExprKind::Variable(name) => (name, &**value),
                _ => return None,
            },
            _ => return None,
        },
        _ => return None,
    };
    let is_class = name.starts_with(char::is_uppercase);
    (is_class && matches!(value.kind, ExprKind::ZeusBlock { .. })).then_some((name, value))
}

/// What Soli gives or receives for a Zeus type. `Byte[]` takes a string, `Bytes`
/// or an array; that one, and a type that is not known here, is left to the call.
fn type_of(written: &str) -> Type {
    match written {
        "Int" | "Byte" => Type::Int,
        "Float" | "Float32" => Type::Float,
        "Bool" => Type::Bool,
        "String" => Type::String,
        "Int[]" | "Float[]" | "Float32[]" | "Bool[]" => {
            Type::Array(Box::new(type_of(written.trim_end_matches("[]"))))
        }
        _ => Type::Any,
    }
}

/// What Soli gives for a parameter: numbers in an array, or in a `Floats`. The
/// call waits for the answer of an `HTTP.get`, so its `Future` goes there too.
fn param_of(written: &str) -> Type {
    let value = type_of(written);
    let awaited = Type::Future(Box::new(value.clone()));
    match written {
        "Float[]" | "Float32[]" => {
            let floats = Type::Class(ClassType::new("Floats".to_string()));
            Type::union([value, floats, awaited])
        }
        _ => Type::union([value, awaited]),
    }
}

impl TypeChecker {
    /// Declares the class of a block under `name`, or under a name of its own
    /// when it is not a class of the application (`codec = @zeus{ … }`).
    pub(crate) fn declare_zeus_class(&mut self, name: Option<&str>, block: &Expr) -> Type {
        let ExprKind::ZeusBlock {
            name: near, source, ..
        } = &block.kind
        else {
            return Type::Any;
        };
        // The value of `Stats = @zeus{ … }`, declared before the file is read.
        let known = near.as_deref().and_then(|near| self.env.get_class(near));
        if let Some(class) = known.filter(|class| class.decl_span == Some(block.span)) {
            return Type::Class(class.clone());
        }
        let own = || {
            let near = near.as_deref().unwrap_or("@zeus");
            format!("{near} (line {})", block.span.line)
        };
        let mut class = ClassType::new(name.map_or_else(own, str::to_string));
        class.decl_span = (!self.declaring_project).then_some(block.span);
        for function in zeus_functions(source) {
            let params = function.params.iter();
            let method = MethodInfo {
                name: function.name.to_string(),
                params: params
                    .map(|(name, ty)| (name.to_string(), param_of(ty)))
                    .collect(),
                return_type: function.returns.map_or(Type::Any, type_of),
                is_private: false,
                is_protected: false,
                is_static: true,
            };
            class.methods.insert(function.name.to_string(), method);
        }
        self.env.define_class(class.clone());
        Type::Class(class)
    }

    pub(crate) fn declare_zeus_classes(&mut self, statements: &[Stmt]) {
        for (name, block) in statements.iter().filter_map(zeus_class_of) {
            self.declare_zeus_class(Some(name), block);
        }
    }
}
