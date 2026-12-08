//! Served-action regressions for the VM's dispatch: a worker loads the app on
//! the tree-walker, copies its globals into the VM, and runs every action on
//! the VM (`call_class_method`). These run that arrangement in-process and
//! assert the VM answered without demoting the action, so a VM gap cannot hide
//! behind the tree-walker re-run.

use std::cell::RefCell;
use std::rc::Rc;

use super::call_class_method;
use crate::interpreter::value::{HashPairs, Instance, Value};
use crate::interpreter::Interpreter;
use crate::lexer::Scanner;
use crate::parser::Parser;

/// An app loaded the way a production worker loads it.
pub(super) struct ServedApp {
    pub interpreter: Interpreter,
    pub vm: crate::vm::Vm,
}

impl ServedApp {
    pub fn load(source: &str) -> Self {
        let tokens = Scanner::new(source).scan_tokens().expect("lexer error");
        let program = Parser::new(tokens).parse().expect("parser error");
        let mut interpreter = Interpreter::new();
        interpreter.interpret(&program).expect("app should load");
        let mut vm = crate::vm::Vm::new();
        let all_globals = interpreter.environment.borrow().get_all_bindings();
        for (name, value) in all_globals {
            vm.globals.insert(name, value);
        }
        ServedApp { interpreter, vm }
    }

    /// Run `Class#action` on the VM, as a request would, and insist the VM
    /// answered: a demotion re-runs the action on the tree-walker, which
    /// would hide what the VM did.
    pub fn call(&mut self, class_name: &str, action: &str) -> Value {
        let class = match self.interpreter.environment.borrow().get(class_name) {
            Some(Value::Class(class)) => class,
            other => panic!("{class_name} is not a class: {other:?}"),
        };
        let instance = Value::Instance(Rc::new(RefCell::new(Instance::new(class.clone()))));
        let request = Value::Hash(Rc::new(RefCell::new(HashPairs::default())));
        call_class_method(Some(&mut self.vm), &class, &instance, action, &request)
            .unwrap_or_else(|e| panic!("{class_name}#{action} failed: {e}"))
    }
}

const POLICIES: &str = r#"
class ArticlePolicy
  def show?
    true
  end
end

class AdminReportPolicy < ArticlePolicy
  def show?
    false
  end
end

class Base
  def m
    1
  end
end

class Mid < Base
  def m
    super.m() + 10
  end
end

class Leaf < Mid
  def m
    super.m() + 100
  end
end

class PagesController
  def articles
    ArticlePolicy.new().show?()
  end

  def reports
    AdminReportPolicy.new().show?()
  end

  def reports_by_send
    AdminReportPolicy.new().send("show?")
  end

  def reports_bare
    policy = AdminReportPolicy.new()
    policy.show?
  end

  def base_m
    Base.new().m()
  end

  def leaf_m
    Leaf.new().m()
  end

  def mid_m
    Mid.new().m()
  end
end
"#;

/// A subclass override must win even after the parent's method was compiled.
///
/// The VM caches a compiled tree-walker method on the class that declares it,
/// and dispatch took the first compiled method anywhere up the chain before
/// compiling the receiver's own. So once `ArticlePolicy#show?` had run on a
/// worker, `AdminReportPolicy#show?` (admin-only) was skipped for it and a
/// guest was let through.
#[test]
fn a_subclass_override_wins_after_the_parent_method_was_compiled() {
    let mut app = ServedApp::load(POLICIES);
    assert_eq!(app.call("PagesController", "articles"), Value::Bool(true));
    assert_eq!(
        app.call("PagesController", "reports"),
        Value::Bool(false),
        "a direct call must reach the subclass override"
    );
    assert_eq!(
        app.call("PagesController", "reports_by_send"),
        Value::Bool(false),
        "send must reach the subclass override"
    );
    assert_eq!(
        app.call("PagesController", "reports_bare"),
        Value::Bool(false),
        "a paren-less call must reach the subclass override"
    );
}

