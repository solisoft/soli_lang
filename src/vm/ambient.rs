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

use super::upvalue::Upvalue;
use super::{Vm, VmClosure};
use crate::error::RuntimeError;
use crate::interpreter::executor::MAX_CALL_DEPTH;
use crate::interpreter::value::{Class, Instance, Value};

thread_local! {
    // Boxed on purpose: taking a VM out and putting it back moves a pointer,
    // not the whole `Vm` (the view VM pool learned it the hard way).
    #[allow(clippy::vec_box)]
    static POOL: RefCell<Vec<Box<Vm>>> = const { RefCell::new(Vec::new()) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// What a VM leaves to the code it called outside itself: its stack, and the
/// cells of the closures that still read their variables there.
struct Suspended {
    stack: Vec<Value>,
    open: Vec<(usize, Rc<RefCell<Upvalue>>)>,
    /// Whether a nested VM runs now, and the cells hold their values.
    lent: bool,
}

crate::request_local! {
    /// The VMs waiting for the code they called, innermost last. Only those
    /// with a closure over a live local are here.
    static SUSPENDED: RefCell<Vec<Suspended>> = const { RefCell::new(Vec::new()) };
    /// The frames open on every VM of this request when the innermost one
    /// last called out: what a nested VM's own calls add to.
    static FRAMES: Cell<usize> = const { Cell::new(0) };
}

/// The VM's stack is in [`SUSPENDED`] while this lives.
struct Suspension<'vm>(&'vm mut Vm);

impl Drop for Suspension<'_> {
    fn drop(&mut self) {
        if let Some(back) = SUSPENDED.with(|s| s.borrow_mut().pop()) {
            self.0.stack = back.stack;
            self.0.open_upvalues = back.open;
        }
    }
}

impl Vm {
    /// Run `run`, code outside this VM (a native, a view) that may run Soli
    /// code on another one: a closure over a local of this VM's then reads
    /// and writes that local, not the slot of the same number on the other
    /// VM's stack. `run` must take its arguments with it: this VM's stack is
    /// not here meanwhile.
    #[inline]
    pub(crate) fn call_out<R>(&mut self, run: impl FnOnce() -> R) -> R {
        note_frames(self);
        if self.open_upvalue_top == 0 {
            return run();
        }
        self.call_out_suspended(run)
    }

    fn call_out_suspended<R>(&mut self, run: impl FnOnce() -> R) -> R {
        let suspended = Suspended {
            stack: std::mem::take(&mut self.stack),
            open: std::mem::take(&mut self.open_upvalues),
            lent: false,
        };
        SUSPENDED.with(|s| s.borrow_mut().push(suspended));
        let _back = Suspension(self);
        run()
    }
}

/// Note how many frames are open, for the VMs run inside the call `vm` makes.
#[inline]
pub(crate) fn note_frames(vm: &Vm) {
    let outside = MAX_CALL_DEPTH.saturating_sub(vm.frame_limit);
    FRAMES.with(|f| f.set(outside + vm.frames.len()));
}

/// A VM runs inside another's call while this lives.
pub(crate) struct Nested {
    frames: usize,
    lent: bool,
}

/// The frames a view keeps for itself however deep the code rendering it is:
/// how deep views nest has a limit of its own (`MAX_INCLUDE_DEPTH`).
const VIEW_FRAMES: usize = MAX_CALL_DEPTH / 4;

/// `vm` is about to run Soli code for the VM that called out, if one did. Its
/// frames count with the caller's towards [`MAX_CALL_DEPTH`]: each VM counted
/// from zero, so a validator that validated its own record recursed until the
/// native stack overflowed, which no `catch` sees.
pub(crate) fn nest(vm: &mut Vm) -> Nested {
    nest_with(vm, 0)
}

/// [`nest`] for a view's VM.
pub(crate) fn nest_view(vm: &mut Vm) -> Nested {
    nest_with(vm, VIEW_FRAMES)
}

fn nest_with(vm: &mut Vm, at_least: usize) -> Nested {
    let frames = FRAMES.with(Cell::get);
    vm.frame_limit = MAX_CALL_DEPTH.saturating_sub(frames).max(at_least);
    let lent = SUSPENDED.with(|s| {
        let mut suspended = s.borrow_mut();
        let Some(caller) = suspended.last_mut().filter(|caller| !caller.lent) else {
            return false;
        };
        caller.lent = true;
        for (slot, cell) in &caller.open {
            if let Ok(mut cell) = cell.try_borrow_mut() {
                let value = caller.stack.get(*slot).cloned().unwrap_or(Value::Null);
                *cell = Upvalue::Closed(value);
            }
        }
        true
    });
    Nested { frames, lent }
}

impl Drop for Nested {
    fn drop(&mut self) {
        FRAMES.with(|f| f.set(self.frames));
        if !self.lent {
            return;
        }
        SUSPENDED.with(|s| {
            let mut suspended = s.borrow_mut();
            let Some(caller) = suspended.last_mut() else {
                return;
            };
            caller.lent = false;
            for (slot, cell) in &caller.open {
                let Ok(mut cell) = cell.try_borrow_mut() else {
                    continue;
                };
                let lent = std::mem::replace(&mut *cell, Upvalue::Open(*slot));
                if let (Upvalue::Closed(value), Some(local)) = (lent, caller.stack.get_mut(*slot)) {
                    *local = value;
                }
            }
        });
    }
}

