//! Which functions and methods can become kernels, and their typed form.
//!
//! This is its own small type checker rather than a reuse of `src/types/`,
//! because it has to be *sound* where that one is lenient: `Any` and
//! `Unknown` let a program through the checker, and here they would let a
//! wrong machine instruction through. Anything this pass cannot type exactly
//! is refused, and a refused function simply keeps running where it always
//! did.
//!
//! The scoping mirrors the tree-walker, which is the stricter engine: a block
//! opens a scope, a binding made inside it ends with it, and a bare `x = …`
//! updates the nearest visible `x` or else creates one. The VM scopes a
//! function's locals more loosely (a variable first set inside an `if` is
//! still readable after it). Kernels refuse every program where the two
//! readings would differ: a name is only read after an assignment in the same
//! or an enclosing scope, so both engines see the same value.

use std::collections::{HashMap, HashSet};

use super::ir::{ArithOp, CmpKind, CmpOp, Home, KClass, KExpr, KField, KFunc, KIter, KStmt, Ty};
use crate::ast::{
    expr::Argument, BinaryOp, ClassDecl, CompoundOp, Expr, ExprKind, FunctionDecl, MethodDecl,
    Parameter, Program, Stmt, StmtKind, TypeAnnotation, TypeKind, UnaryOp, Visibility,
};

/// The outcome of analysing a program.
pub struct Analysis<'p> {
    /// Kernels, in the order the lowering will define them. A [`KExpr::Call`]
    /// indexes this list.
    pub funcs: Vec<KFunc>,
    /// The declaration each kernel was built from (same order as `funcs`).
    pub decls: Vec<Decl<'p>>,
    /// The classes the method kernels belong to ([`KFunc::class`]).
    pub classes: Vec<KClass>,
    /// Functions that looked like candidates and were turned down, with why.
    pub refusals: Vec<Refusal>,
}

#[derive(Debug, Clone)]
pub struct Refusal {
    pub name: String,
    pub line: u32,
    pub reason: String,
}

/// Most parameters a kernel takes: the engines hand the arguments over in a
/// fixed array on the stack.
pub const MAX_ARGS: usize = 16;

/// Most fields of a class its kernels can use, for the same reason. The ones
/// declared after them are out of a kernel's reach.
pub const MAX_FIELDS: usize = 32;

/// What a kernel is built from: a top-level `def`, or a method of a top-level
/// class.
#[derive(Debug, Clone, Copy)]
pub enum Decl<'p> {
    Function(&'p FunctionDecl),
    Method(&'p MethodDecl),
}

impl<'p> Decl<'p> {
    pub fn name(self) -> &'p str {
        match self {
            Decl::Function(decl) => &decl.name,
            Decl::Method(decl) => &decl.name,
        }
    }

    fn params(self) -> &'p [Parameter] {
        match self {
            Decl::Function(decl) => &decl.params,
            Decl::Method(decl) => &decl.params,
        }
    }

    fn return_type(self) -> Option<&'p TypeAnnotation> {
        match self {
            Decl::Function(decl) => decl.return_type.as_ref(),
            Decl::Method(decl) => decl.return_type.as_ref(),
        }
    }

    fn body(self) -> &'p [Stmt] {
        match self {
            Decl::Function(decl) => &decl.body,
            Decl::Method(decl) => &decl.body,
        }
    }

    fn line(self) -> u32 {
        match self {
            Decl::Function(decl) => decl.span.line,
            Decl::Method(decl) => decl.span.line,
        }
    }

    /// The declaration's address, which is how the compiler finds its kernel.
    pub fn address(self) -> usize {
        match self {
            Decl::Function(decl) => decl as *const FunctionDecl as usize,
            Decl::Method(decl) => decl as *const MethodDecl as usize,
        }
    }
}

struct Candidate<'p> {
    decl: Decl<'p>,
    home: Home,
    params: Vec<Ty>,
    ret: Ty,
}

/// A class whose methods may become kernels.
struct ClassInfo<'p> {
    decl: &'p ClassDecl,
    /// The fields a kernel can use: typed as a kernel sees them, neither
    /// `static` nor `const`. None in a class whose instances may hold others
    /// ([`plain_class`]).
    fields: Vec<KField>,
}

/// What the names a program does not declare itself stand for.
pub struct Names<'a> {
    /// Whether a name is bound before the program runs: a builtin function or
    /// class, a global of an application's other files.
    pub is_bound: &'a dyn Fn(&str) -> bool,
    /// Whether a bare assignment to such a name, in a function, is made to
    /// that global instead of declaring a local.
    pub is_assigned: &'a dyn Fn(&str) -> bool,
}

impl ClassInfo<'_> {
    fn declares_field(&self, name: &str) -> bool {
        self.decl.fields.iter().any(|field| field.name == name)
    }
}

/// Analyse `program`, given what the names it does not declare stand for.
pub fn analyze<'p>(program: &'p Program, names: &Names<'_>) -> Analysis<'p> {
    let mut top_level: Vec<&'p Stmt> = Vec::new();
    for stmt in &program.statements {
        flatten_export(stmt, &mut top_level);
    }

    // Every name the program can bind at the top level. A kernel must neither
    // assign one (the engines would write the global) nor be one of them under
    // two definitions.
    let mut def_counts: HashMap<&str, usize> = HashMap::new();
    let mut class_counts: HashMap<&str, usize> = HashMap::new();
    let mut globals: HashSet<String> = HashSet::new();
    let mut other_bindings: HashSet<String> = HashSet::new();
    for stmt in &top_level {
        if let StmtKind::Function(decl) = &stmt.kind {
            *def_counts.entry(decl.name.as_str()).or_default() += 1;
            globals.insert(decl.name.clone());
        } else {
            if let StmtKind::Class(decl) = &stmt.kind {
                *class_counts.entry(decl.name.as_str()).or_default() += 1;
            }
            collect_bound_names(stmt, &mut other_bindings);
        }
    }
    globals.extend(other_bindings.iter().cloned());

    let mut refusals = Vec::new();
    let mut candidates: Vec<Candidate<'p>> = Vec::new();
    let mut classes: Vec<ClassInfo<'p>> = Vec::new();
    for stmt in &top_level {
        match &stmt.kind {
            StmtKind::Function(function) => {
                let decl = Decl::Function(function);
                match signature(decl) {
                    Ok(None) => {}
                    Ok(Some((params, ret))) => {
                        if def_counts.get(decl.name()).copied().unwrap_or(0) > 1 {
                            refusals.push(refusal(decl, None, "defined more than once".into()));
                        } else if other_bindings.contains(decl.name()) {
                            refusals.push(refusal(
                                decl,
                                None,
                                "the name is also bound by something other than this def".into(),
                            ));
                        } else {
                            candidates.push(Candidate {
                                decl,
                                home: Home::TopLevel,
                                params,
                                ret,
                            });
                        }
                    }
                    Err(reason) => refusals.push(refusal(decl, None, reason)),
                }
            }
            StmtKind::Class(class) => {
                let reopened = class_counts.get(class.name.as_str()).copied() != Some(1)
                    || def_counts.contains_key(class.name.as_str());
                if !reopened {
                    class_candidates(class, &mut classes, &mut candidates, &mut refusals);
                }
            }
            _ => {}
        }
    }

    // A candidate is out when its body cannot be typed, or when it calls one
    // that is out. Repeat until nothing changes, reusing the final pass's
    // typed `KFunc`s instead of re-typing everything once more.
    let mut alive = vec![true; candidates.len()];
    let mut typed_funcs: Vec<Option<KFunc>> = vec![None; candidates.len()];
    loop {
        let index = alive_index(&candidates, &alive);
        let mut changed = false;
        for (i, candidate) in candidates.iter().enumerate() {
            if !alive[i] {
                continue;
            }
            match type_function(candidate, &classes, &index, &globals, names) {
                Ok(func) => typed_funcs[i] = Some(func),
                Err(reason) => {
                    alive[i] = false;
                    typed_funcs[i] = None;
                    changed = true;
                    let class = home_class(candidate.home, &classes);
                    refusals.push(refusal(candidate.decl, class, reason));
                }
            }
        }
        if !changed {
            break;
        }
    }

    let mut funcs = Vec::new();
    let mut decls = Vec::new();
    for (i, (candidate, func)) in candidates.iter().zip(typed_funcs).enumerate() {
        if alive[i] {
            if let Some(func) = func {
                funcs.push(func);
                decls.push(candidate.decl);
            }
        }
    }

    let classes = classes
        .into_iter()
        .map(|info| KClass {
            name: info.decl.name.clone(),
            fields: info.fields,
        })
        .collect();

    Analysis {
        funcs,
        decls,
        classes,
        refusals,
    }
}

