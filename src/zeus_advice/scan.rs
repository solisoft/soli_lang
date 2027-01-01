//! Reads the body of one function: its loops, what each does in a turn, what
//! goes in and out of it, and what Zeus could not do there.

use std::collections::{BTreeSet, HashMap};

use super::names::{self, Gives, On};
use super::types::Ty;
use super::{Code, Def};
use crate::ast::{
    expr::{Argument, InterpolatedPart, MatchPattern},
    BinaryOp, Expr, ExprKind, Parameter, Stmt, StmtKind, UnaryOp,
};

/// A loop that turns at most this many times, as its source says, is not one
/// to speed up.
const FEW: i64 = 32;

/// The types are guessed from uses that come later too: the body is read until
/// nothing new comes, and no more than this.
const READINGS: usize = 4;

/// Why a part of the code has to stay in Soli.
#[derive(Debug, Clone)]
pub struct Stop {
    pub line: u32,
    pub why: String,
}

/// The body of the function (the first one), or a loop in it.
#[derive(Debug, Default)]
pub struct Region {
    pub parent: Option<usize>,
    pub line: u32,
    /// A loop that is not known to be short.
    pub turns: bool,
    /// Operations in a turn, without those of the loops inside.
    pub numbers: u32,
    pub texts: u32,
    /// On values that the code does not tell more about.
    pub others: u32,
    /// Hashes with the same keys each time, as `row["total"]`: structs in Zeus.
    pub records: bool,
    /// How many loops, one inside another, a function called here has.
    pub called: u32,
    pub stops: Vec<Stop>,
    /// Methods to write by hand in Zeus.
    pub by_hand: BTreeSet<String>,
    pub reads: BTreeSet<usize>,
    pub writes: BTreeSet<usize>,
    /// The variable that takes each element, when what the loop goes through is
    /// not a variable itself.
    pub item: Option<usize>,
    /// What the method that runs this block gives, as `map` does.
    pub gives: Ty,
}

#[derive(Debug, Default)]
pub struct Var {
    pub name: String,
    pub ty: Ty,
    /// The region it was made in; `None` when the function receives it or finds
    /// it: a parameter, a field, a constant.
    pub made_in: Option<usize>,
    /// The array that it goes through.
    item_of: Option<usize>,
    /// It was given something else than a few values written in the source.
    grows: bool,
}

pub struct Scan<'a, 'p> {
    pub code: &'a Code<'p>,
    def: Def<'p>,
    pub regions: Vec<Region>,
    pub vars: Vec<Var>,
    pub gives: Ty,
    pub gives_nil: bool,
    /// How many times one call of the function calls it again. In a loop,
    /// several.
    pub itself: u32,
    /// The same, on the way that is read now.
    on_this_way: u32,
    /// The functions of the application that it calls, each with the region
    /// that does.
    pub calls: Vec<(usize, Def<'p>)>,
    pub has_zeus: bool,
    here: usize,
    /// In a block, which `return` leaves without leaving the function.
    in_block: bool,
    /// The line of the text that holds what is read: in `"#{…}"`, the lines
    /// are counted from the start of the text.
    text_line: Option<u32>,
    scopes: Vec<HashMap<String, usize>>,
    next_var: usize,
}

impl<'a, 'p> Scan<'a, 'p> {
    pub fn of(code: &'a Code<'p>, def: Def<'p>) -> Self {
        let mut scan = Scan {
            code,
            def,
            regions: Vec::new(),
            vars: Vec::new(),
            gives: Ty::Unknown,
            gives_nil: false,
            itself: 0,
            on_this_way: 0,
            calls: Vec::new(),
            has_zeus: false,
            here: 0,
            in_block: false,
            text_line: None,
            scopes: Vec::new(),
            next_var: 0,
        };
        for _ in 0..READINGS {
            let before: Vec<(Ty, bool)> = scan
                .vars
                .iter()
                .map(|var| (var.ty.clone(), var.grows))
                .collect();
            scan.read();
            let now = scan.vars.iter().map(|var| (&var.ty, var.grows));
            let same = now.eq(before.iter().map(|(ty, grows)| (ty, *grows)));
            if same {
                break;
            }
        }
        scan
    }

    fn read(&mut self) {
        self.regions = vec![Region {
            line: self.def.line,
            ..Region::default()
        }];
        self.here = 0;
        self.scopes = vec![HashMap::new()];
        self.next_var = 0;
        self.gives = Ty::Unknown;
        self.gives_nil = false;
        self.itself = 0;
        self.on_this_way = 0;
        self.calls.clear();
        for param in self.def.params {
            let id = self.make(&param.name, Ty::from_annotation(&param.type_annotation));
            self.vars[id].made_in = None;
        }
        let last = self.stmts(self.def.body);
        match self.def.returns {
            Some(annotation) => self.gives = Ty::from_annotation(annotation),
            None => self.result(last),
        }
    }

    fn result(&mut self, ty: Ty) {
        self.gives_nil |= ty == Ty::Nil;
        self.gives = std::mem::take(&mut self.gives).or(ty);
    }

    // The names

