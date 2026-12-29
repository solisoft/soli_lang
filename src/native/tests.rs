//! Unit tests for the native tier: which functions qualify, and a seeded
//! differential fuzz of the generated code against the tree-walker.

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use super::eligibility::Analysis;
use super::*;
use crate::interpreter::value::Value;

fn parse(source: &str) -> Program {
    let tokens = crate::lexer::Scanner::new(source)
        .scan_tokens()
        .expect("lex");
    match crate::parser::Parser::new(tokens).parse() {
        Ok(program) => program,
        Err(why) => panic!("parse: {why}\n{source}"),
    }
}

/// The analysis of a script where `is_builtin` tells the builtins.
fn analyze<'p>(program: &'p Program, is_builtin: &dyn Fn(&str) -> bool) -> Analysis<'p> {
    let names = Names {
        is_bound: is_builtin,
        is_assigned: &|_| false,
    };
    eligibility::analyze(program, &names)
}

fn accepted(source: &str) -> Vec<String> {
    let program = parse(source);
    analyze(&program, &|_| false)
        .funcs
        .iter()
        .map(|f| f.name.clone())
        .collect()
}

fn refusal(source: &str, name: &str) -> String {
    let program = parse(source);
    let analysis = analyze(&program, &|_| false);
    analysis
        .refusals
        .iter()
        .find(|r| r.name == name)
        .map(|r| r.reason.clone())
        .unwrap_or_else(|| panic!("`{name}` was not refused: {:?}", analysis.refusals))
}

#[test]
fn a_typed_numeric_function_qualifies() {
    let src = "def fib(n: Int) -> Int\n  return n if n < 2\n\n  fib(n - 1) + fib(n - 2)\nend\n";
    assert_eq!(accepted(src), vec!["fib"]);
}

#[test]
fn an_untyped_function_is_not_even_a_candidate() {
    let program = parse("def double(n)\n  n * 2\nend\n");
    let analysis = analyze(&program, &|_| false);
    assert!(analysis.funcs.is_empty());
    assert!(analysis.refusals.is_empty(), "{:?}", analysis.refusals);
}

#[test]
fn refusals_say_why() {
    assert_eq!(
        refusal("def f(n: Int) -> Int\n  print(n)\n  n\nend\n", "f"),
        "calls `print` (line 2)"
    );
    assert_eq!(
        refusal("def f(n: Int) -> Int\n  \"#{n}\".length\nend\n", "f"),
        "uses a string (line 2)"
    );
    assert_eq!(
        refusal("def f(n: Int) -> String\n  \"x\"\nend\n", "f"),
        "returns String, not Int, Float, Bool or an array of one"
    );
    assert_eq!(
        refusal("def f(n: Int) -> Int\n  n * 1.5\nend\n", "f"),
        "its last expression is a Float where Int is declared"
    );
    assert_eq!(
        refusal("def f(n: Int) -> Int\n  x = 1\n  x = 2.5\n  n\nend\n", "f"),
        "`x` holds an Int and is assigned a Float (line 3)"
    );
    assert_eq!(
        refusal("def f(n: Int = 1) -> Int\n  n\nend\n", "f"),
        "parameter `n` has a default value"
    );
}

#[test]
fn assigning_a_global_name_is_refused() {
    // The engines would write the global, not a local.
    let src = "total = 0\ndef f(n: Int) -> Int\n  total = n\n  total\nend\n";
    assert_eq!(
        refusal(src, "f"),
        "assigns `total`, which names a global (line 3)"
    );
}

#[test]
fn a_builtins_name_is_a_local_like_another() {
    let program = parse("def f(n: Int) -> Int\n  column = n\n  column\nend\n");
    let analysis = analyze(&program, &|name| name == "column");
    assert_eq!(analysis.funcs.len(), 1, "{:?}", analysis.refusals);
    // But for the ones the compiler reads as control flow.
    let next = "def f(n: Int) -> Int\n  next = n\n  n\nend\n";
    assert_eq!(
        refusal(next, "f"),
        "assigns `next`, which names a global (line 2)"
    );
}

#[test]
fn loops_arrays_and_blocks_qualify() {
    let src =
        "def f(xs: Int[], n: Int) -> Int\n  t = 0\n  for i in 0...n\n    next if i == 2\n\n    \
               t += xs[i]\n  end\n  xs.each { |x| t += x }\n  \
               t += 1 if xs.any? { |x| x > n }\n  xs[0] = t\nend\n";
    assert_eq!(accepted(src), vec!["f"]);
}

#[test]
fn methods_of_a_plain_class_qualify() {
    let class = |head: &str, extra: &str| {
        format!(
            "{head}\n  n: Int = 0\n{extra}  def up(by: Int) -> Int\n    @n += by\n    @n\n  end\n  \
             def twice(by: Int) -> Int\n    @up(by) + this.up(by)\n  end\nend\n"
        )
    };
    assert_eq!(accepted(&class("class C", "")), vec!["C#up", "C#twice"]);
    // Its fields and methods are not all in sight.
    assert!(accepted(&class("class C < Base", "")).is_empty());
    assert!(accepted(&class("class C", "  include Loud\n")).is_empty());
    // Two classes of one name are one class, reopened.
    let twice = class("class C", "") + &class("class C", "");
    assert!(accepted(&twice).is_empty());
    // What `@up` calls has to be known.
    let shadowed = class("class C", "  def up(by: Int) -> Int\n    by\n  end\n");
    assert_eq!(refusal(&shadowed, "C#up"), "defined more than once");
    assert_eq!(refusal(&shadowed, "C#twice"), "calls `@up` (line 11)");
}

