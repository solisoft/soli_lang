use soli_syntax::ast::stmt::{ClassDecl, Stmt, StmtKind};

use super::rules;
use super::Linter;

impl Linter {
    pub(crate) fn lint_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Expression(expr) => self.lint_expr(expr),

            StmtKind::Break => {}

            StmtKind::Let {
                name,
                type_annotation: _,
                initializer,
            } => {
                rules::naming::check_variable_name(name, stmt.span, &mut self.diagnostics);
                if let Some(init) = initializer {
                    self.lint_expr(init);
                }
            }

            StmtKind::Const {
                name,
                type_annotation: _,
                initializer,
            } => {
                rules::naming::check_constant_name(name, stmt.span, &mut self.diagnostics);
                self.lint_expr(initializer);
            }

            StmtKind::Block(stmts) => {
                if stmts.is_empty() {
                    rules::style::check_empty_block(stmt.span, &mut self.diagnostics);
                } else {
                    rules::smell::check_unreachable_code(stmts, &mut self.diagnostics);
                    rules::reflex::check_create_guard(stmts, &mut self.diagnostics);
                    for s in stmts {
                        self.lint_stmt(s);
                    }
                }
            }

            StmtKind::If {
                condition,
                then_branch,
                else_branch,
            }
            | StmtKind::Unless {
                condition,
                then_branch,
                else_branch,
            } => {
                self.depth += 1;
                rules::smell::check_deep_nesting(self.depth, stmt.span, &mut self.diagnostics);
                rules::reflex::check_create_condition(condition, &mut self.diagnostics);
                rules::reflex::check_always_true(condition, &mut self.diagnostics);
                self.lint_expr(condition);
                self.lint_stmt(then_branch);
                if let Some(else_b) = else_branch {
                    self.lint_stmt(else_b);
                }
                self.depth -= 1;
            }

            StmtKind::Case {
                subject,
                whens,
                else_branch,
            } => {
                self.depth += 1;
                rules::smell::check_deep_nesting(self.depth, stmt.span, &mut self.diagnostics);
                if let Some(e) = subject {
                    self.lint_expr(e);
                }
                for when in whens {
                    for pattern in &when.patterns {
                        // Without a subject a `when` is a condition
                        if subject.is_none() {
                            rules::reflex::check_always_true(pattern, &mut self.diagnostics);
                        }
                        self.lint_expr(pattern);
                    }
                    self.lint_stmt(&when.body);
                }
                if let Some(else_b) = else_branch {
                    self.lint_stmt(else_b);
                }
                self.depth -= 1;
            }

            StmtKind::While { condition, body } => {
                self.depth += 1;
                rules::smell::check_deep_nesting(self.depth, stmt.span, &mut self.diagnostics);
                rules::reflex::check_always_true(condition, &mut self.diagnostics);
                self.lint_expr(condition);
                self.lint_stmt(body);
                self.depth -= 1;
            }

            StmtKind::For {
                variable,
                index_variable,
                iterable,
                body,
            } => {
                rules::naming::check_variable_name(variable, stmt.span, &mut self.diagnostics);
                if let Some(idx_var) = index_variable {
                    rules::naming::check_variable_name(idx_var, stmt.span, &mut self.diagnostics);
                }
                self.depth += 1;
                rules::smell::check_deep_nesting(self.depth, stmt.span, &mut self.diagnostics);
                self.lint_expr(iterable);
                self.lint_stmt(body);
                self.depth -= 1;
            }

            StmtKind::Return(value) => {
                if let Some(val) = value {
                    self.lint_expr(val);
                }
            }

            StmtKind::Defer { action: expr, .. } | StmtKind::Throw(expr) => self.lint_expr(expr),

            StmtKind::Try {
                try_block,
                catch_clauses,
                finally_block,
            } => {
                self.depth += 1;
                rules::smell::check_deep_nesting(self.depth, stmt.span, &mut self.diagnostics);
                self.lint_stmt(try_block);
                for clause in catch_clauses {
                    rules::smell::check_empty_catch(&clause.body, &mut self.diagnostics);
                    self.lint_stmt(&clause.body);
                }
                if let Some(finally) = finally_block {
                    self.lint_stmt(finally);
                }
                self.depth -= 1;
            }

            StmtKind::Function(decl) => {
                rules::naming::check_function_name(&decl.name, decl.span, &mut self.diagnostics);
                for param in &decl.params {
                    rules::naming::check_variable_name(
                        &param.name,
                        param.span,
                        &mut self.diagnostics,
                    );
                }
                crate::check_scope(
                    &decl.params,
                    &decl.body,
                    &self.program_names,
                    self.test_file,
                    &mut self.diagnostics,
                );
                self.lint_body(&decl.body);
            }

