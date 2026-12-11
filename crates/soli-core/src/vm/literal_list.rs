//! An array literal made only of literals, kept as one constant.

use std::cell::RefCell;
use std::rc::Rc;

use crate::interpreter::value::{compare_int_float, SoliStr, Value};

/// One element of a [`LiteralList`]: a literal, as the value it evaluates to.
#[derive(Debug, Clone, PartialEq)]
pub enum ListLiteral {
    Int(i64),
    Float(f64),
    String(SoliStr),
    Symbol(SoliStr),
    Bool(bool),
    Null,
}

impl ListLiteral {
    pub fn to_value(&self) -> Value {
        match self {
            ListLiteral::Int(n) => Value::Int(*n),
            ListLiteral::Float(f) => Value::Float(*f),
            ListLiteral::String(s) => Value::String(s.clone()),
            ListLiteral::Symbol(s) => Value::Symbol(s.clone()),
            ListLiteral::Bool(b) => Value::Bool(*b),
            ListLiteral::Null => Value::Null,
        }
    }
}

/// The elements of an all-literal array literal, in source order.
#[derive(Debug, Clone, PartialEq)]
pub struct LiteralList {
    pub items: Vec<ListLiteral>,
}

impl LiteralList {
    pub fn values(&self) -> impl Iterator<Item = Value> + '_ {
        self.items.iter().map(ListLiteral::to_value)
    }

    pub fn to_array(&self) -> Value {
        Value::Array(Rc::new(RefCell::new(self.values().collect())))
    }

    #[inline]
    pub fn contains_scalar(&self, needle: &Value) -> Option<bool> {
        let items = &self.items;
        Some(match needle {
            Value::String(n) => items
                .iter()
                .any(|item| matches!(item, ListLiteral::String(s) if s == n)),
            Value::Int(n) => items.iter().any(|item| match item {
                ListLiteral::Int(a) => a == n,
                ListLiteral::Float(a) => {
                    compare_int_float(*n, *a) == Some(std::cmp::Ordering::Equal)
                }
                _ => false,
            }),
            Value::Float(n) => items.iter().any(|item| match item {
                ListLiteral::Float(a) => a == n,
                ListLiteral::Int(a) => compare_int_float(*a, *n) == Some(std::cmp::Ordering::Equal),
                _ => false,
            }),
            Value::Symbol(n) => items
                .iter()
                .any(|item| matches!(item, ListLiteral::Symbol(s) if s == n)),
            Value::Bool(b) => items
                .iter()
                .any(|item| matches!(item, ListLiteral::Bool(a) if a == b)),
            Value::Null => items.iter().any(|item| matches!(item, ListLiteral::Null)),
            _ => return None,
        })
    }

    pub fn contains(&self, needle: &Value) -> bool {
        match self.contains_scalar(needle) {
            Some(found) => found,
            None => self.items.iter().any(|item| item.to_value() == *needle),
        }
    }
}