    fn make(&mut self, name: &str, ty: Ty) -> usize {
        let id = self.next_var;
        self.next_var += 1;
        if id == self.vars.len() {
            self.vars.push(Var::default());
        }
        let var = &mut self.vars[id];
        if var.name != name {
            var.name = name.into();
            var.ty = Ty::Unknown;
            var.grows = false;
        }
        var.made_in = Some(self.here);
        var.item_of = None;
        var.ty = std::mem::take(&mut var.ty).or(ty);
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.into(), id);
        }
        id
    }

    fn known(&self, name: &str) -> Option<usize> {
        let mut scopes = self.scopes.iter().rev();
        scopes.find_map(|scope| scope.get(name).copied())
    }

    /// A name that the function did not make: a field, a constant, a global.
    fn found(&mut self, name: &str, ty: Ty) -> usize {
        if let Some(id) = self.known(name) {
            return id;
        }
        let inner = self.scopes.split_off(1);
        let id = self.make(name, ty);
        self.vars[id].made_in = None;
        self.scopes.extend(inner);
        id
    }

    fn field(&mut self, name: &str) -> usize {
        let ty = self.def.class.and_then(|class| {
            let field = class.fields.iter().find(|field| field.name == name)?;
            Some(Ty::from_annotation(field.type_annotation.as_ref()?))
        });
        self.found(&format!("@{name}"), ty.unwrap_or_default())
    }

    fn reading(&mut self, id: usize) -> Ty {
        self.region().reads.insert(id);
        self.vars[id].ty.clone()
    }

    fn writing(&mut self, id: usize) {
        self.region().writes.insert(id);
    }

    /// The variable that an assignment to `target` changes.
    fn root_of(&mut self, target: &Expr) -> Option<usize> {
        match &target.kind {
            ExprKind::Variable(name) => self.known(name),
            ExprKind::Member { object, name } if matches!(object.kind, ExprKind::This) => {
                Some(self.field(name))
            }
            ExprKind::Index { object, .. } => self.root_of(object),
            ExprKind::Grouping(inner) => self.root_of(inner),
            _ => None,
        }
    }

    /// `expr` is used as a `usage`: what that says of the variable in it.
    fn used_as(&mut self, expr: &Expr, usage: &Ty) {
        if let ExprKind::Index { object, .. } = &expr.kind {
            let holds_items = self
                .root_of(object)
                .is_some_and(|id| matches!(self.vars[id].ty, Ty::Unknown | Ty::List(_)));
            if holds_items {
                self.used_as(object, &Ty::list(usage.clone()));
            }
            return;
        }
        let Some(id) = self.root_of(expr) else {
            return;
        };
        let var = &mut self.vars[id];
        var.ty = std::mem::take(&mut var.ty).used_as(usage);
        if let Some(array) = var.item_of {
            let usage = Ty::list(var.ty.clone());
            let array = &mut self.vars[array];
            array.ty = std::mem::take(&mut array.ty).used_as(&usage);
        }
    }

    // The regions

    /// The array in `target` no longer holds what the source gave it.
    fn grows(&mut self, target: &Expr) {
        if let Some(id) = self.root_of(target) {
            self.vars[id].grows = true;
        }
    }

    fn region(&mut self) -> &mut Region {
        &mut self.regions[self.here]
    }

    fn stop(&mut self, line: u32, why: impl Into<String>) {
        let why = why.into();
        let line = self.text_line.unwrap_or(line);
        self.region().stops.push(Stop { line, why });
    }

    fn loops<T>(&mut self, line: u32, turns: bool, inside: impl FnOnce(&mut Self) -> T) -> T {
        let line = self.text_line.unwrap_or(line);
        let outer = self.here;
        self.regions.push(Region {
            parent: Some(outer),
            line,
            turns,
            ..Region::default()
        });
        self.here = self.regions.len() - 1;
        self.scopes.push(HashMap::new());
        let result = inside(self);
        self.scopes.pop();
        self.here = outer;
        result
    }

    /// A variable that takes each element of `from`, which holds `ty`.
    fn goes_through(&mut self, name: &str, from: &Expr, ty: Ty) {
        let id = self.make(name, ty);
        let array = match from.without_parens().kind {
            ExprKind::Variable(_) | ExprKind::Member { .. } => self.root_of(from),
            _ => None,
        };
        self.vars[id].item_of = array;
        match array {
            Some(array) => {
                self.reading(array);
            }
            None if constant(from).is_some() => {}
            None => self.region().item = Some(id),
        }
    }

    /// Whether `iterable` holds a few values only, as far as the source says.
    fn is_short(&self, iterable: &Expr) -> bool {
        let iterable = iterable.without_parens();
        if let Some(name) = constant(iterable) {
            return self.code.is_few(name);
        }
        match &iterable.kind {
            ExprKind::Variable(name) => self.known(name).is_some_and(|id| {
                let var = &self.vars[id];
                var.made_in.is_some() && var.item_of.is_none() && !var.grows
            }),
            _ => is_short(iterable),
        }
    }

    /// `id` takes `value`.
    fn given(&mut self, id: usize, value: &Expr) {
        self.vars[id].grows |= !is_short(value);
    }

    // The statements

    /// The value of the last one.
    fn stmts(&mut self, stmts: &[Stmt]) -> Ty {
        let mut last = Ty::Nil;
        for stmt in stmts {
            last = self.stmt(stmt);
        }
        last
    }

    fn branch(&mut self, stmt: &Stmt) -> Ty {
        self.scopes.push(HashMap::new());
        let ty = self.stmt(stmt);
        self.scopes.pop();
        ty
    }

    fn stmt(&mut self, stmt: &Stmt) -> Ty {
        let line = stmt.span.line;
        match &stmt.kind {
            StmtKind::Expression(expr) => return self.expr(expr),
            StmtKind::Block(stmts) => return self.stmts(stmts),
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
                self.expr(condition);
                let mut ways = Ways::from(self.on_this_way);
                let then = self.branch(then_branch);
                ways.add(self, leaves(then_branch));
                let other = match else_branch {
                    Some(other) => {
                        let ty = self.branch(other);
                        ways.add(self, leaves(other));
                        ty
                    }
                    None => Ty::Nil,
                };
                self.on_this_way = ways.most;
                return then.or(other);
            }
            StmtKind::Case {
                subject,
                whens,
                else_branch,
            } => {
                if let Some(subject) = subject {
                    self.expr(subject);
                }
                let mut ty = Ty::Unknown;
                let mut ways = Ways::from(self.on_this_way);
                for when in whens {
                    for pattern in &when.patterns {
                        self.expr(pattern);
                    }
                    ty = ty.or(self.branch(&when.body));
                    ways.add(self, leaves(&when.body));
                }
                if let Some(other) = else_branch {
                    ty = ty.or(self.branch(other));
                    ways.add(self, leaves(other));
                }
                self.on_this_way = ways.most;
                return ty;
            }
            StmtKind::Let {
                name,
                type_annotation,
                initializer,
            } => {
                let given = initializer.as_ref().map(|value| self.expr(value));
                let said = type_annotation.as_ref().map(Ty::from_annotation);
                let id = self.make(name, said.or(given).unwrap_or_default());
                if let Some(value) = initializer {
                    self.given(id, value);
                }
                self.writing(id);
            }
            StmtKind::Const {
                name, initializer, ..
            } => {
                let ty = self.expr(initializer);
                let id = self.make(name, ty);
                self.writing(id);
            }
            StmtKind::While { condition, body } => self.loops(line, true, |scan| {
                scan.expr(condition);
                scan.stmt(body);
            }),
            StmtKind::For {
                variable,
                index_variable,
                iterable,
                body,
            } => {
                let item = self.expr(iterable).item();
                let turns = !self.is_short(iterable);
                if item == Ty::Unknown {
                    self.used_as(iterable, &Ty::list(Ty::Unknown));
                }
                self.loops(line, turns, |scan| {
                    scan.goes_through(variable, iterable, item);
                    if let Some(index) = index_variable {
                        scan.make(index, Ty::Int);
                    }
                    scan.stmt(body);
                });
            }
            StmtKind::Return(value) => {
                let ty = value.as_ref().map_or(Ty::Nil, |value| self.expr(value));
                if self.in_block {
                    return ty;
                }
                if self.def.returns.is_none() {
                    self.result(ty);
                }
                return Ty::Unknown;
            }
            StmtKind::Break => {}
            StmtKind::Throw(error) => self.thrown(error),
            StmtKind::Try {
                try_block,
                catch_clauses,
                finally_block,
            } => {
                let mut ty = self.branch(try_block);
                for clause in catch_clauses {
                    if let Some(name) = &clause.type_name {
                        self.stop(line, format!("catches `{name}`"));
                    }
                    self.scopes.push(HashMap::new());
                    if let Some(name) = &clause.var_name {
                        self.make(name, Ty::Text);
                    }
                    ty = ty.or(self.stmt(&clause.body));
                    self.scopes.pop();
                }
                if let Some(finally) = finally_block {
                    self.branch(finally);
                }
                return ty;
            }
            StmtKind::Defer { .. } => self.stop(line, "uses `defer`"),
            // At the top of a file they are read on their own.
            StmtKind::Function(_) | StmtKind::Class(_) | StmtKind::Export(_)
                if self.def.is_top_level => {}
            StmtKind::Function(_) => self.stop(line, "makes a function"),
            StmtKind::Class(_)
            | StmtKind::Enum(_)
            | StmtKind::Interface(_)
            | StmtKind::Import(_)
            | StmtKind::Export(_) => {}
        }
        Ty::Nil
    }

    /// Zeus throws a text, which an error of Soli becomes without trouble.
    fn thrown(&mut self, error: &Expr) {
        let arguments = match &error.kind {
            ExprKind::Call { arguments, .. } | ExprKind::New { arguments, .. } => arguments,
            _ => {
                self.expr(error);
                return;
            }
        };
        for argument in arguments {
            self.expr(value_of(argument));
        }
    }

    // The expressions

    fn expr(&mut self, expr: &Expr) -> Ty {
        let line = expr.span.line;
        match &expr.kind {
            ExprKind::IntLiteral(_) => Ty::Int,
            ExprKind::FloatLiteral(_) => Ty::Float,
            ExprKind::BoolLiteral(_) => Ty::Bool,
            ExprKind::StringLiteral(_) | ExprKind::Symbol(_) => Ty::Text,
            ExprKind::Null => Ty::Nil,
            ExprKind::DecimalLiteral(_) => {
                self.stop(line, "uses a decimal");
                Ty::Other
            }
            ExprKind::InterpolatedString(parts) => {
                let around = self.text_line;
                self.text_line = around.or(Some(line));
                for part in parts {
                    if let InterpolatedPart::Expression(inner) = part {
                        self.expr(inner);
                        self.region().texts += 1;
                    }
                }
                self.text_line = around;
                Ty::Text
            }
            ExprKind::CommandSubstitution(_) => {
                self.stop(line, "runs a command");
                Ty::Text
            }
            ExprKind::SdqlBlock { .. } => {
                self.stop(line, "queries the database");
                Ty::Unknown
            }
            ExprKind::ZeusBlock { .. } => {
                self.has_zeus = true;
                self.stop(line, "holds a `@zeus` block");
                Ty::Other
            }
            ExprKind::Variable(name) => self.variable(name, line),
            ExprKind::Binary {
                left,
                operator,
                right,
            } => self.binary(left, *operator, right),
            ExprKind::Unary { operator, operand } => {
                let ty = self.expr(operand);
                self.region().numbers += 1;
                match operator {
                    UnaryOp::Not => Ty::Bool,
                    UnaryOp::Negate => {
                        self.used_as(operand, &Ty::Number);
                        ty.used_as(&Ty::Number)
                    }
                }
            }
            ExprKind::Grouping(inner) => self.expr(inner),
            ExprKind::Call { callee, arguments } => match &callee.kind {
                ExprKind::Member { object, name } | ExprKind::SafeMember { object, name } => {
                    self.method(object, name, arguments, line)
                }
                ExprKind::Variable(name) => self.call(name, arguments, line),
                ExprKind::Super => {
                    self.arguments(arguments);
                    self.stop(line, "calls `super`");
                    Ty::Unknown
                }
                _ => {
                    self.expr(callee);
                    self.arguments(arguments);
                    self.stop(line, "calls a function that it holds in a value");
                    Ty::Unknown
                }
            },
            ExprKind::Member { object, name } | ExprKind::SafeMember { object, name } => {
                self.method(object, name, &[], line)
            }
            ExprKind::Pipeline { left, right } => {
                self.expr(left);
                self.expr(right)
            }
            ExprKind::QualifiedName { name, .. } => {
                if !is_constant(name) {
                    self.stop(line, format!("uses `{name}`"));
                }
                Ty::Unknown
            }
            ExprKind::Index { object, index } => self.index(object, index),
            ExprKind::This => {
                self.stop(line, "uses the object itself");
                Ty::Other
            }
            ExprKind::Super => {
                self.stop(line, "calls `super`");
                Ty::Unknown
            }
            ExprKind::New {
                class_expr,
                arguments,
            } => {
                self.arguments(arguments);
                let class = match &class_expr.kind {
                    ExprKind::Variable(name) => name,
                    _ => "object",
                };
                self.stop(line, format!("makes a `{class}`"));
                Ty::Other
            }
            ExprKind::Array(items) => {
                let item = items.iter().fold(Ty::Unknown, |ty, item| {
                    let item = self.expr(item);
                    ty.or(item)
                });
                Ty::list(item)
            }
            ExprKind::Hash(pairs) => {
                for (key, value) in pairs {
                    self.expr(key);
                    self.expr(value);
                }
                let region = self.region();
                region.texts += 1;
                region.records |= !pairs.is_empty();
                Ty::Hash
            }
            ExprKind::Block(stmts) => self.stmts(stmts),
            ExprKind::Assign { target, value } => {
                let ty = self.expr(value);
                self.assign(target, ty.clone(), line);
                if let ExprKind::Variable(name) = &target.kind {
                    if let Some(id) = self.known(name) {
                        self.given(id, value);
                    }
                }
                ty
            }
            ExprKind::CompoundAssign { target, value, .. } => {
                let held = self.expr(target);
                let given = self.expr(value);
                let ty = match (&held, &given) {
                    (held, given) if held.is_number() && !given.is_number() => {
                        self.used_as(value, &Ty::Number);
                        held.clone().or(Ty::Number)
                    }
                    (held, given) if given.is_number() && !held.is_number() => {
                        self.used_as(target, &Ty::Number);
                        Ty::Number
                    }
                    (Ty::Text, _) => Ty::Text,
                    _ => held.or(given),
                };
                self.operation(&ty);
                self.assign(target, ty.clone(), line);
                self.grows(target);
                ty
            }
            ExprKind::PostfixIncrement(target) | ExprKind::PostfixDecrement(target) => {
                self.expr(target);
                self.region().numbers += 1;
                self.assign(target, Ty::Int, line);
                Ty::Int
            }
            ExprKind::LogicalAnd { left, right } | ExprKind::LogicalOr { left, right } => {
                let (left, right) = (self.expr(left), self.expr(right));
                self.region().numbers += 1;
                left.or(right)
            }
            ExprKind::NullishCoalescing { left, right } => {
                let (value, other) = (self.expr(left), self.expr(right));
                if !matches!(other, Ty::Unknown | Ty::Nil | Ty::Other) {
                    self.used_as(left, &other);
                }
                value.or(other)
            }
            ExprKind::Lambda { .. } => {
                self.stop(line, "makes a function");
                Ty::Other
            }
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.expr(condition);
                self.scopes.push(HashMap::new());
                let mut ways = Ways::from(self.on_this_way);
                let then = self.expr(then_branch);
                ways.add(self, false);
                let other = match else_branch {
                    Some(other) => self.expr(other),
                    None => Ty::Nil,
                };
                ways.add(self, false);
                self.on_this_way = ways.most;
                self.scopes.pop();
                then.or(other)
            }
            ExprKind::Match { expression, arms } => {
                self.expr(expression);
                let mut ty = Ty::Unknown;
                let mut ways = Ways::from(self.on_this_way);
                for arm in arms {
                    self.scopes.push(HashMap::new());
                    match &arm.pattern {
                        MatchPattern::Wildcard | MatchPattern::Literal(_) => {}
                        MatchPattern::Variable(name) => {
                            self.make(name, Ty::Unknown);
                        }
                        _ => self.stop(arm.span.line, "matches the shape of a value"),
                    }
                    if let Some(guard) = &arm.guard {
                        self.expr(guard);
                    }
                    let given = self.expr(&arm.body);
                    ty = ty.or(given);
                    ways.add(self, false);
                    self.scopes.pop();
                }
                self.on_this_way = ways.most;
                ty
            }
            ExprKind::ListComprehension {
                element,
                variable,
                iterable,
                condition,
            } => {
                let item = self.expr(iterable).item();
                let turns = !self.is_short(iterable);
                let element = self.loops(line, turns, |scan| {
                    scan.goes_through(variable, iterable, item);
                    if let Some(condition) = condition {
                        scan.expr(condition);
                    }
                    scan.expr(element)
                });
                Ty::list(element)
            }
            ExprKind::HashComprehension {
                key,
                value,
                variable,
                iterable,
                condition,
            } => {
                let item = self.expr(iterable).item();
                let turns = !self.is_short(iterable);
                self.loops(line, turns, |scan| {
                    scan.goes_through(variable, iterable, item);
                    if let Some(condition) = condition {
                        scan.expr(condition);
                    }
                    scan.expr(key);
                    scan.expr(value);
                });
                Ty::Hash
            }
            ExprKind::Spread(inner) => {
                self.expr(inner);
                self.stop(line, "spreads a value");
                Ty::Unknown
            }
            ExprKind::Throw(error) => {
                self.thrown(error);
                Ty::Unknown
            }
            ExprKind::Rescue { expr, fallback } => {
                let (first, second) = (self.expr(expr), self.expr(fallback));
                first.or(second)
            }
        }
    }

    fn arguments(&mut self, arguments: &[Argument]) {
        for argument in arguments {
            self.expr(value_of(argument));
        }
    }

    fn operation(&mut self, on: &Ty) {
        let region = self.region();
        match on {
            Ty::Text | Ty::Bytes | Ty::Hash => region.texts += 1,
            Ty::Unknown | Ty::Nil | Ty::Other => region.others += 1,
            _ => region.numbers += 1,
        }
    }

    fn variable(&mut self, name: &str, line: u32) -> Ty {
        if let Some(id) = self.known(name) {
            return self.reading(id);
        }
        if name == "next" {
            return Ty::Unknown;
        }
        if self.is_class(name) {
            self.stop(line, format!("uses `{name}`"));
            return Ty::Other;
        }
        let ty = self.code.constant(name);
        let id = self.found(name, ty);
        self.reading(id)
    }

    fn binary(&mut self, left: &Expr, operator: BinaryOp, right: &Expr) -> Ty {
        use BinaryOp::*;
        let (a, b) = (self.expr(left), self.expr(right));
        let numbers = a.is_number() || b.is_number();
        let text = a == Ty::Text || b == Ty::Text;
        match operator {
            Range | RangeExclusive => {
                self.used_as(left, &Ty::Int);
                self.used_as(right, &Ty::Int);
                Ty::list(Ty::Int)
            }
            Shovel => {
                self.operation(&a);
                if let Some(id) = self.root_of(left) {
                    self.writing(id);
                }
                self.grows(left);
                if !matches!(a, Ty::Text) {
                    self.used_as(left, &Ty::list(b));
                }
                a
            }
            Subtract | Multiply | Divide | Modulo if !text => {
                self.region().numbers += 1;
                let usage = match operator {
                    Modulo => Ty::Int,
                    _ => Ty::Number,
                };
                self.with_the_other(left, &a, right, &b);
                self.used_as(left, &usage);
                self.used_as(right, &usage);
                a.used_as(&usage).or(b.used_as(&usage))
            }
            Add if numbers => {
                self.region().numbers += 1;
                self.with_the_other(left, &a, right, &b);
                self.used_as(left, &Ty::Number);
                self.used_as(right, &Ty::Number);
                a.used_as(&Ty::Number).or(b.used_as(&Ty::Number))
            }
            Add | Subtract | Multiply | Divide | Modulo => {
                let ty = if text { Ty::Text } else { a.or(b) };
                self.operation(&ty);
                ty
            }
            Equal | NotEqual | Less | LessEqual | Greater | GreaterEqual => {
                let ty = a.clone().or(b.clone());
                self.operation(&ty);
                if matches!(ty, Ty::Int | Ty::Float | Ty::Number | Ty::Text) {
                    let usage = if numbers { Ty::Number } else { Ty::Text };
                    // `byte == 80`: an exact value is an int.
                    let exact = matches!(operator, Equal | NotEqual);
                    if exact && is_int(left) != is_int(right) {
                        self.used_as(left, &Ty::Int);
                        self.used_as(right, &Ty::Int);
                    }
                    self.with_the_other(left, &a, right, &b);
                    self.used_as(left, &usage);
                    self.used_as(right, &usage);
                }
                Ty::Bool
            }
        }
    }

    /// What is counted with a `Float` most often is one.
    fn with_the_other(&mut self, left: &Expr, a: &Ty, right: &Expr, b: &Ty) {
        if *a == Ty::Float {
            self.used_as(right, a);
        }
        if *b == Ty::Float {
            self.used_as(left, b);
        }
    }

    fn index(&mut self, object: &Expr, index: &Expr) -> Ty {
        let at = self.expr(index);
        let held = self.expr(object);
        if at == Ty::Text {
            self.keyed(index);
            self.used_as(object, &Ty::Hash);
            return Ty::Unknown;
        }
        self.operation(&held.item());
        if matches!(at, Ty::List(_)) {
            return held;
        }
        if held == Ty::Unknown && at.is_number() {
            self.used_as(object, &Ty::list(Ty::Unknown));
        }
        if matches!(held, Ty::List(_) | Ty::Text | Ty::Bytes) {
            self.used_as(index, &Ty::Int);
        }
        held.item()
    }

    /// `hash[key]`.
    fn keyed(&mut self, key: &Expr) {
        let fixed = matches!(
            key.without_parens().kind,
            ExprKind::StringLiteral(_) | ExprKind::Symbol(_)
        );
        let region = self.region();
        region.texts += 1;
        region.records |= fixed;
    }

    fn assign(&mut self, target: &Expr, ty: Ty, line: u32) {
        match &target.kind {
            ExprKind::Variable(name) => {
                let id = match self.known(name) {
                    Some(id) => {
                        let var = &mut self.vars[id];
                        var.ty = std::mem::take(&mut var.ty).or(ty);
                        id
                    }
                    None => self.make(name, ty),
                };
                self.writing(id);
            }
            ExprKind::Member { object, name } if matches!(object.kind, ExprKind::This) => {
                let id = self.field(name);
                let var = &mut self.vars[id];
                var.ty = std::mem::take(&mut var.ty).or(ty);
                self.writing(id);
            }
            ExprKind::Index { object, index } => {
                let at = self.expr(index);
                self.expr(object);
                let usage = if at == Ty::Text {
                    self.keyed(index);
                    Ty::Hash
                } else {
                    self.operation(&ty);
                    Ty::list(ty)
                };
                self.used_as(object, &usage);
                match self.root_of(object) {
                    Some(id) => self.writing(id),
                    None => self.stop(line, "changes a value that it did not make"),
                }
            }
            ExprKind::Array(targets) => {
                for target in targets {
                    self.assign(target, ty.item(), line);
                }
            }
            ExprKind::Member { object, name } | ExprKind::SafeMember { object, name } => {
                self.expr(object);
                self.stop(line, format!("sets `.{name}` of an object"));
            }
            _ => self.stop(line, "assigns to something that is not a variable"),
        }
    }

    /// `name(…)`.
    fn call(&mut self, name: &str, arguments: &[Argument], line: u32) -> Ty {
        self.arguments(arguments);
        if name == "next" {
            return Ty::Unknown;
        }
        if self.known(name).is_some() {
            self.stop(line, format!("calls `{name}`, a function that it receives"));
            return Ty::Unknown;
        }
        if let Some(def) = self.code.beside(self.def, name) {
            return self.calls(def, arguments, line);
        }
        if let Some(ty) = names::function(name) {
            self.region().numbers += 1;
            return ty;
        }
        self.stop(line, format!("calls `{name}`"));
        Ty::Unknown
    }

    /// A call to a function of the application, which would go to Zeus too.
    fn calls(&mut self, def: Def<'p>, arguments: &[Argument], line: u32) -> Ty {
        self.region().numbers += 1;
        let said = def.returns.map(Ty::from_annotation);
        if def.same_as(&self.def) {
            let in_a_loop = self.here != 0;
            self.on_this_way += if in_a_loop { 2 } else { 1 };
            self.itself = self.itself.max(self.on_this_way);
            return said.unwrap_or_default();
        }
        let summary = self.code.summary(def);
        for (argument, ty) in arguments.iter().zip(&summary.takes) {
            if let Argument::Positional(value) = argument {
                self.used_as(value, ty);
            }
        }
        match summary.stop {
            None => {
                let region = self.region();
                region.called = region.called.max(summary.depth);
                region.records |= summary.records;
                self.calls.push((self.here, def));
            }
            Some(why) => self.stop(line, format!("calls `{}`, which {why}", def.shown())),
        }
        said.unwrap_or(summary.gives)
    }

    /// `HTTP` is written as a constant, but the application defines none of
    /// this name.
    fn is_class(&self, name: &str) -> bool {
        name.starts_with(char::is_uppercase)
            && !(is_constant(name) && self.code.constants.contains_key(name))
            && self.known(name).is_none()
    }

    /// `object.name(…)`, with or without parentheses.
    fn method(&mut self, object: &Expr, name: &str, arguments: &[Argument], line: u32) -> Ty {
        if matches!(object.kind, ExprKind::This) {
            if let Some(def) = self.code.beside(self.def, name) {
                self.arguments(arguments);
                return self.calls(def, arguments, line);
            }
            if arguments.is_empty() {
                let id = self.field(name);
                return self.reading(id);
            }
            self.arguments(arguments);
            self.stop(line, format!("calls `{name}`"));
            return Ty::Unknown;
        }
        if let ExprKind::Variable(class) = &object.kind {
            if self.is_class(class) {
                return self.class_method(class, name, arguments, line);
            }
        }

        let Some((on, gives)) = names::method(name) else {
            let held = self.expr(object);
            if let Some(on) = names::by_hand(name) {
                self.region().by_hand.insert(name.into());
                self.grows(object);
                self.used_as(object, &usage_of(on));
                let block = self.blocks(object, &held, name, arguments, line);
                return match name {
                    "max_by" | "min_by" | "shift" => held.item(),
                    "tally" | "group_by" => Ty::Hash,
                    "find_index" | "succ" | "pred" => Ty::Int,
                    "sum_by" => block.unwrap_or_default(),
                    "flat_map" => Ty::list(Ty::Unknown),
                    _ => held,
                };
            }
            self.arguments_but_blocks(arguments);
            let what = if arguments.is_empty() {
                "reads"
            } else {
                "calls"
            };
            self.stop(line, format!("{what} `.{name}` of an object"));
            return Ty::Unknown;
        };
        self.used_as(object, &usage_of(on));
        let mut held = self.expr(object);
        if held == Ty::Hash && !matches!(on, On::Hash | On::Any) {
            let has_it = matches!(name, "length" | "size" | "len" | "empty?" | "each");
            if !has_it {
                self.region().by_hand.insert(name.into());
            }
        }
        if held == Ty::Other {
            self.stop(line, format!("calls `.{name}` of an object"));
        }
        self.operation(&held);
        if matches!(name, "push" | "pop" | "clear" | "delete") {
            if let Some(id) = self.root_of(object) {
                self.writing(id);
            }
        }
        if name == "push" {
            self.grows(object);
            if let Some(given) = arguments.first().map(value_of) {
                let item = self.expr(given);
                self.used_as(object, &Ty::list(item.clone()));
                return held.used_as(&Ty::list(item));
            }
        }
        let before = self.regions.len();
        let block = self.blocks(object, &held, name, arguments, line);
        if held == Ty::Unknown {
            held = usage_of(on);
        }
        let ran_a_block = block.is_some();
        let given = match gives {
            Gives::Is(Ty::Unknown) => block.unwrap_or_default(),
            Gives::Is(ty) => ty,
            Gives::Same => held,
            Gives::Item => held.item(),
            Gives::Mapped => Ty::list(block.unwrap_or_default()),
        };
        if ran_a_block && !matches!(name, "each" | "each_with_index" | "times") {
            self.regions[before].gives = given.clone();
        }
        given
    }

    fn class_method(&mut self, class: &str, name: &str, arguments: &[Argument], line: u32) -> Ty {
        if arguments.is_empty() && is_constant(name) {
            let ty = self.code.constant(name);
            let id = self.found(&format!("{class}.{name}"), ty);
            return self.reading(id);
        }
        let mut last = Ty::Unknown;
        for argument in arguments {
            last = self.expr(value_of(argument));
        }
        match (class, name) {
            ("Math", "random") => Ty::Float,
            ("Math", _) => {
                self.region().numbers += 1;
                Ty::Float
            }
            ("Array", "new") if arguments.len() == 2 => Ty::list(last),
            ("Array", "new") => Ty::list(Ty::Unknown),
            ("Floats", "new" | "from_array") => Ty::list(Ty::Float),
            _ => match self.code.static_of(class, name) {
                Some(def) => self.calls(def, arguments, line),
                None if name == "new" => {
                    self.stop(line, format!("makes a `{class}`"));
                    Ty::Other
                }
                None => {
                    self.stop(line, format!("calls `{class}.{name}`"));
                    Ty::Unknown
                }
            },
        }
    }

    fn arguments_but_blocks(&mut self, arguments: &[Argument]) {
        for argument in arguments {
            let value = value_of(argument);
            if let ExprKind::Lambda { params, body, .. } = &value.kind {
                // Read as the loop that it probably is: it may hold one that
                // can go to Zeus.
                self.loops(value.span.line, true, |scan| {
                    scan.params(params);
                    scan.block(body);
                });
            } else {
                self.expr(value);
            }
        }
    }

    fn block(&mut self, body: &[Stmt]) -> Ty {
        let around = std::mem::replace(&mut self.in_block, true);
        let given = self.stmts(body);
        self.in_block = around;
        given
    }

    fn params(&mut self, params: &[Parameter]) {
        for param in params {
            self.make(&param.name, Ty::from_annotation(&param.type_annotation));
        }
    }

    /// The arguments of a method that Zeus has or that is easy to write there,
    /// and what the block among them gives.
    fn blocks(
        &mut self,
        object: &Expr,
        held: &Ty,
        name: &str,
        arguments: &[Argument],
        line: u32,
    ) -> Option<Ty> {
        let mut start = Ty::Unknown;
        for argument in arguments {
            let value = value_of(argument);
            if !matches!(value.kind, ExprKind::Lambda { .. }) {
                start = self.expr(value);
            }
        }
        let mut given = None;
        for argument in arguments {
            let ExprKind::Lambda { params, body, .. } = &value_of(argument).kind else {
                continue;
            };
            if !names::goes_through(name) {
                self.stop(line, format!("gives a block to `.{name}`"));
                continue;
            }
            let item = match held {
                ty if ty.is_number() => Ty::Int,
                _ if names::by_hand(name) == Some(On::Number) => Ty::Int,
                ty => ty.item(),
            };
            let turns = !self.is_short(object);
            given = Some(self.loops(line, turns, |scan| {
                let mut params = params.iter();
                if name == "reduce" {
                    if let Some(total) = params.next() {
                        scan.make(&total.name, start.clone());
                    }
                }
                if let Some(first) = params.next() {
                    scan.goes_through(&first.name, object, item);
                }
                for other in params {
                    let ty = match held {
                        Ty::Hash => Ty::Unknown,
                        _ => Ty::Int,
                    };
                    scan.make(&other.name, ty);
                }
                scan.block(body)
            }));
        }
        given
    }
}

