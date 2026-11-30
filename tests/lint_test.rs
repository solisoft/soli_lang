//! Linter integration tests — run the linter against carefully crafted Soli
//! sources to exercise `lint/expressions.rs`, `lint/statements.rs`, and the
//! scope/style/smell/naming rules end-to-end.

use solilang::lexer::Scanner;
use solilang::lint::{LintDiagnostic, Linter};
use solilang::parser::Parser;
use std::path::Path;

fn lint(source: &str) -> Vec<LintDiagnostic> {
    // The linter learns the builtin names through hooks the binary installs.
    solilang::install_runtime_hooks();
    let tokens = Scanner::new(source).scan_tokens().expect("lexer ok");
    let program = Parser::new(tokens).parse().expect("parser ok");
    Linter::new(source).lint(&program)
}

fn lint_with_path(source: &str, path: &Path) -> Vec<LintDiagnostic> {
    // The linter learns the builtin names through hooks the binary installs.
    solilang::install_runtime_hooks();
    let tokens = Scanner::new(source).scan_tokens().expect("lexer ok");
    let program = Parser::new(tokens).parse().expect("parser ok");
    Linter::new(source)
        .with_file_path(path.to_string_lossy().as_ref())
        .lint(&program)
}

fn rules(diagnostics: &[LintDiagnostic]) -> Vec<&'static str> {
    diagnostics.iter().map(|d| d.rule).collect()
}

#[test]
fn clean_code_produces_no_diagnostics() {
    let src = r#"
fn add(a: Int, b: Int) -> Int {
    return a + b;
}
let result = add(2, 3);
"#;
    let diags = lint(src);
    assert!(diags.is_empty(), "unexpected diagnostics: {:?}", diags);
}

#[test]
fn snake_case_violation_is_flagged() {
    let src = r#"
let myVar = 42;
"#;
    let diags = lint(src);
    let names: Vec<_> = rules(&diags);
    assert!(
        names.contains(&"naming/snake-case"),
        "expected naming/snake-case, got: {:?}",
        names
    );
}

#[test]
fn pascal_case_violation_is_flagged() {
    let src = r#"
class my_class {
    fn foo() -> Int { return 1; }
}
"#;
    let diags = lint(src);
    let names: Vec<_> = rules(&diags);
    assert!(
        names.contains(&"naming/pascal-case"),
        "expected naming/pascal-case, got: {:?}",
        names
    );
}

#[test]
fn long_line_is_flagged() {
    let mut src = String::from("let x = \"");
    src.push_str(&"a".repeat(140));
    src.push_str("\";\n");
    let diags = lint(&src);
    let names: Vec<_> = rules(&diags);
    assert!(
        names.contains(&"style/line-length"),
        "expected style/line-length, got: {:?}",
        names
    );
}

#[test]
fn unreachable_code_after_return_is_flagged() {
    let src = r#"
fn foo() -> Int {
    return 1;
    let unreachable = 2;
}
"#;
    let diags = lint(src);
    let names: Vec<_> = rules(&diags);
    assert!(
        names.contains(&"smell/unreachable-code"),
        "expected smell/unreachable-code, got: {:?}",
        names
    );
}

#[test]
fn empty_catch_is_flagged() {
    let src = r#"
fn foo() {
    try {
        let x = 1;
    } catch (e) {
    }
}
"#;
    let diags = lint(src);
    let names: Vec<_> = rules(&diags);
    assert!(
        names.contains(&"smell/empty-catch"),
        "expected smell/empty-catch, got: {:?}",
        names
    );
}

#[test]
fn deep_nesting_is_flagged() {
    let src = r#"
fn deep() {
    if (true) {
        if (true) {
            if (true) {
                if (true) {
                    if (true) {
                        let x = 1;
                    }
                }
            }
        }
    }
}
"#;
    let diags = lint(src);
    let names: Vec<_> = rules(&diags);
    assert!(
        names.contains(&"smell/deep-nesting"),
        "expected smell/deep-nesting, got: {:?}",
        names
    );
}

#[test]
fn duplicate_methods_in_class_flagged() {
    let src = r#"
class Foo {
    fn bar() -> Int { return 1; }
    fn bar() -> Int { return 2; }
}
"#;
    let diags = lint(src);
    let names: Vec<_> = rules(&diags);
    assert!(
        names.contains(&"smell/duplicate-methods"),
        "expected smell/duplicate-methods, got: {:?}",
        names
    );
}

