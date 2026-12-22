//! Specs that must fail, run through `soli test`: the runner has to say so.
//!
//! A runner that passes over a problem makes every suite behind it worthless,
//! and no suite can notice. Each canary is a small application whose spec has
//! one thing wrong; the table says what `soli test` answers by default and
//! under `--strict`, and a word of the reason it must print — so a canary
//! cannot "fail" for some other cause.

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;

type TestResult = Result<(), Box<dyn Error>>;

/// What a run is expected to do.
#[derive(Clone, Copy)]
enum Expected {
    Passes,
    /// Exit code 1, with this text in the output.
    Fails(&'static str),
}
use Expected::{Fails, Passes};

struct Canary {
    name: &'static str,
    spec: &'static str,
    args: &'static [&'static str],
    default: Expected,
    strict: Expected,
}

const fn canary(
    name: &'static str,
    spec: &'static str,
    default: Expected,
    strict: Expected,
) -> Canary {
    Canary {
        name,
        spec,
        args: &[],
        default,
        strict,
    }
}

/// Write the application: no database answers at its address, and it needs
/// none.
fn write_app(root: &Path, spec: &str) -> TestResult {
    fs::create_dir_all(root.join("tests"))?;
    fs::write(
        root.join(".env.test"),
        "SOLIDB_HOST=http://127.0.0.1:1\nSOLIDB_DATABASE=canary_test\n",
    )?;
    fs::write(
        root.join("soli.toml"),
        "[package]\nname = \"canary\"\nversion = \"0.1.0\"\n",
    )?;
    fs::write(root.join("tests/canary_spec.sl"), spec)?;
    Ok(())
}

/// Give the application one controller, so the runner starts a server.
fn add_controller(root: &Path, action: &str) -> TestResult {
    fs::create_dir_all(root.join("app/controllers"))?;
    fs::create_dir_all(root.join("app/views"))?;
    fs::create_dir_all(root.join("config"))?;
    fs::write(
        root.join("config/routes.sl"),
        "get(\"/\", \"home#index\")\n",
    )?;
    fs::write(
        root.join("app/controllers/home_controller.sl"),
        format!(
            "class HomeController < Controller\n  # GET /\n  def index\n{action}\n  end\nend\n"
        ),
    )?;
    Ok(())
}

fn soli_test(root: &Path, args: &[&str]) -> Result<(i32, String), Box<dyn Error>> {
    soli_test_with(root, args, &[])
}

fn soli_test_with(
    root: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
) -> Result<(i32, String), Box<dyn Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_soli"))
        .args(["test", "tests", "--no-coverage"])
        .args(args)
        .current_dir(root)
        .env_remove("SOLI_TEST_STRICT")
        .env_remove("SOLI_REQUIRE_DB")
        .env_remove("SOLI_REQUIRE")
        .envs(envs.iter().copied())
        .env_remove("SOLI_TEST_SOLIDB_HOST")
        .output()?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok((output.status.code().unwrap_or(-1), text))
}

fn judge(
    name: &str,
    mode: &str,
    expected: Expected,
    (code, text): (i32, String),
) -> Option<String> {
    let wrong = match expected {
        Passes => code != 0,
        Fails(reason) => code != 1 || !text.contains(reason),
    };
    wrong.then(|| {
        let wanted = match expected {
            Passes => "to pass".to_string(),
            Fails(reason) => format!("to fail with {reason:?}"),
        };
        format!("{name} ({mode}): expected {wanted}, got exit {code}\n{text}")
    })
}

