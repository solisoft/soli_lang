//! Class declaration compilation.

use std::sync::Arc;

use crate::ast::stmt::{ClassDecl, ConstructorDecl, FieldDecl, MethodDecl};

use super::chunk::Constant;
use super::compiler::{CompileResult, Compiler, FunctionType};
use super::opcode::Op;

/// The native a class-body `get` / `post` / `put` / `patch` / `delete`
/// compiles to: `__soli_action_route(class, "POST", "/path")`.
pub(crate) const ACTION_ROUTE_NATIVE: &str = "__soli_action_route";

/// A static field whose value is computed as the class is defined, and may
/// read one of its constants.
fn computes_a_static(field: &FieldDecl) -> bool {
    field.is_static
        && field.initializer.as_ref().is_some_and(|init| {
            !crate::interpreter::executor::access::member::is_literal_default(init)
        })
}

impl Compiler {
    /// Compile a class declaration.
    pub fn compile_class_decl(&mut self, decl: &ClassDecl, line: usize) -> CompileResult<()> {
        // A nested class is its parent's member (`Billing::Invoice`): no
        // global, no local; it is stored on the parent below it on the stack.
        let nested = std::mem::take(&mut self.compiling_nested_class);
        let top_level = self.scope_depth == 0 && !nested;
        let qualified = match (nested, self.class_namespace.last()) {
            (true, Some(outer)) => format!("{outer}::{}", decl.name),
            _ => decl.name.clone(),
        };
        // A top-level class declaration defines a global of that name.
        if top_level {
            self.known_globals.borrow_mut().insert(decl.name.clone());
        }
        let name_idx = self.add_string_constant(&qualified);

        // Create the class or module
        if decl.is_module {
            self.emit(Op::Module(name_idx), line);
        } else {
            self.emit(Op::Class(name_idx), line);
        }

        // Handle superclass
        if let Some(ref superclass_name) = decl.superclass {
            self.compile_module_ref(superclass_name, line)?;
            self.emit(Op::Inherit, line);
            // A model's callbacks and validations, declared by its body and
            // its mixins' `included` blocks, replace the class's when the body
            // has run (`EndModelBody`), as on the tree-walker: running it again
            // (another worker, a reload) does not add them twice.
            self.emit(Op::BeginModelBody, line);
        }

        // A class declared in a function is a local of it, bound before its
        // body is compiled: its own methods name it (`Vec.new` in a static).
        if !nested && !top_level {
            self.add_local(decl.name.clone(), false);
        }

        // Bind the class to its global name *before* compiling static field
        // initializers / static blocks / class statements. The tree-walker
        // registers the class first too (`execute_class`), and an enum's
        // unit-variant static consts reference the class by name during init
        // (`static const Active = __enum_construct(Status, "Active", {})`).
        // Method/field attachments below remain visible through the global
        // because `Class` uses interior mutability.
        if top_level {
            let gname = self.add_string_constant(&decl.name);
            self.emit(Op::Dup, line);
            self.emit(Op::DefineGlobal(gname), line);
        }
        // A nested one is its parent's member as early, for the same reason:
        // `[parent, nested]` → SetProperty → `[nested]`.
        if nested {
            let member = self.add_string_constant(&decl.name);
            self.emit(Op::SetProperty(member), line);
        }

        // Its methods read names in its namespace (`Billing::PayInvoice`
        // reads `Invoice` as `Billing::Invoice`) — when it has one.
        let prev_namespace = self.proto.namespace.clone();
        if qualified.contains("::")
            || !decl.nested_classes.is_empty()
            || !decl.nested_interfaces.is_empty()
            || crate::interpreter::domain::has_private_statics(decl)
        {
            self.proto.namespace = Some(std::sync::Arc::from(qualified.as_str()));
        }

        // Store class context for this/super resolution
        let prev_class_ctx = self.class_context.take();
        self.class_context = Some(super::compiler::ClassContext {
            has_superclass: decl.superclass.is_some(),
        });

        // Declare the fields. An instance field's literal default (or nil) is
        // kept by `Op::Field`; the others are evaluated for each new
        // instance by one method (see `FIELD_DEFAULTS_METHOD`).
        //
        // `static LIST = KINDS` reads the class's own constant, declared
        // above it: from the class being built, on top of the stack.
        let consts: std::collections::HashSet<String> = decl
            .fields
            .iter()
            .filter(|field| field.is_const)
            .map(|field| field.name.clone())
            .collect();
        let reads_consts = !consts.is_empty() && decl.fields.iter().any(computes_a_static);
        self.compile_class_body(consts.clone(), reads_consts, line, |compiler| {
            for field in &decl.fields {
                compiler.compile_field(field, line)?;
            }
            Ok(())
        })?;
        let computed: Vec<(String, crate::ast::Expr)> = decl
            .fields
            .iter()
            .filter(|field| !field.is_static)
            .filter_map(|field| {
                let init = field.initializer.as_ref()?;
                (!crate::interpreter::executor::access::member::is_literal_default(init))
                    .then(|| (field.name.clone(), init.clone()))
            })
            .collect();
        if !computed.is_empty() {
            self.compile_field_defaults(&computed, line)?;
        }

        // Compile methods
        for method in &decl.methods {
            self.compile_method(method, line)?;
        }
        for method in &decl.concern_class_methods {
            self.compile_method(method, line)?;
        }
        self.compile_invariants(decl, &qualified, line)?;

        if decl.is_module
            && (!decl.included_hooks.is_empty()
                || !decl.extended_hooks.is_empty()
                || !decl.concern_class_methods.is_empty())
        {
            crate::interpreter::mixin_registry::register(
                decl.name.clone(),
                crate::interpreter::mixin_registry::ModuleHookRecord {
                    concern_method_names: decl
                        .concern_class_methods
                        .iter()
                        .map(|m| m.name.clone())
                        .collect(),
                },
            );
        }

        // Resolve the module the same way any other name read does. Hardcoding
        // `GetGlobal` only worked for a top-level `module`: one declared inside a
        // function is a local (or an upvalue), so `include Inner` there failed with
        // "Undefined variable 'Inner'" under `--vm` while the tree-walker resolved
        // it through its scope chain.
        for module_name in &decl.includes {
            self.compile_module_ref(module_name, line)?;
            self.emit(Op::Include, line);
        }
        // After `Op::Inherit`, which rebuilds the class: recorded on the one
        // that stays.
        for interface in &decl.interfaces {
            let idx = self.add_string_constant(interface);
            self.emit(Op::Implements(idx), line);
        }
        if decl.is_abstract {
            self.emit(Op::Abstract, line);
        }
        if decl.is_interface {
            self.emit(Op::Interface, line);
        }
        for module_name in &decl.extends {
            self.compile_module_ref(module_name, line)?;
            self.emit(Op::Extend, line);
        }

        // Compile the constructor: its body only. The fields are set before
        // any constructor runs (`Vm::init_fields`), so a `super(...)` into a
        // parent's never sets them again, and a class without `new` has none.
        if let Some(ref ctor) = decl.constructor {
            self.compile_constructor(ctor, line)?;
        }

        // A module's `included do … end` / `extended do … end` bodies: each a
        // function whose `this` is the class that includes (or extends) the
        // module, its statements compiled as that class's own body is.
        for (hooks, included) in [(&decl.included_hooks, true), (&decl.extended_hooks, false)] {
            for body in hooks.iter() {
                let name = if included { "included" } else { "extended" };
                let _dummy = self.start_function(FunctionType::Function, name.to_string(), &[]);
                self.begin_scope();
                self.hoist_locals(body, line);
                self.emit(Op::ThisOutsideClass, line);
                self.compile_class_statements(body, true)?;
                self.emit(Op::Pop, line);
                self.end_scope(line);
                let mut proto = self.finish_function(line);
                // Where it is written: the same file loaded again replaces
                // it on the module rather than adding it twice.
                if let Some(first) = body.first() {
                    proto.decl_span = first.span;
                }
                let fn_idx = self.add_constant(Constant::Function(Arc::new(proto)));
                self.emit(Op::Closure(fn_idx), line);
                self.emit(Op::AddMixinHook(included), line);
            }
        }

        // The static block: a function run with the class as `this`, as a
        // static method is (its statements used to be compiled inline, where
        // `this` at the top of a file was no class: "'this' outside of class").
        if let Some(ref static_block) = decl.static_block {
            let _dummy = self.start_function(FunctionType::Function, "static".to_string(), &[]);
            self.name_class_receiver();
            self.begin_scope();
            self.hoist_locals(static_block, line);
            for stmt in static_block {
                self.compile_stmt(stmt)?;
            }
            self.end_scope(line);
            let proto = self.finish_function(line);
            let fn_idx = self.add_constant(Constant::Function(Arc::new(proto)));
            self.emit(Op::Closure(fn_idx), line);
            self.emit(Op::RunStaticBlock, line);
        }

        // Class-level DSL calls (`belongs_to`, `validates`, `column`,
        // `enum_field`, `translate`, `state_machine`…). The class sits on top
        // of the stack throughout.
        let reads_consts = !consts.is_empty() && !decl.class_statements.is_empty();
        self.compile_class_body(consts, reads_consts, line, |compiler| {
            compiler.compile_class_statements(&decl.class_statements, decl.superclass.is_some())
        })?;

        if decl.is_struct {
            // Like model attributes, pass the field metadata through a reserved
            // static field. Decode it once when the VM defines the class.
            for field in &decl.fields {
                let ty = field.type_annotation.as_ref();
                for (pattern, span) in ty.map(crate::parser::patterns).unwrap_or_default() {
                    crate::regex_cache::get_safe_regex(pattern).map_err(|e| {
                        let at = format!("{}.{}", decl.name, field.name);
                        crate::error::CompileError::new(format!("{at}: {e}"), span)
                    })?;
                }
            }
            let fields: Vec<_> = decl
                .fields
                .iter()
                .filter_map(|f| Some((&f.name, f.type_annotation.as_ref()?)))
                .collect();
            let raw = serde_json::to_string(&fields)
                .map_err(|e| crate::error::CompileError::new(e.to_string(), decl.span))?;
            self.emit_constant(Constant::String(raw.into()), line);
            let key = self.add_string_constant(super::vm_domain::CONTRACT_FIELD);
            self.emit(Op::StaticField(key), line);
        } else {
            self.compile_attribute_types(decl, line)?;
        }
        if decl.superclass.is_some() {
            self.emit(Op::EndModelBody, line);
        }

        // Compile nested classes: each stores itself on the parent below it
        // and stays on the stack, where it is dropped.
        for nested in decl.nested_declarations().iter() {
            self.emit(Op::Dup, line); // parent class on stack
            self.compiling_nested_class = true;
            self.class_namespace.push(qualified.clone());
            let compiled = self.compile_class_decl(nested, line);
            self.class_namespace.pop();
            compiled?;
            self.emit(Op::Pop, line);
            // `private class`: recorded on the parent, now back on top.
            if nested.is_private {
                let nested_name_idx = self.add_string_constant(&nested.name);
                self.emit(Op::MarkPrivate(nested_name_idx), line);
            }
        }

        // Restore class context
        self.class_context = prev_class_ctx;
        self.proto.namespace = prev_namespace;

        // Bind the class name. Top-level classes were bound to their global
        // early (above); just discard the working copy left on the stack. A
        // nested class's copy is dropped by its parent.
        if top_level {
            self.emit(Op::Pop, line);
        }

        Ok(())
    }

