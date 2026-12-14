//! Statement AST nodes.

use std::path::PathBuf;

use crate::ast::expr::Expr;
use crate::ast::types::TypeAnnotation;
use crate::span::Span;

/// The statements of a function, method, constructor or lambda body.
///
/// Shared, not copied. A server parses each application file once into a
/// cache every worker reads (`serve::app_loader`), and each worker then
/// builds its own `Function` values from the declarations. They used to
/// deep-copy their body out of the AST: one copy of the whole application's
/// code per worker, the bulk of what a worker cost — some 10 MiB of 16 in a
/// 180-file app. Cloning a `Body` is a reference-count bump, so every worker
/// runs the one parsed copy.
///
/// Built once and not changed in place: the few passes that rewrite a body
/// (the parser's desugarings, the module resolver) go through
/// [`Body::make_mut`] or [`Body::edit`], which copy only when the body is
/// shared. Serialized as the plain list of statements, as `Vec<Stmt>` was.
#[derive(Clone)]
pub struct Body(std::sync::Arc<[Stmt]>);

impl Default for Body {
    fn default() -> Self {
        Body(Vec::new().into())
    }
}

impl Body {
    /// The statements, mutably; copies them first if another `Body` shares
    /// them.
    pub fn make_mut(&mut self) -> &mut [Stmt] {
        if std::sync::Arc::get_mut(&mut self.0).is_none() {
            self.0 = self.0.iter().cloned().collect();
        }
        std::sync::Arc::get_mut(&mut self.0).unwrap_or_else(|| unreachable!("just unshared"))
    }

    /// Rewrite the statement list — insert, remove, replace — and keep the
    /// result.
    pub fn edit<R>(&mut self, f: impl FnOnce(&mut Vec<Stmt>) -> R) -> R {
        let mut stmts = self.0.to_vec();
        let result = f(&mut stmts);
        self.0 = stmts.into();
        result
    }

    /// Whether two bodies are the same parsed statements, not merely equal
    /// ones.
    pub fn ptr_eq(a: &Body, b: &Body) -> bool {
        std::sync::Arc::ptr_eq(&a.0, &b.0)
    }
}

impl std::ops::Deref for Body {
    type Target = [Stmt];
    fn deref(&self) -> &[Stmt] {
        &self.0
    }
}

impl From<Vec<Stmt>> for Body {
    fn from(stmts: Vec<Stmt>) -> Self {
        Body(stmts.into())
    }
}

impl FromIterator<Stmt> for Body {
    fn from_iter<I: IntoIterator<Item = Stmt>>(iter: I) -> Self {
        Body(iter.into_iter().collect())
    }
}

impl<'a> IntoIterator for &'a Body {
    type Item = &'a Stmt;
    type IntoIter = std::slice::Iter<'a, Stmt>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl PartialEq for Body {
    fn eq(&self, other: &Self) -> bool {
        self.0[..] == other.0[..]
    }
}

impl std::fmt::Debug for Body {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0[..].fmt(f)
    }
}

impl serde::Serialize for Body {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0[..].serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for Body {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<Stmt>::deserialize(deserializer).map(Body::from)
    }
}

/// A statement in the AST.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
    pub source_path: Option<PathBuf>,
}

impl Stmt {
    pub fn new(kind: StmtKind, span: Span, source_path: Option<PathBuf>) -> Self {
        Self {
            kind,
            span,
            source_path,
        }
    }
}

/// A single catch clause in a try/catch statement.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CatchClause {
    /// Optional type name to match (e.g., "NotFoundError"). None = catch-all.
    pub type_name: Option<String>,
    /// Optional variable to bind the exception value.
    pub var_name: Option<String>,
    /// The catch block body.
    pub body: Box<Stmt>,
}

/// One `when` of a `case`: the values (or, in a `case` without a subject, the
/// conditions) it tests, and the body run when one of them holds.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WhenClause {
    pub patterns: Vec<Expr>,
    pub body: Box<Stmt>,
    pub span: Span,
}

