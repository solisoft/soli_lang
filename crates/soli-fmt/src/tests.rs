//! Integration tests for the formatter — canonical-output checks and
//! idempotency (`fmt(fmt(x)) == fmt(x)`).

use super::format_source;

fn assert_fmt(input: &str, expected: &str) {
    let actual = format_source(input).expect("format_source failed");
    assert_eq!(
        actual.trim_end(),
        expected.trim_end(),
        "\n--- expected ---\n{}\n--- actual ---\n{}\n",
        expected,
        actual
    );
}

fn assert_idempotent(input: &str) {
    let once = format_source(input).expect("first format failed");
    let twice = format_source(&once).expect("second format failed");
    assert_eq!(
        once, twice,
        "fmt is not idempotent:\n--- once ---\n{}\n--- twice ---\n{}\n",
        once, twice
    );
}

#[test]
fn simple_let_const() {
    assert_fmt("let   x=1\nconst   Y=2\n", "let x = 1\nconst Y = 2\n");
}

#[test]
fn a_constraint_keeps_its_struct_field() {
    assert_fmt(
        "struct Order\n month:Int( 1 .. 12 )=1\n rate: Float(min: 0,max:1)?\n state: String(one_of: ['a','b'])\n code: String(format: '^\\\\d+$')\n lines: Array<Int(min: 1)>(max_length: 2) = []\nend\n",
        "struct Order\n  month: Int(1..12) = 1\n  rate: Float(0..1)?\n  state: String(one_of: [\"a\", \"b\"])\n  code: String(format: r\"^\\d+$\")\n  lines: Int(min: 1)[](max_length: 2) = []\nend\n",
    );
    assert_idempotent("struct Order\n  code: String(format: r'a\"\\d')\nend\n");
}

#[test]
fn binary_operator_spacing() {
    assert_fmt("let z=a+b*c-d\n", "let z = a + b * c - d\n");
}

#[test]
fn if_block_uses_ruby_style() {
    assert_fmt(
        "if x { print(1) } else { print(2) }\n",
        "if x\n  print(1)\nelse\n  print(2)\nend\n",
    );
}

#[test]
fn nested_function_uses_two_space_indent() {
    // Named declarations canonicalise to `def`, whichever keyword the source
    // used — `fn` is the lambda keyword.
    assert_fmt(
        "fn outer { fn inner { 1 } }\n",
        "def outer\n  def inner\n    1\n  end\nend\n",
    );
}

#[test]
fn class_with_methods_separated_by_blank_line() {
    // Empty parens are dropped on no-arg methods (`def first()` -> `def first`),
    // matching Soli's optional-parens convention.
    let src = "class A < B\n  def first()\n    1\n  end\n  def second()\n    2\n  end\nend\n";
    let expected = "class A < B\n  def first\n    1\n  end\n\n  def second\n    2\n  end\nend\n";
    assert_fmt(src, expected);
}

#[test]
fn single_stmt_block_if_collapses_to_postfix() {
    // Idiomatic Soli prefers postfix `expr if cond` for guard clauses
    // (per the language docs). The formatter rewrites block-form `if cond
    // <single-stmt> end` to postfix when it fits on one line.
    let src = "fn f(x)\n  if x == 0\n    return 0\n  end\n  return x * 2\nend\n";
    let expected = "def f(x)\n  return 0 if x == 0\n  return x * 2\nend\n";
    assert_fmt(src, expected);
}

#[test]
fn hash_literal_spacing() {
    assert_fmt(
        "let h={\"a\":1,\"b\":2}\n",
        "let h = {\"a\": 1, \"b\": 2}\n",
    );
}

#[test]
fn array_literal_spacing() {
    assert_fmt("let a=[1,2,3]\n", "let a = [1, 2, 3]\n");
}

#[test]
fn member_and_index_no_spaces() {
    assert_fmt("let v = obj . field [ 0 ]\n", "let v = obj.field[0]\n");
}

#[test]
fn comment_preserved_above_statement() {
    let src = "# top comment\nlet x = 1\n";
    let expected = "# top comment\nlet x = 1\n";
    assert_fmt(src, expected);
}

#[test]
fn slash_slash_comment_normalized_to_hash() {
    let src = "// a\nlet x = 1\n";
    let expected = "# a\nlet x = 1\n";
    assert_fmt(src, expected);
}

#[test]
fn blank_line_between_top_level_statements_preserved() {
    let src = "let x = 1\n\nlet y = 2\n";
    assert_fmt(src, src);
}

#[test]
fn blank_line_inside_an_if_body_preserved() {
    // Regression: the parser gives an `if` body's block a span whose line is
    // its *last* statement, so recording that as the block's "opening line"
    // pushed `last_emitted_line` past the body. `comment_fills_gap` then saw a
    // phantom comment above every statement and deleted the author's blank
    // lines — only inside `if`, since `for` / `while` spans start at the first
    // statement. Reported as "fmt removes the blank line before a return".
    let src = "def go(x)\n  if x\n    a()\n\n    b()\n  end\nend\n";
    assert_fmt(src, src);
}

#[test]
fn blank_line_before_return_inside_an_if_body_preserved() {
    // The shape it was reported from: a guard, a blank, then the return.
    let src = "def go(x)\n  if x\n    cleanup() unless x.nil?\n\n    return null\n  end\nend\n";
    assert_fmt(src, src);
}

#[test]
fn blank_line_inside_an_else_body_preserved() {
    let src = "def go(x)\n  if x\n    a()\n  else\n    b()\n\n    c()\n  end\nend\n";
    assert_fmt(src, src);
}

#[test]
fn three_or_more_blank_lines_collapse_to_one() {
    let src = "let x = 1\n\n\n\nlet y = 2\n";
    let expected = "let x = 1\n\nlet y = 2\n";
    assert_fmt(src, expected);
}

#[test]
fn import_statement() {
    assert_fmt("import \"./foo.sl\"\n", "import \"./foo.sl\"\n");
}

#[test]
fn call_with_named_args() {
    assert_fmt(
        "configure(port:3000,host:\"x\")\n",
        "configure(port: 3000, host: \"x\")\n",
    );
}

#[test]
fn lambda_inline_form() {
    assert_fmt("let f=fn(x){return x*2}\n", "let f = fn(x) { x * 2 }\n");
}

/// A lambda returning a block lambda: pass 1 prints the inner one as
/// `(fn(b) { … })` over three lines, and pass 2 put it back on one.
#[test]
fn idempotent_lambda_returning_a_lambda() {
    assert_idempotent("mul = fn(a) { |b| { a * b } }\nprint(mul(2)(3))\n");
}

#[test]
fn idempotent_controller_sample() {
    let src = "# A controller\nclass PostsController < Controller\n  def index(req)\n    let posts = Post.all()\n    return render(\"posts/index\", {\"posts\": posts})\n  end\nend\n";
    assert_idempotent(src);
}

#[test]
fn idempotent_class_with_static_method() {
    let src = "class Run\n  static def run_state_root\n    \"/tmp\"\n  end\n\n  static def run_log_path(repo)\n    run_state_root() + \"/\" + repo\n  end\nend\n";
    assert_idempotent(src);
}

#[test]
fn idempotent_nested_control_flow() {
    let src = "fn f(x)\n  if x > 0\n    while x > 0\n      x = x - 1\n    end\n  end\nend\n";
    assert_idempotent(src);
}

#[test]
fn idempotent_match_expression() {
    let src = "fn label(v)\n  match v {\n    42 => \"answer\",\n    _ => \"other\",\n  }\nend\n";
    assert_idempotent(src);
}

#[test]
fn idempotent_test_with_inline_lambda_assertion() {
    // Regression: `test("...", fn() { assert_eq(a, b) })` used to oscillate
    // between forms across fmt passes — the lambda's inline check used raw
    // source byte length (which depends on whether the source has the body
    // wrapped or inline) and the call's break heuristic added a +8 safety
    // margin that triggered false-positive wraps on borderline lines.
    let src = "describe(\"x\", fn() {\n  describe(\"y\", fn() {\n    test(\"⚙ prefix returns text-slate-500\", fn() {\n      assert_eq(task_log_line_class(\"⚙ some log\"), \"text-slate-500\")\n    })\n\n    test(\"returns empty when no reviews for the task\", fn() { assert_eq(CodeReview.for_task(\"p\", \"s\").length(), 0) })\n  })\n})\n";
    assert_idempotent(src);
}

#[test]
fn parse_error_propagates() {
    let res = format_source("class { broken");
    assert!(res.is_err(), "expected parse error, got {:?}", res);
}

// ----------------------------------------------------------------------------
// Round-trip safety: the formatter must never emit syntax the parser rejects.
// `assert_round_trip` verifies that the formatted output re-parses cleanly.
// ----------------------------------------------------------------------------

fn assert_round_trip(input: &str) {
    let formatted = format_source(input).expect("first format failed");
    // The output must lex + parse cleanly. We don't compare to a canonical
    // string here — that's what assert_fmt is for; this only catches
    // surface syntax the parser rejects.
    let tokens = crate::lexer::Scanner::new(&formatted)
        .scan_tokens()
        .unwrap_or_else(|e| {
            panic!(
                "formatted output failed to lex: {:?}\n---formatted---\n{}",
                e, formatted
            )
        });
    let _ = crate::parser::Parser::new(tokens)
        .parse()
        .unwrap_or_else(|e| {
            panic!(
                "formatted output failed to parse: {:?}\n---formatted---\n{}",
                e, formatted
            )
        });
}

// ---- Bug 1: string interpolation must emit Ruby-style #{...} ----

