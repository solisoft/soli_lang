//! Type checker for Solilang.

mod declarations;
mod expressions;
mod statements;
mod zeus;

pub use zeus::zeus_class_of;

use crate::ast::*;
use crate::environment::TypeEnvironment;
use crate::error::TypeError;
use crate::layered::Layered;
use crate::span::Span;
use crate::type_repr::{ClassType, Type};

pub(crate) type TypeResult<T> = Result<T, TypeError>;

/// The fewest and most arguments a `def` takes, the signature it was declared
/// with, and where, when that is in the file being checked.
pub(crate) type Arity = (usize, usize, Type, Option<Span>);

#[derive(Clone)]
pub(crate) struct ParamSlot {
    name: String,
    required: bool,
    block: bool,
}

impl From<&Parameter> for ParamSlot {
    fn from(p: &Parameter) -> Self {
        Self {
            name: p.name.clone(),
            required: !p.is_block_param && p.default_value.is_none(),
            block: p.is_block_param,
        }
    }
}

/// The type checker verifies type correctness of Solilang programs.
pub struct TypeChecker {
    pub(crate) env: TypeEnvironment,
    pub(crate) errors: Vec<TypeError>,
    /// Non-blocking diagnostics (e.g. enum match non-exhaustiveness). Surfaced
    /// by `soli check` but never fail the check or block execution.
    pub(crate) warnings: Vec<TypeError>,
    /// The top-level `def`s of the file being checked. The runtime installs
    /// them as globals, so a bare `name = value` anywhere in the file rebinds
    /// the function rather than creating a local (`let name = …` shadows).
    pub(crate) declared_functions: std::collections::HashSet<String>,
    /// `abstract class` name → its `abstract def`s, which a concrete
    /// subclass must define. Kept here, not on `ClassType`: that one is
    /// inline in every `Type::Class`.
    pub(crate) abstract_methods: Layered<Vec<String>>,
    /// For each class declared from source (not a builtin or framework
    /// class), its instance methods' required-argument counts. An override
    /// is held to the signature it overrides only when the parent is here.
    pub(crate) source_methods: Layered<std::collections::HashMap<String, usize>>,
    /// For each `def` of the file or the project: the fewest and most
    /// arguments it takes, and the signature it was declared with (a call
    /// reaching another binding of the name is not checked against it).
    pub(crate) slots: Layered<Vec<ParamSlot>>,
    pub(crate) function_arities: Layered<Arity>,
    /// Set while the project's declarations are declared: their spans belong
    /// to other files, so no frame label may point at them.
    pub(crate) declaring_project: bool,
    /// Classes the job loader gives `perform_later` and the rest of the
    /// facade (see [`TypeChecker::declare_job_classes`]).
    pub(crate) job_classes: std::collections::HashSet<String>,
    /// The `strict` level: every parameter and return type must be written
    /// (see [`TypeChecker::require_annotations`]).
    pub(crate) strict: bool,
    // Strict facts deliberately limited to fresh literals and direct reads.
    pub(crate) fresh_array: Option<(String, usize)>,
    pub(crate) returned_keys: std::collections::HashMap<String, (usize, String)>,
    pub(crate) non_nil: std::collections::HashSet<(String, usize)>,
    /// The annotations that named no known type when they were read. What is
    /// declared later settles them at the end of [`TypeChecker::check`].
    pub(crate) unresolved_types: std::cell::RefCell<Vec<(String, Span)>>,
    /// An application's file: an undefined `*_path` / `*_url` is a route
    /// helper (see [`TypeChecker::declare_request_scope`]).
    pub(crate) route_helpers: bool,
    /// A `.slv` view's code (see [`TypeChecker::check_as_view`]).
    pub(crate) view: bool,
    /// Set while the callee of a call is resolved, so a view's unknown name
    /// is an error only there.
    pub(crate) view_callee: bool,
}

/// What a checker knows once a project is declared, to start the check of each
/// of its files from (see [`TypeChecker::into_base`]).
#[derive(Clone)]
pub struct ProjectBase {
    env: TypeEnvironment,
    abstract_methods: Layered<Vec<String>>,
    source_methods: Layered<std::collections::HashMap<String, usize>>,
    slots: Layered<Vec<ParamSlot>>,
    function_arities: Layered<Arity>,
    job_classes: std::collections::HashSet<String>,
}

impl std::fmt::Debug for ProjectBase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProjectBase")
    }
}