#[test]
fn typed_statics_qualify_in_any_class() {
    let class = |head: &str| {
        format!(
            "{head}\n  static def half(n: Int) -> Int\n    n / 2\n  end\n  \
             static def both(n: Int) -> Int\n    P.half(n) + @half(n) + half(n)\n  end\nend\n\
             def out(n: Int) -> Int\n  P.half(n)\nend\n"
        )
    };
    for head in ["class P", "class P < Base", "module P", "abstract class P"] {
        assert_eq!(
            accepted(&class(head)),
            ["P.half", "P.both", "out"],
            "{head}"
        );
    }
    // Two classes of one name are one class, reopened.
    assert!(accepted(&(class("class P") + "class P\nend\n")).is_empty());
}

#[test]
fn what_a_static_cannot_do() {
    let class = |body: &str| {
        format!(
            "class P\n  static rate: Int = 3\n  static def f(n: Int) -> Int\n    {body}\n  end\n  \
             def own(n: Int) -> Int\n    n\n  end\n  static def loud(n: Int)\n    n\n  end\nend\n"
        )
    };
    for (body, reason) in [
        ("n * @rate", "uses `@rate` in a static method (line 4)"),
        ("@own(n)", "calls `@own` (line 4)"),
        ("P.loud(n)", "calls the method `loud` (line 4)"),
        ("Q.f(n)", "calls the method `f` (line 4)"),
    ] {
        assert_eq!(refusal(&class(body), "P.f"), reason, "{body}");
    }
    // A private static is its class's own business.
    let private =
        "class P\n  static def open(n: Int) -> Int\n    P.hidden(n)\n  end\n  private\n  \
                   static def hidden(n: Int) -> Int\n    n\n  end\nend\n\
                   def out(n: Int) -> Int\n  P.hidden(n)\nend\n";
    assert_eq!(accepted(private), ["P.open", "P.hidden"]);
}

/// In an application, the file finds the globals of the files loaded before
/// it, and a bare assignment to one of those is made to it.
#[test]
fn a_file_of_an_application_does_not_assign_the_globals_it_finds() {
    let names = |source: &str| {
        let program = parse(source);
        let set = analyze_and_compile_app_file(&program, &|name| {
            matches!(name, "loaded_before" | "column" | "helper")
        });
        set.map_or(0, |set| set.len())
    };
    let assigns = |name: &str| format!("def f(n: Int) -> Int\n  {name} = n\n  {name}\nend\n");
    assert_eq!(names(&assigns("total")), 1);
    assert_eq!(names(&assigns("loaded_before")), 0);
    // A builtin's name is a local there too.
    assert_eq!(names(&assigns("column")), 1);
    // `helper(n)` is the global, not the static beside it.
    let implicit = |name: &str| {
        format!(
            "class P\n  static def {name}(n: Int) -> Int\n    n\n  end\n  \
             static def g(n: Int) -> Int\n    {name}(n)\n  end\nend\n"
        )
    };
    assert_eq!(names(&implicit("beside")), 2);
    assert_eq!(names(&implicit("helper")), 1);
}

#[test]
fn what_a_kernel_cannot_do_with_an_array_or_a_block() {
    let body = |line: &str| format!("def f(xs: Int[], n: Int) -> Int\n  {line}\n  n\nend\n");
    for (line, reason) in [
        ("xs.push(n)", "calls the method `push` (line 2)"),
        ("ys = [n]", "uses an array (line 2)"),
        ("xs[1.5]", "indexes an array with a Float (line 2)"),
        ("xs[0] = 1.5", "stores a Float in an array of Int (line 2)"),
        ("xs.index_of(1.5)", "looks for a Float in an Int[] (line 2)"),
        (
            "xs.each { |x| return x }",
            "`return` inside a block (line 2)",
        ),
        (
            "xs.any? { |x| break if x == n }",
            "a block that does not end with an expression (line 2)",
        ),
        ("n.times { |a, b| a }", "a block with 2 parameters (line 2)"),
        ("next if n == 2", "`next` outside a loop (line 2)"),
        // `next` with a value, which a block hands to what calls it.
        ("for x in xs { next 1 if x == n }", "calls `next` (line 2)"),
        ("xs.any? { |x| next x > n }", "calls `next` (line 2)"),
        // The bytecode evaluates the index twice: whatever it does counts twice.
        (
            "xs[f(xs, n)] += 1",
            "updates a cell whose index has an effect (line 2)",
        ),
        (
            "xs[n -= 1] += 1",
            "updates a cell whose index has an effect (line 2)",
        ),
    ] {
        assert_eq!(refusal(&body(line), "f"), reason, "{line}");
    }
}

#[test]
fn a_variable_set_inside_a_branch_is_not_read_after_it() {
    // The tree-walker scopes `y` to the `if`; the VM does not. Refused so
    // neither reading matters.
    let src = "def f(n: Int) -> Int\n  if n > 0\n    y = 1\n  end\n  y\nend\n";
    assert_eq!(
        refusal(src, "f"),
        "reads `y`, which is not a local (line 5)"
    );
    let postfix = "def f(n: Int) -> Int\n  y = 1 if n > 0\n  y\nend\n";
    assert_eq!(
        refusal(postfix, "f"),
        "reads `y`, which is not a local (line 3)"
    );
}

#[test]
fn calling_a_refused_function_refuses_the_caller() {
    let src = "def noisy(n: Int) -> Int\n  print(n)\n  n\nend\n\
               def quiet(n: Int) -> Int\n  noisy(n) + 1\nend\n";
    assert!(accepted(src).is_empty());
    assert_eq!(refusal(src, "quiet"), "calls `noisy` (line 6)");
}