    /// The typed fields a model casts (`views: Int`), as `{name: type}` in an
    /// entry `Op::StaticField` gives the model registry instead of storing.
    /// Emitted last, so no rebuild of the class registers it anew afterwards.
    fn compile_attribute_types(&mut self, decl: &ClassDecl, line: usize) -> CompileResult<()> {
        use crate::ast::{Expr, ExprKind};
        use crate::interpreter::builtins::model::attributes::{
            AttributeType, ATTRIBUTE_TYPES_FIELD,
        };
        if decl.superclass.is_none() {
            return Ok(());
        }
        let text = |s: &str| Expr::new(ExprKind::StringLiteral(s.to_string()), decl.span);
        let pairs: Vec<(Expr, Expr)> = decl
            .fields
            .iter()
            .filter(|f| !f.is_static)
            .filter_map(|f| {
                let ty = AttributeType::of_annotation(f.type_annotation.as_ref()?)?;
                Some((text(&f.name), text(ty.name())))
            })
            .collect();
        if pairs.is_empty() {
            return Ok(());
        }
        self.compile_expr(&Expr::new(ExprKind::Hash(pairs), decl.span))?;
        let name_idx = self.add_string_constant(ATTRIBUTE_TYPES_FIELD);
        self.emit(Op::StaticField(name_idx), line);
        Ok(())
    }

