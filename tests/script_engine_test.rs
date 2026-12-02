//! Which engine runs `soli script.sl`, and that the choice does not show.
//!
//! Scripts run on the VM unless they need the tree-walker. On a script that
//! works, both give the same output; on one that fails, the same error, at the
//! same line and column.

use std::path::Path;
use std::process::Command;

struct Run {
    stdout: String,
    stderr: String,
    code: Option<i32>,
}

fn soli(dir: &Path, args: &[&str], log: bool) -> Run {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_soli"));
    cmd.current_dir(dir).args(args).env_remove("SOLI_ENGINE");
    if log {
        cmd.env("SOLI_ENGINE_LOG", "1");
    } else {
        cmd.env_remove("SOLI_ENGINE_LOG");
    }
    let out = cmd.output().expect("run soli");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code(),
    }
}

fn script(source: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("s.sl"), source).expect("write");
    dir
}

#[test]
fn a_script_runs_on_the_vm_by_default() {
    let dir = script("print(1 + 1)\n");
    let run = soli(dir.path(), &["s.sl"], true);
    assert_eq!(run.stdout, "2\n");
    assert!(run.stderr.contains("engine: vm"), "{}", run.stderr);

    let tree = soli(dir.path(), &["--tree", "s.sl"], true);
    assert_eq!(tree.stdout, "2\n");
    assert!(!tree.stderr.contains("engine: vm"), "{}", tree.stderr);
}

#[test]
fn reflection_sends_a_script_to_the_tree_walker() {
    // `methods` is one of the members the VM hands back at run time; a
    // script cannot be replayed halfway, so the choice is made before it
    // starts.
    let dir = script(
        "class A\n  def hi\n    \"hi\"\n  end\nend\nnames = new A().methods rescue nil\nprint(new A().hi())\n",
    );
    let run = soli(dir.path(), &["s.sl"], true);
    assert_eq!(run.stdout, "hi\n", "{}", run.stderr);
    assert!(
        run.stderr
            .contains("engine: tree-walker — the script uses `methods`"),
        "{}",
        run.stderr
    );
}

#[test]
fn send_sends_a_script_to_the_tree_walker() {
    // The VM's `send` is not the tree-walker's (extra arguments, fields,
    // defaults, thrown values), and the VM refuses it on a class, so a script
    // calling it runs on the tree-walker, as up to 2.29.3.
    let dir = script("class A\n  def hi\n    \"hi\"\n  end\nend\nprint(new A().send(\"hi\"))\n");
    let run = soli(dir.path(), &["s.sl"], true);
    assert_eq!(run.stdout, "hi\n", "{}", run.stderr);
    assert!(
        run.stderr
            .contains("engine: tree-walker — the script uses `send`"),
        "{}",
        run.stderr
    );
}

/// A script that calls `send` gives what `--tree` gives: on the VM, `send`
/// answered a field, applied a default, kept an extra argument from being
/// dropped and let a thrown value through unwrapped, and `Klass.send` called
/// the static with full method semantics. A name the script binds in one
/// function (`def describe(subscribe)`, `def configure(send = false)`) no
/// longer keeps the builtin used elsewhere on the VM, where `subscribe` with a
/// block stopped the script halfway, after its side effects.
#[test]
fn send_and_reflection_scripts_match_the_tree_walker() {
    for source in [
        r###"class Greeter
  name: String = "bob"

  def greet(who = "world")
    "hi #{who}"
  end

  def boom()
    throw "bad thing"
  end
end

g = Greeter.new()
print(g.send("name") rescue "ERR name")
print(g.send("greet") rescue "ERR greet")
try
  g.send("boom")
catch e
  print("caught: #{e}")
end
"###,
        r###"class A
  def hi
    "hi"
  end
end
print(A.new().send("hi", 1))
"###,
        r###"class K
  static def make(n = 5)
    n * 2
  end
end
print(K.send("make"))
"###,
        r###"class Insufficient < DomainError
end
class Account
  def withdraw(n)
    throw Insufficient.new("balance too low")
  end
  static def close(n)
    throw Insufficient.new("cannot close")
  end
end
try
  Account.new().send("withdraw", 5)
catch e
  print("instance: #{type(e)}")
end
try
  Account.send("close", 5)
catch e
  print("class: #{type(e)}")
end
try
  Account.new().withdraw(5)
catch e
  print("direct: #{type(e)}")
end
"###,
        r###"class OrderPaid < DomainEvent
end

def describe(subscribe)
  "flag=#{subscribe}"
end

print(describe(true))
subscribe(OrderPaid) do |e|
  print("paid handler ran")
end
publish(OrderPaid.new())
print("done")
"###,
        r###"class P
  def hi()
    "hi"
  end

  def go()
    send("hi")
  end
end

def configure(send = false)
  send
end

print(configure())
print(P.new().go())
"###,
        r###"class P
  def hi()
    "hi"
  end

  def list()
    methods
  end
end

print(P.new().list())
"###,
    ] {
        assert_same(source);
    }
}

