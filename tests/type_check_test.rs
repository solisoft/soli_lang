//! `soli check` / `type_check_source` integration tests.

use solilang::{type_check_source, type_check_source_with_ambient};

#[test]
fn clean_source_has_no_type_errors() {
    let src = "fn add(a: Int, b: Int) -> Int { return a + b; }\nprint(add(1, 2));\n";
    assert!(type_check_source(src, None).is_ok());
}

#[test]
fn type_mismatch_is_reported() {
    let src = "let x: Int = \"nope\";\n";
    let errors = type_check_source(src, None).expect_err("should fail to type-check");
    assert!(!errors.is_empty());
    assert!(
        errors
            .iter()
            .any(|e| e.to_string().contains("expected Int")),
        "expected an Int mismatch, got: {:?}",
        errors.iter().map(|e| e.to_string()).collect::<Vec<_>>()
    );
}

#[test]
fn parse_error_surfaces_as_a_single_error() {
    let errors = type_check_source("fn broken( {\n", None).expect_err("should fail to parse");
    assert_eq!(errors.len(), 1);
}

#[test]
fn enum_declaration_and_usage_typechecks() {
    let src = r#"
enum Status { Active, Archived, Pending(reason: String) }
fn describe(s: Status) -> String {
  return match s {
    Status.Active => "a",
    Status.Archived => "x",
    Status.Pending(r) => "waiting " + r,
  }
}
print(describe(Status.Active))
"#;
    let warnings = type_check_source(src, None).expect("enum should type-check");
    assert!(
        warnings.is_empty(),
        "exhaustive match should not warn, got: {:?}",
        warnings
    );
}

#[test]
fn non_exhaustive_enum_match_warns_but_does_not_fail() {
    let src = r#"
enum Status { Active, Archived, Pending(reason: String) }
fn describe(s: Status) -> String {
  return match s {
    Status.Active => "a",
    Status.Pending(r) => "waiting " + r,
  }
}
print(describe(Status.Active))
"#;
    // Non-exhaustive is a non-blocking warning: the check succeeds (Ok) and the
    // warning names the missing variant.
    let warnings = type_check_source(src, None).expect("non-exhaustive match must not fail");
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("not exhaustive") && w.contains("Archived")),
        "expected an exhaustiveness warning naming Archived, got: {:?}",
        warnings
    );
}

#[test]
fn enum_match_with_wildcard_is_exhaustive() {
    let src = r#"
enum Status { Active, Archived, Pending(reason: String) }
fn describe(s: Status) -> String {
  return match s {
    Status.Active => "a",
    _ => "other",
  }
}
print(describe(Status.Active))
"#;
    let warnings = type_check_source(src, None).expect("should type-check");
    assert!(
        warnings.is_empty(),
        "a `_` arm makes the match exhaustive, got: {:?}",
        warnings
    );
}

/// `render` and `redirect` are registered at run time and deliberately absent
/// from the type environment: they only mean anything inside a request, and
/// `serve` does not type-check. Teaching the checker about them would make
/// `soli check` accept a controller-shaped call in a standalone script that
/// cannot run it.
///
/// This is the test `tests/builtin_registration_baseline.txt` names for that
/// decision. Before it existed the baseline cited a test that did not.
#[test]
fn render_and_redirect_stay_unknown_to_the_checker() {
    for name in ["render", "redirect"] {
        let src = format!("def index(req) {{ return {name}(\"x\", {{}}) }}");
        let errors = type_check_source(&src, None)
            .expect_err("a controller helper must not type-check outside a request");
        assert!(
            errors.iter().any(|e| e.to_string().contains(name)),
            "expected an error naming `{name}`, got: {errors:?}"
        );
    }
}

/// A helper declared in a neighbouring file is callable with no import, because
/// the server loads the auto-loaded directories into one environment. The
/// checker sees one file at a time, so it has to be told.
#[test]
fn ambient_names_make_a_neighbours_helper_resolvable() {
    let src = "def view() { return card({}, []) }\nprint(view())";

    let errors = type_check_source(src, None).expect_err("without ambient names `card` is unknown");
    assert!(
        errors.iter().any(|e| e.to_string().contains("card")),
        "expected `card` to be undefined, got: {errors:?}"
    );

    type_check_source_with_ambient(src, None, &["card".to_string()])
        .expect("with `card` declared by a neighbour it must check");
}

/// A project declaration wins over a builtin of the same name, because that is
/// what happens at run time. The scaffolded EUI catalogue defines its own
/// three-argument `input`; the one-argument builtin was rejecting every call.
#[test]
fn a_project_declaration_overrides_a_builtin_of_the_same_name() {
    let src = "def view() { return input(\"a\", \"b\", {}) }\nprint(view())";

    assert!(
        type_check_source(src, None).is_err(),
        "the one-argument builtin should reject a three-argument call"
    );

    type_check_source_with_ambient(src, None, &["input".to_string()])
        .expect("a project-declared `input` must override the builtin");
}

/// Write `source` at `rel` under a fresh directory and check it there.
fn check_at(rel: &str, source: &str) -> Result<Vec<String>, Vec<String>> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, source).unwrap();
    type_check_source(source, Some(&path))
        .map_err(|errors| errors.iter().map(|e| e.to_string()).collect())
}

/// A helper runs in the application's environment, not a view's: calling the
/// view-only `datetime_format` from `app/helpers/` is "Cannot call non-function
/// value" (a 500) when served, so the checker must keep reporting it.
#[test]
fn a_helper_file_does_not_see_the_view_only_helpers() {
    let src = "def short_date(ts)\n  datetime_format(ts, \"%Y-%m-%d\")\nend\n";
    let errors = check_at("app/helpers/date.sl", src).expect_err("a view-only helper");
    assert!(
        errors.iter().any(|e| e.contains("datetime_format")),
        "{errors:?}"
    );
}