/// Statement variants.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum StmtKind {
    /// Expression statement: expr;
    Expression(Expr),
    /// Function-exit action. A zero-argument lambda retains the lexical
    /// bindings. Keep the source form for the formatter.
    Defer { action: Expr, block: bool },

    /// Variable declaration: let x: Type = expr;
    Let {
        name: String,
        type_annotation: Option<TypeAnnotation>,
        initializer: Option<Expr>,
    },

    /// Constant declaration: const x: Type = expr;
    Const {
        name: String,
        type_annotation: Option<TypeAnnotation>,
        initializer: Expr,
    },

    /// Block: { statements }
    Block(Vec<Stmt>),

    /// If statement: if (cond) { ... } else { ... }
    If {
        condition: Expr,
        then_branch: Box<Stmt>,
        else_branch: Option<Box<Stmt>>,
    },

    /// Unless statement: unless cond ... end [else ... end].
    /// Runs `then_branch` when `condition` is falsy (the inverse of `if`).
    Unless {
        condition: Expr,
        then_branch: Box<Stmt>,
        else_branch: Option<Box<Stmt>>,
    },

    /// `case subject when a, b then … else … end`: the first `when` with a
    /// value that matches the subject runs (a range contains it, a class is
    /// its class or an ancestor, any other value equals it). Without a
    /// subject each `when` holds conditions, and the first true one runs.
    /// No match and no `else`: nothing runs, and the value is `nil`.
    Case {
        subject: Option<Expr>,
        whens: Vec<WhenClause>,
        else_branch: Option<Box<Stmt>>,
    },

    /// While loop: while (cond) { ... }
    While { condition: Expr, body: Box<Stmt> },

    /// For loop: for (x in iter) { ... } or for (x, i in iter) { ... }
    For {
        variable: String,
        index_variable: Option<String>,
        iterable: Expr,
        body: Box<Stmt>,
    },

    /// Return statement: return expr;
    Return(Option<Expr>),

    /// Break statement: break; — exits the innermost enclosing loop.
    Break,

    /// Throw statement: throw expr;
    Throw(Expr),

    /// Try/Catch/Finally: try { ... } catch TypeName e { ... } catch e { ... } finally { ... }
    Try {
        try_block: Box<Stmt>,
        catch_clauses: Vec<CatchClause>,
        finally_block: Option<Box<Stmt>>,
    },

    /// Function declaration. Boxed: `FunctionDecl`/`ClassDecl` are large
    /// (many `Vec`s + `Option`s), and an unboxed variant sets `size_of::<Stmt>()`
    /// for *every* statement in every parsed body. Boxing keeps `Stmt` small.
    Function(Box<FunctionDecl>),

    /// Class declaration
    Class(Box<ClassDecl>),

    /// Enum declaration
    Enum(Box<EnumDecl>),

    /// Interface declaration
    Interface(Box<InterfaceDecl>),

    /// Import declaration: import "path" or import { items } from "path"
    Import(ImportDecl),

    /// Export declaration: export fn/class/let
    Export(Box<Stmt>),
}

impl StmtKind {
    /// Boxing constructors for the large decl variants — centralize the
    /// `Box::new` so call sites read like the old unboxed form.
    pub fn function(decl: FunctionDecl) -> StmtKind {
        StmtKind::Function(Box::new(decl))
    }
    pub fn class(decl: ClassDecl) -> StmtKind {
        StmtKind::Class(Box::new(decl))
    }
    pub fn enum_decl(decl: EnumDecl) -> StmtKind {
        StmtKind::Enum(Box::new(decl))
    }
    pub fn interface(decl: InterfaceDecl) -> StmtKind {
        StmtKind::Interface(Box::new(decl))
    }
}

/// Size guard — a `Stmt` is allocated per parsed statement, in the one AST
/// every worker shares (`Body`). Keep the large decl variants boxed. See the
/// `size_guards` test in `interpreter::value`.
#[cfg(not(windows))]
const _: () = assert!(std::mem::size_of::<Stmt>() <= 192);
// Windows gets 8 more bytes, and it is not this type growing: `Option<PathBuf>`
// is 24 bytes on Unix, where the niche in `Vec`'s pointer absorbs the
// discriminant, and 32 on Windows, whose `OsString` representation does not
// expose that niche. Measured, not assumed. Each platform keeps its own tight
// bound rather than everyone inheriting the loosest one, so the guard still
// catches an unboxed variant being added.
#[cfg(windows)]
const _: () = assert!(std::mem::size_of::<Stmt>() <= 200);

