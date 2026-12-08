//! Controller implementation for OOP-style controllers.
//!
//! This module provides OOP-style controllers with:
//! - Class-based controller architecture
//! - Before/after action hooks
//! - Request context injection
//! - Shared helper methods
//!
//! # Example Usage
//!
//! ```soli
//! class ApplicationController extends Controller {
//!     static {
//!         this.layout = "application";
//!         this.before_action = fn(req) {
//!             let user_id = req.session["user_id"];
//!             if user_id != null {
//!                 req["current_user"] = User.find(user_id);
//!             }
//!             return req;
//!         };
//!     }
//! }
//!
//! class PostsController extends ApplicationController {
//!     static {
//!         this.layout = "posts";
//!         this.before_action(:show, :edit, :update, :delete) = fn(req) {
//!             let post = Post.find(req.params["id"]);
//!             if post == null {
//!                 return error(404, "Post not found");
//!             }
//!             req["post"] = post;
//!             return req;
//!         };
//!     }
//!
//!     fn index(req: Any) -> Any {
//!         let posts = Post.all();
//!         return render("posts/index", { "posts": posts });
//!     }
//!
//!     fn show(req: Any) -> Any {
//!         return render("posts/show", { "post": req["post"] });
//!     }
//!
//!     # Private helper (not exposed as action)
//!     fn _validate_post(req: Any) -> Bool {
//!         return req.params["title"] != null;
//!     }
//! }
//! ```

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::interpreter::environment::Environment;
use crate::interpreter::value::{Class, NativeFunction, Value};

#[cfg(test)]
mod tests {
    use super::*;

    fn controller_class() -> Rc<Class> {
        let mut env = Environment::new();
        register_controller_class(&mut env);
        match env.get("Controller").unwrap() {
            Value::Class(c) => c,
            _ => panic!("Controller should be registered as a Class"),
        }
    }

    // `this.before_action(:show) = fn(...)` is parsed as a call to `before_action`.
    // At class-definition time we need the static method to exist on Controller so
    // the call doesn't blow up with "Cannot access property 'before_action'".
    // Actual hook registration happens via the registry's textual scan.
    #[test]
    fn controller_exposes_noop_before_action_and_after_action() {
        let class = controller_class();
        assert!(
            class.native_static_methods.contains_key("before_action"),
            "Controller must expose a static before_action so the filtered-hook DSL call resolves"
        );
        assert!(
            class.native_static_methods.contains_key("after_action"),
            "Controller must expose a static after_action for symmetry with before_action"
        );
        let f = class.native_static_methods.get("before_action").unwrap();
        // No-op: returns Null regardless of arity so `before_action(:a, :b, handler)` is safe.
        let result = (f.func)(&[Value::Null, Value::Int(1)]).unwrap();
        assert!(matches!(result, Value::Null));
    }
}

/// Register all controller built-ins in the environment.
pub fn register_controller_builtins(env: &mut Environment) {
    register_controller_class(env);
    register_action_class(env);
}

/// `class PayInvoice < Action`: a controller with one action, `call(req)`,
/// that declares its own route in its body (`post "/invoices/:id/pay"`,
/// #1298). It is a `Controller` — hooks, CSRF, `render` — keyed by its class
/// (`Billing::PayInvoice` → `billing/pay_invoice`). The loader reads the
/// routes from the file; at run time a route line only checks it sits in an
/// `Action`.
fn register_action_class(env: &mut Environment) {
    let Some(Value::Class(controller)) = env.get("Controller") else {
        return;
    };
    let action_class = Class {
        name: "Action".to_string(),
        superclass: Some(controller),
        native_static_methods: HashMap::new(),
        native_methods: HashMap::new(),
        static_fields: Rc::new(RefCell::new(HashMap::new())),
        nested_classes: Rc::new(RefCell::new(HashMap::new())),
        ..Default::default()
    };
    env.define("Action".to_string(), Value::Class(Rc::new(action_class)));
    env.define(
        crate::vm::compiler_classes::ACTION_ROUTE_NATIVE.to_string(),
        Value::NativeFunction(NativeFunction::new(
            crate::vm::compiler_classes::ACTION_ROUTE_NATIVE,
            None,
            check_action_route,
        )),
    );
}

/// `post "/path"` in a class body: the class must be an `Action`, the path
/// a string starting with `/`.
fn check_action_route(args: &[Value]) -> Result<Value, String> {
    let (Some(Value::Class(class)), Some(verb)) = (args.first(), args.get(1)) else {
        return Err("a route line belongs in the body of an Action".to_string());
    };
    let verb = verb.to_string().to_lowercase();
    let mut ancestor = Some(class.clone());
    let mut is_action = false;
    while let Some(current) = ancestor {
        if current.name == "Action" {
            is_action = true;
            break;
        }
        ancestor = current.superclass.clone();
    }
    if !is_action {
        return Err(format!(
            "`{verb} \"/path\"` in the body of {} declares an Action's route: write `class {} < Action`, or route a controller in config/routes.sl",
            class.name, class.name
        ));
    }
    match args.get(2) {
        Some(Value::String(path)) if path.starts_with('/') => Ok(Value::Null),
        _ => Err(format!(
            "{}: `{verb}` takes the route's path, a string starting with `/`",
            class.name
        )),
    }
}

