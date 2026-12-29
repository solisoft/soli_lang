//! `Floats`: numbers side by side in memory, as a compiled library reads them.
//!
//! An array of Soli holds values of any type, so giving one to Zeus copies it.
//! A `Floats` is lent as it is. It is an instance whose hidden field holds the
//! numbers. This module is what the engine needs to know of it: how to read and
//! write one number, and how to show all of them. The class itself is in the
//! builtins.

use std::cell::RefCell;
use std::rc::Rc;

use super::value::{Instance, Value};

pub const CLASS: &str = "Floats";
pub const FIELD: &str = "__numbers";

pub type Numbers = Rc<RefCell<Vec<f64>>>;

/// The numbers of a `Floats`, or `None` for any other instance.
#[inline]
pub fn numbers(inst: &Instance) -> Option<Numbers> {
    if inst.class.name != CLASS {
        return None;
    }
    match inst.fields.get(FIELD) {
        Some(Value::Numbers(numbers)) => Some(numbers.clone()),
        _ => None,
    }
}

/// [`numbers`] of any value.
#[inline]
pub fn of(value: &Value) -> Option<Numbers> {
    match value {
        Value::Instance(inst) => numbers(&inst.borrow()),
        _ => None,
    }
}

/// A value as an item of a `Floats`: a Float, or an Int as one.
#[inline]
pub fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Float(x) => Some(*x),
        Value::Int(n) => Some(*n as f64),
        _ => None,
    }
}

/// The place of index `i`, which counts from the end when it is negative.
#[inline]
pub fn place(i: i64, length: usize) -> Option<usize> {
    let at = if i < 0 { i + length as i64 } else { i };
    usize::try_from(at).ok().filter(|at| *at < length)
}

/// The same numbers in an array of Soli.
pub fn to_array(numbers: &Numbers) -> Value {
    let items = numbers.borrow().iter().map(|x| Value::Float(*x)).collect();
    Value::Array(Rc::new(RefCell::new(items)))
}
