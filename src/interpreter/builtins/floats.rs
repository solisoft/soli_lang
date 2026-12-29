//! `Floats`: an array of numbers that a compiled library reads and writes in
//! place, where a Soli array is copied in and out of each call.
//!
//! ```soli
//! samples = Floats.new(5_000_000)
//! Signal.filter(samples)        # a Zeus function that takes a `Float[]`
//! samples[0]
//! ```
//!
//! How the engine reads one is in [`soli_core::interpreter::floats`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::interpreter::environment::Environment;
use crate::interpreter::floats::{self, Numbers};
use crate::interpreter::value::{Class, Instance, NativeFunction, Value};

type Methods = HashMap<String, Rc<NativeFunction>>;

thread_local! {
    static FLOATS: Rc<Class> = Rc::new(class());
}

pub fn register_floats_class(env: &mut Environment) {
    env.define(
        floats::CLASS.to_string(),
        Value::Class(FLOATS.with(Rc::clone)),
    );
}

fn class() -> Class {
    let mut statics = Methods::new();
    add(&mut statics, "Floats.new", 1, |args| {
        let length = match args {
            [Value::Int(n)] => usize::try_from(*n).ok(),
            _ => None,
        };
        let length = length.ok_or("Floats.new() expects how many numbers, from 0 on")?;
        let mut numbers = room(length)?;
        numbers.resize(length, 0.0);
        Ok(floats_of(numbers))
    });
    add(&mut statics, "Floats.from_array", 1, |args| {
        let Some(Value::Array(items)) = args.first() else {
            return Err("Floats.from_array() expects an array of numbers".to_string());
        };
        let items = items.borrow();
        let mut numbers = room(items.len())?;
        for (i, item) in items.iter().enumerate() {
            numbers.push(floats::number(item).ok_or_else(|| {
                let got = item.type_name();
                format!("Floats.from_array() expects numbers, and item {i} is a {got}")
            })?);
        }
        Ok(floats_of(numbers))
    });

    let mut methods = Methods::new();
    add(&mut methods, "Floats.length", 0, |args| {
        Ok(Value::Int(receiver(args)?.borrow().len() as i64))
    });
    add(&mut methods, "Floats.to_array", 0, |args| {
        Ok(floats::to_array(&receiver(args)?))
    });
    add(&mut methods, "Floats.fill", 1, |args| {
        let x = args.get(1).and_then(floats::number);
        let x = x.ok_or("Floats.fill() expects a number")?;
        receiver(args)?.borrow_mut().fill(x);
        Ok(args[0].clone())
    });

    Class {
        name: floats::CLASS.to_string(),
        native_static_methods: statics,
        native_methods: methods,
        const_fields: RefCell::new(HashSet::from([floats::FIELD.to_string()])),
        ..Default::default()
    }
}

fn add(
    methods: &mut Methods,
    name: &'static str,
    arity: usize,
    call: impl Fn(&[Value]) -> Result<Value, String> + 'static,
) {
    let short = name.rsplit('.').next().unwrap_or(name);
    let native = NativeFunction::new(name, Some(arity), call);
    methods.insert(short.to_string(), Rc::new(native));
}

fn receiver(args: &[Value]) -> Result<Numbers, String> {
    args.first()
        .and_then(floats::of)
        .ok_or_else(|| "this is not a Floats".to_string())
}

fn floats_of(numbers: Vec<f64>) -> Value {
    let mut inst = Instance::new(FLOATS.with(Rc::clone));
    let numbers = Rc::new(RefCell::new(numbers));
    inst.set(floats::FIELD, Value::Numbers(numbers));
    Value::Instance(Rc::new(RefCell::new(inst)))
}

/// An empty list with room for `length` numbers, or an error where the machine
/// has not that much memory: a failed allocation would stop the process.
fn room(length: usize) -> Result<Vec<f64>, String> {
    let mut numbers: Vec<f64> = Vec::new();
    numbers
        .try_reserve_exact(length)
        .map_err(|_| format!("there is no memory for {length} numbers"))?;
    prefer_huge_pages(numbers.spare_capacity_mut());
    Ok(numbers)
}

/// New memory comes from the system one page at a time, on the first write to
/// each. For five million numbers in pages of 4 KB, that takes four times as
/// long as copying them.
pub(super) fn prefer_huge_pages<T>(memory: &mut [std::mem::MaybeUninit<T>]) {
    #[cfg(target_os = "linux")]
    {
        const HUGE: usize = 2 << 20;
        let start = (memory.as_ptr() as usize).next_multiple_of(HUGE);
        let end = memory.as_ptr_range().end as usize / HUGE * HUGE;
        if end > start {
            // SAFETY: whole pages inside a buffer this function was lent, and
            // the advice leaves their contents alone.
            // ignored: it is a wish, and the memory is as good without it.
            let _ = unsafe {
                libc::madvise(start as *mut libc::c_void, end - start, libc::MADV_HUGEPAGE)
            };
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = memory;
}