#[test]
fn a_name_bound_twice_is_not_a_kernel() {
    let twice = "def f(n: Int) -> Int\n  n\nend\ndef f(n: Int) -> Int\n  n + 1\nend\n";
    assert_eq!(refusal(twice, "f"), "defined more than once");
    let rebound = "def f(n: Int) -> Int\n  n\nend\nf = 3\n";
    assert_eq!(
        refusal(rebound, "f"),
        "the name is also bound by something other than this def"
    );
}

// ---- running kernels -------------------------------------------------------

/// Compile `program`'s kernels once and look each of `names` up in them.
fn kernels(program: &Program, names: &[&str]) -> (KernelSet, Vec<KernelRef>) {
    let set = analyze_and_compile(program, &|_| false).expect("kernels compile");
    let refs = names
        .iter()
        .map(|name| {
            let decl = program
                .statements
                .iter()
                .find_map(|s| match &s.kind {
                    crate::ast::StmtKind::Function(d) if d.name == *name => Some(&**d),
                    _ => None,
                })
                .expect("declaration");
            set.for_decl(decl).expect("a kernel for the declaration")
        })
        .collect();
    (set, refs)
}

/// Global functions only, each holding the kernel `0` names.
struct Functions<F: Fn(&str) -> Option<KernelId>>(F);

impl<F: Fn(&str) -> Option<KernelId>> Bindings for Functions<F> {
    fn function(&self, name: &str) -> Option<KernelId> {
        (self.0)(name)
    }
    fn static_method(&self, _class: &str, _name: &str) -> Option<KernelId> {
        None
    }
    fn is_global(&self, name: &str) -> bool {
        (self.0)(name).is_some()
    }
}

fn call(k: &KernelRef, args: &[Value]) -> Option<Value> {
    let id = k.id();
    let name = k.name().to_string();
    k.try_call(args, 0, &Functions(|n: &str| (n == name).then_some(id)))
}

#[test]
fn mixed_comparisons_break_rounded_ties_in_both_directions() {
    let program = parse(
        "def less(n: Int, f: Float) -> Bool\n  n < f\nend\n\
         def greater(n: Int, f: Float) -> Bool\n  f < n\nend\n\
         def equal(n: Int, f: Float) -> Bool\n  n == f\nend\n",
    );
    let (_set, k) = kernels(&program, &["less", "greater", "equal"]);
    for n in [
        i64::MIN,
        i64::MIN + 1,
        -(1_i64 << 53) - 1,
        0,
        (1 << 53) + 1,
        i64::MAX,
    ] {
        for f in [n as f64, -0.5, 0.5, f64::NAN, f64::INFINITY] {
            let args = [Value::Int(n), Value::Float(f)];
            let order = crate::interpreter::value::compare_int_float(n, f);
            use std::cmp::Ordering::*;
            for (kernel, expected) in k.iter().zip([Less, Greater, Equal]) {
                assert_eq!(
                    call(kernel, &args),
                    Some(Value::Bool(order == Some(expected))),
                    "{n} vs {f}"
                );
            }
        }
    }
}

#[test]
fn overflow_and_division_decline() {
    let program = parse(
        "def mul(a: Int, b: Int) -> Int\n  a * b\nend\n\
         def quo(a: Int, b: Int) -> Int\n  a / b\nend\n\
         def rem(a: Int, b: Int) -> Int\n  a % b\nend\n\
         def neg(a: Int) -> Int\n  -a\nend\n\
         def fquo(a: Float, b: Float) -> Float\n  a / b\nend\n\
         def frem(a: Float, b: Float) -> Float\n  a % b\nend\n",
    );
    let (_set, k) = kernels(&program, &["mul", "quo", "rem", "neg", "fquo", "frem"]);
    let [mul, quo, rem, neg, fquo, frem] = &k[..] else {
        unreachable!()
    };
    let int = Value::Int;
    assert_eq!(call(mul, &[int(6), int(7)]), Some(int(42)));
    assert_eq!(call(mul, &[int(i64::MAX), int(2)]), None);
    assert_eq!(call(quo, &[int(-7), int(2)]), Some(int(-3)));
    assert_eq!(call(quo, &[int(1), int(0)]), None);
    assert_eq!(call(quo, &[int(i64::MIN), int(-1)]), None);
    assert_eq!(call(rem, &[int(-7), int(2)]), Some(int(-1)));
    assert_eq!(call(rem, &[int(i64::MIN), int(-1)]), None);
    assert_eq!(call(neg, &[int(i64::MIN)]), None);
    assert_eq!(call(neg, &[int(5)]), Some(int(-5)));
    assert_eq!(call(fquo, &[Value::Float(1.0), Value::Float(0.0)]), None);
    assert_eq!(call(fquo, &[Value::Float(1.0), Value::Float(-0.0)]), None);
    match call(frem, &[Value::Float(1.0), Value::Float(0.0)]) {
        Some(Value::Float(f)) => assert!(f.is_nan()),
        other => panic!("Float % 0.0 is NaN, not {other:?}"),
    }
    // Wrong argument types decline rather than misread the bits.
    assert_eq!(call(mul, &[Value::Float(2.0), int(3)]), None);
    assert_eq!(call(mul, &[int(3)]), None);
}

#[test]
fn the_depth_limit_declines() {
    let program = parse("def down(n: Int) -> Int\n  return 0 if n == 0\n\n  down(n - 1)\nend\n");
    let (_set, k) = kernels(&program, &["down"]);
    let down = &k[0];
    let limit = crate::interpreter::executor::MAX_CALL_DEPTH as i64;
    assert_eq!(call(down, &[Value::Int(limit - 1)]), Some(Value::Int(0)));
    assert_eq!(call(down, &[Value::Int(limit)]), None);
}