    /// Each `invariant(...) { … }` becomes a private method named after the
    /// class, and their messages the static field `__invariants__` — the same
    /// shape the tree-walker builds (see `interpreter::domain`).
    fn compile_invariants(
        &mut self,
        decl: &ClassDecl,
        qualified: &str,
        line: usize,
    ) -> CompileResult<()> {
        if decl.invariants.is_empty() {
            return Ok(());
        }
        use crate::ast::{Expr, ExprKind};
        let mut rows = Vec::with_capacity(decl.invariants.len());
        for (i, invariant) in decl.invariants.iter().enumerate() {
            let method = MethodDecl {
                type_params: Vec::new(),
                visibility: crate::ast::stmt::Visibility::Private,
                is_static: false,
                name: crate::interpreter::domain::invariant_method_name(qualified, i),
                params: Vec::new(),
                return_type: None,
                body: invariant.body.clone(),
                span: invariant.span,
            };
            self.compile_method(&method, line)?;
            let field = match &invariant.field {
                Some(f) => ExprKind::StringLiteral(f.clone()),
                None => ExprKind::Null,
            };
            rows.push(Expr::new(
                ExprKind::Array(vec![
                    Expr::new(
                        ExprKind::StringLiteral(invariant.message.clone()),
                        invariant.span,
                    ),
                    Expr::new(field, invariant.span),
                ]),
                invariant.span,
            ));
        }
        self.compile_expr(&Expr::new(ExprKind::Array(rows), decl.span))?;
        let name_idx = self.add_string_constant(crate::interpreter::domain::INVARIANTS_FIELD);
        self.emit(Op::StaticField(name_idx), line);
        Ok(())
    }

