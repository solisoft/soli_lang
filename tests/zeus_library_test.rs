//! `Zeus.load`: what crosses between Soli and a compiled library, and what a
//! mistake on either side says. The library is `tests/fixtures/zeus/demo.c`,
//! which has the ABI Zeus produces.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

use solilang::platform::test_skip;

#[path = "fixtures/zeus/http.rs"]
mod http;

type Res = Result<(), Box<dyn std::error::Error>>;

/// Compiles the fixture into `native/` of a folder. `None` without a compiler.
fn library(dir: &Path, name: &str, flags: &[&str]) -> std::io::Result<bool> {
    let native = dir.join("native");
    std::fs::create_dir_all(&native)?;
    let out = native.join(format!("lib{name}{}", std::env::consts::DLL_SUFFIX));
    let source = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/zeus/demo.c");
    match Command::new("cc")
        .args(["-shared", "-fPIC", "-o"])
        .arg(&out)
        .arg(source)
        .args(flags)
        .status()
    {
        Ok(status) => {
            assert!(status.success(), "cc refused the fixture");
            Ok(true)
        }
        Err(e) => {
            test_skip::skip("cc", &e.to_string());
            Ok(false)
        }
    }
}

/// What a script prints, then what it says on failure.
fn run(dir: &Path, script: &str) -> std::io::Result<(String, String)> {
    let file = dir.join("main.sl");
    std::fs::write(&file, script)?;
    let out = Command::new(env!("CARGO_BIN_EXE_soli"))
        .arg(&file)
        .current_dir(dir)
        .env("SOLI_HTTP_ALLOW_HOSTS", "127.0.0.1")
        .output()?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    Ok((text(&out.stdout), text(&out.stderr)))
}

#[test]
fn values_cross_both_ways() -> Res {
    let dir = tempfile::tempdir()?;
    if !library(dir.path(), "demo", &[])? {
        return Ok(());
    }
    let (out, err) = run(
        dir.path(),
        &r##"
demo = Zeus.load("demo")
print(demo.sum([1.5, 2, 3.25]), demo.sum([]))
xs = [1, 2, 3]
print(demo.scale(xs, 10))
print(xs)
print(demo.shout("zeus, élan"), demo.shout(""))
print(demo.total([1, 2, 255]), demo.total("ab"), demo.total(Bytes.from_string("ab")))
flags = [true, false]
print(demo.negate(flags, true), flags, demo.negate(flags, false), flags)
data = [9, 9]
print(demo.zero(data, 7), data)
one = [1]
print(demo.same(one, one), demo.same([1], [5]))
print(demo.answer, demo.answer())
print(Zeus.load("native/libdemo.so").answer)
"##
        .replace(".so", std::env::consts::DLL_SUFFIX),
    )?;
    assert_eq!(err, "");
    assert_eq!(
        out,
        "6.75 0\nnull\n[10, 20, 30]\nZEUS, éLAN \n258 195 195\n\
         true [false, true] false [false, true]\n7 [7, 7]\n41 5\n42 42\n42\n"
    );
    Ok(())
}

/// A string and a `Bytes` are lent as they are: the library reads the memory of
/// Soli, whatever the bytes, and they are the same after the call.
#[test]
fn bytes_are_lent() -> Res {
    let dir = tempfile::tempdir()?;
    if !library(dir.path(), "demo", &[])? {
        return Ok(());
    }
    let (out, err) = run(
        dir.path(),
        r##"
demo = Zeus.load("demo")
raw = Bytes.from_array([0, 255, 128, 10])
print(demo.total(raw), demo.total(raw), raw.to_array)
print(demo.total(Bytes.from_string("")), demo.total(""), demo.total([]))
made = demo.raw(100000)
print(made.length, demo.total(made) == made.to_array.sum, demo.total(made.slice(1, 3)))
print(demo.total(demo.raw(4)) + demo.total(Bytes.from_base64("//8=")))
begin
  demo.zero(raw, 7)
rescue e
  print(e)
end
print(raw.to_array)
"##,
    )?;
    assert_eq!(err, "");
    assert_eq!(
        out,
        "393 393 [0, 255, 128, 10]\n0 0 0\n100000 true 503\n1516\n\
         Demo.zero: it writes to `data`, so pass an array: a Bytes cannot be changed at 10:3\n\
         [0, 255, 128, 10]\n"
    );
    Ok(())
}