fn run_all(canaries: &[Canary]) -> TestResult {
    let mut wrong = Vec::new();
    for canary in canaries {
        let dir = tempfile::tempdir()?;
        write_app(dir.path(), canary.spec)?;
        for (mode, flag, expected) in [
            ("default", "--no-strict", canary.default),
            ("--strict", "--strict", canary.strict),
        ] {
            let mut args = vec![flag];
            args.extend(canary.args);
            let outcome = soli_test(dir.path(), &args)?;
            wrong.extend(judge(canary.name, mode, expected, outcome));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    Ok(())
}

const GOOD: &str = "describe(\"x\") do\n  test(\"adds\") do\n    assert_eq(1 + 1, 2)\n    expect(2).to_equal(2)\n  end\nend\n";

#[test]
fn a_sound_spec_passes_in_both_modes() -> TestResult {
    run_all(&[
        canary("sound", GOOD, Passes, Passes),
        canary(
            "assert_raises with a message",
            "describe(\"x\") do\n  test(\"t\") do\n    assert_raises(\"nope\") do\n      nope\n    end\n  end\nend\n",
            Passes,
            Passes,
        ),
        canary(
            "assert_raises over a thrown error",
            "describe(\"x\") do\n  test(\"t\") do\n    assert_raises() do\n      throw \"late\"\n    end\n  end\nend\n",
            Passes,
            Passes,
        ),
        canary(
            "a matcher expected to raise",
            "describe(\"x\") do\n  test(\"t\") do\n    assert_raises(\"Wrong number\") do\n      expect(1).to_equal(1, 2)\n    end\n  end\nend\n",
            Passes,
            Passes,
        ),
        canary(
            "an acceptance spec in feature, scenario and steps",
            "feature(\"x\", ref: \"PROJ-1\") do\n  scenario(\"s\", ref: [\"PROJ-2\"]) do\n    step(\"Given one\") do\n      assert_eq(1, 1)\n    end\n    step(\"Then two\") do\n      assert_eq(2, 2)\n    end\n  end\nend\n",
            Passes,
            Passes,
        ),
        canary(
            "one matcher per expect, kept in a variable",
            "describe(\"x\") do\n  test(\"t\") do\n    kept = expect(3)\n    expect(4).to_be_greater_than(3)\n    kept.to_equal(3)\n  end\nend\n",
            Passes,
            Passes,
        ),
    ])
}

#[test]
fn a_run_that_executes_nothing_fails_under_strict() -> TestResult {
    run_all(&[
        canary("empty file", "", Passes, Fails("declares no test")),
        canary(
            "empty describe",
            "describe(\"x\") do\nend\n",
            Passes,
            Fails("declares no test"),
        ),
        Canary {
            args: &["--filter", "zzzz"],
            ..canary(
                "filter matching nothing",
                GOOD,
                Passes,
                Fails("No test ran"),
            )
        },
        canary(
            "every test skipped",
            "describe(\"x\") do\n  test(\"t\") do\n    skip(\"later\")\n  end\nend\n",
            Passes,
            Fails("No test ran"),
        ),
    ])
}

#[test]
fn a_folder_without_a_spec_fails_under_strict() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), GOOD)?;
    fs::remove_file(dir.path().join("tests/canary_spec.sl"))?;
    let (code, text) = soli_test(dir.path(), &["--strict"])?;
    assert_eq!(code, 1, "{text}");
    let (code, text) = soli_test(dir.path(), &[])?;
    assert_eq!(code, 0, "{text}");
    Ok(())
}

#[test]
fn a_helper_file_next_to_the_specs_needs_no_test() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), GOOD)?;
    fs::write(
        dir.path().join("tests/support.sl"),
        "def twice(n)\n  n * 2\nend\n",
    )?;
    let (code, text) = soli_test(dir.path(), &["--strict"])?;
    assert_eq!(code, 0, "{text}");
    Ok(())
}

#[test]
fn an_assertion_that_checks_nothing_fails_under_strict() -> TestResult {
    run_all(&[
        canary(
            "no assertion",
            "describe(\"x\") do\n  test(\"t\") do\n    x = 1\n  end\nend\n",
            Passes,
            Fails("made no assertions"),
        ),
        canary(
            "assertion swallowed by rescue",
            "describe(\"x\") do\n  test(\"t\") do\n    assert_eq(1, 2) rescue nil\n  end\nend\n",
            Passes,
            Fails("made no assertions"),
        ),
        canary(
            "block never called",
            "describe(\"x\") do\n  test(\"t\") do\n    [].each { |n| assert_eq(n, 2) }\n  end\nend\n",
            Passes,
            Fails("made no assertions"),
        ),
        canary(
            "expect without a matcher",
            "describe(\"x\") do\n  test(\"t\") do\n    expect(1 == 2)\n    assert(true)\n  end\nend\n",
            Passes,
            Fails("has no matcher after it"),
        ),
        canary(
            "assert_raises over a misspelt name",
            "describe(\"x\") do\n  test(\"t\") do\n    assert_raises() do\n      undefined_thing_typo()\n    end\n  end\nend\n",
            Passes,
            Fails("a mistake in the spec"),
        ),
        canary(
            "assert_raises over a misspelt member",
            "describe(\"x\") do\n  test(\"t\") do\n    assert_raises() do\n      5.no_such_method_here(1)\n    end\n  end\nend\n",
            Passes,
            Fails("a mistake in the spec"),
        ),
    ])
}

