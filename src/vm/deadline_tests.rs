//! The handler budget (`interpreter::deadline`) on both engines, for the
//! work that never reaches a backward jump: a block a native iterator calls
//! per element, call-only recursion, and a comprehension's loop.
//!
//! Each test runs under a budget that has already run out, so the first
//! clock read (every few thousand checks) reports it; a loop that is not
//! checked runs to completion instead and the test sees `Ok`.

use web_time::Duration;

use crate::error::RuntimeError;
use crate::interpreter::deadline;
use crate::interpreter::value::Value;
use crate::interpreter::Interpreter;
use crate::lexer::Scanner;
use crate::parser::Parser;
use crate::vm::compiler::Compiler;
use crate::vm::Vm;

fn on_vm(source: &str) -> Result<Value, RuntimeError> {
    let tokens = Scanner::new(source).scan_tokens().expect("lexer error");
    let program = Parser::new(tokens).parse().expect("parser error");
    let module = Compiler::compile(&program).expect("compile error");
    Vm::new().execute(&module.main)
}

fn on_tree_walker(source: &str) -> Result<(), RuntimeError> {
    let tokens = Scanner::new(source).scan_tokens().expect("lexer error");
    let program = Parser::new(tokens).parse().expect("parser error");
    Interpreter::new().interpret(&program)
}

fn assert_timed_out<T: std::fmt::Debug>(
    engine: &str,
    source: &str,
    result: Result<T, RuntimeError>,
) {
    match result {
        Err(err) => assert!(
            err.to_string().contains("handler budget"),
            "{engine}: `{source}` failed, but not on the budget: {err}"
        ),
        Ok(value) => panic!("{engine}: `{source}` ran past the budget: {value:?}"),
    }
}

/// An already spent budget: expiry is reported at the first clock read.
fn spent_budget() -> deadline::DeadlineGuard {
    let guard = deadline::enter(Duration::from_nanos(1));
    std::thread::sleep(Duration::from_millis(2));
    guard
}

/// `n.times { … }`, `upto`, `downto` (the native driver) and `each` (the
/// callback loop) stop at the budget on the VM. They checked it nowhere:
/// `n.times { |i| total = i }` with a request-sized `n` pinned a worker.
#[test]
fn vm_block_iterators_stop_at_the_budget() {
    let cases = [
        "total = 0\n200000.times { |i| total = i }\ntotal",
        "total = 0\n0.upto(200000) { |i| total = i }\ntotal",
        "total = 0\n200000.downto(0) { |i| total = i }\ntotal",
        "total = 0\n(0...200000).each { |i| total = i }\ntotal",
        "items = (0...200000)\ntotal = 0\nitems.each do |i|\n  total = i\nend\ntotal",
    ];
    for source in cases {
        let _budget = spent_budget();
        assert_timed_out("vm", source, on_vm(source));
    }
}

/// Recursion with no loop in it stops at the budget on the VM: only
/// `Op::Loop` checked it.
#[test]
fn vm_call_only_recursion_stops_at_the_budget() {
    let source = "def fib(n)\n  return n if n < 2\n\n  fib(n - 1) + fib(n - 2)\nend\nfib(30)";
    let _budget = spent_budget();
    assert_timed_out("vm", source, on_vm(source));
}

/// A rescued timeout does not buy another round: expiry is sticky, so the
/// next check raises again.
#[test]
fn vm_a_rescued_timeout_raises_again() {
    let source = "total = 0\nfirst = (200000.times { |i| total = i }) rescue \"stopped\"\n\
                  200000.times { |i| total = i }\ntotal";
    let _budget = spent_budget();
    assert_timed_out("vm", source, on_vm(source));
}

/// The tree-walker's comprehensions run no statement per element, so the
/// check `execute` makes never ran inside them.
#[test]
fn tree_walker_comprehensions_stop_at_the_budget() {
    let cases = [
        "kept = [i for i in (0...200000) if i < 0]",
        "squares = {i: i * i for i in (0...200000) if i < 0}",
    ];
    for source in cases {
        let _budget = spent_budget();
        assert_timed_out("tree-walker", source, on_tree_walker(source));
    }
}

