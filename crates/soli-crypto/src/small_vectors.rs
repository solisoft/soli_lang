//! Arguments, hex, deflate, encodings, hashes and RSA keys at their limits:
//! written from the mutants nothing saw (#1161).
use std::cell::RefCell;
use std::rc::Rc;

use base64::Engine as _;
use soli_core::interpreter::environment::Environment;
use soli_core::interpreter::value::{HashKey, HashPairs, NativeFunction, Value};

type Outcome = Result<(), String>;

fn text(s: &str) -> Value {
    Value::String(s.into())
}

fn bytes(items: &[i64]) -> Value {
    Value::Array(Rc::new(RefCell::new(
        items.iter().map(|n| Value::Int(*n)).collect(),
    )))
}

fn environment() -> Environment {
    let mut env = Environment::new();
    crate::hex::register_hex_class(&mut env);
    crate::deflate::register_deflate_builtins(&mut env);
    crate::encoding::register_encoding_class(&mut env);
    crate::hash::register_hash_builtins(&mut env);
    crate::rsa_key::register_rsa_key_builtins(&mut env);
    crate::webauthn::register_webauthn_builtins(&mut env);
    crate::crypto::register_crypto_builtins(&mut env);
    env
}

/// `Class.method`, or a global.
fn native(name: &str) -> Result<NativeFunction, String> {
    let env = environment();
    let found = match name.split_once('.') {
        Some((class, method)) => match env.get(class) {
            Some(Value::Class(found)) if found.name == class => found
                .native_static_methods
                .get(method)
                .map(|f| (**f).clone()),
            _ => None,
        },
        None => match env.get(name) {
            Some(Value::NativeFunction(native)) => Some(native),
            _ => None,
        },
    };
    found.ok_or_else(|| format!("no {name}"))
}

fn call(name: &str, args: &[Value]) -> Result<String, String> {
    (native(name)?.func)(args).map(|value| value.to_string())
}

#[test]
fn an_argument_is_what_it_says() -> Outcome {
    use crate::args::{expect_string, hash_str, string_arg, value_to_raw_bytes};
    assert_eq!(expect_string(&text("a"), "f()")?, "a");
    assert!(expect_string(&Value::Int(1), "f()").is_err());
    let args = [text("a"), Value::Int(1)];
    assert_eq!(string_arg(&args, 0, "f", "x")?, "a");
    for (idx, said) in [(1, "expects string x, got int"), (2, "missing argument: x")] {
        let message = string_arg(&args, idx, "f", "x").err().unwrap_or_default();
        assert!(message.contains(said), "{message}");
    }
    let mut hash = HashPairs::default();
    hash.insert(HashKey::String("k".into()), text("v"));
    hash.insert(HashKey::String("n".into()), Value::Int(1));
    assert_eq!(hash_str(&hash, "k").as_deref(), Some("v"));
    assert_eq!(hash_str(&hash, "n"), None);
    assert_eq!(hash_str(&hash, "absent"), None);
    assert_eq!(value_to_raw_bytes(&bytes(&[0, 255]), "x")?, [0, 255]);
    for bad in [-1, 256] {
        assert!(value_to_raw_bytes(&bytes(&[bad]), "x").is_err());
    }
    Ok(())
}

#[test]
fn hex_reads_and_writes_every_byte() -> Outcome {
    let all: Vec<u8> = (0..=255).collect();
    let hex = crate::hex::encode(&all);
    assert!(
        hex.starts_with("000102") && hex.ends_with("fdfeff"),
        "{hex}"
    );
    assert_eq!(crate::hex::decode(&hex).map_err(|e| format!("{e:?}"))?, all);
    assert_eq!(call("Hex.encode", &[bytes(&[0, 255])])?, "00ff");
    for bad in [-1, 256] {
        assert!(call("Hex.encode", &[bytes(&[bad])]).is_err());
    }
    for prefix in ["", "0x", "0X"] {
        assert_eq!(
            call("Hex.decode", &[text(&format!("{prefix}0aFF"))])?,
            "[10, 255]"
        );
    }
    Ok(())
}