            StmtKind::Class(decl) => self.lint_class_decl(decl),

            StmtKind::Enum(decl) => {
                rules::naming::check_class_name(
                    "enum",
                    &decl.name,
                    decl.span,
                    &mut self.diagnostics,
                );
                // Lint the user-defined methods only; the synthesized variant
                // machinery is generated, not user source.
                for method in &decl.methods {
                    rules::naming::check_function_name(
                        &method.name,
                        method.span,
                        &mut self.diagnostics,
                    );
                    for param in &method.params {
                        rules::naming::check_variable_name(
                            &param.name,
                            param.span,
                            &mut self.diagnostics,
                        );
                    }
                    crate::check_scope(
                        &method.params,
                        &method.body,
                        &self.program_names,
                        self.test_file,
                        &mut self.diagnostics,
                    );
                    self.lint_body(&method.body);
                }
            }

            StmtKind::Interface(decl) => {
                rules::naming::check_class_name(
                    "interface",
                    &decl.name,
                    decl.span,
                    &mut self.diagnostics,
                );
            }

            StmtKind::Import(decl) => {
                rules::style::check_redundant_model_import(
                    &decl.path,
                    self.file_path.as_deref(),
                    decl.span,
                    &mut self.diagnostics,
                );
            }

            StmtKind::Export(inner) => self.lint_stmt(inner),
        }
    }

    fn lint_class_decl(&mut self, decl: &ClassDecl) {
        rules::naming::check_class_name("class", &decl.name, decl.span, &mut self.diagnostics);
        rules::smell::check_duplicate_methods(decl, &mut self.diagnostics);
        rules::smell::check_impure_domain(decl, &mut self.diagnostics);

        // Instance code by default; the static block, `static def`s and the
        // class-level statements below see the class as `this`.
        let outer_class_level_this = std::mem::replace(&mut self.class_level_this, false);
        let outer_scope = std::mem::take(&mut self.instance_scope);
        self.instance_scope.methods = decl
            .methods
            .iter()
            .filter(|m| !m.is_static)
            .map(|m| m.name.clone())
            .collect();

        // Lint field initializers
        for field in &decl.fields {
            if let Some(init) = &field.initializer {
                self.lint_expr(init);
            }
        }

        // Inside an instance method a bare name may be a method of the class
        // (`total` reads like `@total`), so those names are not undefined locals.
        let mut instance_scope_names = self.program_names.clone();
        instance_scope_names.own_mut().extend(
            decl.methods
                .iter()
                .filter(|m| !m.is_static)
                .map(|m| m.name.clone()),
        );

        // Lint methods
        for method in &decl.methods {
            rules::naming::check_function_name(&method.name, method.span, &mut self.diagnostics);
            for param in &method.params {
                rules::naming::check_variable_name(&param.name, param.span, &mut self.diagnostics);
            }
            let visible_names = if method.is_static {
                &self.program_names
            } else {
                &instance_scope_names
            };
            crate::check_scope(
                &method.params,
                &method.body,
                visible_names,
                self.test_file,
                &mut self.diagnostics,
            );
            self.class_level_this = method.is_static;
            self.instance_scope.locals.clear();
            self.instance_scope.declare(&method.params, &method.body);
            self.lint_body(&method.body);
            self.class_level_this = false;
        }

        // Lint constructor
        if let Some(ctor) = &decl.constructor {
            for param in &ctor.params {
                rules::naming::check_variable_name(&param.name, param.span, &mut self.diagnostics);
            }
            crate::check_scope(
                &ctor.params,
                &ctor.body,
                &instance_scope_names,
                self.test_file,
                &mut self.diagnostics,
            );
            self.instance_scope.locals.clear();
            self.instance_scope.declare(&ctor.params, &ctor.body);
            self.lint_body(&ctor.body);
        }

        // Lint static block
        self.class_level_this = true;
        if let Some(static_stmts) = &decl.static_block {
            for s in static_stmts {
                self.lint_stmt(s);
            }
        }

        // Lint class statements
        for s in &decl.class_statements {
            self.lint_stmt(s);
        }
        self.class_level_this = false;
        for invariant in &decl.invariants {
            for s in &invariant.body {
                self.lint_stmt(s);
            }
        }

        // Lint nested interfaces and classes
        for interface in &decl.nested_interfaces {
            rules::naming::check_class_name(
                "interface",
                &interface.name,
                interface.span,
                &mut self.diagnostics,
            );
        }
        for nested in &decl.nested_classes {
            self.lint_class_decl(nested);
        }

        self.class_level_this = outer_class_level_this;
        self.instance_scope = outer_scope;
    }
}