#[test]
fn a_callee_that_is_not_bound_declines() {
    let program = parse(
        "def outer(n: Int) -> Int\n  inner(n) + 1\nend\ndef inner(n: Int) -> Int\n  n * 2\nend\n",
    );
    let (_set, k) = kernels(&program, &["outer", "inner"]);
    let (outer, inner) = (&k[0], &k[1]);
    let (outer_id, inner_id) = (outer.id(), inner.id());
    let all = |n: &str| match n {
        "outer" => Some(outer_id),
        "inner" => Some(inner_id),
        _ => None,
    };
    assert_eq!(
        outer.try_call(&[Value::Int(4)], 0, &Functions(all)),
        Some(Value::Int(9))
    );
    let only_outer = |n: &str| (n == "outer").then_some(outer_id);
    assert_eq!(
        outer.try_call(&[Value::Int(4)], 0, &Functions(only_outer)),
        None
    );
}

// ---- differential fuzz -----------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Gen {
    Int,
    Float,
    Bool,
}

struct Fuzz {
    rng: StdRng,
    /// Generating the helper `h(a, b)`: no Float parameters to read, no calls.
    in_helper: bool,
}

impl Fuzz {
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.rng.gen_range(0..items.len())]
    }

    fn expr(&mut self, ty: Gen, depth: u32) -> String {
        let leaf = depth == 0 || self.rng.gen_bool(0.25);
        match ty {
            Gen::Int if leaf => self
                .pick(&["a", "b", "0", "1", "2", "7", "-3", "9223372036854775807"])
                .to_string(),
            Gen::Float if leaf && self.in_helper => {
                self.pick(&["0.0", "1.5", "-2.25", "1000000.5"]).to_string()
            }
            Gen::Float if leaf => self
                .pick(&["x", "y", "0.0", "1.5", "-2.25", "1000000.5"])
                .to_string(),
            Gen::Bool if leaf => self.pick(&["true", "false"]).to_string(),
            // A call to the helper, which the kernel inlines.
            Gen::Int if !self.in_helper && self.rng.gen_bool(0.2) => format!(
                "h({}, {})",
                self.expr(Gen::Int, depth - 1),
                self.expr(Gen::Int, depth - 1)
            ),
            Gen::Int => match self.rng.gen_range(0..5) {
                0 | 1 => {
                    let op = self.pick(&["+", "-", "*", "/", "%"]);
                    format!(
                        "({} {op} {})",
                        self.expr(Gen::Int, depth - 1),
                        self.expr(Gen::Int, depth - 1)
                    )
                }
                2 => format!("(-({}))", self.expr(Gen::Int, depth - 1)),
                3 => format!(
                    "({} ? {} : {})",
                    self.expr(Gen::Bool, depth - 1),
                    self.expr(Gen::Int, depth - 1),
                    self.expr(Gen::Int, depth - 1)
                ),
                _ => {
                    let op = self.pick(&["&&", "||"]);
                    format!(
                        "({} {op} {})",
                        self.expr(Gen::Int, depth - 1),
                        self.expr(Gen::Int, depth - 1)
                    )
                }
            },
            Gen::Float => match self.rng.gen_range(0..4) {
                0 => {
                    let op = self.pick(&["+", "-", "*", "/", "%"]);
                    format!(
                        "({} {op} {})",
                        self.expr(Gen::Float, depth - 1),
                        self.expr(Gen::Float, depth - 1)
                    )
                }
                1 => {
                    let op = self.pick(&["+", "-", "*", "/", "%"]);
                    format!(
                        "({} {op} {})",
                        self.expr(Gen::Int, depth - 1),
                        self.expr(Gen::Float, depth - 1)
                    )
                }
                2 => {
                    let op = self.pick(&["+", "-", "*", "/", "%"]);
                    format!(
                        "({} {op} {})",
                        self.expr(Gen::Float, depth - 1),
                        self.expr(Gen::Int, depth - 1)
                    )
                }
                _ => format!("(-({}))", self.expr(Gen::Float, depth - 1)),
            },
            Gen::Bool => match self.rng.gen_range(0..4) {
                0 => {
                    let op = self.pick(&["<", "<=", ">", ">=", "==", "!="]);
                    let (l, r) = (self.numeric(depth - 1), self.numeric(depth - 1));
                    format!("({l} {op} {r})")
                }
                1 => {
                    let operand = match self.rng.gen_range(0..3) {
                        0 => self.expr(Gen::Int, depth - 1),
                        1 => self.expr(Gen::Float, depth - 1),
                        _ => self.expr(Gen::Bool, depth - 1),
                    };
                    format!("(!({operand}))")
                }
                2 => {
                    let op = self.pick(&["&&", "||", "==", "!="]);
                    format!(
                        "({} {op} {})",
                        self.expr(Gen::Bool, depth - 1),
                        self.expr(Gen::Bool, depth - 1)
                    )
                }
                _ => format!(
                    "({} ? {} : {})",
                    self.expr(Gen::Bool, depth - 1),
                    self.expr(Gen::Bool, depth - 1),
                    self.expr(Gen::Bool, depth - 1)
                ),
            },
        }
    }

    fn numeric(&mut self, depth: u32) -> String {
        if self.rng.gen_bool(0.5) {
            self.expr(Gen::Int, depth)
        } else {
            self.expr(Gen::Float, depth)
        }
    }
}

/// Same value, and for a Float the same bits — `-0.0` prints differently from
/// `0.0` — except that any NaN matches any NaN (the payload is not
/// observable from Soli).
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => {
            (x.is_nan() && y.is_nan()) || x.to_bits() == y.to_bits()
        }
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        _ => false,
    }
}

