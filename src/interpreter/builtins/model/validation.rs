//! Validation types and execution logic.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::interpreter::environment::Environment;
use crate::interpreter::executor::{ControlFlow, Interpreter};
use crate::interpreter::value::{Class, Function, HashKey, HashPairs, Instance, Value};

/// Persistence operation names used for `validates ... on:` matching.
/// `run_validations` derives the operation from `exclude_key`: every update
/// path (instance.update / save-with-_key) passes the record's key so
/// uniqueness can exclude self, and every create path passes `None`.
const OP_CREATE: &str = "create";
const OP_UPDATE: &str = "update";

use super::core::{class_name_to_collection, MODEL_REGISTRY};
use super::crud::exec_with_auto_collection;

/// `if:` / `unless:` condition closures attached to one `validates(...)` call.
/// Stored thread-local: closures are `Rc<Function>` (`!Send`), which the
/// process-wide `MODEL_REGISTRY` cannot hold, and each worker registers its
/// own copies when it loads the model files.
#[derive(Clone, Default, Debug)]
pub struct RuleConditions {
    pub if_fn: Option<Value>,
    pub unless_fn: Option<Value>,
    /// `custom: fn(value, record) { ... }` — the closure form of `custom:`.
    pub custom_fn: Option<Value>,
}

impl RuleConditions {
    /// No `if:`/`unless:` gate (the custom closure is not a condition).
    pub fn is_empty(&self) -> bool {
        self.if_fn.is_none() && self.unless_fn.is_none()
    }
}

thread_local! {
    static RULE_CONDITIONS: RefCell<HashMap<String, RuleConditions>> =
        RefCell::new(HashMap::new());
}

/// Identity of a rule inside the global registry, used to key its thread-local
/// conditions. The Debug rendering of the rule's static content is stable
/// across the N+1 model-file loads (boot + per worker), so every thread maps
/// the same `validates(...)` call to the same key. Insertion overwrites, which
/// also keeps dev-mode hot reloads (same thread re-runs the class body) from
/// stacking duplicates.
fn rule_condition_key(class_name: &str, rule: &ValidationRule) -> String {
    format!("{}::{:?}", class_name, rule)
}

fn conditions_for(class_name: &str, rule: &ValidationRule) -> RuleConditions {
    RULE_CONDITIONS.with(|c| {
        c.borrow()
            .get(&rule_condition_key(class_name, rule))
            .cloned()
            .unwrap_or_default()
    })
}

/// STI copy-down: rule conditions are keyed by `class::rule` identity, so
/// the parent's rules copied into the child's metadata need their `if:` /
/// `unless:` closures mirrored under the child's key.
pub fn copy_rule_conditions(parent: &str, child: &str, rules: &[ValidationRule]) {
    RULE_CONDITIONS.with(|c| {
        let mut map = c.borrow_mut();
        for rule in rules {
            if let Some(conditions) = map.get(&rule_condition_key(parent, rule)).cloned() {
                map.insert(rule_condition_key(child, rule), conditions);
            }
        }
    });
}

fn run_vm_closure(
    closure: &Rc<crate::vm::VmClosure>,
    args: &[Value],
    what: &str,
) -> Result<Value, String> {
    let argc = args.len().min(usize::from(closure.proto.arity));
    crate::vm::ambient::with_vm(|vm| {
        vm.call_value_direct(
            Value::VmClosure(closure.clone()),
            &args[..argc],
            crate::span::Span::default(),
        )
    })
    .map_err(|e| format!("{what} error: {e}"))
}

/// A validator or condition the interpreter made, as it loaded the model,
/// compiled for the VM: `None` when it then runs on the interpreter, as it
/// does outside a serve or job worker (a pooled VM there knows only the
/// builtins, not the script's classes), when it reads a local of the scope it
/// closed over (the VM would read it as a global), or does not compile.
fn compiled_closure(func: &Function) -> Option<Rc<crate::vm::VmClosure>> {
    if !crate::template::vm_template::has_worker_globals()
        || crate::vm::vm_calls::reads_captured_local(func)
    {
        return None;
    }
    let proto = crate::vm::ambient::with_vm(|vm| {
        crate::vm::vm_calls::jit_compile_function(func, vm.globals.keys().cloned())
    })
    .ok()?;
    Some(Rc::new(crate::vm::VmClosure::new(proto, Vec::new())))
}

/// [`compiled_closure`] for a model's instance method (`custom: "name"`),
/// whose `this` is the record.
fn compiled_method(func: &Function) -> Option<Rc<crate::vm::VmClosure>> {
    if !crate::template::vm_template::has_worker_globals()
        || crate::vm::vm_calls::reads_captured_local(func)
    {
        return None;
    }
    let cached = func.jit_cache.borrow().clone();
    let proto = match cached {
        Some(proto) => proto,
        None => {
            let proto = crate::vm::ambient::with_vm(|vm| {
                crate::vm::Compiler::compile_method_standalone(func, vm.globals.keys().cloned())
            })
            .ok()?;
            let proto = std::sync::Arc::new(proto);
            *func.jit_cache.borrow_mut() = Some(proto.clone());
            proto
        }
    };
    Some(Rc::new(crate::vm::VmClosure::new(proto, Vec::new())))
}

/// Run a validator closure — it receives the field value and the full record
/// hash — and return what it returned. An error inside the closure
/// short-circuits validation with that error message.
fn invoke_validator_value(
    func: &Value,
    field_value: &Value,
    record: &Value,
) -> Result<Value, String> {
    match func {
        Value::VmClosure(closure) => run_vm_closure(
            closure,
            &[field_value.clone(), record.clone()],
            "custom validator",
        ),
        Value::Function(func) => match compiled_closure(func) {
            Some(closure) => run_vm_closure(
                &closure,
                &[field_value.clone(), record.clone()],
                "custom validator",
            ),
            None => {
                let mut env_inner = Environment::for_call_of(func);
                // Bind positional params: (value), (value, record), or fewer.
                let mut params = func.params.iter();
                if let Some(p) = params.next() {
                    env_inner.define(p.name.clone(), field_value.clone());
                }
                if let Some(p) = params.next() {
                    env_inner.define(p.name.clone(), record.clone());
                }
                run_validator_body(func, env_inner, "custom validator")
            }
        },
        other => Err(format!(
            "custom validator expected a function, got {}",
            other.type_name()
        )),
    }
}

/// Execute a validator's body in `env` on a fresh interpreter.
/// No builtin registry (`Interpreter::for_bound_body`): a model with four
/// closure rules used to rebuild it four times per save, about a millisecond.
fn run_validator_body(func: &Function, env: Environment, what: &str) -> Result<Value, String> {
    let mut interp = Interpreter::for_bound_body();
    // COUVERTURE : reporter le fichier QUI DECLARE la fonction.
    // L'interpreteur cree ici est neuf — pile vide, `current_source_path`
    // a `None` — si bien qu'aucune ligne de ce corps n'etait imputee a un
    // fichier, quel que soit le nombre d'appels.
    if let Some(ref declaring_file) = func.source_path {
        interp.current_source_path = Some(std::path::PathBuf::from(declaring_file));
    }
    crate::tree_log::note_fn(func);
    match interp.execute_block(&func.body, env) {
        Ok(ControlFlow::Return(v)) | Ok(ControlFlow::Normal(v)) => Ok(v),
        Ok(ControlFlow::Continue) | Ok(ControlFlow::Break) => Ok(Value::Bool(true)),
        Ok(ControlFlow::Throw(e)) => Err(format!("{} threw: {}", what, e)),
        Err(e) => Err(format!("{} error: {}", what, e)),
    }
}

/// Turn what a custom validator returned into errors: `false` is "is
/// invalid", a String is the message, a Symbol a translation key
/// (`:not_open` reads `errors.messages.not_open`, or the model's own
/// `models.<model>.errors.not_open`), anything else passes. (`nil` passes
/// too — a method that only pushes onto `_errors` usually ends on nothing.)
fn push_custom_outcome(errors: &mut Vec<ValidationError>, field: &str, outcome: &Value) {
    match outcome {
        Value::Bool(false) => errors.push(ValidationError::coded(field, "invalid", Vec::new())),
        Value::String(message) => errors.push(ValidationError::new(field, message.to_string())),
        Value::Symbol(key) => errors.push(ValidationError::coded(field, key, Vec::new())),
        _ => {}
    }
}