    /// Compile code of a class's body, the class on top of the stack. With
    /// `reads_consts`, a bare name of `consts` there is the class's constant.
    fn compile_class_body(
        &mut self,
        consts: std::collections::HashSet<String>,
        reads_consts: bool,
        line: usize,
        body: impl FnOnce(&mut Self) -> CompileResult<()>,
    ) -> CompileResult<()> {
        if reads_consts {
            self.emit(Op::EnterClassBody, line);
        }
        let outer = std::mem::replace(&mut self.class_body_consts, reads_consts.then_some(consts));
        let compiled = body(self);
        self.class_body_consts = outer;
        compiled?;
        if reads_consts {
            self.emit(Op::LeaveClassBody, line);
        }
        Ok(())
    }

    fn compile_field(&mut self, field: &FieldDecl, line: usize) -> CompileResult<()> {
        let name_idx = self.add_string_constant(&field.name);

        // A static field holds its value. An instance field's `Op::Field`
        // keeps the value each new instance starts with: its literal default
        // or nil. A default that is not a literal must not run here, at class
        // definition: it runs once per instance, as on the tree-walker.
        let start = match &field.initializer {
            Some(init)
                if field.is_static
                    || crate::interpreter::executor::access::member::is_literal_default(init) =>
            {
                Some(init)
            }
            _ => None,
        };
        match start {
            Some(init) => self.compile_expr(init)?,
            None => {
                self.emit(Op::Null, line);
            }
        }

        match (field.is_static, field.is_const) {
            (true, true) => self.emit(Op::StaticConstField(name_idx), line),
            (true, false) => self.emit(Op::StaticField(name_idx), line),
            (false, true) => self.emit(Op::ConstField(name_idx), line),
            (false, false) => self.emit(Op::Field(name_idx), line),
        };
        if crate::interpreter::domain::is_private_static(field) {
            let key = crate::interpreter::domain::private_static_key(&field.name);
            let key = self.add_string_constant(&key);
            self.emit(Op::MarkPrivate(key), line);
        }
        if !field.is_static {
            match field.visibility {
                crate::ast::stmt::Visibility::Private => {
                    self.emit(Op::MarkPrivate(name_idx), line);
                }
                crate::ast::stmt::Visibility::Protected => {
                    self.emit(Op::MarkProtected(name_idx), line);
                }
                crate::ast::stmt::Visibility::Public => {}
            }
        }
        Ok(())
    }

