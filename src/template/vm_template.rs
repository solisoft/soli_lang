//! Views compiled to VM bytecode (prototype).
//!
//! A template whose nodes are all literal text, `<%= %>` / `<%- %>` output,
//! `if` / `unless` / `for` blocks and `<% %>` code compiles to one VM
//! function. Text and output become `__tpl_write` / `__tpl_write_raw`
//! intrinsics, which the compiler turns into `Op::TemplateWrite`: the value is
//! written into `Vm::template_out`, with no string built and no native call.
//!
//! The template's free names (`rows`, `title`, `h`) become the function's
//! parameters. At render time each gets the data value of that name, else (in
//! a partial or component) the controller's `@ivar` of that name, else the
//! template env's (a helper, a builtin), else nil — the order the
//! tree-walker's scope chain resolves them in, with its lenient undefined
//! read. A bare read of one (`<% if signed_in? %>`) calls a zero-argument
//! helper or builtin it holds, as the tree-walker does (`Op::AutoInvoke`);
//! `bind` passes the function itself, so the call happens where the view
//! reads it. A bare-call builtin (`clock`) stays a global, which the bytecode
//! calls where it is read bare, as in an action.
//!
//! A `form_with` / `fields_for` block and `<%= render "partial" %>` compile
//! too. A layout compiles as a view does: its `yield` writes the page
//! (`Vm::template_page`), and a name its view assigned comes before the data.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use crate::ast::expr::{Argument, Expr, ExprKind};
use crate::ast::stmt::{Body, FunctionDecl, Parameter, Program, Stmt, StmtKind};
use crate::ast::types::{TypeAnnotation, TypeKind};
use crate::error::RuntimeError;
use crate::interpreter::environment::inherited_field;
use crate::interpreter::value::{Instance, StrKey, Value};
use crate::span::Span;
use crate::template::parser::TemplateNode;
use crate::vm::chunk::{Constant, FunctionProto};
use crate::vm::{Compiler, Vm, VmClosure};

/// A template compiled to a VM function.
pub struct VmTemplate {
    closure: Value,
    plan: Arc<TemplatePlan>,
}

/// What `<%= yield %>` writes in a template that is not a layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Yields {
    /// The `content` its data holds, escaped: a plain value, like any other
    /// `<%= %>`. With none, an error.
    #[default]
    View,
    /// Nothing: a partial or component whose caller passed no `content`. The
    /// controller's `@content` is not one: it was written unescaped here,
    /// whatever a visitor had put in it.
    Nothing,
    /// The body of its component block, which escaped its own output.
    Body,
}

pub(super) type PlanSlot = std::sync::OnceLock<Result<Arc<TemplatePlan>, String>>;

/// Bytecode and binding metadata only. Every worker creates its own
/// closure, and supplies its own globals and request values at render time.
#[derive(Debug)]
pub(super) struct TemplatePlan {
    proto: Arc<FunctionProto>,
    params: Vec<String>,
    /// For each of `params`, whether the template reads it as a free
    /// variable (not merely assigned locally). Outside a view's lenient scope,
    /// a missing free read defers to the tree-walker so undefined-variable
    /// errors stay exact.
    free_reads: Vec<bool>,
    /// For each of `params`, whether the template reads it only as an `@ivar`
    /// (`@flash`), never bare. Both compile to the same name, but `@flash` is
    /// the data's or the controller's field, else nil: never the `flash`
    /// builtin or a helper of that name, which a bare read would then call.
    ivar_only: Vec<bool>,
    /// The bare-call builtins (`clock`) the template reads. They are not
    /// parameters: the bytecode reads each as a global and calls it where it
    /// is read bare (see [`VmTemplate::bare_call_unresolved`]).
    bare_calls: Vec<String>,
    /// Whether it calls `defined` or `const_get`, which read the scope it is
    /// rendered in (`Vm::tree_walk_env`): it is not entered as a frame of
    /// another template's render ([`component_frame`]).
    asks_scope: bool,
    /// Whether the function returns the variables the view assigned (see
    /// [`VmTemplate::render`]).
    exports: bool,
}

/// A rendered view: its text, and the variables it assigned where its layout
/// would see them on the tree-walker.
pub struct Rendered {
    pub html: String,
    pub assigned: Vec<(String, Value)>,
}

impl VmTemplate {
    /// What serve renders on the VM: every template, however small. (A view
    /// with few dynamic parts used to stay on the tree-walker: a component
    /// rendered on a VM of its own cost more than it saved. A component is
    /// now a frame of the page's render, [`component_frame`].)
    pub fn compile_for_serve(nodes: &[TemplateNode]) -> Result<Self, String> {
        Self::compile(nodes)
    }

    /// [`VmTemplate::compile`] for a layout: no template reads the names it
    /// assigns, so it returns none.
    pub fn compile_layout(nodes: &[TemplateNode]) -> Result<Self, String> {
        Self::compile_exporting(nodes, false, None)
    }

    /// Compile `nodes`, or say why they need the tree-walker.
    pub fn compile(nodes: &[TemplateNode]) -> Result<Self, String> {
        Self::compile_exporting(nodes, true, None)
    }

    /// [`VmTemplate::compile`] for a component's view rendered with its
    /// instance (the data's `this`), whose class has `members`: `this.name`
    /// for one of them reads the instance's field or calls its method.
    pub fn compile_with_this(
        nodes: &[TemplateNode],
        members: Rc<HashSet<String>>,
    ) -> Result<Self, String> {
        Self::compile_exporting(nodes, true, Some(members))
    }

    fn compile_exporting(
        nodes: &[TemplateNode],
        export: bool,
        this_members: Option<Rc<HashSet<String>>>,
    ) -> Result<Self, String> {
        Self::build_plan(nodes, export, this_members).map(Self::from_plan)
    }

    fn from_plan(plan: Arc<TemplatePlan>) -> Self {
        Self {
            closure: Value::VmClosure(Rc::new(VmClosure::new(plan.proto.clone(), Vec::new()))),
            plan,
        }
    }

    fn build_plan(
        nodes: &[TemplateNode],
        export: bool,
        this_members: Option<Rc<HashSet<String>>>,
    ) -> Result<Arc<TemplatePlan>, String> {
        let mut assigned = std::collections::BTreeSet::new();
        let mut all_assigned = std::collections::BTreeSet::new();
        let mut saves = 0u32;
        let mut body = lower_nodes(nodes, false, &mut assigned, &mut all_assigned, &mut saves)?;
        if let Some(name) = asks_about_a_computed_name(&body) {
            return Err(format!("it asks whether {name} is defined"));
        }
        // A view and its layout share one interpreter on the tree-walker, so
        // `<% title = "Posts" %>` in the view is `title` in the layout. The
        // compiled function's locals die with it: it returns them instead.
        let exports = export && !assigned.is_empty();
        if exports {
            let pairs = assigned
                .into_iter()
                .map(|name| {
                    (
                        Expr::new(ExprKind::StringLiteral(name.clone()), Span::default()),
                        Expr::new(ExprKind::Variable(name), Span::default()),
                    )
                })
                .collect();
            body.push(stmt(StmtKind::Expression(Expr::new(
                ExprKind::Hash(pairs),
                Span::default(),
            ))));
        }
        // Both compiler passes own the same immutable statements.
        let body = Body::from(body);
        // First pass: learn the free names, which the compiler resolves as
        // globals. The second compiles them as parameters, all but the
        // bare-call builtins.
        let seen = Rc::new(RefCell::new(HashSet::new()));
        compile_function(&body, &[], Some(seen.clone()), None, this_members.clone())?;
        // A bare-call builtin the view does not assign stays a global: the
        // compiler calls it where it is read bare, as it does in an action, so
        // `clock - start` is the time here as on the tree-walker. As a
        // parameter it held the function itself, `clock - start` raised, and
        // every render was done again on the tree-walker.
        let (mut bare_calls, mut params): (Vec<String>, Vec<String>) =
            seen.borrow().iter().cloned().partition(|name| {
                (crate::interpreter::builtins::is_bare_call_builtin(name)
                    || crate::vm::compiler::COMPILED_BY_NAME.contains(&name.as_str()))
                    && !all_assigned.contains(name)
            });
        bare_calls.sort();
        let free_reads: HashSet<String> = params.iter().cloned().collect();
        // A name the view assigns is a parameter too: `<% errors = @errors ?? {} %>`
        // reads the data's `errors` before replacing it, as the tree-walker
        // does. As a plain local it would read nil.
        params.extend(all_assigned);
        params.sort();
        params.dedup();
        let free_reads = params
            .iter()
            .map(|name| free_reads.contains(name))
            .collect();
        let ivar_only = ivar_only_reads(&body, &params);
        // A bare read of a parameter calls a zero-argument helper it holds
        // (`<% if signed_in? %>`), as the tree-walker's renderer does. The
        // bare-call builtins kept as globals are called by the compiler.
        let free_names = Rc::new(params.iter().cloned().collect::<HashSet<String>>());
        let proto = compile_function(&body, &params, None, Some(free_names), this_members)?;
        let asks_scope = params
            .iter()
            .chain(&bare_calls)
            .any(|name| name == "defined" || name == "const_get");
        Ok(Arc::new(TemplatePlan {
            proto,
            params,
            free_reads,
            ivar_only,
            bare_calls,
            asks_scope,
            exports,
        }))
    }

    /// The free names the template reads, in parameter order.
    pub fn params(&self) -> &[String] {
        &self.plan.params
    }

    /// Render with `data` on `vm`, a name the data lacks resolving in `vm`'s
    /// globals. An error leaves the VM reset and nothing written: the caller
    /// renders on the tree-walker instead.
    pub fn render(&self, vm: &mut Vm, data: &Value) -> Result<Rendered, RuntimeError> {
        self.render_inheriting(vm, data, None)
    }

    /// [`VmTemplate::render`] for an include: a name the data lacks reads
    /// `inherited`'s `@ivar` before `vm`'s globals.
    pub(crate) fn render_inheriting(
        &self,
        vm: &mut Vm,
        data: &Value,
        inherited: Option<&Rc<RefCell<Instance>>>,
    ) -> Result<Rendered, RuntimeError> {
        if let Some(name) = self.bare_call_unresolved(data, inherited, &vm.globals, &vm.globals) {
            return Err(RuntimeError::new(
                format!(
                    "this template calls the builtin `{name}` bare, and this render binds \
                     `{name}` too (its data, the controller or a helper): rename one of them"
                ),
                Span::default(),
            ));
        }
        let names = std::mem::take(&mut vm.globals);
        let args = self.bind(data, inherited, &[], &names, &names, false);
        vm.globals = names;
        // A read that failed inside `grouped` and reaches the view unread is
        // an error here, not the nil the page would be rendered on.
        let args = args.map_err(|unbound| RuntimeError::General {
            message: match unbound {
                Unbound::Failed(message) => message,
                Unbound::Missing(name) => format!("Undefined variable: {name}"),
            },
            span: Span::default(),
        })?;
        self.run(vm, args)
    }

    /// The first bare-call builtin the template reads (`clock`) that is not,
    /// for this render, the builtin its bytecode calls: the data or the
    /// inherited controller binds the name (a controller's `@clock`, even to
    /// nil), or a helper or an app function took it where the tree-walker
    /// looks (`names`) or where the bytecode reads it (`globals`). Such a
    /// render goes to the tree-walker, which resolves the name as it always
    /// has.
    fn bare_call_unresolved(
        &self,
        data: &Value,
        inherited: Option<&Rc<RefCell<Instance>>>,
        names: &ahash::AHashMap<String, Value>,
        globals: &ahash::AHashMap<String, Value>,
    ) -> Option<&str> {
        self.plan
            .bare_calls
            .iter()
            .map(String::as_str)
            .find(|&name| {
                data_binds(data, name)
                    || inherited.is_some_and(|controller| {
                        inherited_field(&controller.borrow(), name).is_some()
                    })
                    || !is_builtin(bound(names, name).as_ref(), name)
                    || !is_builtin(bound(globals, name).as_ref(), name)
            })
    }

