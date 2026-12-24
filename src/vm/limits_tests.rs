//! What a program may hold past the 65,536 an operand can number: large
//! literals work, and anything else over a limit is a compile error. The
//! numbers used to wrap, and the program read other constants than its own.

use crate::interpreter::value::Value;
use crate::lexer::Scanner;
use crate::parser::Parser;
use crate::vm::compiler::Compiler;
use crate::vm::Vm;

type Done = Result<(), String>;

/// The global `result` once `source` ran, as text.
fn result_of(source: &str) -> Result<String, String> {
    let tokens = Scanner::new(source)
        .scan_tokens()
        .map_err(|e| e.to_string())?;
    let program = Parser::new(tokens).parse().map_err(|e| e.to_string())?;
    let module = Compiler::compile(&program).map_err(|e| e.to_string())?;
    let mut vm = Vm::new();
    vm.execute(&module.main).map_err(|e| e.to_string())?;
    let result = vm.globals.get("result").cloned().unwrap_or(Value::Null);
    Ok(result.to_string())
}

fn joined(count: usize, item: impl Fn(usize) -> String) -> String {
    (0..count).map(item).collect::<Vec<_>>().join(", ")
}

const MANY: usize = 70_000;

#[test]
fn a_large_array_holds_its_own_elements() -> Done {
    // Distinct strings and floats each took a constant; the integers past
    // the short form too. The names after them are read from the same pool.
    let items = joined(MANY, |i| match i % 3 {
        0 => format!("\"s{i}\""),
        1 => format!("{i}.5"),
        _ => format!("{}", 1_000_000_000_000 + i),
    });
    let source = format!(
        "xs = [{items}]\nafter = \"after\"\n\
         result = [xs.length, xs[0], xs[1], xs[2], xs[65535], xs[65536], xs[69999], after]\n"
    );
    assert_eq!(
        result_of(&source)?,
        "[70000, s0, 1.5, 1000000000002, s65535, 65536.5, s69999, after]"
    );
    Ok(())
}

#[test]
fn a_large_array_of_rows_and_one_of_variables() -> Done {
    let rows = joined(MANY, |i| format!("{{\"id\": {i}, \"name\": \"n{i}\"}}"));
    let source = format!("xs = [{rows}]\nresult = [xs.length, xs[69999]]\n");
    assert_eq!(
        result_of(&source)?,
        "[70000, {id => 69999, name => n69999}]"
    );
    // Not constants: the elements are on the stack, counted by the op.
    let names = joined(MANY, |i| if i == 66_000 { "b" } else { "a" }.to_string());
    let source = format!("a = 1\nb = 2\nxs = [{names}]\nresult = [xs.length, xs[66000], xs.sum]\n");
    assert_eq!(result_of(&source)?, "[70000, 2, 70001]");
    Ok(())
}

#[test]
fn a_large_hash_keeps_its_keys_and_their_order() -> Done {
    let constant = joined(MANY, |i| format!("\"k{i}\": {i}"));
    let source = format!(
        "h = {{{constant}}}\n\
         result = [h.length, h[\"k0\"], h[\"k65536\"], h[\"k69999\"], h.keys[66000]]\n"
    );
    assert_eq!(result_of(&source)?, "[70000, 0, 65536, 69999, k66000]");
    // A key given twice, in two of the pieces: the last value, the first place.
    let computed = joined(MANY, |i| {
        format!("\"k{}\": x + {i}", if i == 69_000 { 1 } else { i })
    });
    let source = format!(
        "x = 1\nh = {{{computed}}}\nresult = [h.length, h[\"k1\"], h.keys[1], h[\"k69999\"]]\n"
    );
    assert_eq!(result_of(&source)?, "[69999, 69001, k1, 70000]");
    Ok(())
}

#[test]
fn a_long_interpolated_string_is_whole() -> Done {
    let parts: String = (0..MANY).map(|_| "#{x}.").collect();
    let source = format!("x = 7\ns = \"{parts}\"\nresult = [s.length, s.substring(0, 4)]\n");
    assert_eq!(result_of(&source)?, "[140000, 7.7.]");
    Ok(())
}

/// Each string was compared with all those before it: 80,000 took 4.7 s in a
/// release build. What is asserted is that doubling them does not make four
/// times the work.
#[test]
fn compiling_many_strings_takes_time_in_proportion() -> Done {
    let compile = |count: usize| -> Result<std::time::Duration, String> {
        let source = format!(
            "xs = [{}]\n",
            joined(count, |i| format!("f(\"string {i}\")"))
        );
        let tokens = Scanner::new(&source)
            .scan_tokens()
            .map_err(|e| e.to_string())?;
        let program = Parser::new(tokens).parse().map_err(|e| e.to_string())?;
        let mut best = std::time::Duration::MAX;
        for _ in 0..3 {
            let started = std::time::Instant::now();
            Compiler::compile(&program).map_err(|e| e.to_string())?;
            best = best.min(started.elapsed());
        }
        Ok(best)
    };
    let (few, many) = (compile(10_000)?, compile(60_000)?);
    assert!(many < few * 20, "{few:?} for 10,000, {many:?} for 60,000");
    Ok(())
}

/// The depth is counted per function: a refusal inside one, shallower than
/// where it is declared, took the count below zero (a panic in a debug build;
/// found by the `template_parse_render` fuzzer).
#[test]
fn a_refusal_inside_nested_functions_is_a_compile_error() -> Done {
    for source in [
        "xs = [[fn(x) { y = next }]]\n",
        "def f\n  [1].each { |i| if i\n    y = fn() { z = next }\n  end }\nend\n",
    ] {
        let error = match result_of(source) {
            Ok(value) => return Err(format!("{source:?} compiled, and answered {value}")),
            Err(error) => error,
        };
        assert!(
            error.contains("not supported in compiled mode"),
            "{source:?}: {error}"
        );
    }
    Ok(())
}

/// What is not a literal cannot be split: it is refused, by name.
#[test]
fn past_a_limit_is_a_compile_error() -> Done {
    let refused = |source: &str| match result_of(source) {
        Ok(value) => Err(format!("compiled, and answered {value}")),
        Err(error) => Ok(error),
    };
    let names = (0..MANY)
        .map(|i| format!("g{i} = {}\n", i % 2))
        .collect::<String>();
    let error = refused(&names)?;
    assert!(error.contains("too big to compile"), "{error}");

    let params = joined(300, |i| format!("p{i}"));
    let error = refused(&format!("def f({params})\n  p299\nend\n"))?;
    assert!(
        error.contains("`f` is too big to compile") && error.contains("255 parameters"),
        "{error}"
    );
    let arguments = joined(300, |i| i.to_string());
    let error = refused(&format!("def f(a)\n  a\nend\nresult = f({arguments})\n"))?;
    assert!(error.contains("argument"), "{error}");
    Ok(())
}