/// The same through `send` first, on a fresh worker: the parent compiled by
/// `send`, then the child reached by `send`.
#[test]
fn send_reaches_the_override_after_the_parent_was_sent_to() {
    let mut app = ServedApp::load(&format!(
        "{POLICIES}\nclass SendController\n  def parent\n    ArticlePolicy.new().send(\"show?\")\n  end\nend\n"
    ));
    assert_eq!(app.call("SendController", "parent"), Value::Bool(true));
    assert_eq!(
        app.call("PagesController", "reports_by_send"),
        Value::Bool(false)
    );
}

/// `super.m()` resolves level by level too: with `Base#m` compiled first,
/// `Leaf#m`'s `super` must reach `Mid#m`, not jump to `Base#m`.
#[test]
fn super_reaches_the_nearest_override_after_an_ancestor_was_compiled() {
    let mut app = ServedApp::load(POLICIES);
    assert_eq!(app.call("PagesController", "base_m"), Value::Int(1));
    assert_eq!(app.call("PagesController", "leaf_m"), Value::Int(111));
    // And again, now that every level is compiled.
    assert_eq!(app.call("PagesController", "leaf_m"), Value::Int(111));
}

/// The order the review found on a served app: the whole chain first, then
/// its root alone, then the chain again. `Base#m` run alone must not make
/// `Leaf#m`'s `super` skip `Mid#m` (it answered 101 on the branch before the
/// 2.29.4 merge, for the rest of the worker's life).
#[test]
fn super_still_reaches_the_middle_override_after_the_root_ran_alone() {
    let mut app = ServedApp::load(POLICIES);
    assert_eq!(app.call("PagesController", "leaf_m"), Value::Int(111));
    assert_eq!(app.call("PagesController", "base_m"), Value::Int(1));
    assert_eq!(app.call("PagesController", "leaf_m"), Value::Int(111));
    assert_eq!(app.call("PagesController", "mid_m"), Value::Int(11));
    assert_eq!(app.call("PagesController", "leaf_m"), Value::Int(111));
}

const GUARDED: &str = r#"
def signed_in?
  false
end

def current_name
  "guest"
end

class AccountController
  def show
    return "redirect:/login" unless signed_in?

    "secret page"
  end

  def greet
    name = current_name
    "hello #{name} #{current_name.upcase}"
  end

  def keeps_lambdas
    callback = fn() { "called" }
    holder = callback
    holder()
  end
end
"#;

/// A zero-argument global def read bare is called on the VM, as on the
/// tree-walker. The VM read `signed_in?` as the function itself — always
/// truthy — so `return redirect("/login") unless signed_in?` served the
/// protected page in production while --dev redirected.
#[test]
fn a_bare_zero_argument_global_is_called_in_a_vm_action() {
    let mut app = ServedApp::load(GUARDED);
    assert_eq!(
        app.call("AccountController", "show"),
        Value::String("redirect:/login".into())
    );
    assert_eq!(
        app.call("AccountController", "greet"),
        Value::String("hello guest GUEST".into())
    );
    assert_eq!(
        app.call("AccountController", "keeps_lambdas"),
        Value::String("called".into()),
        "a lambda kept in a variable is read as the function"
    );
}

/// A zero-parameter static that reads `this`, read bare (`Post.recent`, the
/// house style), runs once and returns to the action. It ran through
/// `call_method_bound_args`, whose `run()` did not stop at its own frame: the
/// rest of the action ran inside it (its side effects twice), and the outer
/// dispatch loop then panicked on an empty frame stack — a 500.
#[test]
fn a_bare_static_reading_this_returns_to_the_action() {
    let mut app = ServedApp::load(
        r##"
hits = []

class Probe
  static def me
    this
  end
end

class BareStaticController
  def index
    klass = Probe.me
    hits.push("after")
    "#{klass} #{hits.length}"
  end
end
"##,
    );
    assert_eq!(
        app.call("BareStaticController", "index"),
        Value::String("<class Probe> 1".into())
    );
    let hits = app.interpreter.environment.borrow().get("hits").unwrap();
    let Value::Array(hits) = hits else {
        panic!("hits is not an array: {hits:?}")
    };
    assert_eq!(hits.borrow().len(), 1, "the action's side effect ran twice");
}

