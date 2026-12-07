//! What both engines say about a `for` over a value with no elements.

use crate::error::RuntimeError;
use crate::interpreter::value::Value;
use crate::span::Span;

/// What both engines raise for a `for` or a comprehension over a value that
/// has no elements. It names the offending value, so the user can see *which*
/// scalar snuck in.
pub(crate) fn not_iterable(value: &Value, span: Span) -> RuntimeError {
    let message = match value {
        Value::Null => "cannot iterate over null".to_string(),
        Value::Int(n) => format!("cannot iterate over int {}", n),
        Value::Float(n) => format!("cannot iterate over float {}", n),
        Value::Bool(b) => format!("cannot iterate over bool {}", b),
        other => format!("cannot iterate over {}", other.type_name()),
    };
    RuntimeError::type_error(message, span)
}

#[cfg(test)]
mod model_reload_tests {
    use crate::interpreter::Interpreter;

    fn run(interpreter: &mut Interpreter, source: &str) {
        let tokens = crate::lexer::Scanner::new(source)
            .scan_tokens()
            .expect("lexer error");
        let program = crate::parser::Parser::new(tokens)
            .parse()
            .expect("parser error");
        interpreter.interpret(&program).expect("runtime error");
    }

    /// A model class declared again keeps one set of callbacks: its body's,
    /// with a name declared twice still there twice.
    #[test]
    fn a_model_declared_again_keeps_its_callbacks_once() {
        let source = "class ReloadedCallbacks < Model\n  before_save(\"stamp\")\n  before_save(\"stamp\")\n  after_create(\"announce\")\n\n  def stamp\n    true\n  end\n\n  def announce\n    true\n  end\nend\n";
        let mut interpreter = Interpreter::new();
        for _ in 0..3 {
            run(&mut interpreter, source);
        }
        let callbacks =
            crate::interpreter::builtins::model::callbacks::registered("ReloadedCallbacks");
        assert_eq!(callbacks.before_save, vec!["stamp", "stamp"]);
        assert_eq!(callbacks.after_create, vec!["announce"]);
    }
}