#[test]
fn a_spec_that_raises_fails_in_both_modes() -> TestResult {
    let both = |name, spec, reason| canary(name, spec, Fails(reason), Fails(reason));
    run_all(&[
        both(
            "false assertion",
            "describe(\"x\") do\n  test(\"t\") do\n    assert_eq(1, 2)\n  end\nend\n",
            "expected",
        ),
        both(
            "assert on a value that is no Bool",
            "describe(\"x\") do\n  test(\"t\") do\n    assert(1)\n  end\nend\n",
            "Bool",
        ),
        both(
            "before_each raises",
            "describe(\"x\") do\n  before_each() do\n    throw \"hook down\"\n  end\n  test(\"t\") do\n    assert(true)\n  end\nend\n",
            "hook down",
        ),
        both(
            "before_all raises",
            "describe(\"x\") do\n  before_all() do\n    throw \"hook down\"\n  end\n  test(\"t\") do\n    assert(true)\n  end\nend\n",
            "hook down",
        ),
        both(
            "after_each raises",
            "describe(\"x\") do\n  after_each() do\n    throw \"hook down\"\n  end\n  test(\"t\") do\n    assert(true)\n  end\nend\n",
            "hook down",
        ),
        both(
            "after_all raises",
            "describe(\"x\") do\n  after_all() do\n    throw \"hook down\"\n  end\n  test(\"t\") do\n    assert(true)\n  end\nend\n",
            "hook down",
        ),
        both(
            "misspelt hook",
            "describe(\"x\") do\n  befor_each() do\n    throw \"hook down\"\n  end\n  test(\"t\") do\n    assert(true)\n  end\nend\n",
            "never runs",
        ),
        both(
            "misspelt matcher",
            "describe(\"x\") do\n  test(\"t\") do\n    expect(1).to_equall(1)\n  end\nend\n",
            "to_equall",
        ),
        both(
            "computed test name",
            "describe(\"x\") do\n  test(\"t #{1}\") do\n    assert(true)\n  end\nend\n",
            "string literal name",
        ),
        both(
            "suite inside a false condition",
            "if false\n  describe(\"x\") do\n    test(\"t\") do\n      assert(true)\n    end\n  end\nend\n",
            "inside an `if`",
        ),
        both(
            "syntax error",
            "describe(\"x\") do\n  test(\"t\") do\n    assert(true\n  end\nend\n",
            "✗",
        ),
        both(
            "a step that fails, named next to the error",
            "feature(\"x\") do\n  scenario(\"s\") do\n    step(\"Given one\") do\n      assert(true)\n    end\n    step(\"When it breaks\") do\n      assert_eq(1, 2)\n    end\n  end\nend\n",
            "in step \"When it breaks\": expected",
        ),
        both(
            "a step that raises inside a test",
            "describe(\"x\") do\n  test(\"t\") do\n    step(\"Given a throw\") do\n      throw \"step down\"\n    end\n  end\nend\n",
            "step down",
        ),
        both(
            "a step without a block",
            "describe(\"x\") do\n  test(\"t\") do\n    step(\"Given nothing\")\n    assert(true)\n  end\nend\n",
            "step expects a sentence and a block",
        ),
        both(
            "a scenario outside a feature",
            "scenario(\"s\") do\n  assert(true)\nend\n",
            "outside a `describe`",
        ),
        both(
            "a ref that is not a literal",
            "describe(\"x\") do\n  test(\"t\", ref: 1) do\n    assert(true)\n  end\nend\n",
            "`ref:`",
        ),
        both(
            "failed assertion inside assert_raises",
            "describe(\"x\") do\n  test(\"t\") do\n    assert_raises() do\n      assert_eq(1, 2)\n    end\n  end\nend\n",
            "expected",
        ),
    ])
}