fn usage_of(on: On) -> Ty {
    match on {
        On::Any | On::Either => Ty::Unknown,
        On::Text => Ty::Text,
        On::List => Ty::list(Ty::Unknown),
        On::Number => Ty::Number,
        On::Hash => Ty::Hash,
    }
}

fn value_of(argument: &Argument) -> &Expr {
    match argument {
        Argument::Positional(value) | Argument::Block(value) => value,
        Argument::Named(named) => &named.value,
    }
}

pub fn is_constant(name: &str) -> bool {
    let name = name.rsplit('.').next().unwrap_or(name);
    name.len() > 1 && name.starts_with(char::is_uppercase) && !name.contains(char::is_lowercase)
}

fn is_int(expr: &Expr) -> bool {
    matches!(expr.without_parens().kind, ExprKind::IntLiteral(_))
}

/// The ways out of a condition: a call goes through one of them only.
struct Ways {
    before: u32,
    most: u32,
}

impl Ways {
    fn from(before: u32) -> Self {
        Ways {
            before,
            most: before,
        }
    }

    /// What follows does not run after a way that leaves the function.
    fn add(&mut self, scan: &mut Scan, leaves: bool) {
        if !leaves {
            self.most = self.most.max(scan.on_this_way);
        }
        scan.on_this_way = self.before;
    }
}