#[test]
fn string_interpolation_uses_hash_braces() {
    assert_fmt(
        "let name = \"Alice\"\nprint(\"Hello #{name}!\")\n",
        "let name = \"Alice\"\nprint(\"Hello #{name}!\")\n",
    );
}

#[test]
fn string_interpolation_round_trips() {
    assert_round_trip("let n = 1\nprint(\"n = #{n}\")\n");
}

#[test]
fn string_interpolation_idempotent() {
    assert_idempotent("let x = 1\nlet s = \"x=#{x}\"\n");
}

// ---- Bug 2: ternary `?:` must round-trip as `?:`, not `if-then-else` ----

#[test]
fn ternary_keeps_question_colon_form() {
    assert_fmt(
        "let s = x > 5 ? \"big\" : \"small\"\n",
        "let s = x > 5 ? \"big\" : \"small\"\n",
    );
}

#[test]
fn ternary_round_trips() {
    assert_round_trip("let s = x > 0 ? \"pos\" : \"neg\"\n");
}

#[test]
fn nested_ternary_round_trips() {
    assert_round_trip("let g = n >= 90 ? \"A\" : n >= 80 ? \"B\" : \"C\"\n");
}

// ---- Bug 3: interface bodies need `{ }` braces and `fn` keyword ----

#[test]
fn interface_is_written_in_the_end_form() {
    let src = "interface Drawable { fn draw() -> String\nfn scale(by: Float) }\n";
    assert_fmt(
        src,
        "interface Drawable\n  def draw -> String\n  def scale(by: Float)\nend\n",
    );
}

#[test]
fn interface_round_trips() {
    assert_round_trip(
        "interface Printable\n  def print -> String\n  def name(full: Bool) -> String\nend\n",
    );
}

/// An interface inside a module (a port of a bounded context) is kept, with
/// its comment, in the order written among the module's classes: `soli fmt`
/// once wrote the module back without it.
#[test]
fn an_interface_in_a_module_is_kept() {
    assert_fmt(
        "module Billing\n  # The port.\n  interface PaymentGateway extends Billing::Port\n    def charge(cents: Int) -> String\n  end\n\n  class Fake implements PaymentGateway\n  end\nend\n",
        "module Billing\n\n  # The port.\n  interface PaymentGateway extends Billing::Port\n    def charge(cents: Int) -> String\n  end\n\n  class Fake implements PaymentGateway\n  end\nend\n",
    );
    assert_idempotent(
        "module Billing\n  class Fake\n  end\n\n  interface Port\n    def x -> Int\n  end\nend\n",
    );
}

// ---- Bug 4: postfix `if` / `unless` must round-trip in postfix form ----

#[test]
fn postfix_if_preserved() {
    assert_fmt(
        "let x = 10\nprint(\"big\") if x > 5\n",
        "let x = 10\nprint(\"big\") if x > 5\n",
    );
}

#[test]
fn postfix_unless_preserved() {
    assert_fmt(
        "let x = 10\nprint(\"small\") unless x > 5\n",
        "let x = 10\nprint(\"small\") unless x > 5\n",
    );
}

/// A postfix guard whose value wraps must not flip to a block `if` on the
/// second pass.
///
/// `detect_postfix_if_kind` only scans the statement's first line, so once the
/// printer wrapped the value the trailing `if` was invisible to the next pass,
/// which expanded it to a block — `fmt(fmt(x)) != fmt(x)`. Found by
/// `fmt_corpus_test` on the EUI builder catalogue, where it blocked a release.
///
/// The formatter now prints the block form on the *first* pass, matching the
/// policy `guard_clause_to_rewrite` already applied when creating a guard.
#[test]
fn postfix_guard_with_a_wrapping_value_is_idempotent() {
    let src = concat!(
        "def icon(name, glyph, size)\n",
        "  return text(glyph, {\"size\": control_text_size(size), \"weight\": \"bold\"}) if name.nil?\n",
        "  return null\n",
        "end\n",
    );
    assert_idempotent(src);

    // And it settles on the block form rather than a stranded `if`.
    let once = format_source(src).expect("format_source failed");
    assert!(
        once.contains("if name.nil?\n"),
        "expected a block guard, got:\n{once}"
    );
    assert!(
        !once.contains(") if name.nil?"),
        "a wrapped value must not strand the postfix keyword:\n{once}"
    );
}

/// The same, for a value that is not a collection but simply too long: the
/// printer splits the arithmetic at an operator to stay under the line limit,
/// which strands the `if` just the same. Found by `fmt_corpus_test` on the
/// score catalogue (`eui_builders_score.sl`).
#[test]
fn postfix_guard_past_the_line_limit_is_idempotent() {
    let src = concat!(
        "def width(cw, changes, skip)\n",
        "  cw += (score_max(changes[\"key_from\"], 0 - changes[\"key_from\"]) - skip) * ",
        "(score_glyph(\"accidentalNatural\")[\"advance\"] + 0.1) + 0.5 if skip >= 0\n",
        "  cw\n",
        "end\n",
    );
    assert_idempotent(src);
    let once = format_source(src).expect("format_source failed");
    assert!(
        once.contains("if skip >= 0\n"),
        "expected a block guard, got:\n{once}"
    );
}

/// The other half of the same story: a postfix guard whose value wraps in the
/// *source* but which the printer collapses onto one line. `detect_postfix_if_kind`
/// stopped at the first newline, so the trailing `if` was invisible and pass 1
/// emitted a block; pass 2 then found a guard that fits and collapsed it back.
/// Both passes must now agree on the postfix form.
#[test]
fn a_postfix_guard_whose_source_wraps_is_recognised() {
    let src = concat!(
        "def f(parts, chosen, shown)\n",
        "  parts = parts.concat([\n",
        "    muted(str(chosen.length() - shown))\n",
        "  ]) if chosen.length() > shown\n",
        "  parts\n",
        "end\n",
    );
    assert_idempotent(src);
    let once = format_source(src).expect("format_source failed");
    assert!(
        once.contains("]) if chosen.length() > shown")
            || once.contains(") if chosen.length() > shown"),
        "expected the guard kept postfix on one line, got:\n{once}"
    );
}

/// A `#` comment inside the wrapped value must not be read as the keyword.
#[test]
fn a_comment_inside_a_wrapped_guard_is_not_its_keyword() {
    let src = concat!(
        "def f(xs, ok)\n",
        "  xs = xs.concat([\n",
        "    1 # keep this unless it is slow\n",
        "  ]) if ok\n",
        "  xs\n",
        "end\n",
    );
    assert_idempotent(src);
    let once = format_source(src).expect("format_source failed");
    assert!(
        !once.contains("unless ok"),
        "the comment's `unless` was taken for the guard's keyword:\n{once}"
    );
}

/// A nested array whose inner bracket is a method call's receiver — how the
/// EUI chart builders write a path list — survives formatting. (When `[[`
/// still opened a raw string, the printer emitted `concat([[` + a newline and
/// swallowed the rest of the file into a string.)
#[test]
fn a_nested_array_never_becomes_a_raw_string() {
    let src = concat!(
        "def f(paths, points, j)\n",
        "  paths = paths.concat([[0, chart_role(j), 2].concat(flatten_points(points))])\n",
        "  paths\n",
        "end\n",
    );
    let once = format_source(src).expect("format_source failed");
    // What comes out is still the same program.
    assert_idempotent(src);
    let tokens = crate::lexer::Scanner::new(&once)
        .scan_tokens()
        .expect("the formatted output no longer lexes");
    assert!(
        crate::parser::Parser::new(tokens).parse().is_ok(),
        "the formatted output no longer parses:\n{once}"
    );
}

/// The short form still stays postfix — the fix must not expand every guard.
#[test]
fn postfix_guard_that_fits_stays_postfix() {
    assert_fmt(
        "def f(x)\n  return 1 if x.nil?\n  return 2\nend\n",
        "def f(x)\n  return 1 if x.nil?\n  return 2\nend\n",
    );
}

#[test]
fn postfix_unless_strips_synthetic_not() {
    // Parser desugars `expr unless cond` to `If { !cond, then: expr }`.
    // The formatter must emit `unless cond` again, NOT `unless !cond`.
    let formatted = format_source("let y = 3\nprint(\"x\") unless y > 5\n").unwrap();
    assert!(
        formatted.contains("unless y > 5"),
        "must emit `unless y > 5`, got:\n{}",
        formatted
    );
    assert!(
        !formatted.contains("unless !"),
        "must NOT double-negate the unless cond, got:\n{}",
        formatted
    );
}

#[test]
fn block_if_with_else_stays_block_form() {
    // Block form is preserved when there's an else branch (postfix has
    // no else-form), so the formatter must not collapse it to postfix.
    let src = "if x > 5\n  print(\"big\")\nelse\n  print(\"small\")\nend\n";
    assert_fmt(src, src);
}

#[test]
fn postfix_if_round_trips() {
    assert_round_trip("let a = 10\nprint(\"ok\") if a > 0\n");
}

#[test]
fn blank_line_after_return_guard() {
    // An early return is separated from the body that follows.
    let src = "def f(x)\n  return nil if x.blank?\n  work(x)\nend\n";
    let expected = "def f(x)\n  return nil if x.blank?\n\n  work(x)\nend\n";
    assert_fmt(src, expected);
    assert_idempotent(src);
}

#[test]
fn no_blank_line_between_consecutive_returns() {
    // A run of guards reads as one paragraph — the blank goes after the last
    // of them, not between each pair.
    let src = "def f(x)\n  return 0 if x.nil?\n  return 1 if x == 0\n  compute(x)\nend\n";
    let expected = "def f(x)\n  return 0 if x.nil?\n  return 1 if x == 0\n\n  compute(x)\nend\n";
    assert_fmt(src, expected);
    assert_idempotent(src);
}

