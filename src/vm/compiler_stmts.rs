//! Statement compilation — AST statements to bytecode.

use std::sync::Arc;

use crate::ast::stmt::{CatchClause, FunctionDecl, ImportDecl, StmtKind, WhenClause};
use crate::ast::Stmt;
use crate::error::CompileError;

use super::chunk::Constant;
use super::compiler::{CompileResult, Compiler, FunctionType};
use super::opcode::Op;

const MAX_COMPILE_DEPTH: usize = 2048;

impl Compiler {
    /// Compile a statement. Its instructions record its column, as
    /// [`Self::compile_expr`]'s record theirs.
    pub fn compile_stmt(&mut self, stmt: &Stmt) -> CompileResult<()> {
        if self.compile_depth >= MAX_COMPILE_DEPTH {
            return Err(CompileError::new(
                "statement nesting too deep for compiler",
                stmt.span,
            ));
        }
        // Put back, not counted down: an error raised inside a function leaves
        // that function's compiler here, whose own count starts at zero.
        let depth = self.compile_depth;
        self.compile_depth = depth + 1;
        let outer = std::mem::replace(&mut self.column, stmt.span.column);
        let result = self.compile_stmt_at(stmt);
        self.column = outer;
        self.compile_depth = depth;
        result
    }

    fn compile_stmt_at(&mut self, stmt: &Stmt) -> CompileResult<()> {
        // Every statement begins at the locals baseline (the previous statement
        // left the value stack holding exactly the live locals). Resync the
        // tracked height here so the comprehension clean-position gate is
        // correct regardless of any drift during the prior statement.
        self.resync_stack_height();
        let line = stmt.span.line as usize;
        self.last_cover_line = 0;
        self.cover_line(line);
        self.debug_stmt(line);
        match &stmt.kind {
            StmtKind::Expression(expr) => {
                // A bare `name = value` that `hoist_locals` (or, at file
                // scope, `compile_entry_script`) chose to declare `name` here:
                // as for `let`, the value stays on the stack as the new
                // local's slot, with no store and no `Pop`.
                if let Some((name, value)) = self.take_in_place_decl(stmt)? {
                    self.compile_expr(value)?;
                    self.declare_in_place(name, false);
                    return Ok(());
                }
                // `debug` / `debug()` as a statement: pauses a connected step
                // debugger, or raises `RuntimeError::Breakpoint` with the
                // frame's locals for the dev error page.
                if self.is_builtin_named(expr, "debug") {
                    self.emit(Op::DebugBreak, line);
                    return Ok(());
                }
                if let Some(value) = self.builtin_next(expr) {
                    return self.compile_next(value, line);
                }
                // A view's write as a statement (`write_stmt`): the write
                // op pushes nothing, so there is no value to pop.
                if let Some((arg, escaped)) = super::compiler_exprs::template_write_call(expr) {
                    let outer = std::mem::replace(&mut self.column, expr.span.column);
                    let expr_line = expr.span.line as usize;
                    self.cover_line(expr_line);
                    let result = self.emit_template_write(arg, escaped, expr_line);
                    self.column = outer;
                    return result;
                }
                self.compile_expr(expr)?;
                self.emit(Op::Pop, line);
            }
            StmtKind::Let {
                name,
                type_annotation: _,
                initializer,
            } => {
                // A top-level variable the entry script keeps in a frame slot
                // (`compile_entry_script`): declared like a `let` in a
                // function, its value left on the stack as the slot.
                if self.take_in_place_binding(stmt)? {
                    match initializer {
                        Some(init) => self.compile_expr(init)?,
                        None => {
                            self.emit(Op::Null, line);
                        }
                    }
                    self.declare_in_place(name, false);
                } else {
                    self.compile_let(name, initializer.as_ref(), false, line)?;
                }
            }
            StmtKind::Const {
                name,
                type_annotation: _,
                initializer,
            } => {
                if self.take_in_place_binding(stmt)? {
                    self.compile_expr(initializer)?;
                    self.declare_in_place(name, true);
                } else {
                    self.compile_let(name, Some(initializer), true, line)?;
                }
            }
            StmtKind::Block(stmts) => {
                self.begin_scope();
                for s in stmts {
                    self.compile_stmt(s)?;
                }
                self.end_scope(line);
            }
            StmtKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.compile_if_stmt(condition, then_branch, else_branch.as_deref(), false, line)?;
            }
            StmtKind::Unless {
                condition,
                then_branch,
                else_branch,
            } => {
                self.compile_if_stmt(condition, then_branch, else_branch.as_deref(), true, line)?;
            }
            StmtKind::Case {
                subject,
                whens,
                else_branch,
            } => {
                self.compile_case(subject.as_ref(), whens, else_branch.as_deref(), false, line)?;
            }
            StmtKind::While { condition, body } => {
                self.compile_while(condition, body, line)?;
            }
            StmtKind::For {
                variable,
                index_variable,
                iterable,
                body,
            } => {
                self.compile_for(variable, index_variable.as_deref(), iterable, body, line)?;
            }
            StmtKind::Break => {
                // `emit_break` unwinds what the body pushed — locals above the
                // loop's baseline and, for a `for`, the iterator — then jumps
                // to the loop exit. It declines when the `break` sits inside a
                // `try` the loop does not enclose, because jumping out would
                // leave that handler live with its frame gone; those fall back
                // to the interpreter, which implements `break` in every
                // position.
                if !self.emit_break(line) {
                    return Err(CompileError::new(
                        "`break` outside a loop is not supported in compiled mode",
                        stmt.span,
                    ));
                }
            }
            StmtKind::Return(expr) => {
                if self.function_type == FunctionType::Constructor {
                    // `return` only ends a constructor: `new` is the
                    // instance, whatever follows the `return`, as on the
                    // tree-walker. Returning the value (nil for a bare
                    // guard) made `new K(..)` itself nil.
                    if let Some(expr) = expr {
                        self.compile_expr(expr)?;
                        self.emit(Op::Pop, line);
                    }
                    self.emit_default_return_value(line);
                } else if let Some(expr) = expr {
                    self.compile_expr(expr)?;
                } else {
                    self.emit(Op::Null, line);
                }
                // Every enclosing `finally` runs before the frame goes away.
                // The return value is already on the stack and each block is
                // stack-neutral (a block scopes and pops its own locals), so
                // `Op::Return` still pops the right value. Ruby's order too:
                // the value is computed first, then `ensure` runs.
                self.emit_explicit_return(line)?;
            }
            StmtKind::Defer { action, .. } => {
                let Some(slot) = self.defer_slot else {
                    return Err(CompileError::new(
                        "`defer` requires a function body",
                        stmt.span,
                    ));
                };
                self.emit(Op::GetLocal(slot), line);
                self.compile_expr(action)?;
                self.emit(Op::ArrayPush, line);
                self.emit(Op::Pop, line);
            }
            StmtKind::Throw(expr) => {
                self.compile_expr(expr)?;
                self.emit(Op::Throw, line);
            }
            StmtKind::Try {
                try_block,
                catch_clauses,
                finally_block,
            } => {
                self.compile_try(try_block, catch_clauses, finally_block.as_deref(), line)?;
            }
            StmtKind::Function(decl) => {
                self.compile_function_decl(decl, line)?;
            }
            StmtKind::Class(decl) => {
                self.compile_class_decl(decl, line)?;
            }
            StmtKind::Enum(decl) => {
                // Enums lower to an ordinary class the VM already compiles —
                // declaration, construction, and methods are all VM-native.
                self.compile_class_decl(&decl.lower_to_class(), line)?;
            }
            StmtKind::Interface(decl) => {
                // A value that names it (`implements?(PaymentGateway)`); its
                // `extends` are recorded by `Op::Interface`, at run time: a
                // cached chunk is not compiled again.
                self.compile_class_decl(&decl.lower_to_class(), line)?;
            }
            StmtKind::Import(decl) => {
                self.compile_import(decl, line)?;
            }
            StmtKind::Export(inner) => {
                // Export just compiles the inner statement — exports are handled at module level
                self.compile_stmt(inner)?;
            }
        }
        Ok(())
    }

    /// `next`, `next()`, `next value` or `next(value)`: the value it gives, if
    /// any. `None` for every other expression.
    ///
    /// Only the builtin: a local or a global the program declared itself is an
    /// ordinary variable, and reading it must not turn into a jump.
    fn builtin_next<'a>(&mut self, expr: &'a crate::ast::Expr) -> Option<NextValue<'a>> {
        next_call(expr).filter(|_| self.next_is_builtin())
    }

    /// Whether `next` is the builtin here, not a name of the program's.
    fn next_is_builtin(&mut self) -> bool {
        self.is_builtin("next")
    }

    /// `next` as a statement, or wherever it is the whole value: evaluate what
    /// it gives and leave. The stack holds nothing above the locals.
    ///
    /// At the top level of a script, outside any loop, there is nothing to
    /// leave and it does nothing.
    fn compile_next(&mut self, value: NextValue<'_>, line: usize) -> CompileResult<()> {
        match value {
            Some(value) => self.compile_expr(value)?,
            None => {
                self.emit(Op::Null, line);
            }
        }
        if self.has_way_out() || self.expr_wrapper {
            self.emit_next_with_value(line)
        } else {
            self.emit(Op::Pop, line);
            Ok(())
        }
    }

    /// An expression whose value is the value of the one around it — an arm
    /// of a `match`, a branch of `? :`, the right side of `&&`, `||` or `??` —
    /// or a `next` there, which leaves instead of giving one.
    pub(super) fn compile_branch(&mut self, expr: &crate::ast::Expr) -> CompileResult<()> {
        let Some(value) = self.builtin_next(expr) else {
            return self.compile_expr(expr);
        };
        let line = expr.span.line as usize;
        if !self.has_way_out() {
            return Err(CompileError::new(
                "`next` outside a loop, a block or a function",
                expr.span,
            ));
        }
        // Above a temporary (`1 + (x || next)`) the jump would leave it
        // behind: leave from a frame of its own, which drops what is above
        // the locals.
        if self.stack_height != self.locals.len() {
            return self.wrap_in_lambda(line, |inner| inner.compile_next(value, line));
        }
        let height = self.stack_height;
        self.compile_next(value, line)?;
        // Never reached. The code around still counts the branch's value.
        self.stack_height = height;
        self.emit(Op::Null, line);
        Ok(())
    }

    /// `expr` is a zero-argument call (or bare read) of the builtin `wanted`,
    /// not shadowed by a local or a global of the program's.
    fn is_builtin_named(&mut self, expr: &crate::ast::Expr, wanted: &str) -> bool {
        use crate::ast::ExprKind;
        let name = match &expr.kind {
            ExprKind::Variable(name) => name,
            ExprKind::Call { callee, arguments } if arguments.is_empty() => match &callee.kind {
                ExprKind::Variable(name) => name,
                _ => return false,
            },
            _ => return false,
        };
        name == wanted && self.is_builtin(wanted)
    }

    /// `name` read here is the builtin: no local or global of the program's.
    fn is_builtin(&mut self, name: &str) -> bool {
        matches!(
            self.resolve_variable(name),
            super::compiler::VariableAccess::Global(_)
        ) && !self.program_globals.borrow().contains(name)
    }

    fn compile_let(
        &mut self,
        name: &str,
        initializer: Option<&crate::ast::Expr>,
        is_const: bool,
        line: usize,
    ) -> CompileResult<()> {
        if let Some(init) = initializer {
            self.compile_expr(init)?;
        } else {
            self.emit(Op::Null, line);
        }

        if self.scope_depth > 0 {
            // Local variable
            match self.declare_variable(name, is_const) {
                // Fresh local: the value is already on the stack at its slot.
                super::compiler::DeclareOutcome::Declared => {}
                // Re-`let` of a name already in this scope means assignment.
                super::compiler::DeclareOutcome::Reassigns(slot) => {
                    self.emit(Op::SetLocal(slot), line);
                    self.emit(Op::Pop, line);
                }
                // A `let` after a `const` of that name: the constant stays.
                super::compiler::DeclareOutcome::Keeps => {
                    self.emit(Op::Pop, line);
                }
            }
        } else if !is_const && self.is_const_here(name) {
            self.emit(Op::Pop, line);
        } else if let Some(slot) = self.promoted_slot(name) {
            self.locals[slot as usize].is_const = is_const;
            // A top-level variable the entry script keeps in a frame slot,
            // declared a second time: the new value replaces the slot's, as
            // `DefineGlobal` replaced the global's.
            self.emit(Op::SetLocal(slot), line);
            self.emit(Op::Pop, line);
        } else {
            // Global variable
            if is_const {
                self.program_consts.borrow_mut().insert(name.to_string());
            }
            self.known_globals.borrow_mut().insert(name.to_string());
            // …and record that *this program* declared it, which is what tells
            // a user's `next` from the builtin.
            self.program_globals.borrow_mut().insert(name.to_string());
            self.program_variables.borrow_mut().insert(name.to_string());
            let idx = self.add_string_constant(name);
            self.emit(Op::DefineGlobal(idx), line);
        }
        Ok(())
    }

    /// Compile a branch condition and the forward jump that skips the code
    /// guarded by it, returning that jump for `patch_jump`. The jump is taken
    /// when the condition is falsy — or truthy, with `invert` (`unless`).
    ///
    /// A leading `!` (parentheses included) is folded into the jump's sense
    /// instead of compiled: `unless a < b`, `x unless a < b` and `if !(a < b)`
    /// (the parser spells both postfix `unless` forms that way) become
    /// `<a < b>, JumpIfTrue`, where they were `<a < b>, Not, JumpIfFalse` —
    /// one dispatch and a pushed Bool fewer. Exact, because `!v` is
    /// `Bool(!v.is_truthy())` on both engines and the jump tests nothing but
    /// truthiness: `!!v` branches as `v` does.
    pub(super) fn compile_condition_jump(
        &mut self,
        condition: &crate::ast::Expr,
        invert: bool,
        line: usize,
    ) -> CompileResult<usize> {
        use crate::ast::expr::{ExprKind, UnaryOp};
        let mut condition = condition;
        let mut invert = invert;
        loop {
            match &condition.kind {
                ExprKind::Unary {
                    operator: UnaryOp::Not,
                    operand,
                } => {
                    invert = !invert;
                    condition = operand;
                }
                ExprKind::Grouping(inner) => condition = inner,
                _ => break,
            }
        }
        self.compile_expr(condition)?;
        let jump = if invert {
            Op::JumpIfTrue(0)
        } else {
            Op::JumpIfFalse(0)
        };
        Ok(self.emit_jump(jump, line))
    }

    fn compile_if_stmt(
        &mut self,
        condition: &crate::ast::Expr,
        then_branch: &Stmt,
        else_branch: Option<&Stmt>,
        invert: bool,
        line: usize,
    ) -> CompileResult<()> {
        let then_jump = self.compile_condition_jump(condition, invert, line)?;

        self.compile_stmt(then_branch)?;

        if let Some(else_stmt) = else_branch {
            let else_jump = self.emit_jump(Op::Jump(0), line);
            self.patch_jump(then_jump);
            self.compile_stmt(else_stmt)?;
            self.patch_jump(else_jump);
        } else {
            self.patch_jump(then_jump);
        }
        Ok(())
    }

    /// `case`: the subject is evaluated once into a hidden local; each `when`
    /// tests its values in order and runs its body on the first match
    /// (`CaseEq`, or bounds for a range written there), else falls to the
    /// next `when`, then the `else`. Without a subject a `when` value is a
    /// condition. In tail position every body is a tail (each one returns).
    fn compile_case(
        &mut self,
        subject: Option<&crate::ast::Expr>,
        whens: &[WhenClause],
        else_branch: Option<&Stmt>,
        tail: bool,
        line: usize,
    ) -> CompileResult<()> {
        self.begin_scope();
        let slot = match subject {
            Some(subject) => {
                self.compile_expr(subject)?;
                self.add_local(String::new(), false);
                Some((self.locals.len() - 1) as u16)
            }
            None => None,
        };

        let mut end_jumps = Vec::new();
        for when in whens {
            let when_line = when.span.line as usize;
            let mut to_body = Vec::new();
            let mut to_next_when = Vec::new();
            for (i, pattern) in when.patterns.iter().enumerate() {
                match (slot, case_range_bounds(pattern)) {
                    (None, _) => self.compile_expr(pattern)?,
                    (Some(slot), Some((low, high, exclusive))) => {
                        self.emit(Op::GetLocal(slot), when_line);
                        self.compile_expr(low)?;
                        self.compile_expr(high)?;
                        self.emit(Op::CaseInRange(exclusive), when_line);
                    }
                    (Some(slot), None) => {
                        self.emit(Op::GetLocal(slot), when_line);
                        self.compile_expr(pattern)?;
                        self.emit(Op::CaseEq, when_line);
                    }
                }
                if i + 1 == when.patterns.len() {
                    to_next_when.push(self.emit_jump(Op::JumpIfFalse(0), when_line));
                } else {
                    to_body.push(self.emit_jump(Op::JumpIfTrue(0), when_line));
                }
            }
            for jump in to_body {
                self.patch_jump(jump);
            }
            if tail {
                self.compile_tail_stmt(&when.body)?;
            } else {
                self.compile_stmt(&when.body)?;
            }
            end_jumps.push(self.emit_jump(Op::Jump(0), when_line));
            for jump in to_next_when {
                self.patch_jump(jump);
            }
        }
        if let Some(else_stmt) = else_branch {
            if tail {
                self.compile_tail_stmt(else_stmt)?;
            } else {
                self.compile_stmt(else_stmt)?;
            }
        }
        for jump in end_jumps {
            self.patch_jump(jump);
        }
        self.end_scope(line);
        Ok(())
    }

    fn compile_while(
        &mut self,
        condition: &crate::ast::Expr,
        body: &Stmt,
        line: usize,
    ) -> CompileResult<()> {
        let loop_start = self.current_offset();
        // `while` parks no iterator.
        self.begin_loop(loop_start, false);

        let exit_jump = self.compile_condition_jump(condition, false, line)?;

        self.set_continue_target();
        self.compile_stmt(body)?;
        // `next` lands here and falls into the back-edge, re-testing the
        // condition — a `while` has no per-iteration teardown of its own.
        self.patch_continues();
        self.emit_loop(loop_start, line);
        self.patch_jump(exit_jump);

        self.end_loop();
        Ok(())
    }

    fn compile_for(
        &mut self,
        variable: &str,
        index_variable: Option<&str>,
        iterable: &crate::ast::Expr,
        body: &Stmt,
        line: usize,
    ) -> CompileResult<()> {
        // for x in iter { body } or for x, i in iter { body }
        self.begin_scope();

        // Keep the counter private. The iterable can refer to an outer
        // variable with the same name as the per-iteration index.
        let index_slot = index_variable.map(|_| {
            self.emit_constant(Constant::Int(0), line);
            let slot = self.locals.len() as u16;
            self.add_local(String::new(), false);
            slot
        });

        let is_range = self.compile_iterable(iterable, line)?;

        let loop_start = self.current_offset();
        // `GetIter`/`GetIterRange` above parked an iterator for this loop.
        self.begin_loop(loop_start, true);
        let exit_jump = if is_range {
            self.emit_jump(Op::ForIterRange(0), line)
        } else {
            self.emit_jump(Op::ForIter(0), line)
        };

        // Bind the loop variable to the freshly-yielded element value.
        self.add_local(variable.to_string(), false);
        if let (Some(slot), Some(name)) = (index_slot, index_variable) {
            self.emit(Op::GetLocal(slot), line);
            self.add_local(name.to_owned(), false);
        }
        // `next` unwinds to here — both bindings stay, because the
        // end-of-body teardown below is exactly what `next` jumps to.
        self.set_continue_target();

        self.compile_stmt(body)?;

        // `next` lands here: the loop variable is torn down and the index
        // bumped, the same as finishing the body normally.
        self.patch_continues();

        // Closures keep this iteration's bindings even after `next`.
        if index_slot.is_some() {
            self.emit_pop_or_close_top(line);
        }
        self.emit_pop_or_close_top(line);

        // Bump the index counter for the next iteration: idx = idx + 1.
        if let Some(slot) = index_slot {
            self.emit(Op::GetLocal(slot), line);
            self.emit_constant(Constant::Int(1), line);
            self.emit(Op::Add, line);
            self.emit(Op::SetLocal(slot), line);
            self.emit(Op::Pop, line);
        }

        self.emit_loop(loop_start, line);
        self.patch_jump(exit_jump);

        self.end_loop();

        // Pop the private index counter.
        if index_slot.is_some() {
            self.emit_pop_or_close_top(line);
        }

        // Note: no Pop needed for the iterator — GetIter moved it to iter_stack,
        // and ForIter pops it from iter_stack when exhausted.

        self.end_scope(line);
        Ok(())
    }

    /// Park the iterator of a `for` loop or a comprehension on `iter_stack`,
    /// and say whether it is a range, which the loop then steps with
    /// `ForIterRange` instead of `ForIter`.
    ///
    /// A range `a..b`, with or without parentheses around it, compiles to its
    /// two bounds and `GetIterRange`, which counts from one to the other: no
    /// array is built, so there is no allocation and no `SOLI_MAX_RANGE_LEN`
    /// limit on the range (a comprehension still holds its result to it, with
    /// `PopRangeComprehension`). `for i in (0...n)` used to compile `Op::Range` and walk the
    /// array it built, 24 bytes an element. `GetIterRange` records the
    /// range's own line and column, so a bound that is not an integer is
    /// reported at the range, where `Op::Range` and the tree-walker report it.
    pub(super) fn compile_iterable(
        &mut self,
        iterable: &crate::ast::Expr,
        line: usize,
    ) -> CompileResult<bool> {
        let range = iterable.without_parens();
        let bounds = match &range.kind {
            crate::ast::ExprKind::Binary {
                left,
                operator,
                right,
            } => operator
                .range_excludes_end()
                .map(|excludes_end| (left, right, excludes_end)),
            _ => None,
        };
        let Some((left, right, excludes_end)) = bounds else {
            self.compile_expr(iterable)?;
            self.emit(Op::GetIter, line);
            return Ok(false);
        };
        self.compile_expr(left)?;
        self.compile_expr(right)?;
        let outer = std::mem::replace(&mut self.column, range.span.column);
        self.emit(Op::GetIterRange(excludes_end), range.span.line as usize);
        self.column = outer;
        Ok(true)
    }

    /// The evaluated return value occupies the next local slot while an
    /// inlined finally runs. Reserve it just as the rethrow path reserves
    /// the pending exception. BlockBreak has no value and skips this step.
    pub(crate) fn emit_return_finallys(&mut self, line: usize) -> CompileResult<()> {
        if self.try_stack.is_empty() {
            return self.emit_pending_finallys(line);
        }
        self.add_local(String::new(), false);
        let result = self.emit_pending_finallys(line);
        // Only forget the anonymous slot. Op::Return consumes its value.
        self.locals.pop();
        result
    }

    /// Emit every enclosing `finally`, innermost first.
    ///
    /// While emitting block *i*, only the blocks outside it stay pending, so a
    /// `return` inside a `finally` runs the outer ones and not itself.
    pub(crate) fn emit_pending_finallys(&mut self, line: usize) -> CompileResult<()> {
        // A finally can throw before Op::Return truncates the handler stack.
        // Leave each try before running its cleanup, just like break/next.
        self.unwind_trys_to(0, line)?;
        if let Some(slot) = self.defer_slot {
            // Remove the function-wide handler before the first deferred call.
            self.emit(Op::PopHandler, line);
            self.emit_deferred_actions(slot, line);
        }
        Ok(())
    }

    pub(super) fn emit_explicit_return(&mut self, line: usize) -> CompileResult<()> {
        self.emit_leave(super::compiler::Leave::Return, line)
    }

    /// The parser represents a `try`, `if`, `unless` or `case` used as a value
    /// by a synthetic lambda. Keep that clean frame for locals, but store
    /// normal branch values separately so only a source-level `return`, `next`
    /// or `break` unwinds through its caller.
    pub(super) fn compile_statement_value(
        &mut self,
        stmt: &Stmt,
        line: usize,
    ) -> CompileResult<()> {
        let mut body = stmt.clone();
        let keep_next = self.next_is_builtin();
        set_tail_value(&mut body, keep_next, Some(TAIL_VALUE));
        self.wrap_in_lambda(line, |inner| {
            inner.begin_scope();
            inner.emit(Op::Null, line);
            let slot = inner.locals.len() as u16;
            inner.add_local(TAIL_VALUE.into(), false);
            inner.compile_function_body(std::slice::from_ref(&body), None)?;
            inner.emit(Op::GetLocal(slot), line);
            Ok(())
        })
    }

    /// Run `body` and leave what its last statement is worth on the stack.
    /// The stack must hold nothing above the locals.
    pub(super) fn compile_value_in_slot(
        &mut self,
        mut body: Stmt,
        line: usize,
    ) -> CompileResult<()> {
        let keep_next = self.next_is_builtin();
        set_tail_value(&mut body, keep_next, Some(TAIL_VALUE));
        self.begin_scope();
        self.emit(Op::Null, line);
        self.add_local(TAIL_VALUE.into(), false);
        self.compile_stmt(&body)?;
        // The slot stays, as the expression's value: only its name goes.
        self.locals.pop();
        self.end_scope(line);
        self.stack_height = self.locals.len() + 1;
        Ok(())
    }

    /// `try`/`catch` with no `finally` — the original straight-line layout.
    fn compile_try_catch(
        &mut self,
        try_block: &Stmt,
        catch_clauses: &[CatchClause],
        line: usize,
    ) -> CompileResult<()> {
        let try_begin = self.emit(Op::TryBegin(0, 0), line);

        self.try_stack.push(super::compiler::TryFrame {
            locals_base: self.locals.len(),
            handlers: 1,
            finally: None,
        });
        let body = self.compile_stmt(try_block);
        self.try_stack.pop();
        body?;
        self.emit(Op::TryEnd, line);

        let no_exception_jump = self.emit_jump(Op::Jump(0), line);

        let catch_start = self.current_offset();
        let catch_offset = catch_start - try_begin - 1;

        if catch_clauses.is_empty() {
            // No catch clause: discard the exception. Only reachable when
            // there is no `finally` either — with one, `compile_try` routes
            // the exception to the finally pad and rethrows instead.
            self.emit(Op::Pop, line);
        } else {
            let mut end_jumps = Vec::new();
            let mut next_clause_patches: Vec<usize> = Vec::new();

            for (i, clause) in catch_clauses.iter().enumerate() {
                for patch_idx in next_clause_patches.drain(..) {
                    let target = self.current_offset();
                    let jump_offset = self.proto.chunk.jump_operand(target - patch_idx - 1);
                    if let Op::CatchMatch(_, ref mut off) = self.proto.chunk.code[patch_idx] {
                        *off = jump_offset;
                    }
                }

                if let Some(ref type_name) = clause.type_name {
                    let name_idx = self.add_constant(Constant::String(type_name.clone().into()));
                    let catch_match_idx = self.emit(Op::CatchMatch(name_idx, 0), line);
                    next_clause_patches.push(catch_match_idx);
                }

                self.begin_scope();
                // Even a bare catch receives the exception on the stack.
                self.add_local(clause.var_name.clone().unwrap_or_default(), false);
                self.compile_stmt(&clause.body)?;
                self.end_scope(line);

                // Jump past the rest — including, after a typed last clause,
                // the `Rethrow` its no-match path falls into below. Without
                // it a matching last typed clause ran its body and then
                // rethrew the exception it had just handled.
                if i < catch_clauses.len() - 1 || clause.type_name.is_some() {
                    end_jumps.push(self.emit_jump(Op::Jump(0), line));
                }
            }

            if !next_clause_patches.is_empty() {
                for patch_idx in next_clause_patches.drain(..) {
                    let target = self.current_offset();
                    let jump_offset = self.proto.chunk.jump_operand(target - patch_idx - 1);
                    if let Op::CatchMatch(_, ref mut off) = self.proto.chunk.code[patch_idx] {
                        *off = jump_offset;
                    }
                }
                self.emit(Op::Rethrow, line);
            }

            for j in end_jumps {
                self.patch_jump(j);
            }
        }

        let finally_start = self.current_offset();
        let finally_offset = finally_start - try_begin - 1;

        self.patch_jump(no_exception_jump);

        let catch_offset = self.proto.chunk.jump_operand(catch_offset);
        let finally_offset = self.proto.chunk.jump_operand(finally_offset);
        if let Op::TryBegin(ref mut co, ref mut fo) = self.proto.chunk.code[try_begin] {
            *co = catch_offset;
            *fo = finally_offset;
        }

        Ok(())
    }

    /// `try`/`catch`/`finally`.
    ///
    /// There is no runtime support for `finally` — `ExceptionHandler` carries a
    /// `finally_ip` that nothing ever reads — so the block is inlined on every
    /// edge that leaves the `try`. It used to be emitted only after the catch
    /// clauses, which meant it ran *only* when control fell off the end: a
    /// `return` skipped it (dropping the cleanup precisely when an early exit
    /// needed it) and, with no catch clause, the pending exception was popped
    /// and discarded.
    ///
    /// The layout wraps the ordinary try/catch in a second handler:
    ///
    /// ```text
    ///   TryBegin(PAD)          outer: anything the catch clauses do not take
    ///     <try/catch as usual> inner handler is pushed and popped inside here
    ///   PopHandler             normal path: drop the outer handler…
    ///   <finally>              …and run the block
    ///   Jump END
    /// PAD:                     exception in flight, its value on the stack
    ///   <finally>
    ///   Rethrow
    /// END:
    /// ```
    ///
    /// The inner handler is pushed *after* the outer one, so it wins for an
    /// exception raised in the try body; `throw_exception` pops it on the way
    /// to the catch clause, which leaves the outer one live for the duration of
    /// that clause — so a throw from inside `catch` reaches the pad too. The
    /// `return`, `break` and `next` edges unwind each try they leave.
    fn compile_try(
        &mut self,
        try_block: &Stmt,
        catch_clauses: &[CatchClause],
        finally_block: Option<&Stmt>,
        line: usize,
    ) -> CompileResult<()> {
        let Some(finally_body) = finally_block else {
            return self.compile_try_catch(try_block, catch_clauses, line);
        };

        let outer = self.emit(Op::TryBegin(0, 0), line);

        self.try_stack.push(super::compiler::TryFrame {
            locals_base: self.locals.len(),
            handlers: 1,
            finally: Some(finally_body.clone()),
        });
        let inner = if catch_clauses.is_empty() {
            // No catch clause, so no inner handler: an exception must reach the
            // pad, run the block and carry on unwinding. Registering one would
            // hand the exception to `compile_try_catch`'s empty-clause path,
            // which pops and discards it — that is how a throw through a
            // `try`/`finally` used to vanish.
            self.compile_stmt(try_block)
        } else {
            self.compile_try_catch(try_block, catch_clauses, line)
        };
        self.try_stack.pop();
        inner?;

        // Normal path: the outer handler is no longer wanted.
        self.emit(Op::PopHandler, line);
        self.compile_stmt(finally_body)?;
        let end_jump = self.emit_jump(Op::Jump(0), line);

        // Exception path. `throw_exception` truncated the stack to the depth
        // recorded at TryBegin and pushed the value, so it sits exactly where
        // the next local would go — bind it as one, or the finally block's own
        // locals are allocated one slot low.
        let pad = self.current_offset();
        let pad_offset = pad - outer - 1;
        self.begin_scope();
        self.add_local(String::new(), false);
        let exc_slot = (self.locals.len() - 1) as u16;
        self.compile_stmt(finally_body)?;
        self.emit(Op::GetLocal(exc_slot), line);
        self.emit(Op::Rethrow, line);
        // Rethrow always leaves; end_scope's pops are unreachable but keep the
        // compiler's local bookkeeping straight for whatever follows.
        self.end_scope(line);

        self.patch_jump(end_jump);

        let pad_offset = self.proto.chunk.jump_operand(pad_offset);
        if let Op::TryBegin(ref mut co, ref mut fo) = self.proto.chunk.code[outer] {
            *co = pad_offset;
            *fo = pad_offset;
        }

        Ok(())
    }

    fn compile_function_decl(&mut self, decl: &FunctionDecl, line: usize) -> CompileResult<()> {
        let name = decl.name.clone();

        // A top-level function declaration defines a global of that name. Record
        // it before compiling the body so the body (and any nested functions)
        // resolve a bare assignment to this name as the global, not a new local.
        //
        // Not for the declaration a function of the tree-walker is wrapped in
        // to be compiled (`vm_calls::compile_function_proto`, the only
        // top-level statement of a compile with a `def_scope`): that one is
        // never run, and the function is often a method, whose name is no
        // global. Recording it made `lignes = []` in `static def lignes`
        // assign — and so create — a global `lignes`, which every function
        // compiled after it then shared as one variable (#1262). A function
        // that is a global is among the globals the compile was handed.
        if self.scope_depth == 0 && self.def_scope.is_none() {
            self.known_globals.borrow_mut().insert(name.clone());
            self.program_globals.borrow_mut().insert(name.clone());
        }

        // Start compiling the function body
        let _dummy = self.start_function(FunctionType::Function, name.clone(), &decl.params);
        self.widen_return_to_float = super::compiler::widens_int_return(decl.return_type.as_ref());

        self.begin_scope();
        self.emit_param_defaults(&decl.params)?;
        self.compile_function_body(&decl.body, decl.return_type.as_ref())?;
        self.end_scope(line);

        let mut proto = self.finish_function(line);
        proto.set_return_type(decl.return_type.clone());
        proto.decl_span = decl.span;
        if self.scope_depth == 0 {
            proto.kernel = self.kernels.as_ref().and_then(|k| k.for_decl(decl));
        }
        let idx = self.add_constant(Constant::Function(Arc::new(proto)));
        self.emit(Op::Closure(idx), line);

        // Bind the function name
        if self.scope_depth > 0 {
            self.add_local(name, false);
        } else {
            let name_idx = self.add_string_constant(&decl.name);
            self.emit(Op::DefineGlobal(name_idx), line);
        }
        Ok(())
    }

    /// Compile a function body with implicit return support.
    /// If the last statement is an expression, its value is kept on the stack
    /// (not popped) and returned implicitly, matching tree-walking interpreter behavior.
    pub fn compile_function_body(
        &mut self,
        body: &[Stmt],
        return_type: Option<&crate::ast::TypeAnnotation>,
    ) -> CompileResult<()> {
        if body.is_empty() {
            return Ok(());
        }

        // Declare locals introduced by bare assignment (optional-`let`) up front.
        let line = body[0].span.line as usize;
        let handler = if self.hoist_locals(body, line) {
            // These slots outlive all inner scopes and survive unwinding to
            // the handler. Keep an explicit flag because nil can be thrown.
            self.defer_slot = Some(self.locals.len() as u16);
            for op in [Op::Array(0), Op::Null, Op::False] {
                self.emit(op, line);
                self.add_local(String::new(), false);
            }
            Some(self.emit(Op::TryBegin(0, 0), line))
        } else {
            None
        };

        let (last, init) = body.split_last().expect("body is not empty");
        for stmt in init {
            self.compile_stmt(stmt)?;
        }
        // A try expression stores its branch result in TAIL_VALUE. Only
        // explicit returns may leave the enclosing function.
        if self.expr_wrapper
            || self.function_type == FunctionType::Constructor
            || crate::interpreter::value::returns_void(return_type)
        {
            self.compile_stmt(last)?;
        } else {
            self.compile_tail_stmt(last)?;
        }
        if let (Some(handler), Some(slot)) = (handler, self.defer_slot.take()) {
            self.emit(Op::PopHandler, line);
            let normal = self.emit_jump(Op::Jump(0), line);
            self.patch_defer_handler(handler);
            self.save_defer_error(slot, line);
            self.patch_jump(normal);
            self.emit_deferred_actions(slot, line);
        }
        Ok(())
    }

    fn patch_defer_handler(&mut self, handler: usize) {
        let offset = self
            .proto
            .chunk
            .jump_operand(self.current_offset() - handler - 1);
        self.proto.chunk.code[handler] = Op::TryBegin(offset, offset);
    }

    fn save_defer_error(&mut self, slot: u16, line: usize) {
        self.emit(Op::SetLocalPop(slot + 1), line);
        self.emit(Op::True, line);
        self.emit(Op::SetLocalPop(slot + 2), line);
    }

    // Pop before calling, so a failed cleanup is never retried. As with
    // nested finally blocks, the last failure wins and earlier actions still
    // run. Keep the pending return value untouched underneath the loop.
    fn emit_deferred_actions(&mut self, slot: u16, line: usize) {
        let start = self.current_offset();
        let handler = self.emit(Op::TryBegin(0, 0), line);
        self.emit(Op::GetLocal(slot), line);
        self.emit(Op::PopDefer, line);
        let empty = self.emit_jump(Op::JumpIfFalseNoPop(0), line);
        self.emit(Op::Call(0), line);
        self.emit(Op::Pop, line);
        self.emit(Op::PopHandler, line);
        self.emit_loop(start, line);
        self.patch_defer_handler(handler);
        self.save_defer_error(slot, line);
        self.emit_loop(start, line);
        self.patch_jump(empty);
        self.emit(Op::Pop, line);
        self.emit(Op::PopHandler, line);
        self.emit(Op::GetLocal(slot + 2), line);
        let done = self.emit_jump(Op::JumpIfFalse(0), line);
        self.emit(Op::GetLocal(slot + 1), line);
        self.emit(Op::Rethrow, line);
        self.patch_jump(done);
    }

    /// Compile the statement whose value a function returns implicitly.
    ///
    /// The tree-walker's value for a function is its last statement's, and an
    /// `if`/`unless` yields the value of the branch that ran (a block, its own
    /// last statement's). So in tail position an expression returns, and an
    /// `if`/`unless`/block passes tail position into its branches. A branch
    /// that ends in anything else falls through to the caller's implicit
    /// `return null`, as the tree-walker answers null for it.
    ///
    /// Only a trailing plain expression was handled, so
    /// `def signup … if post … redirect("/") end end` returned null on the VM
    /// and the server rendered the form again instead of redirecting.
    pub(crate) fn compile_tail_stmt(&mut self, stmt: &Stmt) -> CompileResult<()> {
        // At the locals baseline, as in `compile_stmt_at`. Without it a body
        // of one expression started at height 0 over the slot of `this` or the
        // callee, and `show([x for x in xs])` took the callee's slot for the
        // comprehension's: every element read as the result array.
        self.resync_stack_height();
        let line = stmt.span.line as usize;
        // The last statement of a function or branch is compiled here, not in
        // `compile_stmt`: it needs its marker too.
        self.last_cover_line = 0;
        self.cover_line(line);
        // A block's statements get their own markers; marking the block too
        // would stop on its first line twice.
        if !matches!(stmt.kind, StmtKind::Block(_)) {
            self.debug_stmt(line);
        }
        match &stmt.kind {
            // `next` ending a body, as the last statement of a block or of a
            // branch there (`if x … else next end` closing a block): the jump
            // it means, as `compile_stmt` compiles it.
            StmtKind::Expression(expr) if next_call(expr).is_some() && self.next_is_builtin() => {
                self.compile_next(next_call(expr).flatten(), line)?;
            }
            StmtKind::Expression(expr) => {
                match self.take_in_place_decl(stmt)? {
                    // Declared in place (see `compile_stmt_at`): the value is
                    // both the new local and what the function returns.
                    Some((name, value)) => {
                        self.compile_expr(value)?;
                        self.declare_in_place(name, false);
                    }
                    None => self.compile_expr(expr)?,
                }
                if self.defer_slot.is_some() {
                    self.emit_return_finallys(line)?;
                }
                self.emit(Op::Return, line);
            }
            StmtKind::Block(stmts) => {
                self.begin_scope();
                if let Some((last, init)) = stmts.split_last() {
                    for s in init {
                        self.compile_stmt(s)?;
                    }
                    self.compile_tail_stmt(last)?;
                }
                self.end_scope(line);
            }
            StmtKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.compile_tail_if(condition, then_branch, else_branch.as_deref(), false, line)?;
            }
            StmtKind::Unless {
                condition,
                then_branch,
                else_branch,
            } => {
                self.compile_tail_if(condition, then_branch, else_branch.as_deref(), true, line)?;
            }
            StmtKind::Case {
                subject,
                whens,
                else_branch,
            } => {
                self.compile_case(subject.as_ref(), whens, else_branch.as_deref(), true, line)?;
            }
            // The try body and each catch clause end in an explicit `return`,
            // which already leaves through the handlers and runs `finally`.
            StmtKind::Try {
                try_block,
                catch_clauses,
                finally_block,
            } => {
                // A `next` ending the body or a clause stays the jump it is
                // (`compile_stmt`); as `return next` it failed to compile.
                let keep_next = self.next_is_builtin();
                let try_block = tail_as_return(try_block, keep_next);
                let catch_clauses: Vec<CatchClause> = catch_clauses
                    .iter()
                    .map(|clause| CatchClause {
                        body: Box::new(tail_as_return(&clause.body, keep_next)),
                        ..clause.clone()
                    })
                    .collect();
                self.compile_try(&try_block, &catch_clauses, finally_block.as_deref(), line)?;
            }
            _ => self.compile_stmt(stmt)?,
        }
        Ok(())
    }

    /// `compile_if_stmt` with both branches in tail position.
    fn compile_tail_if(
        &mut self,
        condition: &crate::ast::Expr,
        then_branch: &Stmt,
        else_branch: Option<&Stmt>,
        invert: bool,
        line: usize,
    ) -> CompileResult<()> {
        let then_jump = self.compile_condition_jump(condition, invert, line)?;
        self.compile_tail_stmt(then_branch)?;
        if let Some(else_stmt) = else_branch {
            let else_jump = self.emit_jump(Op::Jump(0), line);
            self.patch_jump(then_jump);
            self.compile_tail_stmt(else_stmt)?;
            self.patch_jump(else_jump);
        } else {
            self.patch_jump(then_jump);
        }
        Ok(())
    }

    fn compile_import(&mut self, decl: &ImportDecl, line: usize) -> CompileResult<()> {
        let idx = self.add_string_constant(&decl.path);
        self.emit(Op::Import(idx), line);
        Ok(())
    }
}

