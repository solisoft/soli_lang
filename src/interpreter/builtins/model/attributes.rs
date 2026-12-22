//! Typed model fields: `published: Bool = false`, `views: Int`.
//!
//! A form, a query string or a JSON client sends what it can (`"true"`,
//! `"12"`); the type a model declares for a field says what the record holds.
//! Assigning a typed field casts the value — `create`, `new`, `update`,
//! `save(hash)`, `record.views = "12"` — and reading a record back does too,
//! so a `Decimal` or a `DateTime`, which JSON has no shape for, is one again.
//!
//! A value that does not cast is kept as given and fails validation
//! (`wrong_type`): guessing (`"abc"` as 0) would lose what the user typed.

use std::sync::Arc;

use super::registry::{write_model_registry, EncryptedField, MODEL_REGISTRY};
use super::validation::ValidationError;
use crate::ast::types::{TypeAnnotation, TypeKind};
use crate::interpreter::value::{Class, DecimalValue, HashKey, HashPairs, Instance, Value};

/// The declared types a model field is cast to. Any other annotation (a
/// class, an array, a union, `Any`) leaves the field as it is assigned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeType {
    String,
    Int,
    Float,
    Bool,
    Decimal,
    DateTime,
}

/// A model's typed fields, in declaration order.
pub type AttributeTypes = Arc<Vec<(String, AttributeType)>>;

/// The entry the VM's class declaration carries its typed fields under (see
/// `Compiler::compile_attribute_types`): never an actual static field.
pub const ATTRIBUTE_TYPES_FIELD: &str = "__attribute_types__";

impl AttributeType {
    /// A type's name, in any case: an annotation is matched so at run time.
    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::String,
            Self::Int,
            Self::Float,
            Self::Bool,
            Self::Decimal,
            Self::DateTime,
        ]
        .into_iter()
        .find(|ty| ty.name().eq_ignore_ascii_case(name))
    }

    /// The type of a field declared `T` or `T?`.
    pub fn of_annotation(annotation: &TypeAnnotation) -> Option<Self> {
        match &annotation.kind {
            TypeKind::Named(name) => Self::parse(name),
            TypeKind::Nullable(inner) => Self::of_annotation(inner),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::String => "String",
            Self::Int => "Int",
            Self::Float => "Float",
            Self::Bool => "Bool",
            Self::Decimal => "Decimal",
            Self::DateTime => "DateTime",
        }
    }

    /// The word a `wrong_type` error is written with, as `validates(...,
    /// {"type": …})` spells it.
    fn error_type(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Int => "int",
            Self::Float | Self::Decimal => "number",
            Self::Bool => "bool",
            Self::DateTime => "datetime",
        }
    }

    /// The JSON Schema of a field of this type.
    pub fn json_schema(self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Self::String => json!({ "type": "string" }),
            Self::Int => json!({ "type": "integer" }),
            Self::Float => json!({ "type": "number" }),
            Self::Bool => json!({ "type": "boolean" }),
            // Written as text in JSON, so no digit is lost.
            Self::Decimal => json!({ "type": "string", "format": "decimal" }),
            Self::DateTime => json!({ "type": "string", "format": "date-time" }),
        }
    }

    /// `value` as this type; `None` when it is not one. `nil` stays `nil`,
    /// and a blank string — an input left empty — is `nil` for every type but
    /// `String`.
    pub fn cast(self, value: &Value) -> Option<Value> {
        match value {
            Value::Null => return Some(Value::Null),
            Value::String(s) if self != Self::String && s.trim().is_empty() => {
                return Some(Value::Null)
            }
            _ => {}
        }
        match self {
            Self::String => cast_string(value),
            Self::Int => cast_int(value),
            Self::Float => cast_float(value),
            Self::Bool => cast_bool(value),
            Self::Decimal => cast_decimal(value),
            Self::DateTime => cast_datetime(value),
        }
    }
}

fn cast_string(value: &Value) -> Option<Value> {
    Some(match value {
        Value::String(_) => value.clone(),
        Value::Symbol(s) => Value::String(s.clone()),
        Value::Int(n) => Value::String(n.to_string().into()),
        Value::Float(_) | Value::Decimal(_) => Value::String(value.to_string().into()),
        Value::Bool(b) => Value::String(b.to_string().into()),
        Value::DateTime(ts, _) => Value::String(Value::datetime_to_rfc3339(*ts).into()),
        _ => return None,
    })
}