#[test]
fn skipped_tests_are_listed_and_bounded() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(
        dir.path(),
        "describe(\"x\") do\n  test(\"a\") do\n    assert(true)\n  end\n  test(\"b\") do\n    skip(\"no printer\")\n  end\n  test(\"c\") do\n    skip(\"no printer\")\n  end\nend\n",
    )?;
    let (code, text) = soli_test(dir.path(), &["--strict", "--max-pending", "2"])?;
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("2 skipped: no printer"), "{text}");
    let (code, text) = soli_test(dir.path(), &["--max-pending=1"])?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("--max-pending allows 1"), "{text}");
    Ok(())
}

#[test]
fn strict_is_read_from_soli_toml_and_the_flag_wins() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), "describe(\"x\") do\nend\n")?;
    let manifest = "[package]\nname = \"canary\"\nversion = \"0.1.0\"\n\n[test]\nstrict = true\n";
    fs::write(dir.path().join("soli.toml"), manifest)?;
    let (code, text) = soli_test(dir.path(), &[])?;
    assert_eq!(code, 1, "{text}");
    let (code, text) = soli_test(dir.path(), &["--no-strict"])?;
    assert_eq!(code, 0, "{text}");
    Ok(())
}

/// `--engine vm` has to run the specs there: a local a block assigns is read
/// after the block on the VM only, so one spec fails on one engine.
const TELLS_THE_ENGINES_APART: &str = "describe(\"engine\") do\n  test(\"is the tree-walker\") do\n    assert_raises(\"Undefined variable\") do\n      if true\n        # a block, not a postfix if\n        branch_local = 1\n      end\n      # soli-lint-disable-next-line smell/undefined-local\n      branch_local\n    end\n  end\n  test(\"adds\") do\n    assert_eq(1 + 1, 2)\n  end\nend\n";

#[test]
fn the_engine_flag_runs_the_specs_on_that_engine() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), TELLS_THE_ENGINES_APART)?;
    // Default engine is the VM.
    let (code, text) = soli_test(dir.path(), &["--strict"])?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("2 tests, 1 failed"), "{text}");
    // The tree-walker is gone: `--engine tree` says so and runs on the VM.
    let (code, text) = soli_test(dir.path(), &["--strict", "--engine", "tree"])?;
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("the tree-walking interpreter was removed"),
        "{text}"
    );
    let (code, text) = soli_test(dir.path(), &["--strict", "--engine", "vm"])?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("2 tests, 1 failed"), "{text}");
    let (code, text) = soli_test(dir.path(), &["--engine", "jit"])?;
    assert_eq!(code, 64, "{text}");
    Ok(())
}

#[test]
fn a_known_failure_is_allowed_until_it_passes() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), TELLS_THE_ENGINES_APART)?;
    let list = dir.path().join("known.txt");
    let vm = [
        "--strict",
        "--engine",
        "vm",
        "--known-failures",
        "known.txt",
    ];
    let line = "tests/canary_spec.sl :: engine is the tree-walker\n";

    fs::write(&list, format!("# why\n\n{line}"))?;
    let (code, text) = soli_test(dir.path(), &vm)?;
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("1 known failure"), "{text}");

    // The list does not hide a failure it does not name.
    fs::write(&list, "# none\n")?;
    let (code, text) = soli_test(dir.path(), &vm)?;
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("as a known failure: tests/canary_spec.sl :: engine is the tree-walker"),
        "{text}"
    );

    // A listed test that passes, and one its file no longer has.
    fs::write(
        &list,
        format!("{line}tests/canary_spec.sl :: engine adds\n"),
    )?;
    let (code, text) = soli_test(dir.path(), &vm)?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("but it passes: remove the line"), "{text}");
    fs::write(
        &list,
        format!("{line}tests/canary_spec.sl :: engine is gone\n"),
    )?;
    let (code, text) = soli_test(dir.path(), &vm)?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("this file has no such test"), "{text}");

    // A list that cannot be read is not an empty list.
    fs::write(&list, "not an entry\n")?;
    let (code, text) = soli_test(dir.path(), &vm)?;
    assert_eq!(code, 64, "{text}");
    fs::remove_file(&list)?;
    let (code, text) = soli_test(dir.path(), &vm)?;
    assert_eq!(code, 64, "{text}");
    Ok(())
}