/// An import specifier (what to import from a module).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ImportSpecifier {
    /// Import all exports: import "module.sl";
    All,
    /// Import specific items: import { foo, bar } from "module.sl";
    Named(Vec<ImportItem>),
    /// Import as namespace: import * as mod from "module.sl";
    Namespace(String),
}

/// A single imported item with optional alias.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImportItem {
    pub name: String,
    pub alias: Option<String>,
    pub span: Span,
}

/// Import declaration.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImportDecl {
    pub path: String,
    pub specifier: ImportSpecifier,
    pub span: Span,
}

/// Function declaration.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FunctionDecl {
    pub name: String,
    /// `def first<T>(…)`: type parameters, erased at run time.
    #[serde(default)]
    pub type_params: Vec<String>,
    pub params: Vec<Parameter>,
    pub return_type: Option<TypeAnnotation>,
    pub body: Body,
    pub span: Span,
}

/// Function parameter.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Parameter {
    pub name: String,
    pub type_annotation: TypeAnnotation,
    pub default_value: Option<Expr>,
    pub span: Span,
    pub is_block_param: bool,
}

/// Class declaration.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ClassDecl {
    pub name: String,
    /// `class Box<T>`: type parameters, erased at run time.
    #[serde(default)]
    pub type_params: Vec<String>,
    pub superclass: Option<String>,
    pub interfaces: Vec<String>,
    pub fields: Vec<FieldDecl>,
    pub methods: Vec<MethodDecl>,
    pub constructor: Option<ConstructorDecl>,
    /// Static initialization block - executed once when the class is defined.
    /// Used for controller configuration (layout, before_action, etc.)
    pub static_block: Option<Vec<Stmt>>,
    /// Class-level statements (e.g., validates(...), before_save(...))
    /// These are executed once when the class is defined.
    pub class_statements: Vec<Stmt>,
    /// Nested classes defined within this class
    pub nested_classes: Vec<ClassDecl>,
    /// `true` when parsed as `module Name … end` (mixin + namespace).
    #[serde(default)]
    pub is_module: bool,
    /// A field-only contract lowered to a frozen ValueObject.
    #[serde(default)]
    pub is_struct: bool,
    /// `abstract class Shape … end`: `Shape.new` raises; a subclass is
    /// instantiated instead.
    #[serde(default)]
    pub is_abstract: bool,
    /// The `abstract def`s of this class, by name. Each is also in `methods`,
    /// with a body that raises, so a subclass that forgot one fails loudly on
    /// both engines. The type checker and the boot check read this list.
    #[serde(default)]
    pub abstract_methods: Vec<String>,
    /// `implements Repo<String>`: the type arguments given to a generic
    /// interface (its name is also in `interfaces`). Only generic ones.
    #[serde(default)]
    pub interface_type_args: Vec<crate::ast::types::GenericType>,
    /// Modules mixed into instances: `include Greetable`.
    #[serde(default)]
    pub includes: Vec<String>,
    /// Modules mixed in as class methods: `extend Greetable`.
    #[serde(default)]
    pub extends: Vec<String>,
    /// `included do … end` bodies — replayed on the including class.
    #[serde(default)]
    pub included_hooks: Vec<Vec<Stmt>>,
    /// `extended do … end` bodies — replayed on the extending class.
    #[serde(default)]
    pub extended_hooks: Vec<Vec<Stmt>>,
    /// Methods from `class_methods do … end` — become class methods on include.
    #[serde(default)]
    pub concern_class_methods: Vec<MethodDecl>,
    /// `invariant("message") { … }` rules: a value object checks them once
    /// constructed (a falsy one throws `InvariantViolation`), a model before
    /// it saves (a falsy one is a validation error).
    #[serde(default)]
    pub invariants: Vec<InvariantDecl>,
    /// `private class Ledger` inside a module: reachable only from code in
    /// that module (its bounded context).
    #[serde(default)]
    pub is_private: bool,
    /// `interface PaymentGateway … end` inside a module: a port of that
    /// bounded context, named `Billing::PaymentGateway` at run time. The
    /// engines declare each one through [`InterfaceDecl::lower_to_class`];
    /// the checker and the linters read them as interfaces.
    #[serde(default)]
    pub nested_interfaces: Vec<InterfaceDecl>,
    /// Set only by [`InterfaceDecl::lower_to_class`]: the class is the
    /// run-time value of an interface (`Op::Interface`), which cannot be
    /// instantiated and whose `interfaces` are the ones it extends.
    #[serde(default)]
    pub is_interface: bool,
    pub span: Span,
}