fn cast_int(value: &Value) -> Option<Value> {
    match value {
        Value::Int(_) => Some(value.clone()),
        Value::Float(f) => whole_float(*f),
        Value::Decimal(d) if d.value().fract().is_zero() => {
            d.value().trunc().to_string().parse().ok().map(Value::Int)
        }
        Value::String(s) => {
            let text = s.trim();
            text.parse().ok().map(Value::Int)
        }
        _ => None,
    }
}

/// `12.0` is the integer 12 (what a JSON client may send); `12.5` is not one.
fn whole_float(f: f64) -> Option<Value> {
    // Past 2^53 a float no longer names one integer.
    (f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_992.0).then_some(Value::Int(f as i64))
}

fn cast_float(value: &Value) -> Option<Value> {
    match value {
        Value::Float(_) => Some(value.clone()),
        Value::Int(n) => Some(Value::Float(*n as f64)),
        Value::Decimal(d) => Some(Value::Float(d.to_f64())),
        Value::String(s) => {
            // `parse` also reads "nan" and "inf", which no form means.
            let parsed: f64 = s.trim().parse().ok()?;
            parsed.is_finite().then_some(Value::Float(parsed))
        }
        _ => None,
    }
}

fn cast_bool(value: &Value) -> Option<Value> {
    match value {
        Value::Bool(_) => Some(value.clone()),
        Value::Int(0) => Some(Value::Bool(false)),
        Value::Int(1) => Some(Value::Bool(true)),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "on" | "yes" | "t" => Some(Value::Bool(true)),
            "false" | "0" | "off" | "no" | "f" => Some(Value::Bool(false)),
            _ => None,
        },
        _ => None,
    }
}

fn cast_decimal(value: &Value) -> Option<Value> {
    match value {
        Value::Decimal(_) => Some(value.clone()),
        Value::Int(n) => DecimalValue::from_literal(&n.to_string()).map(Value::Decimal),
        // The shortest text that reads back as this float: 0.1 is 0.1.
        Value::Float(f) if f.is_finite() => {
            DecimalValue::from_literal(&f.to_string()).map(Value::Decimal)
        }
        Value::String(s) => DecimalValue::from_literal(s.trim()).map(Value::Decimal),
        _ => None,
    }
}

fn cast_datetime(value: &Value) -> Option<Value> {
    match value {
        Value::DateTime(..) => Some(value.clone()),
        Value::String(s) => parse_datetime(s.trim()).map(Value::datetime),
        _ => None,
    }
}

/// Nanoseconds since the epoch. Keeps the fraction of a second, which
/// `datetime_parse` drops: a stored DateTime must come back equal. A
/// `datetime-local` input has no seconds; a text without a zone is UTC, as
/// for `DateTime.parse`.
fn parse_datetime(text: &str) -> Option<i64> {
    use chrono::{DateTime, NaiveDateTime};
    if let Ok(dt) = DateTime::parse_from_rfc3339(text) {
        return dt.timestamp_nanos_opt();
    }
    for format in [
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            return naive.and_utc().timestamp_nanos_opt();
        }
    }
    crate::interpreter::builtins::datetime::helpers::datetime_parse(text)?
        .checked_mul(1_000_000_000)
}

/// Record the typed fields of a model's class body. An STI subclass starts
/// from its parent's — `register_model_class` copied them — and a field it
/// declares again takes its own type; any other model's replace what a
/// previous load of the class declared.
pub fn register(class_name: &str, inherits: bool, declared: Vec<(String, AttributeType)>) {
    let unchanged = declared.is_empty()
        && (inherits
            || MODEL_REGISTRY.read(|registry| {
                registry
                    .get(class_name)
                    .is_none_or(|meta| meta.attribute_types.is_empty())
            }));
    if unchanged {
        return;
    }
    write_model_registry(|registry| {
        let meta = registry.entry(class_name.to_string()).or_default();
        let mut types = if inherits {
            meta.attribute_types.as_ref().clone()
        } else {
            Vec::new()
        };
        for (field, ty) in declared {
            types.retain(|(name, _)| *name != field);
            types.push((field, ty));
        }
        meta.attribute_types = Arc::new(types);
    });
}