/// An action that fails on its first run only (as code the two engines once
/// disagreed on did) answers that run with its error: the VM that loaded it
/// has no tree-walker to re-run it on, so there is no divergence to hide and
/// a strict run fails on the application's error, whichever engine runs the
/// specs. (The server used to re-run it on the tree-walker, which answered,
/// and only reported the divergence.)
#[test]
fn an_action_that_fails_its_first_run_fails_a_strict_run() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), READS_ONLY_THE_RESPONSE)?;
    add_controller(
        dir.path(),
        "    Runs.count = Runs.count + 1\n    nil.first_run if Runs.count == 1\n    {\"status\": 200, \"headers\": {}, \"body\": \"ok\"}",
    )?;
    fs::create_dir_all(dir.path().join("app/models"))?;
    fs::write(
        dir.path().join("app/models/runs.sl"),
        "class Runs\n  static count: Int = 0\nend\n",
    )?;
    for engine in [&[][..], &["--engine", "vm"][..], &["--engine", "tree"][..]] {
        let mut args = vec!["--strict"];
        args.extend_from_slice(engine);
        let (code, text) = soli_test(dir.path(), &args)?;
        assert_eq!(code, 1, "{args:?}: {text}");
        assert!(text.contains("GET /: "), "{args:?}: {text}");
        assert!(text.contains("first_run"), "{args:?}: {text}");
        assert!(!text.contains("engine divergence"), "{args:?}: {text}");
    }
    Ok(())
}

const READS_ONLY_THE_RESPONSE: &str = "describe(\"x\") do\n  test(\"t\") do\n    response = get(\"/\")\n    assert_not_null(response)\n  end\nend\n";

#[test]
fn an_error_in_the_application_fails_the_test_under_strict() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), READS_ONLY_THE_RESPONSE)?;
    add_controller(dir.path(), "    throw \"boom in the action\"")?;
    let (code, text) = soli_test(dir.path(), &["--strict"])?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("GET /: "), "{text}");
    assert!(text.contains("boom in the action"), "{text}");

    let (code, text) = soli_test(dir.path(), &[])?;
    assert_eq!(code, 0, "{text}");

    // By default too, a test that fails says what the application raised.
    let wants_200 = "describe(\"x\") do\n  test(\"t\") do\n    assert_eq(res_status(get(\"/\")), 200)\n  end\nend\n";
    fs::write(dir.path().join("tests/canary_spec.sl"), wants_200)?;
    let (code, text) = soli_test(dir.path(), &[])?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("boom in the action"), "{text}");
    Ok(())
}

#[test]
fn a_test_may_expect_the_application_to_raise() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(
        dir.path(),
        "describe(\"x\") do\n  test(\"allowed\") do\n    allow_server_errors()\n    assert_eq(res_status(get(\"/\")), 500)\n  end\n  test(\"raised\") do\n    assert_raises(\"boom in the action\") do\n      get(\"/\")\n    end\n  end\nend\n",
    )?;
    add_controller(dir.path(), "    throw \"boom in the action\"")?;
    let (code, text) = soli_test(dir.path(), &["--strict"])?;
    assert_eq!(code, 0, "{text}");

    // The permission ends with the test that asked for it.
    fs::write(
        dir.path().join("tests/canary_spec.sl"),
        "describe(\"x\") do\n  test(\"allowed\") do\n    allow_server_errors()\n    assert_eq(res_status(get(\"/\")), 500)\n  end\n  test(\"not allowed\") do\n    assert_not_null(get(\"/\"))\n  end\nend\n",
    )?;
    let (code, text) = soli_test(dir.path(), &["--strict"])?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("not allowed"), "{text}");
    Ok(())
}