/// `solve`, `Sudoku#solve` for a method, `Price.of` for a static.
fn display_name(decl: Decl<'_>, class: Option<&str>) -> String {
    match (class, decl) {
        (Some(class), Decl::Method(method)) if method.is_static => {
            format!("{class}.{}", method.name)
        }
        (Some(class), _) => format!("{class}#{}", decl.name()),
        (None, _) => decl.name().to_string(),
    }
}

/// The name of the class `home` is in.
fn home_class<'p>(home: Home, classes: &[ClassInfo<'p>]) -> Option<&'p str> {
    match home {
        Home::TopLevel => None,
        Home::Instance(class) | Home::Static(class) => {
            Some(classes[class as usize].decl.name.as_str())
        }
    }
}

fn refusal(decl: Decl<'_>, class: Option<&str>, reason: String) -> Refusal {
    Refusal {
        name: display_name(decl, class),
        line: decl.line(),
        reason,
    }
}

/// A class whose instances hold just the fields it declares and whose methods
/// are just the ones it spells out. An ancestor, a mixin or a class-level
/// statement can add to either, in ways only the running program knows.
fn plain_class(class: &ClassDecl) -> bool {
    class.superclass.is_none()
        && !class.is_module
        && !class.is_struct
        && !class.is_abstract
        && class.includes.is_empty()
        && class.extends.is_empty()
        && class.included_hooks.is_empty()
        && class.class_statements.is_empty()
}

/// The methods of `class` typed like kernels, with the class they belong to.
/// Its instances' methods only when the class is a [`plain_class`]; a static
/// has no field to look at, and which one a call reaches is asked each time.
fn class_candidates<'p>(
    class: &'p ClassDecl,
    classes: &mut Vec<ClassInfo<'p>>,
    candidates: &mut Vec<Candidate<'p>>,
    refusals: &mut Vec<Refusal>,
) {
    let index = classes.len() as u32;
    let mut found = Vec::new();
    let plain = plain_class(class);
    for method in class.methods.iter().filter(|m| m.is_static || plain) {
        let decl = Decl::Method(method);
        let twice = class
            .methods
            .iter()
            .filter(|other| other.name == method.name && other.is_static == method.is_static)
            .count()
            > 1;
        let home = if method.is_static {
            Home::Static(index)
        } else {
            Home::Instance(index)
        };
        let refused = match signature(decl) {
            Ok(None) => continue,
            Ok(Some(_)) if twice => "defined more than once".to_string(),
            Ok(Some((params, _))) if method.is_static && params.is_empty() => continue,
            Ok(Some(_)) if class.fields.iter().any(|field| field.name == method.name) => {
                "has the name of a field".to_string()
            }
            // `Price.new(…)` builds an object whatever `static def new` says.
            Ok(Some(_)) if method.is_static && method.name == "new" => {
                "is the class's `new`".to_string()
            }
            Ok(Some((params, ret))) => {
                found.push(Candidate {
                    decl,
                    home,
                    params,
                    ret,
                });
                continue;
            }
            Err(reason) => reason,
        };
        refusals.push(refusal(decl, Some(&class.name), refused));
    }
    if found.is_empty() {
        return;
    }
    let mut fields: Vec<KField> = Vec::new();
    for field in class.fields.iter().filter(|_| plain) {
        let declared_twice = class
            .fields
            .iter()
            .filter(|other| other.name == field.name)
            .count()
            > 1;
        let ty = field
            .type_annotation
            .as_ref()
            .and_then(|annotation| Ty::from_type(&annotation.kind));
        if let (Some(ty), false, false, false) =
            (ty, field.is_static, field.is_const, declared_twice)
        {
            fields.push(KField {
                name: field.name.clone(),
                ty,
            });
        }
    }
    fields.truncate(MAX_FIELDS);
    classes.push(ClassInfo {
        decl: class,
        fields,
    });
    candidates.append(&mut found);
}

fn flatten_export<'p>(stmt: &'p Stmt, out: &mut Vec<&'p Stmt>) {
    match &stmt.kind {
        StmtKind::Export(inner) => flatten_export(inner, out),
        _ => out.push(stmt),
    }
}