fn run_vm_validator_method(
    vm_method: Rc<crate::vm::VmClosure>,
    defining: Rc<Class>,
    record: Rc<RefCell<Instance>>,
    arg: Option<Value>,
    what: &str,
) -> Result<Value, String> {
    let argc = if arg.is_some() && vm_method.proto.arity > 0 {
        1
    } else {
        0
    };
    crate::vm::ambient::with_vm(|vm| {
        vm.push(Value::Instance(record));
        if argc == 1 {
            if let Some(val) = arg {
                vm.push(val);
            }
        }
        vm.run_to_completion(|vm| {
            vm.call_closure_in_class(
                vm_method,
                argc,
                crate::span::Span::default(),
                Some(defining),
            )
        })
    })
    .map_err(|e| format!("{what} failed: {e}"))
}

/// `custom: "method"`: call the model's instance method on a record built
/// from `data`, with `this` bound — `@field` reads work, and the method can
/// push `{"field": …, "message": …}` onto `@_errors` or return `false` / a
/// message String. A method with a parameter receives the field's value.
fn run_custom_method(
    class_name: &str,
    class: Option<&Rc<Class>>,
    rule: &ValidationRule,
    method: &str,
    data: &Value,
    errors: &mut Vec<ValidationError>,
) -> Result<(), String> {
    let class = class.ok_or_else(|| {
        format!(
            "validates(\"{}\", {{\"custom\": \"{}\"}}) needs a record of {} to call it on",
            rule.field, method, class_name
        )
    })?;
    let vm_method = class.find_vm_method_with_class(method);
    let tree_method = if vm_method.is_none() {
        Some(class.find_method(method).ok_or_else(|| {
            format!(
                "validates(\"{}\", {{\"custom\": \"{}\"}}): {} has no method `{}`",
                rule.field, method, class_name, method
            )
        })?)
    } else {
        None
    };
    let mut record = Instance::new(class.clone());
    if let Value::Hash(hash) = data {
        for (key, value) in hash.borrow().iter() {
            if let HashKey::String(name) = key {
                record.set(name.clone(), value.clone());
            }
        }
    }
    // The list `@_errors.push` adds to: a saved record's own is nil.
    record.set("_errors", Value::Array(Rc::new(RefCell::new(Vec::new()))));
    let record = Rc::new(RefCell::new(record));
    let field_val = lookup_field(data, &rule.field).unwrap_or(Value::Null);
    let outcome = if let Some((vm_closure, defining)) = vm_method {
        run_vm_validator_method(
            vm_closure,
            defining,
            record.clone(),
            Some(field_val),
            "custom validation method",
        )?
    } else if let Some(closure) = tree_method.as_ref().and_then(|func| compiled_method(func)) {
        // Run as the class that declares it: a `super` in it goes past that
        // class, not back to it.
        let defining = match class.find_instance_method_level(method) {
            Some((_, defining)) => defining,
            None => class.clone(),
        };
        run_vm_validator_method(
            closure,
            defining,
            record.clone(),
            Some(field_val),
            "custom validation method",
        )?
    } else {
        let func = tree_method.expect("checked above");
        let mut env = Environment::for_call_of(&func);
        env.define("this".to_string(), Value::Instance(record.clone()));
        if let Some(p) = func.params.first() {
            env.define(p.name.clone(), field_val);
        }
        run_validator_body(&func, env, "custom validation method")?
    };

    // Whatever the method pushed onto `@_errors`.
    let pushed = record.borrow().get("_errors");
    if let Some(Value::Array(entries)) = pushed {
        for entry in entries.borrow().iter() {
            let (field, message) = match entry {
                Value::Hash(h) => {
                    let h = h.borrow();
                    let text = |k: &str| match h.get(&HashKey::String(k.into())) {
                        Some(Value::String(s)) => Some(s.to_string()),
                        Some(Value::Null) | None => None,
                        Some(other) => Some(other.to_string()),
                    };
                    let field = text("field").unwrap_or_else(|| rule.field.clone());
                    match h.get(&HashKey::String("message".into())) {
                        // `{"field": …, "message": :key}` — a translation key.
                        Some(Value::Symbol(key)) => {
                            errors.push(ValidationError::coded(field, key, Vec::new()));
                            continue;
                        }
                        None | Some(Value::Null) => {
                            errors.push(ValidationError::coded(field, "invalid", Vec::new()));
                            continue;
                        }
                        _ => (field, text("message").unwrap_or_default()),
                    }
                }
                Value::String(message) => (rule.field.clone(), message.to_string()),
                Value::Symbol(key) => {
                    errors.push(ValidationError::coded(rule.field.clone(), key, Vec::new()));
                    continue;
                }
                _ => continue,
            };
            errors.push(ValidationError::new(field, message));
        }
    }
    push_custom_outcome(errors, &rule.field, &outcome);
    Ok(())
}

/// Does `value` have the `type:` a rule asks for?
fn value_has_type(value: &Value, expected: &str) -> bool {
    match expected {
        "string" => matches!(value, Value::String(_)),
        "int" | "integer" => matches!(value, Value::Int(_)),
        "float" => matches!(value, Value::Float(_)),
        "number" => matches!(value, Value::Int(_) | Value::Float(_) | Value::Decimal(_)),
        "bool" | "boolean" => matches!(value, Value::Bool(_)),
        "array" => matches!(value, Value::Array(_)),
        "hash" => matches!(value, Value::Hash(_)),
        _ => true,
    }
}

/// A single validation rule for a field.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ValidationRule {
    pub field: String,
    pub presence: bool,
    pub uniqueness: bool,
    pub min_length: Option<usize>,
    pub max_length: Option<usize>,
    pub format: Option<String>, // regex pattern
    pub numericality: bool,
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// `custom: "method"`: an instance method called on the record.
    pub custom: Option<String>,
    /// `custom: fn(value, record) { ... }` is attached (the closure lives in
    /// the thread-local [`RULE_CONDITIONS`] registry, beside `if:`/`unless:`).
    pub has_custom_fn: bool,
    /// `inclusion: [...]` / `one_of: [...]`: the allowed values, compared
    /// with `==` on their JSON form (so `1` does not match `"1"`).
    pub inclusion: Option<Vec<serde_json::Value>>,
    /// `allow_nil: true` / `allow_null: true`: skip the whole rule when the
    /// value is nil or absent.
    pub allow_nil: bool,
    /// `type: "string" | "int" | "float" | "number" | "bool" | "array" |
    /// "hash"`: the value must be of that type (nil/absent skipped).
    pub value_type: Option<String>,
    /// Restrict the rule to one operation: `"create"` or `"update"`.
    /// `None` runs on both.
    pub on: Option<String>,
    /// True when an `if:`/`unless:` closure is attached (the closures
    /// themselves live in the thread-local [`RULE_CONDITIONS`] registry).
    pub has_condition: bool,
    /// `message:` — replaces the message of every built-in check of this
    /// rule (not a custom validator's own sentence).
    pub message: Option<RuleMessage>,
}

/// What `message:` gives a rule.
#[derive(Debug, Clone, PartialEq)]
pub enum RuleMessage {
    /// `message: "must be a slug"` — this sentence, in every locale.
    Text(String),
    /// `message: :slug_format` — a translation key, looked up like a code
    /// (`models.<model>.errors.attributes.<field>.slug_format`, …,
    /// `errors.messages.slug_format`).
    Key(String),
}

impl ValidationRule {
    pub fn new(field: String) -> Self {
        Self {
            field,
            ..Default::default()
        }
    }
}

/// A validation error.
///
/// A built-in rule's error carries a `code` (`blank`, `too_short`, …) and its
/// `params` (`count`, `type`, …); its `message` is that code read in the
/// current locale (`i18n::helpers::error_message`), and [`localize`] reads it
/// again with the model's own keys once the model is known. A custom
/// validator's sentence has no code and is never touched.
///
/// [`localize`]: ValidationError::localize
#[derive(Debug, Clone)]
pub struct ValidationError {
    pub field: String,
    pub message: String,
    pub code: Option<String>,
    pub params: Vec<(String, String)>,
}