/// [`register`] for a class the VM declares: `declared` is the `{name: type}`
/// its compiler emitted. A class that is no model has typed fields too, but
/// nothing casts them.
pub fn register_declared(class: &Class, declared: &Value) {
    let Value::Hash(pairs) = declared else {
        return;
    };
    if !class.is_model_subclass() {
        return;
    }
    let fields = pairs
        .borrow()
        .iter()
        .filter_map(|(name, ty)| match (name, ty) {
            (HashKey::String(name), Value::String(ty)) => {
                Some((name.to_string(), AttributeType::parse(ty)?))
            }
            _ => None,
        })
        .collect();
    let inherits = class
        .superclass
        .as_ref()
        .is_some_and(|sc| sc.name != "Model");
    register(&class.name, inherits, fields);
}

/// The typed fields of `class_name` that are cast.
///
/// An `encrypts` field is stored as ciphertext, which only a string becomes
/// (`encrypt_document_fields`): cast to anything else, it would be written in
/// clear. Such a field stays a string whatever its declaration says.
pub fn types_of(class_name: &str) -> Option<AttributeTypes> {
    MODEL_REGISTRY.read(|registry| {
        let meta = registry.get(class_name)?;
        effective(&meta.attribute_types, &meta.encrypted_fields)
    })
}

/// What reading a row of `class_name` applies: its encrypted fields, each with
/// what its values are sealed for, and its typed ones. This runs for every row.
pub(super) fn load_transforms(class_name: &str) -> (Vec<(String, String)>, Option<AttributeTypes>) {
    let (encrypted, types) = MODEL_REGISTRY.read(|registry| match registry.get(class_name) {
        Some(meta) => (
            meta.encrypted_fields.clone(),
            effective(&meta.attribute_types, &meta.encrypted_fields),
        ),
        None => (Vec::new(), None),
    });
    let encrypted = encrypted
        .into_iter()
        .map(|field| (field.name.clone(), field.bound_to()))
        .collect();
    (encrypted, types)
}

fn effective(types: &AttributeTypes, encrypted: &[EncryptedField]) -> Option<AttributeTypes> {
    if types.is_empty() {
        return None;
    }
    let is_encrypted = |name: &str| encrypted.iter().any(|field| field.name == name);
    if !types.iter().any(|(name, _)| is_encrypted(name)) {
        return Some(types.clone());
    }
    let kept: Vec<_> = types
        .iter()
        .map(|(name, ty)| match is_encrypted(name) {
            true => (name.clone(), AttributeType::String),
            false => (name.clone(), *ty),
        })
        .collect();
    Some(Arc::new(kept))
}

fn type_of(types: &AttributeTypes, field: &str) -> Option<AttributeType> {
    types
        .iter()
        .find(|(name, _)| name == field)
        .map(|(_, ty)| *ty)
}

/// `value` as `field` of `class_name` holds it: cast when the field is typed
/// and the value casts, as given otherwise.
pub fn cast_field(class_name: &str, field: &str, value: Value) -> Value {
    let Some(types) = types_of(class_name) else {
        return value;
    };
    type_of(&types, field)
        .and_then(|ty| ty.cast(&value))
        .unwrap_or(value)
}

/// An attributes hash with its typed fields cast; the hash itself when there
/// is nothing to cast, and never the caller's hash changed in place.
pub fn cast_attributes(class_name: &str, attributes: Value) -> Value {
    let Value::Hash(given) = &attributes else {
        return attributes;
    };
    let Some(types) = types_of(class_name) else {
        return attributes;
    };
    let mut cast = HashPairs::default();
    for (key, value) in given.borrow().iter() {
        let typed = match key {
            HashKey::String(name) => type_of(&types, name).and_then(|ty| ty.cast(value)),
            _ => None,
        };
        cast.insert(key.clone(), typed.unwrap_or_else(|| value.clone()));
    }
    Value::Hash(std::rc::Rc::new(std::cell::RefCell::new(cast)))
}

/// Cast the typed fields `instance` holds, as a row just read has them.
pub(super) fn cast_instance(types: &AttributeTypes, instance: &mut Instance) {
    for (field, ty) in types.iter() {
        let Some(value) = instance.fields.get(field.as_str()) else {
            continue;
        };
        if let Some(cast) = ty.cast(value) {
            instance.set(field.as_str(), cast);
        }
    }
}