/// Names a top-level statement can bind, looking through blocks and control
/// flow but not into function or class bodies.
fn collect_bound_names(stmt: &Stmt, names: &mut HashSet<String>) {
    match &stmt.kind {
        StmtKind::Let { name, .. } | StmtKind::Const { name, .. } => {
            names.insert(name.clone());
        }
        StmtKind::Function(decl) => {
            names.insert(decl.name.clone());
        }
        StmtKind::Class(decl) => {
            names.insert(decl.name.clone());
        }
        StmtKind::Enum(decl) => {
            names.insert(decl.name.clone());
        }
        StmtKind::Interface(decl) => {
            names.insert(decl.name.clone());
        }
        StmtKind::Import(import) => match &import.specifier {
            crate::ast::ImportSpecifier::All => {}
            crate::ast::ImportSpecifier::Named(items) => {
                for item in items {
                    names.insert(item.alias.clone().unwrap_or_else(|| item.name.clone()));
                }
            }
            crate::ast::ImportSpecifier::Namespace(name) => {
                names.insert(name.clone());
            }
        },
        StmtKind::Export(inner) => collect_bound_names(inner, names),
        StmtKind::Expression(expr)
        | StmtKind::Defer { action: expr, .. }
        | StmtKind::Throw(expr)
        | StmtKind::Return(Some(expr)) => collect_assigned_names(expr, names),
        StmtKind::Block(stmts) => {
            for s in stmts {
                collect_bound_names(s, names);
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
            collect_assigned_names(condition, names);
            collect_bound_names(then_branch, names);
            if let Some(other) = else_branch {
                collect_bound_names(other, names);
            }
        }
        StmtKind::Case {
            subject,
            whens,
            else_branch,
        } => {
            if let Some(e) = subject {
                collect_assigned_names(e, names);
            }
            for when in whens {
                for pattern in &when.patterns {
                    collect_assigned_names(pattern, names);
                }
                collect_bound_names(&when.body, names);
            }
            if let Some(other) = else_branch {
                collect_bound_names(other, names);
            }
        }
        StmtKind::While { condition, body } => {
            collect_assigned_names(condition, names);
            collect_bound_names(body, names);
        }
        StmtKind::For {
            variable,
            index_variable,
            iterable,
            body,
        } => {
            names.insert(variable.clone());
            if let Some(index) = index_variable {
                names.insert(index.clone());
            }
            collect_assigned_names(iterable, names);
            collect_bound_names(body, names);
        }
        StmtKind::Try {
            try_block,
            catch_clauses,
            finally_block,
        } => {
            collect_bound_names(try_block, names);
            for clause in catch_clauses {
                if let Some(var) = &clause.var_name {
                    names.insert(var.clone());
                }
                collect_bound_names(&clause.body, names);
            }
            if let Some(finally) = finally_block {
                collect_bound_names(finally, names);
            }
        }
        StmtKind::Return(None) | StmtKind::Break => {}
    }
}

/// Assignment targets inside a top-level expression. Conservative: any
/// `name = …` or `name op= …` that is not inside a lambda body counts.
fn collect_assigned_names(expr: &Expr, names: &mut HashSet<String>) {
    match &expr.kind {
        ExprKind::Assign { target, value } => {
            if let ExprKind::Variable(name) = &target.kind {
                names.insert(name.clone());
            }
            collect_assigned_names(value, names);
        }
        ExprKind::CompoundAssign { target, value, .. } => {
            if let ExprKind::Variable(name) = &target.kind {
                names.insert(name.clone());
            }
            collect_assigned_names(value, names);
        }
        ExprKind::Binary { left, right, .. }
        | ExprKind::LogicalAnd { left, right }
        | ExprKind::LogicalOr { left, right }
        | ExprKind::NullishCoalescing { left, right }
        | ExprKind::Pipeline { left, right } => {
            collect_assigned_names(left, names);
            collect_assigned_names(right, names);
        }
        ExprKind::Unary { operand, .. } | ExprKind::Grouping(operand) => {
            collect_assigned_names(operand, names)
        }
        ExprKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            collect_assigned_names(condition, names);
            collect_assigned_names(then_branch, names);
            if let Some(other) = else_branch {
                collect_assigned_names(other, names);
            }
        }
        ExprKind::Call { callee, arguments } => {
            collect_assigned_names(callee, names);
            for arg in arguments {
                match arg {
                    Argument::Positional(e) | Argument::Block(e) => {
                        collect_assigned_names(e, names)
                    }
                    Argument::Named(named) => collect_assigned_names(&named.value, names),
                }
            }
        }
        ExprKind::Block(stmts) => {
            for s in stmts {
                collect_bound_names(s, names);
            }
        }
        _ => {}
    }
}

/// `Ok(None)`: not even a candidate (an untyped helper, the common case, which
/// is not worth a log line). `Err`: typed like a kernel, but not one.
fn signature(decl: Decl<'_>) -> Result<Option<(Vec<Ty>, Ty)>, String> {
    let Some(ret_ann) = decl.return_type() else {
        return Ok(None);
    };
    let mut params = Vec::with_capacity(decl.params().len());
    for param in decl.params() {
        let Some(ty) = Ty::from_type(&param.type_annotation.kind) else {
            // Unannotated parameters are `Any` to the parser: an ordinary
            // dynamic function, not a refused kernel.
            return Ok(None);
        };
        if param.default_value.is_some() {
            return Err(format!("parameter `{}` has a default value", param.name));
        }
        if param.is_block_param {
            return Err(format!("parameter `{}` is a block parameter", param.name));
        }
        params.push(ty);
    }
    let Some(ret) = Ty::from_type(&ret_ann.kind) else {
        if params.is_empty() {
            return Ok(None);
        }
        return Err(format!(
            "returns {ret_ann}, not Int, Float, Bool or an array of one"
        ));
    };
    if params.len() > MAX_ARGS {
        return Err(format!("has more than {MAX_ARGS} parameters"));
    }
    if params.is_empty() && matches!(decl, Decl::Function(_)) {
        // A kernel with no inputs is a constant; not worth compiling. A
        // method has its fields.
        return Ok(None);
    }
    Ok(Some((params, ret)))
}