impl TypeChecker {
    /// Keep what `declare_job_classes`, `declare_ambient` and
    /// `declare_project` declared, for [`TypeChecker::from_base`] to start
    /// from. `None` when one of the declarations is itself an error, which
    /// belongs to the report of every file.
    pub fn into_base(mut self) -> Option<ProjectBase> {
        if !self.errors.is_empty() || !self.warnings.is_empty() {
            return None;
        }
        self.env.share_declarations();
        self.abstract_methods.share();
        self.source_methods.share();
        self.slots.share();
        self.function_arities.share();
        Some(ProjectBase {
            env: self.env,
            abstract_methods: self.abstract_methods,
            source_methods: self.source_methods,
            slots: self.slots,
            function_arities: self.function_arities,
            job_classes: self.job_classes,
        })
    }

    /// A checker that has declared `base`'s project, without declaring it
    /// again.
    pub fn from_base(base: &ProjectBase) -> Self {
        let base = base.clone();
        Self {
            env: base.env,
            abstract_methods: base.abstract_methods,
            source_methods: base.source_methods,
            slots: base.slots,
            function_arities: base.function_arities,
            job_classes: base.job_classes,
            ..Self::empty()
        }
    }

    pub fn new() -> Self {
        let mut checker = Self::empty();
        // Register Model as a built-in class so subclasses can inherit from it.
        // Model's methods are native_static_methods resolved at runtime.
        checker
            .env
            .define_class(ClassType::new("Model".to_string()));
        checker
    }

    fn empty() -> Self {
        Self {
            env: TypeEnvironment::new(),
            errors: Vec::new(),
            warnings: Vec::new(),
            declared_functions: std::collections::HashSet::new(),
            abstract_methods: Default::default(),
            source_methods: Default::default(),
            slots: Default::default(),
            function_arities: Default::default(),
            declaring_project: false,
            job_classes: std::collections::HashSet::new(),
            strict: false,
            fresh_array: None,
            returned_keys: Default::default(),
            non_nil: Default::default(),
            unresolved_types: Default::default(),
            route_helpers: false,
            view: false,
            view_callee: false,
        }
    }

    /// Declare names that exist at run time but are not in this file.
    ///
    /// `serve` loads `app/controllers/`, `app/models/`, `app/services/` and
    /// `stdlib/` into **one** environment, so a helper declared in one file is
    /// callable from its neighbours with no import — which is what the EUI
    /// catalogue's header means by "one namespace either way". The checker sees
    /// one file at a time, so every such call read as `Undefined variable`: a
    /// freshly scaffolded `--eui` application reported 137 of them, all naming
    /// five functions declared in a sibling file.
    ///
    /// They are declared as `Type::Any` deliberately. What is known here is
    /// that the name will exist; what it *is* would mean checking the file that
    /// declares it, which is a whole-project pass and a bigger change. `Any`
    /// removes the false error without inventing a type, and a name the file
    /// does declare itself still wins — this only fills gaps.
    pub fn declare_ambient<I, S>(&mut self, names: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for name in names {
            self.env
                .define_function(name.as_ref().to_string(), Type::Any);
        }
    }

    /// [`TypeChecker::declare_ambient`] once the project is declared: a name
    /// it has keeps its signature.
    pub fn declare_missing(&mut self, names: &[String]) {
        for name in names {
            if !self.env.has_function(name) {
                self.env.define_function(name.clone(), Type::Any);
            }
        }
    }

    /// Check a `.slv` view's code (`template::parser::extract_lintable_code`)
    /// as it runs: with the view helpers (`h`, `t`, `link_to`, `partial`, the
    /// form builder…), `@title` read as a value the controller set, and a
    /// bare unknown name as a local the caller passed. A call to a name that
    /// exists nowhere — a misspelt helper — is still an error, and so is
    /// anything wrong about what the view does declare.
    pub fn check_as_view(&mut self) {
        self.view = true;
        // The template engine's helpers win over a project name: they are
        // what a view's `public_path(…)` reaches.
        for name in crate::hooks::view_globals() {
            self.env.define_function(name.clone(), Type::Any);
        }
    }

    /// Check at the `strict` level: a parameter or a `def` without a type is
    /// an error (`E0404`), instead of an unknown the checker stays quiet about.
    pub fn require_annotations(&mut self) {
        self.strict = true;
    }

    /// Name the classes of `app/jobs/*_job.sl`: the loader gives each the
    /// static `perform_now`, `perform_later`, `perform_in`, `perform_at` and
    /// `schedule_cron` it does not define itself. Call it before the classes
    /// are declared.
    pub fn declare_job_classes<I: IntoIterator<Item = String>>(&mut self, names: I) {
        self.job_classes.extend(names);
    }