    /// The template's arguments: each free name's value in `assigned` (what a
    /// layout's view assigned), else its data value, else the inherited
    /// controller's `@ivar` of that name, else its value in `names` (the
    /// view's scope past its data), else an app class or constant in
    /// `globals` (the worker's), else nil.
    ///
    /// Under `strict` undefined-variable checking, a free read none of them
    /// binds is [`Unbound::Missing`]: the tree-walker renders the view, so
    /// its error stays exact. That takes precedence over a `grouped` read
    /// that failed ([`Unbound::Failed`]), as it did when it was checked first.
    /// One pass over the names, keyed by `&str`: a render used to look each
    /// one up twice, allocating a key every time.
    fn bind(
        &self,
        data: &Value,
        inherited: Option<&Rc<RefCell<Instance>>>,
        assigned: &[(String, Value)],
        names: &ahash::AHashMap<String, Value>,
        globals: &ahash::AHashMap<String, Value>,
        strict: bool,
    ) -> Result<Vec<Value>, Unbound<'_>> {
        let hash = match data {
            Value::Hash(map) => Some(map.borrow()),
            _ => None,
        };
        let controller = inherited.map(|controller| controller.borrow());
        // A name the data does not hold is the controller's to give, in this
        // request or in the next.
        let key_holds_ivars = crate::template::response_cache::take_key_holds_ivars();
        let mut reads_ivars = false;
        let mut args = Vec::with_capacity(self.plan.params.len());
        for ((name, &free), &ivar_only) in self
            .plan
            .params
            .iter()
            .zip(&self.plan.free_reads)
            .zip(&self.plan.ivar_only)
        {
            let name = name.as_str();
            // A component's instance is the data's `this`.
            let key = match name {
                crate::vm::compiler_exprs::TEMPLATE_THIS => "this",
                _ => name,
            };
            let in_data = || hash.as_ref().and_then(|map| map.get(&StrKey(key)));
            let found = if let Some((_, value)) = assigned.iter().find(|(n, _)| n == name) {
                Some(value.clone())
            } else if name == "locals" {
                // Always a hash: the data, or an empty one when the data is not
                // a hash (a partial rendered with no locals).
                args.push(match data {
                    Value::Hash(_) => data.clone(),
                    _ => Value::Hash(Rc::new(RefCell::new(
                        crate::interpreter::value::HashPairs::default(),
                    ))),
                });
                continue;
            } else if let Some(value) = in_data() {
                // A controller `@ivar` set inside `grouped(fn() { ... })`
                // arrives as a placeholder; the tree-walker resolves it on
                // read, as this does below — and a read that failed is that
                // failure, not nil.
                Some(value.clone())
            } else if let Some(value) = controller.as_ref().and_then(|c| inherited_field(c, name)) {
                reads_ivars = true;
                Some(value)
            } else if ivar_only {
                reads_ivars = true;
                None
            } else {
                // Past the view's scope, the app's classes and constants (a
                // service in `app/services`, `const LIMIT = 3` beside it),
                // which only the worker's globals hold: the tree-walker read
                // them from the interpreter that loaded them. A constant is
                // known by its capital: an unset `@flash` is the free name
                // `flash` too, and must stay nil, not the `flash` builtin.
                bound(names, name).or_else(|| match globals.get(name) {
                    Some(class @ Value::Class(_)) => Some(class.clone()),
                    Some(constant) if name.starts_with(char::is_uppercase) => {
                        Some(constant.clone())
                    }
                    _ => {
                        reads_ivars |= free;
                        None
                    }
                })
            };
            match found {
                Some(value) => args.push(value),
                None if strict && free => return Err(Unbound::Missing(name)),
                None => args.push(Value::Null),
            }
        }
        if reads_ivars && controller.is_some() && !key_holds_ivars {
            soli_ctx::render_reads::note_request();
        }
        // Forced once no borrow of the data or the controller is held.
        drop(hash);
        drop(controller);
        for arg in &mut args {
            if matches!(arg, Value::Deferred(_)) {
                *arg = arg.force_checked().map_err(Unbound::Failed)?;
            }
        }
        Ok(args)
    }

    fn run(&self, vm: &mut Vm, args: Vec<Value>) -> Result<Rendered, RuntimeError> {
        vm.template_out.clear();
        vm.template_captures.clear();
        // The page leaves with the result (`mem::take` below), so each render
        // starts from an empty buffer: one of the tree-walker's pooled page
        // buffers, of its size. A VM-compiled partial rendered per row used to
        // allocate 4096 bytes and free them again each time.
        if vm.template_out.capacity() == 0 {
            vm.template_out = crate::template::renderer::take_render_buffer(4096);
        }
        match vm.call_value_direct(self.closure.clone(), &args, Span::default()) {
            Ok(result) => {
                let assigned = match (self.plan.exports, result) {
                    (true, Value::Hash(map)) => map
                        .borrow()
                        .iter()
                        .map(|(k, v)| (k.to_value().to_string(), v.clone()))
                        .collect(),
                    _ => Vec::new(),
                };
                // A small page leaves as a tight copy and its buffer goes back
                // to the pool, as the tree-walker's does.
                Ok(Rendered {
                    html: crate::template::renderer::finish_render_buffer(std::mem::take(
                        &mut vm.template_out,
                    )),
                    assigned,
                })
            }
            Err(e) => {
                vm.reset();
                vm.template_out.clear();
                vm.template_captures.clear();
                Err(e)
            }
        }
    }
}

/// Why [`VmTemplate::bind`] gave no arguments.
enum Unbound<'a> {
    /// A free read nothing binds, under strict checking.
    Missing(&'a str),
    /// A `grouped` read that failed.
    Failed(String),
}

/// Whether the data has a key `name`, whatever its value: the tree-walker
/// then reads that value, not a builtin of the same name.
fn data_binds(data: &Value, name: &str) -> bool {
    match data {
        Value::Hash(map) => map.borrow().get(&StrKey(name)).is_some(),
        _ => false,
    }
}

/// `name` in a view's scope `map`, else the builtin registered on first use
/// ([`crate::interpreter::builtins::lazy`]) that the scope's copy lacks.
fn bound(map: &ahash::AHashMap<String, Value>, name: &str) -> Option<Value> {
    match map.get(name) {
        Some(value) => Some(value.clone()),
        None => crate::interpreter::environment::resolve_lazy_global(name),
    }
}

/// Whether `value` is the builtin function `name` itself.
fn is_builtin(value: Option<&Value>, name: &str) -> bool {
    matches!(value, Some(Value::NativeFunction(native)) if native.name == name)
}

/// For each of `params`, whether `body` reads it as `@name` and never bare.
fn ivar_only_reads(body: &[Stmt], params: &[String]) -> Vec<bool> {
    let mut ivars = HashSet::new();
    let mut bare = HashSet::new();
    crate::ast::walk::walk_stmts(body, &mut |_| {}, &mut |expr| match &expr.kind {
        ExprKind::Member { object, name } | ExprKind::SafeMember { object, name }
            if matches!(object.kind, ExprKind::This) =>
        {
            ivars.insert(name.clone());
        }
        ExprKind::Variable(name) => {
            bare.insert(name.clone());
        }
        _ => {}
    });
    params
        .iter()
        .map(|name| ivars.contains(name) && !bare.contains(name))
        .collect()
}

fn compile_function(
    body: &Body,
    params: &[String],
    seen: Option<Rc<RefCell<HashSet<String>>>>,
    free_names: Option<Rc<HashSet<String>>>,
    this_members: Option<Rc<HashSet<String>>>,
) -> Result<Arc<FunctionProto>, String> {
    let span = Span::default();
    let decl = FunctionDecl {
        type_params: Vec::new(),
        name: crate::vm::compiler::TEMPLATE_FUNCTION.to_string(),
        params: params
            .iter()
            .map(|name| Parameter {
                name: name.clone(),
                type_annotation: TypeAnnotation::new(TypeKind::Named("Any".to_string()), span),
                default_value: None,
                span,
                is_block_param: false,
            })
            .collect(),
        return_type: None,
        body: body.clone(),
        span,
    };
    let program = Program::new(vec![Stmt::new(StmtKind::function(decl), span, None)]);
    let module = Compiler::compile_template(&program, seen, free_names, this_members)
        .map_err(|e| format!("compile: {e}"))?;
    module
        .main
        .chunk
        .constants
        .iter()
        .find_map(|c| match c {
            Constant::Function(proto) => Some(proto.clone()),
            _ => None,
        })
        .ok_or_else(|| "compile: no function".to_string())
}

/// The statements a template's nodes stand for. `assigned` collects the names
/// a code block binds where the layout would see them: not inside a `for` or a
/// `form_with` block (each is a scope of its own on the tree-walker).
fn lower_nodes(
    nodes: &[TemplateNode],
    in_for: bool,
    assigned: &mut std::collections::BTreeSet<String>,
    all_assigned: &mut std::collections::BTreeSet<String>,
    saves: &mut u32,
) -> Result<Vec<Stmt>, String> {
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        match node {
            TemplateNode::Literal(text) => {
                let literal = Expr::new(ExprKind::StringLiteral(text.clone()), Span::default());
                out.push(write_stmt(literal, false));
            }
            TemplateNode::CoreOutput { expr, escaped, .. } => {
                out.push(write_stmt(expr.clone(), *escaped));
            }
            TemplateNode::CoreCodeBlock { stmts, .. } => {
                let names: Vec<String> = stmts.iter().filter_map(bare_name_assigned).collect();
                if !in_for {
                    assigned.extend(names.iter().cloned());
                }
                all_assigned.extend(names);
                out.extend(stmts.iter().cloned())
            }
            TemplateNode::If {
                condition,
                body,
                else_body,
                ..
            } => {
                let then_branch = Box::new(block(lower_nodes(
                    body,
                    in_for,
                    assigned,
                    all_assigned,
                    saves,
                )?));
                let else_branch = match else_body {
                    Some(nodes) => Some(Box::new(block(lower_nodes(
                        nodes,
                        in_for,
                        assigned,
                        all_assigned,
                        saves,
                    )?))),
                    None => None,
                };
                out.push(stmt(StmtKind::If {
                    condition: condition.clone(),
                    then_branch,
                    else_branch,
                }));
            }
            // `hash.each do |k, v|`: the key and the value of each entry, as
            // in a script; over an array, the element and its index, which a
            // view has always given. Which one is known once the iterable is.
            TemplateNode::For {
                var,
                index_var: Some(second),
                each_pair: true,
                iterable,
                body,
                ..
            } => {
                let name = |part: &str| format!("__tpl_each_{part}_{}", *saves);
                let (source, pairs, item, index) =
                    (name("source"), name("pairs"), name("item"), name("index"));
                *saves += 1;
                let entry = |at: i64, otherwise: &str| {
                    expr(ExprKind::If {
                        condition: Box::new(var_expr(&pairs)),
                        then_branch: Box::new(expr(ExprKind::Index {
                            object: Box::new(var_expr(&item)),
                            index: Box::new(expr(ExprKind::IntLiteral(at))),
                        })),
                        else_branch: Some(Box::new(var_expr(otherwise))),
                    })
                };
                let mut inner = vec![
                    let_stmt(var, entry(0, &item)),
                    let_stmt(second, entry(1, &index)),
                ];
                inner.extend(lower_nodes(body, true, assigned, all_assigned, saves)?);
                let is_hash = call_expr("__tpl_is_hash", vec![var_expr(&source)]);
                out.push(block(vec![
                    let_stmt(&source, iterable.clone()),
                    let_stmt(&pairs, is_hash),
                    stmt(StmtKind::For {
                        variable: item.clone(),
                        index_variable: Some(index.clone()),
                        iterable: call_expr("__tpl_iter", vec![var_expr(&source)]),
                        body: Box::new(block(inner)),
                    }),
                ]));
            }
            TemplateNode::For {
                var,
                index_var,
                iterable,
                body,
                ..
            } => {
                // The renderer iterates a hash as `[key, value]` pairs and
                // forces a `grouped {}` placeholder; `__tpl_iter` does both.
                let iterable = Expr::new(
                    ExprKind::Call {
                        callee: Box::new(Expr::new(
                            ExprKind::Variable("__tpl_iter".to_string()),
                            Span::default(),
                        )),
                        arguments: vec![Argument::Positional(iterable.clone())],
                    },
                    Span::default(),
                );
                out.push(stmt(StmtKind::For {
                    variable: var.clone(),
                    index_variable: index_var.clone(),
                    iterable,
                    body: Box::new(block(lower_nodes(
                        body,
                        true,
                        assigned,
                        all_assigned,
                        saves,
                    )?)),
                }));
            }
            // `<%- component "card", props do %> body <%- end %>`: the body is
            // captured as the `content` slot, then the component renders with
            // it, as the renderer does (`render_component_block`). A named slot
            // (`c.slot("x") do … end`) is a `content_for` in the body.
            TemplateNode::Component { parts, body, .. } => {
                out.push(call_stmt("__tpl_slots_start", vec![]));
                out.push(call_stmt("__tpl_capture_start", vec![]));
                out.extend(lower_nodes(body, in_for, assigned, all_assigned, saves)?);
                let props = parts
                    .props
                    .clone()
                    .unwrap_or_else(|| Expr::new(ExprKind::Null, Span::default()));
                out.push(call_stmt(
                    "__tpl_component",
                    vec![
                        parts.name.clone(),
                        props,
                        call_expr("__tpl_capture_end", vec![]),
                    ],
                ));
                out.push(call_stmt("__tpl_slots_end", vec![]));
            }
            // See [`Yields`].
            TemplateNode::Yield(None) => {
                let locals = Expr::new(ExprKind::Variable("locals".to_string()), Span::default());
                out.push(call_stmt("__tpl_yield", vec![locals]));
            }
            TemplateNode::Yield(Some(name)) => {
                let name = Expr::new(ExprKind::StringLiteral(name.clone()), Span::default());
                out.push(call_stmt("__tpl_yield_named", vec![name]));
            }
            TemplateNode::ContentFor { name, body, .. } => {
                out.push(call_stmt("__tpl_capture_start", vec![]));
                out.extend(lower_nodes(body, in_for, assigned, all_assigned, saves)?);
                let name = Expr::new(ExprKind::StringLiteral(name.clone()), Span::default());
                out.push(call_stmt(
                    "__tpl_content_for",
                    vec![name, call_expr("__tpl_capture_end", vec![])],
                ));
            }
            // The tree-walker pushes a scope, binds the builder there, writes
            // `open()` / `close()` raw, and pops. Locals here are the
            // function's, so the previous value of the builder's name is kept
            // and put back. The body is a child scope: a name it assigns is
            // not handed to the layout, as a `for` body's is not. The `let`
            // sits in its own block — at the function's top level a `let`
            // would be a global.
            TemplateNode::FormWith { parts, body, .. } => {
                let saved = format!("__tpl_form_scope_{}", *saves);
                *saves += 1;
                all_assigned.insert(parts.var.clone());
                let mut inner = Vec::new();
                inner.push(let_stmt(&saved, var_expr(&parts.var)));
                inner.push(assign_stmt(&parts.var, parts.builder_expr.clone()));
                inner.push(write_stmt(parts.open_expr.clone(), false));
                inner.extend(lower_nodes(body, true, assigned, all_assigned, saves)?);
                inner.push(write_stmt(parts.close_expr.clone(), false));
                inner.push(assign_stmt(&parts.var, var_expr(&saved)));
                out.push(block(inner));
            }
            // `<%= render "name" %>` / `<%= render "name", ctx %>`. The paren
            // form and `<%- render %>` are ordinary calls and already compile.
            // No context means the view's own data (`locals`), and the partial
            // is written raw: it escaped its own output.
            TemplateNode::Partial { name, context, .. } => {
                let name_expr = Expr::new(ExprKind::StringLiteral(name.clone()), Span::default());
                let data_expr = match context {
                    Some(expr) => expr.clone(),
                    None => var_expr("locals"),
                };
                out.push(call_stmt("__tpl_partial", vec![name_expr, data_expr]));
            }
        }
    }
    Ok(out)
}

fn call_expr(name: &str, args: Vec<Expr>) -> Expr {
    Expr::new(
        ExprKind::Call {
            callee: Box::new(Expr::new(
                ExprKind::Variable(name.to_string()),
                Span::default(),
            )),
            arguments: args.into_iter().map(Argument::Positional).collect(),
        },
        Span::default(),
    )
}

fn call_stmt(name: &str, args: Vec<Expr>) -> Stmt {
    stmt(StmtKind::Expression(call_expr(name, args)))
}

crate::request_local! {
    /// The `TemplateCache` rendering the view on this thread's VM, for
    /// `Op::TemplateComponent` and `Op::TemplatePartial`: the include renders
    /// through it, as the tree-walker's partial renderer does. Set only for
    /// the render's length.
    static RENDERING_CACHE: std::cell::Cell<*const crate::template::TemplateCache> =
        const { std::cell::Cell::new(std::ptr::null()) };
}