/// The five kinds of array that a function can return, empty ones too, and
/// numbers of 32 bits, which Soli holds in 64.
#[test]
fn a_function_returns_an_array() -> Res {
    let dir = tempfile::tempdir()?;
    if !library(dir.path(), "demo", &[])? {
        return Ok(());
    }
    let (out, err) = run(
        dir.path(),
        r##"
demo = Zeus.load("demo")
print(demo.upto(4), demo.halves(4), demo.eighths(3), demo.odd(3))
print(demo.raw(8).to_array, demo.raw(8).class, demo.total(demo.raw(3)))
print(demo.upto(0), demo.halves(0), demo.eighths(0), demo.odd(0), demo.raw(0).length)
mine = demo.upto(2)
mine.push("text")
print(mine, demo.upto(2))
many = demo.upto(700000)
print(many.length, many[0], many[699999])
xs = [1.5, 2, 0.1]
print(demo.multiply(xs, 2), demo.multiply([1], 0.1), xs)
"##,
    )?;
    assert_eq!(err, "");
    assert_eq!(
        out,
        "[0, 1, 2, 3] [0, 0.5, 1, 1.5] [0, 0.125, 0.25] [false, true, false]\n\
         [250, 251, 252, 253, 254, 255, 0, 1] Bytes 753\n\
         [] [] [] [] 0\n\
         [0, 1, text] [0, 1]\n\
         700000 0 699999\n\
         2 0.10000000149011612 [3, 4, 0.20000000298023224]\n"
    );
    Ok(())
}

/// A library gets the numbers of a `Floats` themselves: what it writes is there
/// without a copy, even when it fails, and in 32 bits they are copied.
#[test]
fn floats_are_lent_as_they_are() -> Res {
    let dir = tempfile::tempdir()?;
    if !library(dir.path(), "demo", &[])? {
        return Ok(());
    }
    let (out, err) = run(
        dir.path(),
        r##"
demo = Zeus.load("demo")
xs = Floats.new(8)
demo.nine(xs, 1, 2, 3, 4, 5, 6, 7, 8)
print(xs, xs.length, xs[0], xs[-1], demo.sum(xs))
xs[1] = 100
xs[-1] += 0.25
print(demo.sum(xs), demo.multiply(xs, 2), xs, xs.to_array.class)
print(demo.sum(Floats.new(0)), demo.sum(Floats.from_array([1, 2.5])))
many = Floats.new(700000)
print(many.fill(0.5).length, demo.sum(many))
for bad in [|| demo.scale(xs, 2), || demo.total(xs)]
  try
    bad()
  catch e
    print(e)
  end
end
"##,
    )?;
    assert_eq!(err, "");
    assert_eq!(
        out,
        "[1.5, 2.5, 3.5, 4.5, 5.5, 6.5, 7.5, 8.5] 8 1.5 8.5 40\n\
         137.75 2 [3, 200, 7, 9, 11, 13, 15, 17.5] array\n\
         0 3.5\n700000 350000\n\
         Demo.scale: `xs` must be an array of an Int, got Floats at 12:16\n\
         Demo.total: `data` must be an array of an Int from 0 to 255, got Floats at 12:38\n"
    );
    Ok(())
}

/// Large enough for whole pages of 2 MB, with a value of the wrong type at the
/// very end; and more arguments than fit on the stack.
#[test]
fn large_arrays_and_long_lists_of_arguments_cross() -> Res {
    let dir = tempfile::tempdir()?;
    if !library(dir.path(), "demo", &[])? {
        return Ok(());
    }
    let (out, err) = run(
        dir.path(),
        r##"
demo = Zeus.load("demo")
xs = []
for i in 0...700000
  xs.push(i)
end
demo.scale(xs, 3)
print(xs.length, xs[0], xs[1], xs[349999], xs[699999])
print(demo.sum(xs))
print(demo.total("a" * 5000000))
xs.push("end")
try
  demo.sum(xs)
catch e
  print("caught: #{e}")
end
out = [0, 0, 0, 0, 0, 0, 0, 0]
demo.nine(out, 1, 2, 3, 4, 5, 6, 7, 8)
print(out)
"##,
    )?;
    assert_eq!(err, "");
    assert_eq!(
        out,
        "700000 0 3 1049997 2099997\n734998950000\n485000000\n\
         caught: Demo.sum: `xs[700000]` must be a Float, got string at 13:3\n\
         [1.5, 2.5, 3.5, 4.5, 5.5, 6.5, 7.5, 8.5]\n"
    );
    Ok(())
}

#[test]
fn a_failure_in_the_library_is_an_error_in_soli() -> Res {
    let dir = tempfile::tempdir()?;
    if !library(dir.path(), "demo", &[])? {
        return Ok(());
    }
    // The array keeps its values: a call that failed changes nothing.
    let (out, err) = run(
        dir.path(),
        r##"
demo = Zeus.load("demo")
xs = [1, 2]
try
  demo.spoil(xs)
catch e
  print("caught: #{e}")
end
print(xs)
try
  demo.garbled
catch e
  print("caught: #{e}")
end
"##,
    )?;
    assert_eq!(err, "");
    assert!(
        out.contains("Demo.spoil: index 9 is out of bounds (length 2) at demo.zs:4:7"),
        "{out}"
    );
    assert!(out.contains("\n[1, 2]\n"), "{out}");
    assert!(out.contains("not valid UTF-8"), "{out}");
    Ok(())
}