impl ClassDecl {
    /// What the engines declare inside this class or module: its nested
    /// interfaces (as classes, first, so a sibling class can name one) and
    /// its nested classes. Borrowed when there is no interface.
    pub fn nested_declarations(&self) -> std::borrow::Cow<'_, [ClassDecl]> {
        if self.nested_interfaces.is_empty() {
            return std::borrow::Cow::Borrowed(&self.nested_classes);
        }
        let mut all: Vec<ClassDecl> = self
            .nested_interfaces
            .iter()
            .map(InterfaceDecl::lower_to_class)
            .collect();
        all.extend(self.nested_classes.iter().cloned());
        std::borrow::Cow::Owned(all)
    }
}

/// `invariant("cents must not be negative") { @cents >= 0 }`, optionally
/// about one field: `invariant(:total, "must be positive") { … }`. The block
/// runs with the instance as `this`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InvariantDecl {
    pub field: Option<String>,
    pub message: String,
    pub body: Body,
    pub span: Span,
}

/// Enum declaration: `enum Name { Variant, Payload(field: Type), def method ... }`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EnumDecl {
    pub name: String,
    pub variants: Vec<EnumVariantDecl>,
    /// Instance methods defined in the enum body (the "rich" scope).
    pub methods: Vec<MethodDecl>,
    pub span: Span,
}

/// A single enum variant: a unit variant (`Active`) or one carrying a payload
/// (`Pending(reason: String)`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EnumVariantDecl {
    pub name: String,
    /// Ordered payload fields. Empty for unit variants.
    pub payload: Vec<EnumPayloadField>,
    pub span: Span,
}

/// A field carried by a payload variant: `reason: String` (type optional).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EnumPayloadField {
    pub name: String,
    pub type_annotation: Option<TypeAnnotation>,
    pub span: Span,
}