impl ValidationError {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
            code: None,
            params: Vec::new(),
        }
    }

    /// An error by code, its message read from the translations (the
    /// application's, then Soli's catalog). A code nothing translates reads
    /// as the code itself, so the gap shows.
    pub fn coded(field: impl Into<String>, code: &str, params: Vec<(String, String)>) -> Self {
        let field = field.into();
        let message =
            crate::interpreter::builtins::i18n::helpers::error_message(None, &field, code, &params)
                .unwrap_or_else(|| code.to_string());
        Self {
            field,
            message,
            code: Some(code.to_string()),
            params,
        }
    }

    /// Read a coded message again with `class_name`'s own keys
    /// (`models.<model>.errors.attributes.<field>.<code>`, `models.<model>.errors.
    /// <code>`), which win over the shared `errors.messages`.
    pub fn localize(&mut self, class_name: &str) {
        if let Some(code) = &self.code {
            // A key nothing translates reads as the key, as `coded` does.
            self.message = crate::interpreter::builtins::i18n::helpers::error_message(
                Some(class_name),
                &self.field,
                code,
                &self.params,
            )
            .unwrap_or_else(|| code.clone());
        }
    }

    pub fn to_value(&self) -> Value {
        let mut pairs: HashPairs = HashPairs::default();
        pairs.insert(
            HashKey::String("field".into()),
            Value::String(self.field.clone().into()),
        );
        pairs.insert(
            HashKey::String("message".into()),
            Value::String(self.message.clone().into()),
        );
        Value::Hash(Rc::new(RefCell::new(pairs)))
    }
}

/// Register a validation rule for a model class. Idempotent: if an
/// equivalent rule is already registered, the call is a no-op. Required
/// because model files are loaded once at server boot and again in every
/// per-worker interpreter (see serve/mod.rs `load_models` calls), so each
/// `validates(...)` line in user code fires N+1 times. Without the dedup,
/// uniqueness checks issue N+1 identical SDBQL queries per save —
/// dominant cost in `soli test` for app-style controller suites.
pub fn register_validation(class_name: &str, rule: ValidationRule) {
    // While the class body runs, the rule joins the list it is building,
    // which replaces the class's when the body ends (`callbacks::Declaration`).
    if super::callbacks::declare_validation(class_name, &rule) {
        return;
    }
    super::registry::write_model_registry(|registry| {
        let metadata = registry.entry(class_name.to_string()).or_default();
        if metadata.validations.iter().any(|r| r == &rule) {
            return;
        }
        metadata.validations.push(rule);
    })
}

/// Register a rule together with its `if:`/`unless:` closures. The rule goes
/// into the global (deduped) registry; the closures go into this thread's
/// condition registry, keyed by the rule's identity.
pub fn register_validation_with_conditions(
    class_name: &str,
    rule: ValidationRule,
    conditions: RuleConditions,
) {
    if rule.has_condition || rule.has_custom_fn {
        RULE_CONDITIONS.with(|c| {
            c.borrow_mut()
                .insert(rule_condition_key(class_name, &rule), conditions);
        });
    }
    register_validation(class_name, rule);
}

/// Every key `validates(field, {...})` understands, for the unknown-key error.
const VALIDATES_KEYS: &str = "presence, uniqueness, min_length, max_length, format, \
     numericality, min, max, inclusion (or one_of), type, allow_nil (or allow_null), custom, \
     message, on, if, unless";

const VALUE_TYPES: &[&str] = &[
    "string", "int", "integer", "float", "number", "bool", "boolean", "array", "hash",
];

fn wrong_type(key: &str, expected: &str, got: &Value) -> String {
    format!(
        "validates() `{}:` expects {}, got {}",
        key,
        expected,
        got.type_name()
    )
}

/// Parse the options hash of a `validates(field, {...})` call into a rule plus
/// its optional condition closures. Shared by the class static method and the
/// class-body DSL registration paths.
///
/// Strict: an unknown key, or a known key with a value of the wrong type,
/// raises at class-load time. Both used to be ignored, so a rule that was
/// never enforced read like protection — `"one_of": [...]` (before it
/// existed) let any value through, `"min_length": "3"` checked nothing.
pub fn parse_validates_options(
    field: &str,
    options: &HashPairs,
) -> Result<(ValidationRule, RuleConditions), String> {
    let mut rule = ValidationRule::new(field.to_string());
    let mut conditions = RuleConditions::default();

    for (key, value) in options.iter() {
        let key_str = match key {
            HashKey::String(s) | HashKey::Symbol(s) => s.as_ref(),
            _ => return Err("validates() option names must be strings".to_string()),
        };
        match key_str {
            "presence" | "uniqueness" | "numericality" | "allow_nil" | "allow_null" => {
                let Value::Bool(b) = value else {
                    return Err(wrong_type(key_str, "true or false", value));
                };
                match key_str {
                    "presence" => rule.presence = *b,
                    "uniqueness" => rule.uniqueness = *b,
                    "numericality" => rule.numericality = *b,
                    _ => rule.allow_nil = *b,
                }
            }
            "min_length" | "max_length" => {
                let n = match value {
                    Value::Int(n) if *n >= 0 => *n as usize,
                    other => return Err(wrong_type(key_str, "a non-negative Int", other)),
                };
                if key_str == "min_length" {
                    rule.min_length = Some(n);
                } else {
                    rule.max_length = Some(n);
                }
            }
            "format" => match value {
                Value::String(s) => rule.format = Some(s.to_string()),
                other => return Err(wrong_type(key_str, "a regex String", other)),
            },
            "min" | "max" => {
                let n = match value {
                    Value::Int(n) => *n as f64,
                    Value::Float(n) => *n,
                    other => return Err(wrong_type(key_str, "a number", other)),
                };
                if key_str == "min" {
                    rule.min = Some(n);
                } else {
                    rule.max = Some(n);
                }
            }
            "inclusion" | "one_of" => match value {
                Value::Array(items) => {
                    let allowed = items
                        .borrow()
                        .iter()
                        .map(crate::interpreter::value::value_to_json)
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| format!("validates() `{}:` {}", key_str, e))?;
                    rule.inclusion = Some(allowed);
                }
                other => return Err(wrong_type(key_str, "an Array of allowed values", other)),
            },
            "type" => match value {
                Value::String(s) | Value::Symbol(s) if VALUE_TYPES.contains(&s.as_str()) => {
                    rule.value_type = Some(s.to_string());
                }
                other => {
                    return Err(format!(
                        "validates() `type:` must be one of {}, got {}",
                        VALUE_TYPES.join(", "),
                        match other {
                            Value::String(s) | Value::Symbol(s) => format!("\"{}\"", s),
                            v => v.type_name(),
                        }
                    ))
                }
            },
            "custom" => match value {
                Value::String(s) | Value::Symbol(s) => rule.custom = Some(s.to_string()),
                Value::Function(_) | Value::VmClosure(_) => {
                    conditions.custom_fn = Some(value.clone());
                    rule.has_custom_fn = true;
                }
                other => {
                    return Err(wrong_type(
                        key_str,
                        "a method name or a fn(value, record) closure",
                        other,
                    ))
                }
            },
            "message" => match value {
                Value::String(s) => rule.message = Some(RuleMessage::Text(s.to_string())),
                Value::Symbol(s) => rule.message = Some(RuleMessage::Key(s.to_string())),
                other => {
                    return Err(wrong_type(
                        key_str,
                        "a String (the message) or a Symbol (a translation key)",
                        other,
                    ))
                }
            },
            "on" => match value {
                Value::String(s) | Value::Symbol(s)
                    if s.as_str() == OP_CREATE || s.as_str() == OP_UPDATE =>
                {
                    rule.on = Some(s.to_string());
                }
                other => {
                    return Err(format!(
                        "validates() `on:` must be \"create\" or \"update\", got {}",
                        match other {
                            Value::String(s) | Value::Symbol(s) => format!("\"{}\"", s),
                            v => v.type_name(),
                        }
                    ))
                }
            },
            "if" => match value {
                Value::Function(_) | Value::VmClosure(_) => conditions.if_fn = Some(value.clone()),
                other => {
                    return Err(format!(
                        "validates() `if:` expects a function, got {}",
                        other.type_name()
                    ))
                }
            },
            "unless" => match value {
                Value::Function(_) | Value::VmClosure(_) => {
                    conditions.unless_fn = Some(value.clone())
                }
                other => {
                    return Err(format!(
                        "validates() `unless:` expects a function, got {}",
                        other.type_name()
                    ))
                }
            },
            unknown => {
                return Err(format!(
                    "validates(\"{}\") has an unknown option `{}` — known options: {}",
                    field, unknown, VALIDATES_KEYS
                ))
            }
        }
    }

    rule.has_condition = !conditions.is_empty();
    Ok((rule, conditions))
}