#[test]
fn comment_only_catch_body_stays_inside_the_block() {
    // Regression: a `rescue` whose entire body is a comment lost it — with no
    // statement to flush before, the comment escaped past the `end` and read as
    // documenting whatever followed. Idempotency matters as much as placement:
    // the `catch` keyword's line is written by the caller, so it must be
    // recorded or the comment gains a blank line above it on the second pass.
    let src = "def up(db)\n  begin\n    db.create_collection(\"events\")\n  rescue\n    # already exists\n  end\nend\n";
    let expected = "def up(db)\n  try\n    db.create_collection(\"events\")\n  catch\n    # already exists\n  end\nend\n";
    assert_fmt(src, expected);
    assert_idempotent(src);
}

#[test]
fn blank_line_under_a_file_header_comment_survives() {
    // Regression: the paragraph check measures from the previous statement, so
    // with no previous statement it never ran and the blank under a file header
    // was deleted — while an identical gap further down the file was kept.
    let src = "# Migration: create_users\n# Generated by: soli\n\ndef up(db)\n  x = 1\nend\n";
    assert_fmt(src, src);
    assert_idempotent(src);
}

#[test]
fn no_blank_line_added_under_an_attached_header_comment() {
    // The mirror case: no gap in the source means no blank in the output, or
    // `# soli-lint-disable-next-line` would drift off its target.
    let src = "# soli-lint-disable-next-line naming/snake-case\nlet badName = 1\n";
    assert_fmt(src, src);
    assert_idempotent(src);
}

#[test]
fn multiline_raw_string_keeps_its_quotes() {
    // Regression: a multi-line raw SDBQL query was re-emitted as an escaped
    // double-quoted string — semantics preserved, but the query collapsed onto
    // one line whose length then tripped `style/line-length`. Raw literals are
    // copied from source instead.
    let src = "def up(db)\n  db.query(\"\"\"\n    FOR p IN posts\n      RETURN p\n  \"\"\")\nend\n";
    assert_fmt(src, src);
    assert_idempotent(src);
    let out = format_source(src).unwrap();
    assert!(
        !out.contains("\\n"),
        "raw string must not be escaped:\n{}",
        out
    );
}

#[test]
fn single_line_raw_string_keeps_its_r_prefix() {
    let src = "let win = r\"C:\\Users\\name\"\nlet re = r\"\\d+\\.\\d+\"\n";
    assert_fmt(src, src);
    assert_idempotent(src);
}

#[test]
fn triple_quoted_string_holding_quotes_round_trips() {
    // `"` and `""` are content inside `"""…"""`; the re-lex in
    // `raw_string_source` is what keeps this from mis-slicing.
    let src = "let odd = \"\"\"say \"hi\" and \"\"twice\"\" \"\"\"\n";
    assert_fmt(src, src);
    assert_round_trip(src);
}

#[test]
fn double_brackets_are_a_nested_array() {
    // `[[` no longer opens a raw string: the printer writes nested arrays with
    // their brackets together.
    assert_fmt(
        "let pairs = [ [\"a\", 1], [\"b\", 2] ]\n",
        "let pairs = [[\"a\", 1], [\"b\", 2]]\n",
    );
}

#[test]
fn escaped_string_with_newline_stays_escaped() {
    // Only *raw* literals are copied from source — a `"a\nb"` keeps the form
    // the author chose rather than being rewritten into brackets.
    assert_fmt(
        "let esc = \"line\\nbreak\"\n",
        "let esc = \"line\\nbreak\"\n",
    );
}

#[test]
fn no_blank_line_between_return_and_end() {
    // Nothing to separate the return from — the next line is the `end`.
    let src = "def f(x)\n  log(x)\n  return x * 2\nend\n";
    assert_fmt(src, src);
    assert_idempotent(src);
}

#[test]
fn existing_blank_line_after_return_not_doubled() {
    let src = "def f(x)\n  return nil if x.blank?\n\n  work(x)\nend\n";
    assert_fmt(src, src);
    assert_idempotent(src);
}

#[test]
fn blank_line_after_return_guard_precedes_next_statements_comment() {
    // The blank separates the guard from the paragraph below it, so it lands
    // above the comment that leads that paragraph — not between the comment
    // and the statement it documents.
    let src = "def f(x)\n  return nil if x.blank?\n  # then do the work\n  work(x)\nend\n";
    let expected = "def f(x)\n  return nil if x.blank?\n\n  # then do the work\n  work(x)\nend\n";
    assert_fmt(src, expected);
    assert_idempotent(src);
}

#[test]
fn no_blank_line_before_comment_starting_block_body() {
    // Regression: a comment as the first line of an `if` body must not gain a
    // spurious blank line above it. The block opener line is now recorded so
    // the comment's gap is measured from the opener, not from the statement
    // before the block (which previously looked like a paragraph break).
    let src = "fn f\n  x = 1\n  if cond\n    # first body line\n    y = 2\n  end\nend\n";
    let out = format_source(src).unwrap();
    assert!(
        !out.contains("if cond\n\n"),
        "no blank line should be inserted between `if` and its leading body comment:\n{}",
        out
    );
    assert_idempotent(src);
}

#[test]
fn long_typed_signature_wraps_under_line_limit() {
    // Regression: the param-list width estimate must account for the `: Type`
    // annotations, so a wide typed signature breaks across lines instead of
    // overflowing the line-length limit the linter enforces.
    let src = "class C\n  def self.init_params(referer: String, product_id: String, file: String, locale: String, country: String, code_integration: String) -> Hash\n    return {}\n  end\nend\n";
    let out = format_source(src).unwrap();
    assert!(
        out.lines().all(|l| l.chars().count() <= 120),
        "signature must wrap so no line exceeds 120 chars:\n{}",
        out
    );
    assert!(
        out.contains("static def init_params(\n"),
        "params should break onto their own lines:\n{}",
        out
    );
    assert_idempotent(src);
}

#[test]
fn long_named_arg_call_wraps_under_line_limit() {
    // Regression: the call-arg width estimate must count the `name: ` prefix of
    // named arguments, so a wide named-argument call breaks instead of
    // overflowing the line-length limit.
    let src = "class C\n  def show\n    params = CswClient.base_params(referer, image_height: SalesupFlow.image_height(), image_width: SalesupFlow.image_width())\n    return params\n  end\nend\n";
    let out = format_source(src).unwrap();
    assert!(
        out.lines().all(|l| l.chars().count() <= 120),
        "call must wrap so no line exceeds 120 chars:\n{}",
        out
    );
    assert_idempotent(src);
}

#[test]
fn postfix_unless_round_trips() {
    assert_round_trip("let a = 10\nprint(\"ok\") unless a < 0\n");
}

#[test]
fn postfix_return_if_round_trips() {
    assert_round_trip("fn f(x)\n  return null if x == 0\n  return x * 2\nend\n");
}

#[test]
fn postfix_if_idempotent() {
    assert_idempotent("let a = 10\nprint(\"big\") if a > 5\nprint(\"small\") unless a > 5\n");
}

// ---- Bug 5: static blocks need `{ ... }` braces (no `end` form) ----

#[test]
fn static_block_uses_braces() {
    let src = "class Hooks\n  static {\n    this.x = 1\n  }\nend\n";
    let formatted = format_source(src).expect("fmt failed");
    assert!(
        formatted.contains("static {"),
        "static block must keep braces, got:\n{}",
        formatted
    );
    assert!(
        !formatted.contains("static\n"),
        "static must NOT use end-form, got:\n{}",
        formatted
    );
}

#[test]
fn static_block_round_trips() {
    assert_round_trip(
        "class Hooks\n  static {\n    this.before_action = fn(req) { req }\n  }\nend\n",
    );
}

#[test]
fn static_block_idempotent() {
    assert_idempotent("class A\n  static {\n    this.x = 1\n    this.y = 2\n  }\nend\n");
}

// ---- Block argument syntax: `&{ |params| body }` and `&identifier` ----

#[test]
fn block_arg_variable_reference_preserved() {
    // `.map(&double)` — block arg that's a variable reference, not a lambda.
    // The `&identifier` form must round-trip as-is.
    assert_round_trip("let f = fn(x) { x * 2 }\nlet r = [1, 2].map(&f)\n");
}

#[test]
fn inline_lambda_arg_round_trips() {
    assert_round_trip("let r = [1, 2, 3].map(|x| x * 2)\n");
}

#[test]
fn inline_lambda_arg_idempotent() {
    assert_idempotent("let r = [1, 2, 3].map(|x| x * 2).filter(|y| y > 2)\n");
}

// ---- Corpus-level safety: a bouquet of constructs together ----

#[test]
fn fmt_then_reparse_complex_program() {
    let src = r#"
# Demo
class Counter
  count: Int

  new()
    this.count = 0
  end

  def increment() -> Void
    this.count = this.count + 1
  end

  def reset_if_big() -> Void
    return if this.count < 10

    this.count = 0
  end
end

interface Named { fn name() -> String }

let c = new Counter()
c.increment()
print("count = #{c.count}")
let label = c.count > 5 ? "big" : "small"
print(label) if c.count > 0
print("none") unless c.count > 0
let xs = [1, 2, 3]
xs.each(|x| print(x))
"#;
    assert_round_trip(src);
    assert_idempotent(src);
}

// ---------------------------------------------------------------------------
// Regressions: `soli fmt` output must survive `soli lint`.
//
// All four of these shipped together and were caught by running `soli fmt`
// followed by `soli lint` on a real app: the formatter emitted code that
// either failed to parse, exceeded the line limit, or quietly meant something
// different from what went in.
// ---------------------------------------------------------------------------