#[test]
fn undefined_local_in_function_flagged() {
    let src = r#"
fn user_fn() -> Int {
    return notdefined + 1;
}
"#;
    let diags = lint(src);
    let names: Vec<_> = rules(&diags);
    assert!(
        names.contains(&"smell/undefined-local"),
        "expected smell/undefined-local, got: {:?}",
        names
    );
}

#[test]
fn defined_local_does_not_trigger_undefined_local() {
    let src = r#"
fn ok_fn() -> Int {
    let x = 5;
    return x + 1;
}
"#;
    let diags = lint(src);
    let names: Vec<_> = rules(&diags);
    assert!(
        !names.contains(&"smell/undefined-local"),
        "false-positive on defined local: {:?}",
        names
    );
}

#[test]
fn uses_of_outer_let_dont_trigger_undefined_local() {
    let src = r#"
let global_count = 0;
fn use_global() -> Int {
    return global_count + 1;
}
"#;
    let diags = lint(src);
    let names: Vec<_> = rules(&diags);
    assert!(
        !names.contains(&"smell/undefined-local"),
        "false-positive on top-level let: {:?}",
        names
    );
}

#[test]
fn linter_reports_span_position() {
    let src = "let badName = 1;\n";
    let diags = lint(src);
    let snake_diag = diags
        .iter()
        .find(|d| d.rule == "naming/snake-case")
        .expect("snake-case diag");
    assert_eq!(snake_diag.span.line, 1);
}

#[test]
fn diagnostics_sorted_by_position() {
    // Two violations on different lines — output must come back in line order.
    let src = "let badName = 1;\nlet anotherBad = 2;\n";
    let diags = lint(src);
    let lines: Vec<_> = diags.iter().map(|d| d.span.line).collect();
    let mut sorted = lines.clone();
    sorted.sort();
    assert_eq!(lines, sorted, "diagnostics not sorted by line: {:?}", lines);
}

#[test]
fn redundant_model_import_in_controller_flagged() {
    let src = r#"
import "../models/user.sl";
fn index(req: Any) -> Any {
    return {};
}
"#;
    // Pretend the source is a controller file so the rule applies.
    solilang::install_runtime_hooks();
    let tokens = Scanner::new(src).scan_tokens().unwrap();
    let program = Parser::new(tokens).parse().unwrap();
    let diags = Linter::new(src)
        .with_file_path("app/controllers/users_controller.sl")
        .lint(&program);
    let names: Vec<_> = rules(&diags);
    assert!(
        names.contains(&"style/redundant-model-import"),
        "expected style/redundant-model-import, got: {:?}",
        names
    );
}

/// Build a minimal MVC project layout in a temp directory and return the root.
///
/// Layout:
///   <root>/app/controllers/<controller_file>
///   <root>/app/services/stripe_service.sl   (defines `charge_card`)
///   <root>/app/jobs/mailer_job.sl           (defines `send_welcome_email`)
///   <root>/app/helpers/format_helper.sl     (defines `format_price`)
fn make_mvc_tree(tmp: &tempfile::TempDir) -> std::path::PathBuf {
    let root = tmp.path().to_path_buf();
    for dir in &[
        "app/controllers",
        "app/services",
        "app/jobs",
        "app/helpers",
        "app/models",
    ] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(
        root.join("app/services/stripe_service.sl"),
        "fn charge_card(amount: Int) -> Hash { return {}; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("app/jobs/mailer_job.sl"),
        "let send_welcome_email = fn(user) { print(user); };\n",
    )
    .unwrap();
    std::fs::write(
        root.join("app/helpers/format_helper.sl"),
        "fn format_price(cents: Int) -> String { return str(cents); }\n",
    )
    .unwrap();
    root
}

#[test]
fn controller_calling_service_fn_no_undefined_local() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = make_mvc_tree(&tmp);

    let src = r#"
fn index(req: Any) -> Any {
    let result = charge_card(100);
    return render("index", result);
}
"#;
    let controller_path = root.join("app/controllers/payments_controller.sl");
    std::fs::write(&controller_path, src).unwrap();

    let diags = lint_with_path(src, &controller_path);
    let names: Vec<_> = rules(&diags);
    assert!(
        !names.contains(&"smell/undefined-local"),
        "false positive: charge_card is defined in app/services/ and must be visible: {:?}",
        names
    );
}