    /// Push the module named by an `include` / `extend` onto the stack, resolved
    /// through the full scope chain (local, upvalue, then global).
    fn compile_module_ref(&mut self, module_name: &str, line: usize) -> CompileResult<()> {
        match self.resolve_variable(module_name) {
            super::compiler::VariableAccess::Local(slot) => {
                self.emit(Op::GetLocal(slot), line);
            }
            super::compiler::VariableAccess::Upvalue(idx) => {
                self.emit(Op::GetUpvalue(idx), line);
            }
            super::compiler::VariableAccess::Global(_) => {
                let idx = self.add_string_constant(module_name);
                self.emit(Op::GetGlobal(idx), line);
            }
        }
        Ok(())
    }

    fn compile_method(&mut self, method: &MethodDecl, line: usize) -> CompileResult<()> {
        let func_type = if method.is_static {
            FunctionType::Function
        } else {
            FunctionType::Method
        };

        let _dummy = self.start_function(func_type, method.name.clone(), &method.params);
        self.widen_return_to_float =
            super::compiler::widens_int_return(method.return_type.as_ref());
        if method.is_static {
            self.name_class_receiver();
        }

        self.begin_scope();
        self.emit_param_defaults(&method.params)?;
        self.compile_function_body(&method.body, method.return_type.as_ref())?;
        self.end_scope(line);

        let mut proto = self.finish_function(line);
        proto.set_return_type(method.return_type.clone());
        proto.decl_span = method.span;
        proto.kernel = self.kernels.as_ref().and_then(|k| k.for_method(method));
        let fn_idx = self.add_constant(Constant::Function(Arc::new(proto)));
        self.emit(Op::Closure(fn_idx), line);

        let name_idx = self.add_string_constant(&method.name);
        if method.is_static {
            self.emit(Op::StaticMethod(name_idx), line);
        } else {
            self.emit(Op::Method(name_idx), line);
            match method.visibility {
                crate::ast::stmt::Visibility::Private => {
                    self.emit(Op::MarkPrivate(name_idx), line);
                }
                crate::ast::stmt::Visibility::Protected => {
                    self.emit(Op::MarkProtected(name_idx), line);
                }
                crate::ast::stmt::Visibility::Public => {}
            }
        }
        Ok(())
    }