/// A `wrong_type` error for each typed field of `data` whose value is not of
/// its type and could not be cast to it. `enum_field`s and `value_field`s
/// check their own values.
pub(super) fn type_errors(class_name: &str, data: &Value) -> Vec<ValidationError> {
    let Some(types) = types_of(class_name) else {
        return Vec::new();
    };
    let Value::Hash(given) = data else {
        return Vec::new();
    };
    let enums = super::registry::get_enum_fields(class_name);
    let values = super::registry::get_value_fields(class_name);
    let given = given.borrow();
    types
        .iter()
        .filter(|(field, _)| {
            !enums.iter().any(|(name, _)| name == field)
                && !values.iter().any(|(name, _)| name == field)
        })
        .filter_map(|(field, ty)| {
            let value = given.get(&HashKey::String(field.as_str().into()))?;
            match ty.cast(value) {
                Some(_) => None,
                None => Some(ValidationError::coded(
                    field,
                    "wrong_type",
                    vec![("type".into(), ty.error_type().to_string())],
                )),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Value {
        Value::String(s.into())
    }

    #[test]
    fn what_a_form_sends_becomes_the_declared_type() {
        use AttributeType::*;
        let cases = [
            (Bool, text("true"), Some(Value::Bool(true))),
            (Bool, text("0"), Some(Value::Bool(false))),
            (Bool, text("on"), Some(Value::Bool(true))),
            (Bool, text("maybe"), None),
            (Bool, Value::Int(2), None),
            (Int, text(" 12 "), Some(Value::Int(12))),
            (Int, text("12.5"), None),
            (Int, text("abc"), None),
            (Int, Value::Float(12.0), Some(Value::Int(12))),
            (Int, Value::Float(12.5), None),
            (Int, Value::Float(1e300), None),
            (Int, Value::Bool(true), None),
            (Float, text("1.5"), Some(Value::Float(1.5))),
            (Float, text("nan"), None),
            (Float, text("inf"), None),
            (Float, Value::Int(2), Some(Value::Float(2.0))),
            (String, Value::Int(5), Some(text("5"))),
            (String, text(""), Some(text(""))),
            (Int, text(""), Some(Value::Null)),
            (Bool, text("  "), Some(Value::Null)),
            (Int, Value::Null, Some(Value::Null)),
        ];
        for (ty, given, expected) in cases {
            assert_eq!(ty.cast(&given), expected, "{} of {given}", ty.name());
        }
    }

    #[test]
    fn a_decimal_and_a_datetime_survive_the_trip_through_json() {
        let price = AttributeType::Decimal.cast(&text("19.90"));
        assert_eq!(price.map(|v| v.to_string()).as_deref(), Some("19.90"));
        let tenth = AttributeType::Decimal.cast(&Value::Float(0.1));
        assert_eq!(tenth.map(|v| v.to_string()).as_deref(), Some("0.1"));

        let nanos = 1_700_000_000_123_456_789;
        let stored = Value::datetime_to_rfc3339(nanos);
        assert_eq!(
            AttributeType::DateTime.cast(&text(&stored)),
            Some(Value::datetime(nanos))
        );
        // What a `datetime-local` input sends.
        assert_eq!(
            AttributeType::DateTime.cast(&text("2026-12-02T10:30")),
            AttributeType::DateTime.cast(&text("2026-12-02T10:30:00Z"))
        );
        assert_eq!(AttributeType::DateTime.cast(&text("soon")), None);
    }

    #[test]
    fn an_encrypted_field_stays_a_string() {
        let class = "AttrTypesEncrypted";
        register(
            class,
            false,
            vec![
                ("ssn".into(), AttributeType::Int),
                ("age".into(), AttributeType::Int),
            ],
        );
        super::super::registry::register_encryption(
            class,
            super::super::registry::EncryptedField {
                name: "ssn".into(),
                collection: "attr_types_encrypted".into(),
                bound_as: None,
            },
        );
        assert_eq!(cast_field(class, "ssn", text("123")), text("123"));
        assert_eq!(cast_field(class, "ssn", Value::Int(123)), text("123"));
        assert_eq!(cast_field(class, "age", text("30")), Value::Int(30));
    }

    #[test]
    fn a_reload_replaces_a_models_types_and_a_subclass_adds_to_them() {
        let class = "AttrTypesReload";
        register(class, false, vec![("views".into(), AttributeType::Int)]);
        register(class, false, vec![("rank".into(), AttributeType::Int)]);
        assert_eq!(cast_field(class, "views", text("1")), text("1"));
        register(class, true, vec![("rank".into(), AttributeType::String)]);
        assert_eq!(cast_field(class, "rank", text("1")), text("1"));
        register(class, false, Vec::new());
        assert!(types_of(class).is_none());
    }
}