/// Heuristic detection of a unique-index conflict in an error returned by
/// `exec_insert`/`exec_update`. SoliDB stringifies failures as
/// `"HTTP {status} {url}: {body}"` (see `crud.rs::exec_document_request`),
/// so we anchor on the `HTTP 409` status and require a body keyword that
/// names a uniqueness conflict. The collection-already-exists case (also a
/// 409, body says `collection ... already exists`) is filtered out so callers
/// don't mistake an auto-create race for a uniqueness failure.
///
/// SEC-039: the `validates uniqueness:` SELECT-then-INSERT path is racy by
/// construction; this helper lets `Model.create`/`save`/`update`/`upsert`/
/// `find_or_create_by` translate the atomic DB-side error into a normal
/// validation failure when a unique index is in place. Earlier versions
/// matched any error containing `"duplicate"`, `"conflict"`, etc., which
/// would silently convert an unrelated 5xx that happened to mention those
/// words into a validation error and mask the real fault — the tighter
/// anchor on `HTTP 409` plus a body keyword keeps the false-positive rate
/// near zero.
/// Is this 409 SoliDB saying a collection (or a database, which it reports
/// the same way) is already there? Its type over HTTP, or the sentence it
/// opens with through the driver — not the words wherever they stand: a
/// taken key may hold them (`Document with _key 'collection-42' already
/// exists`), quotes and all.
fn says_a_collection_exists(said: &str) -> bool {
    let compact: String = said.split_whitespace().collect();
    if compact.contains(r#""type":"collectionalreadyexists""#) {
        return true;
    }
    let sentence = [
        r#""error":""#,
        r#""errormessage":""#,
        r#""error": ""#,
        r#""errormessage": ""#,
    ]
    .iter()
    .find_map(|field| said.split_once(field).map(|(_, text)| text))
    .unwrap_or(said);
    let sentence = sentence
        .trim_start_matches("http 409 conflict")
        .trim_start_matches([':', ' '])
        .trim_start_matches("conflict:")
        .trim_start();
    sentence.starts_with("collection '")
}

pub fn is_unique_violation(err: &str) -> bool {
    // A SQL adapter classifies its own driver error and marks it, so there is
    // nothing to infer from prose there (see `db::error::Constraint`).
    if let Some(constraint) = crate::db::error::Constraint::parse(err) {
        return constraint.kind == crate::db::error::ConstraintKind::Unique;
    }
    // SoliDB answers a foreign key violation with a 409 too.
    if solidb_foreign_key_error(err).is_some() {
        return false;
    }
    let lower = err.to_lowercase();
    if !lower.contains("http 409") {
        return false;
    }
    let has_keyword =
        lower.contains("conflict") || lower.contains("duplicate") || lower.contains("unique");
    if !has_keyword {
        return false;
    }
    // "Collection … already exists" is a 409 too, and not a taken value. Read
    // in what SoliDB said, not in the URL before it: a model named
    // `CollectionItem` posts to `/document/collection_items`, and its taken
    // key was read as that.
    let said: Vec<&str> = lower
        .split_whitespace()
        .filter(|word| !word.starts_with("http://") && !word.starts_with("https://"))
        .collect();
    let said = said.join(" ");
    !says_a_collection_exists(&said)
}

/// A 409 that is the transaction's, not the row's: a write-write conflict,
/// a transaction that is no longer active.
pub fn refused_by_the_transaction(error: &str) -> bool {
    let said = error.to_lowercase();
    said.contains("write conflict")
        || said.contains("modified after the transaction")
        || said.contains("is not active")
        || said.contains("transactionconflict")
}

/// Did the database refuse what it was asked to store — as opposed to not
/// answering, refusing the credentials or failing? Only such a refusal is
/// the record's `_errors`; anything else raises. An error this does not
/// recognise is a failure: raised, it is seen.
pub fn refuses_the_data(err: &str) -> bool {
    if crate::db::error::Constraint::parse(err).is_some() || super::crud::key_refused(err) {
        return true;
    }
    if let Some(status) = http_status(err) {
        return matches!(status, 400 | 409 | 413 | 422);
    }
    if let Some(state) = sql_state(err) {
        // 22: a value that does not fit its column; 23: a constraint; P0001
        // and 45000: what a trigger raised on purpose (Postgres, MySQL).
        return state.starts_with("22")
            || state.starts_with("23")
            || matches!(state, "P0001" | "45000");
    }
    // Refused here, before the statement: a column table's types and names.
    if (err.starts_with("column \"") && err.contains("cannot store"))
        || err.starts_with("unknown field \"")
    {
        return true;
    }
    // MySQL reports a value it cannot convert (1366) under the catch-all
    // state HY000; SQLite and D1 give no state at all.
    err.contains("ERROR 1366")
        || err.contains("constraint failed")
        || err.contains("datatype mismatch")
        || err.contains("string or blob too big")
}

/// The status of SoliDB's answer, from either of the two forms its errors
/// take: `HTTP 400 Bad Request http://…` for a document, `Query failed: 400
/// Bad Request - …` for a query. `HTTP error: …` is no answer at all.
fn http_status(err: &str) -> Option<u16> {
    let rest = err
        .strip_prefix("HTTP ")
        .or_else(|| err.strip_prefix("Query failed: "))?;
    rest.get(..3)?.parse().ok()
}

/// The SQLSTATE an adapter wrote in its error: `[SQLSTATE 22001]` (Postgres),
/// `ERROR 1406 (22001): …` (MySQL).
fn sql_state(err: &str) -> Option<&str> {
    const PG: &str = "[SQLSTATE ";
    const MY: &str = "ERROR ";
    let state = if let Some(at) = err.find(PG) {
        &err[at + PG.len()..]
    } else {
        let rest = &err[err.find(MY)? + MY.len()..];
        let digits = rest.find(|c: char| !c.is_ascii_digit())?;
        rest[digits..].strip_prefix(" (")?
    };
    let state = state.get(..5)?;
    let closed = |c: char| c.is_ascii_digit() || c.is_ascii_uppercase();
    (state.chars().all(closed) && state != "HY000").then_some(state)
}

/// Is `value` already used in `field` by a row other than `exclude_key`?
///
/// The portable equivalent of the SDBQL pre-check: a hash filter plus a
/// key comparison done in Rust, since the SQL compiler takes equality filters
/// only. Column-aware models answer through their own path.
fn unique_taken_on_sql(
    collection: &str,
    field: &str,
    value: &str,
    exclude_key: Option<&str>,
) -> Result<bool, String> {
    use std::collections::BTreeMap;

    let mut eq_filters = BTreeMap::new();
    eq_filters.insert(
        field.to_string(),
        serde_json::Value::String(value.to_string()),
    );

    if let Some(schema) = super::column_mode::schema_for_collection(collection) {
        let mut query = crate::db::sql_columns_compile::ColumnQuery::new(schema.clone());
        query.eq_filters = eq_filters;
        let rows = crate::db::columns::select_rows(&query)?;
        return Ok(rows
            .iter()
            .any(|row| !is_same_row(row, &schema.pk, exclude_key)));
    }

    let query = crate::db::ListQuery {
        table: collection.to_string(),
        eq_filters,
        hash_filter: None,
        filter_sdbql: Some(format!("doc.{field} == @{field}")),
        having: None,
        exists_filters: Vec::new(),
        soft_delete: crate::db::SqlSoftDeleteMode::Default,
        is_soft_delete_model: false,
        order_field: None,
        order_desc: false,
        order_more: Vec::new(),
        limit: None,
        offset: None,
    };
    let rows = crate::db::sql::select(&query)?;
    Ok(rows
        .iter()
        .any(|row| !is_same_row(row, "_key", exclude_key)))
}

/// True when `row` is the record being updated, which must not conflict with
/// itself.
fn is_same_row(row: &serde_json::Value, key_field: &str, exclude_key: Option<&str>) -> bool {
    let Some(exclude) = exclude_key else {
        return false;
    };
    let stored = row
        .get(key_field)
        .or_else(|| row.get("_key"))
        .map(|v| match v {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        });
    stored.as_deref() == Some(exclude)
}

/// The field a marked constraint violation points at, if any.
fn constraint_field(err: &str) -> Option<String> {
    crate::db::error::Constraint::parse(err).and_then(|c| c.field())
}