    fn compile_constructor(&mut self, ctor: &ConstructorDecl, line: usize) -> CompileResult<()> {
        let _dummy =
            self.start_function(FunctionType::Constructor, "init".to_string(), &ctor.params);

        self.begin_scope();
        self.emit_param_defaults(&ctor.params)?;
        self.compile_function_body(&ctor.body, None)?;
        self.end_scope(line);

        // Constructor always returns `this`
        let proto = self.finish_constructor(line);
        let fn_idx = self.add_constant(Constant::Function(Arc::new(proto)));
        self.emit(Op::Closure(fn_idx), line);

        // Registered apart from the methods (`Class::vm_init`): a user
        // method named `init` is not the constructor.
        let name_idx = self.add_string_constant(crate::interpreter::value::VM_CONSTRUCTOR);
        self.emit(Op::Method(name_idx), line);
        Ok(())
    }

    /// The class's field defaults that are not literals, as one method
    /// registered under [`FIELD_DEFAULTS_METHOD`]: run on a new instance as
    /// the class, it stores each value in its field, in declaration order,
    /// and returns nil. `op_add_method` keeps it in the class's `FieldInit`,
    /// never among its methods.
    ///
    /// [`FIELD_DEFAULTS_METHOD`]: crate::interpreter::value::FIELD_DEFAULTS_METHOD
    fn compile_field_defaults(
        &mut self,
        defaults: &[(String, crate::ast::Expr)],
        line: usize,
    ) -> CompileResult<()> {
        let _dummy = self.start_function(
            FunctionType::Method,
            crate::interpreter::value::FIELD_DEFAULTS_METHOD.to_string(),
            &[],
        );
        self.emit_field_defaults(defaults, line)?;
        let proto = self.finish_function(line);
        let fn_idx = self.add_constant(Constant::Function(Arc::new(proto)));
        self.emit(Op::Closure(fn_idx), line);
        let name_idx = self.add_string_constant(crate::interpreter::value::FIELD_DEFAULTS_METHOD);
        self.emit(Op::Method(name_idx), line);
        Ok(())
    }

    /// The body of the field-defaults method: `this.<name> = <default>` for
    /// each, as raw writes (`Op::InitProperty`) — a `const`, `private` or
    /// frozen field takes its default, as on the tree-walker. Nothing is
    /// collected: no hash per instance.
    pub(super) fn emit_field_defaults(
        &mut self,
        defaults: &[(String, crate::ast::Expr)],
        line: usize,
    ) -> CompileResult<()> {
        self.begin_scope();
        for (name, init) in defaults {
            self.emit(Op::GetLocal(0), line);
            self.compile_expr(init)?;
            let name_idx = self.add_string_constant(name);
            self.emit(Op::InitProperty(name_idx), line);
            self.emit(Op::Pop, line);
        }
        self.end_scope(line);
        Ok(())
    }

