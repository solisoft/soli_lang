//! Controller registry and scanner for OOP controllers.
//!
//! This module handles:
//! - Scanning controllers directory for controller files
//! - Parsing controller files to extract metadata
//! - Registering controller actions with the router
//! - Instantiating controllers per request

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use super::controller::{AfterAction, BeforeAction, ControllerAction, ControllerInfo, LayoutRule};
use super::static_config;
use crate::error::RuntimeError;
use crate::interpreter::builtins::template as template_module;
use crate::interpreter::value::{Function, Instance, Value};
use crate::interpreter::Interpreter;
use crate::serve::tenant::TenantValue;
use crate::span::Span;

// Global registry of all controllers.
// Uses RwLock to allow concurrent reads (most operations) while only blocking for writes.
/// Controllers registered by the application on this thread.
///
/// Per application, not per process: a registry naming one app's controllers
/// would otherwise answer another's layout lookups and before/after-action
/// resolution, and `scan_controllers` in one would overwrite the other.
pub static CONTROLLER_REGISTRY: TenantValue<ControllerRegistry> =
    TenantValue::new(ControllerRegistry::new);

// Thread-local controller instances for current request.
crate::request_local! {
    static CURRENT_CONTROLLER: RefCell<Option<Value>> = const { RefCell::new(None) };
    /// The view directory of the running action's controller (`posts` for
    /// `posts#create`), so `render("new")` can mean `posts/new`.
    static CURRENT_VIEW_DIR: RefCell<Option<String>> = const { RefCell::new(None) };
}

// Hooks as functions, parsed once (see `parsed_hook`).
// Key: the line and the source.
thread_local! {
    #[allow(clippy::missing_const_for_thread_local)]
    static PARSED_HOOKS: RefCell<HashMap<(usize, String), Rc<Function>>> = RefCell::new(HashMap::new());
}

/// Most parsed hooks a thread keeps (see `parsed_hook`).
const PARSED_HOOKS_MAX: usize = 256;

// Thread-local cache of hooks in the form the VM runs (see `hook_function`),
// keyed by the hook's file line, then its source: two hooks may share a source.
// `None` keeps a hook on the interpreter.
type HookFunctions = HashMap<usize, HashMap<String, Option<Rc<Function>>>>;
thread_local! {
    static HOOK_FUNCTIONS: RefCell<HookFunctions> = RefCell::new(HashMap::new());
    /// The worker's global scope, when its app files were loaded on the VM:
    /// what a hook of a controller loaded there is defined in, for the ages
    /// of the globals it assigns.
    static HOOK_SCOPE: RefCell<Option<Rc<RefCell<crate::interpreter::environment::Environment>>>> =
        const { RefCell::new(None) };
}

/// Record the global scope the VM loads this thread's app files into.
pub fn set_hook_scope(scope: Rc<RefCell<crate::interpreter::environment::Environment>>) {
    HOOK_SCOPE.with(|slot| *slot.borrow_mut() = Some(scope));
}

/// Controller registry - stores metadata about all controllers.
#[derive(Debug, Clone)]
pub struct ControllerRegistry {
    controllers: HashMap<String, ControllerInfo>,
}

impl Default for ControllerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ControllerRegistry {
    /// Create a new empty registry.
    pub fn new() -> Self {
        Self {
            controllers: HashMap::new(),
        }
    }

    /// Register a controller.
    pub fn register(&mut self, info: ControllerInfo) {
        self.controllers.insert(info.class_name.clone(), info);
    }

    /// Get a controller by its class name (e.g., "posts" for PostsController).
    pub fn get(&self, class_name: &str) -> Option<&ControllerInfo> {
        self.controllers.get(class_name)
    }

    /// Get a controller by its full name (e.g., "PostsController"). A
    /// controller in a bounded context (`Billing::InvoicesController`) is
    /// registered under the short name its file declares, and under the route
    /// key of its folder (`billing/invoices`): the qualified name finds it by
    /// that key. Its layout, looked up by the class name of the running
    /// instance, used to be missed — the page fell back on the default layout.
    pub fn get_by_name(&self, name: &str) -> Option<&ControllerInfo> {
        if let Some(found) = self.controllers.values().find(|c| c.name == name) {
            return Some(found);
        }
        let (route_key, short) = qualified_route_key(name)?;
        self.controllers.get(&route_key).filter(|c| c.name == short)
    }

    /// The controller that `parent` names in the file of route key `key`: the
    /// one of its own namespace first, then of the namespaces around it.
    fn parent_of(&self, key: &str, parent: &str) -> Option<&ControllerInfo> {
        if let Some(resource) = parent.strip_suffix("Controller") {
            let resource = snake_case(resource);
            let mut namespace = key;
            while let Some((outer, _)) = namespace.rsplit_once('/') {
                let found = self.controllers.get(&format!("{outer}/{resource}"));
                if let Some(found) = found.filter(|c| c.name == parent) {
                    return Some(found);
                }
                namespace = outer;
            }
            let found = self.controllers.get(&resource);
            if let Some(found) = found.filter(|c| c.name == parent) {
                return Some(found);
            }
        }
        self.get_by_name(parent)
    }

    /// Get all controllers.
    pub fn all(&self) -> Vec<&ControllerInfo> {
        self.controllers.values().collect()
    }
}

/// `Billing::InvoicesController` → (`billing/invoices`, `InvoicesController`):
/// the route key a controller in `app/controllers/billing/invoices_controller.sl`
/// is registered under, and the short name its file declares. `None` for a
/// name with no module.
fn qualified_route_key(name: &str) -> Option<(String, &str)> {
    let (modules, short) = name.rsplit_once("::")?;
    let resource = short.strip_suffix("Controller")?;
    let mut segments: Vec<String> = modules.split("::").map(snake_case).collect();
    segments.push(snake_case(resource));
    Some((segments.join("/"), short))
}

