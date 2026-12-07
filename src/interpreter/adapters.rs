//! Ports and adapters: `adapt`, `adapter`, `with_adapter` (#1300).
//!
//! A port is an interface of a bounded context (`Billing::PaymentGateway`).
//! `config/adapters.sl` binds each port to the block that builds its adapter:
//!
//! ```soli
//! adapt(Billing::PaymentGateway) { Billing::StripeGateway.new(getenv("STRIPE_SECRET_KEY")) }
//! ```
//!
//! and `config/adapters/<APP_ENV>.sl` (after `config/adapters/edge.sl` on a
//! Worker) binds some of them again for that environment. The application
//! asks for the adapter with `adapter(Billing::PaymentGateway)`: the block
//! runs the first time, in this worker, and its result — which must
//! implement the port — is kept for the worker's later calls.
//!
//! `with_adapter(Port, fake) do … end` hands `fake` out instead for the
//! block's duration. Only `soli test` has it: production code never swaps
//! an adapter by hand.
//!
//! The engines run the blocks themselves (`adapter` may have to build, and
//! `with_adapter` runs a block): the tree-walker intercepts the calls by
//! name, the VM through `NativeSpecial`. This module holds the registry and
//! the rules.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::interpreter::value::{Class, Value};

thread_local! {
    /// Port (full name) → the block that builds its adapter.
    static FACTORIES: RefCell<HashMap<String, Value>> = RefCell::new(HashMap::new());
    /// Port → the adapter its block built, in this worker.
    static INSTANCES: RefCell<HashMap<String, Value>> = RefCell::new(HashMap::new());
    /// `with_adapter` stand-ins, innermost last.
    static OVERRIDES: RefCell<Vec<(String, Value)>> = const { RefCell::new(Vec::new()) };
}

/// Forget every binding and adapter — before `config/adapters*.sl` are
/// loaded again (a hot reload): a block edited there builds anew.
pub fn clear() {
    FACTORIES.with(|f| f.borrow_mut().clear());
    INSTANCES.with(|i| i.borrow_mut().clear());
}

/// The interface `value` names, for `function`'s error messages.
fn port_of(value: Option<&Value>, function: &str) -> Result<Rc<Class>, String> {
    match value {
        Some(Value::Class(class)) if class.is_interface.get() => Ok(class.clone()),
        Some(Value::Class(class)) => Err(format!(
            "{function}: {} is a class, not an interface — a port is an interface \
             (`interface PaymentGateway … end` in its module)",
            class.name
        )),
        Some(Value::String(name)) => Err(format!(
            "{function}: name the interface itself, not the string \"{name}\""
        )),
        _ => Err(format!(
            "{function} takes an interface: {function}(Billing::PaymentGateway)"
        )),
    }
}

fn is_block(value: &Value) -> bool {
    matches!(
        value,
        Value::Function(_) | Value::NativeFunction(_) | Value::VmClosure(_)
    )
}

/// `adapt(Port) { … }`: the block that builds `Port`'s adapter, replacing
/// one bound before (an environment's file after `config/adapters.sl`).
pub fn adapt(args: &[Value]) -> Result<Value, String> {
    let usage = "adapt(Port) { … } — the block builds the adapter: \
                 adapt(Billing::PaymentGateway) { Billing::StripeGateway.new(…) }";
    let port = port_of(args.first(), "adapt")?;
    let block = match args.get(1) {
        Some(block) if is_block(block) && args.len() == 2 => block.clone(),
        _ => return Err(usage.to_string()),
    };
    FACTORIES.with(|f| f.borrow_mut().insert(port.name.clone(), block));
    INSTANCES.with(|i| i.borrow_mut().remove(&port.name));
    Ok(Value::Null)
}

/// What `adapter(Port)` finds.
pub enum Lookup {
    /// The adapter: a `with_adapter` stand-in, or the one already built.
    Ready(Value),
    /// The block to run; hand its result to [`settle`].
    Build { port: String, block: Value },
}

/// `adapter(Port)`: the adapter, or the block that builds it.
pub fn lookup(args: &[Value]) -> Result<Lookup, String> {
    if args.len() != 1 {
        return Err("adapter takes one interface: adapter(Billing::PaymentGateway)".to_string());
    }
    let port = port_of(args.first(), "adapter")?;
    let name = port.name.as_str();
    let stand_in = OVERRIDES.with(|o| {
        o.borrow()
            .iter()
            .rev()
            .find(|(p, _)| p == name)
            .map(|(_, v)| v.clone())
    });
    if let Some(value) = stand_in {
        return Ok(Lookup::Ready(value));
    }
    if let Some(value) = INSTANCES.with(|i| i.borrow().get(name).cloned()) {
        return Ok(Lookup::Ready(value));
    }
    match FACTORIES.with(|f| f.borrow().get(name).cloned()) {
        Some(block) => Ok(Lookup::Build {
            port: name.to_string(),
            block,
        }),
        None => Err(format!(
            "no adapter for {name}: bind one in config/adapters.sl — adapt({name}) {{ … }}{}",
            env_hint()
        )),
    }
}