/// Same stdout, same stderr, same exit code on the default engine and on
/// `--tree`.
fn assert_same(source: &str) {
    let dir = script(source);
    let auto = soli(dir.path(), &["s.sl"], false);
    let tree = soli(dir.path(), &["--tree", "s.sl"], false);
    assert_eq!(auto.stdout, tree.stdout, "stdout for:\n{source}");
    assert_eq!(auto.stderr, tree.stderr, "stderr for:\n{source}");
    assert_eq!(auto.code, tree.code, "exit code for:\n{source}");
}

#[test]
fn errors_point_where_the_tree_walker_points() {
    // The column used to read 0 on the VM.
    assert_same("x = 10\nprint(x / 0)\n");
    assert_same("def f(n)\n  n * 9223372036854775807\nend\nprint(f(2))\n");
}

#[test]
fn decimal_and_array_difference_scripts_stay_on_the_vm() {
    // Decimal arithmetic, a Money amount and an array difference raised a
    // type error on the VM, which auto mode picks for these scripts: the
    // script stopped halfway with exit 70.
    let source = "price = 19.99D\ntotal = price * 3\nprint(total, total > 50, [1, 2, 3] - [2])\n\
                  print(Money.new(19.99, \"EUR\")[\"amount\"] * 3)\n";
    let dir = script(source);
    let run = soli(dir.path(), &["s.sl"], true);
    assert_eq!(run.stdout, "59.97 true [1, 3]\n59.97\n", "{}", run.stderr);
    assert!(run.stderr.contains("engine: vm"), "{}", run.stderr);
    assert_same(source);
    // A zero Decimal divisor said "Cannot divide decimal by decimal".
    assert_same("def split(total, parts)\n  total / parts\nend\nprint(split(10.00D, 0.00D))\n");
}

#[test]
fn an_invalid_decimal_literal_raises_as_on_the_tree_walker() {
    // An integer part past Decimal's range. The VM loaded a silent 0. The
    // compiler refuses it, so the tree-walker runs the script and raises
    // "Invalid decimal literal" where it is evaluated.
    let source = "x = 99999999999999999999999999999999.5D rescue \"invalid\"\nprint(x)\n";
    assert_same(source);
    let dir = script(source);
    let run = soli(dir.path(), &["s.sl"], true);
    assert_eq!(run.stdout, "invalid\n", "{}", run.stderr);
    assert!(
        run.stderr
            .contains("the VM cannot compile it (Invalid decimal literal: 9999"),
        "{}",
        run.stderr
    );
    // Text that is no number at all is a parse error.
    let dir = script("x = %n[abcD] rescue \"invalid\"\nprint(x)\n");
    let run = soli(dir.path(), &["s.sl"], true);
    assert!(run.stderr.contains("is not a number"), "{}", run.stderr);
    assert_same("price = 99999999999999999999999999999999.5D\nprint(price)\n");
}

#[test]
fn a_declared_return_type_is_checked_on_the_vm_too() {
    let source = "def f(n: Int) -> Int\n  if n > 0\n    n\n  end\nend\nprint(f(1))\nprint(f(-1))\n";
    assert_same(source);
    let dir = script(source);
    let run = soli(dir.path(), &["s.sl"], false);
    assert!(
        run.stderr
            .contains("function 'f' expected to return Int, got null at 1:1"),
        "{}",
        run.stderr
    );
}