fn snake_case(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// Scan controllers directory and register all controllers.
/// After registration, inherits before/after actions and layout from parent controllers.
///
/// A controller whose hooks cannot be read answers an error for every action,
/// and the scan fails once the others are registered: a guard that is not
/// understood closes the page.
pub fn scan_controllers(controllers_dir: &Path) -> Result<(), String> {
    // Protected bundles ship binary ASTs — the source text this scan
    // scrapes no longer exists. The registry info was precomputed at build
    // time into the bundle metadata; register from there instead.
    if let Some(meta) = crate::bundle::bundle_meta() {
        if meta.protected {
            CONTROLLER_REGISTRY.write(|registry| {
                for info in &meta.controllers {
                    registry.register(info.clone());
                }
                resolve_controller_inheritance(registry, &meta.controller_superclasses);
            });
            return Ok(());
        }
    }

    let mut superclasses: HashMap<String, String> = HashMap::new(); // route key -> parent class
    let mut refused: Vec<String> = Vec::new();
    // A mounted engine's controllers are guarded as the application's are.
    let mut scanned = Vec::new();
    let engines = crate::serve::engine_loader::engine_directories("app/controllers");
    for dir in std::iter::once(controllers_dir.to_path_buf()).chain(engines) {
        let files = controller_files(&dir)?;
        scanned.extend(
            files
                .into_iter()
                .map(|path| (relative_route_key(&path, &dir), path)),
        );
    }
    let mut owners: HashMap<String, std::path::PathBuf> = HashMap::new();
    CONTROLLER_REGISTRY.write(|registry| {
        for (key, path) in scanned {
            let Some(file_name) = path.file_stem().and_then(|n| n.to_str()) else {
                continue;
            };
            if let Some(owner) = owners.insert(key.clone(), path.clone()) {
                // One class for the two files, and the hooks of one of them.
                let error = format!(
                    "{}: the controller `{key}` is also {}",
                    path.display(),
                    owner.display()
                );
                let name = format!("{}Controller", to_class_name(file_name));
                registry.register(closed(&name, &key, &error));
                refused.push(error);
                continue;
            }
            let read = crate::platform::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|source| parse_controller_source(&source, file_name, &key));
            match read {
                Ok((info, parent)) => {
                    if let Some(parent) = parent {
                        superclasses.insert(key, parent);
                    }
                    registry.register(info);
                }
                Err(e) => {
                    let error = format!("{}: {e}", path.display());
                    let name = format!("{}Controller", to_class_name(file_name));
                    registry.register(closed(&name, &key, &error));
                    refused.push(error);
                }
            }
        }
        resolve_controller_inheritance(registry, &superclasses);
    });
    if refused.is_empty() {
        Ok(())
    } else {
        Err(refused.join("\n"))
    }
}

/// The `*_controller.sl` files under `dir`.
fn controller_files(dir: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    let mut found = Vec::new();
    if !crate::platform::fs::exists(dir) {
        return Ok(found);
    }
    for entry in crate::platform::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if crate::platform::fs::is_dir(&path) {
            found.extend(controller_files(&path)?);
        } else if path.extension().is_some_and(|ext| ext == "sl")
            && path
                .file_stem()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("_controller"))
        {
            found.push(path);
        }
    }
    Ok(found)
}

/// A controller none of whose actions runs: each answers `error`.
fn closed(name: &str, route_key: &str, error: &str) -> ControllerInfo {
    let mut info = ControllerInfo::new(name, route_key);
    let message = serde_json::Value::from(error.replace("#{", "# {"));
    info.before_actions.push(BeforeAction {
        actions: Vec::new(),
        handler_source: format!("fn(req) {{ throw {message} }}"),
        source_line: 1,
    });
    info
}

/// Resolve inheritance: copy before/after actions and layout from parent controllers
/// to children that don't define their own.
/// Inherited hooks from a parent controller: before-actions, after-actions,
/// the default layout, and per-action layout rules.
type InheritedHooks = (
    Vec<BeforeAction>,
    Vec<AfterAction>,
    Option<String>,
    Vec<LayoutRule>,
);

fn resolve_controller_inheritance(
    registry: &mut ControllerRegistry,
    // Route key -> parent class: two controllers of one name, in two
    // namespaces, have each their own parent.
    superclass_map: &HashMap<String, String>,
) {
    // Collect inherited hooks by walking each child's whole ancestor chain
    // in the registry as scanned. Building on a parent's already-resolved
    // hooks instead depended on the map's iteration order: a grandchild
    // seen before its parent missed every grandparent hook, layout included,
    // differently from one boot to the next.
    let mut inherited: HashMap<String, InheritedHooks> = HashMap::new();

    for child_key in superclass_map.keys() {
        // Nearest ancestor first; stops at a class the registry does not
        // know (`Controller`, a plain class) or on a cycle.
        let mut ancestors: Vec<&ControllerInfo> = Vec::new();
        let mut seen: Vec<&str> = vec![child_key.as_str()];
        let mut key = child_key;
        while let Some(parent_info) = superclass_map
            .get(key)
            .and_then(|parent| registry.parent_of(key, parent))
        {
            if seen.contains(&parent_info.class_name.as_str()) {
                break;
            }
            ancestors.push(parent_info);
            key = &parent_info.class_name;
            seen.push(key);
        }
        if ancestors.is_empty() {
            continue;
        }

        // Hooks run root first; the nearest layout and per-action rules win.
        let mut before_actions = Vec::new();
        let mut after_actions = Vec::new();
        for ancestor in ancestors.iter().rev() {
            before_actions.extend(ancestor.before_actions.iter().cloned());
            after_actions.extend(ancestor.after_actions.iter().cloned());
        }
        let layout = ancestors.iter().find_map(|a| a.layout.clone());
        let action_layouts = ancestors
            .iter()
            .flat_map(|a| a.action_layouts.iter().cloned())
            .collect();

        inherited.insert(
            child_key.clone(),
            (before_actions, after_actions, layout, action_layouts),
        );
    }

    // Apply inherited hooks to child controllers
    for (child_key, (parent_before, parent_after, parent_layout, parent_action_layouts)) in
        inherited
    {
        if let Some(child_info) = registry.controllers.get_mut(&child_key) {
            // Prepend parent before_actions (parent hooks run first)
            let mut combined = parent_before;
            combined.append(&mut child_info.before_actions);
            child_info.before_actions = combined;

            // Prepend parent after_actions
            let mut combined = parent_after;
            combined.append(&mut child_info.after_actions);
            child_info.after_actions = combined;

            // Inherit layout if child doesn't define one
            if child_info.layout.is_none() {
                child_info.layout = parent_layout;
            }

            // Append parent per-action rules after the child's own, so a
            // child rule for the same action overrides the inherited one
            // (`layout_for` returns the first match).
            child_info.action_layouts.extend(parent_action_layouts);
        }
    }
}