#[test]
fn generated_code_agrees_with_the_bytecode() {
    let ints = [0, 1, -1, 2, -7, 3, i64::MAX, i64::MIN, 1 << 32];
    let floats = [0.0, -0.0, 1.5, -2.5, f64::NAN, f64::INFINITY, 1e300];
    let mut fuzz = Fuzz {
        rng: StdRng::seed_from_u64(0x5011_c0de),
        in_helper: false,
    };
    let mut compared = 0usize;
    let mut declined_on_success = 0usize;
    let mut compiled_with_calls = 0usize;

    for case in 0..400 {
        let ret = match case % 3 {
            0 => Gen::Int,
            1 => Gen::Float,
            _ => Gen::Bool,
        };
        fuzz.in_helper = true;
        let helper = fuzz.expr(Gen::Int, 3);
        fuzz.in_helper = false;
        let body = fuzz.expr(ret, 4);
        let ret_name = match ret {
            Gen::Int => "Int",
            Gen::Float => "Float",
            Gen::Bool => "Bool",
        };
        let source = format!(
            "def h(a: Int, b: Int) -> Int\n  {helper}\nend\n\
             def k(a: Int, b: Int, x: Float, y: Float) -> {ret_name}\n  {body}\nend\n"
        );
        let program = parse(&source);
        let Some(set) = analyze_and_compile(&program, &|_| false) else {
            // `&&`/`||` over mixed types, say: not a kernel, nothing to compare.
            continue;
        };
        let decl_of = |i: usize| match &program.statements[i].kind {
            crate::ast::StmtKind::Function(decl) => decl,
            _ => unreachable!(),
        };
        let Some(k) = set.for_decl(decl_of(1)) else {
            // `k` refused (it calls `h`, and `h` mixes types under `&&`).
            continue;
        };
        if body.contains("h(") {
            compiled_with_calls += 1;
        }
        let h_id = set.for_decl(decl_of(0)).map(|h| h.id());
        let k_id = k.id();
        let bound = |name: &str| match name {
            "k" => Some(k_id),
            "h" => h_id,
            _ => None,
        };

        // The reference is the same program as plain bytecode: no kernel.
        let module = crate::vm::Compiler::compile(&program).expect("compile");
        let mut vm = crate::vm::Vm::new();
        vm.execute(&module.main).expect("define k");
        let func = vm.globals.get("k").cloned().expect("k is defined");

        for i in 0..24 {
            let a = ints[(case + i) % ints.len()];
            let b = ints[(case * 7 + i * 3) % ints.len()];
            let x = floats[(case + i * 5) % floats.len()];
            let y = floats[(case * 3 + i) % floats.len()];
            let args = vec![
                Value::Int(a),
                Value::Int(b),
                Value::Float(x),
                Value::Float(y),
            ];
            let reference = vm.call_value_direct(func.clone(), &args, crate::span::Span::default());
            if reference.is_err() {
                // A call that raised leaves the VM mid-frame: start afresh.
                vm = crate::vm::Vm::new();
                vm.execute(&module.main).expect("define k");
            }
            let native = k.try_call(&args, 0, &Functions(bound));
            match (&reference, &native) {
                (Ok(want), Some(got)) => assert!(
                    same_value(want, got),
                    "{source}\nwith a={a} b={b} x={x} y={y}: bytecode {want:?}, kernel {got:?}"
                ),
                (Ok(want), None) => {
                    declined_on_success += 1;
                    if declined_on_success <= 5 {
                        eprintln!("declined, bytecode gave {want:?}: a={a} b={b} x={x} y={y}\n{source}");
                    }
                }
                (Err(_), None) => {}
                (Err(e), Some(got)) => panic!(
                    "{source}\nwith a={a} b={b} x={x} y={y}: bytecode raised `{e}`, kernel returned {got:?}"
                ),
            }
            compared += 1;
        }
    }
    assert!(compared > 4000, "only {compared} comparisons ran");
    // Calls to `h` are inlined into `k`: enough of them must have run.
    assert!(
        compiled_with_calls > 60,
        "only {compiled_with_calls} compiled programs called the helper"
    );
    // A pure expression body only declines on an error, so a decline next to
    // a successful reference means the kernel gave up where it need not have.
    assert_eq!(
        declined_on_success, 0,
        "kernels declined calls the tree-walker completed"
    );
}

// ---- differential fuzz of statements ---------------------------------------

/// Programs that loop, and that read and write arrays and fields.
struct StatementFuzz {
    rng: StdRng,
    /// Loop variables in scope.
    loops: Vec<String>,
    named: usize,
}