#[test]
fn encodings_read_bytes_in_range() -> Outcome {
    let latin1 = text("latin1");
    assert_eq!(
        call("Encoding.decode", &[bytes(&[0xe9, 0x41]), latin1.clone()])?,
        "éA"
    );
    assert_eq!(call("Encoding.decode", &[text("é"), text("utf-8")])?, "é");
    assert_eq!(
        call("Encoding.encode", &[text("éA"), latin1.clone()])?,
        "[233, 65]"
    );
    for bad in [-1, 256] {
        assert!(call("Encoding.decode", &[bytes(&[bad]), latin1.clone()]).is_err());
    }
    Ok(())
}

#[test]
fn deflate_holds_to_its_limits() -> Outcome {
    if std::env::var_os("SOLI_DEFLATE_MAX_BYTES").is_none() {
        // The limit is read from the environment: once at its default, and
        // once set, in a process of its own.
        let limit = 8 * 1024 * 1024;
        let sealed = |len: usize| crate::deflate::do_deflate(&vec![b'a'; len]);
        assert_eq!(crate::deflate::do_inflate(&sealed(limit)?)?.len(), limit);
        assert!(crate::deflate::do_inflate(&sealed(limit + 1)?).is_err());
        for max in ["1", "0", "none"] {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let output = std::process::Command::new(exe)
                .args(["--exact", "small_vectors::deflate_holds_to_its_limits"])
                .env("SOLI_DEFLATE_MAX_BYTES", max)
                .output()
                .map_err(|e| e.to_string())?;
            let said = String::from_utf8_lossy(&output.stdout);
            if !output.status.success() || !said.contains("1 passed") {
                return Err(format!("{max}: {said}"));
            }
        }
    } else {
        let one = std::env::var("SOLI_DEFLATE_MAX_BYTES").as_deref() == Ok("1");
        let inflated = |text: &[u8]| {
            crate::deflate::do_deflate(text).and_then(|sealed| crate::deflate::do_inflate(&sealed))
        };
        assert_eq!(inflated(b"a")?, b"a");
        assert_eq!(inflated(b"ab").is_err(), one);
        return Ok(());
    }
    // Bytes that are not text: a byte array to 256 KiB, then base64.
    let binary = |len: usize| -> Result<Value, String> {
        let sealed = crate::deflate::do_deflate(&vec![0xff; len])?;
        let sealed: Vec<i64> = sealed.into_iter().map(i64::from).collect();
        (native("Deflate.inflate")?.func)(&[bytes(&sealed)])
    };
    match binary(256 * 1024)? {
        Value::Array(items) => assert_eq!(items.borrow().len(), 256 * 1024),
        other => return Err(other.type_name().to_string()),
    }
    match binary(256 * 1024 + 1)? {
        Value::String(encoded) => assert!(encoded.starts_with("////")),
        other => return Err(other.type_name().to_string()),
    }
    let sealed = call("Deflate.deflate", &[text("abc")])?;
    assert!(sealed.starts_with('['), "{sealed}");
    Ok(())
}

#[test]
fn the_hash_functions_answer() -> Outcome {
    let mut pairs = HashPairs::default();
    pairs.insert(HashKey::String("k".into()), Value::Null);
    let hash = Value::Hash(Rc::new(RefCell::new(pairs)));
    assert_eq!(call("hash", &[])?, "{}");
    assert_eq!(call("has_key", &[hash.clone(), text("k")])?, "true");
    assert_eq!(call("has_key", &[hash, text("x")])?, "false");
    assert!(call("has_key", &[text("k"), text("k")]).is_err());
    Ok(())
}

const PRIVATE: &str = include_str!("../../../tests/fixtures/pades/rsa_key.pem");
const PUBLIC: &str = include_str!("../../../tests/fixtures/pades/rsa_pub.pem");

