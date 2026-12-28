//! Parser tests.

#[cfg(test)]
mod parser_tests {
    use crate::ast::expr::Argument;
    use crate::ast::*;
    use crate::lexer::Scanner;
    use crate::parser::Parser;

    /// Hostile input must produce a parse error, never a panic or a hang.
    ///
    /// Both cases came from the `parse_program` fuzz target, which had been
    /// failing nightly:
    ///
    /// * `advance()` did `tokens[current - 1]`, and at EOF the cursor does not
    ///   move — so reaching it at index 0 computed `0 - 1` and panicked with
    ///   "attempt to subtract with overflow".
    /// * `is_nested_block_expression`'s scan treated running off the end of the
    ///   token stream as "keep going", so unbalanced braces looped forever.
    ///   `({{` was enough to hang the parser indefinitely.
    #[test]
    fn hostile_input_errors_instead_of_panicking_or_hanging() {
        // Each of these previously panicked or never returned. The assertion is
        // that parsing RETURNS at all — Ok or Err are both acceptable outcomes.
        for src in [
            "A/ Irntpoeertnll int(\"Hel\u{7ff} #{}!\")aee",
            "-m ({{&:  t",
            "({{",
            "{",
            "(",
            "",
        ] {
            let Ok(tokens) = Scanner::new(src).scan_tokens() else {
                continue; // rejected by the lexer, which is a fine outcome
            };
            let _ = Parser::new(tokens).parse();
        }
    }

    fn parse_expr(source: &str) -> Expr {
        let tokens = Scanner::new(source).scan_tokens().unwrap();
        let mut parser = Parser::new(tokens);
        let program = parser.parse().unwrap();
        match program.statements.into_iter().next().unwrap().kind {
            StmtKind::Expression(expr) => expr,
            _ => panic!("Expected expression statement"),
        }
    }

    #[test]
    fn unfinished_expressions_report_the_end_of_input() -> Result<(), Box<dyn std::error::Error>> {
        for source in ["print(", "let x = [", "let x = (", "let x = 1 +"] {
            let tokens = Scanner::new(source).scan_tokens()?;
            let error = Parser::new(tokens).parse().unwrap_err().to_string();
            assert!(
                error.contains("EOF") && error.contains("expression"),
                "{source}: {error}"
            );
        }
        Ok(())
    }

    #[test]
    fn test_binary_expr() {
        let expr = parse_expr("1 + 2;");
        match expr.kind {
            ExprKind::Binary { operator, .. } => assert_eq!(operator, BinaryOp::Add),
            _ => panic!("Expected binary expression"),
        }
    }

    #[test]
    fn test_precedence() {
        // 1 + 2 * 3 should parse as 1 + (2 * 3)
        let expr = parse_expr("1 + 2 * 3;");
        match expr.kind {
            ExprKind::Binary {
                operator: BinaryOp::Add,
                right,
                ..
            } => match right.kind {
                ExprKind::Binary {
                    operator: BinaryOp::Multiply,
                    ..
                } => {}
                _ => panic!("Expected multiply on right"),
            },
            _ => panic!("Expected add at top"),
        }
    }

    #[test]
    fn test_pipeline() {
        let expr = parse_expr("x |> foo();");
        match expr.kind {
            ExprKind::Pipeline { .. } => {}
            _ => panic!("Expected pipeline expression"),
        }
    }

    #[test]
    fn test_call() {
        let expr = parse_expr("foo(1, 2);");
        match expr.kind {
            ExprKind::Call { arguments, .. } => assert_eq!(arguments.len(), 2),
            _ => panic!("Expected call expression"),
        }
    }

    #[test]
    fn test_match_literal() {
        let expr = parse_expr("match x { 42 => \"answer\" };");
        match expr.kind {
            ExprKind::Match { arms, .. } => {
                assert_eq!(arms.len(), 1);
                match &arms[0].pattern {
                    MatchPattern::Literal(ExprKind::IntLiteral(42)) => {}
                    _ => panic!("Expected literal 42 pattern"),
                }
            }
            _ => panic!("Expected match expression"),
        }
    }

    #[test]
    fn test_match_wildcard() {
        let expr = parse_expr("match x { _ => \"default\" };");
        match expr.kind {
            ExprKind::Match { arms, .. } => {
                assert_eq!(arms.len(), 1);
                match &arms[0].pattern {
                    MatchPattern::Wildcard => {}
                    _ => panic!("Expected wildcard pattern"),
                }
            }
            _ => panic!("Expected match expression"),
        }
    }

    #[test]
    fn test_match_variable() {
        let expr = parse_expr("match x { n => n };");
        match expr.kind {
            ExprKind::Match { arms, .. } => {
                assert_eq!(arms.len(), 1);
                match &arms[0].pattern {
                    MatchPattern::Variable(name) => assert_eq!(name, "n"),
                    _ => panic!("Expected variable pattern"),
                }
            }
            _ => panic!("Expected match expression"),
        }
    }

    #[test]
    fn test_match_multiple_arms() {
        let expr = parse_expr("match x { 1 => \"one\", 2 => \"two\", _ => \"many\" };");
        match expr.kind {
            ExprKind::Match { arms, .. } => {
                assert_eq!(arms.len(), 3);
            }
            _ => panic!("Expected match expression"),
        }
    }

    #[test]
    fn test_match_guard() {
        let expr = parse_expr("match n { n if n > 0 => \"positive\" };");
        match expr.kind {
            ExprKind::Match { arms, .. } => {
                assert_eq!(arms.len(), 1);
                assert!(arms[0].guard.is_some());
            }
            _ => panic!("Expected match expression"),
        }
    }

    #[test]
    fn test_match_array_pattern() {
        let expr = parse_expr("match arr { [a, b] => a + b };");
        match expr.kind {
            ExprKind::Match { arms, .. } => {
                assert_eq!(arms.len(), 1);
                match &arms[0].pattern {
                    MatchPattern::Array {
                        elements,
                        rest: None,
                    } => {
                        assert_eq!(elements.len(), 2);
                    }
                    _ => panic!("Expected array pattern"),
                }
            }
            _ => panic!("Expected match expression"),
        }
    }

    #[test]
    fn test_not_keyword() {
        let expr = parse_expr("not true;");
        match expr.kind {
            ExprKind::Unary {
                operator: UnaryOp::Not,
                ..
            } => {}
            _ => panic!("Expected unary not expression"),
        }
    }

    fn parse_stmt(source: &str) -> StmtKind {
        let tokens = Scanner::new(source).scan_tokens().unwrap();
        let mut parser = Parser::new(tokens);
        let program = parser.parse().unwrap();
        program.statements.into_iter().next().unwrap().kind
    }

    /// `[]` after a type is the array suffix only when written against it.
    /// A body line starting with `[` after `-> Bool` used to be read as part
    /// of the return type and failed with "expected ]".
    #[test]
    fn test_return_type_then_array_literal_body() {
        let source = "def human?(reason: Any) -> Bool\n  [\"a\", \"b\"].includes?(reason)\nend";
        match parse_stmt(source) {
            StmtKind::Function(f) => {
                assert!(matches!(
                    f.return_type.map(|t| t.kind),
                    Some(TypeKind::Named(ref name)) if name == "Bool"
                ));
                assert_eq!(f.body.len(), 1);
            }
            other => panic!("Expected function, got {:?}", other),
        }

        // A space before the bracket also ends the type.
        match parse_stmt("def first(xs: Any) -> Int [1].first end") {
            StmtKind::Function(f) => {
                assert!(matches!(
                    f.return_type.map(|t| t.kind),
                    Some(TypeKind::Named(ref name)) if name == "Int"
                ));
            }
            other => panic!("Expected function, got {:?}", other),
        }

        // Written against the type, `[]` is still an array type.
        match parse_stmt("def all(xs: Int[]) -> Int[][]\n  [xs]\nend") {
            StmtKind::Function(f) => {
                match f.return_type.map(|t| t.kind) {
                    Some(TypeKind::Array(inner)) => {
                        assert!(matches!(inner.kind, TypeKind::Array(_)))
                    }
                    other => panic!("Expected Int[][], got {:?}", other),
                }
                assert!(matches!(
                    f.params[0].type_annotation.kind,
                    TypeKind::Array(_)
                ));
                assert_eq!(f.body.len(), 1);
            }
            other => panic!("Expected function, got {:?}", other),
        }
    }

    #[test]
    fn test_fn_no_parens() {
        match parse_stmt("fn demo { 1 }") {
            StmtKind::Function(f) => {
                assert_eq!(f.name, "demo");
                assert!(f.params.is_empty());
            }
            other => panic!("Expected function, got {:?}", other),
        }
    }

    #[test]
    fn test_fn_empty_parens() {
        match parse_stmt("fn demo() { 1 }") {
            StmtKind::Function(f) => {
                assert_eq!(f.name, "demo");
                assert!(f.params.is_empty());
            }
            other => panic!("Expected function, got {:?}", other),
        }
    }

    #[test]
    fn test_fn_with_params() {
        match parse_stmt("fn add(a, b) { a + b }") {
            StmtKind::Function(f) => {
                assert_eq!(f.name, "add");
                assert_eq!(f.params.len(), 2);
                assert_eq!(f.params[0].name, "a");
                assert_eq!(f.params[1].name, "b");
            }
            other => panic!("Expected function, got {:?}", other),
        }
    }