impl StatementFuzz {
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.rng.gen_range(0..items.len())]
    }

    fn int(&mut self, depth: u32) -> String {
        if depth == 0 || self.rng.gen_bool(0.3) {
            if !self.loops.is_empty() && self.rng.gen_bool(0.5) {
                let i = self.rng.gen_range(0..self.loops.len());
                return self.loops[i].clone();
            }
            return self
                .pick(&["a", "b", "0", "1", "2", "5", "-3", "$t", "$xs.length"])
                .to_string();
        }
        match self.rng.gen_range(0..8) {
            0..=2 => {
                let op = self.pick(&["+", "-", "*", "/", "%"]);
                format!("({} {op} {})", self.int(depth - 1), self.int(depth - 1))
            }
            3 | 4 => format!("$xs[{}]", self.index(depth - 1)),
            5 => format!("$xs.index_of({})", self.int(depth - 1)),
            6 => format!("$call({}, {})", self.int(depth - 1), self.int(depth - 1)),
            _ => format!(
                "({} ? {} : {})",
                self.bool(depth - 1),
                self.int(depth - 1),
                self.int(depth - 1)
            ),
        }
    }

    /// Mostly inside an array of six, from either end.
    fn index(&mut self, depth: u32) -> String {
        let i = self.int(depth);
        if self.rng.gen_bool(0.97) {
            format!("({i}) % 6")
        } else {
            i
        }
    }

    fn float(&mut self, depth: u32) -> String {
        match self.rng.gen_range(0..4) {
            0 => self.pick(&["0.5", "-1.25", "3.0"]).to_string(),
            1 if depth > 0 => {
                let op = self.pick(&["+", "-", "*", "/"]);
                format!("({} {op} {})", self.float(depth - 1), self.int(depth - 1))
            }
            _ => format!("$fs[{}]", self.index(0)),
        }
    }

    fn bool(&mut self, depth: u32) -> String {
        if depth == 0 {
            return self.pick(&["true", "a > b", "$t % 2 == 0"]).to_string();
        }
        match self.rng.gen_range(0..6) {
            0 | 1 => {
                let op = self.pick(&["==", "!=", "<", "<=", ">", ">="]);
                format!("{} {op} {}", self.int(depth - 1), self.int(depth - 1))
            }
            2 => format!("$bs[{}]", self.index(depth - 1)),
            3 => format!("$xs.includes?({})", self.int(depth - 1)),
            4 => {
                let name = self.name();
                let over = match self.rng.gen_range(0..2) {
                    0 => "$xs".to_string(),
                    _ => format!("(0..({}) % 5)", self.int(0)),
                };
                let which = self.pick(&["any?", "all?"]);
                self.loops.push(name.clone());
                let cond = self.bool(depth - 1);
                self.loops.pop();
                format!("{over}.{which} {{ |{name}| {cond} }}")
            }
            _ => {
                let op = self.pick(&["&&", "||"]);
                format!(
                    "({} {op} !({}))",
                    self.bool(depth - 1),
                    self.bool(depth - 1)
                )
            }
        }
    }

    fn name(&mut self) -> String {
        self.named += 1;
        format!("v{}", self.named)
    }

    fn block(&mut self, depth: u32, indent: usize, out: &mut String) {
        for _ in 0..self.rng.gen_range(1..4) {
            self.stmt(depth, indent, out);
        }
    }

    fn stmt(&mut self, depth: u32, indent: usize, out: &mut String) {
        let pad = "  ".repeat(indent);
        let choice = self.rng.gen_range(0..if depth == 0 { 7 } else { 12 });
        let line = match choice {
            0 => format!("$t = {}", self.int(2)),
            1 => {
                let op = self.pick(&["+=", "-=", "%="]);
                format!("$t {op} {}", self.int(2))
            }
            2 => format!("$xs[{}] = {}", self.index(1), self.int(2)),
            3 => {
                let op = self.pick(&["+=", "-=", "*="]);
                format!("$xs[{}] {op} {}", self.index(1), self.int(2))
            }
            4 => format!("$bs[{}] = {}", self.index(1), self.bool(1)),
            5 => {
                let op = self.pick(&["=", "+=", "*="]);
                format!("$fs[{}] {op} {}", self.index(1), self.float(1))
            }
            6 if !self.loops.is_empty() => {
                let word = self.pick(&["next", "break"]);
                format!("{word} if ({})", self.bool(1))
            }
            7 | 8 => {
                out.push_str(&format!("{pad}if {}\n", self.bool(2)));
                self.block(depth - 1, indent + 1, out);
                if self.rng.gen_bool(0.5) {
                    out.push_str(&format!("{pad}else\n"));
                    self.block(depth - 1, indent + 1, out);
                }
                "end".to_string()
            }
            9..=11 => {
                let name = self.name();
                let place = self.name();
                let (from, to) = (self.int(0), self.int(0));
                let (head, names) = match self.rng.gen_range(0..6) {
                    0 => (format!("for {name} in ({from}) % 3..({to}) % 5"), 1),
                    1 => (format!("for {name} in 0...({to}) % 7"), 1),
                    2 => (format!("for {name}, {place} in $xs"), 2),
                    3 => (format!("$xs.each do |{name}|"), 1),
                    4 => (format!("$xs.each_with_index do |{name}, {place}|"), 2),
                    _ => (format!("(0...({to}) % 4).each do |{name}|"), 1),
                };
                out.push_str(&format!("{pad}{head}\n"));
                self.loops.push(name);
                if names == 2 {
                    self.loops.push(place);
                }
                self.block(depth - 1, indent + 1, out);
                self.loops.truncate(self.loops.len() - names);
                "end".to_string()
            }
            _ => format!("$t += {}", self.int(1)),
        };
        out.push_str(&format!("{pad}{line}\n"));
    }
}

fn array(cells: impl IntoIterator<Item = Value>) -> Value {
    Value::Array(std::rc::Rc::new(std::cell::RefCell::new(
        cells.into_iter().collect(),
    )))
}

fn cells_of(value: &Value) -> Vec<Value> {
    value
        .cells()
        .map(|cells| cells.borrow().clone())
        .unwrap_or_default()
}

fn same_arrays(left: &[Value], right: &[Value]) -> bool {
    left.iter().zip(right).all(|(left, right)| {
        let (left, right) = (cells_of(left), cells_of(right));
        left.len() == right.len() && left.iter().zip(&right).all(|(a, b)| same_value(a, b))
    })
}