/// The loop of a function calls the library straight from the fast tier, once the
/// site has found it. One site can see two libraries, a mistake has the line of
/// the call, and a double comes first.
#[test]
fn a_call_site_runs_many_times() -> Res {
    let dir = tempfile::tempdir()?;
    if !library(dir.path(), "demo", &[])? || !library(dir.path(), "other", &[])? {
        return Ok(());
    }
    let (out, err) = run(
        dir.path(),
        r##"
demo = Zeus.load("demo")
other = Zeus.load("other")

def sums(libraries, xs)
  let all = 0.0
  for i in 0...1000
    all += libraries[i % 2].sum(xs)
  end
  all
end
print(sums([demo, other], [0.5, 1]))

def told(library, all)
  let n = 0
  for xs in all
    n += library.sum(xs)
  end
  n
end
begin
  told(demo, [[1.0], [2.0], ["no"]])
rescue e
  print(e)
end

def counted(library, turns)
  let n = 0
  for i in 0...turns
    n = library.sum([1.0], i) if i > 5
    n = library.sum([1.0])
  end
  n
end
begin
  counted(demo, 10)
rescue e
  print(e)
end

def changed(library, xs)
  for i in 0...10
    library.scale(xs, 2)
  end
  xs
end
print(changed(demo, [1, 2]))

told(demo, [[1.0], 3])
"##,
    )?;
    assert_eq!(
        out,
        "1500\nDemo.sum: `xs[0]` must be a Float, got string at 17:10\n\
         Wrong number of arguments: expected 1, got 2 at 30:9\n[1024, 2048]\n"
    );
    assert!(err.contains("main.sl:17:10"), "{err}");

    // `Mock` is there in a spec only.
    std::fs::write(dir.path().join(".env.test"), "")?;
    std::fs::write(
        dir.path().join("double_spec.sl"),
        r##"
demo = Zeus.load("demo")

def answers(library)
  let all = []
  for i in 0...4
    Mock.stub_class(library, "answer", fn() { 7 }) if i == 1
    Mock.unstub_all() if i == 3
    all.push(library.answer())
  end
  all
end

describe("a library") do
  test("a double answers, until it goes") do
    assert_eq(answers(demo), [42, 7, 7, 42])
  end
end
"##,
    )?;
    let spec = Command::new(env!("CARGO_BIN_EXE_soli"))
        .args(["test", "--no-coverage", "double_spec.sl"])
        .current_dir(dir.path())
        .output()?;
    // Its status also says whether a database could be cleaned, and there may be
    // none here.
    let said = String::from_utf8_lossy(&spec.stdout);
    assert!(
        said.contains("1 file passed, 0 failed") && said.contains("1 assertions"),
        "{said}"
    );
    Ok(())
}

#[test]
fn a_wrong_argument_is_named() -> Res {
    let dir = tempfile::tempdir()?;
    if !library(dir.path(), "demo", &[])? {
        return Ok(());
    }
    for (call, wanted) in [
        (
            "demo.sum([1.0, \"b\"])",
            "`xs[1]` must be a Float, got string",
        ),
        ("demo.sum(3)", "`xs` must be an array of Float, got 3"),
        ("demo.scale([1], 2.5)", "`by` must be an Int, got float"),
        (
            "demo.total([256])",
            "`data[0]` must be an Int from 0 to 255, got 256",
        ),
        (
            "demo.total([-1])",
            "`data[0]` must be an Int from 0 to 255, got -1",
        ),
        ("demo.shout(5)", "`text` must be a String, got 5"),
        (
            "demo.zero(\"abc\", 1)",
            "it writes to `data`, so pass an array",
        ),
        (
            "demo.multiply([\"a\"], 1)",
            "`xs[0]` must be a Float, got string",
        ),
        ("demo.answer(1)", "0"),
        ("demo.sum()", "1"),
    ] {
        let script = format!("demo = Zeus.load(\"demo\")\nprint({call})\n");
        let (out, err) = run(dir.path(), &script)?;
        assert_eq!(out, "", "{call}");
        assert!(err.contains(wanted), "{call}: {err}");
    }
    Ok(())
}