    #[test]
    fn test_fn_with_end() {
        match parse_stmt("fn demo() end") {
            StmtKind::Function(f) => {
                assert_eq!(f.name, "demo");
                assert!(f.params.is_empty());
                assert!(f.body.is_empty());
            }
            other => panic!("Expected function, got {:?}", other),
        }
    }

    #[test]
    fn test_fn_with_params_and_end() {
        match parse_stmt("fn add(a, b) end") {
            StmtKind::Function(f) => {
                assert_eq!(f.name, "add");
                assert_eq!(f.params.len(), 2);
                assert!(f.body.is_empty());
            }
            other => panic!("Expected function, got {:?}", other),
        }
    }

    #[test]
    fn test_if_with_end() {
        match parse_stmt("if true end") {
            StmtKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                if let StmtKind::Block(stmts) = &then_branch.kind {
                    assert!(stmts.is_empty());
                } else {
                    panic!("Expected empty block in then branch");
                }
                assert!(else_branch.is_none());
            }
            other => panic!("Expected if, got {:?}", other),
        }
    }

    #[test]
    fn test_unless_with_end() {
        match parse_stmt("unless false end") {
            StmtKind::Unless {
                then_branch,
                else_branch,
                condition,
            } => {
                if let StmtKind::Block(stmts) = &then_branch.kind {
                    assert!(stmts.is_empty());
                } else {
                    panic!("Expected empty block in then branch");
                }
                assert!(else_branch.is_none());
                assert!(
                    !matches!(condition.kind, ExprKind::Unary { .. }),
                    "block unless must keep the raw condition, not wrap it in !"
                );
            }
            other => panic!("Expected unless, got {:?}", other),
        }
    }

    #[test]
    fn test_unless_else_with_end() {
        match parse_stmt("unless true\n  1\nelse\n  2\nend") {
            StmtKind::Unless { else_branch, .. } => assert!(else_branch.is_some()),
            other => panic!("Expected unless, got {:?}", other),
        }
    }

    #[test]
    fn case_with_a_subject_parses_its_whens_and_else() {
        let source = "case x\nwhen 1, 2 then \"a\"\nwhen 3\n  \"b\"\nelse\n  \"c\"\nend";
        match parse_stmt(source) {
            StmtKind::Case {
                subject,
                whens,
                else_branch,
            } => {
                assert!(matches!(
                    subject.map(|s| s.kind),
                    Some(ExprKind::Variable(_))
                ));
                let counts: Vec<usize> = whens.iter().map(|w| w.patterns.len()).collect();
                assert_eq!(counts, vec![2, 1]);
                assert!(else_branch.is_some());
            }
            other => panic!("Expected case, got {:?}", other),
        }
    }

    #[test]
    fn case_straight_into_when_has_no_subject() {
        match parse_stmt("case\nwhen a > 1 then 1\nend") {
            StmtKind::Case {
                subject,
                whens,
                else_branch,
            } => {
                assert!(subject.is_none());
                assert_eq!(whens.len(), 1);
                assert!(else_branch.is_none());
            }
            other => panic!("Expected case, got {:?}", other),
        }
    }

    #[test]
    fn case_is_a_value() {
        // `x = case …` is the statement wrapped as a value, as `x = if …` is
        match parse_stmt("x = case y\nwhen 1 then 2\nend") {
            StmtKind::Expression(expr) => {
                assert!(matches!(expr.kind, ExprKind::Assign { .. }), "{expr:?}");
            }
            other => panic!("Expected an assignment, got {:?}", other),
        }
    }

    #[test]
    fn case_without_a_when_is_refused() {
        let tokens = Scanner::new("case x\nend")
            .scan_tokens()
            .map_err(|e| e.to_string());
        let parsed =
            tokens.and_then(|tokens| Parser::new(tokens).parse().map_err(|e| e.to_string()));
        let Err(message) = parsed else {
            panic!("`case x end` must not parse");
        };
        assert!(message.contains("`when` after `case`"), "{message}");
    }

    #[test]
    fn test_if_else_with_end() {
        match parse_stmt("if true end else { 1 }") {
            StmtKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                if let StmtKind::Block(stmts) = &then_branch.kind {
                    assert!(stmts.is_empty());
                } else {
                    panic!("Expected empty block in then branch");
                }
                assert!(else_branch.is_some());
            }
            other => panic!("Expected if, got {:?}", other),
        }
    }

    #[test]
    fn test_if_elsif_else_with_end() {
        match parse_stmt("if true end elsif false end else end") {
            StmtKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                if let StmtKind::Block(stmts) = &then_branch.kind {
                    assert!(stmts.is_empty());
                } else {
                    panic!("Expected empty block in then branch");
                }
                assert!(else_branch.is_some());
            }
            other => panic!("Expected if, got {:?}", other),
        }
    }

    #[test]
    fn test_while_with_end() {
        match parse_stmt("while true end") {
            StmtKind::While { body, .. } => {
                if let StmtKind::Block(stmts) = &body.kind {
                    assert!(stmts.is_empty());
                } else {
                    panic!("Expected empty block in while body");
                }
            }
            other => panic!("Expected while, got {:?}", other),
        }
    }

    #[test]
    fn test_for_with_end() {
        match parse_stmt("for x in items end") {
            StmtKind::For { body, .. } => {
                if let StmtKind::Block(stmts) = &body.kind {
                    assert!(stmts.is_empty());
                } else {
                    panic!("Expected empty block in for body");
                }
            }
            other => panic!("Expected for, got {:?}", other),
        }
    }

    // === Helpers ===

    fn parse_stmts(source: &str) -> Vec<StmtKind> {
        let tokens = Scanner::new(source).scan_tokens().unwrap();
        let mut parser = Parser::new(tokens);
        let program = parser.parse().unwrap();
        program.statements.into_iter().map(|s| s.kind).collect()
    }

    /// Extract the lambda from a let initializer
    fn parse_lambda_from_let(source: &str) -> (Vec<crate::ast::stmt::Parameter>, Vec<Stmt>) {
        let stmts = parse_stmts(source);
        match stmts.into_iter().next().unwrap() {
            StmtKind::Let { initializer, .. } => match initializer.unwrap().kind {
                ExprKind::Lambda { params, body, .. } => (params, body.to_vec()),
                other => panic!("Expected lambda, got {:?}", other),
            },
            other => panic!("Expected let, got {:?}", other),
        }
    }

    /// Extract function body from a single function declaration
    fn parse_fn_body(source: &str) -> Vec<Stmt> {
        match parse_stmts(source).into_iter().next().unwrap() {
            StmtKind::Function(f) => f.body.to_vec(),
            other => panic!("Expected function, got {:?}", other),
        }
    }

    // ================================================================
    // End-block tests: function bodies
    // ================================================================

    #[test]
    fn test_fn_end_with_body() {
        let body = parse_fn_body("fn foo()\n  1 + 2\nend");
        assert_eq!(body.len(), 1);
    }

    #[test]
    fn test_fn_end_multiple_stmts() {
        let body = parse_fn_body("fn foo()\n  let x = 1\n  let y = 2\n  x + y\nend");
        assert_eq!(body.len(), 3);
    }

    #[test]
    fn test_fn_end_with_return_hash() {
        // Hash literal inside end-block function body
        let body = parse_fn_body("fn foo()\n  {\"status\": 200}\nend");
        assert_eq!(body.len(), 1);
        match &body[0].kind {
            StmtKind::Expression(expr) => assert!(matches!(expr.kind, ExprKind::Hash(_))),
            other => panic!("Expected hash expression, got {:?}", other),
        }
    }

    #[test]
    fn test_fn_end_return_hash_with_body() {
        // Multiple stmts + hash return
        let body = parse_fn_body("fn foo(req)\n  let x = 1\n  {\"status\": 200, \"body\": x}\nend");
        assert_eq!(body.len(), 2);
    }

    #[test]
    fn test_fn_brace_body_still_works() {
        // Ensure { } function body still works
        let body = parse_fn_body("fn foo() { 1 + 2 }");
        assert_eq!(body.len(), 1);
    }

    // ================================================================
    // End-block tests: for loops
    // ================================================================

    #[test]
    fn test_for_end_with_body() {
        let body = parse_fn_body("fn foo()\n  for x in items\n    print(x)\n  end\nend");
        assert_eq!(body.len(), 1);
        assert!(matches!(&body[0].kind, StmtKind::For { .. }));
    }

    #[test]
    fn test_for_end_then_more_stmts() {
        let body = parse_fn_body("fn foo()\n  for x in items\n    x\n  end\n  42\nend");
        assert_eq!(body.len(), 2, "for + trailing expression");
        assert!(matches!(&body[0].kind, StmtKind::For { .. }));
    }

    #[test]
    fn test_for_brace_in_end_fn() {
        // Brace-delimited for inside end-delimited function
        let body = parse_fn_body("fn foo()\n  for x in items { print(x) }\n  42\nend");
        assert_eq!(body.len(), 2);
        assert!(matches!(&body[0].kind, StmtKind::For { .. }));
    }

    #[test]
    fn test_nested_for_end() {
        let body = parse_fn_body(
            "fn foo()\n  for x in xs\n    for y in ys\n      x + y\n    end\n  end\nend",
        );
        assert_eq!(body.len(), 1);
        match &body[0].kind {
            StmtKind::For { body, .. } => match &body.kind {
                StmtKind::Block(stmts) => {
                    assert_eq!(stmts.len(), 1);
                    assert!(matches!(&stmts[0].kind, StmtKind::For { .. }));
                }
                other => panic!("Expected block, got {:?}", other),
            },
            other => panic!("Expected for, got {:?}", other),
        }
    }

    #[test]
    fn test_for_end_with_hash_body() {
        // Hash literal in for loop body shouldn't confuse block detection
        let body = parse_fn_body("fn foo()\n  for x in items\n    {\"key\": x}\n  end\nend");
        assert_eq!(body.len(), 1);
    }

    // ================================================================
    // End-block tests: while loops
    // ================================================================

    #[test]
    fn test_while_end_with_body() {
        let body = parse_fn_body("fn foo()\n  while true\n    1\n  end\nend");
        assert_eq!(body.len(), 1);
        assert!(matches!(&body[0].kind, StmtKind::While { .. }));
    }

    #[test]
    fn test_while_end_then_more_stmts() {
        let body = parse_fn_body("fn foo()\n  while true\n    1\n  end\n  42\nend");
        assert_eq!(body.len(), 2);
        assert!(matches!(&body[0].kind, StmtKind::While { .. }));
    }

    #[test]
    fn test_while_brace_in_end_fn() {
        let body = parse_fn_body("fn foo()\n  while true { break }\n  42\nend");
        assert_eq!(body.len(), 2);
    }

    // ================================================================
    // End-block tests: if/else/elsif
    // ================================================================

    #[test]
    fn test_if_end_with_body() {
        let body = parse_fn_body("fn foo()\n  if true\n    1\n  end\nend");
        assert_eq!(body.len(), 1);
        assert!(matches!(&body[0].kind, StmtKind::If { .. }));
    }

    #[test]
    fn test_if_end_then_more_stmts() {
        let body = parse_fn_body("fn foo()\n  if true\n    1\n  end\n  42\nend");
        assert_eq!(body.len(), 2);
    }

    #[test]
    fn test_if_else_multiline_end() {
        // Multi-line else consumes its own end
        let body = parse_fn_body("fn foo()\n  if true\n    1\n  else\n    2\n  end\n  42\nend");
        assert_eq!(body.len(), 2, "if/else + trailing expression");
        match &body[0].kind {
            StmtKind::If { else_branch, .. } => assert!(else_branch.is_some()),
            other => panic!("Expected if, got {:?}", other),
        }
    }

    #[test]
    fn test_if_elsif_multiline_end() {
        let body = parse_fn_body(
            "fn foo(x)\n  if x == 1\n    \"a\"\n  elsif x == 2\n    \"b\"\n  end\n  42\nend",
        );
        assert_eq!(body.len(), 2);
    }

    #[test]
    fn test_if_elsif_else_multiline_end() {
        let body = parse_fn_body(
            "fn foo(x)\n  if x == 1\n    \"a\"\n  elsif x == 2\n    \"b\"\n  else\n    \"c\"\n  end\n  42\nend",
        );
        assert_eq!(body.len(), 2);
        match &body[0].kind {
            StmtKind::If { else_branch, .. } => assert!(else_branch.is_some()),
            other => panic!("Expected if, got {:?}", other),
        }
    }

    #[test]
    fn test_oneliner_if_consumes_end() {
        // Standalone if (no elsif/else) always consumes the next end
        // So the function also needs its own end
        let body = parse_fn_body("fn foo(x)\n  if x == 1 return \"a\";\n  end\nend");
        assert_eq!(body.len(), 1);
        assert!(matches!(&body[0].kind, StmtKind::If { .. }));
    }

    #[test]
    fn test_oneliner_if_elsif_else_no_end() {
        // One-liner branches — single end closes the function
        let body = parse_fn_body(
            "fn foo(x)\n  if x == 1 return \"a\";\n  elsif x == 2 return \"b\";\n  else return \"c\";\nend",
        );
        assert_eq!(body.len(), 1, "function should have one if statement");
        match &body[0].kind {
            StmtKind::If { else_branch, .. } => {
                assert!(else_branch.is_some(), "should have else/elsif chain");
            }
            other => panic!("Expected if, got {:?}", other),
        }
    }

    #[test]
    fn test_oneliner_if_with_semicolons_end() {
        // One-liner if with explicit end: if (cond) stmt; stmt end
        match parse_stmt("if (x >= 16) h4 = 1; x = x - 16 end") {
            StmtKind::If { then_branch, .. } => match &then_branch.kind {
                StmtKind::Block(stmts) => assert_eq!(stmts.len(), 2),
                other => panic!("Expected block, got {:?}", other),
            },
            other => panic!("Expected if, got {:?}", other),
        }
    }

    #[test]
    fn test_nested_if_else_end_both_levels() {
        // Nested if/else each with their own end
        let body = parse_fn_body(
            "fn foo()\n  if true\n    if false\n      1\n    else\n      2\n    end\n  end\n  42\nend",
        );
        assert_eq!(body.len(), 2, "function: outer_if + 42");
        // Inner if should have else branch
        match &body[0].kind {
            StmtKind::If { then_branch, .. } => match &then_branch.kind {
                StmtKind::Block(stmts) => {
                    assert_eq!(stmts.len(), 1);
                    match &stmts[0].kind {
                        StmtKind::If { else_branch, .. } => {
                            assert!(else_branch.is_some(), "inner if should have else");
                        }
                        other => panic!("Expected inner if, got {:?}", other),
                    }
                }
                other => panic!("Expected block, got {:?}", other),
            },
            other => panic!("Expected outer if, got {:?}", other),
        }
    }

    #[test]
    fn test_if_with_return_hash_end() {
        // if body returns a hash, then end closes the if
        let body = parse_fn_body(
            "fn foo(data)\n  if data == null\n    return {\"error\": \"missing\"}\n  end\n  42\nend",
        );
        assert_eq!(body.len(), 2, "if + trailing expression");
    }

    // ================================================================
    // End-block tests: mixed brace and end styles
    // ================================================================

    #[test]
    fn test_brace_if_in_end_fn() {
        let body = parse_fn_body("fn foo()\n  if true { 1 }\n  42\nend");
        assert_eq!(body.len(), 2);
    }

    #[test]
    fn test_brace_if_else_in_end_fn() {
        let body = parse_fn_body("fn foo()\n  if true { 1 } else { 2 }\n  42\nend");
        assert_eq!(body.len(), 2);
    }

    #[test]
    fn test_mixed_for_brace_if_end() {
        // for uses braces, function uses end
        let body = parse_fn_body(
            "fn foo()\n  for x in items {\n    if x > 0\n      print(x)\n    end\n  }\n  42\nend",
        );
        assert_eq!(body.len(), 2);
    }

    // ================================================================
    // End-block tests: class bodies
    // ================================================================

    #[test]
    fn test_class_with_end() {
        match parse_stmt("class Foo end") {
            StmtKind::Class(c) => {
                assert_eq!(c.name, "Foo");
                assert!(c.methods.is_empty());
                assert!(c.fields.is_empty());
            }
            other => panic!("Expected class, got {:?}", other),
        }
    }

    #[test]
    fn test_class_with_method_end() {
        let stmts = parse_stmts("class Foo\n  fn bar()\n    42\n  end\nend");
        match &stmts[0] {
            StmtKind::Class(c) => {
                assert_eq!(c.name, "Foo");
                assert_eq!(c.methods.len(), 1);
                assert_eq!(c.methods[0].name, "bar");
            }
            other => panic!("Expected class, got {:?}", other),
        }
    }

    #[test]
    fn test_class_less_than_extends() {
        match parse_stmt("class Child < Parent { }") {
            StmtKind::Class(c) => {
                assert_eq!(c.name, "Child");
                assert_eq!(c.superclass, Some("Parent".to_string()));
            }
            other => panic!("Expected class, got {:?}", other),
        }
    }

    #[test]
    fn test_class_method_named_new() {
        let stmts = parse_stmts("class Foo\n  def new(req)\n    42\n  end\nend");
        match &stmts[0] {
            StmtKind::Class(c) => {
                assert_eq!(c.name, "Foo");
                assert_eq!(c.methods.len(), 1);
                assert_eq!(c.methods[0].name, "new");
            }
            other => panic!("Expected class, got {:?}", other),
        }
    }

    #[test]
    fn test_class_method_named_new_with_body() {
        let stmts = parse_stmts(
            "class MyController\n  def new(req)\n    return 1\n  end\n  def index(req)\n    return 2\n  end\nend",
        );
        match &stmts[0] {
            StmtKind::Class(c) => {
                assert_eq!(c.name, "MyController");
                assert_eq!(c.methods.len(), 2);
                assert_eq!(c.methods[0].name, "new");
                assert_eq!(c.methods[1].name, "index");
            }
            other => panic!("Expected class, got {:?}", other),
        }
    }

    #[test]
    fn test_class_method_named_new_brace_style() {
        let stmts = parse_stmts("class Foo { fn new(x) { return x } }");
        match &stmts[0] {
            StmtKind::Class(c) => {
                assert_eq!(c.name, "Foo");
                assert_eq!(c.methods.len(), 1);
                assert_eq!(c.methods[0].name, "new");
                assert_eq!(c.methods[0].params.len(), 1);
            }
            other => panic!("Expected class, got {:?}", other),
        }
    }

    #[test]
    fn test_class_method_named_match() {
        let stmts = parse_stmts("class Foo { fn match(pattern) { return true } }");
        match &stmts[0] {
            StmtKind::Class(c) => {
                assert_eq!(c.name, "Foo");
                assert_eq!(c.methods.len(), 1);
                assert_eq!(c.methods[0].name, "match");
            }
            other => panic!("Expected class, got {:?}", other),
        }
    }

    #[test]
    fn test_match_as_method_call() {
        // name.match("pattern") should parse as a method call, not a match expression
        let expr = parse_expr("name.match(\"^[a-z]+$\")");
        match &expr.kind {
            ExprKind::Call {
                callee, arguments, ..
            } => {
                assert_eq!(arguments.len(), 1);
                match &callee.kind {
                    ExprKind::Member { name, .. } => {
                        assert_eq!(name, "match");
                    }
                    other => panic!("Expected member access, got {:?}", other),
                }
            }
            other => panic!("Expected call, got {:?}", other),
        }
    }

    // ================================================================
    // Inline lambda tests: fn(params) expr
    // ================================================================

    #[test]
    fn test_inline_lambda_in_call() {
        let expr = parse_expr("items.find(fn(x) x == 5)");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => {
                assert_eq!(arguments.len(), 1);
                match &arguments[0] {
                    Argument::Positional(arg_expr) => {
                        let (params, body) = match &arg_expr.kind {
                            ExprKind::Lambda { params, body, .. } => (params, body.to_vec()),
                            other => panic!("Expected lambda, got {:?}", other),
                        };
                        assert_eq!(params.len(), 1);
                        assert_eq!(params[0].name, "x");
                        assert_eq!(body.len(), 1);
                    }
                    other => panic!("Expected positional arg, got {:?}", other),
                }
            }
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_inline_lambda_multiple_args() {
        // Lambda as one of several arguments
        let expr = parse_expr("items.map(fn(x) x * 2, 10)");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => {
                assert_eq!(arguments.len(), 2);
                match &arguments[0] {
                    Argument::Positional(arg) => {
                        assert!(matches!(&arg.kind, ExprKind::Lambda { .. }));
                    }
                    other => panic!("Expected positional, got {:?}", other),
                }
            }
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_inline_lambda_chained_calls() {
        // items.map(fn(x) x * 2).filter(fn(y) y > 5)
        let expr = parse_expr("items.map(fn(x) x * 2).filter(fn(y) y > 5)");
        // Should parse as chained method calls
        match &expr.kind {
            ExprKind::Call {
                callee, arguments, ..
            } => {
                // Outer call is .filter(fn(y) y > 5)
                assert_eq!(arguments.len(), 1);
                match &arguments[0] {
                    Argument::Positional(arg) => match &arg.kind {
                        ExprKind::Lambda { params, .. } => {
                            assert_eq!(params[0].name, "y");
                        }
                        other => panic!("Expected lambda in filter, got {:?}", other),
                    },
                    other => panic!("Expected positional, got {:?}", other),
                }
                // callee should be items.map(fn(x) x * 2).filter
                match &callee.kind {
                    ExprKind::Member { name, .. } => assert_eq!(name, "filter"),
                    other => panic!("Expected member access, got {:?}", other),
                }
            }
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_inline_lambda_in_array() {
        let expr = parse_expr("[fn(x) x + 1, fn(y) y * 2]");
        match &expr.kind {
            ExprKind::Array(elements) => {
                assert_eq!(elements.len(), 2);
                assert!(matches!(&elements[0].kind, ExprKind::Lambda { .. }));
                assert!(matches!(&elements[1].kind, ExprKind::Lambda { .. }));
            }
            other => panic!("Expected array, got {:?}", other),
        }
    }

    #[test]
    fn test_inline_lambda_nested_call() {
        // Lambda inside a nested function call
        let expr = parse_expr("outer(inner(fn(x) x))");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => {
                assert_eq!(arguments.len(), 1);
                match &arguments[0] {
                    Argument::Positional(inner_call) => match &inner_call.kind {
                        ExprKind::Call {
                            arguments: inner_args,
                            ..
                        } => {
                            assert_eq!(inner_args.len(), 1);
                            match &inner_args[0] {
                                Argument::Positional(arg) => {
                                    assert!(matches!(&arg.kind, ExprKind::Lambda { .. }));
                                }
                                other => panic!("Expected positional, got {:?}", other),
                            }
                        }
                        other => panic!("Expected inner call, got {:?}", other),
                    },
                    other => panic!("Expected positional, got {:?}", other),
                }
            }
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_inline_lambda_with_comparison() {
        // Lambda body is a comparison expression
        let expr = parse_expr("list.find(fn(item) item == target)");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => match &arguments[0] {
                Argument::Positional(arg) => match &arg.kind {
                    ExprKind::Lambda { body, .. } => {
                        assert_eq!(body.len(), 1);
                        match &body[0].kind {
                            StmtKind::Expression(e) => {
                                assert!(matches!(
                                    &e.kind,
                                    ExprKind::Binary {
                                        operator: BinaryOp::Equal,
                                        ..
                                    }
                                ));
                            }
                            other => panic!("Expected expression, got {:?}", other),
                        }
                    }
                    other => panic!("Expected lambda, got {:?}", other),
                },
                other => panic!("Expected positional, got {:?}", other),
            },
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_inline_lambda_with_arithmetic() {
        let expr = parse_expr("items.map(fn(x) x * 2 + 1)");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => match &arguments[0] {
                Argument::Positional(arg) => match &arg.kind {
                    ExprKind::Lambda { body, .. } => {
                        assert_eq!(body.len(), 1);
                    }
                    other => panic!("Expected lambda, got {:?}", other),
                },
                other => panic!("Expected positional, got {:?}", other),
            },
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_inline_lambda_multiparams() {
        let expr = parse_expr("items.reduce(fn(acc, x) acc + x)");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => match &arguments[0] {
                Argument::Positional(arg) => match &arg.kind {
                    ExprKind::Lambda { params, .. } => {
                        assert_eq!(params.len(), 2);
                        assert_eq!(params[0].name, "acc");
                        assert_eq!(params[1].name, "x");
                    }
                    other => panic!("Expected lambda, got {:?}", other),
                },
                other => panic!("Expected positional, got {:?}", other),
            },
            other => panic!("Expected call, got {:?}", other),
        }
    }

    // ================================================================
    // Lambda with brace body
    // ================================================================

    #[test]
    fn test_lambda_with_brace_body() {
        let (params, body) = parse_lambda_from_let("let f = fn(x) { x + 1 }");
        assert_eq!(params.len(), 1);
        assert_eq!(body.len(), 1);
    }

    #[test]
    fn test_lambda_brace_multi_stmt() {
        let (_, body) = parse_lambda_from_let("let f = fn(x) { let y = x + 1; y * 2 }");
        assert_eq!(body.len(), 2);
    }

    // ================================================================
    // Lambda with end body
    // ================================================================

    #[test]
    fn test_lambda_with_end_body() {
        let (_, body) = parse_lambda_from_let("let f = fn(x)\n  let y = x + 1\n  y\nend");
        assert_eq!(body.len(), 2);
    }

    #[test]
    fn test_lambda_end_empty() {
        let (_, body) = parse_lambda_from_let("let f = fn(x) end");
        assert_eq!(body.len(), 0);
    }

    #[test]
    fn test_lambda_end_single_expr() {
        let (_, body) = parse_lambda_from_let("let f = fn(x)\n  x + 1\nend");
        assert_eq!(body.len(), 1);
    }

    // ================================================================
    // Pipe-style lambdas: |x| expr
    // ================================================================

    #[test]
    fn test_pipe_lambda_inline_in_call() {
        let expr = parse_expr("items.map(|x| x + 1)");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => match &arguments[0] {
                Argument::Positional(arg) => match &arg.kind {
                    ExprKind::Lambda { params, body, .. } => {
                        assert_eq!(params.len(), 1);
                        assert_eq!(params[0].name, "x");
                        assert_eq!(body.len(), 1);
                    }
                    other => panic!("Expected lambda, got {:?}", other),
                },
                other => panic!("Expected positional, got {:?}", other),
            },
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_pipe_lambda_in_array() {
        let expr = parse_expr("[|x| x, |y| y]");
        match &expr.kind {
            ExprKind::Array(elements) => {
                assert_eq!(elements.len(), 2);
                assert!(matches!(&elements[0].kind, ExprKind::Lambda { .. }));
                assert!(matches!(&elements[1].kind, ExprKind::Lambda { .. }));
            }
            other => panic!("Expected array, got {:?}", other),
        }
    }

    #[test]
    fn test_pipe_lambda_multi_params() {
        let expr = parse_expr("items.reduce(|acc, x| acc + x)");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => match &arguments[0] {
                Argument::Positional(arg) => match &arg.kind {
                    ExprKind::Lambda { params, .. } => {
                        assert_eq!(params.len(), 2);
                    }
                    other => panic!("Expected lambda, got {:?}", other),
                },
                other => panic!("Expected positional, got {:?}", other),
            },
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_empty_pipe_lambda_inline() {
        let expr = parse_expr("run(|| 42)");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => match &arguments[0] {
                Argument::Positional(arg) => match &arg.kind {
                    ExprKind::Lambda { params, body, .. } => {
                        assert_eq!(params.len(), 0);
                        assert_eq!(body.len(), 1);
                    }
                    other => panic!("Expected lambda, got {:?}", other),
                },
                other => panic!("Expected positional, got {:?}", other),
            },
            other => panic!("Expected call, got {:?}", other),
        }
    }

    // ================================================================
    // Hash literal vs block disambiguation
    // ================================================================

    #[test]
    fn test_hash_literal_string_key() {
        let expr = parse_expr("{\"key\": 1}");
        assert!(matches!(expr.kind, ExprKind::Hash(_)));
    }

    #[test]
    fn test_hash_literal_ident_key() {
        let expr = parse_expr("{name: \"value\"}");
        assert!(matches!(expr.kind, ExprKind::Hash(_)));
    }

    #[test]
    fn test_hash_literal_int_key() {
        let expr = parse_expr("{42: \"answer\"}");
        assert!(matches!(expr.kind, ExprKind::Hash(_)));
    }

    #[test]
    fn test_empty_hash_literal() {
        let expr = parse_expr("{}");
        assert!(matches!(expr.kind, ExprKind::Hash(_)));
    }

    #[test]
    fn test_brace_block_with_int() {
        // { 1 } is a block, not a hash (no colon after 1)
        match parse_stmt("fn foo() { 1 }") {
            StmtKind::Function(f) => {
                assert_eq!(f.body.len(), 1);
            }
            other => panic!("Expected function, got {:?}", other),
        }
    }

    #[test]
    fn test_brace_block_with_string() {
        // { "hello" } is a block with a string expression, not a hash
        match parse_stmt("fn foo() { \"hello\" }") {
            StmtKind::Function(f) => {
                assert_eq!(f.body.len(), 1);
            }
            other => panic!("Expected function, got {:?}", other),
        }
    }

    // ================================================================
    // Complex real-world patterns
    // ================================================================

    #[test]
    fn test_controller_style_function() {
        // Real-world pattern: function returns a hash after some logic
        let body = parse_fn_body(
            "fn create(req)\n  let data = req\n  if data == null\n    return {\"status\": 422}\n  end\n  {\"status\": 201}\nend",
        );
        assert_eq!(body.len(), 3, "let + if + hash");
    }

    #[test]
    fn test_for_with_hash_accumulation() {
        // Pattern from state_machines_controller: for + hash in body
        let body = parse_fn_body(
            "fn list()\n  let result = []\n  for entry in entries\n    let id = entry\n  end\n  {\"status\": 200, \"data\": result}\nend",
        );
        assert_eq!(body.len(), 3, "let + for + hash");
    }

    #[test]
    fn test_multiple_if_guards_with_return_hash() {
        // Multiple if guards each returning a hash
        let body = parse_fn_body(
            "fn validate(data)\n  if data == null\n    return {\"error\": \"missing\"}\n  end\n  if data == 0\n    return {\"error\": \"zero\"}\n  end\n  {\"ok\": true}\nend",
        );
        assert_eq!(body.len(), 3, "if + if + hash");
    }

    #[test]
    fn test_binary_clock_pattern() {
        // Pattern from live_controller: nested if/else for bit extraction
        let body = parse_fn_body(
            "fn bits(n)\n  let b1 = 0\n  let b0 = 0\n  if (n >= 2)\n    b1 = 1\n  end\n  if (n >= 1)\n    b0 = 1\n  end\n  {\"b1\": b1, \"b0\": b0}\nend",
        );
        assert_eq!(body.len(), 5, "let + let + if + if + hash");
    }

    #[test]
    fn test_section_color_pattern() {
        // Pattern from html.sl: if/elsif/else one-liners
        let body = parse_fn_body(
            "fn color(id)\n  if id == \"a\" return \"red\";\n  elsif id == \"b\" return \"blue\";\n  else return \"gray\";\nend",
        );
        assert_eq!(body.len(), 1, "single if/elsif/else chain");
    }

    #[test]
    fn test_nested_if_else_with_string_formatting() {
        // Nested if/else for string formatting (live_controller pattern)
        let body = parse_fn_body(
            "fn fmt(n)\n  let s = \"\" + n\n  if (n < 100)\n    if (n < 10)\n      s = \"00\" + n\n    else\n      s = \"0\" + n\n    end\n  end\n  s\nend",
        );
        assert_eq!(body.len(), 3, "let + if(nested) + s");
    }

    // ================================================================
    // Multi-line lambdas as method arguments
    // ================================================================

    #[test]
    fn test_pipe_lambda_end_body_in_call() {
        // items.map(|x|\n  x * 2\nend)
        let expr = parse_expr("items.map(|x|\n  let y = x * 2\n  y\nend)");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => match &arguments[0] {
                Argument::Positional(arg) => match &arg.kind {
                    ExprKind::Lambda { params, body, .. } => {
                        assert_eq!(params.len(), 1);
                        assert_eq!(params[0].name, "x");
                        assert_eq!(body.len(), 2, "let + y");
                    }
                    other => panic!("Expected lambda, got {:?}", other),
                },
                other => panic!("Expected positional, got {:?}", other),
            },
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_fn_lambda_end_body_in_call() {
        // items.filter(fn(u)\n  u > 0\nend)
        let expr = parse_expr("items.filter(fn(u)\n  let age = u\n  age >= 18\nend)");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => match &arguments[0] {
                Argument::Positional(arg) => match &arg.kind {
                    ExprKind::Lambda { params, body, .. } => {
                        assert_eq!(params.len(), 1);
                        assert_eq!(params[0].name, "u");
                        assert_eq!(body.len(), 2, "let + comparison");
                    }
                    other => panic!("Expected lambda, got {:?}", other),
                },
                other => panic!("Expected positional, got {:?}", other),
            },
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_pipe_lambda_brace_body_in_call() {
        // items.map(|x| { x * 2 })
        let expr = parse_expr("items.map(|x| { x * 2 })");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => match &arguments[0] {
                Argument::Positional(arg) => match &arg.kind {
                    ExprKind::Lambda { params, body, .. } => {
                        assert_eq!(params.len(), 1);
                        assert_eq!(params[0].name, "x");
                        assert_eq!(body.len(), 1);
                    }
                    other => panic!("Expected lambda, got {:?}", other),
                },
                other => panic!("Expected positional, got {:?}", other),
            },
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_pipe_lambda_end_body_chained() {
        // Chained method calls with end-body lambdas
        let expr = parse_expr("items.filter(|x|\n  x > 0\nend).map(|x|\n  x * 2\nend)");
        match &expr.kind {
            ExprKind::Call {
                callee, arguments, ..
            } => {
                // Outer call is .map(...)
                assert_eq!(arguments.len(), 1);
                match &arguments[0] {
                    Argument::Positional(arg) => {
                        assert!(matches!(&arg.kind, ExprKind::Lambda { .. }));
                    }
                    other => panic!("Expected positional, got {:?}", other),
                }
                // callee should be .map on the result of .filter(...)
                match &callee.kind {
                    ExprKind::Member { name, .. } => assert_eq!(name, "map"),
                    other => panic!("Expected member access, got {:?}", other),
                }
            }
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_trailing_brace_block_with_pipe_params() {
        // items.map() { |l| l + 1 } — pipe params on a trailing brace block
        let expr = parse_expr("items.map() { |l| l + 1 }");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => {
                assert_eq!(arguments.len(), 1, "block should be the only arg");
                match &arguments[0] {
                    Argument::Block(b) => match &b.kind {
                        ExprKind::Lambda { params, body, .. } => {
                            assert_eq!(params.len(), 1);
                            assert_eq!(params[0].name, "l");
                            assert_eq!(body.len(), 1);
                        }
                        other => panic!("Expected lambda block, got {:?}", other),
                    },
                    other => panic!("Expected Block argument, got {:?}", other),
                }
            }
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_trailing_brace_block_without_parens_with_pipe_params() {
        // items.map { |x| x * x } — no parens, pipe params on brace block
        let expr = parse_expr("items.map { |x| x * x }");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => match &arguments[0] {
                Argument::Block(b) => match &b.kind {
                    ExprKind::Lambda { params, .. } => {
                        assert_eq!(params.len(), 1);
                        assert_eq!(params[0].name, "x");
                    }
                    other => panic!("Expected lambda block, got {:?}", other),
                },
                other => panic!("Expected Block argument, got {:?}", other),
            },
            other => panic!("Expected call, got {:?}", other),
        }
    }

    /// The condition of an `if`/`while`/… statement, asserting the call in it
    /// took the `{ |x| … }` block (card #657).
    fn condition_call_has_block(cond: &Expr) -> bool {
        match &cond.kind {
            ExprKind::Call { arguments, .. } => {
                matches!(arguments.last(), Some(Argument::Block(_)))
            }
            ExprKind::Binary { left, .. } => condition_call_has_block(left),
            ExprKind::Member { object, .. } => condition_call_has_block(object),
            _ => false,
        }
    }

    #[test]
    fn test_brace_block_with_params_in_if_condition() {
        match parse_stmt("if xs.any? { |x| x.done }\n  print(1)\nend") {
            StmtKind::If {
                condition,
                then_branch,
                ..
            } => {
                assert!(condition_call_has_block(&condition), "{:?}", condition);
                match then_branch.kind {
                    StmtKind::Block(stmts) => assert_eq!(stmts.len(), 1),
                    other => panic!("Expected block body, got {:?}", other),
                }
            }
            other => panic!("Expected if, got {:?}", other),
        }
    }

    #[test]
    fn test_brace_block_in_unless_while_elsif_conditions() {
        match parse_stmt("unless xs.all? { |x| x > 1 }\n  print(1)\nend") {
            StmtKind::Unless { condition, .. } => assert!(condition_call_has_block(&condition)),
            other => panic!("Expected unless, got {:?}", other),
        }
        match parse_stmt("while xs.any? { |x| x > n }\n  n += 1\nend") {
            StmtKind::While { condition, .. } => assert!(condition_call_has_block(&condition)),
            other => panic!("Expected while, got {:?}", other),
        }
        match parse_stmt("if a\n  1\nelsif xs.find { |x| x == 2 }\n  2\nend") {
            StmtKind::If {
                else_branch: Some(else_branch),
                ..
            } => match else_branch.kind {
                StmtKind::If { condition, .. } => assert!(condition_call_has_block(&condition)),
                other => panic!("Expected elsif, got {:?}", other),
            },
            other => panic!("Expected if/elsif, got {:?}", other),
        }
    }

    #[test]
    fn test_brace_block_chained_in_condition_then_brace_body() {
        // The block binds to `filter`, the comparison continues, and the
        // following `{ … }` (no `|`) is still the brace body.
        match parse_stmt("if xs.filter { |x| x > 1 }.length > 0 { print(1) }") {
            StmtKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                assert!(matches!(condition.kind, ExprKind::Binary { .. }));
                assert!(condition_call_has_block(&condition));
                assert!(else_branch.is_none());
                match then_branch.kind {
                    StmtKind::Block(stmts) => assert_eq!(stmts.len(), 1),
                    other => panic!("Expected block body, got {:?}", other),
                }
            }
            other => panic!("Expected if, got {:?}", other),
        }
    }

    #[test]
    fn test_brace_body_without_pipe_stays_the_body() {
        // `{` with no `|` after a call in a condition is still the body.
        match parse_stmt("if xs.empty? { print(1) }") {
            StmtKind::If {
                condition,
                then_branch,
                ..
            } => {
                assert!(!condition_call_has_block(&condition));
                assert!(matches!(then_branch.kind, StmtKind::Block(_)));
            }
            other => panic!("Expected if, got {:?}", other),
        }
    }

    #[test]
    fn test_brace_block_in_postfix_condition() {
        let stmts =
            parse_stmts("print(1) if xs.any? { |x| x > 1 }\nprint(2) unless xs.any? { |x| x > 9 }");
        assert_eq!(stmts.len(), 2);
    }

    #[test]
    fn test_empty_pipe_lambda_end_body_in_call() {
        // run(||\n  42\nend)
        let expr = parse_expr("run(||\n  42\nend)");
        match &expr.kind {
            ExprKind::Call { arguments, .. } => match &arguments[0] {
                Argument::Positional(arg) => match &arg.kind {
                    ExprKind::Lambda { params, body, .. } => {
                        assert_eq!(params.len(), 0);
                        assert_eq!(body.len(), 1);
                    }
                    other => panic!("Expected lambda, got {:?}", other),
                },
                other => panic!("Expected positional, got {:?}", other),
            },
            other => panic!("Expected call, got {:?}", other),
        }
    }

    #[test]
    fn test_not_keyword_equals_bang() {
        let bang_expr = parse_expr("!true;");
        let not_expr = parse_expr("not true;");

        match (&bang_expr.kind, &not_expr.kind) {
            (
                ExprKind::Unary {
                    operator: bang_op, ..
                },
                ExprKind::Unary {
                    operator: not_op, ..
                },
            ) => {
                assert_eq!(bang_op, not_op);
            }
            _ => panic!("Expected both to be unary expressions"),
        }
    }

    // ── Safe navigation operator (&.) ──

    #[test]
    fn test_safe_navigation_member() {
        let expr = parse_expr("user&.name;");
        match expr.kind {
            ExprKind::SafeMember { object, name } => {
                assert_eq!(name, "name");
                assert!(matches!(object.kind, ExprKind::Variable(ref v) if v == "user"));
            }
            _ => panic!("Expected SafeMember, got {:?}", expr.kind),
        }
    }

    #[test]
    fn test_safe_navigation_method_call() {
        let expr = parse_expr("user&.greet();");
        match expr.kind {
            ExprKind::Call { callee, arguments } => {
                assert!(arguments.is_empty());
                match callee.kind {
                    ExprKind::SafeMember { object, name } => {
                        assert_eq!(name, "greet");
                        assert!(matches!(object.kind, ExprKind::Variable(ref v) if v == "user"));
                    }
                    _ => panic!("Expected SafeMember callee, got {:?}", callee.kind),
                }
            }
            _ => panic!("Expected Call, got {:?}", expr.kind),
        }
    }

    #[test]
    fn test_safe_navigation_chained() {
        let expr = parse_expr("user&.address&.city;");
        match expr.kind {
            ExprKind::SafeMember { object, name } => {
                assert_eq!(name, "city");
                match object.kind {
                    ExprKind::SafeMember {
                        object: inner,
                        name: inner_name,
                    } => {
                        assert_eq!(inner_name, "address");
                        assert!(matches!(inner.kind, ExprKind::Variable(ref v) if v == "user"));
                    }
                    _ => panic!("Expected inner SafeMember"),
                }
            }
            _ => panic!("Expected SafeMember, got {:?}", expr.kind),
        }
    }

    #[test]
    fn test_safe_navigation_with_nullish_coalescing() {
        let expr = parse_expr("user&.name ?? \"default\";");
        match expr.kind {
            ExprKind::NullishCoalescing { left, right } => {
                assert!(matches!(left.kind, ExprKind::SafeMember { .. }));
                assert!(matches!(right.kind, ExprKind::StringLiteral(ref s) if s == "default"));
            }
            _ => panic!("Expected NullishCoalescing, got {:?}", expr.kind),
        }
    }

    // =========================================================================
    // Postfix if/unless same-line requirement
    // =========================================================================

    #[test]
    fn test_postfix_if_same_line() {
        // Postfix if on the same line should work
        let stmts = parse_stmts("let x = 0\nx = 42 if true\n");
        assert_eq!(stmts.len(), 2);
        // Second statement should be an if (postfix form)
        assert!(matches!(stmts[1], StmtKind::If { .. }));
    }

    #[test]
    fn a_postfix_condition_ends_with_its_line() {
        for statement in [
            "foo(1)",
            "next 1",
            "x = 1",
            "break",
            "return 1",
            "throw \"e\"",
        ] {
            for word in ["if", "unless"] {
                for condition in ["a < b", "(a + 1) == b"] {
                    let source = format!("{statement} {word} {condition}\n-1\n");
                    let stmts = parse_stmts(&source);
                    assert!(
                        matches!(
                            stmts.as_slice(),
                            [
                                StmtKind::If { .. } | StmtKind::Unless { .. },
                                StmtKind::Expression(_)
                            ]
                        ),
                        "{source}: {stmts:?}"
                    );
                }
            }
        }
        // An operator at the end of the line still continues it.
        assert_eq!(parse_stmts("foo(1) if a &&\n  b\n").len(), 1);
    }

    #[test]
    fn test_expression_followed_by_if_block_end_style() {
        // Expression on one line followed by if/end block on next lines
        // must NOT be treated as postfix-if
        let stmts = parse_stmts("print(\"hello\")\nif true\n  let x = 1\nend\n");
        assert_eq!(stmts.len(), 2);
        // First: expression statement (print call)
        assert!(matches!(stmts[0], StmtKind::Expression(_)));
        // Second: regular if statement (not postfix)
        match &stmts[1] {
            StmtKind::If { then_branch, .. } => {
                // then_branch should contain a let statement
                match &then_branch.kind {
                    StmtKind::Block(body) => assert!(!body.is_empty()),
                    _ => panic!("Expected block in then_branch"),
                }
            }
            _ => panic!("Expected if statement, got {:?}", stmts[1]),
        }
    }

    #[test]
    fn test_method_call_with_hash_arg_followed_by_if_end() {
        // This was the original bug: method call with hash literal arg
        // followed by if/end on next line
        let stmts = parse_stmts(
            "Vm.update(\"id\", {\"status\": \"ready\"})\nif true\n  print(\"ok\")\nend\n",
        );
        assert_eq!(stmts.len(), 2);
        assert!(matches!(stmts[0], StmtKind::Expression(_)));
        assert!(matches!(stmts[1], StmtKind::If { .. }));
    }

    #[test]
    fn test_postfix_unless_same_line() {
        let stmts = parse_stmts("let x = 0\nx = 42 unless false\n");
        assert_eq!(stmts.len(), 2);
        assert!(matches!(stmts[1], StmtKind::If { .. }));
    }

    #[test]
    fn test_expression_followed_by_if_block_with_return() {
        // Full pattern from controllers: expr, if/end, return
        let stmts =
            parse_stmts("print(\"hello\")\nif true\n  print(\"world\")\nend\nreturn \"ok\"\n");
        assert_eq!(stmts.len(), 3);
        assert!(matches!(stmts[0], StmtKind::Expression(_)));
        assert!(matches!(stmts[1], StmtKind::If { .. }));
        assert!(matches!(stmts[2], StmtKind::Return(_)));
    }

    #[test]
    fn test_enum_declaration_with_unit_and_payload_variants() {
        let stmts =
            parse_stmts("enum Status {\n  Active,\n  Archived,\n  Pending(reason: String)\n}\n");
        let decl = match &stmts[0] {
            StmtKind::Enum(decl) => decl,
            other => panic!("expected enum declaration, got {:?}", other),
        };
        assert_eq!(decl.name, "Status");
        assert_eq!(decl.variants.len(), 3);
        assert_eq!(decl.variants[0].name, "Active");
        assert!(decl.variants[0].payload.is_empty());
        assert_eq!(decl.variants[2].name, "Pending");
        assert_eq!(decl.variants[2].payload.len(), 1);
        assert_eq!(decl.variants[2].payload[0].name, "reason");
        assert!(decl.methods.is_empty());
    }

    #[test]
    fn test_enum_declaration_with_method() {
        let stmts = parse_stmts(
            "enum Color {\n  Red,\n  Blue\n\n  fn hex() -> String { return \"#000\" }\n}\n",
        );
        let decl = match &stmts[0] {
            StmtKind::Enum(decl) => decl,
            other => panic!("expected enum declaration, got {:?}", other),
        };
        assert_eq!(decl.variants.len(), 2);
        assert_eq!(decl.methods.len(), 1);
        assert_eq!(decl.methods[0].name, "hex");
    }

    #[test]
    fn test_enum_variant_match_pattern() {
        let stmts = parse_stmts(
            "let r = match s {\n  Status.Active => 1,\n  Status.Pending(reason) => 2,\n  _ => 0,\n}\n",
        );
        let arms = match &stmts[0] {
            StmtKind::Let {
                initializer: Some(expr),
                ..
            } => match &expr.kind {
                ExprKind::Match { arms, .. } => arms,
                other => panic!("expected match expression, got {:?}", other),
            },
            other => panic!("expected let with match, got {:?}", other),
        };
        match &arms[0].pattern {
            MatchPattern::EnumVariant {
                enum_name,
                variant_name,
                bindings,
            } => {
                assert_eq!(enum_name, "Status");
                assert_eq!(variant_name, "Active");
                assert!(bindings.is_empty());
            }
            other => panic!("expected enum-variant pattern, got {:?}", other),
        }
        match &arms[1].pattern {
            MatchPattern::EnumVariant {
                variant_name,
                bindings,
                ..
            } => {
                assert_eq!(variant_name, "Pending");
                assert_eq!(bindings.len(), 1);
                assert!(matches!(bindings[0], MatchPattern::Variable(_)));
            }
            other => panic!(
                "expected enum-variant pattern with binding, got {:?}",
                other
            ),
        }
    }

    #[test]
    fn test_match_accepts_both_brace_and_end_forms() {
        // Brace form.
        let braces = parse_stmts("let a = match x { 1 => \"one\", _ => \"other\" }\n");
        // Ruby-style `end` form.
        let ends = parse_stmts("let b = match x\n  1 => \"one\",\n  _ => \"other\",\nend\n");
        for stmts in [braces, ends] {
            match &stmts[0] {
                StmtKind::Let {
                    initializer: Some(expr),
                    ..
                } => match &expr.kind {
                    ExprKind::Match { arms, .. } => assert_eq!(arms.len(), 2),
                    other => panic!("expected match expression, got {:?}", other),
                },
                other => panic!("expected let with match, got {:?}", other),
            }
        }
    }

    #[test]
    fn test_line_leading_bracket_starts_a_statement_not_an_index() {
        // A `[` opening a new line is an array literal, never an index into the
        // expression that ended on the line before. Without that rule the
        // brace-less `for` head swallowed the body's first statement and this
        // failed to parse at all (`[1, 2][10, 20]` -> "expected ]").
        let stmts = parse_stmts("for n in [1, 2]\n  [10, 20].each(fn(x) { x })\nend\n");
        match &stmts[0] {
            StmtKind::For { iterable, body, .. } => {
                assert!(
                    matches!(iterable.kind, ExprKind::Array(_)),
                    "for-head must stay the array literal, got {:?}",
                    iterable.kind
                );
                match &body.kind {
                    StmtKind::Block(stmts) => {
                        assert_eq!(stmts.len(), 1, "body statement must not be absorbed")
                    }
                    other => panic!("expected block body, got {:?}", other),
                }
            }
            other => panic!("expected for statement, got {:?}", other),
        }

        // Same rule between two ordinary statements.
        let seq = parse_stmts("let total = 5\n[1, 2].each(fn(x) { x })\n");
        assert_eq!(seq.len(), 2, "the `[` line must be its own statement");

        // But a genuine index on the SAME line still parses as an index.
        match parse_stmt("let first = rows[0]\n") {
            StmtKind::Let {
                initializer: Some(expr),
                ..
            } => assert!(
                matches!(expr.kind, ExprKind::Index { .. }),
                "same-line index must still be an index, got {:?}",
                expr.kind
            ),
            other => panic!("expected let, got {:?}", other),
        }
    }

    #[test]
    fn test_line_leading_paren_starts_a_statement_not_a_call() {
        // A `(` opening a new line is a grouped expression, never a call on
        // the line before: `b` then `(a + b) * 2` used to read as
        // `b((a + b)) * 2`, and `soli fmt` printed that call on one line.
        let seq = parse_stmts("total = a + b\n(a + b) * 2\n");
        assert_eq!(seq.len(), 2, "the `(` line must be its own statement");
        match &seq[1] {
            StmtKind::Expression(expr) => assert!(
                matches!(expr.kind, ExprKind::Binary { .. }),
                "expected `(a + b) * 2`, got {:?}",
                expr.kind
            ),
            other => panic!("expected expression statement, got {:?}", other),
        }

        // A call whose arguments open on the SAME line still spans lines.
        let call = parse_stmts("total = add(\n  1,\n  2\n)\n");
        assert_eq!(call.len(), 1);
    }

    /// Class-body DSL calls are recognized by name. `connection` and `table`
    /// were both missing from that list, so `connection "legacy"` — the
    /// documented multi-database binding — failed to parse as "expected ':'
    /// and type annotation for field declaration", making the feature
    /// unusable. Keep every routing declaration parseable.
    #[test]
    fn class_body_accepts_database_routing_declarations() {
        for body in [
            "connection \"legacy\"",
            "table \"orders\"",
            "connection \"legacy\"\n  table \"orders\"",
            // Parenthesised form must keep working too.
            "connection(\"legacy\")",
            "table(\"orders\")",
        ] {
            let source = format!("class Order < Model {{\n  {body}\n}}");
            let tokens = Scanner::new(&source).scan_tokens().expect("lex");
            Parser::new(tokens)
                .parse()
                .unwrap_or_else(|e| panic!("{body:?} should parse in a class body: {e}"));
        }
    }

    /// A field genuinely named `table`/`connection` still needs its type
    /// annotation, so the DSL names must not swallow field declarations.
    #[test]
    fn fields_named_like_routing_declarations_still_parse() {
        let source = "class Seat < Model {\n  table: String;\n  connection: String;\n}";
        let tokens = Scanner::new(source).scan_tokens().expect("lex");
        Parser::new(tokens).parse().expect("annotated fields parse");
    }

    /// How many arguments the last `next` called in `source` takes.
    fn next_arguments(source: &str) -> Result<usize, String> {
        let tokens = Scanner::new(source)
            .scan_tokens()
            .map_err(|e| e.to_string())?;
        let program = Parser::new(tokens).parse().map_err(|e| e.to_string())?;
        let mut found = None;
        crate::ast::walk::walk_stmts(&program.statements, &mut |_| {}, &mut |expr| {
            if let ExprKind::Call { callee, arguments } = &expr.kind {
                if matches!(&callee.kind, ExprKind::Variable(name) if name == "next") {
                    found = Some(arguments.len());
                }
            }
        });
        found.ok_or_else(|| format!("no call of `next` in {:?}", program.statements))
    }

    #[test]
    fn next_takes_one_value_on_its_line() -> Result<(), String> {
        for source in [
            "next 0 if a",
            "next [k, v] if a",
            "next -1 if a",
            "next !a",
            "next a ? b : c",
            "x = match a { 1 => next 0, n => n }",
            "x = match a { 1 => next a, n => n }",
            "x = a ? next b : c",
            "x = a || next 0",
        ] {
            let count = next_arguments(source).map_err(|e| format!("{source}: {e}"))?;
            assert_eq!(count, 1, "{source}");
        }
        // A variable of that name, and a `next` alone on its line.
        for source in [
            "next[0]",
            "next - 1",
            "next-1",
            "next\n0",
            "next\n[1]",
            "next if a",
        ] {
            assert!(next_arguments(source).is_err(), "{source}");
        }
        Ok(())
    }
}

mod depth_limit_tests {
    use crate::lexer::Scanner;
    use crate::parser::Parser;

    fn parse(source: &str) -> Result<(), String> {
        let tokens = Scanner::new(source)
            .scan_tokens()
            .map_err(|e| e.to_string())?;
        Parser::new(tokens)
            .parse()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Deeply nested groupings must produce a clean parser error, never a
    /// native stack overflow (which aborts without unwinding, beyond the
    /// reach of the server's `catch_unwind` fault isolation).
    #[test]
    fn deep_paren_nesting_errors_instead_of_overflowing() {
        let source = format!("{}1{}", "(".repeat(100_000), ")".repeat(100_000));
        let err = parse(&source).expect_err("must refuse absurd nesting");
        assert!(err.contains("too deeply"), "unexpected error: {err}");
    }

    #[test]
    fn deep_unary_chain_errors_instead_of_overflowing() {
        let source = format!("{}x", "!".repeat(100_000));
        let err = parse(&source).expect_err("must refuse absurd nesting");
        assert!(err.contains("too deeply"), "unexpected error: {err}");
    }

    /// A chain nests its tree one level per link, though the source nests
    /// nothing: every walk of the tree after the parser recursed that deep.
    #[test]
    fn a_long_chain_errors_instead_of_overflowing() -> Result<(), String> {
        type Chain = fn(usize) -> String;
        let chains: [(&str, Chain); 7] = [
            ("sum", |n| vec!["1"; n].join(" + ")),
            ("calls", |n| format!("x{}", ".a()".repeat(n / 2))),
            ("members", |n| format!("x{}", ".a".repeat(n))),
            ("ternary", |n| format!("{}0", "a ? 1 : ".repeat(n))),
            ("nested", |n| {
                let chain = |first: &str| format!("({first}{})", " + 1".repeat(n / 4));
                chain(&chain(&chain(&chain("1"))))
            }),
            ("elsif", |n| {
                format!("if a\n  1\n{}end", "elsif b\n  2\n".repeat(n))
            }),
            ("interpolated", |n| {
                format!("\"#{{{}}}\"", vec!["1"; n].join(" + "))
            }),
        ];
        // The parser itself recurses for a ternary or an `elsif`, in a debug
        // build with larger frames than a test thread's stack takes.
        let checked = std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(move || {
                for (name, chain) in chains {
                    parse(&chain(900)).map_err(|e| format!("{name}: {e}"))?;
                    match parse(&chain(5_000)) {
                        Err(e) if e.contains("too long") => {}
                        other => return Err(format!("{name}: {other:?}")),
                    }
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        checked
            .join()
            .map_err(|_| "the parser panicked".to_string())?
    }

    #[test]
    fn many_statements_do_not_add_up() -> Result<(), String> {
        parse(&"x = a.b.c(1 + 2) + 3\n".repeat(5_000))?;
        parse(&format!(
            "xs = [{}]\n",
            vec!["a.b(1 + 2)"; 5_000].join(", ")
        ))
    }

    #[test]
    fn strings_nested_in_interpolations_error_past_the_limit() {
        let source = format!("{}1{}", "\"#{".repeat(2_000), "}\"".repeat(2_000));
        let err = parse(&source).expect_err("must refuse absurd nesting");
        assert!(err.contains("too deeply"), "unexpected error: {err}");
    }

    #[test]
    fn deep_array_literal_nesting_errors_instead_of_overflowing() {
        let source = format!("{}{}", "[".repeat(50_000), "]".repeat(50_000));
        let err = parse(&source).expect_err("must refuse absurd nesting");
        assert!(err.contains("too deeply"), "unexpected error: {err}");
    }

    #[test]
    fn deep_match_pattern_nesting_errors_instead_of_overflowing() {
        // Patterns recurse independently of expressions.
        let mut pattern = "x".to_string();
        for _ in 0..2_000 {
            pattern = format!("[{}]", pattern);
        }
        let source = format!(
            "let result = match value {{ {} => \"deep\", _ => \"other\" }};",
            pattern
        );
        let err = parse(&source).expect_err("must refuse absurd pattern nesting");
        assert!(err.contains("too deeply"), "unexpected error: {err}");
    }

    #[test]
    fn deep_nested_type_annotations_error_instead_of_overflowing() {
        // Function types recurse via their parameter and return types.
        let mut ty = "Int".to_string();
        for _ in 0..2_000 {
            ty = format!("Fn({ty}) -> Int");
        }
        let source = format!("let callback: {ty} = fn(x) {{ x }};");
        let err = parse(&source).expect_err("must refuse absurd type nesting");
        assert!(err.contains("too deeply"), "unexpected error: {err}");
    }
    /// Legitimate nesting well under the limit still parses.
    #[test]
    fn moderate_nesting_still_parses() {
        let source = format!("{}1{}", "(".repeat(40), ")".repeat(40));
        parse(&source).expect("40-deep grouping parses");
    }

    /// A port of a bounded context: an interface inside a module, kept apart
    /// from the nested classes, with qualified names after `implements` and
    /// `extends` (#1303).
    #[test]
    fn an_interface_is_declared_inside_a_module() -> Result<(), String> {
        let module = class_of(
            "module Billing\n  interface PaymentGateway extends Shared::Port\n    def charge(cents: Int) -> String\n  end\n\n  class Fake implements PaymentGateway, Audit::Logged\n  end\nend\n",
        )?;
        assert_eq!(module.nested_interfaces.len(), 1);
        let port = &module.nested_interfaces[0];
        assert_eq!(port.name, "PaymentGateway");
        assert_eq!(port.extends, vec!["Shared::Port".to_string()]);
        assert_eq!(module.nested_classes.len(), 1);
        assert_eq!(
            module.nested_classes[0].interfaces,
            vec!["PaymentGateway".to_string(), "Audit::Logged".to_string()]
        );
        let names: Vec<String> = module
            .nested_declarations()
            .iter()
            .map(|decl| format!("{}:{}", decl.name, decl.is_interface))
            .collect();
        assert_eq!(names, vec!["PaymentGateway:true", "Fake:false"]);
        Ok(())
    }

    /// `-> Billing::Invoice`, `gateway: Billing::PaymentGateway?`: a type
    /// annotation names a class or an interface of a module in full.
    #[test]
    fn a_type_annotation_takes_a_qualified_name() -> Result<(), String> {
        let class = class_of(
            "class Payments\n  def pick(gateway: Billing::PaymentGateway?) -> Billing::Invoice\n    nil\n  end\nend\n",
        )?;
        let method = &class.methods[0];
        assert_eq!(
            method.params[0].type_annotation.to_string(),
            "Billing::PaymentGateway?"
        );
        let returned = method.return_type.as_ref().ok_or("no return type")?;
        assert_eq!(returned.to_string(), "Billing::Invoice");
        Ok(())
    }

    fn interface_of(source: &str) -> Result<crate::ast::InterfaceDecl, String> {
        let tokens = Scanner::new(source)
            .scan_tokens()
            .map_err(|e| e.to_string())?;
        let program = Parser::new(tokens).parse().map_err(|e| e.to_string())?;
        match &program.statements[0].kind {
            crate::ast::StmtKind::Interface(decl) => Ok((**decl).clone()),
            other => Err(format!("not an interface: {other:?}")),
        }
    }

    #[test]
    fn an_interface_reads_in_the_end_form_and_the_brace_form() -> Result<(), String> {
        let ruby = interface_of(
            "interface Repository\n  def find(id: Int) -> String\n  def count -> Int\n  def reset\nend\n",
        )?;
        let braces = interface_of(
            "interface Repository {\n  fn find(id: Int) -> String\n  fn count() -> Int\n  def reset\n}\n",
        )?;
        let shape = |decl: &crate::ast::InterfaceDecl| {
            decl.methods
                .iter()
                .map(|m| (m.name.clone(), m.params.len(), m.return_type.is_some()))
                .collect::<Vec<_>>()
        };
        assert_eq!(shape(&ruby), shape(&braces));
        assert_eq!(
            shape(&ruby),
            vec![
                ("find".to_string(), 1, true),
                ("count".to_string(), 0, true),
                ("reset".to_string(), 0, false),
            ]
        );
        assert!(interface_of("interface Marker\nend\n")?.methods.is_empty());
        Ok(())
    }

    #[test]
    fn a_method_body_in_an_interface_is_named_as_such() -> Result<(), String> {
        let Err(err) =
            interface_of("interface Named\n  def name -> String\n    \"x\"\n  end\nend\n")
        else {
            return Err("a method body in an interface parsed".to_string());
        };
        assert!(
            err.contains("interface 'Named' holds method signatures only"),
            "{err}"
        );
        Ok(())
    }

    fn class_of(source: &str) -> Result<crate::ast::ClassDecl, String> {
        let tokens = Scanner::new(source)
            .scan_tokens()
            .map_err(|e| e.to_string())?;
        let program = Parser::new(tokens).parse().map_err(|e| e.to_string())?;
        match &program.statements[0].kind {
            crate::ast::StmtKind::Class(decl) => Ok((**decl).clone()),
            other => Err(format!("not a class: {other:?}")),
        }
    }

    #[test]
    fn an_abstract_class_lists_its_bodiless_methods_and_gives_them_a_throw() -> Result<(), String> {
        let decl = class_of(
            "abstract class Shape\n  abstract def area -> Float\n  abstract def scale(by: Float)\n  def name\n    \"shape\"\n  end\nend\n",
        )?;
        assert!(decl.is_abstract);
        assert_eq(
            decl.abstract_methods.clone(),
            vec!["area".to_string(), "scale".to_string()],
        );
        let Some(area) = decl.methods.iter().find(|m| m.name == "area") else {
            return Err("no area".to_string());
        };
        assert!(matches!(
            area.body.first().map(|s| &s.kind),
            Some(crate::ast::StmtKind::Throw(_))
        ));
        assert!(!class_of("class Plain\nend\n")?.is_abstract);
        Ok(())
    }

    fn assert_eq(a: Vec<String>, b: Vec<String>) {
        assert!(a == b, "{a:?} != {b:?}");
    }

    #[test]
    fn abstract_stays_a_plain_name_elsewhere() -> Result<(), String> {
        let tokens = Scanner::new("abstract = 1\nprint(abstract + 1)\n")
            .scan_tokens()
            .map_err(|e| e.to_string())?;
        Parser::new(tokens).parse().map_err(|e| e.to_string())?;
        Ok(())
    }

    #[test]
    fn an_abstract_def_needs_an_abstract_class() -> Result<(), String> {
        let Err(err) = class_of("class Shape\n  abstract def area\nend\n") else {
            return Err("an abstract def in a concrete class parsed".to_string());
        };
        assert!(
            err.contains("`abstract def area` in class 'Shape', which is not abstract"),
            "{err}"
        );
        Ok(())
    }

    #[test]
    fn an_abstract_static_method_is_named_as_such() -> Result<(), String> {
        for source in [
            "abstract class S\n  abstract static def make\nend\n",
            "abstract class S\n  static abstract def make\nend\n",
        ] {
            let Err(err) = class_of(source) else {
                return Err(format!("{source:?} parsed"));
            };
            assert!(err.contains("a static method cannot be abstract"), "{err}");
        }
        Ok(())
    }
}