/// Turn any marked constraint violation into field errors.
///
/// A unique violation reads as "has already been taken", a foreign key as
/// "must reference an existing record", a NOT NULL as "can't be blank" — so a
/// database-level rule the model never declared still surfaces as a normal
/// validation failure instead of driver text. Returns `None` when the error was
/// not a classified violation, leaving it to be reported as-is.
pub fn build_constraint_errors(err: &str) -> Option<Vec<ValidationError>> {
    let constraint = crate::db::error::Constraint::parse(err)?;
    let field = constraint.field().unwrap_or_else(|| "_base".to_string());
    Some(vec![ValidationError::coded(
        &field,
        constraint.kind.code(),
        Vec::new(),
    )])
}

/// What SoliDB's `409 … Foreign key violation: …` says, as a validation
/// error: the field that names a parent which is not there, or `_base` for a
/// record other records still refer to (a delete the key restricts).
///
/// The server's sentences start with the field in quotes
/// (`'customer_id' in orders refers to 'c9', which is not a document of
/// 'customers'`), except the restricted delete, which starts with the
/// parent's key (`'c1' in 'customers' is still referred to by …`).
pub fn solidb_foreign_key_error(err: &str) -> Option<ValidationError> {
    const MARK: &str = "Foreign key violation: ";
    let said = &err[err.find(MARK)? + MARK.len()..];
    if said.contains("is still referred to by") {
        return Some(ValidationError::coded(
            "_base",
            "still_referenced",
            Vec::new(),
        ));
    }
    let field = said
        .strip_prefix('\'')
        .and_then(|rest| rest.split_once('\''))
        .map(|(field, _)| field)
        .filter(|field| !field.is_empty())
        .unwrap_or("_base");
    Some(ValidationError::coded(
        field,
        crate::db::error::ConstraintKind::ForeignKey.code(),
        Vec::new(),
    ))
}

