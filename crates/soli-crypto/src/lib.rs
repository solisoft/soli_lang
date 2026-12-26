//! Cryptographic, JWT, PASETO, WebAuthn, RSA, encoding, and compression
//! builtins for SoliLang.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;

use soli_core::interpreter::environment::Environment;
use soli_core::interpreter::value::{Class, NativeFunction, Value};

pub mod args;
pub mod blob_crypto;
pub mod crypto;
pub mod deflate;
pub mod encoding;
pub mod hash;
pub mod hex;
pub mod jwt;
#[cfg(feature = "paseto")]
pub mod paseto;
pub mod rsa_key;
pub mod rsa_oaep;
pub mod webauthn;
pub mod xml_cipher;

#[cfg(test)]
mod small_vectors;

type DeprecateFn = fn(&str, &str);

static DEPRECATOR: OnceLock<DeprecateFn> = OnceLock::new();

/// Install host deprecation logger so `soli-crypto` shares the single
/// once-per-process deprecation set with `solilang`.
pub fn set_deprecator(f: DeprecateFn) {
    let _ = DEPRECATOR.set(f);
}

pub(crate) fn bind_deprecated_class(
    env: &mut Environment,
    class_name: &str,
    aliases: &[(&str, &str)],
) {
    let mut methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    for (old, method) in aliases {
        let Some(Value::NativeFunction(native)) = env.get(old) else {
            continue;
        };
        let arity = native.arity;
        let auto = native.is_auto_invocable;
        let class_func = native.func.clone();
        let alias_func = native.func.clone();
        let old_name = (*old).to_string();
        let class_call = format!("{class_name}.{method}");
        let rewrite_from = old_name.clone();
        let rewrite_to = class_call.clone();
        methods.insert(
            (*method).to_string(),
            Rc::new(NativeFunction::new_with_auto(
                class_call.clone(),
                arity,
                auto,
                move |args| {
                    class_func(args)
                        .map_err(|error| rename_call_in_error(&error, &rewrite_from, &rewrite_to))
                },
            )),
        );
        let warn_old = old_name.clone();
        let warn_new = class_call;
        env.define(
            old_name,
            Value::NativeFunction(NativeFunction::new_with_auto(
                *old,
                arity,
                auto,
                move |args| {
                    if let Some(f) = DEPRECATOR.get() {
                        f(&warn_old, &warn_new);
                    }
                    alias_func(args)
                },
            )),
        );
    }
    if methods.is_empty() {
        return;
    }
    env.define(
        class_name.to_string(),
        Value::Class(Rc::new(Class {
            name: class_name.to_string(),
            native_static_methods: methods,
            ..Default::default()
        })),
    );
}

fn rename_call_in_error(error: &str, from: &str, to: &str) -> String {
    error
        .replace(&format!("{from}("), &format!("{to}("))
        .replace(&format!("`{from}`"), &format!("`{to}`"))
        .replace(&format!("{from} expects"), &format!("{to} expects"))
        .replace(&format!("{from} requires"), &format!("{to} requires"))
        .replace(&format!("{from}:"), &format!("{to}:"))
}