/// A VM action that runs out of handler budget answers the timeout: it is
/// neither demoted nor re-run on the tree-walker. The VM's timeout was an
/// ordinary error, so serve moved the action to the tree-walker for good and
/// started it over there, past its deadline — whose comprehensions did not
/// check it either.
#[test]
fn a_vm_timeout_is_not_rerun_on_the_tree_walker() {
    let mut app = ServedApp::load(
        r#"
hits = []

class SlowController
  def index
    hits.push("ran")
    total = 0
    200000.times { |i| total = i }
    total
  end
end
"#,
    );
    let class = match app.interpreter.environment.borrow().get("SlowController") {
        Some(Value::Class(class)) => class,
        other => panic!("SlowController is not a class: {other:?}"),
    };
    let instance = Value::Instance(Rc::new(RefCell::new(Instance::new(class.clone()))));
    let request = Value::Hash(Rc::new(RefCell::new(HashPairs::default())));
    let result = {
        let _budget = crate::interpreter::deadline::enter(web_time::Duration::from_nanos(1));
        std::thread::sleep(std::time::Duration::from_millis(2));
        call_class_method(Some(&mut app.vm), &class, &instance, "index", &request)
    };
    let err = result.expect_err("the action ran past its budget");
    assert!(err.to_string().contains("handler budget"), "{err}");
    let hits = app.interpreter.environment.borrow().get("hits").unwrap();
    let Value::Array(hits) = hits else {
        panic!("hits is not an array: {hits:?}")
    };
    assert_eq!(hits.borrow().len(), 1, "the action was run a second time");
}

const STATICS: &str = r##"
class Post
  static def visible_to(user)
    "#{this}:parent-allows:#{user}"
  end

  static def scope_name
    "#{this}:parent-scope"
  end
end

class Note < Post
  static def visible_to(user)
    "child-denies:#{user}"
  end

  static def scope_name
    "child-scope"
  end
end

class Draft < Post
  static def visible_to(user)
    "#{this}:draft-denies:#{user}"
  end

  static def scope_name
    "#{this}:draft-scope"
  end
end

class Reply < Note
end

class ScopesController
  def parent
    "#{Post.visible_to(1)} #{Post.scope_name()} #{Post.scope_name}"
  end

  def child
    "#{Note.visible_to(1)} #{Note.scope_name()} #{Note.scope_name}"
  end

  def draft
    "#{Draft.visible_to(1)} #{Draft.scope_name()} #{Draft.scope_name}"
  end

  def reply
    "#{Reply.visible_to(1)} #{Reply.scope_name()} #{Reply.scope_name}"
  end
end
"##;

/// A subclass's static override must win after the parent's static was
/// compiled. A tree-walker `static def` that reads `this` is compiled on the
/// class that declares it, and the VM's static dispatch took the first
/// compiled static anywhere up the chain: once `Post.visible_to(user)` had
/// run on a worker, `Note.visible_to(user)` — a narrower scope — ran Post's
/// body. Checked with and without parentheses, for an override that reads
/// `this` and one that does not, and through an intermediate class.
#[test]
fn a_subclass_static_override_wins_after_the_parent_static_was_compiled() {
    let mut app = ServedApp::load(STATICS);
    assert_eq!(
        app.call("ScopesController", "parent"),
        Value::String(
            "<class Post>:parent-allows:1 <class Post>:parent-scope <class Post>:parent-scope"
                .into()
        )
    );
    for _ in 0..2 {
        assert_eq!(
            app.call("ScopesController", "child"),
            Value::String("child-denies:1 child-scope child-scope".into()),
            "an override that does not read `this` must win"
        );
        assert_eq!(
            app.call("ScopesController", "draft"),
            Value::String(
                "<class Draft>:draft-denies:1 <class Draft>:draft-scope <class Draft>:draft-scope"
                    .into()
            ),
            "an override that reads `this` must win"
        );
        assert_eq!(
            app.call("ScopesController", "reply"),
            Value::String("child-denies:1 child-scope child-scope".into()),
            "the nearest override must win through an intermediate class"
        );
    }
}