/// (home, name) → (kernel index among the alive, parameter types, return
/// type).
type Index<'p> = HashMap<(Home, &'p str), (u32, &'p [Ty], Ty)>;

fn alive_index<'p>(candidates: &'p [Candidate<'p>], alive: &[bool]) -> Index<'p> {
    let mut index = HashMap::new();
    let mut next = 0u32;
    for (i, candidate) in candidates.iter().enumerate() {
        if alive[i] {
            index.insert(
                (candidate.home, candidate.decl.name()),
                (next, candidate.params.as_slice(), candidate.ret),
            );
            next += 1;
        }
    }
    index
}

fn type_function(
    candidate: &Candidate<'_>,
    classes: &[ClassInfo<'_>],
    index: &Index<'_>,
    globals: &HashSet<String>,
    names: &Names<'_>,
) -> Result<KFunc, String> {
    let decl = candidate.decl;
    if decl.body().is_empty() {
        return Err("the body is empty".into());
    }
    let mut typer = Typer {
        index,
        home: candidate.home,
        classes,
        globals,
        names,
        ret: candidate.ret,
        scopes: vec![HashMap::new()],
        slots: Vec::new(),
        loop_depth: 0,
        in_block: false,
        callees: Vec::new(),
        reads: Vec::new(),
        writes: Vec::new(),
        implicit: Vec::new(),
        calls_own: false,
        has_loop: false,
        uses_builtins: false,
    };
    for (param, ty) in decl.params().iter().zip(&candidate.params) {
        if typer.scopes[0].contains_key(&param.name) {
            return Err(format!("parameter `{}` appears twice", param.name));
        }
        typer.bind(&param.name, *ty);
    }
    let body = typer.block(decl.body())?;
    typer.check_tail(&body)?;
    Ok(KFunc {
        name: display_name(decl, home_class(candidate.home, classes)),
        home: candidate.home,
        params: candidate.params.clone(),
        ret: candidate.ret,
        slots: typer.slots,
        body,
        callees: sorted(typer.callees),
        reads: sorted(typer.reads),
        writes: sorted(typer.writes),
        implicit: typer.implicit,
        calls_own: typer.calls_own,
        has_loop: typer.has_loop,
        uses_builtins: typer.uses_builtins,
        line: decl.line(),
    })
}

fn sorted(mut items: Vec<u32>) -> Vec<u32> {
    items.sort_unstable();
    items.dedup();
    items
}

struct Typer<'a> {
    index: &'a Index<'a>,
    /// Where the `def` being typed is.
    home: Home,
    classes: &'a [ClassInfo<'a>],
    globals: &'a HashSet<String>,
    names: &'a Names<'a>,
    ret: Ty,
    scopes: Vec<HashMap<String, u32>>,
    slots: Vec<Ty>,
    /// Loops around the code being typed that `break` and `next` may reach.
    loop_depth: u32,
    /// Inside a block, where `return` leaves the block and not the function.
    in_block: bool,
    callees: Vec<u32>,
    reads: Vec<u32>,
    writes: Vec<u32>,
    implicit: Vec<String>,
    calls_own: bool,
    has_loop: bool,
    uses_builtins: bool,
}

impl<'a> Typer<'a> {
    /// The class whose fields `@name` reads: an instance method's.
    fn class(&self) -> Option<&'a ClassInfo<'a>> {
        match self.home {
            Home::Instance(class) => self.classes.get(class as usize),
            Home::TopLevel | Home::Static(_) => None,
        }
    }

    fn bind(&mut self, name: &str, ty: Ty) -> u32 {
        let slot = self.slots.len() as u32;
        self.slots.push(ty);
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), slot);
        }
        slot
    }

    fn lookup(&self, name: &str) -> Option<u32> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }

    /// Statements of a body or a block, in a fresh scope.
    fn block(&mut self, stmts: &[Stmt]) -> Result<Vec<KStmt>, String> {
        self.scopes.push(HashMap::new());
        let result = self.stmts(stmts);
        self.scopes.pop();
        result
    }

    fn stmts(&mut self, stmts: &[Stmt]) -> Result<Vec<KStmt>, String> {
        let mut out = Vec::with_capacity(stmts.len());
        for stmt in stmts {
            self.stmt(stmt, &mut out)?;
        }
        Ok(out)
    }

    /// A branch or a loop body. A `Block` is its own scope already; a single
    /// statement (a postfix `if`'s body) runs in the enclosing environment in
    /// the tree-walker, but only sometimes, so a binding it makes is not
    /// readable afterwards here either.
    fn branch(&mut self, stmt: &Stmt) -> Result<Vec<KStmt>, String> {
        match &stmt.kind {
            StmtKind::Block(stmts) => self.block(stmts),
            _ => self.block(std::slice::from_ref(stmt)),
        }
    }

    fn stmt(&mut self, stmt: &Stmt, out: &mut Vec<KStmt>) -> Result<(), String> {
        let line = stmt.span.line;
        match &stmt.kind {
            StmtKind::Expression(expr) if self.is_next(expr) => {
                if self.loop_depth == 0 {
                    return Err(format!("`next` outside a loop (line {line})"));
                }
                out.push(KStmt::Next);
            }
            StmtKind::Expression(expr) => match self.block_loop(expr)? {
                Some(each) => out.push(each),
                None => {
                    let e = self.value(expr)?;
                    out.push(KStmt::Expr(e));
                }
            },
            StmtKind::Let {
                name,
                type_annotation,
                initializer,
            } => {
                let Some(init) = initializer else {
                    return Err(format!("`let {name}` without a value (line {line})"));
                };
                if self.lookup(name).is_some() {
                    return Err(format!("`let {name}` shadows a variable (line {line})"));
                }
                let value = self.value(init)?;
                let ty = value.ty().expect("value() returns typed expressions");
                if let Some(ann) = type_annotation {
                    let declared = match &ann.kind {
                        TypeKind::Named(n) => Ty::from_annotation(n),
                        _ => None,
                    };
                    if declared != Some(ty) {
                        return Err(format!(
                            "`let {name}: {ann}` is given {} (line {line})",
                            ty.a()
                        ));
                    }
                }
                // No global check here, unlike a bare assignment: `let` makes
                // a local in both engines even when a global has the name.
                let slot = self.bind(name, ty);
                out.push(KStmt::Nothing(Box::new(KStmt::Expr(KExpr::Assign(
                    slot,
                    Box::new(value),
                    ty,
                )))));
            }
            StmtKind::Block(stmts) => {
                // Flattened: the slots are already resolved, and the block's
                // last statement stays the body's last statement.
                let inner = self.block(stmts)?;
                out.extend(inner);
            }
            StmtKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond = self.expr(condition)?;
                out.push(self.if_stmt(cond, then_branch, else_branch.as_deref())?);
            }
            StmtKind::Unless {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond = KExpr::Not(Box::new(self.expr(condition)?));
                out.push(self.if_stmt(cond, then_branch, else_branch.as_deref())?);
            }
            StmtKind::While { condition, body } => {
                let cond = self.expr(condition)?;
                self.loop_depth += 1;
                let body = self.branch(body);
                self.loop_depth -= 1;
                self.has_loop = true;
                out.push(KStmt::While { cond, body: body? });
            }
            StmtKind::For {
                variable,
                index_variable,
                iterable,
                body,
            } => {
                let iter = self.iterable(iterable)?;
                self.scopes.push(HashMap::new());
                let slot = self.bind(variable, iter_ty(&iter));
                let index_slot = index_variable.as_ref().map(|name| self.bind(name, Ty::Int));
                self.loop_depth += 1;
                let body = self.branch(body);
                self.loop_depth -= 1;
                self.scopes.pop();
                self.has_loop = true;
                out.push(KStmt::For {
                    slot,
                    index_slot,
                    iter,
                    body: body?,
                    block: false,
                });
            }
            StmtKind::Break => {
                if self.loop_depth == 0 {
                    return Err(format!("`break` outside a loop (line {line})"));
                }
                out.push(KStmt::Break);
            }
            StmtKind::Return(_) if self.in_block => {
                return Err(format!("`return` inside a block (line {line})"));
            }
            StmtKind::Return(Some(expr)) => {
                let value = self.value(expr)?;
                let ty = value.ty().expect("typed");
                if ty != self.ret {
                    return Err(format!(
                        "returns {} where {} is declared (line {line})",
                        ty.a(),
                        self.ret.name()
                    ));
                }
                out.push(KStmt::Return(value));
            }
            StmtKind::Return(None) => {
                return Err(format!("`return` without a value (line {line})"));
            }
            other => return Err(format!("{} (line {line})", describe_stmt(other))),
        }
        Ok(())
    }

    fn if_stmt(
        &mut self,
        cond: KExpr,
        then_branch: &Stmt,
        else_branch: Option<&Stmt>,
    ) -> Result<KStmt, String> {
        let then = self.branch(then_branch)?;
        let otherwise = match else_branch {
            Some(other) => self.branch(other)?,
            None => Vec::new(),
        };
        Ok(KStmt::If {
            cond,
            then,
            otherwise,
            has_else: else_branch.is_some(),
        })
    }

    /// The body's value is its last statement's. Every way out must carry the
    /// declared type, or the engines disagree on what happens (the
    /// tree-walker raises, the VM returns the value as is), and a kernel must
    /// match both. A path that falls off the end is fine: the lowering
    /// declines it, and the engine does whatever it does today.
    fn check_tail(&self, body: &[KStmt]) -> Result<(), String> {
        let Some(last) = body.last() else {
            return Ok(());
        };
        match last {
            KStmt::Expr(e) => {
                let ty = e.ty().expect("typed");
                if ty != self.ret {
                    return Err(format!(
                        "its last expression is {} where {} is declared",
                        ty.a(),
                        self.ret.name()
                    ));
                }
                Ok(())
            }
            KStmt::If {
                then, otherwise, ..
            } => {
                self.check_tail(then)?;
                self.check_tail(otherwise)
            }
            KStmt::While { .. }
            | KStmt::For { .. }
            | KStmt::Break
            | KStmt::Next
            | KStmt::Return(_)
            | KStmt::Nothing(_) => Ok(()),
        }
    }

    /// A bare assignment to a name the program binds at the top level writes
    /// that global, and so does one to a global of an application's other files.
    /// A builtin's name (`column`, `print`) is just a local inside a function,
    /// but for the two the VM compiles by name.
    fn check_assignable_name(&self, name: &str, line: u32) -> Result<(), String> {
        if self.globals.contains(name)
            || matches!(name, "next" | "debug")
            || (self.names.is_assigned)(name)
        {
            return Err(format!(
                "assigns `{name}`, which names a global (line {line})"
            ));
        }
        Ok(())
    }

    /// An expression whose value is used.
    fn value(&mut self, expr: &Expr) -> Result<KExpr, String> {
        let e = self.expr(expr)?;
        if e.ty().is_none() {
            return Err(format!(
                "`&&`/`||` mixes types where its value is used (line {})",
                expr.span.line
            ));
        }
        Ok(e)
    }

    /// Any expression. Its type may be missing (`&&`/`||` over two types),
    /// which is fine where only its truthiness is read: callers that use the
    /// value go through [`Self::value`].
    fn expr(&mut self, expr: &Expr) -> Result<KExpr, String> {
        let line = expr.span.line;
        Ok(match &expr.kind {
            ExprKind::IntLiteral(n) => KExpr::Int(*n),
            ExprKind::FloatLiteral(f) => KExpr::Float(*f),
            ExprKind::BoolLiteral(b) => KExpr::Bool(*b),
            ExprKind::Grouping(inner) => self.expr(inner)?,
            ExprKind::Variable(name) => match self.lookup(name) {
                Some(slot) => KExpr::Local(slot, self.slots[slot as usize]),
                None => {
                    return Err(format!(
                        "reads `{name}`, which is not a local (line {line})"
                    ))
                }
            },
            ExprKind::Binary {
                left,
                operator,
                right,
            } => {
                let l = self.value(left)?;
                let r = self.value(right)?;
                self.binary(*operator, l, r, line)?
            }
            ExprKind::Unary { operator, operand } => match operator {
                UnaryOp::Negate => {
                    let e = self.value(operand)?;
                    let ty = e.ty().expect("typed");
                    if !ty.is_numeric() {
                        return Err(format!("negates {} (line {line})", ty.a()));
                    }
                    KExpr::Neg(Box::new(e), ty)
                }
                UnaryOp::Not => KExpr::Not(Box::new(self.expr(operand)?)),
            },
            ExprKind::LogicalAnd { left, right } | ExprKind::LogicalOr { left, right } => {
                let l = self.expr(left)?;
                let r = self.expr(right)?;
                let ty = match (l.ty(), r.ty()) {
                    (Some(a), Some(b)) if a == b => Some(a),
                    _ => None,
                };
                if matches!(expr.kind, ExprKind::LogicalAnd { .. }) {
                    KExpr::And(Box::new(l), Box::new(r), ty)
                } else {
                    KExpr::Or(Box::new(l), Box::new(r), ty)
                }
            }
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let Some(else_branch) = else_branch else {
                    return Err(format!(
                        "a conditional expression without `else` (line {line})"
                    ));
                };
                let cond = self.expr(condition)?;
                let then = self.value(then_branch)?;
                let otherwise = self.value(else_branch)?;
                let (a, b) = (then.ty().expect("typed"), otherwise.ty().expect("typed"));
                if a != b {
                    return Err(format!(
                        "a conditional expression yields {} or {} (line {line})",
                        a.name(),
                        b.name()
                    ));
                }
                KExpr::Select {
                    cond: Box::new(cond),
                    then: Box::new(then),
                    otherwise: Box::new(otherwise),
                    ty: a,
                }
            }
            ExprKind::Call { callee, arguments } => self.call(callee, arguments, line)?,
            ExprKind::Assign { target, value } => self.assign(target, value, line)?,
            ExprKind::CompoundAssign {
                target,
                operator,
                value,
            } => self.update(target, *operator, value, line)?,
            ExprKind::Index { object, index } => {
                let (array, index, ty) = self.cell(object, index, line)?;
                KExpr::Index {
                    array: Box::new(array),
                    index: Box::new(index),
                    ty,
                }
            }
            ExprKind::Member { object, name } => match &object.kind {
                ExprKind::This => self.own_member(name, line)?,
                _ => self.builtin_method(object, name, &[], line)?,
            },
            other => return Err(format!("{} (line {line})", describe_expr(other))),
        })
    }

    /// `x = e`, `@x = e` and `xs[i] = e`.
    fn assign(&mut self, target: &Expr, value: &Expr, line: u32) -> Result<KExpr, String> {
        match &target.kind {
            ExprKind::Variable(name) => {
                let value = self.value(value)?;
                let ty = value.typed();
                let slot = match self.lookup(name) {
                    Some(slot) => {
                        let existing = self.slots[slot as usize];
                        if existing != ty {
                            return Err(format!(
                                "`{name}` holds {} and is assigned {} (line {line})",
                                existing.a(),
                                ty.a()
                            ));
                        }
                        slot
                    }
                    None => {
                        self.check_assignable_name(name, line)?;
                        self.bind(name, ty)
                    }
                };
                Ok(KExpr::Assign(slot, Box::new(value), ty))
            }
            ExprKind::Member { object, name } if matches!(object.kind, ExprKind::This) => {
                let (field, declared) = self.own_field(name, line)?;
                if declared.is_array() {
                    return Err(format!(
                        "puts another array in the field `@{name}` (line {line})"
                    ));
                }
                let value = self.value(value)?;
                self.check_stored(name, declared, value.typed(), line)?;
                self.writes.push(field);
                Ok(KExpr::SetField(field, Box::new(value), declared))
            }
            ExprKind::Index { object, index } => {
                let (array, index, ty) = self.cell(object, index, line)?;
                let value = self.value(value)?;
                check_cell(ty, value.typed(), line)?;
                Ok(KExpr::SetIndex {
                    array: Box::new(array),
                    index: Box::new(index),
                    value: Box::new(value),
                    ty,
                })
            }
            _ => Err(format!(
                "assigns something other than a variable, a field or a cell (line {line})"
            )),
        }
    }

    /// `x += e`, `@x += e` and `xs[i] += e`. All three read what they update
    /// before they evaluate `e`, as the bytecode does.
    fn update(
        &mut self,
        target: &Expr,
        operator: CompoundOp,
        value: &Expr,
        line: u32,
    ) -> Result<KExpr, String> {
        let op = match operator {
            CompoundOp::Add => BinaryOp::Add,
            CompoundOp::Subtract => BinaryOp::Subtract,
            CompoundOp::Multiply => BinaryOp::Multiply,
            CompoundOp::Divide => BinaryOp::Divide,
            CompoundOp::Modulo => BinaryOp::Modulo,
            _ => {
                return Err(format!(
                    "uses a short-circuit assignment operator (line {line})"
                ))
            }
        };
        match &target.kind {
            ExprKind::Variable(name) => {
                let Some(slot) = self.lookup(name) else {
                    return Err(format!(
                        "updates `{name}`, which is not a local (line {line})"
                    ));
                };
                let held = self.slots[slot as usize];
                let rhs = self.value(value)?;
                let result = self.binary(op, KExpr::Local(slot, held), rhs, line)?;
                self.check_updated(name, held, result.typed(), line)?;
                Ok(KExpr::Assign(slot, Box::new(result), held))
            }
            ExprKind::Member { object, name } if matches!(object.kind, ExprKind::This) => {
                let (field, held) = self.own_field(name, line)?;
                let rhs = self.value(value)?;
                let result = self.binary(op, KExpr::Field(field, held), rhs, line)?;
                self.check_updated(&format!("@{name}"), held, result.typed(), line)?;
                self.writes.push(field);
                Ok(KExpr::SetField(field, Box::new(result), held))
            }
            ExprKind::Index { object, index } => {
                let (array, index, ty) = self.cell(object, index, line)?;
                // The engine evaluates `xs[i]` twice, once to read the cell
                // and once to write it: a call in there runs twice.
                if !array.has_no_effect() || !index.has_no_effect() {
                    return Err(format!(
                        "updates a cell whose index has an effect (line {line})"
                    ));
                }
                let value = self.value(value)?;
                // Only its type matters here: the cell stands for itself.
                let sample = match ty {
                    Ty::Int => KExpr::Int(0),
                    Ty::Float => KExpr::Float(0.0),
                    _ => KExpr::Bool(false),
                };
                let KExpr::Arith {
                    op, right, ty: out, ..
                } = self.binary(op, sample, value, line)?
                else {
                    return Err(format!("updates a cell with a comparison (line {line})"));
                };
                self.check_updated("a cell", ty, out, line)?;
                Ok(KExpr::UpdateIndex {
                    array: Box::new(array),
                    index: Box::new(index),
                    op,
                    value: right,
                    ty,
                })
            }
            _ => Err(format!(
                "assigns something other than a variable, a field or a cell (line {line})"
            )),
        }
    }

    fn check_updated(&self, what: &str, held: Ty, out: Ty, line: u32) -> Result<(), String> {
        if held == out {
            return Ok(());
        }
        Err(format!(
            "`{what}` holds {} and is updated to {} (line {line})",
            held.a(),
            out.a()
        ))
    }

    fn check_stored(&self, name: &str, declared: Ty, got: Ty, line: u32) -> Result<(), String> {
        if declared == got {
            return Ok(());
        }
        Err(format!(
            "`@{name}` holds {} and is assigned {} (line {line})",
            declared.a(),
            got.a()
        ))
    }

    /// The array and the index of `object[index]`, and what its cells hold.
    fn cell(
        &mut self,
        object: &Expr,
        index: &Expr,
        line: u32,
    ) -> Result<(KExpr, KExpr, Ty), String> {
        let array = self.value(object)?;
        let Some(ty) = array.typed().cell() else {
            return Err(format!("indexes {} (line {line})", array.typed().a()));
        };
        let index = self.value(index)?;
        if index.typed() != Ty::Int {
            return Err(format!(
                "indexes an array with {} (line {line})",
                index.typed().a()
            ));
        }
        Ok((array, index, ty))
    }

    /// The field `@name`: its place in the class's kernel fields and its type.
    fn own_field(&mut self, name: &str, line: u32) -> Result<(u32, Ty), String> {
        let Some(class) = self.class() else {
            let place = match self.home {
                Home::Static(_) => "in a static method",
                _ => "outside a method",
            };
            return Err(format!("uses `@{name}` {place} (line {line})"));
        };
        let Some(field) = class.fields.iter().position(|field| field.name == name) else {
            return Err(format!(
                "uses `@{name}`, which is not a field declared Int, Float, Bool or an array of \
                 one (line {line})"
            ));
        };
        let ty = class.fields[field].ty;
        self.reads.push(field as u32);
        Ok((field as u32, ty))
    }

    /// `@name` read: a field, which hides a method of its name, or else a call
    /// to the method.
    fn own_member(&mut self, name: &str, line: u32) -> Result<KExpr, String> {
        if self
            .class()
            .is_some_and(|class| !class.declares_field(name))
        {
            return self.call_method(name, &[], line);
        }
        let (field, ty) = self.own_field(name, line)?;
        Ok(KExpr::Field(field, ty))
    }

    /// Whether `expr` is the builtin `next`, read or called, and not a
    /// variable of that name.
    fn is_next(&self, expr: &Expr) -> bool {
        let name = match &expr.kind {
            ExprKind::Call { callee, arguments } if arguments.is_empty() => &callee.kind,
            other => other,
        };
        matches!(name, ExprKind::Variable(name) if name == "next")
            && self.lookup("next").is_none()
            && !self.globals.contains("next")
    }

    /// What a loop walks: a range of Ints, or an array.
    fn iterable(&mut self, expr: &Expr) -> Result<KIter, String> {
        let line = expr.span.line;
        let expr = expr.without_parens();
        if let ExprKind::Binary {
            left,
            operator,
            right,
        } = &expr.kind
        {
            if let Some(exclusive) = operator.range_excludes_end() {
                let from = self.value(left)?;
                let to = self.value(right)?;
                if from.typed() != Ty::Int || to.typed() != Ty::Int {
                    return Err(format!("a range that is not of Ints (line {line})"));
                }
                return Ok(KIter::Range {
                    from,
                    to,
                    exclusive,
                });
            }
        }
        let array = self.value(expr)?;
        if !array.typed().is_array() {
            return Err(format!("loops over {} (line {line})", array.typed().a()));
        }
        Ok(KIter::Array(array))
    }

    /// `iter.each do |x| … end`, `xs.each_with_index do |x, i| … end` and
    /// `n.times do |i| … end` written as a statement: the loop they are.
    /// `None` for anything else.
    fn block_loop(&mut self, expr: &Expr) -> Result<Option<KStmt>, String> {
        let line = expr.span.line;
        let Some((object, name, params, body)) = block_call(expr) else {
            return Ok(None);
        };
        let iter = match name {
            "each" => self.iterable(object)?,
            "each_with_index" => match self.iterable(object)? {
                iter @ KIter::Array(_) => iter,
                KIter::Range { .. } => {
                    return Err(format!("calls `each_with_index` on a range (line {line})"))
                }
            },
            "times" => {
                let count = self.value(object)?;
                if count.typed() != Ty::Int {
                    return Err(format!(
                        "calls `times` on {} (line {line})",
                        count.typed().a()
                    ));
                }
                KIter::Range {
                    from: KExpr::Int(0),
                    to: count,
                    exclusive: true,
                }
            }
            _ => return Ok(None),
        };
        self.scopes.push(HashMap::new());
        let bound = self.block_params(params, &iter, name == "each_with_index", line);
        let outer = (self.loop_depth, self.in_block);
        self.loop_depth += 1;
        self.in_block = true;
        let body = bound.and_then(|slots| Ok((slots, self.block(body)?)));
        (self.loop_depth, self.in_block) = outer;
        self.scopes.pop();
        let ((slot, index_slot), body) = body?;
        self.has_loop = true;
        self.uses_builtins = true;
        Ok(Some(KStmt::For {
            slot,
            index_slot,
            iter,
            body,
            block: true,
        }))
    }

    /// Bind a block's parameters: the element, and with `indexed` its
    /// position. A block may take fewer.
    fn block_params(
        &mut self,
        params: &[Parameter],
        iter: &KIter,
        indexed: bool,
        line: u32,
    ) -> Result<(u32, Option<u32>), String> {
        if params.len() > 1 + usize::from(indexed) {
            return Err(format!(
                "a block with {} parameters (line {line})",
                params.len()
            ));
        }
        let ty = iter_ty(iter);
        for (param, ty) in params.iter().zip([ty, Ty::Int]) {
            let untyped =
                matches!(&param.type_annotation.kind, TypeKind::Named(name) if name == "Any");
            if param.default_value.is_some()
                || param.is_block_param
                || !(untyped || Ty::from_type(&param.type_annotation.kind) == Some(ty))
            {
                return Err(format!(
                    "a block whose parameter `{}` is not a plain name (line {line})",
                    param.name
                ));
            }
        }
        // An empty name is one no source can read.
        let name = |i: usize| params.get(i).map_or("", |param| param.name.as_str());
        let slot = self.bind(name(0), ty);
        let index_slot = indexed.then(|| self.bind(name(1), Ty::Int));
        Ok((slot, index_slot))
    }

    /// `iter.any? do |x| … end` and `all?`, whose block ends in the condition.
    fn any_all(
        &mut self,
        object: &Expr,
        all: bool,
        params: &[Parameter],
        body: &[Stmt],
        line: u32,
    ) -> Result<KExpr, String> {
        let Some((last, rest)) = body.split_last() else {
            return Err(format!("an empty block (line {line})"));
        };
        let StmtKind::Expression(last) = &last.kind else {
            return Err(format!(
                "a block that does not end with an expression (line {line})"
            ));
        };
        let iter = self.iterable(object)?;
        self.scopes.push(HashMap::new());
        let bound = self.block_params(params, &iter, false, line);
        // `break` and `next` give the block's call a value of their own: only
        // a loop inside the block may use them.
        let outer = (self.loop_depth, self.in_block);
        self.loop_depth = 0;
        self.in_block = true;
        let typed = bound.and_then(|(slot, _)| {
            let body = self.stmts(rest)?;
            let cond = if self.is_next(last) {
                return Err(format!("`next` ends a block (line {line})"));
            } else {
                self.expr(last)?
            };
            Ok((slot, body, cond))
        });
        (self.loop_depth, self.in_block) = outer;
        self.scopes.pop();
        let (slot, body, cond) = typed?;
        self.has_loop = true;
        self.uses_builtins = true;
        Ok(KExpr::AnyAll {
            slot,
            iter: Box::new(iter),
            body,
            cond: Box::new(cond),
            all,
        })
    }

    /// The few methods of an array a kernel knows.
    fn builtin_method(
        &mut self,
        object: &Expr,
        name: &str,
        arguments: &[Argument],
        line: u32,
    ) -> Result<KExpr, String> {
        if let ("any?" | "all?", [Argument::Block(block)]) = (name, arguments) {
            if let Some((params, body)) = lambda(block) {
                return self.any_all(object, name == "all?", params, body, line);
            }
        }
        let unknown = || format!("calls the method `{name}` (line {line})");
        let known = matches!(
            (name, arguments),
            ("length" | "len" | "size" | "empty?", [])
                | (
                    "index_of" | "includes?" | "include?",
                    [Argument::Positional(_)]
                )
        );
        if !known {
            return Err(unknown());
        }
        let array = Box::new(self.value(object)?);
        let Some(cell) = array.typed().cell() else {
            return Err(unknown());
        };
        self.uses_builtins = true;
        let compare = |op, left, right| KExpr::Cmp {
            op,
            kind: CmpKind::Int,
            left: Box::new(left),
            right: Box::new(right),
        };
        let [Argument::Positional(value)] = arguments else {
            let length = KExpr::Length(array);
            return Ok(match name {
                "empty?" => compare(CmpOp::Eq, length, KExpr::Int(0)),
                _ => length,
            });
        };
        let value = Box::new(self.value(value)?);
        // How a Float is looked for (NaN, -0.0) stays the engine's business.
        if cell == Ty::Float || value.typed() != cell {
            return Err(format!(
                "looks for {} in {} (line {line})",
                value.typed().a(),
                array.typed().a()
            ));
        }
        self.has_loop = true;
        let place = KExpr::IndexOf {
            array,
            value,
            ty: cell,
        };
        Ok(match name {
            "index_of" => place,
            _ => compare(CmpOp::Ne, place, KExpr::Int(-1)),
        })
    }

    fn binary(&self, op: BinaryOp, l: KExpr, r: KExpr, line: u32) -> Result<KExpr, String> {
        let (lt, rt) = (l.ty().expect("typed"), r.ty().expect("typed"));
        let arith = match op {
            BinaryOp::Add => Some(ArithOp::Add),
            BinaryOp::Subtract => Some(ArithOp::Sub),
            BinaryOp::Multiply => Some(ArithOp::Mul),
            BinaryOp::Divide => Some(ArithOp::Div),
            BinaryOp::Modulo => Some(ArithOp::Rem),
            _ => None,
        };
        if let Some(op) = arith {
            if !lt.is_numeric() || !rt.is_numeric() {
                return Err(format!(
                    "applies `{}` to {} and {} (line {line})",
                    binary_symbol(op),
                    lt.name(),
                    rt.name()
                ));
            }
            let ty = if lt == Ty::Int && rt == Ty::Int {
                Ty::Int
            } else {
                Ty::Float
            };
            return Ok(KExpr::Arith {
                op,
                left: Box::new(l),
                right: Box::new(r),
                ty,
            });
        }
        let Some(cmp) = CmpOp::from_binary(op) else {
            return Err(format!("uses the `{op}` operator (line {line})"));
        };
        let kind = match (lt, rt) {
            (Ty::Int, Ty::Int) => CmpKind::Int,
            (a, b) if a.is_numeric() && b.is_numeric() => CmpKind::Float,
            (Ty::Bool, Ty::Bool) if !cmp.is_ordering() => CmpKind::Bool,
            _ => {
                return Err(format!(
                    "compares {} with {} using `{op}` (line {line})",
                    lt.name(),
                    rt.name()
                ))
            }
        };
        Ok(KExpr::Cmp {
            op: cmp,
            kind,
            left: Box::new(l),
            right: Box::new(r),
        })
    }

    fn call(&mut self, callee: &Expr, arguments: &[Argument], line: u32) -> Result<KExpr, String> {
        let name = match &callee.kind {
            ExprKind::Variable(name) => name,
            ExprKind::Member { object, name } => {
                return match &object.kind {
                    ExprKind::This => {
                        if self.class().is_some_and(|class| class.declares_field(name)) {
                            return Err(format!("calls the field `@{name}` (line {line})"));
                        }
                        self.call_method(name, arguments, line)
                    }
                    ExprKind::Variable(class) if self.lookup(class).is_none() => {
                        match self.static_of(class, name) {
                            Some(target) => self.call_kernel(name, target, arguments, line),
                            None => self.builtin_method(object, name, arguments, line),
                        }
                    }
                    _ => self.builtin_method(object, name, arguments, line),
                };
            }
            other => return Err(format!("{} (line {line})", describe_expr(other))),
        };
        if self.lookup(name).is_some() {
            return Err(format!(
                "calls `{name}`, which is a local here (line {line})"
            ));
        }
        if let Some(&target) = self.index.get(&(Home::TopLevel, name.as_str())) {
            return self.call_kernel(name, target, arguments, line);
        }
        // `taken?(x)` in a method is `@taken?(x)` when nothing else has the
        // name.
        if self.home != Home::TopLevel
            && !self.globals.contains(name)
            && !(self.names.is_bound)(name)
        {
            self.implicit.push(name.clone());
            return self.call_method(name, arguments, line);
        }
        Err(format!("calls `{name}` (line {line})"))
    }

    /// `@name(…)`: a method of the same class.
    fn call_method(
        &mut self,
        name: &str,
        arguments: &[Argument],
        line: u32,
    ) -> Result<KExpr, String> {
        match self.index.get(&(self.home, name)) {
            Some(&target) if self.home != Home::TopLevel => {
                self.calls_own = true;
                self.call_kernel(name, target, arguments, line)
            }
            _ => Err(format!("calls `@{name}` (line {line})")),
        }
    }

    /// The kernel of `Class.name`, a static this code may call: a private one
    /// is its class's own business.
    fn static_of(&self, class: &str, name: &str) -> Option<(u32, &'a [Ty], Ty)> {
        let at = self
            .classes
            .iter()
            .position(|info| info.decl.name == class)? as u32;
        let open = self.classes[at as usize].decl.methods.iter().any(|method| {
            method.is_static && method.name == name && method.visibility == Visibility::Public
        });
        let inside = matches!(self.home, Home::Instance(own) | Home::Static(own) if own == at);
        if !open && !inside {
            return None;
        }
        self.index.get(&(Home::Static(at), name)).copied()
    }

    fn call_kernel(
        &mut self,
        name: &str,
        (kernel, params, ty): (u32, &[Ty], Ty),
        arguments: &[Argument],
        line: u32,
    ) -> Result<KExpr, String> {
        if arguments.len() != params.len() {
            return Err(format!(
                "calls `{name}` with {} arguments for {} parameters (line {line})",
                arguments.len(),
                params.len()
            ));
        }
        let mut args = Vec::with_capacity(arguments.len());
        for (arg, expected) in arguments.iter().zip(params) {
            let Argument::Positional(expr) = arg else {
                return Err(format!(
                    "calls `{name}` with a named or block argument (line {line})"
                ));
            };
            let value = self.value(expr)?;
            let ty = value.typed();
            if ty != *expected {
                return Err(format!(
                    "passes {} to `{name}` where {} is declared (line {line})",
                    ty.a(),
                    expected.name()
                ));
            }
            args.push(value);
        }
        self.callees.push(kernel);
        Ok(KExpr::Call { kernel, args, ty })
    }
}