/// Run `f` on one of this thread's pooled VMs. Reentrant: a call made from
/// inside `f` that borrows again gets another VM.
pub(crate) fn with_vm<R>(f: impl FnOnce(&mut Vm) -> R) -> R {
    let generation = GENERATION.with(Cell::get);
    let mut vm = POOL
        .with(|pool| pool.borrow_mut().pop())
        .unwrap_or_else(new_vm);
    let nested = nest(&mut vm);
    let result = f(&mut vm);
    vm.reset();
    drop(nested);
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

/// Call `method` on `receiver` with `args` on a pooled VM, as `defining`'s
/// method: a `super` in it goes past that class.
pub(crate) fn call_method(
    method: Rc<VmClosure>,
    defining: Rc<Class>,
    receiver: Rc<RefCell<Instance>>,
    args: Vec<Value>,
) -> Result<Value, RuntimeError> {
    with_vm(|vm| vm.call_vm_method(method, defining, receiver, args))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::value::NativeFunction;
    use crate::vm::compiler::Compiler;

    /// The pooled VM gets the native too, as it has the app's globals.
    fn define_elsewhere(vm: &mut Vm) {
        let elsewhere = NativeFunction::new("elsewhere", None, |args| {
            let Some(Value::Array(held)) = args.first() else {
                return Err("elsewhere() takes an array".to_string());
            };
            let Some(block) = held.borrow().first().cloned() else {
                return Err("elsewhere() takes a closure".to_string());
            };
            with_vm(|vm| {
                define_elsewhere(vm);
                vm.call_value_direct(block, &args[1..], Default::default())
            })
            .map_err(|e| e.to_string())
        });
        vm.globals
            .insert("elsewhere".to_string(), Value::NativeFunction(elsewhere));
    }

    /// `source` on a VM with a native `elsewhere(box, args…)` that calls the
    /// closure in `box` (an array, so nothing snapshots it) on a pooled VM.
    fn run(source: &str) -> Result<Value, String> {
        let tokens = crate::lexer::Scanner::new(source)
            .scan_tokens()
            .map_err(|e| e.to_string())?;
        let program = crate::parser::Parser::new(tokens)
            .parse()
            .map_err(|e| e.to_string())?;
        let module = Compiler::compile(&program).map_err(|e| e.to_string())?;
        let mut vm = Vm::new();
        define_elsewhere(&mut vm);
        vm.execute(&module.main).map_err(|e| e.to_string())?;
        vm.globals
            .get("result")
            .cloned()
            .ok_or_else(|| "no result".to_string())
    }

    #[test]
    fn a_closure_run_on_another_vm_keeps_its_own_locals() -> Result<(), String> {
        let result = run(r##"
            def caller
              nested = fn(held) {
                own = "own"
                other = "other"
                elsewhere(held, "admin")
                "#{own} #{other}"
              }
              a = 1
              seen = nil
              b = 2
              held = [fn(v) { seen = v; b = b + 40; own = "x"; own }]
              said = elsewhere([fn(v) { nested(held) }], 0)
              "#{said} #{seen} #{a} #{b}"
            end
            result = caller()
            "##)?;
        assert_eq!(result.to_string(), "own other admin 1 42");
        Ok(())
    }

    /// A list handed to a native is not copied: 3.8.1 closed the closures in
    /// it over copies of their variables, so what they wrote was lost, and
    /// every native call walked its whole argument to find them.
    #[test]
    fn a_closure_in_a_list_writes_the_variable_it_captured() -> Result<(), String> {
        let result = run(r##"
            def caller
              total = 1
              add = fn(v) { total = total + v }
              elsewhere([add], 41)
              total
            end
            result = caller()
            "##)?;
        assert_eq!(result.to_string(), "42");
        Ok(())
    }

    /// On a worker's stack: the 2 MiB libtest gives a test, which no Soli code
    /// runs on, ends before the frame limit in a debug build on Windows.
    #[test]
    fn recursion_through_other_vms_is_an_error() -> Result<(), String> {
        std::thread::Builder::new()
            .stack_size(crate::serve::server_constants::worker_stack_bytes())
            .spawn(recurse_through_other_vms)
            .map_err(|e| e.to_string())?
            .join()
            .map_err(|_| "the thread panicked".to_string())?
    }

    fn recurse_through_other_vms() -> Result<(), String> {
        let result = run(r##"
            result = nil
            try
              held = [fn(held) { elsewhere(held, held) }]
              elsewhere(held, held)
            catch e
              result = e.to_s
            end
            "##)?;
        assert!(
            result.to_string().contains("call stack too deep"),
            "{result}"
        );
        // Every frame is given back.
        assert_eq!(
            run("result = elsewhere([fn(v) { v }], 3)")?.to_string(),
            "3"
        );
        Ok(())
    }
}