    /// Declare what the application's other files declare at the top level,
    /// with their real signatures (#693): a sibling controller's helper is
    /// checked for arity and argument types, a service class for its members,
    /// and `class UserPolicy < ApplicationPolicy` resolves its parent across
    /// files instead of answering every member with `Any`.
    ///
    /// `statements` are the top-level classes, modules, enums, interfaces and
    /// `def`s of the project, a name declared once (see
    /// `crate::check::Project`). Model subclasses keep their schemaless
    /// fields as `Any` (`ClassType::extends_model`); a class whose ancestry
    /// leaves the project (`< Controller`) keeps `extends_unknown`. Call it
    /// after [`TypeChecker::declare_ambient`]; the checked file's own
    /// declarations, declared by [`TypeChecker::check`], still win.
    pub fn declare_project(&mut self, statements: &[Stmt]) {
        self.declaring_project = true;
        self.declare_project_statements(statements);
        self.declaring_project = false;
    }

    fn declare_project_statements(&mut self, statements: &[Stmt]) {
        let mut classes: Vec<ClassDecl> = Vec::new();
        for stmt in statements {
            match &stmt.kind {
                StmtKind::Interface(decl) => self.declare_interface(decl),
                StmtKind::Class(decl) => classes.push((**decl).clone()),
                StmtKind::Enum(decl) => {
                    self.declare_class(&decl.lower_to_class());
                    self.declare_enum(decl);
                }
                _ => {}
            }
        }
        self.env.resolve_interfaces();
        self.declare_zeus_classes(statements);
        // Parents before children, since a class keeps a copy of its parent;
        // twice, so a signature naming a class declared later resolves.
        let ordered = parents_first(&classes);
        for _ in 0..2 {
            for decl in &ordered {
                self.declare_class(decl);
            }
        }
        self.apply_mixin_members(&classes);
        for stmt in statements {
            if let StmtKind::Function(decl) = &stmt.kind {
                let ty = self.function_type(decl);
                self.note_arity(decl, &ty);
                self.env.define_function(decl.name.clone(), ty);
            }
        }
    }

    /// Declare the test DSL, for a file `soli test` would run.
    ///
    /// `describe`, `test`, `expect`, `as_guest`, the factories and the browser
    /// verbs exist only when the runtime is about to run tests:
    /// `register_builtins` is called with the flag off when serving.
    /// Seeding them everywhere would accept a spec-shaped call in a controller
    /// that cannot run it, so the caller decides, by path — and a spec that
    /// calls them stops reporting one error per file (the outer `describe`
    /// failed, and its whole body went unchecked behind it).
    pub fn declare_test_dsl(&mut self) {
        for name in crate::hooks::test_dsl_globals() {
            if self.env.get(name).is_none() {
                self.env.define(name.clone(), Type::Any);
            }
        }
    }

    /// Declare the names that only exist while a request is served, for a file
    /// that belongs to an application.
    ///
    /// `req`, `params`, `session`, `cookies`, `current_user` are
    /// injected into the handler's scope by the server; `render` and
    /// `redirect` are registered builtins deliberately kept out of the general
    /// namespace, because a standalone script calling them cannot work. A
    /// controller, a helper, a middleware and a job are that file; a loose
    /// script is not, and still gets `Undefined variable 'render'`.
    pub fn declare_request_scope(&mut self) {
        self.route_helpers = true;
        for name in crate::hooks::request_scope_globals() {
            if self.env.get(name).is_none() {
                self.env.define((*name).to_string(), Type::Any);
            }
        }
    }

    /// Declare what the migration runner puts around a migration's `up` and
    /// `down`: the `_db` connection, its host and name, and `MigrationDb`.
    pub fn declare_migration_scope(&mut self) {
        for name in crate::hooks::migration_globals() {
            if self.env.get(name).is_none() {
                self.env.define((*name).to_string(), Type::Any);
            }
        }
    }

    /// Type-check a program and return any non-blocking warnings collected
    /// during the pass (errors are returned via [`TypeChecker::check`]).
    pub fn check_collecting_warnings(
        &mut self,
        program: &Program,
    ) -> (Result<(), Vec<TypeError>>, Vec<TypeError>) {
        let result = self.check(program);
        (result, std::mem::take(&mut self.warnings))
    }

    /// Declare the widget catalogue for a script that opens `eui_window`.
    ///
    /// The view and handler run in workers that load the catalogue (`column`,
    /// `button`, `tw`…), so the calls are real, but the checker had never heard
    /// of them: `b = button("x", "go")`, or a helper returning one, stopped the
    /// script with `Undefined variable 'button'` — while the same call written
    /// inline in a list went through. Declared like the ambient names of an
    /// application (`Any`, a definition of the script still wins), and only
    /// here: in any other script the catalogue does not exist.
    #[cfg(feature = "eui")]
    fn declare_eui_window_catalogue(&mut self, program: &Program) {
        let eui_ambient = crate::hooks::eui_ambient_names(program);
        if !eui_ambient.is_empty() {
            self.declare_ambient(eui_ambient);
        }
    }