/// What a loop's variable holds.
fn iter_ty(iter: &KIter) -> Ty {
    match iter {
        KIter::Range { .. } => Ty::Int,
        KIter::Array(array) => array.typed().cell().unwrap_or(Ty::Int),
    }
}

fn check_cell(cell: Ty, got: Ty, line: u32) -> Result<(), String> {
    if cell == got {
        return Ok(());
    }
    Err(format!(
        "stores {} in an array of {} (line {line})",
        got.a(),
        cell.name()
    ))
}

/// The parameters and the body of a block.
fn lambda(block: &Expr) -> Option<(&[Parameter], &[Stmt])> {
    match &block.kind {
        ExprKind::Lambda {
            params,
            return_type: None,
            body,
        } => Some((params, body)),
        _ => None,
    }
}

/// `object.name do |params| body end`, with no other argument.
fn block_call(expr: &Expr) -> Option<(&Expr, &str, &[Parameter], &[Stmt])> {
    let ExprKind::Call { callee, arguments } = &expr.kind else {
        return None;
    };
    let (ExprKind::Member { object, name }, [Argument::Block(block)]) =
        (&callee.kind, arguments.as_slice())
    else {
        return None;
    };
    let (params, body) = lambda(block)?;
    Some((object, name, params, body))
}

fn binary_symbol(op: ArithOp) -> &'static str {
    match op {
        ArithOp::Add => "+",
        ArithOp::Sub => "-",
        ArithOp::Mul => "*",
        ArithOp::Div => "/",
        ArithOp::Rem => "%",
    }
}