impl EnumDecl {
    /// Lower this enum into an ordinary class declaration that both execution
    /// engines already know how to run. Pure AST → AST; called on-the-fly at
    /// execution/compile time (the type checker keeps working on the `EnumDecl`).
    ///
    /// - `__variant: String` — instance tag field.
    /// - each **unit** variant → `static const Active = __enum_construct(Name, "Active", {})`
    ///   (a singleton built when the class is defined).
    /// - each **payload** variant → `static def Pending(reason) {
    ///   return __enum_construct(Name, "Pending", { "reason": reason }) }` — a real
    ///   static method, so positional and named construction both work.
    /// - `def variant() { return this.__variant }` — introspection.
    /// - `static const __enum_variants = { "Active": [], "Pending": ["reason"] }` —
    ///   variant → ordered payload field names (drives pattern binding & equality).
    /// - the user's `def`s, copied verbatim.
    pub fn lower_to_class(&self) -> ClassDecl {
        use crate::ast::expr::{Argument, Expr, ExprKind};
        use crate::ast::types::{TypeAnnotation, TypeKind};

        let span = self.span;
        let any_type = || TypeAnnotation::new(TypeKind::Named("Any".to_string()), span);
        // The enum's own type — so variant construction is typed as the enum
        // (enables `.method()` resolution and match-scrutinee typing).
        let enum_type = || TypeAnnotation::new(TypeKind::Named(self.name.clone()), span);
        let var = |name: &str| Expr::new(ExprKind::Variable(name.to_string()), span);
        let str_lit = |s: &str| Expr::new(ExprKind::StringLiteral(s.to_string()), span);

        // __enum_construct(EnumName, "<variant>", <fields-hash>)
        let construct = |variant: &str, fields: Vec<(Expr, Expr)>| {
            Expr::new(
                ExprKind::Call {
                    callee: Box::new(var("__enum_construct")),
                    arguments: vec![
                        Argument::Positional(var(&self.name)),
                        Argument::Positional(str_lit(variant)),
                        Argument::Positional(Expr::new(ExprKind::Hash(fields), span)),
                    ],
                },
                span,
            )
        };

        let mut fields = Vec::new();
        let mut methods = Vec::new();

        // Instance tag field.
        fields.push(FieldDecl {
            visibility: Visibility::Public,
            is_static: false,
            is_const: false,
            name: "__variant".to_string(),
            type_annotation: Some(TypeAnnotation::new(
                TypeKind::Named("String".to_string()),
                span,
            )),
            initializer: None,
            span,
        });

        for variant in &self.variants {
            if variant.payload.is_empty() {
                // Unit variant → static const singleton.
                fields.push(FieldDecl {
                    visibility: Visibility::Public,
                    is_static: true,
                    is_const: true,
                    name: variant.name.clone(),
                    type_annotation: Some(enum_type()),
                    initializer: Some(construct(&variant.name, Vec::new())),
                    span: variant.span,
                });
            } else {
                // Payload variant → static constructor method.
                let params: Vec<Parameter> = variant
                    .payload
                    .iter()
                    .map(|field| Parameter {
                        name: field.name.clone(),
                        type_annotation: field.type_annotation.clone().unwrap_or_else(any_type),
                        default_value: None,
                        span: field.span,
                        is_block_param: false,
                    })
                    .collect();
                let hash_fields: Vec<(Expr, Expr)> = variant
                    .payload
                    .iter()
                    .map(|field| (str_lit(&field.name), var(&field.name)))
                    .collect();
                methods.push(MethodDecl {
                    type_params: Vec::new(),
                    visibility: Visibility::Public,
                    is_static: true,
                    name: variant.name.clone(),
                    params,
                    return_type: Some(enum_type()),
                    body: Body::from(vec![Stmt::new(
                        StmtKind::Return(Some(construct(&variant.name, hash_fields))),
                        variant.span,
                        None,
                    )]),
                    span: variant.span,
                });
            }
        }

        // static const __enum_variants = { "<variant>": [<field names>], ... }
        let variants_meta: Vec<(Expr, Expr)> = self
            .variants
            .iter()
            .map(|variant| {
                let names: Vec<Expr> = variant.payload.iter().map(|f| str_lit(&f.name)).collect();
                (
                    str_lit(&variant.name),
                    Expr::new(ExprKind::Array(names), span),
                )
            })
            .collect();
        fields.push(FieldDecl {
            visibility: Visibility::Public,
            is_static: true,
            is_const: true,
            name: "__enum_variants".to_string(),
            type_annotation: None,
            initializer: Some(Expr::new(ExprKind::Hash(variants_meta), span)),
            span,
        });

        // static def parse(value) { return __enum_from(EnumName, value) }
        // Rebuilds an enum value from its stored DB/JSON shape. (`from` is a
        // reserved keyword, so the factory is named `parse`.)
        methods.push(MethodDecl {
            type_params: Vec::new(),
            visibility: Visibility::Public,
            is_static: true,
            name: "parse".to_string(),
            params: vec![Parameter {
                name: "value".to_string(),
                type_annotation: any_type(),
                default_value: None,
                span,
                is_block_param: false,
            }],
            return_type: Some(enum_type()),
            body: Body::from(vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(
                    ExprKind::Call {
                        callee: Box::new(var("__enum_from")),
                        arguments: vec![
                            Argument::Positional(var(&self.name)),
                            Argument::Positional(var("value")),
                        ],
                    },
                    span,
                ))),
                span,
                None,
            )]),
            span,
        });

        // def variant() { return this.__variant }
        methods.push(MethodDecl {
            type_params: Vec::new(),
            visibility: Visibility::Public,
            is_static: false,
            name: "variant".to_string(),
            params: Vec::new(),
            return_type: Some(TypeAnnotation::new(
                TypeKind::Named("String".to_string()),
                span,
            )),
            body: Body::from(vec![Stmt::new(
                StmtKind::Return(Some(Expr::new(
                    ExprKind::Member {
                        object: Box::new(Expr::new(ExprKind::This, span)),
                        name: "__variant".to_string(),
                    },
                    span,
                ))),
                span,
                None,
            )]),
            span,
        });

        // User-defined behaviour, copied verbatim.
        methods.extend(self.methods.iter().cloned());

        ClassDecl {
            type_params: Vec::new(),
            name: self.name.clone(),
            superclass: None,
            interfaces: Vec::new(),
            fields,
            methods,
            constructor: None,
            static_block: None,
            class_statements: Vec::new(),
            nested_classes: Vec::new(),
            is_module: false,
            is_struct: false,
            is_abstract: false,
            abstract_methods: Vec::new(),
            interface_type_args: Vec::new(),
            includes: Vec::new(),
            extends: Vec::new(),
            included_hooks: Vec::new(),
            extended_hooks: Vec::new(),
            concern_class_methods: Vec::new(),
            invariants: Vec::new(),
            is_private: false,
            nested_interfaces: Vec::new(),
            is_interface: false,
            span,
        }
    }
}