/// Sets [`RENDERING_CACHE`] for a render and puts back, on drop, the value it
/// replaced: a partial rendered inside a view ends before the view does.
struct RenderingCache(*const crate::template::TemplateCache);

impl RenderingCache {
    fn set(cache: &crate::template::TemplateCache) -> Self {
        RenderingCache(RENDERING_CACHE.with(|c| c.replace(cache as *const _)))
    }
}

impl Drop for RenderingCache {
    fn drop(&mut self) {
        RENDERING_CACHE.with(|c| c.set(self.0));
    }
}

/// A component block's render (`Op::TemplateComponent`), as the renderer's
/// `TemplateNode::Component` arm does it: the props when they are a hash, the
/// captured body as `content`, the name resolved under `components/` unless it
/// carries a `/` or a `.`.
pub(crate) fn render_component_block(
    name: &Value,
    props: &Value,
    content: Value,
) -> Result<String, String> {
    use crate::interpreter::value::{HashKey, HashPairs};
    let name: &str = match name {
        Value::String(s) => s,
        other => {
            return Err(format!(
                "component name must evaluate to string, got {}",
                other.type_name()
            ))
        }
    };
    let mut map = HashPairs::default();
    if let Value::Hash(props) = props {
        for (k, v) in props.borrow().iter() {
            map.insert(k.clone(), v.clone());
        }
    }
    map.insert(HashKey::String("content".into()), content);
    let data = Value::Hash(Rc::new(RefCell::new(map)));
    let path: std::borrow::Cow<str> = if name.contains('/') || name.contains('.') {
        name.into()
    } else {
        format!("components/{name}").into()
    };
    let rendering = RENDERING_CACHE.with(|c| c.get());
    if rendering.is_null() {
        return crate::interpreter::builtins::template::get_template_cache()?
            .render_component_body(&path, &data);
    }
    // SAFETY: set by `render_view` from a `&TemplateCache` that outlives the
    // render, cleared when it ends (`RenderingCache`), and read only on this
    // thread, inside that render.
    unsafe { &*rendering }.render_component_body(&path, &data)
}

/// A component's compiled function and the arguments it is called with.
pub(crate) type ComponentCall = (Rc<VmClosure>, Vec<Value>);

/// A `component "name" do … end` that the VM rendering the page enters as a
/// frame of that render: the component's compiled function and its
/// arguments, its output written straight to the page's buffer. A component
/// rendered through [`render_component_block`] took a VM of its own, a
/// nested run of the dispatch loop and a page of its own, copied into the
/// caller's: a page of 50 small components spent 12 % more than with them on
/// the tree-walker.
///
/// `None` when the component takes [`render_component_block`]: the view log,
/// dev prop warnings or a span log watch includes there. A component class,
/// a Markdown template, one that
/// does not compile, asks about its scope (`defined`), or whose free names do
/// not all bind are rendered there too.
pub(crate) fn component_frame(
    vm: &Vm,
    name: &Value,
    props: &Value,
    content: &Value,
) -> Result<Option<ComponentCall>, String> {
    use crate::interpreter::value::{HashKey, HashPairs};
    if crate::serve::view_log::is_enabled()
        || crate::serve::template_warnings::is_enabled()
        || crate::serve::span_log::is_enabled()
    {
        return Ok(None);
    }
    let Some(names) = vm.template_names.as_ref() else {
        return Ok(None);
    };
    let Value::String(name) = name else {
        return Ok(None);
    };
    let rendering = RENDERING_CACHE.with(|c| c.get());
    if rendering.is_null() {
        return Ok(None);
    }
    // SAFETY: as in `render_component_block`: set by `render_view` from a
    // `&TemplateCache` that outlives the render, read only on this thread.
    let cache = unsafe { &*rendering };
    // Bare names already have a cache keyed by the original spelling.
    // Keep explicit paths on the block form's partial resolution rules.
    let kind = if name.contains('/') || name.contains('.') {
        crate::template::IncludeKind::Partial
    } else {
        crate::template::IncludeKind::Component
    };
    let entry = cache.include_entry(name, kind)?;
    let Some(class_name) = &entry.component_class else {
        return Ok(None);
    };
    if entry.markdown
        || crate::interpreter::builtins::template::get_view_helper(class_name)
            .is_some_and(|helper| matches!(helper, Value::Class(_)))
    {
        return Ok(None);
    }
    let Ok(compiled) = compiled_view(&entry.nodes, false, &entry.path, cache) else {
        return Ok(None);
    };
    if compiled.plan.asks_scope {
        return Ok(None);
    }
    let mut map = HashPairs::default();
    if let Value::Hash(props) = props {
        for (k, v) in props.borrow().iter() {
            map.insert(k.clone(), v.clone());
        }
    }
    map.insert(HashKey::String("content".into()), content.clone());
    // The controller's `@ivars`, as `render_include` gives them: entries of
    // a template that reads its data whole, names past the data otherwise.
    let controller = crate::interpreter::builtins::template::current_controller_instance();
    let inherited = match controller {
        Some(controller) if entry.reads_data => {
            soli_ctx::render_reads::note_request();
            crate::interpreter::builtins::template::inherit_controller_fields(
                &mut map,
                &controller.borrow(),
            );
            None
        }
        controller => controller,
    };
    let data = Value::Hash(Rc::new(RefCell::new(map)));
    if compiled
        .bare_call_unresolved(&data, inherited.as_ref(), names, vm.globals.as_map())
        .is_some()
    {
        return Ok(None);
    }
    let strict = !crate::interpreter::executor::template_lenient_vars_enabled();
    let args = match compiled.bind(
        &data,
        inherited.as_ref(),
        &[],
        names,
        vm.globals.as_map(),
        strict,
    ) {
        Ok(args) => args,
        Err(Unbound::Missing(_)) => return Ok(None),
        Err(Unbound::Failed(message)) => return Err(message),
    };
    let Value::VmClosure(closure) = &compiled.closure else {
        return Ok(None);
    };
    Ok(Some((closure.clone(), args)))
}

/// `<%= render "name" %>` (`Op::TemplatePartial`), as the renderer's
/// `TemplateNode::Partial` arm does it: the name is resolved by
/// `render_partial` (the `_` prefix, `components/` left clean), and `data` is
/// whatever the tag's context evaluated to — the view's own data when the tag
/// gave none. Nothing is added to it, as `partial()` adds nothing: the helpers
/// resolve in the template env and the controller's `@ivars` in the include's
/// scope.
pub(crate) fn render_partial_block(name: &Value, data: &Value) -> Result<String, String> {
    // Borrowed: formatting it into a new `String` cost 2% of an include.
    let name: &str = match name {
        Value::String(s) => s,
        other => {
            return Err(format!(
                "partial name must evaluate to string, got {}",
                other.type_name()
            ))
        }
    };
    let rendering = RENDERING_CACHE.with(|c| c.get());
    if rendering.is_null() {
        return crate::interpreter::builtins::template::get_template_cache()?
            .render_partial(name, data);
    }
    // SAFETY: set by `render_view` from a `&TemplateCache` that outlives the
    // render, cleared when it ends (`RenderingCache`), and read only on this
    // thread, inside that render.
    unsafe { &*rendering }.render_partial(name, data)
}

/// A name the template computes and passes to `defined` or `const_get`:
/// they would read the VM's globals, not the template's scope. A literal name
/// is a local of the compiled function (its own, or a parameter its data
/// binds), which the compiler answers.
fn asks_about_a_computed_name(body: &[Stmt]) -> Option<String> {
    let mut computed = false;
    crate::ast::walk::walk_stmts(body, &mut |_| {}, &mut |expr| {
        if let ExprKind::Call { callee, arguments } = &expr.kind {
            if matches!(&callee.kind, ExprKind::Variable(f) if f == "defined" || f == "const_get")
                && !matches!(
                    arguments.first(),
                    Some(Argument::Positional(Expr {
                        kind: ExprKind::StringLiteral(_),
                        ..
                    }))
                )
            {
                computed = true;
            }
        }
    });
    computed.then(|| "a computed name".to_string())
}

/// The bare name a code-block statement binds, if any (`x = …`, `x += …`,
/// `let x = …`).
fn bare_name_assigned(stmt: &Stmt) -> Option<String> {
    match &stmt.kind {
        StmtKind::Let { name, .. } | StmtKind::Const { name, .. } => Some(name.clone()),
        StmtKind::Expression(expr) => match &expr.kind {
            ExprKind::Assign { target, .. } | ExprKind::CompoundAssign { target, .. } => {
                match &target.kind {
                    ExprKind::Variable(name) => Some(name.clone()),
                    _ => None,
                }
            }
            _ => None,
        },
        _ => None,
    }
}

fn var_expr(name: &str) -> Expr {
    expr(ExprKind::Variable(name.to_string()))
}

fn expr(kind: ExprKind) -> Expr {
    Expr::new(kind, Span::default())
}

fn let_stmt(name: &str, value: Expr) -> Stmt {
    stmt(StmtKind::Let {
        name: name.to_string(),
        type_annotation: None,
        initializer: Some(value),
    })
}

fn assign_stmt(name: &str, value: Expr) -> Stmt {
    stmt(StmtKind::Expression(Expr::new(
        ExprKind::Assign {
            target: Box::new(var_expr(name)),
            value: Box::new(value),
        },
        Span::default(),
    )))
}

fn write_stmt(value: Expr, escaped: bool) -> Stmt {
    let name = if escaped {
        "__tpl_write"
    } else {
        "__tpl_write_raw"
    };
    let callee = Expr::new(ExprKind::Variable(name.to_string()), Span::default());
    stmt(StmtKind::Expression(Expr::new(
        ExprKind::Call {
            callee: Box::new(callee),
            arguments: vec![Argument::Positional(value)],
        },
        Span::default(),
    )))
}

fn block(stmts: Vec<Stmt>) -> Stmt {
    stmt(StmtKind::Block(stmts))
}

fn stmt(kind: StmtKind) -> Stmt {
    Stmt::new(kind, Span::default(), None)
}

// --- Serving views on the VM ---

thread_local! {
    /// This worker thread's VMs for views, and with each the names a view resolves past
    /// its data (`core_eval::template_env_bindings`: builtins, view and route
    /// helpers). The VM's globals start as the worker's (`set_worker_globals`), so
    /// a model method a view calls resolves the classes it would on an action.
    /// `install_form_builder_globals` then adds the few template-only names a
    /// `FormBuilder` method calls (`_form_safe_url`, `attr`, …): those methods
    /// are JIT-compiled onto this VM, and the worker never held them. A name
    /// written in the view itself still resolves in the view's scope.
    /// Boxed: a `Vm` is large, and a render takes one out of the pool and puts
    /// it back — by value that was two copies of the whole VM per partial.
    #[allow(clippy::vec_box)] // the point: a pointer moves, not the VM
    static VIEW_VMS: RefCell<Vec<Box<ViewVm>>> = const { RefCell::new(Vec::new()) };
    /// Bumped whenever the pool is emptied: a VM taken out before then is
    /// not put back, since it holds the old globals.
    static POOL_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The worker VM's globals, set by serve at boot and on reload.
    static WORKER_GLOBALS: RefCell<Option<ahash::AHashMap<String, Value>>> =
        const { RefCell::new(None) };
    /// Per-worker closures keyed by node address, layout mode and component
    /// class. A weak pointer reserves the node address without retaining the
    /// parsed tree after an eviction or reload.
    #[allow(clippy::type_complexity)]
    static COMPILED: RefCell<lru::LruCache<(usize, bool, usize), (CompiledFor, Result<Rc<VmTemplate>, String>), ahash::RandomState>> =
        RefCell::new(lru::LruCache::unbounded_with_hasher(ahash::RandomState::new()));
}

/// What a [`COMPILED`] entry was compiled from.
type CompiledFor = (
    std::sync::Weak<Vec<TemplateNode>>,
    Option<Rc<crate::interpreter::value::Class>>,
);

/// How [`render_view`] rendered a view.
pub enum ViewRender {
    /// On the VM.
    Rendered(Rendered),
    /// The render failed with this message: the view does not compile, or
    /// it raised, or a value it is given is a read that failed.
    Failed(String),
}

/// A template's name in an error: its path under the views directory, or
/// the whole path when it lives elsewhere (an engine's views).
fn view_name(path: &std::path::Path, cache: &crate::template::TemplateCache) -> String {
    path.strip_prefix(cache.views_dir())
        .unwrap_or(path)
        .display()
        .to_string()
}

fn kind_name(layout: bool) -> &'static str {
    if layout {
        "layout"
    } else {
        "view"
    }
}

/// Render a view on this thread's VM, or say that the tree-walker must:
/// views off, a view that does not compile, a render whose bare `clock` the
/// data or a helper rebinds, a view the VM refused or failed before, or a
/// render the VM refused or failed now. A failed render wrote nothing; the
/// caller renders the view again on the tree-walker, which raises the error
/// with its file and line — and when it raises none, hands back the
/// [`VmFailure`]. `inherited` is a partial's or component's controller, whose
/// `@ivars` a name its data lacks reads, as `env` does on the tree-walker.
pub fn render_view(
    nodes: &Arc<Vec<TemplateNode>>,
    data: &Value,
    inherited: Option<&Rc<RefCell<Instance>>>,
    env: &Rc<RefCell<crate::interpreter::environment::Environment>>,
    cache: &crate::template::TemplateCache,
    path: &std::path::Path,
) -> ViewRender {
    render_on_vm(nodes, data, inherited, env, cache, path, None, None)
}

/// [`render_view`] for a partial or a component, which `yields` that.
pub fn render_included(
    nodes: &Arc<Vec<TemplateNode>>,
    data: &Value,
    inherited: Option<&Rc<RefCell<Instance>>>,
    env: &Rc<RefCell<crate::interpreter::environment::Environment>>,
    cache: &crate::template::TemplateCache,
    path: &std::path::Path,
    yields: Yields,
) -> ViewRender {
    render_on_vm(nodes, data, inherited, env, cache, path, None, Some(yields))
}

/// [`render_view`] for a layout around `page`. It reads the names its view
/// assigned in `env`, the scope they share on the tree-walker. The page is
/// back in `page` when the render ends.
pub fn render_layout(
    nodes: &Arc<Vec<TemplateNode>>,
    data: &Value,
    env: &Rc<RefCell<crate::interpreter::environment::Environment>>,
    cache: &crate::template::TemplateCache,
    path: &std::path::Path,
    page: &mut String,
) -> ViewRender {
    render_on_vm(nodes, data, None, env, cache, path, Some(page), None)
}