fn describe_stmt(kind: &StmtKind) -> &'static str {
    match kind {
        StmtKind::Const { .. } => "declares a constant",
        StmtKind::Throw(_) => "throws",
        StmtKind::Defer { .. } => "uses defer",
        StmtKind::Try { .. } => "uses try/catch",
        StmtKind::Function(_) => "defines a nested function",
        StmtKind::Class(_) | StmtKind::Enum(_) | StmtKind::Interface(_) => "declares a type",
        StmtKind::Import(_) | StmtKind::Export(_) => "imports or exports",
        _ => "uses an unsupported statement",
    }
}

fn describe_expr(kind: &ExprKind) -> &'static str {
    match kind {
        ExprKind::StringLiteral(_) | ExprKind::InterpolatedString(_) => "uses a string",
        ExprKind::DecimalLiteral(_) => "uses a Decimal",
        ExprKind::Null => "uses nil",
        ExprKind::Array(_) | ExprKind::Spread(_) => "uses an array",
        ExprKind::Hash(_) => "uses a hash",
        ExprKind::SafeMember { .. } => "uses `&.`",
        ExprKind::Lambda { .. } => "creates a closure",
        ExprKind::Match { .. } => "uses `match`",
        ExprKind::This | ExprKind::Super => "uses `this` or `super`",
        ExprKind::Pipeline { .. } => "uses a pipeline",
        ExprKind::Throw(_) | ExprKind::Rescue { .. } => "throws or rescues",
        ExprKind::PostfixIncrement(_) | ExprKind::PostfixDecrement(_) => "uses `++` or `--`",
        ExprKind::NullishCoalescing { .. } => "uses `??`",
        ExprKind::Call { .. } => "calls something other than a plain function name",
        _ => "uses an unsupported expression",
    }
}