const LABELLED: &str = r##"
class Greeter
  def hello(name: String = "you")
    "parent #{name}"
  end

  def wave
    "parent wave"
  end
end

class LoudGreeter < Greeter
  def hello(name: String = "you")
    "child #{name}"
  end

  def wave
    "child wave"
  end
end

class GreetController
  def parent
    "#{Greeter.new().hello(name: "a")} #{Greeter.new().wave()}"
  end

  def child
    "#{LoudGreeter.new().hello(name: "b")} #{LoudGreeter.new().wave()}"
  end

  def child_loop
    greeter = LoudGreeter.new()
    out = []
    3.times { |i| out.push(greeter.wave()) }
    out.join(",")
  end
end
"##;

/// The branch's own call paths resolve the nearest definition too: a
/// labelled call (`call_method_named`), and the fast tier's per-site method
/// cache, which used to remember the first compiled method anywhere up the
/// chain and so ran `Greeter#wave` for a `LoudGreeter` once the parent's had
/// been compiled.
#[test]
fn labelled_and_cached_calls_reach_the_subclass_override() {
    let mut app = ServedApp::load(LABELLED);
    assert_eq!(
        app.call("GreetController", "parent"),
        Value::String("parent a parent wave".into())
    );
    for _ in 0..2 {
        assert_eq!(
            app.call("GreetController", "child"),
            Value::String("child b child wave".into())
        );
        assert_eq!(
            app.call("GreetController", "child_loop"),
            Value::String("child wave,child wave,child wave".into())
        );
    }
}

/// A bare `this.before_action = fn(req) { … }` leaves a static field of that
/// name; the `this.before_action(:create, :answer) = fn …` after it is the
/// call `before_action(:create, :answer, fn)`, which must reach the
/// controller's no-op declaration and not the stored one-argument hook
/// (bonfire's `CheckinsController` stopped the boot with "expected 1, got 3").
const HOOKS: &str = r#"
class CheckinsController < Controller
  static {
    this.before_action = fn(req) { req }
    this.before_action(:create, :answer) = fn(req) { req }
    this.after_action = fn(req, response) { response }
    this.after_action(:create) = fn(req, response) { response }
  }

  def index
    "listed"
  end
end
"#;

#[test]
fn a_bare_hook_then_hooks_for_some_actions_load_and_serve() {
    let mut app = ServedApp::load(HOOKS);
    assert_eq!(
        app.call("CheckinsController", "index"),
        Value::String("listed".into())
    );
}

/// #1304: a failed action is reported with the frame it failed in, named by
/// its controller — read from the VM before the worker resets it. The production log printed `<no stack frames captured>`
/// for every failing action once actions ran on the VM.
#[test]
fn a_failed_action_keeps_its_frame() -> Result<(), String> {
    let mut app = ServedApp::load(
        r#"
class LogController < Controller
  def boom
    reason = "the action is broken"
    throw reason
  end
end
"#,
    );
    let class = match app.interpreter.environment.borrow().get("LogController") {
        Some(Value::Class(class)) => class,
        other => return Err(format!("LogController is not a class: {other:?}")),
    };
    let instance = Value::Instance(Rc::new(RefCell::new(Instance::new(class.clone()))));
    let request = Value::Hash(Rc::new(RefCell::new(HashPairs::default())));
    let Err((err, context)) =
        super::call_class_method_traced(Some(&mut app.vm), &class, &instance, "boom", &request)
    else {
        return Err("the action raised nothing".to_string());
    };
    assert!(err.to_string().contains("the action is broken"), "{err}");
    let (stack, _env) = context.ok_or("no context captured")?;
    let top = stack.first().ok_or("no frame captured")?;
    assert!(top.starts_with("LogController#boom at "), "{stack:?}");
    assert!(top.ends_with(":5"), "{stack:?}");
    Ok(())
}