/// `Xml.each` stops at the budget on both engines: before each block call,
/// and every 256 events while it scans past elements that do not match.
/// Through `run_script`, which registers the builtins (`Vm::new` alone does
/// not define `Xml`).
#[test]
fn xml_each_stops_at_the_budget_on_both_engines() {
    let dir = std::env::temp_dir().join(format!("soli_xml_deadline_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("items.xml");
    let body = format!("<r>{}</r>", "<item/>".repeat(50_000));
    std::fs::write(&path, body).expect("write the file");
    let path = path.display().to_string();
    for expr in ["item", "nothing"] {
        let source = format!("n = 0\nXml.each({path:?}, {expr:?}) do |item|\n  n = n + 1\nend\nn");
        {
            let _budget = spent_budget();
            let result = crate::run_script(&source, None, false, crate::Engine::Vm)
                .map_err(|e| RuntimeError::new(e.to_string(), crate::span::Span::default()));
            assert_timed_out("vm", &source, result);
        }
        {
            let _budget = spent_budget();
            let result = crate::run_script(&source, None, false, crate::Engine::Tree)
                .map_err(|e| RuntimeError::new(e.to_string(), crate::span::Span::default()));
            assert_timed_out("tree-walker", &source, result);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The callback loop's native templates (`Kernel`) run a block like
/// `{ |i| total += i }` in Rust with no frame, so neither `Op::Loop` nor a
/// call reaches the budget. Over a count (`n.times`) the loop is as long as
/// the request makes it, and it ran to the end past a spent budget.
#[test]
fn vm_a_block_run_as_a_template_stops_at_the_budget() {
    let source = "def spin(n)\n  total = 0\n  n.times { |i| total += i }\n  total\nend\n\
                  spin(30000000)";
    let _budget = spent_budget();
    assert_timed_out("vm", source, on_vm(source));
}

/// A timeout raised while the loop reruns its callback's frame takes that
/// frame with it, as the loop's other errors do, so the method's own
/// `catch` handles it and the method returns normally.
#[test]
fn vm_a_timeout_in_a_block_loop_is_caught_by_the_method() {
    let source = "def guarded(n)\n  out = []\n  result = \"none\"\n  try\n    \
                  n.times { |i| out.push(i) }\n    result = \"finished\"\n  catch e\n    \
                  result = \"caught: #{e}\"\n  end\n  result\nend\nanswer = guarded(200000)";
    let _budget = spent_budget();
    let tokens = Scanner::new(source).scan_tokens().expect("lexer error");
    let program = Parser::new(tokens).parse().expect("parser error");
    let module = Compiler::compile(&program).expect("compile error");
    let mut vm = Vm::new();
    let outcome = vm.execute(&module.main);
    assert!(
        outcome.is_ok(),
        "the method's catch must answer: {outcome:?}"
    );
    match vm.globals.get("answer") {
        Some(Value::String(text)) => assert!(
            text.starts_with("caught: ") && text.contains("handler budget"),
            "{text}"
        ),
        other => panic!("the method's catch must answer: {other:?}"),
    }
}

/// A comprehension over a range counts lazily on the VM (`GetIterRange`):
/// its loop's backward jump checks the budget, so a request-sized bound
/// stops there.
#[test]
fn vm_a_lazy_range_comprehension_stops_at_the_budget() {
    let cases = [
        "def kept(n)\n  [i for i in (0...n) if i < 0]\nend\nkept(200000000)",
        "def squares(n)\n  {i: i * i for i in 0...n if i < 0}\nend\nsquares(200000000)",
    ];
    for source in cases {
        let _budget = spent_budget();
        assert_timed_out("vm", source, on_vm(source));
    }
}

/// Recursion through an instance method stops at the budget on the VM too:
/// the fast tier entered a compiled method (`this.fib(…)`) without the
/// check `Op::Call` and `ensure_call_depth` make, so a recursive method in
/// an action ran every call past `SOLI_HANDLER_TIMEOUT_SECS`. The bare
/// `fib(n - 1)` inside a method (`CallSelfOrGlobal`) and a labelled call
/// (`this.fib(n: …)`) are covered as well: the general arms open a
/// method's frame checking only the depth limit.
#[test]
fn vm_method_recursion_stops_at_the_budget() {
    let cases = [
        "class F\n  def fib(n)\n    return n if n < 2\n\n    this.fib(n - 1) + this.fib(n - 2)\n  \
         end\nend\nF.new().fib(27)",
        "class G\n  def fib(n)\n    return n if n < 2\n\n    @fib(n - 1) + @fib(n - 2)\n  \
         end\nend\nG.new().fib(27)",
        "class H\n  def fib(n)\n    return n if n < 2\n\n    fib(n - 1) + fib(n - 2)\n  \
         end\nend\nH.new().fib(27)",
        "class K\n  def fib(n: Int)\n    return n if n < 2\n\n    this.fib(n: n - 1) + this.fib(n: n - 2)\n  \
         end\nend\nK.new().fib(n: 27)",
    ];
    for source in cases {
        let _budget = spent_budget();
        assert_timed_out("vm", source, on_vm(source));
    }
}