/// The metadata of a controller file, and the class its class extends (unless
/// it is `Controller`). Also used at BUILD time by `soli build --protect`
/// (src/bundle.rs) to precompute the registry info of sources that ship as
/// binary ASTs.
///
/// `route_key` is the routing key the framework expects on lookups (e.g.
/// `admin/categories` for `app/controllers/admin/categories_controller.sl`).
/// It must be derived from the file's path so it matches what the router
/// uses — deriving from the class name produces `admin_categories`, which
/// silently breaks `before_action`/`after_action` resolution for nested
/// controllers.
pub(crate) fn parse_controller_source(
    source: &str,
    file_name: &str,
    route_key: &str,
) -> Result<(ControllerInfo, Option<String>), String> {
    let tokens = crate::lexer::Scanner::new(source)
        .scan_tokens()
        .map_err(|e| e.to_string())?;
    let program = crate::parser::Parser::new(tokens)
        .parse()
        .map_err(|e| e.to_string())?;
    let expected = format!("{}Controller", to_class_name(file_name));
    let class = static_config::controller_class(&program, &expected);
    let name = class.map_or_else(|| to_class_name(file_name), |class| class.name.clone());
    let mut info = ControllerInfo::new(&name, route_key);
    if let Some(class) = class {
        static_config::read(source, class, &mut info)?;
    }

    // Extract public methods (actions)
    extract_actions(source, &name, &mut info);

    // OpenAPI doc comments and `permit` body shapes, for /openapi.json.
    info.docs = super::api_docs::extract_action_docs(source);

    let parent = class
        .and_then(|class| class.superclass.clone())
        .filter(|parent| parent != "Controller");
    Ok((info, parent))
}

/// Compute the registry/route key for a controller file relative to the
/// controllers directory. Strips `_controller` from the file stem and joins
/// any subdirectory segments with `/`.
///
/// - `controllers_dir/posts_controller.sl` → `posts`
/// - `controllers_dir/admin/categories_controller.sl` → `admin/categories`
fn relative_route_key(path: &Path, root: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let no_ext = rel.with_extension("");
    let mut segments: Vec<String> = no_ext
        .components()
        .filter_map(|c| c.as_os_str().to_str().map(str::to_string))
        .collect();
    if let Some(last) = segments.last_mut() {
        if let Some(stripped) = last.strip_suffix("_controller") {
            *last = stripped.to_string();
        }
    }
    segments.join("/")
}

/// Convert "posts_controller" to "Posts"
fn to_class_name(file_name: &str) -> String {
    let without_suffix = file_name.strip_suffix("_controller").unwrap_or(file_name);

    let mut result = String::new();
    let mut capitalize = true;
    for c in without_suffix.chars() {
        if c == '_' {
            capitalize = true;
        } else if capitalize {
            result.push(c.to_ascii_uppercase());
            capitalize = false;
        } else {
            result.push(c);
        }
    }
    result
}

/// Extract public methods (actions) from controller source.
fn extract_actions(source: &str, class_name: &str, info: &mut ControllerInfo) {
    for line in source.lines() {
        let trimmed = line.trim();

        // Accept both `fn name(...)` and `def name(...)` — the lexer treats
        // them as the same keyword, so users writing Ruby-style function-only
        // controllers should not be silently skipped here.
        let after_kw = trimmed
            .strip_prefix("fn ")
            .or_else(|| trimmed.strip_prefix("def "));

        if let Some(rest) = after_kw {
            if let Some(fn_name) = extract_fn_name(rest) {
                if !fn_name.starts_with('_') {
                    info.actions.push(ControllerAction {
                        controller_name: info.class_name.clone(),
                        class_name: class_name.to_string(),
                        action_name: fn_name,
                        is_public: true,
                    });
                }
            }
        }
    }
}

/// Extract function name from the post-keyword remainder, e.g. for
/// `fn name(req: Any) -> Any {` the caller passes `name(req: Any) -> Any {`.
fn extract_fn_name(rest: &str) -> Option<String> {
    let trimmed = rest.trim_start();
    let name_end = trimmed.find('(')?;
    Some(trimmed[..name_end].to_string())
}

/// Set the current controller for this thread (for accessing from helpers).
pub fn set_current_controller(controller: Value) {
    CURRENT_CONTROLLER.with(|c| {
        *c.borrow_mut() = Some(controller);
    });
}