#[test]
fn controller_referencing_job_let_no_undefined_local() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = make_mvc_tree(&tmp);

    let src = r#"
fn create(req: Any) -> Any {
    send_welcome_email(req["json"]["user"]);
    return redirect("/");
}
"#;
    let controller_path = root.join("app/controllers/users_controller.sl");
    std::fs::write(&controller_path, src).unwrap();

    let diags = lint_with_path(src, &controller_path);
    let names: Vec<_> = rules(&diags);
    assert!(
        !names.contains(&"smell/undefined-local"),
        "false positive: send_welcome_email is a top-level let in app/jobs/ and must be visible: {:?}",
        names
    );
}

#[test]
fn model_referencing_helper_fn_no_undefined_local() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = make_mvc_tree(&tmp);

    let src = r#"
fn display_price(cents: Int) -> String {
    return format_price(cents);
}
"#;
    let model_path = root.join("app/models/product.sl");
    std::fs::write(&model_path, src).unwrap();

    let diags = lint_with_path(src, &model_path);
    let names: Vec<_> = rules(&diags);
    assert!(
        !names.contains(&"smell/undefined-local"),
        "false positive: format_price is defined in app/helpers/ and must be visible from app/models/: {:?}",
        names
    );
}

#[test]
fn standalone_script_outside_app_tree_still_flags_undefined() {
    let src = r#"
fn broken() -> Int {
    return ghost_variable + 1;
}
"#;
    // No file path → no auto-load scanning → undefined reference must still be flagged.
    let diags = lint(src);
    let names: Vec<_> = rules(&diags);
    assert!(
        names.contains(&"smell/undefined-local"),
        "expected smell/undefined-local for truly undefined name in standalone script: {:?}",
        names
    );
}

#[test]
fn standalone_script_with_path_outside_app_still_flags_undefined() {
    let tmp = tempfile::TempDir::new().unwrap();
    let script_path = tmp.path().join("my_script.sl");
    let src = r#"
fn broken() -> Int {
    return ghost_variable + 1;
}
"#;
    std::fs::write(&script_path, src).unwrap();

    let diags = lint_with_path(src, &script_path);
    let names: Vec<_> = rules(&diags);
    assert!(
        names.contains(&"smell/undefined-local"),
        "standalone script must still flag truly undefined names even with a file path: {:?}",
        names
    );
}

// =====================================================================
// `.slv` template linting — the linter extracts the embedded `<% %>` code
// and skips the surrounding HTML, instead of choking on markup.
// =====================================================================

#[test]
fn slv_html_with_apostrophe_does_not_error() {
    // An apostrophe in HTML body text used to be lexed as a string-literal
    // start ("Unterminated string"); plain `<` as an unexpected token. Both
    // aborted the parse before any rule ran. A `.slv` file must lint cleanly.
    let src = "<p>Ce prestataire n'est rattach\u{e9} \u{e0} aucun immeuble.</p>\n";
    let diags = solilang::lint_file(src, "app/views/x/show.html.slv")
        .expect("template with HTML must not produce a parse error");
    assert!(
        diags.is_empty(),
        "pure-HTML template should have no diagnostics: {:?}",
        diags
    );
}

#[test]
fn slv_lints_embedded_code() {
    // A naming violation inside a `<% %>` block is still reported.
    let src = "<div>\n<% let badName = 1 %>\n</div>\n";
    let diags =
        solilang::lint_file(src, "app/views/x/show.html.slv").expect("template should parse");
    let names: Vec<_> = diags.iter().map(|d| d.rule).collect();
    assert!(
        names.contains(&"naming/snake-case"),
        "expected naming/snake-case from embedded code, got: {:?}",
        names
    );
}

#[test]
fn slv_html_only_block_is_not_flagged_empty() {
    // `<% if x %>…markup…<% end %>` extracts to an empty block, which must NOT
    // be reported as `style/empty-block` (the body is HTML, just no Soli code).
    let src = "<% if show_it %>\n  <p>hello</p>\n<% end %>\n";
    let diags =
        solilang::lint_file(src, "app/views/x/show.html.slv").expect("template should parse");
    let names: Vec<_> = diags.iter().map(|d| d.rule).collect();
    assert!(
        !names.contains(&"style/empty-block"),
        "HTML-only control flow must not trip empty-block: {:?}",
        names
    );
}

