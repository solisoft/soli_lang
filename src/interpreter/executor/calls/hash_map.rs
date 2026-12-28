//! What `hash.map` answers, for each of its drivers: the in-VM loop, the
//! native one, and the one a `Value::Function` callback goes through.
//!
//! The first result that is not nil decides. A `[key, value]` pair: a hash of
//! the pairs, which leaves out the elements that gave anything else (nil from
//! a `next`). Any other value: the array of all the results.

use crate::interpreter::value::{HashKey, HashPairs, Value};
use crate::vm::chunk::FunctionProto;
use crate::vm::opcode::{Op, FORWARD_BRANCH_OPS};

pub(crate) const UNHASHABLE_KEY: &str = "hash key must be hashable";

/// The results so far. Both collections empty: `nils` results and nothing
/// that decides yet.
pub(crate) struct MapResults<'a> {
    pub pairs: &'a mut HashPairs,
    pub values: &'a mut Vec<Value>,
    pub nils: &'a mut i64,
}

impl MapResults<'_> {
    /// Fold one callback result in; the message of the error that fails the
    /// method, if any.
    #[inline]
    pub(crate) fn push(&mut self, result: Value) -> Option<&'static str> {
        if !self.values.is_empty() {
            self.values.push(result);
            return None;
        }
        if let Value::Array(pair) = &result {
            let pair = pair.borrow();
            if pair.len() == 2 {
                let Some(key) = pair[0].to_hash_key() else {
                    return Some(UNHASHABLE_KEY);
                };
                self.pairs.insert(key, pair[1].clone());
                return None;
            }
        }
        self.push_other(result)
    }

    /// A pair still in two pieces: inserted with no array built for it.
    #[inline]
    pub(crate) fn push_pair(&mut self, key: Value, value: Value) -> Option<&'static str> {
        if !self.values.is_empty() {
            self.values
                .push(Value::Array(std::rc::Rc::new(std::cell::RefCell::new(
                    vec![key, value],
                ))));
            return None;
        }
        let Some(key) = HashKey::from_value_owned(key) else {
            return Some(UNHASHABLE_KEY);
        };
        self.pairs.insert(key, value);
        None
    }

    /// Not a pair, and no array so far.
    fn push_other(&mut self, result: Value) -> Option<&'static str> {
        if !self.pairs.is_empty() {
            return None;
        }
        if matches!(result, Value::Null) {
            *self.nils += 1;
            return None;
        }
        let nils = usize::try_from(*self.nils).unwrap_or(0);
        self.values.resize(nils, Value::Null);
        self.values.push(result);
        None
    }

    /// The method's answer. With nothing to decide (an empty hash, only
    /// nils), `{}` unless `callback` can give no pair at all: then an array,
    /// so that `{}.map { |k, v| "#{k}=#{v}" }.join("&")` is `""`.
    pub(crate) fn finish(self, callback: Option<&FunctionProto>) -> Value {
        let undecided = self.values.is_empty() && self.pairs.is_empty();
        if undecided && callback.is_some_and(never_gives_a_pair) {
            let nils = usize::try_from(*self.nils).unwrap_or(0);
            self.values.resize(nils, Value::Null);
        } else if self.values.is_empty() {
            let pairs = std::mem::take(self.pairs);
            return Value::Hash(std::rc::Rc::new(std::cell::RefCell::new(pairs)));
        }
        let values = std::mem::take(self.values);
        Value::Array(std::rc::Rc::new(std::cell::RefCell::new(values)))
    }
}

/// Whether what `proto` returns is certainly not a two-element array: straight
/// code whose every return follows an op that makes something else.
fn never_gives_a_pair(proto: &FunctionProto) -> bool {
    let mut makes_no_pair = false;
    let mut returns = false;
    for op in &proto.chunk.code {
        match op {
            Op::Return if !makes_no_pair => return false,
            Op::Return => returns = true,
            Op::BuildString(_)
            | Op::Hash(_)
            | Op::HashWithKeys(..)
            | Op::JsonStringify
            | Op::Not
            | Op::Null
            | Op::True
            | Op::False
            | Op::Symbol(_)
            | Op::Constant(_) => makes_no_pair = true,
            Op::Array(n) => makes_no_pair = *n != 2,
            // Where a branch lands, the op before is not the only way in.
            Op::Loop(_) | Op::LeaveExpression(..) => return false,
            op if branches(op) => return false,
            _ => makes_no_pair = false,
        }
    }
    returns
}

fn branches(op: &Op) -> bool {
    let kind = std::mem::discriminant(op);
    FORWARD_BRANCH_OPS
        .iter()
        .any(|branch| std::mem::discriminant(branch) == kind)
}