    /// Type check a complete program.
    pub fn check(&mut self, program: &Program) -> Result<(), Vec<TypeError>> {
        #[cfg(feature = "eui")]
        self.declare_eui_window_catalogue(program);

        // First pass: collect all class and interface declarations
        for stmt in &program.statements {
            if let StmtKind::Class(decl) = &stmt.kind {
                self.declare_class(decl);
            } else if let StmtKind::Enum(decl) = &stmt.kind {
                // Register the enum under its lowered-class shape so member
                // access (`Status.Active`, `Status.Pending(...)`) resolves like
                // any class static. The variant set for exhaustiveness is
                // tracked separately (see `declare_enum`).
                self.declare_class(&decl.lower_to_class());
                self.declare_enum(decl);
            } else if let StmtKind::Interface(decl) = &stmt.kind {
                self.declare_interface(decl);
            } else if let StmtKind::Function(decl) = &stmt.kind {
                self.declare_function(decl);
            }
        }

        self.declare_zeus_classes(&program.statements);

        // `interface B extends A`: B takes A's signatures, A learns B extends
        // it — once every interface of the file is declared.
        self.env.resolve_interfaces();

        // Between the passes: fold `include` / `extend` members into the classes
        // that mix them in. Its own pass so declaration order does not matter.
        let class_decls: Vec<ClassDecl> = program
            .statements
            .iter()
            .filter_map(|stmt| match &stmt.kind {
                StmtKind::Class(decl) => Some((**decl).clone()),
                _ => None,
            })
            .collect();
        self.apply_mixin_members(&class_decls);

        // Second pass: check all declarations. Same recovery as a body: a
        // top-level `x = broken(…)` still binds `x`, so the script's later
        // lines do not each report "Undefined variable 'x'".
        self.check_body(&program.statements);
        if self.strict {
            self.check_annotations(&program.statements);
        }
        self.report_unresolved_types(program);

        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(std::mem::take(&mut self.errors))
        }
    }

    pub(crate) fn resolve_type(&self, annotation: &TypeAnnotation) -> Type {
        match &annotation.kind {
            TypeKind::Named(name) => match name.as_str() {
                "Int" => Type::Int,
                "Float" => Type::Float,
                "Bool" => Type::Bool,
                "String" => Type::String,
                "Any" => Type::Any,
                "Null" | "nil" | "null" => Type::Null,
                _ => {
                    if let Some(class) = self.env.get_class(name) {
                        Type::Class(class.clone())
                    } else if let Some(iface) = self.env.get_interface(name) {
                        Type::Interface(iface.clone())
                    } else {
                        self.note_unresolved_type(name, annotation.span);
                        Type::Unknown
                    }
                }
            },
            TypeKind::Void => Type::Void,
            TypeKind::Array(inner) => Type::Array(Box::new(self.resolve_type(inner))),
            TypeKind::Constrained(ty) => self.resolve_type(&ty.base),
            TypeKind::Function {
                params,
                return_type,
            } => Type::Function {
                params: params.iter().map(|p| self.resolve_type(p)).collect(),
                return_type: Box::new(self.resolve_type(return_type)),
            },
            // `Int?` takes `nil` as well as an `Int` wherever it is stored;
            // dropping the `?` refused `f(nil)` for `def f(x: Int?)`.
            TypeKind::Union(members) => Type::union(members.iter().map(|m| self.resolve_type(m))),
            TypeKind::Param(name) => Type::Param(name.clone()),
            // `Box<Int>`: the class's instance type, its parameters bound.
            TypeKind::Generic(generic) => match self.env.get_class(&generic.name) {
                Some(class) => {
                    let mut instance = class.clone();
                    instance.type_args =
                        generic.args.iter().map(|a| self.resolve_type(a)).collect();
                    Type::Class(instance)
                }
                None => match self.env.get_interface(&generic.name) {
                    // `Repo<String>`: the interface, its parameters bound.
                    Some(iface) => {
                        let mut applied = iface.clone();
                        applied.type_args =
                            generic.args.iter().map(|a| self.resolve_type(a)).collect();
                        Type::Interface(applied)
                    }
                    None => {
                        self.note_unresolved_type(&generic.name, annotation.span);
                        Type::Unknown
                    }
                },
            },
            TypeKind::Nullable(inner) => match self.resolve_type(inner) {
                inner @ (Type::Nullable(_) | Type::Any | Type::Unknown) => inner,
                inner => Type::Nullable(Box::new(inner)),
            },
            TypeKind::Hash {
                key_type,
                value_type,
            } => Type::Hash {
                key_type: Box::new(self.resolve_type(key_type)),
                value_type: Box::new(self.resolve_type(value_type)),
            },
        }
    }
}