/// The bounds of a range written after `when` (`1..5`, `"a"..."m"`, in
/// parentheses or not), and whether it leaves its end out.
fn case_range_bounds(
    pattern: &crate::ast::Expr,
) -> Option<(&crate::ast::Expr, &crate::ast::Expr, bool)> {
    use crate::ast::expr::{BinaryOp, ExprKind};
    match &pattern.kind {
        ExprKind::Grouping(inner) => case_range_bounds(inner),
        ExprKind::Binary {
            left,
            operator: BinaryOp::Range,
            right,
        } => Some((left, right, false)),
        ExprKind::Binary {
            left,
            operator: BinaryOp::RangeExclusive,
            right,
        } => Some((left, right, true)),
        _ => None,
    }
}

/// `stmt` with the statement whose value it yields turned into a `return` of
/// that value: an expression in tail position, through blocks, `if`/`unless`
/// branches and nested `try`s — the shape `compile_tail_stmt` gives them.
/// `stmt` with its tail expressions returned. With `keep_next` (the builtin
/// `next` is not shadowed), a tail `next` stays a statement.
fn tail_as_return(stmt: &Stmt, keep_next: bool) -> Stmt {
    let mut stmt = stmt.clone();
    set_tail_value(&mut stmt, keep_next, None);
    stmt
}