/// Fields with `validates uniqueness: true` registered on `class_name`.
pub fn unique_validation_fields(class_name: &str) -> Vec<String> {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| {
                m.validations
                    .iter()
                    .filter(|r| r.uniqueness)
                    .map(|r| r.field.clone())
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// Build `_errors` entries for a unique-violation insert/update error. We
/// attribute the failure to a specific `validates uniqueness:` field by
/// scanning the error body for its name; if no registered unique field
/// matches we fall back to flagging every uniquely-validated field, and
/// `_base` if none are registered. Silently dropping the error would leave
/// callers thinking the write succeeded, so be loud rather than precise.
pub fn build_unique_violation_errors(class_name: &str, err: &str) -> Vec<ValidationError> {
    // When the database named the column, use it: it is the truth, and it works
    // for a unique index the model never declared a validation for.
    let taken = |field: &str| {
        let mut error = ValidationError::coded(field, "taken", Vec::new());
        error.localize(class_name);
        error
    };
    if let Some(field) = constraint_field(err) {
        return vec![taken(&field)];
    }
    let unique = unique_validation_fields(class_name);
    let lower = err.to_lowercase();
    if let Some(field) = unique.iter().find(|f| lower.contains(&f.to_lowercase())) {
        return vec![taken(field)];
    }
    if unique.is_empty() {
        return vec![taken("_base")];
    }
    unique.iter().map(|f| taken(f)).collect()
}

/// Invoke an `if:`/`unless:` condition closure. The record hash is bound to
/// the closure's first parameter (if it declares one); the closure's
/// truthiness decides.
fn invoke_condition(func: &Value, record: &Value) -> Result<bool, String> {
    match func {
        Value::VmClosure(closure) => run_vm_closure(
            closure,
            std::slice::from_ref(record),
            "validation condition",
        )
        .map(|v| v.is_truthy()),
        Value::Function(func) => match compiled_closure(func) {
            Some(closure) => run_vm_closure(
                &closure,
                std::slice::from_ref(record),
                "validation condition",
            )
            .map(|v| v.is_truthy()),
            None => {
                let mut env = Environment::for_call_of(func);
                if let Some(p) = func.params.first() {
                    env.define(p.name.clone(), record.clone());
                }
                run_validator_body(func, env, "validation condition").map(|v| v.is_truthy())
            }
        },
        other => Err(format!(
            "validation condition expected a function, got {}",
            other.type_name()
        )),
    }
}

/// Decide whether a rule applies to this run: `on:` must match the operation
/// and any `if:`/`unless:` closures must agree.
fn rule_should_run(
    class_name: &str,
    rule: &ValidationRule,
    data: &Value,
    op: &str,
) -> Result<bool, String> {
    if let Some(on) = &rule.on {
        if on != op {
            return Ok(false);
        }
    }
    if rule.has_condition {
        let conditions = conditions_for(class_name, rule);
        if let Some(f) = &conditions.if_fn {
            if !invoke_condition(f, data)? {
                return Ok(false);
            }
        }
        if let Some(f) = &conditions.unless_fn {
            if invoke_condition(f, data)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Look up a field in the data hash with a short-lived borrow, so no borrow
/// is held while user closures (conditions, custom validators) run — a
/// closure that mutates the record hash must not panic the validator.
fn lookup_field(data: &Value, field: &str) -> Option<Value> {
    match data {
        Value::Hash(h) => h
            .borrow()
            .iter()
            .find(|(k, _)| matches!(k, HashKey::String(s) if **s == *field))
            .map(|(_, v)| v.clone()),
        _ => None,
    }
}

/// Run validations on data and return any errors.
/// If `exclude_key` is provided (for updates), that record is excluded from
/// uniqueness checks — and the run counts as an `update` for `on:` matching;
/// `None` counts as a `create`.
/// Does this class declare any validation rules?
///
/// Used to decide whether a static `Model.update` needs to pre-read the stored
/// document: validating a partial patch on its own would fail every `presence`
/// rule for a field the patch did not touch, so the record has to be merged
/// first — which costs a read, and is only worth paying when there is something
/// to validate.
pub fn class_has_validations(class_name: &str) -> bool {
    MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| !m.validations.is_empty())
            .unwrap_or(false)
    })
}

pub fn run_validations(
    class_name: &str,
    class: Option<&Rc<Class>>,
    data: &Value,
    exclude_key: Option<&str>,
) -> Result<Vec<ValidationError>, String> {
    // Clone the rules out so no MODEL_REGISTRY lock is held during the run:
    // uniqueness talks to the database and if:/unless: conditions execute
    // user closures, either of which may re-enter the registry.
    let rules: Vec<ValidationRule> = MODEL_REGISTRY.read(|registry| {
        registry
            .get(class_name)
            .map(|m| m.validations.clone())
            .unwrap_or_default()
    });

    if !matches!(data, Value::Hash(_)) {
        return Ok(vec![ValidationError::new("_base", "Data must be a hash")]);
    }

    let op = if exclude_key.is_some() {
        OP_UPDATE
    } else {
        OP_CREATE
    };

    // An update validates the record it is about to write, so the validators
    // see that record's identity. The instance paths (`record.update(attrs)`,
    // `save` on a loaded record) build `data` from the non-`_` fields only,
    // and a custom validator then saw no `_key` — so "unique except me"
    // (`taken._key != @_key`) refused every update of a record that already
    // held the value.
    let with_identity;
    let data = match exclude_key {
        Some(key) => {
            with_identity = with_record_identity(data, key);
            &with_identity
        }
        None => data,
    };

    let mut errors = Vec::new();

    for rule in &rules {
        if !rule_should_run(class_name, rule, data, op)? {
            continue;
        }

        // Find the field value
        let field_value = lookup_field(data, &rule.field);
        let is_nil = matches!(field_value, None | Some(Value::Null));
        if rule.allow_nil && is_nil {
            continue;
        }
        let rule_errors_start = errors.len();

        // Presence validation
        if rule.presence {
            let blank = match &field_value {
                None | Some(Value::Null) => true,
                Some(Value::String(s)) => s.is_empty(),
                _ => false,
            };
            if blank {
                errors.push(ValidationError::coded(&rule.field, "blank", Vec::new()));
            }
        }

        // Min length validation
        if let Some(min_len) = rule.min_length {
            if let Some(Value::String(s)) = &field_value {
                if crate::interpreter::executor::calls::string_methods::char_len(s) < min_len {
                    errors.push(ValidationError::coded(
                        &rule.field,
                        "too_short",
                        vec![("count".into(), min_len.to_string())],
                    ));
                }
            }
        }

        // Max length validation
        if let Some(max_len) = rule.max_length {
            if let Some(Value::String(s)) = &field_value {
                if crate::interpreter::executor::calls::string_methods::char_len(s) > max_len {
                    errors.push(ValidationError::coded(
                        &rule.field,
                        "too_long",
                        vec![("count".into(), max_len.to_string())],
                    ));
                }
            }
        }

        // Uniqueness validation (query the database).
        //
        // SEC-039: this SELECT is best-effort — two concurrent writers can
        // both pass it and then both insert. The atomic guarantee comes
        // from a unique DB index on `rule.field`; `Model.create`/`save`/
        // `upsert`/`find_or_create_by` translate the resulting 409 into a
        // `_errors` entry via `build_unique_violation_errors`. Models that
        // declare `validates uniqueness:` should declare the matching index
        // (see `www/docs/models.md` "Atomic uniqueness").
        if rule.uniqueness {
            if let Some(Value::String(val)) = &field_value {
                if !val.is_empty() {
                    let collection = class_name_to_collection(class_name);
                    // SQL adapters have no SDBQL. Ask the portable path instead —
                    // without this, declaring `uniqueness` made every create on
                    // Postgres/MySQL/SQLite raise "Raw SDBQL queries are
                    // SoliDB-only" before any row was written.
                    // (This used to `continue` after the SQL check, which
                    // skipped the rule's format/numericality/min/max checks
                    // on Postgres/MySQL/SQLite.)
                    let taken = if crate::db::is_sql() {
                        unique_taken_on_sql(&collection, &rule.field, val.as_ref(), exclude_key)
                            .map_err(|e| format!("Database error during uniqueness check: {e}"))?
                    } else {
                        let sdbql = if exclude_key.is_some() {
                            format!(
                                "FOR doc IN {} FILTER doc.{} == @val AND doc._key != @key LIMIT 1 RETURN 1",
                                collection, rule.field
                            )
                        } else {
                            format!(
                                "FOR doc IN {} FILTER doc.{} == @val LIMIT 1 RETURN 1",
                                collection, rule.field
                            )
                        };
                        let mut bind_vars = std::collections::HashMap::new();
                        bind_vars.insert(
                            "val".to_string(),
                            serde_json::Value::String(val.clone().to_string()),
                        );
                        if let Some(key) = exclude_key {
                            bind_vars.insert(
                                "key".to_string(),
                                serde_json::Value::String(key.to_string()),
                            );
                        }
                        !exec_with_auto_collection(sdbql, Some(bind_vars), &collection)
                            .map_err(|e| format!("Database error during uniqueness check: {}", e))?
                            .is_empty()
                    };
                    if taken {
                        errors.push(ValidationError::coded(&rule.field, "taken", Vec::new()));
                    }
                }
            }
        }

        // Format validation (regex)
        if let Some(pattern) = &rule.format {
            if let Some(Value::String(s)) = &field_value {
                let is_valid = if pattern == "email" {
                    static EMAIL_RE: std::sync::LazyLock<regex::Regex> =
                        std::sync::LazyLock::new(|| {
                            regex::Regex::new(r"^[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}$")
                                .unwrap()
                        });
                    EMAIL_RE.is_match(s)
                } else if let Ok(re) = crate::regex_cache::get_regex(pattern) {
                    re.is_match(s)
                } else {
                    true
                };
                if !is_valid {
                    errors.push(ValidationError::coded(&rule.field, "invalid", Vec::new()));
                }
            }
        }

        // Numericality validation
        if rule.numericality {
            match &field_value {
                Some(Value::Int(_)) | Some(Value::Float(_)) => {}
                Some(_) => errors.push(ValidationError::coded(
                    &rule.field,
                    "not_a_number",
                    Vec::new(),
                )),
                None => {} // Skip if field is not present (presence handles required)
            }
        }

        // Min / max value validation
        let number = match &field_value {
            Some(Value::Int(n)) => Some(*n as f64),
            Some(Value::Float(n)) => Some(*n),
            _ => None,
        };
        if let (Some(min_val), Some(n)) = (rule.min, number) {
            if n < min_val {
                errors.push(ValidationError::coded(
                    &rule.field,
                    "greater_than_or_equal_to",
                    vec![("count".into(), min_val.to_string())],
                ));
            }
        }
        if let (Some(max_val), Some(n)) = (rule.max, number) {
            if n > max_val {
                errors.push(ValidationError::coded(
                    &rule.field,
                    "less_than_or_equal_to",
                    vec![("count".into(), max_val.to_string())],
                ));
            }
        }

        // Type validation
        if let (Some(expected), Some(value)) = (&rule.value_type, &field_value) {
            if !is_nil && !value_has_type(value, expected) {
                errors.push(ValidationError::coded(
                    &rule.field,
                    "wrong_type",
                    vec![("type".into(), expected.clone())],
                ));
            }
        }

        // Inclusion validation (`inclusion:` / `one_of:`)
        if let (Some(allowed), Some(value)) = (&rule.inclusion, &field_value) {
            if !is_nil {
                let included = crate::interpreter::value::value_to_json(value)
                    .map(|json| allowed.contains(&json))
                    .unwrap_or(false);
                if !included {
                    errors.push(ValidationError::coded(&rule.field, "inclusion", Vec::new()));
                }
            }
        }

        // Custom validation: `custom: fn(value, record) { ... }`
        if rule.has_custom_fn {
            if let Some(func) = conditions_for(class_name, rule).custom_fn {
                let value = field_value.clone().unwrap_or(Value::Null);
                let outcome = invoke_validator_value(&func, &value, data)?;
                push_custom_outcome(&mut errors, &rule.field, &outcome);
            }
        }

        // Custom validation: `custom: "method"`, called on the record
        if let Some(method) = &rule.custom {
            run_custom_method(class_name, class, rule, method, data, &mut errors)?;
        }

        // `message:` replaces what this rule's built-in checks said.
        if let Some(message) = &rule.message {
            for error in errors[rule_errors_start..]
                .iter_mut()
                .filter(|e| e.code.is_some())
            {
                match message {
                    RuleMessage::Text(text) => {
                        error.message = text.clone();
                        error.code = None;
                    }
                    RuleMessage::Key(key) => error.code = Some(key.clone()),
                }
            }
        }
    }

    // A typed field holds a value of its type. A rule that already refused
    // the value (`numericality`, `type`) has said so.
    for error in super::attributes::type_errors(class_name, data) {
        if !errors.iter().any(|e| e.field == error.field) {
            errors.push(error);
        }
    }

    // `value_field`s hold their value object — or a hash of its fields, which
    // is what a stored document or a merged update carries.
    for (field, spec) in super::registry::get_value_fields(class_name) {
        let (is_list, value_class) = crate::interpreter::domain::value_field_spec(&spec);
        let is_value = |v: &Value| match v {
            Value::Hash(_) => true,
            Value::Instance(inst) => is_instance_of(&inst.borrow().class, value_class),
            _ => false,
        };
        let valid = match lookup_field(data, &field) {
            None | Some(Value::Null) => true,
            Some(Value::Array(items)) if is_list => items.borrow().iter().all(is_value),
            Some(_) if is_list => false,
            Some(value) => is_value(&value),
        };
        if !valid {
            let code = if is_list {
                "value_object_list"
            } else {
                "value_object"
            };
            errors.push(ValidationError::coded(
                &field,
                code,
                vec![("class".into(), value_class.to_string())],
            ));
        }
    }

    // Invariants run last, and only on a record that passed everything else:
    // a `nil` total reports "can't be blank" rather than crashing the rule.
    if errors.is_empty() {
        if let Some(class) = class {
            run_model_invariants(class_name, class, data, &mut errors)?;
        }
    }

    for error in &mut errors {
        error.localize(class_name);
    }
    Ok(errors)
}

/// A copy of `data` carrying the persisted record's identity: `_key` is the
/// key being updated, and `id` — when the record holds none (a SoliDB
/// document loaded by `find`) — is that key too, as `Model.create` sets it.
/// A SQL row's own `id` column is kept as stored.
fn with_record_identity(data: &Value, key: &str) -> Value {
    let mut pairs = match data {
        Value::Hash(hash) => hash.borrow().clone(),
        _ => return data.clone(),
    };
    pairs.insert(HashKey::String("_key".into()), Value::String(key.into()));
    let id = HashKey::String("id".into());
    if matches!(pairs.get(&id), None | Some(Value::Null)) {
        pairs.insert(id, Value::String(key.into()));
    }
    Value::Hash(Rc::new(RefCell::new(pairs)))
}

fn is_instance_of(class: &Class, name: &str) -> bool {
    class.name == name
        || class
            .superclass
            .as_ref()
            .is_some_and(|s| is_instance_of(s, name))
}

/// A model's `invariant(...)` rules on a record built from `data` (value
/// fields as their value objects): a falsy one is an error on its field, or
/// on `_base`.
fn run_model_invariants(
    class_name: &str,
    class: &Rc<Class>,
    data: &Value,
    errors: &mut Vec<ValidationError>,
) -> Result<(), String> {
    let invariants = crate::interpreter::domain::invariants_of(class);
    if invariants.is_empty() {
        return Ok(());
    }
    let value_fields = super::registry::get_value_fields(class_name);
    let mut record = Instance::new(class.clone());
    if let Value::Hash(hash) = data {
        for (key, value) in hash.borrow().iter() {
            if let HashKey::String(name) = key {
                let value = match value_fields.iter().find(|(f, _)| f == name.as_ref()) {
                    Some((_, spec)) if matches!(value, Value::Hash(_) | Value::Array(_)) => {
                        crate::interpreter::domain::hydrate_field(spec, value)
                            .unwrap_or_else(|| value.clone())
                    }
                    _ => value.clone(),
                };
                record.set(name.clone(), value);
            }
        }
    }
    let record = Rc::new(RefCell::new(record));
    for invariant in invariants {
        let held = if let Some((vm_method, defining)) =
            class.find_vm_method_with_class(&invariant.method)
        {
            run_vm_validator_method(vm_method, defining, record.clone(), None, "invariant")?
        } else if let Some(func) = class.find_method(&invariant.method) {
            let mut env = Environment::for_call_of(&func);
            env.define("this".to_string(), Value::Instance(record.clone()));
            run_validator_body(&func, env, "invariant")?
        } else {
            return Err(format!(
                "{class_name}: invariant method '{}' not found for \"{}\"",
                invariant.method, invariant.message
            ));
        };
        if !held.is_truthy() {
            errors.push(ValidationError::new(
                invariant.field.as_deref().unwrap_or("_base"),
                invariant.message.clone(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_solidb_foreign_key_violation_names_its_field() {
        let missing = "HTTP 409 Conflict http://x/_api/database/db/document/orders: \
             {\"code\":409,\"error\":\"Foreign key violation: 'customer_id' in orders refers \
             to 'c9', which is not a document of 'customers'\",\"type\":\"ConflictError\"}";
        let error = solidb_foreign_key_error(missing).unwrap();
        assert_eq!(
            (error.field.as_str(), error.message.as_str()),
            ("customer_id", "must reference an existing record")
        );
        // Not a duplicate, although it is a 409 that says "Conflict".
        assert!(!is_unique_violation(missing));

        let restricted = "HTTP 409 Conflict http://x/_api/database/db/document/customers/c1: \
             {\"error\":\"Foreign key violation: 'c1' in 'customers' is still referred to by \
             'o1' in 'orders' (orders.customer_id)\"}";
        let error = solidb_foreign_key_error(restricted).unwrap();
        assert_eq!(
            (error.field.as_str(), error.message.as_str()),
            ("_base", "is still referenced by other records")
        );

        assert!(
            solidb_foreign_key_error("HTTP 409 Conflict: Unique constraint violated").is_none()
        );
    }

    #[test]
    fn unique_violation_detects_409_conflict() {
        let err = "HTTP 409 Conflict http://localhost/_api/database/db/document/users: \
                   {\"errorMessage\":\"unique constraint violated on email\"}";
        assert!(is_unique_violation(err));
    }

    #[test]
    fn unique_violation_detects_duplicate_keyword() {
        let err = "HTTP 409 Conflict http://x/_api/database/db/document/users: \
                   {\"errorMessage\":\"duplicate key value\"}";
        assert!(is_unique_violation(err));
    }

    #[test]
    fn unique_violation_rejects_keyword_without_409() {
        // Earlier heuristic matched bare "duplicate" / "conflict" anywhere
        // in the error body, which silently turned unrelated 5xx errors that
        // happened to mention those words into validation failures.
        assert!(!is_unique_violation(
            "HTTP 500 duplicate request id rejected"
        ));
        assert!(!is_unique_violation("connection refused: write conflict"));
    }

    #[test]
    fn a_taken_key_is_a_unique_violation_whatever_the_collection_is_called() {
        // `CollectionItem` posts to …/document/collection_items: the word in
        // the URL is not SoliDB saying a collection exists.
        let taken = "HTTP 409 Conflict http://x/_api/database/db/document/collection_items: \
                     {\"error\":\"Conflict: Document with _key 'k' already exists\"}";
        assert!(is_unique_violation(taken));
        let in_a_database_so_named =
            "HTTP 409 Conflict http://x/_api/database/collections/document/users: \
                     {\"error\":\"Conflict: Document with _key 'k' already exists\"}";
        assert!(is_unique_violation(in_a_database_so_named));
        // What SoliDB says of a collection is still not one.
        let exists = "HTTP 409 Conflict http://x/_api/database/db/collection: \
                      {\"error\":\"Conflict: Collection 'users' already exists\"}";
        assert!(!is_unique_violation(exists));
        // …as it is sent over HTTP: the name alone, and the type.
        let over_http = "HTTP 409 Conflict http://x/_api/database/db/collection: \
                         {\"code\":409,\"error\":\"users\",\"type\":\"CollectionAlreadyExists\"}";
        assert!(!is_unique_violation(over_http));
        // A taken key that holds the word is a taken key.
        let key_so_named = "HTTP 409 Conflict http://x/_api/database/db/document/items: \
                            {\"error\":\"Conflict: Document with _key 'collection-42' already exists\"}";
        assert!(is_unique_violation(key_so_named));
        let key_with_quotes = "HTTP 409 Conflict http://x/_api/database/db/document/items: \
                               {\"error\":\"Document with _key 'a' collection 'b' already exists\"}";
        assert!(is_unique_violation(key_with_quotes));
        // A database that exists is reported as a collection that does.
        let database = "HTTP 409 Conflict http://x/_api/database: \
                        {\"error\":\"Collection 'Database 'x' already exists' already exists\"}";
        assert!(!is_unique_violation(database));
        let plain = "HTTP 409 Conflict: Collection 'users' already exists";
        assert!(!is_unique_violation(plain));
    }

    #[test]
    fn unique_violation_ignores_collection_already_exists() {
        // Collection auto-create rides on the same 409 status code; we
        // must not mistake it for a unique-key conflict.
        let err = "HTTP 409 Conflict http://x/_api/database/db/collection: \
                   {\"errorMessage\":\"collection 'users' already exists\"}";
        assert!(!is_unique_violation(err));
    }

    #[test]
    fn unique_violation_ignores_unrelated_errors() {
        assert!(!is_unique_violation("HTTP 500 Internal Server Error"));
        assert!(!is_unique_violation("connection refused"));
    }

    #[test]
    fn a_refusal_of_the_data_is_told_from_a_database_that_failed() {
        for refusal in [
            "HTTP 400 Bad Request http://db:6745/_api/document/posts: {}",
            "HTTP 422 Unprocessable Entity http://db/x: schema",
            "Query failed: 400 Bad Request - bad document",
            "soli:constraint=not_null;column=title; insert: null value",
            "insert: value too long for type character varying(5) [SQLSTATE 22001]",
            "mysql insert: MySqlError { ERROR 1406 (22001): Data too long for column 'x' }",
            "mysql insert: MySqlError { ERROR 1366 (HY000): Incorrect integer value }",
            "insert: the period is closed [SQLSTATE P0001]",
            "mysql insert: MySqlError { ERROR 1644 (45000): the period is closed }",
            "sqlite insert: the period is closed [SQLSTATE 23000]",
            "d1 insert: UNIQUE constraint failed: orders.code",
            "sqlite insert: datatype mismatch",
            r#"column "total" is integer — cannot store a string"#,
            r#"unknown field "nope" on table "orders". Columns: id"#,
            r#"invalid document key "": empty"#,
        ] {
            assert!(refuses_the_data(refusal), "{refusal}");
        }
        for failure in [
            "HTTP error: error sending request for url (http://db:6745/x)",
            "HTTP 401 Unauthorized http://db/x: ",
            "HTTP 404 Not Found http://db/x: database not found",
            "HTTP 429 Too Many Requests http://db/x: ",
            "HTTP 500 Internal Server Error http://db/x: constraint failed",
            "HTTP 503 Service Unavailable http://db/x: ",
            "Read error: connection reset",
            "postgres pool (primary): timed out waiting for connection",
            "insert: permission denied for table orders [SQLSTATE 42501]",
            "insert: deadlock detected [SQLSTATE 40P01]",
            "mysql insert: MySqlError { ERROR 1213 (40001): Deadlock found }",
            "mysql checkout: timed out",
            "sqlite insert: database is locked",
        ] {
            assert!(!refuses_the_data(failure), "{failure}");
        }
    }

    #[test]
    fn build_unique_violation_errors_falls_back_to_base_when_no_rule() {
        let errs = build_unique_violation_errors("ModelWithoutUniqueRule__sec039", "duplicate key");
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].field, "_base");
        assert_eq!(errs[0].message, "has already been taken");
    }

    #[test]
    fn build_unique_violation_errors_picks_field_from_message() {
        let class = "TestUserSec039MatchField";
        let mut rule = ValidationRule::new("email".to_string());
        rule.uniqueness = true;
        register_validation(class, rule);
        let mut rule2 = ValidationRule::new("username".to_string());
        rule2.uniqueness = true;
        register_validation(class, rule2);

        let err = "HTTP 409 Conflict: unique constraint violated on field email";
        let errs = build_unique_violation_errors(class, err);
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].field, "email");
    }

    fn empty_hash() -> Value {
        Value::Hash(Rc::new(RefCell::new(HashPairs::default())))
    }

    #[test]
    fn an_update_record_carries_its_key_and_keeps_a_stored_id() {
        let get = |v: &Value, k: &str| lookup_field(v, k);
        let with_key = with_record_identity(&empty_hash(), "k1");
        assert!(matches!(get(&with_key, "_key"), Some(Value::String(s)) if &*s == "k1"));
        assert!(matches!(get(&with_key, "id"), Some(Value::String(s)) if &*s == "k1"));

        let mut row = HashPairs::default();
        row.insert(HashKey::String("id".into()), Value::Int(7));
        let row = Value::Hash(Rc::new(RefCell::new(row)));
        let with_key = with_record_identity(&row, "7");
        assert!(matches!(get(&with_key, "id"), Some(Value::Int(7))));
        // The caller's hash is left as it was.
        assert!(get(&row, "_key").is_none());
    }

    #[test]
    fn on_create_rule_skipped_for_updates() {
        let class = "TestOnCreateSkip__cond";
        let mut rule = ValidationRule::new("email".to_string());
        rule.presence = true;
        rule.on = Some("create".to_string());
        register_validation(class, rule);

        // Missing field: presence fails on create...
        let errs = run_validations(class, None, &empty_hash(), None).unwrap();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].field, "email");
        // ...but the rule is skipped on update.
        let errs = run_validations(class, None, &empty_hash(), Some("k1")).unwrap();
        assert!(errs.is_empty());
    }

    #[test]
    fn on_update_rule_skipped_for_creates() {
        let class = "TestOnUpdateSkip__cond";
        let mut rule = ValidationRule::new("email".to_string());
        rule.presence = true;
        rule.on = Some("update".to_string());
        register_validation(class, rule);

        let errs = run_validations(class, None, &empty_hash(), None).unwrap();
        assert!(errs.is_empty());
        let errs = run_validations(class, None, &empty_hash(), Some("k1")).unwrap();
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn parse_options_reads_on() {
        let mut options = HashPairs::default();
        options.insert(HashKey::String("presence".into()), Value::Bool(true));
        options.insert(HashKey::String("on".into()), Value::String("create".into()));
        let (rule, conditions) = parse_validates_options("email", &options).unwrap();
        assert!(rule.presence);
        assert_eq!(rule.on.as_deref(), Some("create"));
        assert!(!rule.has_condition);
        assert!(conditions.is_empty());
    }

    #[test]
    fn parse_options_rejects_bad_on_value() {
        let mut options = HashPairs::default();
        options.insert(
            HashKey::String("on".into()),
            Value::String("creates".into()),
        );
        let err = parse_validates_options("email", &options).unwrap_err();
        assert!(err.contains("\"creates\""), "unexpected error: {}", err);
    }

    #[test]
    fn parse_options_rejects_unknown_keys_and_wrong_types() {
        let options = |pairs: Vec<(&str, Value)>| {
            let mut o = HashPairs::default();
            for (k, v) in pairs {
                o.insert(HashKey::String(k.into()), v);
            }
            o
        };
        let err =
            parse_validates_options("status", &options(vec![("in", Value::Null)])).unwrap_err();
        assert!(err.contains("unknown option `in`"), "{err}");
        let err = parse_validates_options(
            "name",
            &options(vec![("min_length", Value::String("3".into()))]),
        )
        .unwrap_err();
        assert!(err.contains("min_length"), "{err}");
        assert!(parse_validates_options(
            "active",
            &options(vec![("type", Value::String("bolean".into()))])
        )
        .is_err());
        assert!(
            parse_validates_options("status", &options(vec![("one_of", Value::Int(1))])).is_err()
        );
    }

    #[test]
    fn inclusion_type_and_allow_nil() {
        let class = "TestInclusionRules__v";
        let mut options = HashPairs::default();
        options.insert(
            HashKey::String("one_of".into()),
            Value::Array(Rc::new(RefCell::new(vec![
                Value::String("draft".into()),
                Value::Int(1),
            ]))),
        );
        options.insert(HashKey::String("allow_nil".into()), Value::Bool(true));
        let (rule, _) = parse_validates_options("status", &options).unwrap();
        register_validation(class, rule);

        let record = |v: Value| {
            let mut h = HashPairs::default();
            h.insert(HashKey::String("status".into()), v);
            Value::Hash(Rc::new(RefCell::new(h)))
        };
        let check = |v: Value| run_validations(class, None, &record(v), None).unwrap();
        assert!(check(Value::String("draft".into())).is_empty());
        assert!(check(Value::Int(1)).is_empty());
        assert!(check(Value::Null).is_empty());
        let errs = check(Value::String("1".into()));
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].message, "is not included in the list");
        assert_eq!(check(Value::String("bogus".into())).len(), 1);
    }

    /// `min_length` / `max_length` count characters, as the messages say and
    /// as `String#length` does: they compared the UTF-8 byte count, so
    /// `"Hélène"` (6 characters, 8 bytes) failed `max_length: 6`.
    #[test]
    fn length_rules_count_characters_not_bytes() {
        let class = "TestLengthRulesChars__v";
        let mut options = HashPairs::default();
        options.insert(HashKey::String("min_length".into()), Value::Int(3));
        options.insert(HashKey::String("max_length".into()), Value::Int(6));
        let (rule, _) = parse_validates_options("name", &options).unwrap();
        register_validation(class, rule);

        let record = |v: &str| {
            let mut h = HashPairs::default();
            h.insert(HashKey::String("name".into()), Value::String(v.into()));
            Value::Hash(Rc::new(RefCell::new(h)))
        };
        let check = |v: &str| run_validations(class, None, &record(v), None).unwrap();
        assert!(check("Hélène").is_empty(), "6 characters, 8 bytes");
        assert!(check("😀😀😀").is_empty(), "3 characters, 12 bytes");
        assert_eq!(check("Hélènes").len(), 1, "7 characters is too long");
        assert_eq!(
            check("éé").len(),
            1,
            "2 characters is too short, though 4 bytes"
        );
    }

    #[test]
    fn parse_options_rejects_non_function_condition() {
        let mut options = HashPairs::default();
        options.insert(HashKey::String("if".into()), Value::Bool(true));
        assert!(parse_validates_options("email", &options).is_err());

        let mut options = HashPairs::default();
        options.insert(HashKey::String("unless".into()), Value::Bool(true));
        assert!(parse_validates_options("email", &options).is_err());
    }

    #[test]
    fn build_unique_violation_errors_flags_all_when_field_unknown() {
        let class = "TestUserSec039AllFields";
        let mut rule_a = ValidationRule::new("alpha".to_string());
        rule_a.uniqueness = true;
        register_validation(class, rule_a);
        let mut rule_b = ValidationRule::new("beta".to_string());
        rule_b.uniqueness = true;
        register_validation(class, rule_b);

        // No registered field name appears in the body.
        let errs = build_unique_violation_errors(class, "duplicate key");
        let fields: Vec<&str> = errs.iter().map(|e| e.field.as_str()).collect();
        assert!(fields.contains(&"alpha"));
        assert!(fields.contains(&"beta"));
    }
}