/// Asserts no line of the formatted output exceeds the limit `style/line-length`
/// enforces, in characters as the lint rule counts them.
fn assert_within_line_limit(input: &str) {
    let out = format_source(input).expect("format failed");
    let long: Vec<_> = out
        .lines()
        .filter(|l| l.chars().count() > super::printer::MAX_LINE_LENGTH)
        .collect();
    assert!(
        long.is_empty(),
        "formatter emitted lines over {} characters (style/line-length would reject):\n{}\n--- full output ---\n{}",
        super::printer::MAX_LINE_LENGTH,
        long.join("\n"),
        out
    );
}

#[test]
fn block_unless_over_or_keeps_its_parens() {
    // `unless a || b` desugars to `Not(Or(a, b))`. Printing the operand bare
    // gives `!a || b` — that is `(!a) || b`, a different program. This was a
    // silent behaviour change, not just a formatting nit.
    let src =
        "fn f(a, b)\n  unless a || b\n    return \"neither\"\n  end\n  return \"some\"\nend\n";
    let expected = "def f(a, b)\n  return \"neither\" unless a || b\n  return \"some\"\nend\n";
    assert_fmt(src, expected);
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn long_unless_or_throw_stays_a_block_across_passes() {
    // The OAuth scaffold: first pass used to emit `if !(a || b)` and the
    // second pass then collapsed it to a wrapped postfix `throw … if`, so
    // `fmt(fmt(x)) != fmt(x)` and the corpus test failed.
    let src = "\
class GoogleOauth
  static def complete!(code) -> Any
    let profile = fetch()
    unless profile[\"email_verified\"] == true || profile[\"email_verified\"] == \"true\"
      throw \"Google: email is not verified\"
    end
    profile
  end
end
";
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn block_unless_over_and_keeps_its_parens() {
    let src = "fn f(a, b)\n  unless a && b\n    return 1\n  end\n  return 2\nend\n";
    let expected = "def f(a, b)\n  return 1 unless a && b\n  return 2\nend\n";
    assert_fmt(src, expected);
    assert_idempotent(src);
}

#[test]
fn wrapped_logical_keeps_the_operator_on_the_first_line() {
    // A Soli statement ends at its line break, so a continuation opening with
    // `&&` is a parse error. The operator has to trail.
    let src = "fn f(attrs, list)\n  if attrs.keys().includes?(\"title\") && ProductList.title_taken?(list.point_of_sale_id, attrs[\"title\"], list._key)\n    return unprocessable()\n  end\n  return ok()\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(
        !out.lines()
            .any(|l| l.trim_start().starts_with("&&") || l.trim_start().starts_with("||")),
        "a continuation line must not open with a logical operator:\n{}",
        out
    );
    assert_round_trip(src);
    assert_idempotent(src);
    assert_within_line_limit(src);
}

#[test]
fn wrapped_logical_in_postfix_guard_reparses() {
    let src = "fn f(point_of_sale)\n  unless point_of_sale.nil? || point_of_sale.delivery_enabled == true || point_of_sale.pickup_enabled == true\n    return \"no delivery here at all\"\n  end\n  return null\nend\n";
    assert_round_trip(src);
    assert_idempotent(src);
    assert_within_line_limit(src);
}

#[test]
fn wide_string_arg_does_not_overflow_the_line() {
    // The per-arg width estimate used to be clamped at 60, so a call with one
    // long string argument was judged to fit and printed past the limit.
    let src = "fn f(point_of_sale_id)\n  builder = Cart.where(\"doc.point_of_sale_id == @pos && doc.paid_at != null && doc.delivered_at == null\", {\"pos\": point_of_sale_id})\n  return builder\nend\n";
    assert_within_line_limit(src);
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn many_arg_call_of_long_strings_wraps() {
    let src = "fn f(produit)\n  response = deposer_json(\"/admin/products/#{produit._key}/picture\", \"picture\", \"point.png\", \"image/png\", \"des-octets\")\n  return response\nend\n";
    assert_within_line_limit(src);
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn short_array_of_long_strings_wraps_on_width() {
    // Three elements starting below column 20 hit neither count-based break
    // rule, so the array printed on one 121-char line.
    let src = "fn f\n  for chemin in [\"/admin/products/inconnu\", \"/admin/products/inconnu/delete\", \"/admin/products/inconnu/picture/delete\"]\n    print(chemin)\n  end\nend\n";
    assert_within_line_limit(src);
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn string_literal_width_counts_both_quotes() {
    // A string literal's span excludes its closing quote; the estimator has to
    // compute the width itself or every call containing strings reads narrow.
    let e = crate::ast::expr::Expr {
        kind: crate::ast::expr::ExprKind::StringLiteral("abc".to_string()),
        span: crate::span::Span::default(),
    };
    assert_eq!(super::expressions::ast_inline_width("", &e), 5); // `"abc"`
}

// ---------------------------------------------------------------------------
// Canonical spellings for named declarations and block arguments.
// ---------------------------------------------------------------------------

#[test]
fn top_level_declaration_uses_def_not_fn() {
    // `fn` is the lambda keyword. Named declarations are `def` at every level,
    // matching the controllers the language docs show.
    assert_fmt(
        "def index(req)\n  return render(\"home\")\nend\n",
        "def index(req)\n  return render(\"home\")\nend\n",
    );
    assert_idempotent("def index(req)\n  return render(\"home\")\nend\n");
}

#[test]
fn lambdas_keep_the_fn_keyword() {
    // Only *declarations* move to `def` — a lambda expression stays `fn`.
    assert_fmt(
        "let add = fn(a, b) { a + b }\n",
        "let add = fn(a, b) { a + b }\n",
    );
}

#[test]
fn an_abstract_class_keeps_its_bodiless_methods() {
    let src = "abstract class Shape\n  abstract def area -> Float\n\n  def describe\n    \"shape\"\n  end\nend\n";
    let out = format_source(src).expect("fmt failed");
    assert!(out.starts_with("abstract class Shape\n"), "{out}");
    assert!(out.contains("  abstract def area -> Float\n"), "{out}");
    assert!(!out.contains("throw"), "{out}");
    assert_round_trip(src);
}

#[test]
fn interface_extends_and_generics_round_trip() {
    let src = "interface Repo<T> extends Named, Counted\n  def find(id: Int) -> T\nend\n\nclass R implements Repo<String>, Named\n  def find(id)\n    \"x\"\n  end\nend\n";
    let out = format_source(src).expect("fmt failed");
    assert!(
        out.contains("interface Repo<T> extends Named, Counted\n"),
        "{out}"
    );
    assert!(
        out.contains("class R implements Repo<String>, Named\n"),
        "{out}"
    );
    assert_round_trip(src);
}

#[test]
fn an_empty_interface_round_trips() {
    assert_round_trip("interface Marker\nend\n");
}

#[test]
fn class_body_dsl_keeps_do_end() {
    // `do … end` and `&{ … }` parse to the same Lambda, so the formatter picks
    // one. It must be `do … end` — rewriting a declarative DSL into `&{ … }`
    // was unreadable and fought the documented idiom.
    let src = "class Cart < Model\n  state_machine :state do\n    event :pay do\n      transition from: A, to: B\n    end\n  end\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(
        out.contains("state_machine(:state) do") && out.contains("event(:pay) do"),
        "declarative DSL blocks must keep `do … end`:\n{}",
        out
    );
    assert!(
        !out.contains("&{"),
        "no `&{{ … }}` rewrite expected:\n{}",
        out
    );
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn method_call_block_needs_no_empty_parens() {
    let src = "def run\n  items.each do |item|\n    print(item)\n  end\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(
        out.contains("items.each do |item|"),
        "expected bare `items.each do |item|`, got:\n{}",
        out
    );
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn one_line_brace_block_stays_on_one_line() {
    // `soli fmt` turned every brace block into a three-line `do … end`.
    assert_fmt("data.each {|x| x + 2 }\n", "data.each { |x| x + 2 }\n");
    assert_fmt(
        "ys = data.map { |x| x * 2 }\n",
        "ys = data.map { |x| x * 2 }\n",
    );
    assert_fmt(
        "total = pairs.map { |k, v| v }.sum\n",
        "total = pairs.map { |k, v| v }.sum\n",
    );
    // After a call with parentheses, and with a block parameter.
    assert_round_trip("found = find_all(items, 2) { |x| x > 2 }\n");
    assert_idempotent("found = find_all(items, 2) { |x| x > 2 }\n");
    assert_idempotent("data.each {|x| x + 2 }\n");
    assert_round_trip("ys = data.select { |x| x > 2 }.map { |x| x * 2 }\n");
}

#[test]
fn a_kept_brace_block_never_leaves_a_line_over_the_limit() {
    // The `soli generate scim` model: a chain written over lines, joined by
    // the formatter. The first block fits up to its `}`, but the line goes on.
    let src = "def members\n  ScimMembership.where({\"group_id\": @_key}).all\n    .map { |membership| User.find_by(\"_key\", membership.user_id) }\n    .filter { |user| !user.nil? }\nend\n";
    let out = format_source(src).expect("format failed");
    let longest = out.lines().map(|l| l.chars().count()).max().unwrap_or(0);
    assert!(
        longest <= super::printer::MAX_LINE_LENGTH,
        "a line of {longest} columns:\n{out}"
    );
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn a_do_block_or_a_brace_block_over_lines_stays_do_end() {
    // What the author wrote as `do … end` keeps that form, even when short.
    let src = "data.each do |x|\n  print(x)\nend\n";
    assert_fmt(src, src);
    // A brace block written over several lines, or with two statements,
    // becomes `do … end`.
    assert_fmt(
        "data.each { |x|\n  print(x)\n}\n",
        "data.each do |x|\n  print(x)\nend\n",
    );
    // A one-line brace block that would overflow the line limit too.
    let long = format!("data.each {{ |x| print(\"{}\") }}\n", "y".repeat(120));
    let out = format_source(&long).expect("format failed");
    assert!(out.starts_with("data.each do |x|\n"), "got:\n{}", out);
}

#[test]
fn form_builder_block_round_trips() {
    let src = "def show(post)\n  form_with(post) do |f|\n    f.submit(\"Save\")\n  end\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(
        out.contains("form_with(post) do |f|"),
        "expected `form_with(post) do |f|`, got:\n{}",
        out
    );
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn block_in_a_condition_falls_back_to_brace_form() {
    // A `do` in an `if` condition would be swallowed by the surrounding
    // grammar, so a block argument there keeps the unambiguous `&{ … }` form
    // and the output still has to reparse.
    let src = "def run(items)\n  if items.any(&{ |x| x.active })\n    print(1)\n  end\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(
        !out.lines().any(|l| l.contains("if ") && l.contains(" do")),
        "a condition must not sprout a trailing `do`:\n{}",
        out
    );
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn symbol_to_proc_shorthand_round_trips() {
    // `&:total` lowers to `|__it| __it.total`; printing the lowered form back
    // out lost the shorthand the source was written with.
    assert_fmt(
        "def f(lines)\n  return int(lines.map(&:total).sum)\nend\n",
        "def f(lines)\n  return int(lines.map(&:total).sum)\nend\n",
    );
    assert_round_trip("def f(lines)\n  return lines.map(&:total)\nend\n");
    assert_idempotent("def f(lines)\n  return int(lines.map(&:total).sum)\nend\n");
}

#[test]
fn symbol_to_proc_with_predicate_suffix_round_trips() {
    assert_fmt(
        "def f(rows)\n  return rows.filter(&:active?)\nend\n",
        "def f(rows)\n  return rows.filter(&:active?)\nend\n",
    );
    assert_idempotent("def f(rows)\n  return rows.filter(&:active?)\nend\n");
}

// ---------------------------------------------------------------------------
// Semantics-preserving regressions.
//
// Both cases below were found after a whole-project `soli fmt` run silently
// broke a working app: the formatter is only allowed to change layout, and
// these are the two places it changed meaning instead.
// ---------------------------------------------------------------------------

#[test]
fn controller_hook_assignment_form_survives_formatting() {
    // `this.before_action(:index) = fn(req) {…}` is desugared by the parser
    // into `this.before_action(:index, fn(req) {…})`, so both spellings reach
    // the printer as one AST node. They are NOT interchangeable: the hook
    // registry (`registry.rs::extract_all_action_specific_function_sources`)
    // scans raw source for `") = "` followed by `fn`. Printing the call form
    // still parses and still runs — it just registers no hook, so the handler
    // silently never fires. Reformatting must therefore round-trip the
    // assignment spelling verbatim.
    let src = "class BoardController\n  static {\n    this.before_action(:index) = fn(req) { @project = Project.find(1) }\n  }\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(
        out.contains(") = fn"),
        "the registry's `\") = \"` marker must survive formatting:\n{}",
        out
    );
    assert_idempotent(src);
}

#[test]
fn controller_hook_assignment_with_several_action_filters() {
    let src = "class C\n  static {\n    this.before_action(:show, :edit, :update) = fn(req) { require_login(req) }\n  }\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(
        out.contains("this.before_action(:show, :edit, :update) = fn"),
        "{}",
        out
    );
    assert_idempotent(src);
}

#[test]
fn zero_argument_call_assignment_keeps_its_parens() {
    // `foo() = value` desugars to `foo(value)`; the gap that identifies the
    // assignment form sits between the callee and the only argument.
    assert_fmt("hook() = handler\n", "hook() = handler\n");
    assert_idempotent("hook() = handler\n");
}

#[test]
fn ordinary_calls_are_not_rewritten_as_assignments() {
    // The inverse guard: comparison operators inside an argument list must not
    // be mistaken for the assignment form's `=`.
    assert_fmt("plain_call(a, b)\n", "plain_call(a, b)\n");
    assert_fmt("eq_check(a == b, c)\n", "eq_check(a == b, c)\n");
    assert_fmt("cmp(a, b >= c)\n", "cmp(a, b >= c)\n");
    assert_fmt(
        "named_call(host: \"x\", port: 1)\n",
        "named_call(host: \"x\", port: 1)\n",
    );
}

#[test]
fn multiline_sdbql_block_blocks_the_postfix_rewrite() {
    // Collapsing `if cond { rows = @sdbql{…} }` to postfix strands the `if`
    // on the line after the block's closing `}`, which does not parse — the
    // formatter produced a file that would not boot.
    let src = "def f(keys)\n  rows = []\n  if keys.length() > 0 {\n    rows = @sdbql{\n      FOR d IN docs FILTER d._key IN #{keys} RETURN d\n    }\n  }\n  return rows\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(
        out.contains("if keys.length() > 0\n"),
        "the block form must be kept:\n{}",
        out
    );
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn multiline_raw_string_blocks_the_postfix_rewrite() {
    // Same failure through the other verbatim-printed construct: `"""…"""` is
    // re-emitted from source bytes, newlines included.
    let src =
        "def f(c)\n  b = 1\n  if c {\n    b = \"\"\"\nraw1\nraw2\n\"\"\"\n  }\n  return b\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(
        out.contains("if c\n"),
        "the block form must be kept:\n{}",
        out
    );
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn single_line_sdbql_still_collapses_to_postfix() {
    // The guard is about embedded newlines, not about SDBQL — a one-line
    // query parses fine in postfix position and should keep collapsing.
    let src = "def f(c)\n  one = 1\n  if c {\n    one = @sdbql{ FOR x IN y RETURN x }\n  }\n  return one\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(
        out.contains("@sdbql{ FOR x IN y RETURN x } if c"),
        "a single-line query should still collapse:\n{}",
        out
    );
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn postfix_guard_expanded_to_a_block_takes_no_semicolon_before_a_bracket_line() {
    // `return [..4 items..] if …` wraps, so the formatter prints it as a
    // block; the `[` line after it must not get a stray `;` of its own.
    let input = "def tw_sides(which)\n  return [true, false, false, false] if which == \"t\"\n  return [false, true, false, false] if which == \"r\"\n\n  [true, true, true, true]\nend\n";
    let out = format_source(input).expect("format_source failed");
    assert!(!out.contains("\n;"), "stray semicolon line:\n{out}");
    let tokens = crate::lexer::Scanner::new(&out).scan_tokens().expect("lex");
    crate::parser::Parser::new(tokens)
        .parse()
        .unwrap_or_else(|e| panic!("formatted output does not parse: {e:?}\n{out}"));
    assert_idempotent(input);
}

#[test]
fn postfix_guard_before_a_bracket_line_needs_no_semicolon() {
    // A line opening with `[` (or `(`) starts a new statement, so the guard
    // kept on one line needs no `;` to stop it being read as an index.
    let src = "def h(w)\n  return [1, 2] if w == \"a\"\n\n  [3]\nend\n";
    assert_fmt(src, src);
    assert_idempotent(src);
}

#[test]
fn private_methods_keep_their_visibility() {
    // A `private` section, and the per-method modifier, both come out as a
    // section — and neither is dropped (it used to be, making them public).
    let section = "class A\n  def run\n    1\n  end\n\n  private\n\n  def _a\n    2\n  end\n\n  def _b\n    3\n  end\nend\n";
    assert_fmt(section, section);
    assert_idempotent(section);

    let modifier = "class B\n  def a\n    1\n  end\n\n  private def b\n    2\n  end\n\n  def c\n    3\n  end\nend\n";
    assert_fmt(
        modifier,
        "class B\n  def a\n    1\n  end\n\n  private\n\n  def b\n    2\n  end\n\n  public\n\n  def c\n    3\n  end\nend\n",
    );
    assert_idempotent(modifier);
}

#[test]
fn unicode_and_control_escapes_survive_formatting() {
    // A literal written with `\u` / `\e` / `\0` stays as written: re-escaping
    // its value put an invisible no-break space or a raw ESC byte in the file.
    let src = "a = \"caf\\u00e9\"\nb = \"\\e[1m\\u{1F600}\\0\"\nc = \"nbsp:\\u{a0}\"\n";
    assert_fmt(src, src);
    assert_idempotent(src);
    // In an interpolated string the value is re-escaped: control and
    // invisible characters come out as escapes, printable ones as themselves.
    assert_fmt(
        "d = \"#{x}\\e[0m\\u00e9\\u200b\"\n",
        "d = \"#{x}\\e[0mé\\u{200b}\"\n",
    );
}

#[test]
fn long_rescue_modifier_stays_on_its_line() {
    // Breaking before `rescue` put it at the start of a line, where — inside a
    // `try`/`begin` body — it reads as the block's catch clause, so the
    // modifier no longer applied to its expression.
    let src = "try\n  data = fetch_the_remote_document(\"https://example.com/a/very/long/path\", timeout: 30, retries: 5) rescue nil\n  print(data)\ncatch error\n  print(error)\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(
        out.contains(") rescue nil\n"),
        "the rescue modifier left its expression's line:\n{}",
        out
    );
    assert!(
        !out.lines().any(|l| l.trim_start().starts_with("rescue")),
        "a line opens with `rescue`:\n{}",
        out
    );
    assert_round_trip(src);
    assert_idempotent(src);
}

#[test]
fn line_opening_with_paren_is_not_glued_to_the_line_above() {
    // `b` then `(a + b) * 2` on the next line used to parse as the call
    // `b((a + b)) * 2`, which the formatter then printed on one line.
    let src = "def compute(a, b)\n  total = a + b\n  (a + b) * 2\nend\n";
    assert_fmt(src, src);
    assert_idempotent(src);
}

#[test]
fn nil_comparisons_preserve_equality_even_when_nil_predicate_is_shadowed() {
    for src in [
        "ok = x == nil\n",
        "ok = nil == user.email\n",
        "ok = rows != nil\n",
        "ok = result[\"records\"] != null\n",
        "h = {\"nil?\": true}\nprint(h == nil)\n",
    ] {
        assert_fmt(src, src);
        assert_idempotent(src);
    }
}

#[test]
fn a_nil_comparison_on_an_operator_expression_is_left_as_written() {
    // `a + b.nil?` would test `b` alone.
    assert_fmt("ok = a + b == nil\n", "ok = a + b == nil\n");
    assert_fmt("ok = (a + b) != nil\n", "ok = (a + b) != nil\n");
}

#[test]
fn a_type_first_match_pattern_keeps_its_order() {
    // `n: Int` does not parse: Int is a keyword.
    let src = "x = match v {\n  Int: n => n,\n  nil => 0,\n  _ => 1,\n}\n";
    assert_fmt(src, src);
}

#[test]
fn an_interpolated_block_call_stays_on_one_line() {
    // Printing the block's body on its own lines split the string literal,
    // and the output no longer lexed.
    let src = "s = \"#{[1, 2].map { |x| x * 2 }.join(\",\")}\"\n";
    let out = format_source(src).expect("format_source failed");
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(format_source(&out).is_ok());
    assert_idempotent(src);
}

#[test]
fn a_class_type_pattern_keeps_its_name() {
    // `_: Shape` does not parse: `_` is the wildcard.
    let src = "x = match v {\n  shape: Shape => 1,\n  _ => 0,\n}\n";
    assert_fmt(src, src);
}

#[test]
fn invariants_survive_formatting() {
    // Invariants sit in their own AST list: the printer dropped them.
    let src = "class Amount < ValueObject\n  cents: Int\n  invariant(:cents, \"must not be negative\") { @cents >= 0 }\n  invariant(\"cents fit\") { @cents < 100 }\nend\n";
    assert_fmt(
        src,
        "class Amount < ValueObject\n  cents: Int\n  invariant(:cents, \"must not be negative\") do\n    @cents >= 0\n  end\n  invariant(\"cents fit\") do\n    @cents < 100\n  end\nend\n",
    );
    assert_idempotent(src);
}

#[test]
fn after_commit_keeps_its_bare_block_form() {
    // No parentheses added, whichever spelling the author used.
    let src = "after_commit do\n  print(1)\nend\n";
    assert_fmt(src, src);
    assert_idempotent(src);
    let braces = "after_commit { print(1) }\n";
    assert_fmt(braces, braces);
    assert_idempotent(braces);
}

#[test]
fn a_value_field_list_round_trips() {
    let src = "class Quote < Model\n  value_field :lines, [Line]\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(out.contains("[Line]"), "{out}");
    assert_idempotent(src);
}

#[test]
fn a_private_nested_class_keeps_its_modifier() {
    let src = "module Billing\n  private class Ledger\n  end\nend\n";
    let out = format_source(src).expect("format failed");
    assert!(out.contains("private class Ledger"), "{out}");
    assert_idempotent(src);
}

// ---- A string nested in `#{…}` is part of the literal, not code ----
//
// The comment scanner closed the outer literal at the first quote inside the
// interpolation, read `//TEXT") …` as a comment, and the printer appended it
// after the statement — once more on every run.

fn assert_unchanged_and_idempotent(src: &str) {
    let once = format_source(src).expect("format failed");
    assert_eq!(once, src, "fmt changed the source");
    let twice = format_source(&once).expect("second format failed");
    assert_eq!(twice, once, "fmt is not idempotent");
}

#[test]
fn slashes_in_a_string_nested_in_an_interpolation_are_not_a_comment() {
    for src in [
        "msg = \"#{doc.fetch(\".//TEXT\") ?? \"x\"} (code 1)\"\n",
        "s = \"#{a[\"//\"]}\"\n",
        "s = \"#{a[\"//\"]} // tail\"\n",
        "s = \"#{a}#{b[\"//\"]}/* not a block */\"\n",
        "s = \"a\\\"#{b}\\\" // not\"\n",
    ] {
        assert_unchanged_and_idempotent(src);
    }
}

#[test]
fn a_single_quoted_interpolated_string_hides_its_nested_strings() {
    // Single quotes are normalized to double: the content stays one string.
    let src = "s = '#{h['//']} // tail'\n";
    assert_fmt(src, "s = \"#{h[\"//\"]} // tail\"\n");
    assert_idempotent(src);
    let src = "s = '#{h[\"#\"]} # tail'\n";
    assert_fmt(src, "s = \"#{h[\"#\"]} # tail\"\n");
    assert_idempotent(src);
}

#[test]
fn hashes_in_a_string_nested_in_an_interpolation_are_not_a_comment() {
    // All of it is one string: the `# real comment` is text.
    assert_unchanged_and_idempotent("s = \"#{x ? \"#y\" : \"z\"} # real comment\"\n");
}

#[test]
fn a_comment_after_an_interpolated_string_is_kept_once() {
    assert_unchanged_and_idempotent("s = \"#{x ? \"#y\" : \"z\"}\"  # real comment\n");
    assert_unchanged_and_idempotent(
        "msg = \"#{doc.fetch(\".//TEXT\") ?? \"x\"} (code 1)\"  # why\n",
    );
}

#[test]
fn raw_and_triple_quoted_strings_hide_comment_markers() {
    assert_unchanged_and_idempotent("p = r\"//x # y\"\n");
    // A raw string's backslash escapes nothing: the comment after it is real.
    assert_unchanged_and_idempotent("p = r\"C:\\\"  # trailing\nq = 1\n");
    assert_unchanged_and_idempotent("t = \"\"\"a // \"#{b}\" # c\"\"\"\n");
}

// #678: folding a block `if … end` into a postfix guard must not produce a
// line `style/line-length` rejects. The fold is gated by a width estimate
// that knows nothing of a ternary (it guesses 8 columns), so the fold went
// ahead and printed a 140-column line; the printed width is now measured.
#[test]
fn block_if_is_not_folded_into_a_postfix_line_over_the_limit() {
    let src = "def label(user)\n  if user.present?\n    return user.admin? ? \"administrator of the whole \
monitoring workspace\" : \"member of the monitoring workspace\"\n  end\n\n  \"guest\"\nend\n";
    let longest = src.lines().map(str::len).max().unwrap_or(0);
    assert!(
        longest <= super::printer::MAX_LINE_LENGTH,
        "fixture itself must fit"
    );
    assert_within_line_limit(src);
    assert_fmt(src, src);
    assert_idempotent(src);
}

#[test]
fn block_unless_is_not_folded_into_a_postfix_line_over_the_limit() {
    let src =
        "def label(user)\n  unless user.present?\n    return user.admin? ? \"administrator of the \
whole monitoring workspace\" : \"member of the monitoring workspace\"\n  end\n\n  \"guest\"\nend\n";
    assert_within_line_limit(src);
    assert_fmt(src, src);
    assert_idempotent(src);
}

#[test]
fn a_short_block_if_is_still_folded() {
    let src = "def label(user)\n  if user.present?\n    return user.admin? ? \"admin\" : \"member\"\n  end\n  \"guest\"\nend\n";
    let expected =
        "def label(user)\n  return user.admin? ? \"admin\" : \"member\" if user.present?\n\n  \"guest\"\nend\n";
    assert_fmt(src, expected);
}

#[test]
fn fmt_and_lint_share_the_line_limit() {
    assert_eq!(super::printer::MAX_LINE_LENGTH, crate::MAX_LINE_LENGTH);
}

// ---- `@x` inside `#{…}` keeps its sigil ----
// `@x` and `this.x` share an AST node; the formatter tells them apart by the
// source byte, which inside an interpolation it used to read at the wrong
// offset — `"#{@x}"` came out as `"#{this.x}"`.

#[test]
fn instance_var_in_interpolation_keeps_at_sigil() {
    assert_unchanged_and_idempotent("class A\n  def hi\n    \"#{@x}\"\n  end\nend\n");
    assert_unchanged_and_idempotent("s = \"#{@user.name} has #{@count + 1} (#{@greet})\"\n");
}

#[test]
fn this_in_interpolation_stays_this() {
    assert_unchanged_and_idempotent("class A\n  def hi\n    \"#{this.x}\"\n  end\nend\n");
}

#[test]
fn instance_var_in_nested_interpolation_keeps_at_sigil() {
    assert_unchanged_and_idempotent("s = \"#{@a ? \"yes\" : @b} and #{@c}\"\n");
    assert_unchanged_and_idempotent("s = \"#{@h[\"k\"].map { |x| x * 2 }.join(\",\")}\"\n");
}

// ---- `try` used as a value prints as written, not as the lambda it desugars to ----

#[test]
fn try_expression_round_trips() {
    assert_unchanged_and_idempotent(
        "x = try\n  # risky\n  risky()\ncatch e\n  \"fallback\"\nend\nprint(x)\n",
    );
}

// ---- class constants print as written (the parser's rewriting is for the engines) ----

#[test]
fn class_constants_are_not_rewritten() {
    assert_unchanged_and_idempotent(
        "class Box\n  const SIZE = 3\n\n  static def size\n    SIZE\n  end\n\n  def double\n    SIZE * 2\n  end\nend\nprint(Box.size)\n",
    );
}

// ---- a comment after a block's last statement stays inside the block ----
// It was written after `end`, so a scaffolded model's trailing callback
// example came out below the class.

#[test]
fn trailing_comment_stays_inside_class() {
    assert_unchanged_and_idempotent("class A\n  x: Int\n\n  # trailing class comment\nend\n");
}

#[test]
fn trailing_comment_stays_inside_def_and_method() {
    assert_unchanged_and_idempotent("def g\n  1\n  # trailing def comment\nend\n");
    assert_unchanged_and_idempotent(
        "class A\n  def f\n    1\n    # trailing method comment\n  end\nend\n",
    );
}

// ---- nested interpolated strings: the lexer reads them, fmt keeps them ----

#[test]
fn nested_interpolated_strings_round_trip() {
    assert_unchanged_and_idempotent(
        "a = 1\nb = 2\nprint(\"outer #{\"#{a}.#{b}\"} and #{\"}\"} end\")\n",
    );
    assert_unchanged_and_idempotent(
        "s = \"#{xs.map { |y| \"#{y}!\" }.join(\",\")}\"  # trailing\n",
    );
}

// ---- case / when (#1320) ----

#[test]
fn case_keeps_one_line_and_block_whens_as_written() {
    let src = "def label(status)\n  case status\n  when \"draft\", \"review\" then \"pending\"\n  when \"published\"\n    \"live\"\n  else \"other\"\n  end\nend\n";
    assert_fmt(src, src);
    assert_idempotent(src);
}

#[test]
fn case_without_subject_round_trips() {
    let src = "def sign(n)\n  case\n  when n < 0 then \"negative\"\n  when n == 0 then \"zero\"\n  else\n    \"positive\"\n  end\nend\n";
    assert_fmt(src, src);
}

#[test]
fn case_as_a_value_keeps_its_keyword() {
    let src = "word = case n\nwhen 6 then \"six\"\nend\nprint(word)\n";
    assert_round_trip(src);
    assert_idempotent(src);
    let out = format_source(src).unwrap_or_default();
    assert!(out.starts_with("word = case n\n"), "{out}");
}

#[test]
fn case_when_with_a_comment_keeps_the_block_form() {
    let src = "case x\nwhen 1\n  # the one\n  \"a\"\nend\n";
    assert_fmt(src, src);
}

#[test]
fn explicit_any_survives_formatting_without_annotating_other_parameters() {
    let source = "def cost(n: Any, other) -> Int\n  return n\nend\n";
    assert_fmt(source, source);
    assert_idempotent(source);
}

#[test]
fn next_keeps_the_way_its_value_is_written() {
    let src = "rows = [1, 2].map do |i|\n  next 0 if i == 2\n  next [i, -1] if i == 3\n  \
               next -1 unless i\n  next(i) if i > 5\n  next if i > 9\n  i\nend\n";
    assert_fmt(src, src);
    assert_idempotent(src);
}

#[test]
fn defer_preserves_the_two_forms_and_existing_calls() {
    let source = "def f(x)\n  defer cleanup(x)\n  defer do\n    # release last\n    release(x)\n  end\n  defer(x)\nend\n";
    assert_fmt(source, source);
    assert_idempotent(source);
}

#[test]
fn begin_as_a_value_stays_a_begin_block() {
    // It came out as `fn() { … }`, never called.
    for src in [
        "x = begin\n  1 / 0\nrescue\n  9\nend\nprint(x)\n",
        "print(begin\n  1 / 0\nrescue\n  9\nend)\n",
        "h = {\"a\": begin\n  1 / 0\nrescue\n  9\nend}\n",
        "def f\n  return begin\n    1 / 0\n  rescue\n    9\n  end\nend\n",
        "f = fn(x) { return begin\n  1 / x\nrescue\n  9\nend }\n",
        "f = fn(x) { return try\n  1 / x\ncatch e\n  9\nend }\n",
    ] {
        let out = format_source(src).unwrap_or_else(|e| panic!("{src}: {e}"));
        assert!(!out.contains("fn()"), "{out}");
        assert_eq!(out.contains("begin"), src.contains("begin"), "{out}");
        assert_idempotent(src);
    }
}

#[test]
fn a_negated_negative_keeps_its_parentheses() {
    assert_fmt("x = - -1\n", "x = -(-1)\n");
    assert_fmt("x = - - y\n", "x = -(-y)\n");
    assert_fmt("x = -(-1)\n", "x = -(-1)\n");
    assert_fmt("x = a - -1\n", "x = a - -1\n");
    assert_fmt("x = !!a\n", "x = !!a\n");
    assert_idempotent("x = - -1\n");
}

#[test]
fn comments_stay_inside_a_literal_or_an_argument_list() {
    for src in [
        "x = [\n  1,  # one\n  # before two\n  2  # two\n]\ny = 1\n",
        "x = [  # the list\n  1,\n  2\n  # the end\n]\ny = 1\n",
        "h = {\n  # the key\n  \"a\": 1,  # one\n  \"b\": [\n    2  # nested\n  ]\n}\ny = 1\n",
        "f(\n  a,  # first\n  # then\n  key: 2  # (named)\n)\ny = 1\n",
        "f(\n  a,  # first\n  b\n) do |x|\n  # in the block\n  x\nend\ny = 1\n",
        "x = new Point(\n  1,  # x\n  2  # y\n)\ny = 1\n",
        "x = []  # none\ny = 1\n",
        "x = [1, 2]  # two\ny = 1\n",
        "x = [\n  \"#{f([1, 2])}\",  # nested text\n  3\n]\n",
    ] {
        assert_fmt(src, src);
    }
    assert_fmt(
        "f(a, // first\n  b)\ny = 1\n",
        "f(\n  a,  # first\n  b\n)\ny = 1\n",
    );
}

/// The end of the list was the next `)` of the file, however far.
#[test]
fn a_comment_after_a_call_without_parentheses_stays_where_it_is() {
    for (source, expected) in [
        (
            "class Order < Model\n  belongs_to :user\n  # Deleted with it.\n  has_many :lines\n\n  \
             # The total.\n  def total\n    sum(1)\n  end\nend\n",
            "class Order < Model\n  belongs_to(:user)\n  # Deleted with it.\n  has_many(:lines)\n\n  \
             # The total.\n  def total\n    sum(1)\n  end\nend\n",
        ),
        (
            "class Amount < ValueObject\n  cents: Int\n  \
             invariant(:cents, \"must not be negative\") { @cents >= 0 }\n\n  \
             # Adds two amounts.\n  def plus(other)\n    other\n  end\nend\n",
            "class Amount < ValueObject\n  cents: Int\n\n  \
             invariant(:cents, \"must not be negative\") do\n    @cents >= 0\n  end\n\n  \
             # Adds two amounts.\n  def plus(other)\n    other\n  end\nend\n",
        ),
        (
            "log \"a\",  # first\n  \"b\"\n# then\ny = f(1)\n",
            "log(\n  \"a\",  # first\n  \"b\"\n)\n# then\ny = f(1)\n",
        ),
        (
            "scope :open do\n  # Not closed yet.\n  this.where(1)\nend\n# then\ny = f(1)\n",
            "scope(:open) do\n  # Not closed yet.\n  this.where(1)\nend\n# then\ny = f(1)\n",
        ),
    ] {
        assert_fmt(source, expected);
        assert_idempotent(source);
    }
}

#[test]
fn a_comment_in_a_lambda_argument_does_not_break_the_list() {
    let src = "xs = map(items, fn(x) {\n  # double\n  y = x\n  y * 2\n})\n";
    assert_fmt(src, src);
}

#[test]
fn an_interpolation_marker_that_is_text_stays_text() {
    // `["#{x}", "y"]` would interpolate `x`.
    assert_fmt(
        "a = %w[#{x} y #z]\n",
        "a = [\"\\u{23}{x}\", \"y\", \"#z\"]\n",
    );
    assert_idempotent("a = %w[#{x} y #z]\n");
}

#[test]
fn a_lambda_that_ends_a_method_round_trips() {
    let source = "def adder(x)\n  fn(y) { x + y }\nend\n";
    assert_round_trip(source);
    assert_idempotent(source);
}

#[test]
fn a_brace_after_an_interpolation_round_trips() {
    let source = "x = 1\nputs(\"#{x} { \\\"a\\\"\")\nputs(\"#{x} } {#{x}}\")\n";
    assert_round_trip(source);
    assert_idempotent(source);
}

// ---- lines `soli lint` refuses: the statement is laid out again ----

/// `source` comes out as `expected`, which is stable, the same program, and
/// has no line too long.
fn assert_laid_out(source: &str, expected: &str) {
    assert_fmt(source, expected);
    assert_fmt(expected, expected);
    assert_within_line_limit(source);
}

#[test]
fn a_long_chain_breaks_before_its_calls() {
    assert_laid_out(
        "@comments = Comment.where({\"commentable_type\": \"wiki\", \"commentable_id\": @page._key}).order(\"_created_at\", \"asc\").limit(50).all\n",
        "@comments = Comment.where({\"commentable_type\": \"wiki\", \"commentable_id\": @page._key})
  .order(\"_created_at\", \"asc\")
  .limit(50).all\n",
    );
    // `rescue` stays on the last line: opening one, it would be the `catch` of
    // the block around.
    assert_laid_out(
        "attachments = DiscussionAttachment.where(\"doc.message_id IN @ids\", {\"ids\": [key]}).order(\"_created_at\", \"asc\").all rescue []\n",
        "attachments = DiscussionAttachment.where(\"doc.message_id IN @ids\", {\"ids\": [key]})
  .order(\"_created_at\", \"asc\").all rescue []\n",
    );
    // The body of a lambda is under the call that takes it.
    assert_laid_out(
        "next_owner = Member.where({\"company_id\": company._key, \"role\": \"owner\"}).order(\"_created_at\", \"asc\").all.find(fn(member) {
  log(member)
  member.active?
})\n",
        "next_owner = Member.where({\"company_id\": company._key, \"role\": \"owner\"})
  .order(\"_created_at\", \"asc\").all
  .find(fn(member) {
    log(member)
    member.active?
  })\n",
    );
}

#[test]
fn a_chain_of_brace_blocks_keeps_them() {
    // It used to be written `end.filter do |group|`.
    assert_laid_out(
        "groups = Scim.where({\"user_id\": user._key}).all.map { |membership| Group.find_by(\"_key\", membership.group_id) }.filter { |group| !group.nil? && group.visible }\n",
        "groups = Scim.where({\"user_id\": user._key}).all
  .map { |membership| Group.find_by(\"_key\", membership.group_id) }
  .filter { |group| !group.nil? && group.visible }\n",
    );
}

#[test]
fn a_long_ternary_breaks_at_its_operators() {
    assert_laid_out(
        "return Settings.mode() == \"production\" ? \"https://payments.example.com/api/v2\" : \"https://payments.example.com/api/v2/sandbox\"\n",
        "return Settings.mode() == \"production\"
  ? \"https://payments.example.com/api/v2\"
  : \"https://payments.example.com/api/v2/sandbox\"\n",
    );
}

#[test]
fn the_brackets_at_the_end_of_a_long_line_open() {
    assert_laid_out(
        "  return render_json({\"ok\": false, \"message\": \"This is not the expected export: it has to hold a table of all the customers.\"})\n"
            .trim_start(),
        "return render_json({
  \"ok\": false,
  \"message\": \"This is not the expected export: it has to hold a table of all the customers.\"
})\n",
    );
    assert_laid_out(
        "User.find_by(\"email\", \"acct-dash-invitee@example.com\").update({\"email_verified_at\": EmailVerification.preverified_stamp()})\n",
        "User.find_by(\"email\", \"acct-dash-invitee@example.com\").update({
  \"email_verified_at\": EmailVerification.preverified_stamp()
})\n",
    );
    assert_laid_out(
        "db.create_index(\"account_throttle_counters\", \"idx_account_throttle_expires\", [\"expires_at\"], {\"type\": \"persistent\"}) rescue nil\n",
        "db.create_index(
  \"account_throttle_counters\",
  \"idx_account_throttle_expires\",
  [\"expires_at\"],
  {\"type\": \"persistent\"}
) rescue nil\n",
    );
    // A short index after the call counts on its line.
    assert_laid_out(
        "result = UserCreation.create(\"Refused\", email, buildings[0]._key, [], nil, [\"co_owner\"], caller, \"\", [extra_role])[\"outcome\"]\n",
        "result = UserCreation.create(
  \"Refused\",
  email,
  buildings[0]._key,
  [],
  nil,
  [\"co_owner\"],
  caller,
  \"\",
  [extra_role]
)[\"outcome\"]\n",
    );
}

#[test]
fn a_long_hook_list_breaks_and_stays_an_assignment() {
    let names =
        ":index, :create, :show, :update, :destroy, :add_comment, :toggle_guest, :toggle_share";
    let source = format!(
        "this.before_action({names}, :archive) = fn(req) {{\n  @project = nil\n  req\n}}\n"
    );
    let lines = names.replace(", ", ",\n  ");
    assert_laid_out(
        &source,
        &format!("this.before_action(\n  {lines},\n  :archive\n) = fn(req) {{\n  @project = nil\n  req\n}}\n"),
    );
}

#[test]
fn a_long_postfix_condition_becomes_a_block() {
    assert_laid_out(
        "def refusal(rows)
  return \"At most \" + str(Quote.free_line_limit()) + \" free lines on a quote.\" if rows.length() > Quote.free_line_limit()

  nil
end\n",
        "def refusal(rows)
  if rows.length() > Quote.free_line_limit()
    return \"At most \" + str(Quote.free_line_limit()) + \" free lines on a quote.\"
  end

  nil
end\n",
    );
    assert_laid_out(
        "errors.push(ProductApi.error(\"INVALID_CODE\", \"The code holds letters and digits only.\", \"code\")) unless ProductApi.code_ok?(code)\n",
        "unless ProductApi.code_ok?(code)
  errors.push(ProductApi.error(\"INVALID_CODE\", \"The code holds letters and digits only.\", \"code\"))
end\n",
    );
}

#[test]
fn a_condition_never_opens_a_line_with_its_operator() {
    // A line of a condition starting with `.`, `?` or `+` does not parse.
    let source = "if Building.for_syndics(keys).all.filter(fn(building) { AdminRoles.in?(within, building._key) }).map(fn(building) { building.name }).length() > 0
  go()
end\n";
    assert_within_line_limit(source);
    assert_round_trip(source);
    assert_idempotent(source);
    let glued = format!(
        "if name == \"{}\" + prefix + \"{}\"\n  go()\nend\n",
        "a".repeat(50),
        "b".repeat(50)
    );
    assert_within_line_limit(&glued);
    assert_round_trip(&glued);
    assert_idempotent(&glued);
}

#[test]
fn a_long_value_goes_under_its_name() {
    let text = "x".repeat(100);
    assert_laid_out(
        &format!("messages = {{\n  # Shown on the board.\n  \"messages.save_failed\": \"{text}\",\n  \"b\": 2\n}}\n"),
        &format!("messages = {{\n  # Shown on the board.\n  \"messages.save_failed\":\n    \"{text}\",\n  \"b\": 2\n}}\n"),
    );
    assert_laid_out(
        &format!("class Help\n  static WHAT_TO_DO_NOW: String = \"{text}\"\nend\n"),
        &format!("class Help\n  static WHAT_TO_DO_NOW: String =\n    \"{text}\"\nend\n"),
    );
}

#[test]
fn a_long_signature_counts_its_return_type() {
    let source = "def list_rows(viewer: Viewer, building_id: String, query: String, page: Int = 1) -> HashMap<String, Any>[]
  []
end\n";
    assert_within_line_limit(source);
    assert_idempotent(source);
    let longer = source.replace("query: String", "search_query: String, other: Bool");
    assert_laid_out(
        &longer,
        "def list_rows(
  viewer: Viewer,
  building_id: String,
  search_query: String,
  other: Bool,
  page: Int = 1
) -> HashMap<String, Any>[]
  []
end\n",
    );
}

#[test]
fn what_nothing_can_shorten_moves_nothing() {
    let text = "x".repeat(130);
    for source in [
        format!("x = \"{text}\"\n"),
        format!("log(\"{text}\")\n"),
        format!("rows.map {{ |row| row.name }}.push(\"{text}\")\n"),
        format!("return \"{text}\" if short\n"),
    ] {
        assert_fmt(&source, &source);
    }
    // One long string used to turn every one-line block of its class into
    // `do … end`.
    let class = format!(
        "class Notice\n  TEXT = \"{text}\"\n\n  def names(rows)\n    rows.map {{ |row| row.name }}\n  end\nend\n"
    );
    assert_fmt(&class, &class);
    // Only a comment is too long.
    let commented = format!("total = add(first, second)  # {text}\n");
    assert_fmt(&commented, &commented);
}

#[test]
fn a_line_under_a_lint_directive_is_left_alone() {
    let source = format!(
        "# soli-lint-disable-next-line smell/deep-nesting\nrows = Post.where({{\"kind\": \"{}\"}}).order(\"_created_at\").limit(20).all\n",
        "k".repeat(70)
    );
    assert_fmt(&source, &source);
}

#[test]
fn accented_letters_count_as_one_character_each() {
    // 118 characters, 121 bytes: `soli lint` counts what the reader sees.
    let source = format!("notice = \"{}ééé\"\n", "n".repeat(105));
    let line = source.trim_end();
    assert_eq!((line.chars().count(), line.len()), (119, 122));
    assert_fmt(&source, &source);
}

#[test]
fn nested_calls_too_long_are_laid_out_in_reasonable_time() {
    // Sixteen levels around a string nothing shortens: every bracket is tried,
    // but not every combination of them.
    let mut code = format!("text(\"{}\")", "x".repeat(130));
    for level in 0..16 {
        code = format!("column([row({{\"gap\": {level}}}, {code}), text(\"after {level}\")])");
    }
    let started = std::time::Instant::now();
    assert_idempotent(&format!("{code}\n"));
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn a_guard_over_an_sdbql_block_with_a_value_is_stable() {
    // `#{key}` was read as a comment, hiding the `if` after the block.
    assert_unchanged_and_idempotent(
        "@sdbql{ UPDATE #{key} WITH #{changes} IN products } if changes.any?\n",
    );
}

#[test]
fn a_zeus_block_is_kept_as_it_is_written() {
    assert_unchanged_and_idempotent(
        "Codec = @zeus{\n  def size( text:String ) -> Int   # as written }\n      text.length\n  end\n}\n\n# After.\nprint(Codec.size(\"a\"))\n",
    );
    // Its lines cannot follow a postfix `if`.
    let src = "def f(c)\n  n = nil\n  if c {\n    n = @zeus{\n      def one -> Int\n        1\n      end\n    }\n  }\n  n\nend\n";
    assert_round_trip(src);
    assert_idempotent(src);
}