#[test]
fn a_500_the_application_chose_is_an_answer() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), READS_ONLY_THE_RESPONSE)?;
    add_controller(
        dir.path(),
        "    {\"status\": 500, \"headers\": {}, \"body\": \"maintenance\"}",
    )?;
    let (code, text) = soli_test(dir.path(), &["--strict"])?;
    assert_eq!(code, 0, "{text}");
    Ok(())
}

#[test]
fn a_server_that_does_not_start_says_why() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), READS_ONLY_THE_RESPONSE)?;
    add_controller(dir.path(), "    render(")?;
    let (code, text) = soli_test(dir.path(), &[])?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("The end of its log"), "{text}");
    assert!(text.contains("home_controller.sl"), "{text}");
    Ok(())
}

#[test]
fn a_recursion_without_end_fails_its_test_alone() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(
        dir.path(),
        "def again(n)\n  again(n + 1)\nend\n\ndescribe(\"x\") do\n  test(\"endless\") do\n    again(1)\n  end\n  test(\"sound\") do\n    assert_eq(1, 1)\n  end\nend\n",
    )?;
    {
        let engine = "vm";
        let (code, text) = soli_test(dir.path(), &["--engine", engine])?;
        assert_eq!(code, 1, "{engine}: {text}");
        assert!(text.contains("call stack too deep"), "{engine}: {text}");
        assert!(text.contains("2 tests, 1 failed"), "{engine}: {text}");
    }
    Ok(())
}

#[test]
fn a_server_that_dies_during_the_run_fails_the_test() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), READS_ONLY_THE_RESPONSE)?;
    add_controller(
        dir.path(),
        "    out = System.shell(\"kill -9 $PPID\")\n    render_text(out.stdout)",
    )?;
    let (code, text) = soli_test(dir.path(), &[])?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("1 test, 1 failed"), "{text}");
    Ok(())
}

#[test]
fn a_required_database_that_cannot_be_reset_fails_the_run() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), GOOD)?;
    for required in [("SOLI_REQUIRE_DB", "1"), ("SOLI_REQUIRE", "all,-es")] {
        let (code, text) = soli_test_with(dir.path(), &[], &[required])?;
        assert_eq!(code, 1, "{required:?}: {text}");
        assert!(text.contains("canary_test was not reset"), "{text}");
    }
    Ok(())
}

#[test]
fn a_coverage_verdict_needs_a_minimum() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), GOOD)?;
    add_controller(dir.path(), "    render_text(\"never called\")")?;
    let coverage = |args: &[&str]| -> Result<(i32, String), Box<dyn Error>> {
        let output = Command::new(env!("CARGO_BIN_EXE_soli"))
            .args(["test", "tests", "--coverage"])
            .args(args)
            .current_dir(dir.path())
            .env_remove("SOLI_REQUIRE")
            .env_remove("SOLI_REQUIRE_DB")
            .env_remove("SOLI_TEST_SOLIDB_HOST")
            .output()?;
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        Ok((output.status.code().unwrap_or(-1), text))
    };
    let (code, text) = coverage(&[])?;
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("Coverage:") && !text.contains('❌'), "{text}");
    let (code, text) = coverage(&["--coverage-min=99"])?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("below threshold 99%"), "{text}");
    Ok(())
}

/// A spec reads the application's texts in its default locale, which
/// `config/application.sl` sets (#1227).
#[test]
fn specs_run_in_the_default_locale_of_the_application() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(
        dir.path(),
        "describe(\"x\") do\n  test(\"reads French\") do\n    \
         assert_eq(I18n.locale(), \"fr\")\n    \
         assert_eq(I18n.translate(\"hi\"), \"Bonjour\")\n    \
         assert_eq(I18n.translate(\"only_english\"), \"only_english\")\n  end\nend\n",
    )?;
    fs::create_dir_all(dir.path().join("config/locales"))?;
    fs::write(
        dir.path().join("config/application.sl"),
        "I18n.set_default_locale(\"fr\")\n",
    )?;
    fs::write(
        dir.path().join("config/locales/all.yml"),
        "fr:\n  hi: Bonjour\nen:\n  hi: Hello\n  only_english: English\n",
    )?;
    let (code, text) = soli_test(dir.path(), &[])?;
    assert_eq!(code, 0, "{text}");
    Ok(())
}

