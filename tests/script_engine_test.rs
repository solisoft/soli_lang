//! `soli script.sl` on the VM gives what the tree-walker gave: the same
//! output, and on a script that fails, the same error at the same line and
//! column.
//!
//! The tree-walker is gone. What it answered is frozen in
//! `tests/fixtures/tree_oracle/`, recorded with the last binary that had it:
//! `SOLI_TREE_ORACLE=/path/to/that/soli cargo test --test script_engine_test`
//! (re)writes the files.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Run {
    stdout: String,
    stderr: String,
    code: Option<i32>,
}

fn soli(dir: &Path, args: &[&str], log: bool) -> Run {
    soli_bin(env!("CARGO_BIN_EXE_soli"), dir, args, log)
}

fn soli_bin(bin: &str, dir: &Path, args: &[&str], log: bool) -> Run {
    let mut cmd = Command::new(bin);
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

    // `--tree` names an engine that is gone: it says so, and runs on the VM.
    let tree = soli(dir.path(), &["--tree", "s.sl"], true);
    assert_eq!(tree.stdout, "2\n");
    assert!(
        tree.stderr
            .contains("the tree-walking interpreter was removed"),
        "{}",
        tree.stderr
    );
}

#[test]
fn reflection_stays_on_the_vm() {
    let dir = script(
        "class A\n  def hi\n    \"hi\"\n  end\nend\nnames = new A().methods rescue nil\nprint(new A().send(\"hi\"))\n",
    );
    let run = soli(dir.path(), &["s.sl"], true);
    assert_eq!(run.stdout, "hi\n", "{}", run.stderr);
    assert!(run.stderr.contains("engine: vm"), "{}", run.stderr);
}

/// A script that calls `send` or a reflection member gives what `--tree`
/// gives. A name the script binds in one function (`def describe(subscribe)`,
/// `def configure(send = false)`) does not change what it means in another.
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

/// Same stdout, same stderr, same exit code as the tree-walker gave.
fn assert_same(source: &str) {
    let dir = script(source);
    assert_as_the_tree_walker(source, dir.path(), &["s.sl"]);
}

/// `soli args…` in `dir` against the tree-walker's frozen answer for `key`.
fn assert_as_the_tree_walker(key: &str, dir: &Path, args: &[&str]) {
    let shown = |run: &Run| {
        format!(
            "code: {:?}\n--- stdout\n{}--- stderr\n{}",
            run.code,
            run.stdout,
            run.stderr
                .replace(&dir.to_string_lossy().into_owned(), "<dir>")
        )
    };
    let path = oracle_path(key);
    if let Ok(bin) = std::env::var("SOLI_TREE_ORACLE") {
        let mut tree_args = vec!["--tree"];
        tree_args.extend(args);
        let tree = soli_bin(&bin, dir, &tree_args, false);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("oracle dir");
        std::fs::write(&path, shown(&tree)).expect("write the oracle");
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("no tree-walker answer at {}: {e}\n{key}", path.display()));
    // A Windows checkout may turn line ends into CRLF; the answers were
    // recorded with a release build, whose recursion limit is 256 frames
    // where a debug build's is 32 (`MAX_CALL_DEPTH`).
    let want = want.replace("\r\n", "\n");
    let want = if cfg!(debug_assertions) {
        want.replace("(256 frames)", "(32 frames)")
    } else {
        want
    };
    assert_eq!(shown(&soli(dir, args, false)), want, "for:\n{key}");
}

/// FNV-1a of `key`: the oracle file's name.
fn oracle_path(key: &str) -> PathBuf {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tree_oracle")
        .join(format!("{hash:016x}.txt"))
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
    // An integer part past Decimal's range. The VM loaded a silent 0; it
    // raises "Invalid decimal literal" where it is evaluated, as the
    // tree-walker did.
    let source = "x = 99999999999999999999999999999999.5D rescue \"invalid\"\nprint(x)\n";
    assert_same(source);
    let dir = script(source);
    let run = soli(dir.path(), &["s.sl"], true);
    assert_eq!(run.stdout, "invalid\n", "{}", run.stderr);
    assert!(run.stderr.contains("engine: vm"), "{}", run.stderr);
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
    /// Written after the tree-walker was removed, so without its answer:
    /// `native_kernels_test` compares them with the bytecode.
    const WRITTEN_SINCE: [&str; 4] = ["arrays.sl", "loops.sl", "methods.sl", "statics.sl"];
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/_native");
    for entry in std::fs::read_dir(&dir).expect("fixtures").flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "sl")
            || path
                .file_name()
                .is_some_and(|name| WRITTEN_SINCE.iter().any(|since| name == *since))
        {
            continue;
        }
        let file = path.to_string_lossy().into_owned();
        let mut args = vec![file.as_str()];
        if path.file_stem().is_some_and(|s| s == "no_type_check") {
            args.push("--no-type-check");
        }
        let key = format!(
            "native fixture {}",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
        assert_as_the_tree_walker(&key, &dir, &args);
    }
}

