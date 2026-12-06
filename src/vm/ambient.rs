//! A VM a builtin borrows to call back into Soli code: a validation
//! condition, a custom validator, a state machine hook run from outside a
//! VM. Pooled per thread, its globals copied once from the worker's (or,
//! outside a worker, from a fresh interpreter's): each call used to build a
//! VM and copy every global into it.
//!
//! The pool is emptied whenever the worker's globals are published again or
//! the views reset (`vm_template::empty_pool`), so a borrowed VM never sees
//! the globals of an app before its reload.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::{Compiler, Vm, VmClosure};
use crate::error::RuntimeError;
use crate::interpreter::value::{Class, Function, Instance, Value};

thread_local! {
    // Boxed on purpose: taking a VM out and putting it back moves a pointer,
    // not the whole `Vm` (the view VM pool learned it the hard way).
    #[allow(clippy::vec_box)]
    static POOL: RefCell<Vec<Box<Vm>>> = const { RefCell::new(Vec::new()) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// Run `f` on one of this thread's pooled VMs. Reentrant: a call made from
/// inside `f` that borrows again gets another VM.
pub(crate) fn with_vm<R>(f: impl FnOnce(&mut Vm) -> R) -> R {
    let generation = GENERATION.with(Cell::get);
    let mut vm = POOL
        .with(|pool| pool.borrow_mut().pop())
        .unwrap_or_else(new_vm);
    let result = f(&mut vm);
    vm.reset();
    if generation == GENERATION.with(Cell::get) {
        POOL.with(|pool| pool.borrow_mut().push(vm));
    }
    result
}

fn new_vm() -> Box<Vm> {
    let mut vm = Box::new(Vm::new());
    if let Some(worker_globals) = crate::template::vm_template::copy_worker_globals() {
        vm.globals = worker_globals.into();
    } else {
        let interp = crate::interpreter::Interpreter::new();
        for (name, value) in interp.environment.borrow().get_all_bindings() {
            vm.globals.insert(name, value);
        }
    }
    vm
}

/// Drop this thread's pooled VMs; one borrowed now is not put back.
pub(crate) fn reset_thread() {
    GENERATION.with(|generation| generation.set(generation.get() + 1));
    POOL.with(|pool| pool.borrow_mut().clear());
}

/// An instance method the interpreter defined (its class was loaded by it),
/// compiled for a pooled VM with `this` the receiver: `None` when it is to
/// run on the interpreter — outside a serve or job worker (a pooled VM there
/// knows only the builtins, not the script's classes), when it reads a local
/// of a scope it closed over (the VM would read it as a global), or when it
/// does not compile.
pub(crate) fn method_closure(func: &Function) -> Option<Rc<VmClosure>> {
    if !crate::template::vm_template::has_worker_globals()
        || super::vm_calls::reads_captured_local(func)
    {
        return None;
    }
    let cached = func.jit_cache.borrow().clone();
    let proto = match cached {
        Some(proto) => proto,
        None => {
            let proto =
                with_vm(|vm| Compiler::compile_method_standalone(func, vm.globals.keys().cloned()))
                    .ok()?;
            let proto = std::sync::Arc::new(proto);
            *func.jit_cache.borrow_mut() = Some(proto.clone());
            proto
        }
    };
    Some(Rc::new(VmClosure::new(proto, Vec::new())))
}

/// Call `method` on `receiver` with `args` on a pooled VM, as `defining`'s
/// method: a `super` in it goes past that class.
pub(crate) fn call_method(
    method: Rc<VmClosure>,
    defining: Rc<Class>,
    receiver: Rc<RefCell<Instance>>,
    args: Vec<Value>,
) -> Result<Value, RuntimeError> {
    let argc = args.len();
    with_vm(|vm| {
        vm.push(Value::Instance(receiver));
        for arg in args {
            vm.push(arg);
        }
        vm.run_to_completion(|vm| {
            vm.call_closure_in_class(method, argc, crate::span::Span::default(), Some(defining))
        })
    })
}