/// `nodes` compiled for this thread (once), or why it does not compile.
fn compiled_view(
    nodes: &Arc<Vec<TemplateNode>>,
    layout: bool,
    path: &std::path::Path,
    cache: &crate::template::TemplateCache,
) -> Result<Rc<VmTemplate>, String> {
    compiled_view_for(nodes, layout, None, path, cache)
}

/// The `@ivars` of `controller` that the template `nodes` names. `None` when
/// it does not compile.
pub(super) fn inherited_reads(
    nodes: &Arc<Vec<TemplateNode>>,
    path: &std::path::Path,
    cache: &crate::template::TemplateCache,
    controller: &Instance,
) -> Option<Vec<(crate::interpreter::value::SoliStr, Value)>> {
    // ignored: a view that does not compile says so when it renders
    let compiled = compiled_view(nodes, false, path, cache).ok()?;
    let named = compiled.plan.params.iter().filter_map(|name| {
        inherited_field(controller, name).map(|value| (name.as_str().into(), value))
    });
    Some(named.collect())
}

/// The instance a component's view is rendered with: its data's `this`
/// ([`crate::template::instantiate_component_class`]).
fn component_instance(data: &Value) -> Option<Rc<RefCell<Instance>>> {
    let Value::Hash(map) = data else {
        return None;
    };
    match map.borrow().get(&StrKey("this")) {
        Some(Value::Instance(instance)) => Some(instance.clone()),
        _ => None,
    }
}

/// The names `this.name` reaches on `instance`: its fields (a prop, or one
/// its `before_render` set), and its class's methods and declared fields,
/// its ancestors' and its modules' included.
fn instance_members(instance: &Rc<RefCell<Instance>>) -> HashSet<String> {
    let instance = instance.borrow();
    let mut members: HashSet<String> = instance.fields.keys().map(|k| k.to_string()).collect();
    let mut current = Some(instance.class.clone());
    while let Some(class) = current {
        members.extend(class.vm_methods.borrow().keys().cloned());
        members.extend(class.native_methods.keys().cloned());
        members.extend(class.declared_fields.borrow().iter().cloned());
        for module in class.included_modules.borrow().iter() {
            members.extend(module.vm_methods.borrow().keys().cloned());
            members.extend(module.native_methods.keys().cloned());
        }
        current = class.superclass.clone();
    }
    members
}

/// [`compiled_view`], for a component's view rendered with `this`, its
/// instance: one compiled form per class, from the first instance's members.
fn compiled_view_for(
    nodes: &Arc<Vec<TemplateNode>>,
    layout: bool,
    this: Option<&Rc<RefCell<Instance>>>,
    path: &std::path::Path,
    cache: &crate::template::TemplateCache,
) -> Result<Rc<VmTemplate>, String> {
    let this_class = this.map(|instance| instance.borrow().class.clone());
    let class_key = this_class
        .as_ref()
        .map_or(0, |class| Rc::as_ptr(class) as usize);
    let key = (Arc::as_ptr(nodes) as usize, layout, class_key);
    COMPILED.with(|compiled_views| {
        let mut compiled_views = compiled_views.borrow_mut();
        if let Some((_, compiled)) = compiled_views.get(&key) {
            return compiled.clone();
        }
        let compiled = if let Some(instance) = this.filter(|_| !layout) {
            // Member lookup depends on the worker's component class.
            VmTemplate::compile_with_this(nodes, Rc::new(instance_members(instance)))
        } else if crate::debug::is_debuggee() {
            // A debug thread emits local-variable metadata for its own VM.
            VmTemplate::compile_exporting(nodes, !layout, None)
        } else {
            // Only take the shared lock on a worker miss. Release it before
            // compiling and never install old bytecode on a reloaded path.
            let plans = cache.cache.read().ok().and_then(|entries| {
                entries
                    .get(path)
                    .filter(|entry| Arc::ptr_eq(&entry.nodes, nodes))
                    .map(|entry| entry.plans.clone())
            });
            match plans {
                Some(slots) => slots[usize::from(layout)]
                    .get_or_init(|| VmTemplate::build_plan(nodes, !layout, None))
                    .clone()
                    .map(VmTemplate::from_plan),
                None => VmTemplate::compile_exporting(nodes, !layout, None),
            }
        };
        let compiled = compiled.map(Rc::new).map_err(|reason| {
            format!(
                "the VM cannot compile {} '{}': {reason}",
                kind_name(layout),
                view_name(path, cache)
            )
        });
        // The parsed cache can evict a view without notifying this worker.
        // Grow on demand instead of reserving 500 entries on every thread.
        if compiled_views.len() >= super::TEMPLATE_CACHE_MAX_SIZE {
            compiled_views.pop_lru();
        }
        compiled_views.put(key, ((Arc::downgrade(nodes), this_class), compiled.clone()));
        compiled
    })
}

#[allow(clippy::too_many_arguments)]
fn render_on_vm(
    nodes: &Arc<Vec<TemplateNode>>,
    data: &Value,
    inherited: Option<&Rc<RefCell<Instance>>>,
    env: &Rc<RefCell<crate::interpreter::environment::Environment>>,
    cache: &crate::template::TemplateCache,
    path: &std::path::Path,
    page: Option<&mut String>,
    included: Option<Yields>,
) -> ViewRender {
    let layout = page.is_some();
    // A render does not suspend its request (`serve::coroutine`).
    #[cfg(not(target_arch = "wasm32"))]
    let _no_yield = crate::serve::coroutine::NoYield::enter();
    let this = match layout {
        true => None,
        false => component_instance(data),
    };
    let compiled = match compiled_view_for(nodes, layout, this.as_ref(), path, cache) {
        Ok(compiled) => compiled,
        Err(message) => return ViewRender::Failed(message),
    };
    // What the view assigned, where its layout reads it.
    let assigned = match layout {
        true => env.borrow().own_bindings(),
        false => Vec::new(),
    };
    // A VM from this thread's pool, held by this render alone: a component
    // or partial rendered from inside it takes another.
    let mut view_vm = ViewVm::take();
    // A bare builtin call (`clock`) the bytecode makes, where this render's
    // data, the controller or a helper binds the name to something else.
    let rebound = compiled
        .plan
        .bare_calls
        .iter()
        .map(String::as_str)
        .find(|name| assigned.iter().any(|(n, _)| n == name))
        .or_else(|| {
            compiled.bare_call_unresolved(data, inherited, &view_vm.names, &view_vm.vm.globals)
        });
    if let Some(name) = rebound {
        view_vm.put_back();
        return ViewRender::Failed(format!(
            "{} '{}' calls the builtin `{name}` bare, and this render binds `{name}` too \
             (its data, the controller or a helper): rename one of them",
            kind_name(layout),
            view_name(path, cache)
        ));
    }
    // Outside a view's lenient scope, a free read nothing binds renders on
    // the tree-walker, whose undefined-variable error stays exact. A read
    // that failed inside `grouped` and reaches the view unread is an error
    // here, not the nil the page would be rendered on. The request's
    // failure, not the view's: it is not rendered again on the tree-walker
    // (which would bind only the names it reads, and render), and the view
    // stays compiled.
    let strict = !layout && !crate::interpreter::executor::template_lenient_vars_enabled();
    let args = match compiled.bind(
        data,
        inherited,
        &assigned,
        &view_vm.names,
        view_vm.vm.globals.as_map(),
        strict,
    ) {
        Ok(args) => args,
        Err(Unbound::Missing(missing)) => {
            view_vm.put_back();
            return ViewRender::Failed(format!("Undefined variable: {missing}"));
        }
        Err(Unbound::Failed(message)) => {
            view_vm.put_back();
            return ViewRender::Failed(message);
        }
    };
    view_vm.vm.tree_walk_env = Some(env.clone());
    view_vm.vm.template_content_before = None;
    view_vm.vm.template_yields = included.unwrap_or_default();
    view_vm.vm.template_included = included.is_some();
    let open_blocks = crate::template::content_store::depth();
    let mut page = page;
    view_vm.vm.template_page = page.as_mut().map(|page| std::mem::take(*page));
    let outcome = {
        let _cache = RenderingCache::set(cache);
        let _nested = crate::vm::ambient::nest_view(&mut view_vm.vm);
        compiled.run(&mut view_vm.vm, args)
    };
    if let (Some(page), Some(back)) = (page, view_vm.vm.template_page.take()) {
        *page = back;
    }
    view_vm.vm.tree_walk_env = None;
    // What a failed render must take back: the tree-walker renders the view
    // again, and its `content_for` blocks would be captured twice.
    if let Some(before) = view_vm.vm.template_content_before.take() {
        if outcome.is_err() {
            crate::template::content_store::restore(before);
        }
    }
    if outcome.is_err() {
        crate::template::content_store::truncate(open_blocks);
    }
    view_vm.put_back();
    match outcome {
        Ok(rendered) => ViewRender::Rendered(rendered),
        Err(err) => ViewRender::Failed(format!("Evaluation error: {err}")),
    }
}

/// Render `nodes` with `data` on a view VM, outside the view cache (a live
/// component's template).
pub fn render_nodes_on_vm(nodes: &[TemplateNode], data: &Value) -> Result<String, String> {
    let compiled = VmTemplate::compile(nodes)?;
    // The slots of its component blocks.
    let _content_frame = crate::template::content_store::ensure_frame();
    let mut view_vm = ViewVm::take();
    view_vm.vm.template_yields = Yields::View;
    view_vm.vm.template_included = false;
    // The names a page resolves past its data (`t`, the view builtins, the
    // app's helpers): a worker's VM globals hold the app's functions but not
    // the template env, and a LiveView re-rendered on a worker read `t` as
    // nil ("Cannot call non-function value") through 3.3.0.
    let args = compiled.bind(
        data,
        None,
        &[],
        &view_vm.names,
        view_vm.vm.globals.as_map(),
        false,
    );
    let rendered = match args {
        Ok(args) => {
            let _nested = crate::vm::ambient::nest_view(&mut view_vm.vm);
            compiled
                .run(&mut view_vm.vm, args)
                .map_err(|e| e.to_string())
        }
        Err(Unbound::Missing(name)) => Err(format!("Undefined variable: {name}")),
        Err(Unbound::Failed(message)) => Err(message),
    };
    view_vm.put_back();
    rendered.map(|rendered| rendered.html)
}

/// The worker VM's globals, for the views' VM. Called by serve once the
/// worker VM has them, and again whenever it reloads them.
pub fn set_worker_globals(globals: &ahash::AHashMap<String, Value>) {
    WORKER_GLOBALS.with(|g| *g.borrow_mut() = Some(globals.clone()));
    empty_pool();
}

/// Whether this thread is a serve or job worker that published its VM
/// globals: the app's classes and functions are then among them.
pub(crate) fn has_worker_globals() -> bool {
    WORKER_GLOBALS.with(|g| g.borrow().is_some())
}

/// Snapshot of this worker's published VM globals, if running in a serve or
/// job worker.
pub(crate) fn copy_worker_globals() -> Option<ahash::AHashMap<String, Value>> {
    WORKER_GLOBALS.with(|g| g.borrow().clone())
}

/// One of this thread's view VMs, with the names a view resolves past its
/// data and the pool generation it was made in.
struct ViewVm {
    vm: Vm,
    names: Rc<ahash::AHashMap<String, Value>>,
    generation: u64,
}

/// Names a JIT-compiled `FormBuilder` method calls that the worker's globals
/// do not have. They live in the template env (`template_env_bindings`); the
/// method runs on this VM and looks globals up here. A name the worker already
/// defined is left alone, unless the builder defines it itself.
const FORM_BUILDER_GLOBALS: &[&str] = &[
    "_form_safe_url",
    "_safe_attr_name",
    "FormBuilder",
    "csrf_field",
    "attr",
    "h",
    // The builder's own natives (`register_static_template_helpers`): its
    // functions are bytecode and read them from the VM that runs them.
    "__soli_form_names",
    "__soli_human_attribute",
    "__soli_full_messages",
    "__soli_bool_field",
    "__soli_translation",
];

/// A name the form builder defines itself is its own definition: on the
/// tree-walker its methods close over the builder's environment, so a view
/// helper of the same name (`csrf_field`) is not what `f.open()` calls, and
/// it must not be on the VM either. The template env holds the app's helpers
/// last, so it would hand over the helper. It replaces what `globals` already
/// holds: a view VM with no worker globals (a background job's mailer view)
/// starts from the template env's names, the helper among them, and a worker
/// whose app defines the name holds the app's.
fn install_form_builder_globals(
    globals: &mut ahash::AHashMap<String, Value>,
    template_names: &ahash::AHashMap<String, Value>,
) {
    let builder =
        crate::interpreter::builtins::template::form_builder_definitions().unwrap_or_default();
    for name in FORM_BUILDER_GLOBALS {
        let own = builder
            .iter()
            .find(|(defined, _)| defined == name)
            .map(|(_, value)| value);
        if let Some(value) = own {
            globals.insert((*name).to_string(), value.clone());
        } else if let Some(value) = template_names.get(*name) {
            globals
                .entry((*name).to_string())
                .or_insert_with(|| value.clone());
        }
    }
}

impl ViewVm {
    /// A VM from the pool, or a new one.
    fn take() -> Box<Self> {
        let generation = POOL_GENERATION.with(|g| g.get());
        if let Some(vm) = VIEW_VMS.with(|pool| pool.borrow_mut().pop()) {
            return vm;
        }
        let names: ahash::AHashMap<String, Value> =
            crate::template::core_eval::template_env_bindings()
                .into_iter()
                .collect();
        let mut vm = Vm::new();
        // As the tree-walker does: a function the view calls (a view helper
        // compiled here, a model method) that returns a value its declared
        // return type does not admit raises instead of handing it back.
        vm.check_return_types = true;
        vm.globals = WORKER_GLOBALS
            .with(|g| g.borrow().clone())
            .unwrap_or_else(|| names.clone())
            .into();
        // The worker's table has no form builder. Without these, `f.open()`
        // dies with "Undefined variable '_form_safe_url'" and every later
        // request pays a failed VM render before the tree-walker.
        install_form_builder_globals(vm.globals.as_map_mut(), &names);
        let names = Rc::new(names);
        vm.template_names = Some(names.clone());
        Box::new(ViewVm {
            vm,
            names,
            generation,
        })
    }

