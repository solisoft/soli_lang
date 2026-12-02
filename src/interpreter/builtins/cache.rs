use super::solikv::{
    solikv_cmd, solikv_configure, solikv_del, solikv_get, solikv_set, with_solikv_config,
};
use crate::error::RuntimeError;
use crate::interpreter::environment::Environment;
use crate::interpreter::value::{stringify_to_string, Class, Instance, NativeFunction, Value};
use crate::span::Span;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Cache keys are scoped to the current per-thread SoliDB database so
/// concurrent `soli test --jobs N` workers (each writing to its own
/// DB) can't cross-poison each other's `Cache` reads through the
/// shared SoliKV namespace. Production apps run with a single
/// `SOLIDB_DATABASE`, so the scope collapses to a constant suffix
/// (one extra colon-segment in the key) — invisible to callers.
fn cache_scope() -> String {
    super::model::db_config::get_database_name()
}

fn prefixed_key(key: &str) -> String {
    // `cache_scope()` reaches into the database config, so it is resolved
    // before the closure rather than under the SoliKV read lock.
    let scope = cache_scope();
    with_solikv_config(|cfg| format!("{}{}:{}", cfg.prefix, scope, key))
}

fn strip_prefix(full_key: &str) -> String {
    let scope = cache_scope();
    let scope_prefix = with_solikv_config(|cfg| format!("{}{}:", cfg.prefix, scope));
    full_key
        .strip_prefix(scope_prefix.as_str())
        .unwrap_or(full_key)
        .to_string()
}

pub(crate) fn cache_set_impl(key: &str, value: &Value, ttl: Option<u64>) -> Result<Value, String> {
    let pkey = prefixed_key(key);
    let ttl = ttl.unwrap_or_else(|| with_solikv_config(|cfg| cfg.default_ttl));

    let json_str = stringify_to_string(value)
        .map_err(|e| format!("Cache.set() failed to serialize value: {}", e))?;

    solikv_set(&pkey, &json_str, Some(ttl))?;
    Ok(Value::Null)
}

pub(crate) fn cache_get_impl(key: &str) -> Result<Value, String> {
    Ok(cached_value(key)?.unwrap_or(Value::Null))
}

/// What the key holds, `None` when there is no such key.
fn cached_value(key: &str) -> Result<Option<Value>, String> {
    solikv_get(&prefixed_key(key))?
        .map(|s| {
            crate::interpreter::value::parse_json(&s)
                .map_err(|e| format!("Cache deserialization error: {}", e))
        })
        .transpose()
}

fn cache_has_impl(key: &str) -> Result<Value, String> {
    let pkey = prefixed_key(key);
    let result = solikv_cmd(&["EXISTS", &pkey])?;
    let exists = result.as_i64().unwrap_or(0) > 0;
    Ok(Value::Bool(exists))
}

fn cache_delete_impl(key: &str) -> Result<Value, String> {
    let pkey = prefixed_key(key);
    let count = solikv_del(&pkey)?;
    Ok(Value::Bool(count > 0))
}

fn cache_clear_impl() -> Result<Value, String> {
    let pattern = {
        // Scope-aware: clear only this worker's DB keys, not every
        // parallel worker's. Otherwise one worker's `Cache.clear()`
        // would wipe siblings mid-suite under `soli test --jobs N`.
        let scope = cache_scope();
        with_solikv_config(|cfg| format!("{}{}:*", cfg.prefix, scope))
    };
    let keys_result = solikv_cmd(&["KEYS", &pattern])?;

    if let Some(arr) = keys_result.as_array() {
        for key in arr {
            if let Some(k) = key.as_str() {
                solikv_cmd(&["DEL", k])?;
            }
        }
    }
    Ok(Value::Null)
}

fn cache_keys_impl() -> Result<Value, String> {
    let pattern = {
        let scope = cache_scope();
        with_solikv_config(|cfg| format!("{}{}:*", cfg.prefix, scope))
    };
    let keys_result = solikv_cmd(&["KEYS", &pattern])?;

    let keys: Vec<Value> = keys_result
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| Value::String(strip_prefix(s).into())))
                .collect()
        })
        .unwrap_or_default();
    Ok(Value::Array(Rc::new(RefCell::new(keys))))
}

