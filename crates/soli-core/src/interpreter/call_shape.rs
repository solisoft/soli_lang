//! What a native accepts beyond its first arguments: how many, and which
//! options. A native of variable arity used to drop an argument too many and
//! an option it does not read, so `HTTP.get(url, {"tiemout": 5})` ran with the
//! default timeout and `jwt_sign(claims, key, {"expires": 60})` signed a token
//! that never expires.

use std::rc::Rc;

use super::value::{HashKey, HashPairs, NativeFunction, Value};
use crate::error::suggest::best_match;

/// The types an option takes. `nil` is always accepted: it is the option left
/// out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Any,
    Int,
    Number,
    Str,
    Bool,
    Array,
    Hash,
}

impl Kind {
    fn parse(name: &str) -> Self {
        match name {
            "Int" => Kind::Int,
            "Number" => Kind::Number,
            "String" => Kind::Str,
            "Bool" => Kind::Bool,
            "Array" => Kind::Array,
            "Hash" => Kind::Hash,
            _ => Kind::Any,
        }
    }

    fn accepts(self, value: &Value) -> bool {
        match self {
            Kind::Any => true,
            Kind::Int => matches!(value, Value::Int(_)),
            Kind::Number => matches!(value, Value::Int(_) | Value::Float(_)),
            Kind::Str => matches!(value, Value::String(_)),
            Kind::Bool => matches!(value, Value::Bool(_)),
            Kind::Array => matches!(value, Value::Array(_)),
            Kind::Hash => matches!(value, Value::Hash(_)),
        }
    }
}

#[derive(Clone, Debug)]
struct OptionSpec {
    name: &'static str,
    kinds: Vec<Kind>,
    /// The types as written, for the error.
    types: &'static str,
}

/// The options of a native: their names, and the types each takes.
#[derive(Clone, Debug)]
pub struct Options {
    specs: Vec<OptionSpec>,
}

impl Options {
    /// `"timeout:Number headers:Hash to"`: a name, then its types separated by
    /// `|`; a name alone takes any value.
    pub fn parse(spec: &'static str) -> Self {
        let specs = spec
            .split_whitespace()
            .map(|word| {
                let (name, types) = word.split_once(':').unwrap_or((word, ""));
                OptionSpec {
                    name,
                    kinds: types.split('|').map(Kind::parse).collect(),
                    types,
                }
            })
            .collect();
        Self { specs }
    }

    /// Refuse a key that is not an option of `func`, or a value of a type the
    /// option does not take.
    pub fn check(&self, func: &str, given: &HashPairs) -> Result<(), String> {
        for (key, value) in given.iter() {
            let HashKey::String(name) = key else {
                return Err(format!(
                    "{func}() option names are strings, not the symbol or value {}",
                    key.json_key()
                ));
            };
            let Some(spec) = self.specs.iter().find(|spec| spec.name == name.as_ref()) else {
                return Err(self.unknown(func, name));
            };
            if !matches!(value, Value::Null) && !spec.kinds.iter().any(|k| k.accepts(value)) {
                return Err(format!(
                    "{func}() option \"{name}\" expects {}, got {}",
                    spec.types.replace('|', " or "),
                    value.type_name()
                ));
            }
        }
        Ok(())
    }

    fn unknown(&self, func: &str, name: &str) -> String {
        let names: Vec<&str> = self.specs.iter().map(|spec| spec.name).collect();
        let hint = best_match(name, &names)
            .map(|near| format!(", did you mean \"{near}\"?"))
            .unwrap_or_default();
        format!(
            "{func}() has no option \"{name}\"{hint} (options: {})",
            names.join(", ")
        )
    }

    /// [`Options::check`] on an argument: a hash, `nil`, or nothing.
    pub fn check_arg(&self, func: &str, arg: Option<&Value>) -> Result<(), String> {
        match arg {
            None | Some(Value::Null) => Ok(()),
            Some(Value::Hash(given)) => self.check(func, &given.borrow()),
            Some(other) => Err(format!(
                "{func}() expects its options as a hash, got {}",
                other.type_name()
            )),
        }
    }
}

/// What a native accepts: at most `max` arguments, and options at some of
/// them.
#[derive(Clone, Debug)]
pub struct CallShape {
    max: usize,
    /// Leading arguments the caller did not write: the instance or the class a
    /// method is called on.
    receivers: usize,
    options: Vec<(usize, Options)>,
    /// As `options`, checked when the argument is a hash.
    forms: Vec<(usize, Options)>,
}

impl CallShape {
    pub fn up_to(max: usize) -> Self {
        Self {
            max,
            receivers: 0,
            options: Vec::new(),
            forms: Vec::new(),
        }
    }

    /// The first argument is what the method is called on; `max` and the
    /// indexes of the options do not count it.
    pub fn of_a_method(mut self) -> Self {
        self.receivers = 1;
        self
    }