#[test]
fn slv_diagnostic_line_maps_to_template() {
    // The naming violation sits on template line 3; the reported line must match.
    let src = "<h1>title</h1>\n<p>body</p>\n<% let badName = 2 %>\n";
    let diags =
        solilang::lint_file(src, "app/views/x/show.html.slv").expect("template should parse");
    let snake = diags
        .iter()
        .find(|d| d.rule == "naming/snake-case")
        .expect("snake-case diagnostic present");
    assert_eq!(
        snake.span.line, 3,
        "diagnostic should map to the original template line, got {}",
        snake.span.line
    );
}

#[test]
fn slv_extract_preserves_lines_and_strips_html() {
    use solilang::template::parser::extract_lintable_code;
    let src = "<h1>x</h1>\n<% let total = 0 %>\n<%= total %>\n";
    let code = extract_lintable_code(src).expect("extract ok");
    let lines: Vec<&str> = code.lines().collect();
    // Line 1 was pure HTML -> blank; line 2 holds the code; line 3 the output.
    assert_eq!(lines.first().map(|s| s.trim()), Some(""));
    assert_eq!(lines.get(1).map(|s| s.trim()), Some("let total = 0"));
    assert_eq!(lines.get(2).map(|s| s.trim()), Some("total"));
}

#[test]
fn slv_unclosed_tag_is_a_template_error() {
    // A genuinely malformed template surfaces a clean error, not a confusing
    // Soli lexer message.
    let src = "<p><% let x = 1 \n";
    let err = solilang::lint_file(src, "app/views/x/show.html.slv")
        .expect_err("unclosed tag should error");
    assert!(
        err.to_string().to_lowercase().contains("template")
            || err.to_string().to_lowercase().contains("unclosed"),
        "expected a template error, got: {}",
        err
    );
}

#[test]
fn slv_flags_escape_helper_inside_escaped_output() {
    // `<%= %>` already HTML-escapes; wrapping the value in h()/attr()/
    // html_escape() escapes twice and the page shows literal `&#x27;`.
    let src = "<p><%= h(user.name) %></p>\n<a title=\"<%= attr(post.title) %>\">x</a>\n<span><%= html_escape(bio) %></span>\n";
    let diags =
        solilang::lint_file(src, "app/views/x/show.html.slv").expect("template should parse");
    let hits: Vec<_> = diags
        .iter()
        .filter(|d| d.rule == "idiom/redundant-template-escape")
        .collect();
    assert_eq!(
        hits.len(),
        3,
        "expected 3 redundant-escape hits: {:?}",
        diags
    );
    assert_eq!(hits[0].span.line, 1);
    assert_eq!(hits[1].span.line, 2);
    assert_eq!(hits[2].span.line, 3);
}

#[test]
fn slv_redundant_escape_skips_raw_output_and_partial_wrapping() {
    // `<%- h(...) %>` is the legitimate use (raw output of code-built HTML);
    // `h()` composed inside a larger expression, or another function whose
    // name merely starts with `h`, must not be flagged.
    let src = concat!(
        "<%- h(chunk) %>\n",
        "<p><%= h(a) + b %></p>\n",
        "<p><%= hello(name) %></p>\n",
        "<p><%= handle %></p>\n",
    );
    let diags =
        solilang::lint_file(src, "app/views/x/show.html.slv").expect("template should parse");
    assert!(
        !diags
            .iter()
            .any(|d| d.rule == "idiom/redundant-template-escape"),
        "no redundant-escape diagnostic expected: {:?}",
        diags
    );
}

// ---------------------------------------------------------------------------
// smell/shadowed-builtin (#678)
// ---------------------------------------------------------------------------

fn shadowed(diagnostics: &[LintDiagnostic]) -> Vec<(u32, String)> {
    diagnostics
        .iter()
        .filter(|d| d.rule == "smell/shadowed-builtin")
        .map(|d| (d.span.line, d.message.clone()))
        .collect()
}

#[test]
fn a_local_shadowing_a_builtin_the_scope_calls_is_flagged() {
    let src = "def routes_for(path)\n  options = \"x\"\n  options(path, \"a#b\")\nend\n";
    let found = shadowed(&lint(src));
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, 2);
    assert!(
        found[0]
            .1
            .contains("local 'options' shadows the builtin options()"),
        "{found:?}"
    );
}

#[test]
fn a_parameter_shadowing_a_builtin_the_scope_calls_is_flagged() {
    let src = "def relay(stream: String)\n  stream(stream, 1)\nend\n";
    let found = shadowed(&lint(src));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].1.starts_with("parameter 'stream'"), "{found:?}");
}