fn cache_size_impl() -> Result<Value, String> {
    let pattern = {
        let scope = cache_scope();
        with_solikv_config(|cfg| format!("{}{}:*", cfg.prefix, scope))
    };
    let keys_result = solikv_cmd(&["KEYS", &pattern])?;
    let count = keys_result.as_array().map(|a| a.len()).unwrap_or(0);
    Ok(Value::Int(count as i64))
}

fn cache_ttl_impl(key: &str) -> Result<Value, String> {
    let pkey = prefixed_key(key);
    let result = solikv_cmd(&["TTL", &pkey])?;
    match result.as_i64() {
        Some(ttl) if ttl >= 0 => Ok(Value::Int(ttl)),
        _ => Ok(Value::Null),
    }
}

fn cache_touch_impl(key: &str, ttl: u64) -> Result<Value, String> {
    let pkey = prefixed_key(key);
    let ttl_str = ttl.to_string();
    let result = solikv_cmd(&["EXPIRE", &pkey, &ttl_str])?;
    let ok = result.as_i64().unwrap_or(0) > 0;
    Ok(Value::Bool(ok))
}

fn extract_string_key(args: &[Value], fn_name: &str) -> Result<String, String> {
    match &args[0] {
        Value::String(s) => Ok(s.clone().to_string()),
        other => Err(format!(
            "{}() expects string key, got {}",
            fn_name,
            other.type_name()
        )),
    }
}

/// `Cache.fetch(key, ttl?) { … }`: the cached value, or the block's, which is
/// then stored. A native cannot call the block, so each engine intercepts the
/// call and hands over `call`.
pub fn fetch(
    arguments: &[Value],
    span: Span,
    call: impl FnOnce(Value) -> Result<Value, RuntimeError>,
) -> Result<Value, RuntimeError> {
    let general = |message: String| RuntimeError::General { message, span };
    let Some(key) = arguments.first() else {
        return Err(RuntimeError::wrong_arity(1, 0, span));
    };
    let Value::String(key) = key else {
        return Err(RuntimeError::type_error(
            "Cache.fetch() expects string key",
            span,
        ));
    };
    let mut ttl: Option<u64> = None;
    let mut block = None;
    for arg in &arguments[1..] {
        match arg {
            Value::Int(seconds) if *seconds > 0 => ttl = Some(*seconds as u64),
            Value::Function(_) | Value::VmClosure(_) => block = Some(arg.clone()),
            other => {
                return Err(RuntimeError::type_error(
                    format!(
                        "Cache.fetch() expects a positive Int TTL in seconds, then a block, got {}",
                        other.type_name()
                    ),
                    span,
                ))
            }
        }
    }

    // A key that holds `nil` is a hit.
    if let Some(cached) = cached_value(key).map_err(general)? {
        return Ok(cached);
    }
    let Some(block) = block else {
        return Ok(Value::Null);
    };
    let result = call(block)?;
    cache_set_impl(key, &result, ttl).map_err(general)?;
    Ok(result)
}