/// Define the Controller base class.
fn register_controller_class(env: &mut Environment) {
    // `this.before_action(:show, :edit) = fn(req) {...}` parses as the call
    // `this.before_action(:show, :edit, fn(req) {...})` (see parser desugar in
    // `parse_infix`). Actual hook registration is done by the controller
    // registry's textual scan of `app/controllers/*.sl` at `soli serve` startup,
    // so the runtime call just needs to be a silent no-op. Same for after_action.
    let mut native_static_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    native_static_methods.insert(
        "before_action".to_string(),
        Rc::new(NativeFunction::new(
            "Controller.before_action",
            None,
            |_| Ok(Value::Null),
        )),
    );
    native_static_methods.insert(
        "after_action".to_string(),
        Rc::new(NativeFunction::new("Controller.after_action", None, |_| {
            Ok(Value::Null)
        })),
    );

    let controller_class = Class {
        name: "Controller".to_string(),
        superclass: None,
        native_static_methods,
        native_methods: HashMap::new(),
        static_fields: Rc::new(RefCell::new(HashMap::new())),
        nested_classes: Rc::new(RefCell::new(HashMap::new())),
        ..Default::default()
    };
    env.define(
        "Controller".to_string(),
        Value::Class(Rc::new(controller_class)),
    );
}

/// Controller action information for routing.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ControllerAction {
    pub controller_name: String, // "posts"
    pub class_name: String,      // "PostsController"
    pub action_name: String,     // "index"
    pub is_public: bool,         // true if not starting with _
}

/// Before action hook.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BeforeAction {
    pub actions: Vec<String>,   // Empty = all actions
    pub handler_source: String, // Soli function source code
    /// 1-based line number where `fn(...)` starts in the original controller
    /// file. Used by the handler executor to pad the wrapped source so that
    /// AST span lines align with the original file — without this, every
    /// before_action hit gets attributed to lines 1..N of the synthetic
    /// wrapper, polluting the controller's coverage map.
    pub source_line: usize,
}

/// After action hook.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AfterAction {
    pub actions: Vec<String>,   // Empty = all actions
    pub handler_source: String, // Soli function source code
    /// See `BeforeAction::source_line`.
    pub source_line: usize,
}

/// A per-action layout rule from `this.layout("name", only:/except: [...])`.
///
/// `only`/`except` mirror `before_action` filters: an empty `only` means
/// "all actions"; `except` subtracts from that set. The default
/// `this.layout = "..."` declaration is stored separately on
/// `ControllerInfo.layout` and acts as the fallback when no rule matches.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LayoutRule {
    pub layout: String,
    pub only: Vec<String>,   // Empty = all actions
    pub except: Vec<String>, // Actions this rule must NOT apply to
}

impl LayoutRule {
    /// Whether this rule applies to `action`.
    fn matches(&self, action: &str) -> bool {
        let in_only = self.only.is_empty() || self.only.iter().any(|a| a == action);
        let excluded = self.except.iter().any(|a| a == action);
        in_only && !excluded
    }
}

/// Controller metadata for routing.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ControllerInfo {
    pub name: String,       // "PostsController"
    pub class_name: String, // "posts"
    pub actions: Vec<ControllerAction>,
    pub before_actions: Vec<BeforeAction>,
    pub after_actions: Vec<AfterAction>,
    pub layout: Option<String>,
    /// Per-action layout overrides, declared via
    /// `this.layout("name", only: [...])` / `except: [...]`. Checked in
    /// order; the first matching rule wins, falling back to `layout`.
    pub action_layouts: Vec<LayoutRule>,
    /// OpenAPI doc comments (and `permit` body shapes) by action name. See
    /// `api_docs`. `default` keeps bundles built before it deserializing.
    #[serde(default)]
    pub docs: std::collections::HashMap<String, super::api_docs::ActionDoc>,
}

impl ControllerInfo {
    /// Create a new ControllerInfo.
    pub fn new(name: &str, class_name: &str) -> Self {
        Self {
            name: name.to_string(),
            class_name: class_name.to_string(),
            actions: Vec::new(),
            before_actions: Vec::new(),
            after_actions: Vec::new(),
            layout: None,
            action_layouts: Vec::new(),
            docs: std::collections::HashMap::new(),
        }
    }

    /// Resolve the layout for `action`: the first matching per-action rule,
    /// else the controller's default `layout`. Returns `None` only when
    /// neither is set (render then falls back to the "application" default).
    pub fn layout_for(&self, action: &str) -> Option<String> {
        for rule in &self.action_layouts {
            if rule.matches(action) {
                return Some(rule.layout.clone());
            }
        }
        self.layout.clone()
    }

    /// Check if an action should run before-actions.
    pub fn should_run_before(&self, action: &str) -> bool {
        // If no before_actions defined, run for all
        if self.before_actions.is_empty() {
            return true;
        }
        // Check if action is in any before_action's list
        for ba in &self.before_actions {
            if ba.actions.is_empty() || ba.actions.contains(&action.to_string()) {
                return true;
            }
        }
        false
    }

    /// Check if an action should run after-actions.
    pub fn should_run_after(&self, action: &str) -> bool {
        // If no after_actions defined, skip
        if self.after_actions.is_empty() {
            return false;
        }
        // Check if action is in any after_action's list
        for aa in &self.after_actions {
            if aa.actions.is_empty() || aa.actions.contains(&action.to_string()) {
                return true;
            }
        }
        false
    }
}