    /// Compile class-body DSL calls (`validates`, `belongs_to`, `has_many`,
    /// `column`, `enum_field`, `translate`, `state_machine`…).
    ///
    /// Expects the class value on top of the stack and leaves it there.
    fn compile_class_statements(
        &mut self,
        stmts: &[crate::ast::Stmt],
        has_superclass: bool,
    ) -> CompileResult<()> {
        use crate::ast::expr::{Argument, ExprKind};
        use crate::ast::stmt::StmtKind;

        for stmt in stmts {
            let line = stmt.span.line as usize;
            if let StmtKind::Expression(expr) = &stmt.kind {
                if let ExprKind::Call { callee, arguments } = &expr.kind {
                    if let ExprKind::Variable(fname) = &callee.kind {
                        if has_superclass && (fname == "translate" || fname == "translates") {
                            let all_positional = arguments
                                .iter()
                                .all(|a| matches!(a, Argument::Positional(_)));
                            if all_positional && arguments.len() <= u8::MAX as usize {
                                for arg in arguments {
                                    if let Argument::Positional(e) = arg {
                                        self.compile_expr(e)?;
                                    }
                                }
                                self.emit(Op::ClassTranslate(arguments.len() as u8), line);
                                continue;
                            }
                        }
                        if fname == "state_machine" {
                            let block = arguments.iter().find_map(|a| match a {
                                Argument::Block(e) => Some(e),
                                Argument::Positional(e)
                                    if matches!(e.kind, ExprKind::Lambda { .. }) =>
                                {
                                    Some(e)
                                }
                                _ => None,
                            });
                            let field = arguments.iter().find_map(|a| match a {
                                Argument::Positional(e)
                                    if !matches!(e.kind, ExprKind::Lambda { .. }) =>
                                {
                                    Some(e)
                                }
                                _ => None,
                            });
                            if let (Some(field_expr), Some(block_expr)) = (field, block) {
                                self.compile_expr(field_expr)?;
                                self.compile_expr(block_expr)?;
                                self.emit(Op::StateMachine, line);
                                continue;
                            }
                        }
                    }

                    // `post "/invoices/:id/pay"` in an `Action`: the route is
                    // read from the file by the loader; at run time it only
                    // checks the class is an `Action` (#1298). Not the routes
                    // DSL's global `post`.
                    let routed;
                    let (callee, arguments) = match &callee.kind {
                        ExprKind::Variable(fname)
                            if ["get", "post", "put", "patch", "delete"]
                                .contains(&fname.as_str()) =>
                        {
                            let mut with_verb = vec![Argument::Positional(crate::ast::Expr::new(
                                ExprKind::StringLiteral(fname.to_uppercase()),
                                callee.span,
                            ))];
                            with_verb.extend(arguments.iter().cloned());
                            routed = (
                                crate::ast::Expr::new(
                                    ExprKind::Variable(ACTION_ROUTE_NATIVE.to_string()),
                                    callee.span,
                                ),
                                with_verb,
                            );
                            (&routed.0, routed.1.as_slice())
                        }
                        _ => (callee.as_ref(), arguments.as_slice()),
                    };

                    // Generic class-level DSL call: evaluate callee, duplicate
                    // the class underneath as arg 0, evaluate positional args,
                    // pack any named args into a trailing hash, call, pop result.
                    self.compile_expr(callee)?;
                    self.emit(Op::DupSecond, line);
                    let mut argc: usize = 1;
                    let mut named_args = Vec::new();
                    for arg in arguments {
                        match arg {
                            Argument::Positional(e) => {
                                self.compile_expr(e)?;
                                argc += 1;
                            }
                            Argument::Named(named) => {
                                named_args.push(named);
                            }
                            Argument::Block(e) => {
                                self.compile_expr(e)?;
                                argc += 1;
                            }
                        }
                    }
                    if !named_args.is_empty() {
                        for named in &named_args {
                            self.emit_constant(Constant::String(named.name.clone().into()), line);
                            self.compile_expr(&named.value)?;
                        }
                        let named = self.count_operand(named_args.len(), line)?;
                        self.emit(Op::Hash(named), line);
                        argc += 1;
                    }
                    let argc = self.argc_operand(argc, line)?;
                    self.emit(Op::Call(argc), line);
                    self.emit(Op::Pop, line);
                    continue;
                }
            }
            self.compile_stmt(stmt)?;
        }
        Ok(())
    }

    /// Finish compiling a constructor — returns `this` instead of null.
    fn finish_constructor(&mut self, line: usize) -> super::chunk::FunctionProto {
        // Return this (slot 0) instead of implicit null
        self.emit(Op::GetLocal(0), line);
        self.emit(Op::Return, line);

        let mut proto = std::mem::replace(
            &mut self.proto,
            super::chunk::FunctionProto::new(String::new()),
        );
        proto.upvalue_descriptors = std::mem::take(&mut self.upvalues);
        proto.is_method = true;

        if let Some(enclosing) = self.enclosing.take() {
            *self = *enclosing;
        }

        proto
    }
}