/// A port no `config/adapters*.sl` binds (#1300): the spec asking for its
/// adapter fails, with the binding to write.
#[test]
fn a_port_without_an_adapter_fails_its_spec() -> TestResult {
    let reason = "no adapter for Mail::Sender";
    run_all(&[canary(
        "unbound port",
        "module Mail\n  interface Sender\n    def deliver(to: String) -> String\n  end\nend\n\ndescribe(\"x\") do\n  test(\"t\") do\n    assert_eq(adapter(Mail::Sender).deliver(\"a\"), \"ok\")\n  end\nend\n",
        Fails(reason),
        Fails(reason),
    )])
}

/// With coverage on, a run that starts the test server says what share of the
/// app's routes its e2e specs reached, and names the ones they did not.
#[test]
fn coverage_reports_the_routes_the_specs_reached() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), READS_ONLY_THE_RESPONSE)?;
    add_controller(dir.path(), "    render_text(\"home\")")?;
    fs::write(
        dir.path().join("config/routes.sl"),
        "get(\"/\", \"home#index\")\nget(\"/about\", \"home#about\")\n",
    )?;
    let output = Command::new(env!("CARGO_BIN_EXE_soli"))
        .args(["test", "tests", "--coverage"])
        .current_dir(dir.path())
        .env_remove("SOLI_REQUIRE")
        .env_remove("SOLI_REQUIRE_DB")
        .env_remove("SOLI_TEST_SOLIDB_HOST")
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(
        text.contains("Route coverage: 50.0% (1/2 routes reached by e2e specs)"),
        "{text}"
    );
    let missed = text.split("Not reached:").nth(1).unwrap_or_default();
    assert!(
        missed.contains("GET /about") && missed.contains("home#about"),
        "{text}"
    );
    assert!(!missed.contains("GET / "), "{text}");
    Ok(())
}

#[test]
fn performance_budgets_and_reports_cross_the_runner_boundary() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    write_app(
        root,
        r#"describe("performance") do
test("request volumes") do
  r = get("/?token=not-for-ci")
  assert_query_count_under(r, 1)
  assert_documents_loaded_under(r, 1)
  assert_documents_instantiated_under(r, 1)
  assert_documents_scanned_under(r, 1)
  assert_db_bytes_under(r, 1)
  assert_db_time_under(r, 100)
  assert_eq(r["performance_warnings"].length, 0)
  assert_no_n_plus_one(r)
end
end
"#,
    )?;
    add_controller(root, r#"    render_text("OK")"#)?;
    let (code, text) = soli_test(
        root,
        &[
            "--performance",
            "--fail-on-n1",
            "--fail-on-overfetch",
            "--performance-report=json",
        ],
    )?;
    assert_eq!(code, 0, "{text}");
    let json = fs::read_to_string(root.join("performance-report.json"))?;
    assert!(!json.contains("not-for-ci"));
    let report: serde_json::Value = serde_json::from_str(&json)?;
    assert_eq!(report["requests"][0]["endpoint"], "GET /");
    assert_eq!(report["requests"][0]["db_bytes"], 0);
    fs::write(
        root.join("tests/canary_spec.sl"),
        r#"describe("performance") do
test("strictly under") do
  assert_documents_loaded_under(get("/"), 0)
end
end
"#,
    )?;
    let (code, text) = soli_test(root, &[])?;
    assert_eq!(code, 1, "{text}");
    for message in [
        "Performance budget exceeded",
        "GET /",
        "Documents loaded: 0",
        "Budget: < 0",
    ] {
        assert!(text.contains(message), "{text}");
    }
    Ok(())
}