fn note_class_names(decl: &ClassDecl, names: &mut std::collections::HashSet<String>) {
    note_qualified_names(decl, &decl.name, names);
}

/// The names a class, its nested classes and interfaces are known by: short
/// (`PaymentGateway`, read inside the module) and in full
/// (`Billing::PaymentGateway`).
fn note_qualified_names(
    decl: &ClassDecl,
    qualified: &str,
    names: &mut std::collections::HashSet<String>,
) {
    names.insert(decl.name.clone());
    names.insert(qualified.to_string());
    for interface in &decl.nested_interfaces {
        names.insert(interface.name.clone());
        names.insert(format!("{qualified}::{}", interface.name));
    }
    for nested in &decl.nested_classes {
        note_qualified_names(nested, &format!("{qualified}::{}", nested.name), names);
    }
}

impl TypeChecker {
    /// Whether `name` is a type the checker has no model of, but that exists: a
    /// builtin the runtime tests (`Decimal`, `Hash`), one of its classes, or a
    /// name of another file (declared as `Any`).
    fn is_type_of_elsewhere(&self, name: &str) -> bool {
        soli_core::interpreter::value::TypeCheck::builtin(name).is_some()
            || name.contains("::")
            || self.env.get_class(name).is_some()
            || self.env.get_interface(name).is_some()
            || self.env.get_enum(name).is_some()
            || self.env.get(name).is_some()
            || crate::hooks::is_runtime_class(name)
            || crate::hooks::is_runtime_global(name)
    }

    fn note_unresolved_type(&self, name: &str, span: Span) {
        if !self.declaring_project && !self.is_type_of_elsewhere(name) {
            self.unresolved_types
                .borrow_mut()
                .push((name.to_string(), span));
        }
    }

    /// `let x: Strng = 5`: a name no class, interface or builtin has accepted
    /// everything, so a typo in an annotation took its check away.
    fn report_unresolved_types(&mut self, program: &Program) {
        let mut unresolved = self.unresolved_types.take();
        if unresolved.is_empty() {
            return;
        }
        let mut declared = std::collections::HashSet::new();
        soli_syntax::ast::walk::walk_program(
            program,
            &mut |stmt| match &stmt.kind {
                StmtKind::Class(decl) => {
                    note_class_names(decl, &mut declared);
                }
                StmtKind::Enum(decl) => {
                    declared.insert(decl.name.clone());
                }
                StmtKind::Interface(decl) => {
                    declared.insert(decl.name.clone());
                }
                _ => {}
            },
            &mut |_| {},
        );
        unresolved.sort_by_key(|(_, span)| (span.line, span.column));
        unresolved.dedup();
        for (name, span) in unresolved {
            if !declared.contains(&name) && !self.is_type_of_elsewhere(&name) {
                self.errors.push(TypeError::UndefinedType(name, span));
            }
        }
    }

    /// `strict`: report every parameter and return type left unwritten in
    /// the `def`s and methods of `statements`, classes nested included.
    fn check_annotations(&mut self, statements: &[Stmt]) {
        for stmt in statements {
            match &stmt.kind {
                StmtKind::Function(decl) => self.require_signature(
                    &decl.name,
                    &decl.params,
                    decl.return_type.as_ref(),
                    decl.span,
                ),
                StmtKind::Class(decl) => self.check_class_annotations(decl),
                _ => {}
            }
        }
    }

    fn check_class_annotations(&mut self, decl: &ClassDecl) {
        for method in decl.methods.iter().chain(&decl.concern_class_methods) {
            let name = format!("{}.{}", decl.name, method.name);
            self.require_signature(
                &name,
                &method.params,
                method.return_type.as_ref(),
                method.span,
            );
        }
        if let Some(ctor) = &decl.constructor {
            let name = format!("{}.new", decl.name);
            self.require_params(&name, &ctor.params);
        }
        for nested in &decl.nested_classes {
            self.check_class_annotations(nested);
        }
    }

    fn require_signature(
        &mut self,
        name: &str,
        params: &[Parameter],
        return_type: Option<&TypeAnnotation>,
        span: crate::span::Span,
    ) {
        self.require_params(name, params);
        if return_type.is_none() {
            self.errors.push(TypeError::MissingAnnotation {
                what: format!("return type of {name}() (write `-> Void` if it returns nothing)"),
                span,
            });
        }
    }