    /// Back into the pool, unless the pool was emptied meanwhile.
    fn put_back(self: Box<Self>) {
        if self.generation == POOL_GENERATION.with(|g| g.get()) {
            VIEW_VMS.with(|pool| pool.borrow_mut().push(self));
        }
    }
}

fn empty_pool() {
    crate::vm::ambient::reset_thread();
    POOL_GENERATION.with(|g| g.set(g.get() + 1));
    VIEW_VMS.with(|pool| pool.borrow_mut().clear());
}

/// Drop this thread's compiled views and view VM: the views or the helpers
/// they resolve changed.
pub fn reset_thread() {
    empty_pool();
    COMPILED.with(|cache| {
        if let Ok(mut cache) = cache.try_borrow_mut() {
            cache.clear();
        }
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::template::parser::parse_template;

    use crate::interpreter::value::{HashKey, HashPairs};

    #[test]
    fn workers_share_the_program_but_bind_their_own_data() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("card.html.slv");
        std::fs::write(&path, "Hello <%= person %>")?;
        let cache = crate::template::TemplateCache::new(dir.path());
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| -> Result<(), String> {
            let render = |name: &'static str| -> Result<Arc<TemplatePlan>, String> {
                start.wait();
                let nodes = cache.get_or_load_template(&path)?;
                let view = compiled_view(&nodes, false, &path, &cache)?;
                let data = hash(vec![("person", Value::String(name.into()))]);
                let result = view
                    .render(&mut Vm::new(), &data)
                    .map_err(|e| e.to_string())?;
                assert_eq!(result.html, format!("Hello {name}"));
                Ok(view.plan.clone())
            };
            let workers =
                ["Ada", "Sam", "Noa", "Kim"].map(|name| scope.spawn(move || render(name)));
            let mut plans = Vec::new();
            for worker in workers {
                plans.push(worker.join().map_err(|_| "worker panicked")??);
            }
            assert!(plans.iter().all(|plan| Arc::ptr_eq(&plans[0], plan)));
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn layout_mode_and_reloaded_nodes_have_separate_plans() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("page.html.slv");
        let cache = crate::template::TemplateCache::new(dir.path());
        std::fs::write(&path, "old")?;
        let generation = cache.generation.load(std::sync::atomic::Ordering::Acquire);
        let old = cache.get_or_load_template(&path)?;
        let view = compiled_view(&old, false, &path, &cache)?;
        let layout = compiled_view(&old, true, &path, &cache)?;
        assert!(!Arc::ptr_eq(&view.plan, &layout.plan));
        cache.clear();
        std::fs::write(&path, "new")?;
        // Simulate a slow parser finishing after the clear.
        cache.remember_parsed(&path, old.clone(), generation);
        let current = cache.get_or_load_template(&path)?;
        reset_thread();
        // An in-flight render may still hold the previous node list.
        let stale = compiled_view(&old, false, &path, &cache)?;
        let fresh = compiled_view(&current, false, &path, &cache)?;
        assert_eq!(stale.render(&mut Vm::new(), &hash(vec![]))?.html, "old");
        assert_eq!(fresh.render(&mut Vm::new(), &hash(vec![]))?.html, "new");
        Ok(())
    }

    #[test]
    fn worker_cache_releases_evicted_views_and_does_not_pin_nodes() -> Result<(), String> {
        reset_thread();
        let cache = crate::template::TemplateCache::new("views");
        let path = std::path::Path::new("views/item.html.slv");
        let first = Arc::new(parse_template("first").map_err(|e| e.to_string())?);
        let nodes = Arc::downgrade(&first);
        let view = Rc::downgrade(&compiled_view(&first, false, path, &cache)?);
        drop(first);
        assert!(nodes.upgrade().is_none());
        assert!(view.upgrade().is_some());
        for _ in 0..crate::template::TEMPLATE_CACHE_MAX_SIZE {
            compiled_view(&Arc::new(Vec::new()), false, path, &cache)?;
        }
        assert!(view.upgrade().is_none());
        reset_thread();
        Ok(())
    }

    /// What the tree-walker rendered for `source` with `data`
    /// ([`crate::test_oracle`]).
    fn tree_render(source: &str, data: &Value) -> Result<String, String> {
        crate::test_oracle::frozen(&format!("template\n{source}\n{data:?}"))
    }

    fn hash(pairs: Vec<(&str, Value)>) -> Value {
        let mut map = HashPairs::default();
        for (k, v) in pairs {
            map.insert(HashKey::String(k.into()), v);
        }
        Value::Hash(Rc::new(RefCell::new(map)))
    }

    fn array(items: Vec<Value>) -> Value {
        Value::Array(Rc::new(RefCell::new(items)))
    }

    fn data() -> Value {
        let rows = array(
            (1..=3)
                .map(|i| {
                    hash(vec![
                        ("id", Value::Int(i)),
                        ("title", Value::String(format!("Post <{i}> & co").into())),
                        (
                            "tags",
                            array(vec![Value::String("a".into()), Value::String("b".into())]),
                        ),
                    ])
                })
                .collect(),
        );
        hash(vec![
            ("rows", rows),
            ("title", Value::String("Hello \"world\"".into())),
            ("count", Value::Int(3)),
            ("ratio", Value::Float(2.5)),
            ("flag", Value::Bool(true)),
            ("nothing", Value::Null),
            ("empty", array(vec![])),
            (
                "settings",
                hash(vec![
                    ("theme", Value::String("dark".into())),
                    ("size", Value::Int(2)),
                ]),
            ),
        ])
    }

    /// A block variable named `component` is a variable: a line opening
    /// with it (`component["list"].each do |x|`) is not the `component "x"
    /// do` block helper. It was read as one and failed with "component name
    /// must evaluate to string, got Method".
    #[test]
    fn a_variable_named_component_opens_an_ordinary_block() {
        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        let source = "<% @items.each do |component| %>\
                      <% component[\"list\"].each do |x| %><%= x %><% end %>\
                      <% component.list.each do |y| %><%= y %><% end %>;\
                      <% end %>";
        let strings = |items: &[&str]| {
            array(
                items
                    .iter()
                    .map(|item| Value::String((*item).into()))
                    .collect(),
            )
        };
        let data = hash(vec![(
            "items",
            array(vec![
                hash(vec![("list", strings(&["a", "b"]))]),
                hash(vec![("list", strings(&["c"]))]),
            ]),
        )]);
        let nodes = parse_template(source).unwrap_or_else(|e| panic!("{e}"));
        let tree = tree_render(source, &data).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(tree, "abab;cc;");
        let compiled = VmTemplate::compile(&nodes).unwrap_or_else(|e| panic!("{e}"));
        let on_vm = compiled
            .render(&mut Vm::new(), &data)
            .unwrap_or_else(|e| panic!("{e}"))
            .html;
        assert_eq!(on_vm, tree);
    }

    /// Every template here renders byte for byte the same on both engines.
    #[test]
    fn the_vm_renders_what_the_tree_walker_renders() {
        let cases = [
            "<p><%= title %></p>",
            "<p><%- title %></p>",
            "<%= count %>|<%= ratio %>|<%= flag %>|<%= nothing %>|<%= undefined_name %>|",
            "<%= rows.length %> <%= empty.length %> <%= title.upcase %> <%= title.length %>",
            "<% if flag %>yes<% else %>no<% end %>",
            "<% if count > 5 %>big<% elsif count > 2 %>mid<% else %>small<% end %>",
            "<% unless nothing %>none<% end %>",
            "<% for row in rows %><li><%= row[\"id\"] %>: <%= row[\"title\"] %></li><% end %>",
            "<% for row, i in rows %><%= i %>=<%= row.title %>;<% end %>",
            "<% for pair in settings %>[<%= pair[0] %>:<%= pair[1] %>]<% end %>",
            "<% for row in rows %><% for tag in row[\"tags\"] %><%= row.id %><%= tag %><% end %><% end %>",
            "<% total = 0 %><% for row in rows %><% total = total + row.id %><% end %>sum=<%= total %>",
            "<% label = title.downcase %><b><%= label %></b>",
            "<%= \"#{count} items, #{ratio * 2}\" %>",
            "<%= rows.map { |r| r.id * 10 }.join(\",\") %>",
            "<%= settings.theme %>-<%= settings[\"size\"] + 1 %>",
            "<%= nothing.nil? %> <%= title.blank? %> <%= empty.length > 0 %>",
            "<% for row in empty %>never<% end %>after",
            "<% rows.each do |row| %><%= row.id %><% end %>",
            "<%= @title %>|<%= @undefined_ivar %>|",
            "<% title = @title.upcase %><%= title %>|<% count = count + 1 %><%= count %>",
            "<% settings = @settings ?? {} %><%= settings.keys().length %>",
            "<%= locals[\"count\"] %>|<%= locals[\"absent\"].to_s %>|",
            // A string read from the data, appended to: the tree-walker's
            // in-place append panicked on its own borrow here.
            "<% title = title + \"!\" %><%= title %>|<% title += \"?\" %><%= title %>",
            "<% title += \"?\" %><%= title %>",
        ];
        // What serve's renderer enters: an undefined name, and an `@ivar`
        // with no instance, read as nil / the bare local.
        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        let mut vm = Vm::new();
        let data = data();
        for source in cases {
            let nodes = parse_template(source).unwrap_or_else(|e| panic!("{source}: {e}"));
            let tree = tree_render(source, &data).unwrap_or_else(|e| panic!("{source}: {e}"));
            let compiled = VmTemplate::compile(&nodes)
                .unwrap_or_else(|e| panic!("{source}: does not compile: {e}"));
            let on_vm = compiled
                .render(&mut vm, &data)
                .unwrap_or_else(|e| panic!("{source}: {e}"))
                .html;
            assert_eq!(on_vm, tree, "{source}");
        }
    }

    /// `<% @count = @count %>` stores the local `count` into itself (in a
    /// view `@count` is that local), and every other local must come through
    /// it. The peephole used to fuse the pair into `SwapSetLocal`, which
    /// popped a value the pair never pushed: `count` took the last local's
    /// value and the next read of that local indexed past the stack.
    #[test]
    fn a_self_assignment_in_a_view_keeps_the_other_locals() {
        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        let data = data();
        let render_on_vm = |source: &str| {
            let nodes = parse_template(source).unwrap_or_else(|e| panic!("{source}: {e}"));
            let compiled = VmTemplate::compile(&nodes)
                .unwrap_or_else(|e| panic!("{source}: does not compile: {e}"));
            compiled
                .render(&mut Vm::new(), &data)
                .unwrap_or_else(|e| panic!("{source}: {e}"))
                .html
        };
        let bare = "<% count = count %><%= count %>|<%= ratio %>|<%= flag %>";
        let tree = tree_render(bare, &data).unwrap_or_else(|e| panic!("{bare}: {e}"));
        assert_eq!(tree, "3|2.5|true");
        assert_eq!(render_on_vm(bare), tree, "{bare}");
        let ivar = "<% @count = @count %><%= @count %>|<%= ratio %>|<%= flag %>";
        assert_eq!(render_on_vm(ivar), tree, "{ivar}");
    }

    /// `<% if order.status != paid %>` in a view runs on the VM, which fuses
    /// the `!=` and its branch into `TestNotEqualJump`. That op compared two
    /// instances by pointer, so a status read back from the database (an
    /// `enum_field` is rebuilt as a new instance) was "not paid" next to an
    /// equal `Paid`, while the tree-walker said paid.
    #[test]
    fn a_view_compares_enum_values_by_value_in_a_condition() {
        use crate::interpreter::value::{build_enum_value, Class};

        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        let status = Rc::new(Class {
            name: "Status".to_string(),
            ..Default::default()
        });
        // What an `enum_field` read builds: a new instance on every call.
        let stored = |tag: &str| build_enum_value(&status, &Value::String(tag.into()));
        let data = hash(vec![
            ("order", hash(vec![("status", stored("Paid"))])),
            ("paid", stored("Paid")),
            ("shipped", stored("Shipped")),
        ]);
        let source = "<% if order.status != paid %>unpaid<% else %>paid<% end %>|\
                      <% if order.status != shipped %>not shipped<% end %>";
        let nodes = parse_template(source).unwrap_or_else(|e| panic!("{source}: {e}"));
        let compiled = VmTemplate::compile(&nodes)
            .unwrap_or_else(|e| panic!("{source}: does not compile: {e}"));
        let Value::VmClosure(closure) = &compiled.closure else {
            panic!("a compiled view is a closure");
        };
        let fused = closure
            .proto
            .chunk
            .code
            .iter()
            .filter(|op| matches!(op, crate::vm::opcode::Op::TestNotEqualJump(_)))
            .count();
        assert_eq!(fused, 2, "both conditions run the fused op");
        let on_vm = compiled
            .render(&mut Vm::new(), &data)
            .unwrap_or_else(|e| panic!("{source}: {e}"))
            .html;
        assert_eq!(on_vm, "paid|not shipped");
    }

    /// Money arithmetic and a set difference render on the VM, as on the
    /// tree-walker. The VM had no Decimal arm and no `Array - Array`: every
    /// render raised partway, and serve threw that work away and rendered
    /// the whole view again on the tree-walker, on every request.
    #[test]
    fn decimals_and_array_difference_render_on_the_vm() {
        let decimal = |digits: &str, precision: u32| {
            Value::Decimal(crate::interpreter::value::DecimalValue(
                digits
                    .parse()
                    .unwrap_or_else(|e| panic!("{digits} is a decimal: {e}")),
                precision,
            ))
        };
        let strings = |items: &[&str]| {
            array(
                items
                    .iter()
                    .map(|item| Value::String((*item).into()))
                    .collect(),
            )
        };
        let data = hash(vec![
            ("price", decimal("19.99", 2)),
            ("shipping", decimal("4.5", 1)),
            ("qty", Value::Int(3)),
            ("rate", Value::Float(0.5)),
            ("tags", strings(&["a", "b", "c", "b"])),
            ("removed", strings(&["b"])),
        ]);
        let cases = [
            "<%= price * qty %>|<%= qty * price %>|<%= price + shipping %>|<%= price - shipping %>",
            "<%= price / qty %>|<%= price + 1 %>|<%= 100 - price %>|<%= price * rate %>|<%= -price %>",
            "<% if price > 10 %>big<% end %>|<%= price < shipping %>|<%= price >= 19.99 %>|<%= shipping <= qty %>",
            "<% total = 0 %><% for i in [1, 2] %><% total = total + price * i %><% end %><%= total %>",
            "<% for tag in tags - removed %><%= tag %>;<% end %>|<%= (tags - removed).length %>",
        ];
        let mut vm = Vm::new();
        for source in cases {
            let nodes = parse_template(source).unwrap_or_else(|e| panic!("{source}: {e}"));
            let tree = tree_render(source, &data).unwrap_or_else(|e| panic!("{source}: {e}"));
            let compiled = VmTemplate::compile(&nodes)
                .unwrap_or_else(|e| panic!("{source}: does not compile: {e}"));
            let on_vm = compiled
                .render(&mut vm, &data)
                .unwrap_or_else(|e| panic!("{source}: {e}"))
                .html;
            assert_eq!(on_vm, tree, "{source}");
        }
    }

    /// What a view assigns where its layout sees it on the tree-walker comes
    /// back with the page; a `for` body's assignments do not.
    #[test]
    fn a_view_hands_its_assignments_to_the_layout() -> Result<(), String> {
        let nodes = parse_template(
            "<% heading = \"Posts\" %><% if flag %><% note = 1 %><% end %>\
             <% for row in rows %><% inner = row %><% end %><%= heading %>",
        )?;
        let compiled = VmTemplate::compile(&nodes)?;
        let rendered = compiled
            .render(&mut Vm::new(), &data())
            .map_err(|e| e.to_string())?;
        let names: Vec<&str> = rendered.assigned.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["heading", "note"]);
        assert_eq!(rendered.html, "Posts");
        Ok(())
    }

    /// A render takes its page buffer from the tree-walker's pool and gives
    /// it back when the page is small, handing out a tight copy: a partial
    /// rendered per row no longer allocates and frees 4096 bytes each time.
    /// A page-sized result leaves as the buffer itself, not copied.
    #[test]
    fn a_render_borrows_its_page_buffer_from_the_pool() -> Result<(), String> {
        use crate::template::renderer::{pooled_render_buffers, take_render_buffer};
        let nodes = parse_template("<p><%= title %></p>")?;
        let compiled = VmTemplate::compile(&nodes)?;
        let mut vm = Vm::new();
        let data = hash(vec![("title", Value::String("Posts".into()))]);
        // One buffer in the pool for the render to take.
        let seeded = take_render_buffer(4096);
        crate::template::renderer::recycle_include_page(seeded);
        let before = pooled_render_buffers();
        assert!(before > 0);
        for _ in 0..3 {
            let html = compiled
                .render(&mut vm, &data)
                .map_err(|e| e.to_string())?
                .html;
            assert_eq!(html, "<p>Posts</p>");
            assert!(
                html.capacity() < 1024,
                "a small page kept the 4096-byte buffer (capacity {})",
                html.capacity()
            );
            assert_eq!(pooled_render_buffers(), before, "the buffer went back");
        }

        let big = parse_template(&format!("<%= title %>{}", "x".repeat(1100)))?;
        let html = VmTemplate::compile(&big)?
            .render(&mut vm, &data)
            .map_err(|e| e.to_string())?
            .html;
        assert_eq!(html.len(), "Posts".len() + 1100);
        assert!(
            html.capacity() >= 4096,
            "a page-sized result was copied out"
        );
        assert_eq!(pooled_render_buffers(), before - 1);
        Ok(())
    }

    /// Globals defined by `source` on the tree-walker, as a worker loads its
    /// helpers.
    fn defined(source: &str, names: &[&str]) -> Result<Vec<(String, Value)>, String> {
        let tokens = crate::lexer::Scanner::new(source)
            .scan_tokens()
            .map_err(|e| e.to_string())?;
        let program = crate::parser::Parser::new(tokens)
            .parse()
            .map_err(|e| e.to_string())?;
        let mut interpreter = crate::interpreter::Interpreter::new();
        interpreter.interpret(&program).map_err(|e| e.to_string())?;
        let env = interpreter.environment.borrow();
        names
            .iter()
            .map(|name| {
                env.get(name)
                    .map(|value| (name.to_string(), value))
                    .ok_or_else(|| format!("`{name}` is not defined"))
            })
            .collect()
    }

    /// A zero-argument helper read bare is called, as the tree-walker's
    /// renderer calls it. The VM used to bind the function itself, always
    /// truthy, so `<% if signed_in? %>` rendered the signed-in branch for an
    /// anonymous visitor in production while --dev rendered the other.
    #[test]
    fn a_bare_zero_argument_helper_is_called() -> Result<(), String> {
        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        let mut vm = Vm::new();
        for (name, value) in defined(
            "def signed_in?\n  false\nend\ndef greeting\n  \"hi\"\nend\n",
            &["signed_in?", "greeting"],
        )? {
            vm.globals.insert(name, value);
        }
        let helper = Value::NativeFunction(crate::interpreter::value::NativeFunction::new(
            "helper",
            Some(0),
            |_| Ok(Value::String("x".into())),
        ));
        let data = hash(vec![("helper", helper)]);
        let cases = [
            ("<% if signed_in? %>member<% else %>guest<% end %>", "guest"),
            ("<% unless signed_in? %>login<% end %>", "login"),
            ("<%= greeting %>|<%= greeting.upcase %>", "hi|HI"),
            ("<%= helper %>", "x"),
            (
                "<% [1].each do |i| %><% if signed_in? %>in<% else %>out<% end %><% end %>",
                "out",
            ),
        ];
        for (source, expected) in cases {
            let nodes = parse_template(source)?;
            let compiled = VmTemplate::compile(&nodes)?;
            let html = compiled
                .render(&mut vm, &data)
                .map_err(|e| format!("{source}: {e}"))?
                .html;
            assert_eq!(html, expected, "{source}");
        }
        Ok(())
    }

    /// A lambda written bare is called with no arguments, and its result
    /// written, as the template interpreter did.
    #[test]
    fn a_bare_lambda_output_is_called() -> Result<(), String> {
        let nodes = parse_template("<%= callback %>")?;
        let compiled = VmTemplate::compile(&nodes)?;
        let (_, callback) = defined("callback = fn() { \"x\" }\n", &["callback"])?
            .pop()
            .ok_or("`callback` is not defined")?;
        let html = compiled
            .render(&mut Vm::new(), &hash(vec![("callback", callback)]))
            .map_err(|e| e.to_string())?
            .html;
        assert_eq!(html, "x");
        Ok(())
    }

    /// A write is a statement of its own: no Null pushed for an `Op::Pop` to
    /// discard after it, in the view's body and in a loop's alike.
    #[test]
    fn a_write_pushes_nothing_for_a_pop_to_discard() -> Result<(), String> {
        use crate::vm::opcode::Op;
        let nodes = parse_template(
            "<p><%= title %></p><% for row in rows %><li><%- row.title %></li><% end %>",
        )?;
        let compiled = VmTemplate::compile(&nodes)?;
        let Value::VmClosure(closure) = &compiled.closure else {
            return Err("not a VM closure".to_string());
        };
        let code = &closure.proto.chunk.code;
        let is_write = |op: &Op| matches!(op, Op::TemplateWrite(_) | Op::TemplateWriteConst(_));
        assert_eq!(code.iter().filter(|op| is_write(op)).count(), 6, "{code:?}");
        // The one Pop left is the loop's: `row` going out of scope at the end
        // of each pass. Each of the six writes had its own.
        assert_eq!(
            code.iter().filter(|op| matches!(op, Op::Pop)).count(),
            1,
            "{code:?}"
        );
        assert!(
            code.windows(2)
                .all(|pair| !(is_write(&pair[0]) && matches!(pair[1], Op::Null))),
            "{code:?}"
        );
        assert_renders_same(
            "<p><%= title %></p><% for row in rows %><li><%- row.title %></li><% end %>",
            &data(),
        );
        Ok(())
    }

    /// The intrinsic used as a value is nil, as a call that returns nothing,
    /// and the write still happens: the compiler pushes the Null the op no
    /// longer does.
    #[test]
    fn a_write_used_as_a_value_is_nil() -> Result<(), String> {
        let nodes = parse_template(
            "<% r = __tpl_write_raw(\"a\") %><% s = __tpl_write(\"<\") %><% t = __tpl_write_raw(count) %>\
             [<%= r.nil? %>,<%= s.nil? %>,<%= t.nil? %>]",
        )?;
        let compiled = VmTemplate::compile(&nodes)?;
        let html = compiled
            .render(&mut view_vm(), &data())
            .map_err(|e| e.to_string())?
            .html;
        assert_eq!(html, "a&lt;3[true,true,true]");
        Ok(())
    }

    /// A VM as serve builds one for a view: the form builder is Soli, so its
    /// functions run on the interpreter, and the template builtins are the
    /// globals a free name resolves in.
    /// `source` rendered by a view VM seeded as serve seeds one (the
    /// template env, the form builder), the form's honeypot ids restarted.
    pub(crate) fn render_on_view_vm(source: &str, data: &Value) -> Result<String, String> {
        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        render_nodes_on_view_vm(&parse_template(source)?, data)
    }

    /// `nodes` rendered on a view VM with the builtins and the form builder.
    pub(crate) fn render_nodes_on_view_vm(
        nodes: &[TemplateNode],
        data: &Value,
    ) -> Result<String, String> {
        let compiled = VmTemplate::compile(nodes).map_err(|e| e.to_string())?;
        let mut vm = view_vm();
        let names: ahash::AHashMap<String, Value> =
            crate::template::core_eval::template_env_bindings()
                .into_iter()
                .collect();
        super::install_form_builder_globals(vm.globals.as_map_mut(), &names);
        crate::interpreter::builtins::spam::reset_honeypot_ids();
        let html = compiled
            .render(&mut vm, data)
            .map_err(|e| e.to_string())?
            .html;
        Ok(html)
    }

    fn view_vm() -> Vm {
        let mut vm = Vm::new();
        vm.check_return_types = true;
        vm.globals = crate::template::core_eval::template_env_bindings()
            .into_iter()
            .collect();
        vm
    }

    /// A class of the app (`app/services/campfire_view.sl`) is in the
    /// worker's globals only: a view or a partial a controller renders reads
    /// it there. bonfire's card sidebar answered "Undefined variable:
    /// CampfireView" once the tree-walker no longer rendered it.
    #[test]
    fn a_view_reads_an_app_class_from_the_worker_globals() -> Result<(), Box<dyn std::error::Error>>
    {
        let names: ahash::AHashMap<String, Value> =
            crate::template::core_eval::template_env_bindings()
                .into_iter()
                .collect();
        let mut worker = names.clone();
        let class = Value::Class(Rc::new(crate::interpreter::value::Class {
            name: "AppServiceThing".to_string(),
            ..Default::default()
        }));
        worker.insert("AppServiceThing".to_string(), class.clone());
        // A builtin only the worker has, taking two arguments: an unset
        // `@ivar` of its name stays nil, it is not called with none.
        let builtin = Value::NativeFunction(crate::interpreter::value::NativeFunction::new(
            "worker_only_builtin",
            Some(2),
            |_| Ok(Value::Int(1)),
        ));
        worker.insert("worker_only_builtin".to_string(), builtin);
        let nodes = parse_template("<%= AppServiceThing %><%= @worker_only_builtin %>")?;
        let compiled = VmTemplate::compile(&nodes)?;
        let data = hash(vec![]);
        let args = compiled
            .bind(&data, None, &[], &names, &worker, false)
            .map_err(|_| "the app's class was not bound")?;
        assert!(matches!(args.as_slice(), [Value::Class(_), Value::Null]));
        // Nothing binds it: still an undefined variable.
        assert!(compiled
            .bind(&data, None, &[], &names, &names, true)
            .is_err());

        // `@flash` the controller did not set is nil, not the `flash(type,
        // message)` builtin of the template env, which `@flash.blank?` then
        // called with no arguments (bonfire's admin subscription page). A
        // bare `flash` is still the builtin.
        assert!(matches!(names.get("flash"), Some(Value::NativeFunction(_))));
        let nodes = parse_template("<% if !@flash.blank? %><%= @flash %><% end %>")?;
        let compiled = VmTemplate::compile(&nodes)?;
        let args = compiled
            .bind(&data, None, &[], &names, &worker, false)
            .map_err(|_| "@flash did not bind")?;
        assert_eq!(args, vec![Value::Null]);
        let nodes = parse_template("<% f = flash %><%= @flash %>")?;
        let compiled = VmTemplate::compile(&nodes)?;
        let args = compiled
            .bind(&data, None, &[], &names, &worker, false)
            .map_err(|_| "flash did not bind")?;
        assert!(args
            .iter()
            .any(|arg| matches!(arg, Value::NativeFunction(_))));
        Ok(())
    }

    /// Serve copies the *worker* globals onto the view VM. Those never held
    /// the form builder, and `f.open()` looks `_form_safe_url` up there.
    #[test]
    fn a_form_renders_when_the_worker_globals_omit_the_builder(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let template_names: ahash::AHashMap<String, Value> =
            crate::template::core_eval::template_env_bindings()
                .into_iter()
                .collect();
        let mut worker = template_names.clone();
        for name in super::FORM_BUILDER_GLOBALS {
            worker.remove(*name);
        }
        // A name the worker already has stays the worker's.
        worker.insert("h".to_string(), Value::Int(9));
        let mut seeded = worker.clone();
        super::install_form_builder_globals(&mut seeded, &template_names);
        assert_eq!(seeded.get("h"), Some(&Value::Int(9)));
        assert!(seeded.contains_key("_form_safe_url"));
        assert!(seeded.contains_key("FormBuilder"));

        worker.remove("h");
        worker.insert("from_the_worker".to_string(), Value::Int(3));
        super::set_worker_globals(&worker);
        let mut view = super::ViewVm::take();
        assert_eq!(view.vm.globals.get("from_the_worker"), Some(&Value::Int(3)));
        assert!(view.vm.globals.contains_key("attr"));
        assert!(view.vm.globals.contains_key("csrf_field"));

        let source = "<%- form_with(post, {\"url\": \"/posts\"}) do |f| -%>\n<%- f.label(\"title\") -%>\n<%- f.text_field(\"title\") -%>\n<%- f.fields_for(\"author\") do |af| -%>\n<%- af.text_field(\"name\") -%>\n<%- end -%>\n<%- end -%>";
        let post = hash(vec![
            ("title", Value::String("Hi <there>".into())),
            ("author", hash(vec![("name", Value::String("Ada".into()))])),
        ]);
        let data = hash(vec![("post", post)]);
        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        let nodes = parse_template(source)?;
        // Each render as its own request: the form's honeypot ids restart.
        let compiled = VmTemplate::compile(&nodes)?;
        crate::interpreter::builtins::spam::reset_honeypot_ids();
        let on_vm = compiled
            .render(&mut view.vm, &data)
            .unwrap_or_else(|e| panic!("{e}"))
            .html;
        assert!(
            on_vm.contains(
                "<input type=\"text\" id=\"title\" name=\"title\" value=\"Hi &lt;there&gt;\">"
            ),
            "{on_vm}"
        );
        assert!(
            on_vm.contains(
                "<input type=\"text\" id=\"author_name\" name=\"author[name]\" value=\"Ada\">"
            ),
            "{on_vm}"
        );
        assert!(on_vm.contains("_soli_ts"), "{on_vm}");

        drop(view);
        super::WORKER_GLOBALS.with(|slot| *slot.borrow_mut() = None);
        super::empty_pool();
        Ok(())
    }

    /// A view helper named like a function the form builder defines
    /// (`csrf_field`) is not what a JIT-compiled `FormBuilder` method calls:
    /// on the tree-walker the builder's methods close over its own
    /// environment. The template env holds the app's helpers last, so it
    /// would have handed over the helper.
    #[test]
    fn the_form_builder_calls_its_own_functions_on_the_vm() -> Result<(), String> {
        let mut template_names: ahash::AHashMap<String, Value> =
            crate::template::core_eval::template_env_bindings()
                .into_iter()
                .collect();
        template_names.insert("csrf_field".to_string(), Value::Int(1));
        // Empty, as a worker's table without the builder, and already holding
        // the helper, as a view VM with no worker globals starts.
        let mut globals = ahash::AHashMap::new();
        super::install_form_builder_globals(&mut globals, &template_names);
        let mut seeded = template_names.clone();
        super::install_form_builder_globals(&mut seeded, &template_names);

        let builder = crate::interpreter::builtins::template::form_builder_definitions()?;
        let own = builder.iter().find_map(|(name, value)| match value {
            Value::VmClosure(func) if name == "csrf_field" => Some(func.clone()),
            _ => None,
        });
        for table in [&globals, &seeded] {
            match (table.get("csrf_field"), &own) {
                (Some(Value::VmClosure(installed)), Some(own)) => {
                    assert!(Rc::ptr_eq(installed, own), "not the builder's csrf_field")
                }
                (installed, _) => return Err(format!("csrf_field installed as {installed:?}")),
            }
        }
        // `attr` the builder does not define: the template env's.
        assert!(globals.contains_key("attr"));
        Ok(())
    }

    /// A controller whose `@ivars` are `fields`.
    fn controller(fields: Vec<(&str, Value)>) -> Rc<RefCell<Instance>> {
        let class = Rc::new(crate::interpreter::value::Class {
            name: "PostsController".to_string(),
            ..Default::default()
        });
        let mut instance = Instance::new(class);
        for (name, value) in fields {
            instance.fields.insert(name.into(), value);
        }
        Rc::new(RefCell::new(instance))
    }

    /// `source` rendered on the VM as an include with `inherited`'s `@ivars`.
    fn render_include(
        source: &str,
        data: &Value,
        inherited: &Rc<RefCell<Instance>>,
    ) -> Result<Result<Rendered, RuntimeError>, Box<dyn std::error::Error>> {
        let nodes = parse_template(source)?;
        Ok(VmTemplate::compile(&nodes)?.render_inheriting(&mut view_vm(), data, Some(inherited)))
    }

    /// A partial's free names bind the controller's `@ivars` past its data
    /// and before the template env. They used to be copied into the
    /// partial's data.
    #[test]
    fn an_include_binds_the_controller_ivars_past_its_data(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let inherited = controller(vec![
            ("title", Value::String("Posts".into())),
            ("post", Value::String("from @post".into())),
            ("params", Value::String("the request's".into())),
            ("count", Value::Int(2)),
        ]);
        let data = hash(vec![("post", Value::String("passed".into()))]);
        let cases = [
            (
                "<%= post %>|<%= @title %>|<%= title.upcase %>|<%= params.nil? %>|<%= absent.nil? %>",
                "passed|Posts|POSTS|true|true",
            ),
            (
                "<% for i in [1, 2] %><%= i %>:<%= @title %>;<% end %>",
                "1:Posts;2:Posts;",
            ),
            (
                "<% title = title + \"!\" %><%= title %>|<%= count + 1 %>",
                "Posts!|3",
            ),
            (
                "<%= [1].map { |x| title + post }.join(\",\") %>",
                "Postspassed",
            ),
            ("<%= h(@title) %>|<%= locals.length %>", "Posts|1"),
        ];
        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        for (source, expected) in cases {
            assert_eq!(
                render_include(source, &data, &inherited)??.html,
                expected,
                "{source}"
            );
        }
        Ok(())
    }

    /// A controller's `@clock` is what an include's bare `clock` reads: the
    /// VM refuses that render rather than call the builtin.
    #[test]
    fn an_inherited_clock_is_refused() -> Result<(), Box<dyn std::error::Error>> {
        let inherited = controller(vec![("clock", Value::Int(5))]);
        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        match render_include("<%= clock + 1 %>", &hash(vec![]), &inherited)? {
            Err(err) => assert!(err.to_string().contains("rename one of them"), "{err}"),
            Ok(rendered) => return Err(format!("the builtin was called: {}", rendered.html).into()),
        }
        Ok(())
    }

    /// A form's `_soli_ts` field is a signed timestamp in seconds: two renders
    /// a second boundary apart differ there and nowhere else (a slow Windows
    /// runner hit it). Its value is blanked before the renders are compared.
    fn without_form_timestamp(html: &str) -> String {
        const FIELD: &str = "name=\"_soli_ts\" value=\"";
        let mut out = String::with_capacity(html.len());
        let mut rest = html;
        while let Some(at) = rest.find(FIELD) {
            let value_start = at + FIELD.len();
            out.push_str(&rest[..value_start]);
            rest = &rest[value_start..];
            rest = rest.find('"').map_or("", |end| &rest[end..]);
        }
        out.push_str(rest);
        out
    }

    fn assert_renders_same(source: &str, data: &Value) {
        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        let nodes = parse_template(source).unwrap_or_else(|e| panic!("{source}: {e}"));
        // Each render as its own request: a form's honeypot ids restart.
        crate::interpreter::builtins::spam::reset_honeypot_ids();
        let tree = tree_render(source, data).unwrap_or_else(|e| panic!("{source}: tree: {e}"));
        let compiled =
            VmTemplate::compile(&nodes).unwrap_or_else(|e| panic!("{source}: compile: {e}"));
        let mut vm = view_vm();
        crate::interpreter::builtins::spam::reset_honeypot_ids();
        let on_vm = compiled
            .render(&mut vm, data)
            .unwrap_or_else(|e| panic!("{source}: vm: {e}"))
            .html;
        assert_eq!(
            without_form_timestamp(&on_vm),
            without_form_timestamp(&tree),
            "{source}"
        );
        assert!(
            vm.globals
                .keys()
                .all(|name| !name.starts_with("__tpl_form_scope_")),
            "a form scope leaked into the VM's globals"
        );
    }

    /// `form_with` / `fields_for` blocks, including the builder name put back
    /// when the block ends.
    #[test]
    fn a_form_block_renders_on_the_view_vm() {
        let post = hash(vec![
            ("title", Value::String("Hi <there>".into())),
            ("author", hash(vec![("name", Value::String("Ada".into()))])),
        ]);
        let items = array(vec![Value::String("a".into()), Value::String("b".into())]);
        let cases = [
            (
                "<%- form_with(post, {\"url\": \"/posts\", \"method\": \"get\"}) do -%>\n<%- f.text_field(\"title\") -%>\n<%- end -%>\n",
                hash(vec![("post", post.clone())]),
            ),
            (
                "<%- form_with(null, {\"url\": \"/search\", \"method\": \"get\"}) do |form| -%>\n<%- form.text_field(\"q\") -%>\n<%- end -%>\n[<%= form %>]",
                hash(vec![]),
            ),
            (
                "before[<%= kept %>]<%- form_with(null, {\"url\": \"/search\", \"method\": \"get\"}) do |kept| -%><%= kept.class %><%- end -%>after[<%= kept %>]",
                hash(vec![("kept", Value::String("hello".into()))]),
            ),
            (
                "<%- form_with(post, {\"url\": \"/x\"}) do |f| -%>\n<%- f.fields_for(\"author\") do |af| -%>\n<%- af.text_field(\"name\") -%>\n<%- end -%>\n<%- end -%>",
                hash(vec![("post", post.clone())]),
            ),
            (
                "<%- form_with(null, {\"url\": \"/x\", \"method\": \"get\"}) do |f| -%>[<%= f.url %>]<%- f.fields_for(\"author\") do |f| -%>[<%= f.url %>]<%- end -%>[<%= f.url %>]<%- end -%>",
                hash(vec![]),
            ),
            (
                "<% for item in items %><% form_with(null, {\"url\": \"/x\", \"method\": \"get\"}) do %><%= item %><% end %><% end %>",
                hash(vec![("items", items)]),
            ),
            (
                "<% form_with(null, {\"url\": \"/search\", \"method\": \"get\"}) do %><%= f.class %><% end %><% form_with(null, {\"url\": \"/search\", \"method\": \"get\"}) do %><%= f.class %><% end %>[<%= f %>]",
                hash(vec![]),
            ),
        ];
        let expected = [
            "<form action=\"/posts\" method=\"GET\"><input type=\"text\" id=\"title\" name=\"title\" value=\"Hi &lt;there&gt;\"></form>",
            "<form action=\"/search\" method=\"GET\"><input type=\"text\" id=\"q\" name=\"q\"></form>[]",
            "before[hello]<form action=\"/search\" method=\"GET\">FormBuilder</form>after[hello]",
            // A POST form: the CSRF token, the honeypot, the signed time.
            "<form action=\"/x\" method=\"POST\">",
            "<form action=\"/x\" method=\"GET\">[/x][][/x]</form>",
            "<form action=\"/x\" method=\"GET\">a</form><form action=\"/x\" method=\"GET\">b</form>",
            "<form action=\"/search\" method=\"GET\">FormBuilder</form><form action=\"/search\" method=\"GET\">FormBuilder</form>[]",
        ];
        for ((source, data), expected) in cases.iter().zip(expected) {
            let html = render_on_view_vm(source, data).unwrap_or_else(|e| panic!("{source}: {e}"));
            if expected.ends_with("method=\"POST\">") {
                assert!(html.starts_with(expected), "{source}: {html}");
                assert!(html.contains("name=\"_csrf_token\""), "{html}");
                assert!(html.contains("name=\"_soli_ts\""), "{html}");
                assert!(
                    html.ends_with("<input type=\"text\" id=\"author_name\" name=\"author[name]\" value=\"Ada\"></form>"),
                    "{html}"
                );
            } else {
                assert_eq!(html, expected, "{source}");
            }
        }
    }

    /// A name the form's body assigns stays out of what the layout sees. The
    /// builder's name does too: the block puts back whatever it shadowed.
    #[test]
    fn a_form_block_does_not_hand_its_names_to_the_layout() -> Result<(), Box<dyn std::error::Error>>
    {
        let source = "<% heading = \"Posts\" %>\
             <% form_with(null, {\"url\": \"/search\", \"method\": \"get\"}) do %>\
             <% inner = 1 %>\
             <% end %>\
             <%= heading %>";
        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        let nodes = parse_template(source)?;
        let data = hash(vec![]);
        let compiled = VmTemplate::compile(&nodes)?;
        let mut vm = view_vm();
        let names: ahash::AHashMap<String, Value> =
            crate::template::core_eval::template_env_bindings()
                .into_iter()
                .collect();
        super::install_form_builder_globals(vm.globals.as_map_mut(), &names);
        let rendered = compiled.render(&mut vm, &data)?;
        let names: Vec<&str> = rendered.assigned.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["heading"]);
        assert_eq!(
            rendered.html,
            "<form action=\"/search\" method=\"GET\"></form>Posts"
        );
        Ok(())
    }

    /// A loop whose body is a form, or a `<%= render %>` tag, compiles for
    /// serve; so does a form on its own, as every view does.
    #[test]
    fn a_loop_holding_a_form_or_a_render_tag_compiles_for_serve(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let form = parse_template(
            "<% for item in items %><% form_with(null, {\"url\": \"/x\", \"method\": \"get\"}) do %><%= item %><% end %><% end %>",
        )
        ?;
        assert!(VmTemplate::compile_for_serve(&form).is_ok());

        let partial =
            parse_template("<% for row in rows %><%= render 'things/card', row %><% end %>")?;
        assert!(VmTemplate::compile_for_serve(&partial).is_ok());

        let tiny = parse_template(
            "<% form_with(null, {\"url\": \"/x\", \"method\": \"get\"}) do %><%= item %><% end %>",
        )?;
        assert!(VmTemplate::compile_for_serve(&tiny).is_ok());
        Ok(())
    }

    /// `<%= render 'name' %>` passes the view's data; a context replaces it.
    /// The partial is written raw, the same text the tree-walker writes.
    #[test]
    fn a_render_tag_renders_what_the_tree_walker_renders() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let views = dir.path().join("views");
        std::fs::create_dir_all(views.join("things"))?;
        std::fs::write(views.join("things").join("_card.html.slv"), "[<%= name %>]")?;
        let cache = crate::template::TemplateCache::new(&views);
        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        let cases = [
            (
                "Hello <%= render 'things/card' %>!",
                hash(vec![("name", Value::String("Bea".into()))]),
            ),
            (
                "<%= render 'things/card', {\"name\": \"Bea\"} %>",
                hash(vec![]),
            ),
            (
                "<% who = {\"name\": \"Bea\"} %><%= render 'things/card', who %>",
                hash(vec![]),
            ),
            ("x<%= render 'things/card', missing %>y", hash(vec![])),
        ];
        for (source, data) in cases {
            let nodes = parse_template(source).unwrap_or_else(|e| panic!("{source}: {e}"));
            let tree = tree_render(&format!("partials\n{source}"), &data)
                .unwrap_or_else(|e| panic!("{source}: tree: {e}"));
            let compiled =
                VmTemplate::compile(&nodes).unwrap_or_else(|e| panic!("{source}: compile: {e}"));
            let _guard = RenderingCache::set(&cache);
            let on_vm = compiled
                .render(&mut view_vm(), &data)
                .unwrap_or_else(|e| panic!("{source}: vm: {e}"))
                .html;
            assert_eq!(on_vm, tree, "{source}");
        }
        Ok(())
    }

    /// A bare `clock` is the time in a compiled view, as on the tree-walker
    /// and in an action. It used to be a parameter holding the function: its
    /// value was the function, `clock - started` raised, and serve rendered
    /// every such page twice, the second time on the tree-walker.
    #[test]
    fn a_bare_clock_is_the_time_in_a_compiled_view() -> Result<(), Box<dyn std::error::Error>> {
        let data = hash(vec![("started", Value::Float(1.0))]);
        let cases = [
            "<%= (clock - started) > 0 %>",
            "<% start = clock %><%= ((clock - start) * 1000).round(2) >= 0 %>",
            "<%= type(clock) %>|<%= type(clock()) %>|<%= clock.round > 0 %>",
            "<%= \"#{clock > started}\" %>",
            "<%= [1, 2].map { |i| clock > started }.join(\",\") %>",
            "<% for i in [1] %><%= (clock + i) > started %><% end %>",
            // A `clock` the view binds itself is that binding, on both.
            "<%= [3].map { |clock| clock + 1 }.join(\",\") %>",
            "<% for clock in [7] %><%= clock %><% end %>",
        ];
        for source in cases {
            assert_renders_same(source, &data);
        }
        // Read as the global the bytecode calls, not bound as a parameter.
        let nodes = parse_template("<%= clock - started %>")?;
        assert_eq!(VmTemplate::compile(&nodes)?.params(), ["started"]);
        // One the view assigns stays a parameter, holding what it assigned.
        let nodes = parse_template("<% clock = 5 %><%= clock + 1 %>")?;
        let compiled = VmTemplate::compile(&nodes)?;
        assert_eq!(compiled.params(), ["clock"]);
        assert_eq!(compiled.render(&mut view_vm(), &data)?.html, "6");
        Ok(())
    }

    /// The tree-walker reads a `clock` the data binds (a controller's
    /// `@clock`, even nil), or a helper or an app function named `clock`,
    /// where the bytecode would call the builtin: the VM refuses that render,
    /// rather than write the time in its place.
    #[test]
    fn a_clock_the_data_or_the_app_binds_is_left_to_the_tree_walker(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let _lenient = crate::interpreter::executor::enter_template_lenient_vars();
        let nodes = parse_template("<%= clock + 1 %>")?;
        let compiled = VmTemplate::compile(&nodes)?;
        let five = hash(vec![("clock", Value::Int(5))]);
        assert_eq!(tree_render("<%= clock + 1 %>", &five)?, "6");
        for data in [five, hash(vec![("clock", Value::Null)])] {
            let Err(err) = compiled.render(&mut view_vm(), &data) else {
                return Err("a data-bound `clock` was called as the builtin".into());
            };
            assert!(err.to_string().contains("rename one of them"), "{err}");
        }
        let mut vm = view_vm();
        vm.globals.insert("clock".to_string(), Value::Int(1));
        let Err(err) = compiled.render(&mut vm, &hash(vec![])) else {
            return Err("an app's own `clock` was called as the builtin".into());
        };
        assert!(err.to_string().contains("rename one of them"), "{err}");
        Ok(())
    }

    /// How many times a probe ran on one engine.
    type Calls = Rc<std::cell::Cell<usize>>;

    /// `probe()` for a view, with the calls it got on the VM and on the
    /// tree-walker: the VM's render sets `RENDERING_CACHE`, the tree-walker's
    /// does not. It fails on the engines it is told to.
    fn counting_probe(fails_on_vm: bool, fails_on_tree_walker: bool) -> (Value, Calls, Calls) {
        let on_vm = Calls::default();
        let on_tree_walker = Calls::default();
        let (vm_calls, tree_walker_calls) = (on_vm.clone(), on_tree_walker.clone());
        let native = crate::interpreter::value::NativeFunction::new("probe", Some(0), move |_| {
            let vm = RENDERING_CACHE.with(|c| !c.get().is_null());
            let calls = if vm { &vm_calls } else { &tree_walker_calls };
            calls.set(calls.get() + 1);
            if (vm && fails_on_vm) || (!vm && fails_on_tree_walker) {
                return Err("probe failed".to_string());
            }
            Ok(Value::String("p".into()))
        });
        (Value::NativeFunction(native), on_vm, on_tree_walker)
    }

    /// A page under `views`, rendered with the `application` layout, and
    /// where the two ran: `probe()` is called twice by each.
    fn under_layout(
        page: &str,
        layout: &str,
        data: Vec<(&str, Value)>,
        fails_on_vm: bool,
    ) -> Result<(String, i64, i64), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let views = dir.path().join("views");
        std::fs::create_dir_all(views.join("layouts"))?;
        std::fs::write(views.join("page.html.slv"), page)?;
        std::fs::write(views.join("layouts/application.html.slv"), layout)?;
        std::fs::write(views.join("_part.html.slv"), "<i><%= n %></i>")?;
        let cache = crate::template::TemplateCache::new(&views);
        let (probe, on_vm, on_tree_walker) = counting_probe(fails_on_vm, false);
        let mut html = String::new();
        for n in 1..=2 {
            let mut data = data.clone();
            data.push(("probe", probe.clone()));
            data.push(("n", Value::Int(n)));
            html = cache.render("page", &hash(data), None)?;
        }
        Ok((html, on_vm.get() as i64, on_tree_walker.get() as i64))
    }

    /// Makes a layout worth compiling, and counts where it ran.
    const LOOP: &str = "<% for i in [1, 2] %><%= probe() %><% end %>";

    #[test]
    fn a_layout_renders_on_the_vm() -> Result<(), Box<dyn std::error::Error>> {
        for (page, layout, expected) in [
            ("hi", "<%= yield %>|<%= yield %>", "hi|hi"),
            ("<% content_for \"head\" do %>h<% end %>x", "<%= yield \"head\" %>[<%= yield \"none\" %>]<%= yield %>", "h[]x"),
            ("x", "<% if n > 1 %><%= yield %><% end %>", "x"),
            ("x", "<%= render \"part\" %><%= yield %>", "<i>2</i>x"),
            ("x", "<%= render \"part\", {\"n\": 9} %><%= yield %>", "<i>9</i>x"),
            ("x", "<% content_for \"a\" do %>A<%= yield %><% end %><%= yield \"a\" %>", "Ax"),
            // What the view assigned, on either engine, before the data.
            ("<% title = \"T\" %>x", "<%= title %><%= yield %>", "Tx"),
            ("<% n = \"N\" %>x", "<%= n %><%= yield %>", "Nx"),
            ("<% title = \"T\" %><% for i in [1] %>x<% end %>", "<%= title %><%= yield %>", "Tx"),
            ("x", "<% n = n + 1 %><%= n %><%= yield %>", "3x"),
            ("x", "[<%= missing %>]<%= locals[\"n\"] %><%= yield %>", "[]2x"),
            (
                "<% title = \"T\" %>x",
                "<% if defined(\"title\") %>t<% end %><% if defined(\"n\") %>n<% end %><% if defined(\"zz\") %>z<% end %><%= yield %>",
                "tnx",
            ),
        ] {
            let (html, on_vm, on_tree_walker) =
                under_layout(page, &format!("{LOOP}{layout}"), Vec::new(), false)?;
            assert_eq!(html, format!("pp{expected}"), "{page} in {layout}");
            assert_eq!((on_vm, on_tree_walker), (4, 0), "{page} in {layout}");
        }
        Ok(())
    }

    /// `clock` assigned by the view is not the builtin the layout's bytecode
    /// calls: the render says so rather than write the time.
    #[test]
    fn a_layout_whose_view_rebinds_a_builtin_says_so() {
        let Err(err) = under_layout(
            "<% clock = \"noon\" %>x",
            &format!("{LOOP}<%= clock %><%= yield %>"),
            Vec::new(),
            false,
        ) else {
            panic!("the layout called the builtin `clock`");
        };
        assert!(err.to_string().contains("rename one of them"), "{err}");
    }

    /// One file, as a page and as a layout: `yield` is not the same thing.
    #[test]
    fn a_file_compiles_as_a_view_and_as_a_layout() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let views = dir.path().join("views");
        std::fs::create_dir_all(views.join("layouts"))?;
        std::fs::write(
            views.join("layouts/application.html.slv"),
            "<% for i in [1, 2] %><%= i %><% end %><%= yield %>",
        )?;
        std::fs::write(views.join("page.html.slv"), "page")?;
        let cache = crate::template::TemplateCache::new(&views);
        let data = hash(vec![("content", Value::String("slot".into()))]);
        for _ in 0..2 {
            assert_eq!(cache.render("page", &data, None)?, "12page");
            assert_eq!(
                cache.render("layouts/application", &data, Some(None))?,
                "12slot"
            );
        }
        Ok(())
    }

    /// `defined("title")` was false in a compiled view, whatever it was given.
    #[test]
    fn defined_sees_what_a_compiled_view_is_given() -> Result<(), Box<dyn std::error::Error>> {
        let ask = |names: &[&str]| {
            let asks: String = names
                .iter()
                .map(|n| format!("<% if defined(\"{n}\") %>{n} <% end %>"))
                .collect();
            format!("{LOOP}{asks}")
        };
        let data = || vec![("title", Value::String("T".into()))];
        let (html, on_vm, _) = under_layout(
            &ask(&["title", "n", "h", "nope"]),
            "<%= yield %>",
            data(),
            false,
        )?;
        assert_eq!(html, "pptitle n h ");
        assert_eq!(on_vm, 4);
        // A name of its own: a local of the compiled view.
        for (view, expected) in [
            (format!("<% mine = 1 %>{}", ask(&["mine"])), "ppmine "),
            (
                format!("{LOOP}<% for r in [1] %><% if defined(\"r\") %>r<% end %><% end %>"),
                "ppr",
            ),
        ] {
            let (html, on_vm, on_tree_walker) = under_layout(&view, "<%= yield %>", data(), false)?;
            assert_eq!(html, expected, "{view}");
            assert_eq!((on_vm, on_tree_walker), (4, 0), "{view}");
        }
        // A computed name would be read in the VM's globals: refused.
        let computed = format!("{LOOP}<% if defined(\"ti\" + \"tle\") %>t<% end %>");
        let Err(err) = under_layout(&computed, "<%= yield %>", data(), false) else {
            panic!("a computed `defined` compiled");
        };
        assert!(err.to_string().contains("a computed name"), "{err}");
        Ok(())
    }

    /// A view the VM stops at the handler budget fails: the tree-walker
    /// rendered it again past the budget (its `for` over output checks no
    /// deadline) and returned the whole page, then kept the view on the
    /// tree-walker for good, as if the engines disagreed about it.
    #[test]
    fn a_view_past_the_budget_fails_and_stays_compiled() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let views = dir.path().join("views");
        std::fs::create_dir_all(&views)?;
        std::fs::write(
            views.join("page.html.slv"),
            "<% for row in rows %><%= row %>,<% end %><%= probe() %>",
        )?;
        let cache = crate::template::TemplateCache::new(&views);
        let (probe, on_vm, on_tree_walker) = counting_probe(false, false);
        let many = array((0..200_000).map(Value::Int).collect());
        let data = hash(vec![("probe", probe.clone()), ("rows", many)]);
        {
            let guard = crate::interpreter::deadline::enter(web_time::Duration::from_nanos(1));
            std::thread::sleep(std::time::Duration::from_millis(2));
            let Err(err) = cache.render("page", &data, None) else {
                return Err("a view past the budget rendered".into());
            };
            assert!(err.contains("handler budget"), "{err}");
            drop(guard);
        }
        assert_eq!((on_vm.get(), on_tree_walker.get()), (0, 0));
        // Not demoted: the next request renders on the VM.
        let data = hash(vec![("probe", probe), ("rows", array(vec![Value::Int(1)]))]);
        assert_eq!(cache.render("page", &data, None)?, "1,p");
        assert_eq!((on_vm.get(), on_tree_walker.get()), (1, 0));
        Ok(())
    }

    /// Through serve's render path: a page whose footer reads `clock` bare
    /// is rendered by the VM alone.
    #[test]
    fn a_page_reading_clock_bare_renders_on_the_vm_alone() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let views = dir.path().join("views");
        std::fs::create_dir_all(&views)?;
        std::fs::write(
            views.join("page.html.slv"),
            "<% for i in [1, 2] %><%= probe() %><% end %>|<%= (clock - started) > 0 %>",
        )?;
        let cache = crate::template::TemplateCache::new(&views);
        let (probe, on_vm, on_tree_walker) = counting_probe(false, false);
        let data = hash(vec![("probe", probe), ("started", Value::Float(1.0))]);
        assert_eq!(cache.render("page", &data, None)?, "pp|true");
        assert_eq!((on_vm.get(), on_tree_walker.get()), (2, 0));
        Ok(())
    }

    /// `SOLI_VM_TEMPLATE_DIR=<app>/app/views cargo test … -- --ignored
    /// --nocapture`: how many of an app's views compile, and why the rest do
    /// not.
    #[test]
    #[ignore = "a report over another app's views, run by hand (#1162)"]
    fn coverage_report() {
        let Ok(dir) = crate::platform::env::var("SOLI_VM_TEMPLATE_DIR") else {
            return;
        };
        let mut reasons: std::collections::BTreeMap<String, usize> = Default::default();
        let (mut total, mut ok) = (0, 0);
        let mut stack = vec![std::path::PathBuf::from(dir)];
        while let Some(path) = stack.pop() {
            let Ok(entries) = crate::platform::fs::read_dir(&path) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if crate::platform::fs::is_dir(&p) {
                    stack.push(p);
                    continue;
                }
                if !p.to_string_lossy().ends_with(".slv") {
                    continue;
                }
                total += 1;
                let Ok(source) = crate::platform::fs::read_to_string(&p) else {
                    continue;
                };
                let reason = match parse_template(&source) {
                    Err(_) => "parse error".to_string(),
                    Ok(nodes) => match VmTemplate::compile(&nodes) {
                        Ok(_) => {
                            ok += 1;
                            continue;
                        }
                        Err(reason) => reason.chars().take(60).collect(),
                    },
                };
                *reasons.entry(reason).or_default() += 1;
            }
        }
        println!("compiled {ok}/{total}");
        for (reason, n) in reasons {
            println!("{n:5}  {reason}");
        }
    }
}