/// The same body as a function and as a method, run by a VM with kernels and
/// by one without: same value or same error, and the same arrays after it.
#[test]
fn loops_and_arrays_agree_with_the_bytecode() {
    let mut fuzz = StatementFuzz {
        rng: StdRng::seed_from_u64(0x00a8_8a15),
        loops: Vec::new(),
        named: 0,
    };
    let (mut functions, mut methods, mut finished, mut raised) = (0, 0, 0, 0);
    for case in 0..500i64 {
        let mut body = String::new();
        fuzz.block(3, 2, &mut body);
        let spell = |t: &str, own: &str, call: &str| {
            body.replace("$call", call)
                .replace("$t", t)
                .replace("$xs", &format!("{own}xs"))
                .replace("$fs", &format!("{own}fs"))
                .replace("$bs", &format!("{own}bs"))
        };
        let source = format!(
            "def h(a: Int, b: Int) -> Int\n  a > b ? a - b : b % 7\nend\n\
             def k(xs: Int[], fs: Float[], bs: Bool[], a: Int, b: Int) -> Int\n    t = 0\n{}    t\nend\n\
             class K\n  t: Int = 0\n  xs: Int[]\n  fs: Float[]\n  bs: Bool[]\n  \
             new(xs: Int[], fs: Float[], bs: Bool[])\n    @xs = xs\n    @fs = fs\n    @bs = bs\n  end\n  \
             def h(a: Int, b: Int) -> Int\n    @xs[0] += 1\n    a > b ? a - b : b % 7\n  end\n  \
             def run(a: Int, b: Int) -> Int\n    @t = 0\n{}    @t\n  end\nend\n\
             def m(xs, fs, bs, a, b)\n  K.new(xs, fs, bs).run(a, b)\nend\n",
            spell("t", "", "h"),
            spell("@t", "@", "@h"),
        );
        let program = parse(&source);
        // One case in two with the kernels of an application, which count
        // their turns.
        let set = if case % 2 == 0 {
            analyze_and_compile(&program, &|_| false)
        } else {
            analyze_and_compile_app_file(&program, &|_| false)
        };
        let set = set.expect("`h` always compiles");
        let mut has_kernel = [false, false];
        for stmt in &program.statements {
            match &stmt.kind {
                crate::ast::StmtKind::Function(f) if f.name == "k" => {
                    has_kernel[0] = set.for_decl(f).is_some();
                }
                crate::ast::StmtKind::Class(class) => {
                    has_kernel[1] = class
                        .methods
                        .iter()
                        .any(|m| m.name == "run" && set.for_method(m).is_some());
                }
                _ => {}
            }
        }
        functions += usize::from(has_kernel[0]);
        methods += usize::from(has_kernel[1]);
        let plain = crate::vm::Compiler::compile(&program).expect("compile");
        let native =
            crate::vm::Compiler::compile_with_kernels(&program, Some(set)).expect("compile");
        for (name, has_kernel) in ["k", "m"].into_iter().zip(has_kernel) {
            if !has_kernel {
                continue;
            }
            for (a, b) in [(case % 9 - 4, 3), (2, case % 5), (0, -1)] {
                let run = |module: &crate::vm::CompiledModule| {
                    let mut vm = crate::vm::Vm::new();
                    vm.execute(&module.main).expect("define");
                    let func = vm.globals.get(name).cloned().expect("defined");
                    let mut args = vec![
                        array([4, 0, -2, 7, 1, 2].map(Value::Int)),
                        array([0.5, -0.0, 2.0, 1e9, -3.5, 1.0].map(Value::Float)),
                        array([true, false, false, true, false, true].map(Value::Bool)),
                        Value::Int(a),
                        Value::Int(b),
                    ];
                    let result = vm.call_value_direct(func, &args, crate::span::Span::default());
                    args.truncate(3);
                    (result.map_err(|e| e.to_string()), args)
                };
                let (want, want_arrays) = run(&plain);
                let (got, got_arrays) = run(&native);
                let same = match (&want, &got) {
                    (Ok(want), Ok(got)) => same_value(want, got),
                    (Err(want), Err(got)) => want == got,
                    _ => false,
                };
                assert!(
                    same && same_arrays(&want_arrays, &got_arrays),
                    "{source}\n{name} with a={a} b={b}:\n  bytecode {want:?} {want_arrays:?}\n  \
                     kernels  {got:?} {got_arrays:?}"
                );
                match want {
                    Ok(_) => finished += 1,
                    Err(_) => raised += 1,
                }
            }
        }
    }
    eprintln!("{functions} functions, {methods} methods, {finished} finished, {raised} raised");
    assert!(
        functions > 300 && methods > 300,
        "{functions} functions, {methods} methods compiled"
    );
    assert!(
        finished > 1000 && raised > 100,
        "{finished} finished, {raised} raised"
    );
}

/// A kernel that gives up has written to the caller's arrays: it must put back
/// every cell, few or many, and an array that came in twice.
#[test]
fn a_declined_call_leaves_the_arrays_as_they_were() {
    let program = parse(
        "def f(xs: Int[], ys: Int[], turns: Int, big: Int) -> Int\n  for turn in 0...turns\n    \
         for i in 0...xs.length\n      xs[i] = turn * i\n      ys[0] += 1\n    end\n  end\n  \
         big + 1\nend\n",
    );
    let (_set, k) = kernels(&program, &["f"]);
    for len in [1, 5, 40, 1000] {
        for turns in [1, 3] {
            for shared in [false, true] {
                let cells = || (0..len).map(|i| Value::Int(i * 3));
                let xs = array(cells());
                let ys = if shared { xs.clone() } else { array(cells()) };
                let args = [xs, ys, Value::Int(turns), Value::Int(i64::MAX)];
                assert_eq!(call(&k[0], &args), None);
                let before = array(cells());
                assert!(
                    same_arrays(&args[..2], &[before.clone(), before]),
                    "{len} cells, {turns} turns, shared: {shared}"
                );
                let fine = [
                    args[0].clone(),
                    args[1].clone(),
                    Value::Int(turns),
                    Value::Int(1),
                ];
                assert_eq!(call(&k[0], &fine), Some(Value::Int(2)));
            }
        }
    }
}