#[test]
fn an_rsa_key_says_its_size_and_signs() -> Outcome {
    let (private, public) = (text(PRIVATE), text(PUBLIC));
    for (name, pem) in [
        ("RsaKey.private_from_pem", &private),
        ("RsaKey.public_from_pem", &public),
    ] {
        let said = call(name, std::slice::from_ref(pem))?;
        assert!(said.contains("2048"), "{name}: {said}");
        // A title before the armour, and spaces around its label.
        let padded = PRIVATE.replace("-----BEGIN ", "Bag Attributes\n-----BEGIN ");
        if name == "RsaKey.private_from_pem" {
            assert_eq!(call(name, &[text(&padded)])?, said);
        }
    }
    let message = text("a message");
    let signature = text(&call("RsaKey.sign", &[private.clone(), message.clone()])?);
    let verify = |args: &[Value]| call("RsaKey.verify", args);
    let three = [public.clone(), message.clone(), signature.clone()];
    assert_eq!(verify(&three)?, "true");
    let with = |algorithm: Value| [&three[..], &[algorithm]].concat();
    assert_eq!(verify(&with(Value::Null))?, "true");
    assert_eq!(verify(&with(text("SHA256")))?, "true");
    assert_eq!(verify(&with(text("sha512")))?, "false");
    assert!(verify(&with(text("md5"))).is_err());
    assert!(verify(&with(Value::Int(1))).is_err());
    assert_eq!(
        verify(&[public.clone(), text("another"), signature.clone()])?,
        "false"
    );
    // The message's bytes are the message; out of range is no byte.
    let spelt: Vec<i64> = "a message".bytes().map(i64::from).collect();
    assert_eq!(
        verify(&[public.clone(), bytes(&spelt), signature.clone()])?,
        "true"
    );
    for bad in [-1, 256] {
        assert!(verify(&[public.clone(), bytes(&[bad]), signature.clone()]).is_err());
        assert_eq!(
            verify(&[public.clone(), message.clone(), bytes(&[bad])])?,
            "false"
        );
    }
    let long = call(
        "RsaKey.sign",
        &[private.clone(), message.clone(), text("sha512")],
    )?;
    let args = [public, message.clone(), text(&long), text("sha512")];
    assert_eq!(verify(&args)?, "true");
    for (name, least, most) in [("RsaKey.verify", 3, 4), ("RsaKey.sign", 2, 3)] {
        for count in [0, least - 1, most + 1, most + 2] {
            let message = call(name, &vec![private.clone(); count])
                .err()
                .unwrap_or_default();
            assert!(message.contains(&format!("got {count}")), "{message}");
        }
    }
    Ok(())
}

#[test]
fn a_pem_is_read_from_its_armour() -> Outcome {
    let (n, _, _) = crate::rsa_key::parse_components(PRIVATE)?;
    let noisy = format!("-----BEGIN is also in this title\n{PRIVATE}");
    assert!(crate::rsa_key::parse_components(&noisy).is_err());
    for broken in ["", "-----BEGIN ", "-----BEGIN PRIVATE KEY"] {
        assert!(crate::rsa_key::parse_components(broken).is_err());
    }
    assert!(n.len() >= 256);
    // The same key as PKCS#1, which only the label tells apart.
    let body: String = PRIVATE.lines().filter(|l| !l.starts_with("--")).collect();
    let standard = base64::engine::general_purpose::STANDARD;
    let der = standard.decode(body).map_err(|e| e.to_string())?;
    let info = pkcs8::PrivateKeyInfo::try_from(der.as_slice()).map_err(|e| e.to_string())?;
    let body = standard.encode(info.private_key);
    for title in ["", "A title\n"] {
        let pem = format!(
            "{title}-----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY-----\n"
        );
        assert_eq!(crate::rsa_key::parse_components(&pem)?.0, n);
    }
    Ok(())
}