    fn require_params(&mut self, name: &str, params: &[Parameter]) {
        for param in params {
            // The parser gives an unannotated parameter an `Any` spanning its
            // own name; a written `: Any` starts after the colon.
            let unwritten = matches!(&param.type_annotation.kind, TypeKind::Named(n) if n == "Any")
                && param.type_annotation.span.start == param.span.start;
            if unwritten && !param.is_block_param {
                self.errors.push(TypeError::MissingAnnotation {
                    what: format!("parameter '{}' of {name}()", param.name),
                    span: param.span,
                });
            }
        }
    }
}

/// `classes` ordered so a superclass declared among them comes before its
/// subclasses; a cycle (refused at run time) keeps declaration order.
fn parents_first(classes: &[ClassDecl]) -> Vec<&ClassDecl> {
    use std::collections::{HashMap, HashSet};
    let by_name: HashMap<&str, &ClassDecl> = classes.iter().map(|d| (d.name.as_str(), d)).collect();
    let mut placed: HashSet<&str> = HashSet::new();
    let mut out = Vec::with_capacity(classes.len());
    for decl in classes {
        let mut chain = vec![decl];
        let mut seen: HashSet<&str> = HashSet::from([decl.name.as_str()]);
        let mut current = decl;
        while let Some(parent) = current
            .superclass
            .as_deref()
            .and_then(|name| by_name.get(name))
        {
            if !seen.insert(parent.name.as_str()) || placed.contains(parent.name.as_str()) {
                break;
            }
            chain.push(parent);
            current = parent;
        }
        for decl in chain.into_iter().rev() {
            if placed.insert(decl.name.as_str()) {
                out.push(decl);
            }
        }
    }
    out
}