/// Record the running action's controller key as the directory a bare
/// `render("new")` resolves under.
pub fn set_current_view_dir(dir: &str) {
    CURRENT_VIEW_DIR.with(|c| *c.borrow_mut() = Some(dir.to_string()));
}

/// The running action's view directory, if an action is running.
pub fn get_current_view_dir() -> Option<String> {
    CURRENT_VIEW_DIR.with(|c| c.borrow().clone())
}

/// Get the current controller for this thread.
pub fn get_current_controller() -> Option<Value> {
    CURRENT_CONTROLLER.with(|c| c.borrow().clone())
}

/// The namespace a hook of the current controller reads names in: the
/// controller's qualified class name when it lives in a bounded context
/// (`Billing::InvoicesController`), as its methods do. A hook is compiled
/// from its source text, apart from the class, so it does not inherit the
/// class's namespace on its own: without this, `Invoice` in a
/// `before_action` of `module Billing` was an undefined variable while the
/// same name worked in every action.
pub fn current_controller_namespace() -> Option<String> {
    match get_current_controller()? {
        Value::Instance(inst) => {
            let name = inst.borrow().class.name.clone();
            name.contains("::").then_some(name)
        }
        _ => None,
    }
}

/// The same hook text in two classes (of two namespaces, or of two apps served
/// by one thread) compiles to two functions.
fn hook_cache_key(handler_source: &str, namespace: Option<&str>) -> String {
    let class = match get_current_controller() {
        Some(Value::Instance(instance)) => Rc::as_ptr(&instance.borrow().class) as usize,
        _ => 0,
    };
    format!(
        "{}\0{class}\0{handler_source}",
        namespace.unwrap_or_default()
    )
}

/// Clear the current controller.
pub fn clear_current_controller() {
    CURRENT_VIEW_DIR.with(|c| *c.borrow_mut() = None);
    CURRENT_CONTROLLER.with(|c| {
        *c.borrow_mut() = None;
    });
}

/// Work around a parser quirk where `fn(x) { }; <next_stmt>` fails to parse
/// when the body is empty. If the body between the first `{` after `fn(...)`
/// and the matching closing `}` is only whitespace, substitute `{ null }`.
/// An empty hook is effectively a no-op anyway, so this preserves semantics.
fn normalize_empty_handler_body(src: &str) -> String {
    let Some(open) = src.find('{') else {
        return src.to_string();
    };
    let Some(close) = src.rfind('}') else {
        return src.to_string();
    };
    if close <= open {
        return src.to_string();
    }
    let body = &src[open + 1..close];
    if body.chars().all(|c| c.is_whitespace()) {
        let mut out = String::with_capacity(src.len() + 6);
        out.push_str(&src[..open]);
        out.push_str("{ null }");
        out.push_str(&src[close + 1..]);
        return out;
    }
    src.to_string()
}

/// A hook in the form the VM runs: its `fn(...) { ... }` as a method, so that
/// bound to the controller instance `this` is the controller and `@foo = ...`
/// writes to it, as in an action. Parsed once per worker thread; `None` when
/// the source is not one lambda, or the hook was demoted to the interpreter
/// (`demote_hook_function`).
///
/// It is as old as its controller's methods: like them it rebinds the globals
/// bound before the class, not any.
pub fn hook_function(handler_source: &str, source_line: usize) -> Option<Rc<Function>> {
    let namespace = current_controller_namespace();
    let cache_key = hook_cache_key(handler_source, namespace.as_deref());
    HOOK_FUNCTIONS.with(|cache| {
        if let Some(known) = cache
            .borrow()
            .get(&source_line)
            .and_then(|by_source| by_source.get(&cache_key))
        {
            return known.clone();
        }
        let built = build_hook_function(handler_source, source_line)
            .ok()
            .map(|mut hook| {
                // The VM compiler reads a function's namespace from its closure
                // (`vm::compiler::namespace_of`), as for a method of a nested
                // class, and the age of the globals it assigns from the root.
                let mut env = match controller_method() {
                    Some(method) => crate::interpreter::environment::Environment::with_enclosing(
                        method.closure.clone(),
                    ),
                    None => match HOOK_SCOPE.with(|slot| slot.borrow().clone()) {
                        Some(scope) => {
                            crate::interpreter::environment::Environment::with_enclosing(scope)
                        }
                        None => crate::interpreter::environment::Environment::new(),
                    },
                };
                if let Some(namespace) = &namespace {
                    env.define(
                        crate::interpreter::domain::NAMESPACE_BINDING.to_string(),
                        Value::String(namespace.clone().into()),
                    );
                }
                hook.closure = Rc::new(RefCell::new(env));
                hook.defined_at = hook_generation();
                Rc::new(hook)
            });
        cache
            .borrow_mut()
            .entry(source_line)
            .or_default()
            .insert(cache_key, built.clone());
        built
    })
}

/// The youngest method of the current controller's class, or of its nearest
/// ancestor with one: a hook is as old, and sees the globals it sees.
fn controller_method() -> Option<Rc<Function>> {
    let Value::Instance(instance) = get_current_controller()? else {
        return None;
    };
    let mut class = Some(instance.borrow().class.clone());
    while let Some(current) = class {
        let youngest = current
            .methods
            .borrow()
            .values()
            .chain(current.static_methods.values())
            .max_by_key(|method| method.defined_at)
            .cloned();
        if youngest.is_some() {
            return youngest;
        }
        class = current.superclass.clone();
    }
    None
}