/// The migration runner opens `_db` around `up` / `down`.
#[test]
fn a_migration_sees_the_runner_prelude() {
    let src = "def up(db: Any) -> Any {\n  solidb_query(_db, \"RETURN 1\")\n}\n";
    assert!(check_at("db/migrations/20260101000000_x.sl", src).is_ok());
    assert!(check_at("scripts/x.sl", src).is_err());
}

/// An empty `else` or `then` branch inside a `def` or a `for` closed the
/// branch and then took the enclosing block's `end` too, so the file failed to
/// parse ("expected end") — in a view, any `<% else %>` followed by markup only.
#[test]
fn an_empty_branch_inside_a_block_keeps_the_blocks_end() {
    for source in [
        "def f(r)\n  if r\n    print(1)\n  else\n  end\nend\nf(true)\n",
        "for r in [1]\n  if r\n  end\n  print(r)\nend\n",
        "def g(r)\n  unless r\n  end\n  r\nend\nprint(g(1))\n",
        "x = 1\nif x\n  print(1)\nelse end\nprint(2)\n",
        "def h(r)\n  if r\n    1\n  elsif r == 2\n  else\n  end\nend\nprint(h(1))\n",
        // An inner `if … end` right before the outer `else` (a view's
        // `<% if x %>checked<% end %>` then `<% else %>`).
        "def k(a, b)\n  if a\n    if b\n    end\n  else\n    print(2)\n  end\nend\nk(true, false)\n",
    ] {
        assert!(type_check_source(source, None).is_ok(), "{source}");
    }
}

/// `Bytes` values answer their instance methods bare, so an annotated value
/// reads `data.length` as an Int, as it runs on both engines.
#[test]
fn bytes_instance_methods_type_as_their_values() {
    let src = r#"
let hello: Bytes = Bytes.from_string("hello")
total = hello.length + 1
def size_of(data: Bytes) -> Int
  data.length
end
let part: Bytes = hello.slice(1, 3)
let encoded: String = part.to_base64
print(total, size_of(hello), encoded, hello.to_array.length)
"#;
    if let Err(errors) = type_check_source(src, None) {
        panic!(
            "Bytes should type-check: {:?}",
            errors.iter().map(|e| e.to_string()).collect::<Vec<_>>()
        );
    }
}

/// A class of a module is read unqualified in the module's functions, ahead
/// of a builtin of the same name: 2.42's `Policy` class made
/// `Policy.next_identifier(…)` in `module Referential` a "Cannot access
/// member" error, though `Referential::Policy` defines it.
#[test]
fn a_module_class_shadows_a_builtin_of_the_same_name() {
    let src = r#"
module Referential
  class Policy
    static def next_identifier(n: Int) -> String
      "policy-#{n}"
    end
  end

  def self.helper -> String
    Policy.next_identifier(5)
  end
end
print(Referential.helper)
"#;
    if let Err(errors) = type_check_source(src, None) {
        panic!(
            "the module's Policy should win: {:?}",
            errors.iter().map(|e| e.to_string()).collect::<Vec<_>>()
        );
    }
}

/// The messages of the errors in `source`, none when it is accepted.
fn errors_of(source: &str) -> Vec<String> {
    type_check_source(source, None)
        .err()
        .unwrap_or_default()
        .iter()
        .map(|error| error.to_string())
        .collect()
}

/// A variable a branch, a loop or a `try` assigns is the function's (#1327).
#[test]
fn a_variable_assigned_in_a_branch_is_read_after_it() {
    for body in [
        "if n > 1\n    v = 1\n  else\n    v = 2\n  end",
        "unless n > 1\n    v = 1\n  end",
        "case n\n  when 1 then v = 1\n  else v = 2\n  end",
        "for i in 1..n\n    v = i\n  end",
        "while n > 9\n    v = n\n    break\n  end",
        "try\n    v = n\n  catch e\n    v = 0\n  finally\n    print(n)\n  end",
        "if n > 1\n    if n > 2\n      v = 1\n    end\n  end",
    ] {
        let source = format!("def read(n: Int)\n  {body}\n  v\nend\nprint(read(3))\n");
        assert_eq!(errors_of(&source), Vec::<String>::new(), "{source}");
        let source = format!("n = 3\n{body}\nprint(v)\n");
        assert_eq!(errors_of(&source), Vec::<String>::new(), "{source}");
    }
}

/// What stays in its block, at run time too.
#[test]
fn a_variable_of_a_block_is_not_read_after_it() {
    for (body, name) in [
        ("if n > 1\n    let v = 1\n  end", "v"),
        ("for v in 1..n\n    print(v)\n  end", "v"),
        ("try\n    print(n)\n  catch v\n    print(v)\n  end", "v"),
        ("[n].each { |i| v = i }", "v"),
        ("later = fn() { v = 1 }", "v"),
    ] {
        let source = format!("def read(n: Int)\n  {body}\n  {name}\nend\nprint(read(3))\n");
        let errors = errors_of(&source);
        assert!(
            errors.iter().any(|e| e.contains("Undefined variable 'v'")),
            "{source}: {errors:?}"
        );
    }
}

/// `next` gives a value or none, and is no value itself.
#[test]
fn next_with_a_value_type_checks() {
    let source = "for x in [1, 2]\n  next 0 if x == 1\n  y = match x { 2 => next, n => n }\n  \
                  z = x > 1 ? next : x + 1\n  w = nil || next\n  print(y, z, w)\nend\n\
                  print([1, 2].map { |i| next [i, i] if i == 1; i })\n";
    assert_eq!(errors_of(source), Vec::<String>::new());
}
