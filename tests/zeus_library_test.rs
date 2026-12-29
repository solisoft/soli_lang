//! `Zeus.load`: what crosses between Soli and a compiled library, and what a
//! mistake on either side says. The library is `tests/fixtures/zeus/demo.c`,
//! which has the ABI Zeus produces.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

use solilang::platform::test_skip;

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
    assert!(err.contains("built for version 2"), "{err}");
    Ok(())
}