/// The `defined_at` of a hook of the current controller.
fn hook_generation() -> u64 {
    if let Some(method) = controller_method() {
        return method.defined_at;
    }
    // A controller the VM loaded has no interpreter method to date it by:
    // the generation its file was bound at does.
    if let Some(Value::Instance(instance)) = get_current_controller() {
        let mut class = Some(instance.borrow().class.clone());
        while let Some(current) = class {
            if current.loaded_at.get() > 0 {
                return current.loaded_at.get();
            }
            class = current.superclass.clone();
        }
    }
    Function::ANY_GLOBAL
}

/// Keep a hook on the interpreter for the rest of this thread's life.
pub fn demote_hook_function(handler_source: &str, source_line: usize) {
    let cache_key = hook_cache_key(handler_source, current_controller_namespace().as_deref());
    HOOK_FUNCTIONS.with(|cache| {
        cache
            .borrow_mut()
            .entry(source_line)
            .or_default()
            .insert(cache_key, None);
    });
}

pub(super) fn build_hook_function(
    handler_source: &str,
    source_line: usize,
) -> Result<Function, String> {
    // Padded like `execute_handler_source`, so spans carry the file's lines.
    let wrapped_source = format!(
        "{}let __handler = {};",
        "\n".repeat(source_line.saturating_sub(1)),
        normalize_empty_handler_body(handler_source)
    );
    let tokens = crate::lexer::Scanner::new(&wrapped_source)
        .scan_tokens()
        .map_err(|e| format!("Lexer error in handler: {e}"))?;
    let program = crate::parser::Parser::new(tokens)
        .parse()
        .map_err(|e| format!("Parser error in handler: {e}"))?;
    let [stmt] = program.statements.as_slice() else {
        return Err("a hook is one fn(req) { … }".to_string());
    };
    let crate::ast::StmtKind::Let {
        initializer: Some(lambda),
        ..
    } = &stmt.kind
    else {
        return Err("a hook is one fn(req) { … }".to_string());
    };
    let crate::ast::ExprKind::Lambda {
        params,
        return_type,
        body,
    } = &lambda.kind
    else {
        return Err("a hook is one fn(req) { … }".to_string());
    };
    Ok(Function {
        name: "hook".to_string(),
        params: params.clone().into(),
        body: Rc::new(body.clone()),
        is_method: true,
        span: Some(lambda.span),
        return_type: return_type.as_deref().cloned(),
        ..Function::default()
    })
}

/// Run a before_action hook on the interpreter; answers what it returned.
pub fn execute_handler_source(
    handler_source: &str,
    source_line: usize,
    interpreter: &mut Interpreter,
    req: Value,
) -> Result<Value, RuntimeError> {
    // Surface errors so a broken hook 500s instead of falling through to the
    // action.
    run_hook(handler_source, source_line, interpreter, &[req])
}

/// Run an after_action hook on the interpreter, with the request and the
/// response.
pub fn execute_after_handler_source(
    handler_source: &str,
    source_line: usize,
    interpreter: &mut Interpreter,
    req: Value,
    response: Value,
) -> Result<Value, RuntimeError> {
    run_hook(handler_source, source_line, interpreter, &[req, response])
}

/// Call the hook as a method of the current controller: `this` is the
/// controller (so `@foo = …` reaches the view), its locals are its own, and it
/// rebinds only the globals an action may.
fn run_hook(
    handler_source: &str,
    source_line: usize,
    interpreter: &mut Interpreter,
    args: &[Value],
) -> Result<Value, RuntimeError> {
    let hook = parsed_hook(handler_source, source_line)
        .map_err(|e| RuntimeError::new(e, Span::default()))?;
    let mut env =
        crate::interpreter::environment::Environment::for_call(interpreter.environment.clone());
    if let Some(namespace) = current_controller_namespace() {
        env.define(
            crate::interpreter::domain::NAMESPACE_BINDING.to_string(),
            Value::String(namespace.into()),
        );
    }
    if let Some(controller) = get_current_controller() {
        env.define("this".to_string(), controller);
    }
    let span = hook.span.unwrap_or_default();
    let args = args[..args.len().min(hook.params.len())].to_vec();
    let bound = Function {
        name: hook.name.clone(),
        params: hook.params.clone(),
        body: hook.body.clone(),
        closure: Rc::new(RefCell::new(env)),
        is_method: true,
        span: hook.span,
        return_type: hook.return_type.clone(),
        defined_at: hook_generation(),
        ..Function::default()
    };
    interpreter.call_value(Value::Function(Rc::new(bound)), args, span)
}

/// The hook's function, parsed once per worker thread.
fn parsed_hook(handler_source: &str, source_line: usize) -> Result<Rc<Function>, String> {
    PARSED_HOOKS.with(|cache| {
        let mut cache = cache.borrow_mut();
        let key = (source_line, handler_source.to_string());
        if let Some(hook) = cache.get(&key) {
            return Ok(hook.clone());
        }
        let hook = Rc::new(build_hook_function(handler_source, source_line)?);
        // Keyed by source, so every edit of a hook under hot reload adds an
        // entry and the old ones are never looked up again. An app has a
        // handful of hooks: past the cap, start over rather than keep them all.
        if cache.len() >= PARSED_HOOKS_MAX {
            cache.clear();
        }
        cache.insert(key, hook.clone());
        Ok(hook)
    })
}

/// Create a new controller instance for the given class name.
pub fn create_controller_instance(
    class_name: &str,
    interpreter: &mut Interpreter,
) -> Result<Value, String> {
    // Look up the class
    let class_value = interpreter
        .environment
        .borrow()
        .get(class_name)
        .ok_or_else(|| format!("Controller class '{}' not found", class_name))?
        .clone();

    // Instantiate the class
    instantiate_class(&class_value)
}

/// Instantiate a class value to create an instance.
fn instantiate_class(class_value: &Value) -> Result<Value, String> {
    match class_value {
        Value::Class(class_rc) => {
            // Create instance with empty fields
            let instance = Instance::new(class_rc.clone());
            Ok(Value::Instance(Rc::new(RefCell::new(instance))))
        }
        _ => Err("Cannot instantiate non-class value".to_string()),
    }
}