fn leaves(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::Return(_) | StmtKind::Throw(_) => true,
        StmtKind::Block(stmts) => stmts.last().is_some_and(leaves),
        _ => false,
    }
}

/// The name of the constant that `expr` is, with its class or without.
fn constant(expr: &Expr) -> Option<&str> {
    let name = match &expr.without_parens().kind {
        ExprKind::Variable(name) => name,
        ExprKind::Member { object, name } if matches!(object.kind, ExprKind::Variable(_)) => name,
        _ => return None,
    };
    is_constant(name).then_some(name)
}

/// `0...8`, `[a, b, c]`, `3.times`: as many turns as the source says, few.
pub fn is_short(iterable: &Expr) -> bool {
    let int = |expr: &Expr| match &expr.without_parens().kind {
        ExprKind::IntLiteral(n) => Some(*n),
        _ => None,
    };
    match &iterable.without_parens().kind {
        ExprKind::Array(items) => items.len() as i64 <= FEW,
        ExprKind::IntLiteral(n) => *n <= FEW,
        ExprKind::Binary {
            left,
            operator: BinaryOp::Range | BinaryOp::RangeExclusive,
            right,
        } => match (int(left), int(right)) {
            (Some(from), Some(to)) => to.saturating_sub(from) < FEW,
            _ => false,
        },
        ExprKind::Call { callee, arguments } => {
            let is_range = matches!(&callee.kind, ExprKind::Variable(name) if name == "range");
            match arguments.as_slice() {
                [Argument::Positional(from), Argument::Positional(to)] if is_range => {
                    let (from, to) = (int(from), int(to));
                    from.zip(to)
                        .is_some_and(|(from, to)| to.saturating_sub(from) <= FEW)
                }
                _ => false,
            }
        }
        _ => false,
    }
}