#[test]
fn a_function_read_without_parentheses_is_called_unless_it_is_a_lambda() {
    // A `def` read bare is called on both engines (#631): the VM runs it.
    let source = "def helper\n  \"called\"\nend\nx = helper\nprint(x)\n";
    assert_same(source);
    let dir = script(source);
    let run = soli(dir.path(), &["s.sl"], true);
    assert_eq!(run.stdout, "called\n");
    assert!(run.stderr.contains("engine: vm"), "{}", run.stderr);

    // A lambda kept in a variable is a value on both: nothing to hand back.
    let source = "helper = fn() { \"called\" }\nx = helper\nprint(x())\nprint(x.class)\n";
    assert_same(source);
    let dir = script(source);
    let run = soli(dir.path(), &["s.sl"], true);
    assert_eq!(run.stdout, "called\nFunction\n");
    assert!(run.stderr.contains("engine: vm"), "{}", run.stderr);

    // A builtin of no parameter read bare runs on the VM too via `Op::AutoInvoke`
    // and agrees with the tree-walker.
    let source = "x = session_id\nprint(x)\n";
    assert_same(source);
    let dir = script(source);
    let run = soli(dir.path(), &["s.sl"], true);
    assert!(run.stderr.contains("engine: vm"), "{}", run.stderr);
}

/// A function body longer than a 16-bit jump can span is refused with a
/// clear error. Jump and loop offsets were truncated to 16 bits, so the `if`
/// jumped into the middle of its own body (`f(false)` answered 65535, not 0)
/// and the loop back to the wrong instruction, where the VM's unchecked stack
/// reads could read past the stack. (The tree-walker used to run such a
/// script; it is gone.)
#[test]
fn a_body_too_long_for_a_jump_is_refused() {
    let body = "    x = x + 1\n".repeat(20_000);
    let branch = format!(
        "def f(flag)\n  x = 0\n  if flag\n{body}  end\n  x\nend\nprint(f(false), f(true))\n"
    );
    let looped = format!(
        "def g(n)\n  i = 0\n  x = 0\n  while i < n\n{body}    i = i + 1\n  end\n  x\nend\nprint(g(3))\n"
    );
    for source in [branch, looped] {
        let dir = script(&source);
        let run = soli(dir.path(), &["s.sl"], false);
        assert_eq!(run.stdout, "", "{}", run.stderr);
        assert_eq!(run.code, Some(70), "{}", run.stderr);
        assert!(run.stderr.contains("too long for the VM"), "{}", run.stderr);
    }
}

/// A variable born in a block of the top level is the one the blocks and
/// functions written in there read and write, and no other's.
#[test]
fn a_variable_born_in_a_block_is_changed_by_the_blocks_in_it() {
    let source = r##"
if true
  each_do = []
  [1, 2].each do |i|
    each_do = each_do + [i]
  end
  print("do #{each_do.length}")
end
if true
  text = "s"
  [1, 2].each { |i| text = text + i.to_s }
  print("brace #{text}")
end
if false
  other = 0
else
  other = 1
  [1, 2].each { |i| other += i }
  print("else #{other}")
end
for x in [1, 2]
  sum = x
  bump = fn() { sum = sum + 10 }
  bump()
  print("for #{sum}")
end
n = 0
while n < 1
  n = n + 1
  seen = nil
  [7].each { |i| seen ||= i }
  print("while #{seen}")
end
try
  tried = 1
  [1].each { |i| [1].each { |j| tried = tried + j } }
  print("try #{tried}")
catch e
  print(e)
end
if true
  outer = 1
  if true
    inner = 1
    [1].each do |i|
      outer = outer + 1
      inner = inner + 1
    end
    print("inner #{inner}")
  end
  [1].each { |i| outer = outer + 1 }
  print("outer #{outer}")
end
"##;
    let dir = script(source);
    let run = soli(dir.path(), &["s.sl"], true);
    let printed: Vec<&str> = run.stdout.lines().collect();
    let expected = [
        "do 2",
        "brace s12",
        "else 4",
        "for 11",
        "for 12",
        "while 7",
        "try 2",
        "inner 2",
        "outer 3",
    ];
    assert_eq!(printed, expected, "{}", run.stderr);
}

/// Once its block is over, the name is free: a function that assigns it has a
/// local of its own, which a recursive call does not overwrite.
#[test]
fn a_variable_born_in_a_block_is_forgotten_after_it() {
    let source = r##"
if true
  depth = 100
  [1].each { |i| depth = depth + 1 }
  print(depth)
end
def walk(n)
  depth = n
  walk(n - 1) if n > 0
  depth
end
print(walk(3))
"##;
    let dir = script(source);
    let run = soli(dir.path(), &["s.sl"], true);
    let printed: Vec<&str> = run.stdout.lines().collect();
    assert_eq!(printed, ["101", "3"], "{}", run.stderr);
}