/// What a `next` gives the iterator: nothing for a bare one.
type NextValue<'a> = Option<&'a crate::ast::Expr>;

/// A `next`, read or called with one value at most, and that value: what
/// `Compiler::builtin_next` checks, without the scope.
fn next_call(expr: &crate::ast::Expr) -> Option<NextValue<'_>> {
    use crate::ast::expr::{Argument, ExprKind};
    let (callee, value) = match &expr.kind {
        ExprKind::Grouping(inner) => return next_call(inner),
        ExprKind::Variable(_) => (expr, None),
        ExprKind::Call { callee, arguments } => match arguments.as_slice() {
            [] => (&**callee, None),
            [Argument::Positional(value)] => (&**callee, Some(value)),
            _ => return None,
        },
        _ => return None,
    };
    matches!(&callee.kind, ExprKind::Variable(name) if name == "next").then_some(value)
}

/// The slot a `try` or a block used as a value keeps its result in. No source
/// name can hold a NUL.
const TAIL_VALUE: &str = "\0tail_value";

fn set_tail_value(stmt: &mut Stmt, keep_next: bool, result: Option<&str>) {
    use crate::ast::{Expr, ExprKind};
    match &mut stmt.kind {
        StmtKind::Expression(expr) if keep_next && next_call(expr).is_some() => {}
        StmtKind::Expression(expr) => {
            if let Some(name) = result {
                expr.kind = ExprKind::Assign {
                    target: Box::new(Expr::new(ExprKind::Variable(name.into()), expr.span)),
                    value: Box::new(expr.clone()),
                };
            } else {
                stmt.kind = StmtKind::Return(Some(expr.clone()));
            }
        }
        StmtKind::Block(stmts) => {
            if let Some(last) = stmts.last_mut() {
                set_tail_value(last, keep_next, result);
            }
        }
        StmtKind::If {
            then_branch,
            else_branch,
            ..
        }
        | StmtKind::Unless {
            then_branch,
            else_branch,
            ..
        } => {
            set_tail_value(then_branch, keep_next, result);
            if let Some(other) = else_branch {
                set_tail_value(other, keep_next, result);
            }
        }
        StmtKind::Case {
            whens, else_branch, ..
        } => {
            for when in whens {
                set_tail_value(&mut when.body, keep_next, result);
            }
            if let Some(other) = else_branch {
                set_tail_value(other, keep_next, result);
            }
        }
        StmtKind::Try {
            try_block,
            catch_clauses,
            ..
        } => {
            set_tail_value(try_block, keep_next, result);
            for clause in catch_clauses {
                set_tail_value(&mut clause.body, keep_next, result);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod range_iteration_tests {
    //! A `for` loop or a comprehension over a range counts through it with
    //! `GetIterRange`/`ForIterRange`, with or without parentheses around the
    //! range. Only a range used as a value builds its array (`Op::Range`).
    use std::sync::Arc;

    use crate::vm::chunk::{Constant, FunctionProto};
    use crate::vm::compiler::Compiler;
    use crate::vm::opcode::Op;

    /// The compiled `def f(n) <body> end`.
    fn proto_of(body: &str) -> Arc<FunctionProto> {
        let source = format!("def f(n)\n  {body}\nend\n");
        let tokens = crate::lexer::Scanner::new(&source)
            .scan_tokens()
            .expect("lex");
        let program = crate::parser::Parser::new(tokens).parse().expect("parse");
        let module = Compiler::compile(&program).expect("compile");
        module
            .main
            .chunk
            .constants
            .iter()
            .find_map(|constant| match constant {
                Constant::Function(inner) if inner.name == "f" => Some(inner.clone()),
                _ => None,
            })
            .expect("the proto of f")
    }

    /// Every op of `proto` and of the functions compiled inside it: a
    /// comprehension in the middle of an expression is compiled as a lambda.
    fn all_ops(proto: &FunctionProto) -> Vec<Op> {
        let mut ops = proto.chunk.code.clone();
        for constant in &proto.chunk.constants {
            if let Constant::Function(inner) = constant {
                ops.extend(all_ops(inner));
            }
        }
        ops
    }

    fn count(ops: &[Op], wanted: impl Fn(&Op) -> bool) -> usize {
        ops.iter().filter(|op| wanted(op)).count()
    }

    #[test]
    fn a_range_in_parentheses_is_counted_not_built() {
        for body in [
            "total = 0\n  for i in (0...n)\n    total += i\n  end\n  total",
            "total = 0\n  for i in ((1...n + 1))\n    total += i\n  end\n  total",
            "total = 0\n  for i, k in (0...n)\n    total += i * k\n  end\n  total",
            "[i * 2 for i in (0...n)]",
            "[i for i in (0...n) if i > 1]",
            "squares = {(i): i * i for i in (0...n)}\n  squares",
            "[[i for i in (0...n)], n]",
            // The bare forms already were.
            "total = 0\n  for i in 0...n\n    total += i\n  end\n  total",
            "total = 0\n  for i in 0..n\n    total += i\n  end\n  total",
            "[i * 2 for i in (1..n)]",
            "[i * 2 for i in 0...n]",
            "squares = {(i): i * i for i in 0...n}\n  squares",
        ] {
            let ops = all_ops(&proto_of(body));
            assert_eq!(
                count(&ops, |op| matches!(op, Op::GetIterRange(_))),
                1,
                "{body}: {ops:?}"
            );
            assert_eq!(
                count(&ops, |op| matches!(op, Op::ForIterRange(_))),
                1,
                "{body}: {ops:?}"
            );
            assert_eq!(
                count(&ops, |op| matches!(
                    op,
                    Op::Range(_) | Op::GetIter | Op::ForIter(_)
                )),
                0,
                "{body} builds the range or iterates an array: {ops:?}"
            );
        }
    }

    #[test]
    fn a_range_used_as_a_value_is_still_built() {
        for body in [
            "numbers = (0...n)\n  numbers",
            "(0...n).map { |i| i * 2 }",
            "(0..n).map { |i| i * 2 }",
            "for i in (0...n).reverse()\n    print(i)\n  end",
            "[i for i in (0...n) + [n]]",
        ] {
            let ops = all_ops(&proto_of(body));
            assert_eq!(
                count(&ops, |op| matches!(op, Op::Range(_))),
                1,
                "{body}: {ops:?}"
            );
            assert_eq!(
                count(&ops, |op| matches!(
                    op,
                    Op::GetIterRange(_) | Op::ForIterRange(_)
                )),
                0,
                "{body}: {ops:?}"
            );
        }
    }
}