    /// The argument at `index` is an options hash (see [`Options::parse`]).
    pub fn options(mut self, index: usize, spec: &'static str) -> Self {
        self.options.push((index, Options::parse(spec)));
        self
    }

    /// The same, where a value that is no hash is another form of the call
    /// (`create_index(…, true)`).
    pub fn hash_options(mut self, index: usize, spec: &'static str) -> Self {
        self.forms.push((index, Options::parse(spec)));
        self
    }

    pub fn check(&self, func: &str, args: &[Value]) -> Result<(), String> {
        let args = args.get(self.receivers..).unwrap_or_default();
        if args.len() > self.max {
            return Err(format!(
                "{func}() takes at most {} argument{}, got {}",
                self.max,
                if self.max == 1 { "" } else { "s" },
                args.len()
            ));
        }
        for (index, options) in &self.options {
            options.check_arg(func, args.get(*index))?;
        }
        for (index, options) in &self.forms {
            if let Some(Value::Hash(given)) = args.get(*index) {
                options.check(func, &given.borrow())?;
            }
        }
        Ok(())
    }
}

impl NativeFunction {
    /// A native of variable arity that refuses what `shape` does not name.
    pub fn checked<F>(name: impl Into<String>, shape: CallShape, func: F) -> Self
    where
        F: Fn(&[Value]) -> Result<Value, String> + 'static,
    {
        Self::checked_with_auto(name, shape, false, func)
    }

    /// As [`Self::checked`], called by a bare read: every argument is optional.
    pub fn checked_auto_invocable<F>(name: impl Into<String>, shape: CallShape, func: F) -> Self
    where
        F: Fn(&[Value]) -> Result<Value, String> + 'static,
    {
        Self::checked_with_auto(name, shape, true, func)
    }

    fn checked_with_auto<F>(name: impl Into<String>, shape: CallShape, auto: bool, func: F) -> Self
    where
        F: Fn(&[Value]) -> Result<Value, String> + 'static,
    {
        let name = name.into();
        let shown: Rc<str> = name.as_str().into();
        Self::new_with_auto(name, None, auto, move |args: &[Value]| {
            shape.check(&shown, args)?;
            func(args)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn hash(pairs: &[(&str, Value)]) -> Value {
        let mut out = HashPairs::default();
        for (name, value) in pairs {
            out.insert(HashKey::String((*name).into()), value.clone());
        }
        Value::Hash(Rc::new(RefCell::new(out)))
    }

    fn shape() -> CallShape {
        CallShape::up_to(2).options(1, "timeout:Number headers:Hash tag:String|Array to")
    }

    fn error(args: &[Value]) -> String {
        shape().check("f", args).err().unwrap_or_default()
    }

    #[test]
    fn what_the_shape_names_is_accepted() {
        let url = Value::Int(1);
        assert_eq!(error(&[]), "");
        assert_eq!(error(&[url.clone(), Value::Null]), "");
        let options = hash(&[
            ("timeout", Value::Float(1.5)),
            ("headers", Value::Null),
            ("tag", Value::String("x".into())),
            ("to", Value::Bool(true)),
        ]);
        assert_eq!(error(&[url, options]), "");
    }

    #[test]
    fn a_method_does_not_count_its_receiver() {
        let one = Value::Int(1);
        let shape = CallShape::up_to(1).of_a_method();
        assert_eq!(shape.check("m", &[one.clone(), one.clone()]), Ok(()));
        assert_eq!(shape.check("m", &[]), Ok(()));
        assert_eq!(
            shape.check("m", &[one.clone(), one.clone(), one]),
            Err("m() takes at most 1 argument, got 2".to_string())
        );
    }

    #[test]
    fn the_rest_is_refused_by_name() {
        let one = Value::Int(1);
        assert_eq!(
            error(&[one.clone(), Value::Null, one.clone()]),
            "f() takes at most 2 arguments, got 3"
        );
        assert_eq!(
            error(&[one.clone(), one.clone()]),
            "f() expects its options as a hash, got int"
        );
        assert_eq!(
            error(&[one.clone(), hash(&[("tiemout", one.clone())])]),
            "f() has no option \"tiemout\", did you mean \"timeout\"? \
             (options: timeout, headers, tag, to)"
        );
        assert_eq!(
            error(&[one.clone(), hash(&[("tag", one.clone())])]),
            "f() option \"tag\" expects String or Array, got int"
        );
        let mut pairs = HashPairs::default();
        pairs.insert(HashKey::Symbol("timeout".into()), one.clone());
        assert_eq!(
            error(&[one, Value::Hash(Rc::new(RefCell::new(pairs)))]),
            "f() option names are strings, not the symbol or value timeout"
        );
    }
}