/// A kernel answers without opening a frame: whoever calls the function from
/// Rust takes that value instead of running a frame that is not there.
#[test]
fn a_direct_call_takes_the_value_a_kernel_left() {
    let program = parse("def twice(n: Int) -> Int\n  n * 2\nend\n");
    let set = analyze_and_compile(&program, &|_| false).expect("a kernel");
    let module = crate::vm::Compiler::compile_with_kernels(&program, Some(set)).expect("compile");
    let mut vm = crate::vm::Vm::new();
    vm.execute(&module.main).expect("define");
    let twice = vm.globals.get("twice").cloned().expect("defined");
    let span = crate::span::Span::default();
    let several = vm.call_value_direct(twice.clone(), &[Value::Int(21)], span);
    assert_eq!(several.expect("a value"), Value::Int(42));
    let one = vm.call_value_direct_one(twice, Value::Int(4), span);
    assert_eq!(one.expect("a value"), Value::Int(8));
}

// ---- the handler budget ----------------------------------------------------

/// A VM with the kernels of `program` as an application has them, its top level
/// run. How many kernels it got, too.
fn app_vm(program: &Program) -> (crate::vm::Vm, usize) {
    let set = analyze_and_compile_app_file(program, &|_| false).expect("kernels compile");
    let count = set.len();
    let module = crate::vm::Compiler::compile_with_kernels(program, Some(set)).expect("compile");
    let mut vm = crate::vm::Vm::new();
    vm.execute(&module.main).expect("define");
    (vm, count)
}

/// Whatever keeps a kernel busy, it gives up once the budget is spent, and the
/// engine raises what it raises for the bytecode.
#[test]
fn a_kernel_stops_when_the_budget_is_spent() {
    // `helper` is too long to be inlined, so its turns are counted in a machine
    // function of its own.
    let helper = "def helper(n: Int) -> Int\n  t = 0\n  i = 0\n  while i < n\n    \
                  t = (t * 7 + i) % 1000003\n    t += 1 if t % 3 == 0\n    t += 2 if t % 5 == 0\n    \
                  t += 3 if t % 7 == 0\n    t += 4 if t % 11 == 0\n    i += 1\n  end\n  t\nend\n";
    let endless = [
        "t = 0\n  while true\n    t = (t + n) % 7\n  end\n  t",
        "t = 0\n  for i in 0...n\n    for j in 0...n\n      t = (t + i * j % 5) % 7\n    end\n  end\n  t",
        "return n if n < 2\n\n  spin(n - 1) + spin(n - 2)",
        "t = 0\n  while true\n    t = helper(3)\n  end\n  t",
        "t = 0\n  while true\n    t += 1 if (0...20).any? { |i| i > n }\n  end\n  t",
        "t = 0\n  while true\n    next if t == 0\n\n    t = 1\n  end\n  t",
    ];
    for body in endless {
        // `often` repeats it without end; no deeper than a debug build allows.
        let n = if body.contains("spin(") {
            31
        } else {
            4_000_000
        };
        let calls = if body.contains("spin(") {
            "spin(n) + spin(n) + spin(n)"
        } else {
            "spin(n)"
        };
        let program = parse(&format!(
            "{helper}def spin(n: Int) -> Int\n  {body}\nend\n\
             def often(n: Int) -> Int\n  t = 0\n  while true\n    t = ({calls}) % 7\n  end\n  t\nend\n"
        ));
        let (mut vm, count) = app_vm(&program);
        assert_eq!(count, 3, "{body}");
        let often = vm.globals.get("often").cloned().expect("defined");
        let started = std::time::Instant::now();
        let budget = crate::interpreter::deadline::enter(std::time::Duration::from_millis(30));
        let result = vm.call_value_direct(often, &[Value::Int(n)], crate::span::Span::default());
        drop(budget);
        let error = result.expect_err("the budget is spent").to_string();
        assert!(
            error.contains("SOLI_HANDLER_TIMEOUT_SECS"),
            "{body}: {error}"
        );
        let took = started.elapsed();
        assert!(took.as_secs() < 5, "{body} went on for {took:?}");
    }
}

/// Counting turns changes no answer: loops long enough to look at the clock
/// several times, in one machine function and across calls, with time left.
#[test]
fn a_kernel_that_looks_at_the_clock_goes_on() {
    let program = parse(
        "def mix(t: Int, n: Int) -> Int\n  i = 0\n  while i < n\n    t = (t * 31 + i) % 1000003\n    \
         t += 1 if t % 3 == 0\n    t += 2 if t % 5 == 0\n    t += 3 if t % 7 == 0\n    \
         t += 4 if t % 11 == 0\n    t += 5 if t % 13 == 0\n    i += 1\n  end\n  t\nend\n\
         def fib(n: Int) -> Int\n  return n if n < 2\n\n  fib(n - 1) + fib(n - 2)\nend\n\
         class S\n  static def run(xs: Int[], n: Int) -> Int\n    t = fib(16)\n    \
         for i in 0...n\n      t = mix(t, i % 50)\n      xs[i % xs.length] = t\n      \
         t += xs.index_of(t)\n    end\n    t\n  end\nend\n\
         def all(xs, n)\n  S.run(xs, n)\nend\n",
    );
    let run = |mut vm: crate::vm::Vm| {
        let all = vm.globals.get("all").cloned().expect("defined");
        let args = [array([0, 0, 0].map(Value::Int)), Value::Int(3000)];
        let answer = vm.call_value_direct(all, &args, crate::span::Span::default());
        (answer.expect("a value"), args)
    };
    let module = crate::vm::Compiler::compile(&program).expect("compile");
    let mut plain = crate::vm::Vm::new();
    plain.execute(&module.main).expect("define");
    let (want, want_args) = run(plain);
    let _budget = crate::interpreter::deadline::enter(std::time::Duration::from_secs(600));
    let (vm, count) = app_vm(&program);
    assert_eq!(count, 3);
    let (got, got_args) = run(vm);
    assert!(same_value(&want, &got), "{want:?} {got:?}");
    assert!(same_arrays(&want_args[..1], &got_args[..1]));
}