#[test]
fn a_non_primitive_return_type_is_checked_on_the_vm_too() {
    // `-> Hash` and a class name took the allocating path; they now check
    // against the type lowered at compile time, with the same error.
    // (`assert_same` still compares the engines with the type check on: both
    // refuse statically, identically.)
    for (source, message) in [
        (
            "class Pt\nend\ndef f -> Pt\n  \"x\"\nend\nprint(f())\n",
            "function 'f' expected to return Pt, got string at 3:1",
        ),
        (
            "def f -> Hash\n  [1]\nend\nprint(f())\n",
            "function 'f' expected to return Hash, got array at 1:1",
        ),
        (
            "def f -> Function\n  return fn(x) { x }\nend\nprint(f()(7))\n",
            "",
        ),
    ] {
        assert_same(source);
        let dir = script(source);
        // The run-time check is the subject: `soli check` now refuses these
        // implicit returns before they run, so it is turned off.
        let run = soli(dir.path(), &["--no-type-check", "s.sl"], false);
        if message.is_empty() {
            assert_eq!(run.stdout, "7\n", "{}", run.stderr);
        } else {
            assert!(run.stderr.contains(message), "{}", run.stderr);
        }
    }
}

#[test]
fn the_depth_limit_reads_the_same() {
    assert_same("def down(n)\n  return 0 if n == 0\n\n  down(n - 1)\nend\nprint(down(100000))\n");
}

#[test]
fn the_native_fixtures_agree_across_engines() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/_native");
    for entry in std::fs::read_dir(&dir).expect("fixtures").flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "sl") {
            continue;
        }
        let file = path.to_string_lossy().into_owned();
        let mut args = vec![file.as_str()];
        if path.file_stem().is_some_and(|s| s == "no_type_check") {
            args.push("--no-type-check");
        }
        let auto = soli(&dir, &args, false);
        let mut tree_args = vec!["--tree"];
        tree_args.extend(&args);
        let tree = soli(&dir, &tree_args, false);
        assert_eq!(auto.stdout, tree.stdout, "{file}");
        assert_eq!(auto.stderr, tree.stderr, "{file}");
        assert_eq!(auto.code, tree.code, "{file}");
    }
}

#[test]
fn a_function_read_without_parentheses_keeps_the_tree_walker() {
    // A `def` read bare is called on both engines (#631): the VM runs it.
    let source = "def helper\n  \"called\"\nend\nx = helper\nprint(x)\n";
    assert_same(source);
    let dir = script(source);
    let run = soli(dir.path(), &["s.sl"], true);
    assert_eq!(run.stdout, "called\n");
    assert!(run.stderr.contains("engine: vm"), "{}", run.stderr);

    // A lambda kept in a variable and read bare is called by the tree-walker
    // only, so a script doing it keeps running there.
    let source = "helper = fn() { \"called\" }\nx = helper\nprint(x)\n";
    let dir = script(source);
    let run = soli(dir.path(), &["s.sl"], true);
    assert!(
        run.stderr
            .contains("engine: tree-walker — the script calls `helper` without parentheses"),
        "{}",
        run.stderr
    );
}

/// A function body longer than a 16-bit jump can span: the VM refuses to
/// compile it, and the script runs on the tree-walker, with the same output.
/// Jump and loop offsets were truncated to 16 bits, so the `if` jumped into
/// the middle of its own body (`f(false)` answered 65535, not 0) and the loop
/// back to the wrong instruction, where the VM's unchecked stack reads could
/// read past the stack.
#[test]
fn a_body_too_long_for_a_jump_runs_on_the_tree_walker() {
    let body = "    x = x + 1\n".repeat(20_000);
    let branch = format!(
        "def f(flag)\n  x = 0\n  if flag\n{body}  end\n  x\nend\nprint(f(false), f(true))\n"
    );
    let looped = format!(
        "def g(n)\n  i = 0\n  x = 0\n  while i < n\n{body}    i = i + 1\n  end\n  x\nend\nprint(g(3))\n"
    );
    for (source, expected) in [(branch, "0 20000\n"), (looped, "60000\n")] {
        let dir = script(&source);
        let run = soli(dir.path(), &["s.sl"], true);
        assert_eq!(run.stdout, expected, "{}", run.stderr);
        assert!(
            run.stderr.contains("the VM cannot compile it")
                && run.stderr.contains("too long for the VM"),
            "{}",
            run.stderr
        );
        assert_same(&source);
    }
}