/// `HTTP.get` gives a script a `Future`. A function gets the answer, whatever
/// its parameter is, and an array that it writes to is the one of the variable.
#[test]
fn a_future_is_awaited() -> Res {
    let dir = tempfile::tempdir()?;
    if !library(dir.path(), "demo", &[])? {
        return Ok(());
    }
    let site = http::serve(&[
        ("/text", "zeus"),
        (
            "/long",
            "a text that is too long to be held in the value itself",
        ),
        ("/three", "3"),
        ("/half", "0.5"),
        ("/true", "true"),
        ("/ints", "[1, 2, 255]"),
        ("/flags", "[true, false]"),
    ])?;
    let (out, err) = run(
        dir.path(),
        &r##"
demo = Zeus.load("demo")
def json(path)
  HTTP.get_json("SITE" + path)
end
text = HTTP.get("SITE/text")
print(type(text), demo.shout(text), demo.shout(text), text.length)
print(demo.shout(HTTP.get("SITE/long")))
print(demo.total(HTTP.get("SITE/text")), demo.total(json("/ints")))
print(demo.total(HTTP.get("SITE/text", {"response": "binary"})))
print(demo.upto(json("/three")), demo.sum(json("/ints")))

ints = json("/ints")
demo.scale(ints, json("/three"))
print(ints, ints.length)
twice = json("/ints")
print(demo.same(twice, twice), twice)
flags = json("/flags")
print(demo.negate(flags, json("/true")), flags)
halves = json("/ints")
print(demo.multiply(halves, json("/half")), halves)
out = [0, 0, 0, 0, 0, 0, 0, 0]
demo.nine(out, 1, 2, 3, 4, 5, 6, 7, json("/three"))
print(out)
"##
        .replace("SITE", &site),
    )?;
    assert_eq!(err, "");
    assert_eq!(
        out,
        "Future ZEUS ZEUS 4\nA TEXT THAT IS TOO LONG TO BE HELD IN THE VALUE ITSELF\n\
         455 258\n455\n[0, 1, 2] 258\n[3, 6, 765] 3\n41 [41, 2, 255]\n\
         true [false, true]\n0.5 [0.5, 1, 127.5]\n\
         [1.5, 2.5, 3.5, 4.5, 5.5, 6.5, 7.5, 3.5]\n"
    );
    Ok(())
}

/// The error of the request, as `await` raises it. An answer of another type is
/// a wrong argument, named by what it is.
#[test]
fn a_future_that_fails_says_why() -> Res {
    let dir = tempfile::tempdir()?;
    if !library(dir.path(), "demo", &[])? {
        return Ok(());
    }
    let site = http::serve(&[("/ints", "[1, 2]")])?;
    let (out, err) = run(
        dir.path(),
        &r##"
demo = Zeus.load("demo")
gone = HTTP.get("SITE/gone")
for call in [
  || await(gone),
  || demo.shout(gone),
  || demo.scale([1], gone),
  || demo.sum(HTTP.get("SITE/gone")),
  || demo.shout(HTTP.get_json("SITE/ints")),
  || demo.shout(System.run(["echo", "hi"])),
  || demo.sum([1, HTTP.get("SITE/ints")])
]
  try
    print(call())
  catch e
    print(str(e).split(" at ")[0])
  end
end
"##
        .replace("SITE", &site),
    )?;
    assert_eq!(err, "");
    assert_eq!(
        out,
        "HTTP 500 error: broken\nHTTP 500 error: broken\nHTTP 500 error: broken\n\
         HTTP 500 error: broken\n\
         Demo.shout: `text` must be a String, got array\n\
         Demo.shout: `text` must be a String, got hash\n\
         Demo.sum: `xs[1]` must be a Float, got Future\n"
    );
    Ok(())
}

#[test]
fn a_file_that_is_not_a_zeus_library_is_refused() -> Res {
    let dir = tempfile::tempdir()?;
    let (_, err) = run(dir.path(), "Zeus.load(\"gone\")\n")?;
    assert!(err.contains("zeus build native/gone.zs --lib"), "{err}");

    std::fs::create_dir_all(dir.path().join("native"))?;
    std::fs::write(dir.path().join("native/text.so"), "not a library")?;
    let (_, err) = run(dir.path(), "Zeus.load(\"native/text.so\")\n")?;
    assert!(err.contains("cannot load"), "{err}");

    if !library(dir.path(), "plain", &["-Dzeus_manifest=something_else"])? {
        return Ok(());
    }
    let (_, err) = run(dir.path(), "Zeus.load(\"plain\")\n")?;
    assert!(err.contains("not a Zeus library"), "{err}");

    library(dir.path(), "later", &["-DOTHER_ABI"])?;
    let (_, err) = run(dir.path(), "Zeus.load(\"later\")\n")?;
    assert!(err.contains("built for version 3"), "{err}");
    Ok(())
}