impl Default for TypeChecker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;
    fn check(source: &str, strict: bool) -> Vec<TypeError> {
        let tokens = crate::lexer::Scanner::new(source)
            .scan_tokens()
            .expect("tokens");
        let program = crate::parser::Parser::new(tokens).parse().expect("program");
        let mut checker = TypeChecker::new();
        if strict {
            checker.require_annotations();
        }
        checker.check(&program).err().unwrap_or_default()
    }

    fn code(source: &str, expected: &[&str]) {
        let errors = check(source, true);
        assert_eq!(
            errors
                .iter()
                .filter_map(TypeError::code)
                .collect::<Vec<_>>(),
            expected,
            "{source}: {errors:?}"
        );
        assert_eq!(errors.len(), expected.len());
    }

    #[test]
    fn labels_use_declared_slots() {
        let decl = "def cost(n: Int, label: String = \"x\") -> String\n label\nend\n";
        for call in [
            "cost(n: 1)",
            "cost(label: \"s\", n: 1)",
            "cost(1, label: \"s\")",
        ] {
            code(&format!("{decl}{call}"), &[]);
        }
        for call in ["cost(nope: 1)", "cost(label: \"s\")", "cost(1, n: 2)"] {
            code(&format!("{decl}{call}"), &["E0405"]);
        }
        code(&format!("{decl}cost(n: \"x\")"), &["E0401"]);
        code(&format!("{decl}1 |> cost(label: 2)"), &["E0401"]);
        code(
            "class C\n def read(n: Int) -> Int\n n\n end\nend\nc = C.new()\nc.read(n: \"x\")",
            &["E0401"],
        );
    }

    #[test]
    fn collection_writes_follow_direct_aliases_and_shadowing() {
        for write in [
            "a.push(\"x\")",
            "a.unshift(\"x\")",
            "a.insert(0, 2, \"x\")",
            "a.concat([\"x\"])",
            "a[0] = \"x\"",
        ] {
            code(
                &format!("let xs: Array<Int> = [1]\nlet a = xs\n{write}"),
                &["E0401"],
            );
        }
        code("let xs: Int[] = [1]\na = xs\na.push(\"x\")", &["E0401"]);
        code(
            "let h: Hash<String, Int> = {}\nlet a = h\na[1] = 2",
            &["E0401"],
        );
        code(
            "let h: Hash<String, Int> = {}\nh[\"a\"] = \"x\"",
            &["E0401"],
        );
        code(
            "let h = {\"a\": 1}\nh[\"b\"] = \"x\"\nlet a = [1]\na.push(\"x\")",
            &[],
        );
        code(
            "let a: Int[] = [1]\nif true\n let a = [1]\n a.push(\"x\")\nend\na.push(2)",
            &[],
        );
    }

    #[test]
    fn compound_index_writes_and_typed_concatenations() {
        code("let a: Int[] = [1]\na[0] += \"x\"", &["E0401"]);
        code(
            "let h: Hash<String, Int> = {\"a\": 1}\nlet b = h\nb[\"a\"] += \"x\"",
            &["E0401"],
        );
        code("let a: Int[] = [1]\na[0] *= 1.5", &["E0401"]);
        code("let a: Int[] = [1] + [2] + [3, \"x\"]", &["E0401"]);
        code(
            "let a: Int[] = [1] + [2]\na[0] += 2\nlet b = [1]\nb[0] += \"x\"",
            &[],
        );
    }

    #[test]
    fn inferred_nullable_bindings_and_combined_guards() {
        code(
            "def f() -> String?\n nil\nend\na = f()\nprint(a.upcase)",
            &["E0406"],
        );
        code(
            "def f() -> String?\n nil\nend\nlet a = f()\nlet b = a\nprint(b.upcase)",
            &["E0406"],
        );
        code("def f(s: String?) -> String\n if s != nil && s.length > 0\n return s.upcase\n end\n \"\"\nend", &[]);
        code(
            "def f(s: String?) -> String\n if s != nil || true\n return s.upcase\n end\n \"\"\nend",
            &["E0406"],
        );
        code("def f(s: String?) -> String\n return \"\" if s == nil || s.length == 0\n s.upcase\nend", &[]);
    }

    #[test]
    fn named_calls_follow_function_aliases() {
        let defs = "def accept(n: Int) -> String\n \"ok\"\nend\ndef other(k: Int) -> String\n \"ok\"\nend\nlet cb = accept\n";
        code(&format!("{defs}cb(n: \"oops\")"), &["E0401"]);
        code(&format!("{defs}next_cb = cb\nnext_cb(k: 1)"), &["E0405"]);
        code(&format!("{defs}cb(n: 1)\ncb = other\ncb(k: 1)"), &[]);
    }

    #[test]
    fn indexed_writes_check_nested_literals() {
        code("let a: Int[][] = [[1]]\na[0] = [1, \"x\"]", &["E0401"]);
        code(
            "let h: Hash<String, Int[]> = {\"a\": [1]}\nlet b = h\nb[\"a\"] = [2, \"x\"]",
            &["E0401"],
        );
        code(
            "let h: Hash<String, Int[]> = {\"a\": [1]}\nh[\"a\"] = [2, 3]",
            &[],
        );
        code(
            "def f() -> String?\n nil\nend\nlet a: String[] = [\"a\"]\na[0] = f()",
            &["E0406"],
        );
    }

    #[test]
    fn literal_array_writes_keep_index_checks() {
        code("let a = [1]\na[0] = \"text\"", &[]);
        code("let a = [1]\na[true] = \"text\"", &["E0401"]);
        code("let a: Int[] = [1]\na[0] = \"text\"", &["E0401"]);
        code("let h = {\"a\": 1}\nh[4] = \"text\"", &[]);
    }

    #[test]
    fn constant_collection_contracts() {
        code("const A: Int[] = [1, \"bad\"]", &["E0401"]);
        code("const A: Int[] = [1]\nA.push(\"bad\")", &["E0401"]);
        code(
            "const H: Hash<String, Int> = {\"a\": 1}\nlet h = H\nh[\"b\"] = \"bad\"",
            &["E0401"],
        );
        code(
            "let a: Int[] = [1]\nconst B = a\nB[0] = \"bad\"",
            &["E0401"],
        );
        code("const A = [1]\nA.push(\"ok\")", &[]);
    }

    #[test]
    fn nullable_collection_entries_are_checked() {
        code("let a: Int[]? = [1, \"bad\"]", &["E0401"]);
        code(
            "let h: Hash<String, Int>? = {\"a\": 1, \"b\": \"bad\"}",
            &["E0401"],
        );
        code(
            "let a: Int[]? = [1]\nif a\n a.push(\"bad\")\nend",
            &["E0401"],
        );
        code("let a: Int[]? = nil\na = [1,2]", &[]);
        code("let a: Int[]? = [1]\na = nil", &[]);
    }

    #[test]
    fn typed_ternaries_validate_each_branch() {
        code("let a: Int[] = true ? [1, \"bad\"] : [2]", &["E0401"]);
        code("let a: Int = false ? 1 : \"bad\"", &["E0401"]);
        code("let x: Int? = nil\nlet a: Int = x != nil ? x : 0", &[]);
        code("let x: Int? = nil\nlet a: Int = x == nil ? 0 : x", &[]);
        code("let x: Int[]? = false ? [1] : nil", &[]);
        code("let a = true ? [1, \"ok\"] : [2]", &[]);
    }

    #[test]
    fn coalescing_checks_the_value_that_survives() {
        code("let x: String? = \"bad\"\nlet a: Int = x ?? 1", &["E0401"]);
        code("let a: Int[] = nil ?? [1, \"bad\"]", &["E0401"]);
        code("let x: Int? = nil\nlet a: Int = x ?? 0", &[]);
        code("let x: Int? = nil\nlet a: Int? = x ?? nil", &[]);
        code("let a = \"ok\" ?? 1", &[]);
    }

    #[test]
    fn local_fallback_does_not_inherit_a_function_signature() {
        code(
            "def f(x: Int[]?) -> Int[]\n values = x ?? []\n values\nend",
            &[],
        );
        code(
            "def f(x: String?) -> String\n field = x ?? \"name\"\n field\nend",
            &[],
        );
        code("let x: Int = 0\nx = nil ?? \"bad\"", &["E0401"]);
    }

    #[test]
    fn typed_array_operators_and_argument_shapes() {
        for write in [
            r#"a << "x""#,
            r#"a += ["x"]"#,
            r#"a + [1, "x"]"#,
            r#"let b: Int[] = [...a, "x"]"#,
            r#"let b: Int[] = [...["x"], 1]"#,
            "let other = [\"x\"]\na + other",
        ] {
            code(
                &format!("let xs: Int[] = [1]\nlet a = xs\n{write}"),
                &["E0401"],
            );
        }
        code("let a: Int[] = []\na.push(value: 2)", &["E0405"]);
        for call in ["a.push()", "a.push(1, 2)", "a.insert(0)"] {
            code(&format!("let a: Int[] = []\n{call}"), &["E0403"]);
        }
        code("let a: Int[] = [1]\na << 2\na += [3]\nlet b: Int[] = [...a, 4]\nb.insert(1, 2, 3)\nb.concat(a, [4])", &[]);
        code("let a = [1]\na << \"x\"\na += [true]", &[]);
    }

    #[test]
    fn negated_guards_protect_only_the_non_nil_path() {
        for guard in ["!s.nil?", "!(s == nil)", "!!(s != nil)"] {
            code(
                &format!("def f(s: String?) -> Bool\n {guard} && s.upcase == \"A\"\nend"),
                &[],
            );
        }
        code(
            "def f(s: String?) -> Bool\n !s.nil? || s.upcase == \"A\"\nend",
            &["E0406"],
        );
        code(
            "def f(s: String?) -> String\n return \"\" unless !s.nil?\n s.upcase\nend",
            &[],
        );
    }

    #[test]
    fn strict_nullable_expressions_and_paths() {
        code(
            "def f() -> String?\n nil\nend\nprint(f().upcase)",
            &["E0406"],
        );
        code("def f(s: String?) -> String\n s&.upcase\nend", &["E0406"]);
        code("def f(s: String?) -> String?\n s&.upcase\nend", &[]);
        code("def f(s: String?) -> String\n if s.nil?\n return \"\"\n else\n s = nil\n end\n s.upcase\nend", &["E0406"]);
        code(
            "def f(s: String?) -> Bool\n s != nil && s.upcase == \"A\"\nend",
            &[],
        );
        code(
            "def f(s: String?) -> Bool\n s == nil || s.upcase == \"A\"\nend",
            &[],
        );
        code(
            "def f(s: String?) -> String\n s != nil && s.upcase == \"A\"\n s.upcase\nend",
            &["E0406"],
        );
    }

    #[test]
    fn strict_literal_lookups_require_proof() {
        code("let a: String[] = [\"a\"]\nprint(a[3].upcase)", &["E0502"]);
        code(
            "let a: String[] = [\"a\"]\na.push(\"b\")\nprint(a[1].upcase)",
            &[],
        );
        let decl = "def cost(row: Hash<String, Int>) -> Int\n row[\"cost\"]\nend\n";
        code(&format!("{decl}print(cost({{\"amount\": 3}}))"), &["E0406"]);
        code(&format!("{decl}print(cost({{\"cost\": 3}}))"), &[]);
        code("let xs: Int[] = [1, \"x\"]", &["E0401"]);
        code("let xs: Int[] = [1]\nxs.push(2).push(\"x\")", &["E0401"]);
        code(
            "let h: Hash<String, Int> = {\"a\": 1, \"b\": \"x\"}",
            &["E0401"],
        );
    }

    #[test]
    fn strict_guards_and_conditional_tails() {
        let nullable = "def label(s: String?) -> String\n s.upcase\nend";
        code(nullable, &["E0406"]);
        assert!(check(nullable, false).is_empty());
        code(
            "def label(s: String?) -> String\n return \"\" if s == nil\n s.upcase\nend",
            &[],
        );
        code(
            "def label(s: String?) -> String\n if s != nil\n s.upcase\n else\n \"\"\n end\nend",
            &[],
        );
        code("def f(b: Bool) -> Int\n return 1 if b\nend", &["E0401"]);
        code(
            "def f(b: Bool) -> Int\n if b\n 1\n else\n \"bad\"\n end\nend",
            &["E0401"],
        );
        code("def f(b: Bool) -> Int?\n return 1 if b\nend", &[]);
    }
}