#[test]
fn an_unannotated_parameter_the_scope_calls_is_a_callback() {
    // `check` is a builtin too; here it is the block under test.
    let src = "def failure_of(check)\n  check()\nend\n\ndef relay(stream: Function)\n  stream(1, 2)\nend\n";
    assert!(
        shadowed(&lint(src)).is_empty(),
        "{:?}",
        shadowed(&lint(src))
    );
}

#[test]
fn a_call_inside_a_block_counts_for_the_enclosing_scope() {
    let src = "def all(paths)\n  options = \"x\"\n  paths.each do |path|\n    options(path, \"a#b\")\n  end\nend\n";
    assert_eq!(shadowed(&lint(src)).len(), 1);
}

#[test]
fn the_top_level_is_a_scope_too() {
    let src = "stream = [1, 2]\nstream(1, 2)\n";
    assert_eq!(shadowed(&lint(src)).len(), 1);
}

#[test]
fn shadowing_a_builtin_the_scope_never_calls_is_not_flagged() {
    // `post`, `options`, `stream` are builtins, and everyday local names.
    let src = "def show(id)\n  post = find_post(id)\n  options = {\"a\": 1}\n  stream = [post, options]\n  stream.length\nend\n";
    assert!(shadowed(&lint(src)).is_empty());
}

#[test]
fn deliberate_shadows_are_not_flagged() {
    // `let` is the documented way to shadow a function on purpose; a lambda
    // stored under the name is meant to be called.
    let src = "def a\n  let options = \"x\"\n  options(1, 2)\nend\n\ndef b\n  stream = fn(x, y) { x + y }\n  stream(1, 2)\nend\n";
    assert!(
        shadowed(&lint(src)).is_empty(),
        "{:?}",
        shadowed(&lint(src))
    );
}

#[test]
fn a_name_the_program_declares_is_no_builtin_here() {
    let src = "def options(a, b)\n  a\nend\n\ndef c\n  options = \"x\"\n  options(1, 2)\nend\n";
    assert!(shadowed(&lint(src)).is_empty());
}

#[test]
fn a_call_in_another_function_does_not_count() {
    let src =
        "def a\n  options = \"x\"\n  options\nend\n\ndef b\n  options(\"/x\", \"a#b\")\nend\n";
    assert!(shadowed(&lint(src)).is_empty());
}

#[test]
fn the_test_dsl_counts_only_in_a_spec() {
    let src = "context = {\"a\": 1}\ncontext(\"when empty\") do\n  print(context)\nend\n";
    assert!(shadowed(&lint_with_path(src, Path::new("app/models/x.sl"))).is_empty());
    let found = shadowed(&lint_with_path(src, Path::new("tests/x_spec.sl")));
    assert_eq!(found.len(), 1, "{found:?}");
}

#[test]
fn shadowed_builtin_can_be_suppressed() {
    let src = "def a\n  # soli-lint-disable-next-line smell/shadowed-builtin\n  options = \"x\"\n  options(1, 2)\nend\n";
    assert!(shadowed(&lint(src)).is_empty());
}

/// `app/policies`, `app/mailers` and `app/subscribers` are auto-loaded like
/// the rest of the application (#691): a name declared there and read bare in
/// a controller is not undefined. The linter's own list used to leave them out.
#[test]
fn names_from_policies_mailers_and_subscribers_are_in_scope() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path();
    for (rel, source) in [
        ("app/policies/limits.sl", "max_edits = 3\n"),
        ("app/mailers/defaults.sl", "mail_from = \"a@b.c\"\n"),
        (
            "app/subscribers/audit/topics.sl",
            "audit_topic = \"audit\"\n",
        ),
    ] {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
    std::fs::create_dir_all(root.join("app/controllers")).unwrap();
    let src = "def edit(req)\n  [max_edits, mail_from, audit_topic, not_declared]\nend\n";
    let controller = root.join("app/controllers/posts_controller.sl");
    std::fs::write(&controller, src).unwrap();

    let undefined: Vec<String> = lint_with_path(src, &controller)
        .into_iter()
        .filter(|d| d.rule == "smell/undefined-local")
        .map(|d| d.message)
        .collect();
    assert_eq!(undefined.len(), 1, "{undefined:?}");
    assert!(undefined[0].contains("not_declared"), "{undefined:?}");
}