/// Set up the request context for a controller instance.
/// This injects req, params, session, headers, cookies into the controller.
pub fn setup_controller_context(
    controller: &Value,
    req: &Value,
    params: &Value,
    session: &Value,
    headers: &Value,
    cookies: &Value,
) {
    if let Value::Instance(inst_rc) = controller {
        let mut inst = inst_rc.borrow_mut();
        inst.fields.insert("req".into(), req.clone());
        inst.fields.insert("params".into(), params.clone());
        inst.fields.insert("session".into(), session.clone());
        inst.fields.insert("headers".into(), headers.clone());
        // The same headers where a free function can reach them: `eui?` asks
        // what the caller will accept, and it is not a method on anything.
        template_module::set_current_headers(headers.clone());
        inst.fields.insert("cookies".into(), cookies.clone());
    }

    // Also set the current request context for view rendering
    template_module::set_current_request(req.clone());
}

#[cfg(test)]
mod tests {

    /// `D < C < B < A`, only `A` sets the layout and a before-action.
    fn chain() -> (ControllerRegistry, HashMap<String, String>) {
        let mut registry = ControllerRegistry::new();
        let mut base = ControllerInfo::new("AController", "a");
        base.layout = Some("admin".into());
        base.before_actions.push(BeforeAction {
            actions: Vec::new(),
            handler_source: "fn(req) { nil }".into(),
            source_line: 1,
        });
        registry.register(base);
        let mut supers = HashMap::new();
        for (child, parent) in [("b", "A"), ("c", "B"), ("d", "C")] {
            registry.register(ControllerInfo::new(
                &format!("{}Controller", child.to_uppercase()),
                child,
            ));
            supers.insert(child.to_string(), format!("{parent}Controller"));
        }
        (registry, supers)
    }

    #[test]
    fn a_layout_reaches_every_generation_whatever_the_map_order() {
        // Each HashMap is seeded afresh, so the iteration order varies run
        // to run; the old resolution missed the grandparent in some of them.
        for _ in 0..32 {
            let (mut registry, supers) = chain();
            resolve_controller_inheritance(&mut registry, &supers);
            for name in ["BController", "CController", "DController"] {
                let info = registry.get_by_name(name).expect("registered");
                assert_eq!(info.layout_for("index").as_deref(), Some("admin"), "{name}");
                assert_eq!(info.before_actions.len(), 1, "{name}");
            }
        }
    }

    #[test]
    fn a_qualified_controller_name_maps_to_its_route_key() {
        assert_eq!(
            qualified_route_key("Billing::InvoicesController"),
            Some(("billing/invoices".to_string(), "InvoicesController"))
        );
        assert_eq!(
            qualified_route_key("RiskManagement::BusinessValuesController"),
            Some((
                "risk_management/business_values".to_string(),
                "BusinessValuesController"
            ))
        );
        assert_eq!(qualified_route_key("PostsController"), None);
        assert_eq!(qualified_route_key("Billing::Ledger"), None);
    }
    use super::*;

    // The VM runs a hook as a method built from its lambda: the parameters and
    // body are the lambda's, and its spans keep the controller file's lines.
    #[test]
    fn hook_function_is_the_lambda_as_a_method() {
        let hook = build_hook_function("fn(req, response) {\n  @seen = req\n  response\n}", 12)
            .expect("a lambda builds");
        assert!(hook.is_method);
        let names: Vec<&str> = hook.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["req", "response"]);
        assert_eq!(hook.body.len(), 2);
        assert_eq!(hook.span.map(|s| s.line), Some(12));

        let empty = build_hook_function("fn(req) { }", 3).expect("an empty hook builds");
        assert_eq!(
            empty.body.len(),
            1,
            "its body is the `null` it is normalized to"
        );