#[test]
fn performance_missing_stats_and_budget_overrides() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    write_app(
        root,
        r#"describe("performance") do
test("query") do
  r = get("/")
  assert_eq(r["query_count"], 1)
end
end
"#,
    )?;
    add_controller(
        root,
        r#"    rows = @sdbql{ RETURN 1 } rescue nil
    render_text("OK")"#,
    )?;
    fs::write(
        root.join("soli.toml"),
        "[performance]\nmax_queries=2\n[performance.endpoints.\"GET /\"]\nmax_queries=0\n",
    )?;
    let (code, text) = soli_test(
        root,
        &["--fail-on-performance-budget", "--performance-report=json"],
    )?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("Query count: 1"), "{text}");
    assert!(text.contains("home_controller.sl:"), "{text}");
    fs::write(
        root.join("tests/canary_spec.sl"),
        r#"describe("performance") do
test("override") do
  r = get("/", {"performance": {"max_queries": 1}})
  assert_eq(r["query_count"], 1)
end
end
"#,
    )?;
    let (code, text) = soli_test(root, &["--fail-on-performance-budget"])?;
    assert_eq!(code, 0, "{text}");
    fs::write(
        root.join("tests/canary_spec.sl"),
        r#"describe("performance") do
test("scans") do
  assert_documents_scanned_under(get("/"), 10)
end
end
"#,
    )?;
    let (code, text) = soli_test(root, &[])?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("Documents scanned: unavailable"), "{text}");
    Ok(())
}

#[test]
fn rejects_invalid_coverage_percentages() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), GOOD)?;
    for invalid in ["NaN", "inf", "-1", "100.1"] {
        for args in [
            vec![format!("--coverage-min={invalid}")],
            vec!["--coverage-min".into(), invalid.into()],
        ] {
            let output = Command::new(env!("CARGO_BIN_EXE_soli"))
                .args(["test", "tests"])
                .args(args)
                .current_dir(dir.path())
                .output()?;
            assert_eq!(output.status.code(), Some(64));
            assert!(String::from_utf8_lossy(&output.stderr).contains("Invalid coverage percentage"));
        }
    }
    Ok(())
}

#[test]
fn a_coverage_minimum_cannot_be_silently_disabled() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), GOOD)?;
    for args in [
        ["--coverage-min=99", "--no-coverage"],
        ["--no-coverage", "--coverage-min=99"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_soli"))
            .args(["test", "tests"])
            .args(args)
            .current_dir(dir.path())
            .output()?;
        assert_eq!(output.status.code(), Some(64));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("--coverage-min requires coverage")
        );
    }
    add_controller(dir.path(), "    render_text(\"never called\")")?;
    let (code, text) = soli_test(dir.path(), &["--coverage", "--coverage-min=99"])?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("below threshold 99%"), "{text}");
    Ok(())
}

#[test]
fn a_parent_named_tests_does_not_hide_application_code() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("tests/nested");
    write_app(&root, GOOD)?;
    add_controller(&root, "    render_text(\"never called\")")?;
    let (code, text) = soli_test(&root, &["--coverage", "--coverage-min=99"])?;
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("below threshold 99%"), "{text}");
    Ok(())
}

#[test]
fn json_coverage_includes_the_run_counts() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), GOOD)?;
    add_controller(dir.path(), "    render_text(\"never called\")")?;
    let (code, text) = soli_test(dir.path(), &["--coverage=json"])?;
    assert_eq!(code, 0, "{text}");
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("coverage/coverage.json"))?)?;
    let summary = &report["summary"];
    assert_eq!(summary["test_count"], 1);
    assert_eq!(summary["passed_count"], 1);
    assert_eq!(summary["failed_count"], 0);
    assert_eq!(summary["pending_count"], 0);
    Ok(())
}

#[test]
fn coverage_errors_reach_worker_cleanup() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_app(dir.path(), GOOD)?;
    add_controller(dir.path(), "    render_text(\"never called\")")?;
    let (code, text) = soli_test(dir.path(), &["--coverage", "--coverage-min=99"])?;
    assert_eq!(code, 1, "{text}");
    assert_eq!(text.matches("below threshold 99%").count(), 1, "{text}");
    assert!(text.contains("Test server log:"), "{text}");
    let other = tempfile::tempdir()?;
    write_app(other.path(), GOOD)?;
    add_controller(other.path(), "    render_text(\"never called\")")?;
    fs::write(other.path().join("coverage"), "occupied")?;
    let (code, text) = soli_test(other.path(), &["--coverage=json"])?;
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("Coverage report not written") && text.contains("Test server log:"),
        "{text}"
    );
    assert!(!text.contains("JSON coverage report:"), "{text}");
    Ok(())
}