/// ` (or config/adapters/test.sl)` when an environment is set.
fn env_hint() -> String {
    match crate::platform::env::var("APP_ENV") {
        Ok(env) if !env.is_empty() => format!(", or config/adapters/{env}.sl for {env}"),
        _ => String::new(),
    }
}

/// Whether `value` is an instance of a class implementing `port`.
fn implements(value: &Value, port: &str) -> bool {
    match value {
        Value::Instance(inst) => inst.borrow().class.implements(port),
        _ => false,
    }
}

fn describe(value: &Value) -> String {
    match value {
        Value::Instance(inst) => format!("a {}", inst.borrow().class.name),
        other => format!("{} ({})", other, other.type_name()),
    }
}

/// The adapter `port`'s block built: kept for this worker once it is
/// checked to implement the port.
pub fn settle(port: &str, value: Value) -> Result<Value, String> {
    if !implements(&value, port) {
        return Err(format!(
            "adapter({port}): the block bound by adapt({port}) gave {}, which does not \
             implement {port} — declare it `implements {port}`",
            describe(&value)
        ));
    }
    INSTANCES.with(|i| i.borrow_mut().insert(port.to_string(), value.clone()));
    Ok(value)
}

/// A `with_adapter` stand-in, taken back when dropped — on every path out
/// of the block, an error included.
pub struct StandIn;

impl Drop for StandIn {
    fn drop(&mut self) {
        OVERRIDES.with(|o| {
            o.borrow_mut().pop();
        });
    }
}

/// `with_adapter(Port, fake)` (the block apart): `fake` stands in for
/// `Port`'s adapter until the returned guard drops. Only in `soli test`.
pub fn stand_in(args: &[Value]) -> Result<StandIn, String> {
    if !crate::interpreter::builtins::test_server::is_test_runner_process() {
        return Err(
            "with_adapter is for specs: an application binds its adapters in \
             config/adapters.sl, per environment in config/adapters/<APP_ENV>.sl"
                .to_string(),
        );
    }
    if args.len() != 2 {
        return Err(
            "with_adapter(Port, adapter) do … end: with_adapter(Billing::PaymentGateway, \
             Billing::FakeGateway.new) do … end"
                .to_string(),
        );
    }
    let port = port_of(args.first(), "with_adapter")?;
    let fake = args[1].clone();
    if !implements(&fake, &port.name) {
        return Err(format!(
            "with_adapter({}): {} does not implement {}",
            port.name,
            describe(&fake),
            port.name
        ));
    }
    OVERRIDES.with(|o| o.borrow_mut().push((port.name.clone(), fake)));
    Ok(StandIn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interface(name: &str) -> Value {
        let class = Class {
            name: name.to_string(),
            ..Default::default()
        };
        class.is_interface.set(true);
        Value::Class(Rc::new(class))
    }

    fn implementer(port: &str) -> Value {
        let class = Class {
            name: "Fake".to_string(),
            ..Default::default()
        };
        class.interfaces.borrow_mut().push(port.to_string());
        Value::Instance(Rc::new(RefCell::new(
            crate::interpreter::value::Instance::new(Rc::new(class)),
        )))
    }

    #[test]
    fn a_port_without_a_binding_names_the_file_to_bind_it_in() {
        clear();
        let Err(message) = lookup(&[interface("Billing::Unbound")]) else {
            panic!("an unbound port has no adapter");
        };
        assert!(
            message.contains("no adapter for Billing::Unbound"),
            "{message}"
        );
        assert!(message.contains("config/adapters.sl"), "{message}");
    }

    #[test]
    fn a_class_or_a_string_is_not_a_port() {
        let class = Value::Class(Rc::new(Class {
            name: "Billing::StripeGateway".to_string(),
            ..Default::default()
        }));
        let Err(message) = lookup(&[class]) else {
            panic!("a class is not a port");
        };
        assert!(
            message.contains("is a class, not an interface"),
            "{message}"
        );
        let Err(message) = lookup(&[Value::String("Billing::PaymentGateway".into())]) else {
            panic!("a string is not a port");
        };
        assert!(message.contains("name the interface itself"), "{message}");
    }

    #[test]
    fn a_built_adapter_must_implement_its_port_and_is_kept() -> Result<(), String> {
        clear();
        let port = "Billing::Kept";
        let Err(message) = settle(port, Value::Int(3)) else {
            return Err("an Int implements no port".to_string());
        };
        assert!(
            message.contains("does not implement Billing::Kept"),
            "{message}"
        );
        settle(port, implementer(port))?;
        assert!(matches!(lookup(&[interface(port)]), Ok(Lookup::Ready(_))));
        Ok(())
    }
}