        assert!(build_hook_function("fn(req) { req ", 1).is_err());
    }

    // A demoted hook stays on the interpreter: the cache answers `None` for it
    // from then on, and only for that line.
    #[test]
    fn demoted_hook_is_not_offered_to_the_vm() {
        let source = "fn(req) { req }";
        assert!(hook_function(source, 7).is_some());
        demote_hook_function(source, 7);
        assert!(hook_function(source, 7).is_none());
        assert!(hook_function(source, 8).is_some());
    }

    // Parser quirk: `fn(x) { }; <next_stmt>` fails to parse when the body is
    // empty, so a hook stub written as `fn(req) { }` used to 500 every
    // request with "Unexpected token 'EOF'". Normalize empty bodies to
    // `{ null }` so they parse and behave as a no-op.
    #[test]
    fn normalize_empty_handler_body_substitutes_null() {
        assert_eq!(
            normalize_empty_handler_body("fn(req) { }"),
            "fn(req) { null }"
        );
        assert_eq!(
            normalize_empty_handler_body("fn(req) {\n    \n}"),
            "fn(req) { null }"
        );
        // Non-empty body is preserved verbatim.
        assert_eq!(
            normalize_empty_handler_body("fn(req) { return req; }"),
            "fn(req) { return req; }"
        );
        // Body containing only a hash literal isn't "empty" — leave it alone.
        assert_eq!(
            normalize_empty_handler_body("fn(req) { {\"a\": 1} }"),
            "fn(req) { {\"a\": 1} }"
        );
    }

    #[test]
    fn relative_route_key_uses_slash_for_subdirs() {
        use std::path::PathBuf;
        let root = PathBuf::from("/app/controllers");
        assert_eq!(
            relative_route_key(&root.join("posts_controller.sl"), &root),
            "posts"
        );
        assert_eq!(
            relative_route_key(&root.join("admin/categories_controller.sl"), &root),
            "admin/categories"
        );
        assert_eq!(
            relative_route_key(&root.join("admin/users/sessions_controller.sl"), &root),
            "admin/users/sessions"
        );
    }

    // Regression: a before_action that does `@foo = x` must actually write to
    // the current controller instance so the auto-view-injection at render-time
    // can expose it. This is the end-to-end guarantee behind the
    // `@current_user = req["current_user"]` pattern in hooks.
    #[test]
    fn handler_binds_this_to_current_controller() {
        use crate::interpreter::value::{Class, HashKey, HashPairs, Instance};

        let class = Rc::new(Class {
            name: "TestController".to_string(),
            ..Default::default()
        });
        let instance_rc = Rc::new(RefCell::new(Instance::new(class)));
        let instance_val = Value::Instance(instance_rc.clone());
        set_current_controller(instance_val);

        let mut interp = crate::interpreter::Interpreter::new();
        let req_hash = Rc::new(RefCell::new({
            let mut h = HashPairs::default();
            h.insert(HashKey::String("uid".into()), Value::Int(7));
            h
        }));
        let req = Value::Hash(req_hash);

        // Handler: reads from req, writes to the controller via @sigil.
        let handler_source = "fn(req) { @uid_from_hook = req[\"uid\"]; req }";
        let result = execute_handler_source(handler_source, 1, &mut interp, req);

        // The hook should return the req (not an error).
        assert!(
            result.is_ok(),
            "handler should execute cleanly: {:?}",
            result
        );

        // The controller instance should now hold the field set by the hook.
        let fields = &instance_rc.borrow().fields;
        assert_eq!(
            fields.get("uid_from_hook"),
            Some(&Value::Int(7)),
            "@uid_from_hook must be written to the instance the hook's `this` is bound to. \
             Without the bind, the free fn has no this, and the write silently fails or \
             scribbles on some other object."
        );
        clear_current_controller();
    }

    #[test]
    fn registers_all_action_specific_before_actions() {
        let source = r#"
class UsersController extends Controller {
    static {
        this.layout = "application";

        this.before_action(:index) = fn(req) {
            return { "status": 403, "body": "Forbidden" };
            req
        }

        this.before_action(:new, :create, :edit, :update, :destroy) = fn(req) {
            return { "status": 401, "body": "Unauthorized" };
            req
        }
    }
}
"#;
        let (info, _) = parse_controller_source(source, "users_controller", "users").unwrap();

        assert_eq!(info.before_actions.len(), 2, "both hooks must register");
        assert_eq!(info.before_actions[0].actions, vec!["index"]);
        assert_eq!(
            info.before_actions[1].actions,
            vec!["new", "create", "edit", "update", "destroy"]
        );
    }

    #[test]
    fn registers_per_action_layout_rules() {
        let source = r#"
class ReportsController extends Controller {
    static {
        this.layout = "admin";
        this.layout("print", only: [:invoice, :receipt]);
        this.layout("blank", except: [:index]);
    }
}
"#;
        let (info, _) = parse_controller_source(source, "reports_controller", "reports").unwrap();

        assert_eq!(info.layout.as_deref(), Some("admin"), "default layout");
        assert_eq!(info.action_layouts.len(), 2, "two per-action rules");

        // `only` rule wins for its listed actions.
        assert_eq!(info.layout_for("invoice").as_deref(), Some("print"));
        assert_eq!(info.layout_for("receipt").as_deref(), Some("print"));

        // The `except` rule (registered second) covers everything but `index`;
        // it only takes effect for actions the `print` rule didn't claim.
        assert_eq!(info.layout_for("show").as_deref(), Some("blank"));

        // `index` is excluded from the blank rule and not in the print rule,
        // so it falls through to the controller-wide default.
        assert_eq!(info.layout_for("index").as_deref(), Some("admin"));
    }

    #[test]
    fn layout_call_without_filters_applies_to_all_actions() {
        let source = r#"
class PagesController extends Controller {
    static {
        this.layout("marketing");
    }
}
"#;
        let (info, _) = parse_controller_source(source, "pages_controller", "pages").unwrap();

        assert_eq!(info.action_layouts.len(), 1);
        assert_eq!(info.layout_for("anything").as_deref(), Some("marketing"));
    }

    fn parsed(body: &str) -> Result<ControllerInfo, String> {
        let source = format!("class XController < Controller\n{body}\nend\n");
        parse_controller_source(&source, "x_controller", "x").map(|(info, _)| info)
    }

    /// Each was a controller without its guard, and no word of it.
    #[test]
    fn a_hook_is_read_however_it_is_written() -> Result<(), String> {
        for (hook, actions) in [
            (
                "this.before_action = fn(req) { # isn't a \"guard\" {\n req }",
                vec![],
            ),
            ("this.before_action = fn(req)\n  req\nend", vec![]),
            ("this.before_action = |req| { req }", vec![]),
            ("this.before_action = (fn(req) { req })", vec![]),
            ("this.before_action=fn(req) { req }", vec![]),
            ("@before_action = fn(req) { req }", vec![]),
            ("this.before_action(fn(req) { req })", vec![]),
            ("this.before_action( :a ) = fn(req) { req }", vec!["a"]),
            ("this.before_action(\"a\") = fn(req) { req }", vec!["a"]),
            (
                "this.before_action([:a, :b]) = fn(req) { req }",
                vec!["a", "b"],
            ),
            ("this.before_action(:a, fn(req) { req })", vec!["a"]),
            (
                "this.before_action(:a,\n  :b) = fn(req) { req }",
                vec!["a", "b"],
            ),
            (
                "if true\n this.before_action = fn(req) { req }\nend",
                vec![],
            ),
        ] {
            let info = parsed(&format!("static {{\n{hook}\n}}"))?;
            assert_eq!(info.before_actions.len(), 1, "{hook}");
            assert_eq!(info.before_actions[0].actions, actions, "{hook}");
        }
        Ok(())
    }

    #[test]
    fn a_hook_that_cannot_be_read_is_an_error() {
        for (hook, why) in [
            ("this.before_action = guard", "is not a function"),
            ("this.before_action(:a) = guard", "is not a function"),
            ("this.before_action(:a)", "is not a function"),
            ("this.before_action()", "has no function"),
            (
                "this.before_action([]) = fn(req) { req }",
                "names no action",
            ),
            ("this.before_action(name) = fn(req) { req }", "as symbols"),
            (
                "this.before_action(only: [:a]) = fn(req) { req }",
                "takes action names",
            ),
            ("this.after_action = 1", "is not a function"),
        ] {
            let error = parsed(&format!("static {{\n{hook}\n}}"))
                .map(|info| info.before_actions.len())
                .unwrap_err();
            assert!(
                error.starts_with("line 3: ") && error.contains(why),
                "{hook}: {error}"
            );
        }
    }

    #[test]
    fn hooks_keep_their_text_their_line_and_their_order() -> Result<(), String> {
        let info = parsed(
            "# a comment on static { … }\nstatic {\n  this.before_action(:a) = fn(req) { \"é\" }\n  \
             this.before_action = fn(req) { 1 }\n  this.before_action = fn(r) { 2 }\n  \
             this.after_action = fn(req, response) { response }\n}",
        )?;
        let hooks: Vec<(&str, usize)> = info
            .before_actions
            .iter()
            .map(|h| (h.handler_source.as_str(), h.source_line))
            .collect();
        assert_eq!(
            hooks,
            [
                ("fn(req) { 1 }", 5),
                ("fn(r) { 2 }", 6),
                ("fn(req) { \"é\" }", 4)
            ]
        );
        assert_eq!(info.after_actions.len(), 1);
        Ok(())
    }

    #[test]
    fn the_class_of_a_file_is_the_one_its_name_announces() -> Result<(), String> {
        let source = "class Helper\n  static { x = 1 }\nend\nmodule Admin\n  \
                      class XController < BaseController\n    static { this.layout = \"a\" }\n  \
                      end\n  class Other\n  end\nend\n";
        let (info, parent) = parse_controller_source(source, "x_controller", "admin/x")?;
        assert_eq!(info.name, "XController");
        assert_eq!(info.layout.as_deref(), Some("a"));
        assert_eq!(parent.as_deref(), Some("BaseController"));
        let (info, _) = parse_controller_source(source, "y_controller", "admin/y")?;
        assert_eq!(info.name, "XController");
        let (info, parent) = parse_controller_source("def index\n  1\nend\n", "z_controller", "z")?;
        assert_eq!((info.name.as_str(), parent), ("Z", None));
        Ok(())
    }

    /// `Admin::PostsController` and `PostsController`, each its own base.
    #[test]
    fn two_controllers_of_one_name_inherit_from_their_own_parents() {
        let mut registry = ControllerRegistry::new();
        for (name, key, guard) in [
            ("BaseController", "base", Some("outer")),
            ("BaseController", "admin/base", Some("inner")),
            ("PostsController", "posts", None),
            ("PostsController", "admin/posts", None),
            ("PostsController", "admin/deep/posts", None),
            ("PagesController", "admin/pages", None),
        ] {
            let mut info = ControllerInfo::new(name, key);
            info.before_actions.extend(guard.map(|guard| BeforeAction {
                actions: Vec::new(),
                handler_source: guard.to_string(),
                source_line: 1,
            }));
            registry.register(info);
        }
        let supers = [
            ("posts", "BaseController"),
            ("admin/posts", "BaseController"),
            ("admin/deep/posts", "BaseController"),
            ("admin/pages", "PostsController"),
        ]
        .map(|(key, parent)| (key.to_string(), parent.to_string()));
        resolve_controller_inheritance(&mut registry, &HashMap::from(supers));
        for (key, guard) in [
            ("posts", "outer"),
            ("admin/posts", "inner"),
            ("admin/deep/posts", "inner"),
            ("admin/pages", "inner"),
        ] {
            let hooks = registry.get(key).map(|c| c.before_actions.as_slice());
            let sources: Vec<&str> = hooks
                .unwrap_or_default()
                .iter()
                .map(|h| h.handler_source.as_str())
                .collect();
            assert_eq!(sources, [guard], "{key}");
        }
    }

    #[test]
    fn a_controller_that_cannot_be_read_is_closed() {
        let info = closed("XController", "x", "x.sl: line 3: \"quoted\" #{1}");
        let hook = &info.before_actions[0];
        assert!(hook.actions.is_empty());
        assert!(build_hook_function(&hook.handler_source, 1).is_ok());
        assert!(hook.handler_source.contains("# {1}"));
    }

    // `def` is a synonym for `fn` at the lexer level, so function-style
    // controllers written with `def` must register actions too — otherwise
    // routes silently 404 with no visible parse error.
    #[test]
    fn extract_actions_accepts_def_keyword() {
        let source = r#"
def index(req)
  return render("posts/index")
end

def show(req)
  return render("posts/show")
end

def _private_helper(req)
  return null
end
"#;
        let mut info = ControllerInfo::new("PostsController", "posts");
        extract_actions(source, "PostsController", &mut info);

        let names: Vec<&str> = info
            .actions
            .iter()
            .map(|a| a.action_name.as_str())
            .collect();
        assert_eq!(names, vec!["index", "show"]);
    }
}