impl InterfaceDecl {
    /// The class an engine declares for this interface: a value named like
    /// one (`Billing::PaymentGateway` inside `module Billing`) that cannot be
    /// instantiated, whose `interfaces` are the ones it extends. Its methods
    /// are signatures only: the checker and the boot check read them from
    /// the declaration, not from this class.
    pub fn lower_to_class(&self) -> ClassDecl {
        ClassDecl {
            type_params: Vec::new(),
            name: self.name.clone(),
            superclass: None,
            interfaces: self.extends.clone(),
            fields: Vec::new(),
            methods: Vec::new(),
            constructor: None,
            static_block: None,
            class_statements: Vec::new(),
            nested_classes: Vec::new(),
            is_module: false,
            is_struct: false,
            is_abstract: false,
            abstract_methods: Vec::new(),
            interface_type_args: Vec::new(),
            includes: Vec::new(),
            extends: Vec::new(),
            included_hooks: Vec::new(),
            extended_hooks: Vec::new(),
            concern_class_methods: Vec::new(),
            invariants: Vec::new(),
            is_private: false,
            nested_interfaces: Vec::new(),
            is_interface: true,
            span: self.span,
        }
    }
}

/// Visibility modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Visibility {
    #[default]
    Public,
    Private,
    Protected,
}

/// Field declaration in a class.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FieldDecl {
    pub visibility: Visibility,
    pub is_static: bool,
    pub is_const: bool,
    pub name: String,
    pub type_annotation: Option<TypeAnnotation>,
    pub initializer: Option<Expr>,
    pub span: Span,
}

/// Method declaration in a class.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MethodDecl {
    pub visibility: Visibility,
    pub is_static: bool,
    pub name: String,
    /// `def map<U>(…)`: type parameters, erased at run time.
    #[serde(default)]
    pub type_params: Vec<String>,
    pub params: Vec<Parameter>,
    pub return_type: Option<TypeAnnotation>,
    pub body: Body,
    pub span: Span,
}

/// Constructor declaration.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ConstructorDecl {
    pub params: Vec<Parameter>,
    pub body: Body,
    pub span: Span,
}

/// Interface declaration.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InterfaceDecl {
    pub name: String,
    /// `interface Repo<T>`: type parameters, read in the signatures.
    #[serde(default)]
    pub type_params: Vec<String>,
    /// `interface Person extends Named, Aged`: their methods are this
    /// interface's too, and a `Person` goes where a `Named` is expected.
    #[serde(default)]
    pub extends: Vec<String>,
    pub methods: Vec<InterfaceMethod>,
    pub span: Span,
}

/// Method signature in an interface.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InterfaceMethod {
    pub name: String,
    pub params: Vec<Parameter>,
    pub return_type: Option<TypeAnnotation>,
    pub span: Span,
}

/// A complete program.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Program {
    pub statements: Vec<Stmt>,
}

impl Program {
    pub fn new(statements: Vec<Stmt>) -> Self {
        Self { statements }
    }
}