pub fn register_cache_builtins(env: &mut Environment) {
    let mut cache_static_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();

    cache_static_methods.insert(
        "fetch".to_string(),
        Rc::new(NativeFunction::new("Cache.fetch", None, |_args| {
            Err(
                "Cache.fetch() expects a key and a block: Cache.fetch(\"key\") do ... end"
                    .to_string(),
            )
        })),
    );

    cache_static_methods.insert(
        "set".to_string(),
        Rc::new(NativeFunction::new("Cache.set", None, |args| {
            if args.len() < 2 || args.len() > 3 {
                return Err(format!(
                    "Cache.set() expects 2-3 arguments, got {}",
                    args.len()
                ));
            }
            let key = extract_string_key(args, "Cache.set")?;
            let value = &args[1];
            let ttl = args.get(2).and_then(|v| match v {
                Value::Int(i) => Some(*i as u64),
                _ => None,
            });
            cache_set_impl(&key, value, ttl)
        })),
    );

    cache_static_methods.insert(
        "get".to_string(),
        Rc::new(NativeFunction::new("Cache.get", Some(1), |args| {
            let key = extract_string_key(args, "Cache.get")?;
            cache_get_impl(&key)
        })),
    );

    cache_static_methods.insert(
        "delete".to_string(),
        Rc::new(NativeFunction::new("Cache.delete", Some(1), |args| {
            let key = extract_string_key(args, "Cache.delete")?;
            cache_delete_impl(&key)
        })),
    );

    cache_static_methods.insert(
        "has".to_string(),
        Rc::new(NativeFunction::new("Cache.has", Some(1), |args| {
            let key = extract_string_key(args, "Cache.has")?;
            cache_has_impl(&key)
        })),
    );

    cache_static_methods.insert(
        "clear".to_string(),
        Rc::new(NativeFunction::new("Cache.clear", Some(0), |_args| {
            cache_clear_impl()
        })),
    );

    cache_static_methods.insert(
        "clear_expired".to_string(),
        Rc::new(NativeFunction::new(
            "Cache.clear_expired",
            Some(0),
            |_args| {
                // No-op: SoliKV handles TTL expiration automatically
                Ok(Value::Null)
            },
        )),
    );

    cache_static_methods.insert(
        "keys".to_string(),
        Rc::new(NativeFunction::new("Cache.keys", Some(0), |_args| {
            cache_keys_impl()
        })),
    );

    cache_static_methods.insert(
        "size".to_string(),
        Rc::new(NativeFunction::new("Cache.size", Some(0), |_args| {
            cache_size_impl()
        })),
    );

    cache_static_methods.insert(
        "ttl".to_string(),
        Rc::new(NativeFunction::new("Cache.ttl", Some(1), |args| {
            let key = extract_string_key(args, "Cache.ttl")?;
            cache_ttl_impl(&key)
        })),
    );

    cache_static_methods.insert(
        "touch".to_string(),
        Rc::new(NativeFunction::new("Cache.touch", Some(2), |args| {
            let key = extract_string_key(args, "Cache.touch")?;
            let ttl = match &args[1] {
                Value::Int(i) => *i as u64,
                other => {
                    return Err(format!(
                        "Cache.touch() expects int ttl, got {}",
                        other.type_name()
                    ))
                }
            };
            cache_touch_impl(&key, ttl)
        })),
    );

    cache_static_methods.insert(
        "configure".to_string(),
        Rc::new(NativeFunction::new("Cache.configure", None, |args| {
            if args.is_empty() || args.len() > 2 {
                return Err(format!(
                    "Cache.configure() expects 1-2 arguments, got {}",
                    args.len()
                ));
            }
            let host = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "Cache.configure() expects string host, got {}",
                        other.type_name()
                    ))
                }
            };
            let token = args.get(1).and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                _ => None,
            });
            solikv_configure(&host, token.map(|s| s.to_string()));
            Ok(Value::Null)
        })),
    );

    let cache_class_rc = Rc::new(Class {
        name: "Cache".to_string(),
        superclass: None,
        methods: Rc::new(RefCell::new(HashMap::new())),
        static_methods: HashMap::new(),
        native_static_methods: cache_static_methods,
        native_methods: HashMap::new(),
        static_fields: Rc::new(RefCell::new(HashMap::new())),
        fields: HashMap::new(),
        constructor: None,
        nested_classes: Rc::new(RefCell::new(HashMap::new())),
        ..Default::default()
    });

    env.define(
        "Cache".to_string(),
        Value::Class(Rc::clone(&cache_class_rc)),
    );

    let cache_class_for_closure = Rc::clone(&cache_class_rc);
    env.define(
        "cache".to_string(),
        Value::NativeFunction(NativeFunction::new("cache", Some(0), move |_args| {
            let inst = Instance::new(Rc::clone(&cache_class_for_closure));
            Ok(Value::Instance(Rc::new(RefCell::new(inst))))
        })),
    );
}