/// Textbook PKCS#1 v1.5 with a modulus of `k` octets: what a verifier accepts
/// is decided by the length alone.
#[test]
fn an_rsa_signature_is_as_long_as_its_modulus() -> Outcome {
    use crate::rsa_key::{digest_info, verify_pkcs1_v15_components as verify};
    // e = 1: the signature is its own encoded message.
    let t = digest_info("sha256", b"m")?;
    let em = |k: usize| {
        let mut em = vec![0u8, 1];
        em.extend(vec![0xff; k - t.len() - 3]);
        em.push(0);
        em.extend(&t);
        em
    };
    let least = t.len() + 11;
    for k in [least, least + 1, 256] {
        let n = vec![0xff; k];
        assert!(verify(&n, &[1], b"m", &em(k), "sha256")?, "{k}");
        let padded = [vec![0u8], n.clone()].concat();
        assert!(verify(&padded, &[1], b"m", &em(k), "sha256")?);
        assert!(!verify(&n, &[1], b"other", &em(k), "sha256")?);
        assert!(!verify(&n, &[1], b"m", &em(k)[1..], "sha256")?);
        let longer = [vec![0u8], em(k)].concat();
        assert!(!verify(&n, &[1], b"m", &longer, "sha256")?);
        for at in 0..k {
            for flip in [0x01, 0x80] {
                let mut wrong = em(k);
                wrong[at] ^= flip;
                assert!(!verify(&n, &[1], b"m", &wrong, "sha256")?, "{k} {at}");
            }
        }
    }
    // Two bytes that differ by the same bits do not make up for each other.
    let mut wrong = em(256);
    wrong[10] ^= 1;
    wrong[11] ^= 1;
    assert!(!verify(&[0xff; 256], &[1], b"m", &wrong, "sha256")?);
    // Too short for the padding: seven octets of it.
    let short = least - 1;
    assert!(!verify(
        &vec![0xff; short],
        &[1],
        b"m",
        &em(short),
        "sha256"
    )?);
    assert!(!verify(&[0xff; 20], &[1], b"m", &[1; 20], "sha256")?);
    // A signature at or past the modulus.
    let n = em(256);
    assert!(!verify(
        &[vec![1u8; 256]].concat(),
        &[1],
        b"m",
        &[0xff; 256],
        "sha256"
    )?);
    assert!(!verify(&n, &[1], b"m", &n, "sha256")?);
    Ok(())
}

#[test]
fn the_classes_are_there() -> Outcome {
    for name in ["WebAuthn.registration_options", "Crypto.sha256"] {
        native(name)?;
    }
    Ok(())
}

#[test]
fn a_call_of_a_class_form_names_itself() -> Outcome {
    let mut env = Environment::new();
    env.define(
        "old_name".to_string(),
        Value::NativeFunction(NativeFunction::new("old_name", Some(0), |_| {
            Err("old_name() failed".to_string())
        })),
    );
    crate::bind_deprecated_class(&mut env, "Renamed", &[("old_name", "now"), ("absent", "x")]);
    let Some(Value::Class(class)) = env.get("Renamed") else {
        return Err("no class".into());
    };
    assert_eq!(class.name, "Renamed");
    assert_eq!(class.native_static_methods.len(), 1);
    let now = class.native_static_methods.get("now").ok_or("no method")?;
    assert_eq!(
        (now.func)(&[]).err().as_deref(),
        Some("Renamed.now() failed")
    );
    let Some(Value::NativeFunction(old)) = env.get("old_name") else {
        return Err("no alias".into());
    };
    static WARNED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    crate::set_deprecator(|from, to| {
        if let Ok(mut warned) = WARNED.lock() {
            warned.push(format!("{from} -> {to}"));
        }
    });
    assert_eq!((old.func)(&[]).err().as_deref(), Some("old_name() failed"));
    let warned = WARNED.lock().map_err(|e| e.to_string())?;
    assert!(
        warned.contains(&"old_name -> Renamed.now".to_string()),
        "{warned:?}"
    );
    Ok(())
}
