//! What each primitive answers, against published vectors, and what each
//! builtin refuses: written from the mutants nothing saw (#1161).
use super::*;

type Outcome = Result<(), String>;

const RFC6238: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
const ALICE: &str = "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a";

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
    register_crypto_builtins(&mut env);
    env
}

/// `Crypto.<name>`, or the global `<name>` when the name starts with `::`.
fn call(name: &str, args: &[Value]) -> Result<Value, String> {
    let env = environment();
    let native = match name.strip_prefix("::") {
        Some(global) => match env.get(global) {
            Some(Value::NativeFunction(native)) => native,
            _ => return Err(format!("no global {global}")),
        },
        None => {
            let Some(Value::Class(class)) = env.get("Crypto") else {
                return Err("no Crypto".into());
            };
            match class.native_static_methods.get(name) {
                Some(native) => (**native).clone(),
                None => return Err(format!("no Crypto.{name}")),
            }
        }
    };
    (native.func)(args)
}

fn answer(name: &str, args: &[Value]) -> Result<String, String> {
    match call(name, args)? {
        Value::String(s) => Ok(s.to_string()),
        other => Ok(other.to_string()),
    }
}

fn refusal(name: &str, args: &[Value]) -> String {
    match call(name, args) {
        Ok(value) => format!("accepted: {value}"),
        Err(message) => message,
    }
}

/// Runs the named test alone in a child process whose environment is `vars`:
/// what reads the environment cannot be set from a thread of this one.
fn in_child(test: &str, vars: &[(&str, &str)]) -> Outcome {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = std::process::Command::new(exe);
    child
        .args([
            "--exact",
            &format!("crypto::vectors::{test}"),
            "--nocapture",
        ])
        .env("SOLI_CRYPTO_CHILD", "1")
        .env_remove("SOLI_ENCRYPTION_KEY")
        .env_remove("SOLI_ENCRYPTION_OLD_KEYS")
        .env_remove("SOLI_ARGON2_FAST");
    for (name, value) in vars {
        child.env(name, value);
    }
    let output = child.output().map_err(|e| e.to_string())?;
    let said = String::from_utf8_lossy(&output.stdout);
    if output.status.success() && said.contains("1 passed") {
        return Ok(());
    }
    Err(format!(
        "{vars:?}: {said}{}",
        String::from_utf8_lossy(&output.stderr)
    ))
}

fn is_child() -> bool {
    std::env::var_os("SOLI_CRYPTO_CHILD").is_some()
}

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

#[test]
fn digests_answer_their_published_vectors() -> Outcome {
    let sha512 = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
                  2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";
    assert_eq!(do_sha512("abc"), sha512);
    assert_eq!(do_md5("abc"), "900150983cd24fb0d6963f7d28e17f72");
    let mac = "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8";
    let message = "The quick brown fox jumps over the lazy dog";
    assert_eq!(do_hmac_sha256(message, "key")?, mac);
    assert_eq!(
        bytes_to_hex(&hmac_sha256_bytes(message.as_bytes(), b"key")),
        mac
    );
    assert_eq!(answer("hmac", &[text(message), text("key")])?, mac);
    assert_eq!(
        answer("hmac", &[text(message), text("key"), Value::Null])?,
        mac
    );
    Ok(())
}

#[test]
fn a_merkle_root_pairs_the_odd_leaf_with_itself() {
    let (a, b, c) = (do_sha256("a"), do_sha256("b"), do_sha256("c"));
    let pair = do_sha256(&format!("{a}{b}"));
    let odd = do_sha256(&format!("{c}{c}"));
    assert_eq!(
        merkle_root_hex(&[a.clone(), b.clone(), c]),
        do_sha256(&format!("{pair}{odd}"))
    );
    assert_eq!(merkle_root_hex(&[a.clone(), b]), pair);
    assert_eq!(merkle_root_hex(std::slice::from_ref(&a)), a);
}

#[test]
fn canonical_json_writes_finite_floats_and_refuses_the_others() -> Outcome {
    assert_eq!(answer("canonical_json", &[Value::Float(1.5)])?, "1.5");
    for bad in [f64::NAN, f64::INFINITY] {
        assert!(refusal("canonical_json", &[Value::Float(bad)]).contains("not valid JSON"));
    }
    Ok(())
}

#[test]
fn secure_compare_reads_every_byte() {
    assert!(do_secure_compare("", ""));
    assert!(do_secure_compare("abcdef", "abcdef"));
    for other in ["abcdeg", "bbcdef", "abcde", "abcdef\0", "", "abCdef"] {
        assert!(!do_secure_compare("abcdef", other), "{other:?}");
        assert!(!do_secure_compare(other, "abcdef"), "{other:?}");
    }
}

#[test]
fn octets_are_hex_or_bytes_in_range() -> Outcome {
    assert_eq!(value_to_bytes(&bytes(&[0, 7, 255]))?, [0, 7, 255]);
    assert_eq!(value_to_bytes(&text("héx"))?, "héx".as_bytes());
    assert_eq!(value_to_bytes(&text(ALICE))?.len(), 32);
    // 64 characters that are not hex, and hex of another length, are text.
    assert_eq!(value_to_bytes(&text(&"g".repeat(64)))?.len(), 64);
    assert_eq!(value_to_bytes(&text("abcd"))?, b"abcd");
    for bad in [-1, 256] {
        assert!(value_to_bytes(&bytes(&[bad])).is_err());
        assert!(value_to_octets(&bytes(&[bad]), "x").is_err());
    }
    assert_eq!(value_to_octets(&bytes(&[0, 255]), "x")?, [0, 255]);
    assert_eq!(value_to_octets(&text("0xff"), "x")?, [255]);
    assert_eq!(value_to_octets(&text("0Xff"), "x")?, [255]);
    Ok(())
}

#[test]
fn base32_is_rfc_4648() -> Outcome {
    for (plain, encoded) in [
        ("", ""),
        ("f", "MY"),
        ("fo", "MZXQ"),
        ("foo", "MZXW6"),
        ("foob", "MZXW6YQ"),
        ("fooba", "MZXW6YTB"),
        ("foobar", "MZXW6YTBOI"),
    ] {
        assert_eq!(base32_encode(plain.as_bytes()), encoded);
        assert_eq!(base32_decode(encoded)?, plain.as_bytes());
        assert_eq!(
            base32_decode(&format!("{}==", encoded.to_lowercase()))?,
            plain.as_bytes()
        );
    }
    let all: Vec<u8> = (0..=255).collect();
    assert_eq!(base32_decode(&base32_encode(&all))?, all);
    // `Ł` is U+0141: its low byte is `A`, and it was read as one.
    for bad in ["1", "8", " ", "Ł", "M!"] {
        assert!(base32_decode(bad).is_err(), "{bad:?}");
    }
    Ok(())
}

#[test]
fn totp_is_rfc_6238() -> Outcome {
    for (time, code) in [
        (59, "287082"),
        (1_111_111_109, "081804"),
        (1_111_111_111, "050471"),
        (1_234_567_890, "005924"),
        (2_000_000_000, "279037"),
        (20_000_000_000, "353130"),
    ] {
        assert_eq!(do_totp_generate(RFC6238, time, 30)?, code);
        let args = [text(RFC6238), Value::Int(time as i64)];
        assert_eq!(answer("totp_generate", &args)?, code);
        assert!(do_totp_verify(RFC6238, code, time, 30)?);
        assert!(do_totp_verify(RFC6238, &format!(" {code}\n"), time, 30)?);
    }
    // The period divides the time: 119 s is step 1 of 60 s.
    assert_eq!(do_totp_generate(RFC6238, 119, 60)?, "287082");
    assert!(do_totp_generate("", 59, 30).is_err());
    Ok(())
}

#[test]
fn totp_accepts_one_step_either_side_and_no_other() -> Outcome {
    let now = 1_111_111_111u64;
    for (shift, accepted) in [(-2i64, false), (-1, true), (0, true), (1, true), (2, false)] {
        let at = now.saturating_add_signed(shift * 30);
        let code = do_totp_generate(RFC6238, at, 30)?;
        assert_eq!(
            do_totp_verify(RFC6238, &code, now, 30)?,
            accepted,
            "{shift}"
        );
        assert_eq!(
            do_totp_step(RFC6238, &code, now, 30)?,
            accepted.then_some(at / 30)
        );
    }
    for wrong in ["", "28708", "2870822", "28708a", "٢87082"] {
        assert!(do_totp_verify(RFC6238, wrong, 59, 30).is_err(), "{wrong:?}");
        assert_eq!(do_totp_step(RFC6238, wrong, 59, 30)?, None, "{wrong:?}");
    }
    assert!(!do_totp_verify(RFC6238, "000000", 59, 30)?);
    Ok(())
}

#[test]
fn the_totp_builtins_read_their_time_and_period() -> Outcome {
    let (secret, code) = (text(RFC6238), text("287082"));
    let at = |t: i64, p: i64| [secret.clone(), code.clone(), Value::Int(t), Value::Int(p)];
    assert_eq!(answer("totp_verify", &at(59, 30))?, "true");
    assert_eq!(answer("totp_verify", &at(119, 60))?, "true");
    assert_eq!(answer("totp_verify", &at(590, 30))?, "false");
    assert_eq!(answer("totp_step", &at(59, 30))?, "1");
    assert_eq!(answer("totp_step", &at(119, 60))?, "1");
    assert_eq!(answer("totp_step", &at(590, 30))?, "null");
    assert_eq!(answer("totp_step", &at(0, 30))?, "1");
    assert_eq!(answer("totp_step", &at(59, 1))?, "null");
    assert_eq!(
        answer("totp_step", &[secret.clone(), Value::Int(1)])?,
        "null"
    );
    // Without a time, now: a code just made is accepted, at 30 s.
    let code = text(&answer("totp_generate", std::slice::from_ref(&secret))?);
    assert_eq!(
        answer("totp_verify", &[secret.clone(), code.clone()])?,
        "true"
    );
    assert_ne!(
        answer("totp_step", &[secret.clone(), code.clone()])?,
        "null"
    );
    for name in ["totp_verify", "totp_step"] {
        for period in [0, -30, 1 << 33] {
            let message = refusal(name, &at(59, period));
            assert!(message.contains("period must be positive"), "{message}");
        }
        let message = refusal(name, &at(-1, 30));
        assert!(message.contains("must not be negative"), "{message}");
        let args = [secret.clone(), code.clone(), text("59")];
        assert!(refusal(name, &args).contains("Int time"));
        let args = [secret.clone(), code.clone(), Value::Int(1), text("30")];
        assert!(refusal(name, &args).contains("Int period"));
    }
    Ok(())
}

#[test]
fn a_totp_uri_names_its_account_issuer_and_period() -> Outcome {
    let tail = "?secret=S&algorithm=SHA1&digits=6&period=";
    let uri = |args: &[Value]| answer("totp_uri", args);
    let (s, a, i) = (text("S"), text("a b"), text("I:I"));
    assert_eq!(
        uri(std::slice::from_ref(&s))?,
        format!("otpauth://totp/{tail}30")
    );
    assert_eq!(
        uri(&[s.clone(), a.clone()])?,
        format!("otpauth://totp/a%20b{tail}30")
    );
    assert_eq!(
        uri(&[s.clone(), a.clone(), i.clone(), Value::Int(60)])?,
        format!("otpauth://totp/I%3AI:a%20b{tail}60&issuer=I%3AI")
    );
    assert_eq!(
        uri(&[s.clone(), Value::Null, i.clone()])?,
        format!("otpauth://totp/I%3AI{tail}30&issuer=I%3AI")
    );
    assert_eq!(
        uri(&[s.clone(), a.clone(), Value::Null, Value::Int(1)])?,
        format!("otpauth://totp/a%20b{tail}1")
    );
    for bad in [
        vec![s.clone(), Value::Int(1)],
        vec![s.clone(), a.clone(), Value::Int(1)],
        vec![s.clone(), a.clone(), i.clone(), Value::Int(0)],
        vec![s, a, i, Value::Int(-1)],
    ] {
        assert!(call("totp_uri", &bad).is_err());
    }
    Ok(())
}

#[test]
fn a_builtin_refuses_an_argument_too_many_or_too_few() {
    let s = text("00");
    for (name, least, most) in [
        ("hmac", 2, 3),
        ("totp_generate", 1, 3),
        ("totp_verify", 2, 4),
        ("totp_step", 2, 4),
        ("totp_uri", 1, 4),
        ("pkcs1_pad", 2, 3),
    ] {
        for count in [0, least - 1, most + 1, most + 2] {
            let message = refusal(name, &vec![s.clone(); count]);
            assert!(message.contains(&format!("got {count}")), "{message}");
        }
        for count in [least, most] {
            let message = refusal(name, &vec![s.clone(); count]);
            assert!(!message.contains(&format!("got {count}")), "{message}");
        }
    }
}

#[test]
fn x25519_clamps_and_refuses_other_lengths() -> Outcome {
    let public = "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a";
    let bob = "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f";
    let shared = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";
    for prefix in ["", "::"] {
        let of = |name: &str, args: &[&str]| {
            let args: Vec<Value> = args.iter().map(|a| text(a)).collect();
            call(&format!("{prefix}{name}"), &args).map(|v| v.to_string())
        };
        assert_eq!(of("x25519_public_key", &[ALICE])?, public);
        assert_eq!(of("x25519_shared_secret", &[ALICE, bob])?, shared);
        for (name, args) in [
            ("x25519_public_key", vec!["abcd"]),
            ("x25519_shared_secret", vec!["abcd", bob]),
            ("x25519_shared_secret", vec![ALICE, "abcd"]),
        ] {
            let message = of(name, &args).err().unwrap_or_default();
            assert!(message.contains("must be 32 bytes, got 4"), "{message}");
        }
        let zero = "00".repeat(32);
        let message = of("x25519_shared_secret", &[ALICE, &zero]).err();
        assert!(message.unwrap_or_default().contains("small-order"));
    }
    for args in [["abcd", ALICE], [ALICE, "abcd"]] {
        assert!(refusal("::x25519", &args.map(text)).contains("got 4"));
    }
    // A key pair is already clamped, and its halves belong together.
    for _ in 0..20 {
        let (private, public) = do_x25519_keypair();
        let key = hex_to_bytes(&private)?;
        assert_eq!((key[0] & 7, key[31] & 192), (0, 64));
        assert_eq!(answer("x25519_public_key", &[text(&private)])?, public);
    }
    // The bits that clamping keeps are random ones.
    let first: std::collections::HashSet<(u8, u8)> = (0..40)
        .filter_map(|_| hex_to_bytes(&do_x25519_keypair().0).ok())
        .map(|key| (key[0], key[31]))
        .collect();
    assert!(first.len() > 30, "{first:?}");
    Ok(())
}

#[test]
fn an_ed25519_public_key_is_rfc_8032s() -> Outcome {
    for (seed, public) in [
        (
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        ),
        (
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
        ),
    ] {
        let seed = x25519_bytes(&text(seed), "x", "seed")?;
        assert_eq!(bytes_to_hex(&ed25519_public_key(&seed)), public);
    }
    let (private, public) = do_ed25519_keypair();
    let seed = x25519_bytes(&text(&private), "x", "seed")?;
    assert_eq!(bytes_to_hex(&ed25519_public_key(&seed)), public);
    assert_ne!(do_ed25519_keypair().0, private);
    Ok(())
}

#[test]
fn modexp_holds_at_its_limits() -> Outcome {
    let wide = |bits: usize| vec![0xffu8; bits / 8];
    let modulus = wide(8192);
    assert_eq!(do_modexp(&wide(16384), &[1], &modulus)?.len(), 1024);
    assert_eq!(do_modexp(&[3], &wide(8192), &[7])?, [6]);
    let over = |bits: usize| [vec![1u8], wide(bits)].concat();
    assert!(do_modexp(&over(16384), &[1], &modulus).is_err());
    assert!(do_modexp(&[1], &over(8192), &[7]).is_err());
    assert!(do_modexp(&[1], &[1], &over(8192)).is_err());
    // Padded to the modulus, and not past it.
    assert_eq!(do_modexp(&[2], &[1], &[1, 0, 1])?, [0, 0, 2]);
    assert_eq!(do_modexp(&[1, 0], &[1], &[1, 1])?, [1, 0]);
    Ok(())
}

#[test]
fn pkcs1_padding_holds_at_its_limits() -> Outcome {
    for block_type in [1, 2] {
        // The most data a key of 20 octets takes is 9.
        for len in [0, 1, 9] {
            let data = vec![7u8; len];
            let em = do_pkcs1_pad(&data, 20, block_type)?;
            assert_eq!((em.len(), em[0], em[1]), (20, 0, block_type));
            assert_eq!(do_pkcs1_unpad(&em)?, data);
        }
        assert!(do_pkcs1_pad(&[7; 10], 20, block_type).is_err());
        assert_eq!(do_pkcs1_pad(&[], 11, block_type)?.len(), 11);
        assert!(do_pkcs1_pad(&[], 10, block_type).is_err());
    }
    assert!(do_pkcs1_pad(&[], 11, 3).is_err());
    let em = |ps: usize| [vec![0, 1], vec![0xff; ps], vec![0, 9, 9, 9]].concat();
    assert_eq!(do_pkcs1_unpad(&em(8))?, [9, 9, 9]);
    assert!(do_pkcs1_unpad(&em(7)).is_err());
    let short = [vec![0u8, 1], vec![0xff; 8]].concat();
    assert!(do_pkcs1_unpad(&short).is_err());
    let least = [vec![0u8, 1], vec![0xff; 8], vec![0]].concat();
    assert_eq!(do_pkcs1_unpad(&least)?, Vec::<u8>::new());
    for (at, value) in [(0, 1), (1, 3), (1, 0), (5, 0xfe)] {
        let mut wrong = em(8);
        wrong[at] = value;
        assert!(do_pkcs1_unpad(&wrong).is_err(), "{at} {value}");
    }
    let pad = |size: i64| [text("ab"), Value::Int(size)];
    assert_eq!(answer("pkcs1_pad", &pad(12))?, "0001ffffffffffffffff00ab");
    for size in [0, -1] {
        assert!(refusal("pkcs1_pad", &pad(size)).contains("must be positive"));
    }
    assert!(refusal("pkcs1_pad", &pad(1)).contains("too small"));
    Ok(())
}

#[test]
fn a_sealed_value_holds_at_the_length_of_its_nonce() -> Outcome {
    let key = derive_aes_key(b"k");
    assert_eq!(
        bytes_to_hex(&key),
        "8254c329a92850f6d539dd376f4816ee2764517da5e0235514af433164480d7a"
    );
    let sealed = aes_encrypt_bytes_aad(b"", &key, b"aad")?;
    assert_eq!(sealed.len(), 12 + 16);
    assert_eq!(aes_decrypt_bytes_aad(&sealed, &key, b"aad")?, b"");
    assert!(aes_decrypt_bytes_aad(&sealed, &key, b"other").is_err());
    let message = |data: &[u8]| {
        aes_decrypt_bytes_aad(data, &key, b"")
            .err()
            .unwrap_or_default()
    };
    assert_eq!(message(&[0; 11]), "ciphertext too short");
    assert!(message(&[0; 12]).contains("wrong key or corrupt"));
    Ok(())
}

#[test]
fn a_bundle_key_is_argon2id_at_64_mib() -> Outcome {
    let key = derive_bundle_key(b"passphrase", &[7; 16])?;
    let params = Params::new(65536, 3, 4, Some(32)).map_err(|e| e.to_string())?;
    let mut expected = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(b"passphrase", &[7; 16], &mut expected)
        .map_err(|e| e.to_string())?;
    assert_eq!(key, expected);
    assert_ne!(bundle_salt(), bundle_salt());
    Ok(())
}

#[test]
fn a_password_hash_verifies_at_the_full_cost() -> Outcome {
    if !is_child() {
        for fast in ["", "0", "yes"] {
            in_child(
                "a_password_hash_verifies_at_the_full_cost",
                &[("SOLI_ARGON2_FAST", fast)],
            )?;
        }
        return Ok(());
    }
    let hash = do_argon2_hash(b"correct horse")?;
    assert!(
        hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "{hash}"
    );
    assert!(do_argon2_verify(b"correct horse", &hash)?);
    assert!(!do_argon2_verify(b"correct hors", &hash)?);
    assert_ne!(hash, do_argon2_hash(b"correct horse")?);
    Ok(())
}

#[test]
fn the_fast_profile_is_the_weak_one_and_still_argon2id() -> Outcome {
    if !is_child() {
        for fast in ["1", "true"] {
            in_child(
                "the_fast_profile_is_the_weak_one_and_still_argon2id",
                &[("SOLI_ARGON2_FAST", fast)],
            )?;
        }
        return Ok(());
    }
    let hash = do_argon2_hash(b"fixture")?;
    assert!(hash.starts_with("$argon2id$v=19$m=4096,t=1,p=1$"), "{hash}");
    assert!(do_argon2_verify(b"fixture", &hash)?);
    Ok(())
}

#[test]
fn a_key_is_the_one_given_or_the_one_of_the_environment() -> Outcome {
    if !is_child() {
        for key in ["", "of-the-environment"] {
            in_child(
                "a_key_is_the_one_given_or_the_one_of_the_environment",
                &[("SOLI_ENCRYPTION_KEY", key)],
            )?;
        }
        return Ok(());
    }
    assert_eq!(resolve_aes_key(Some("given"))?, derive_aes_key(b"given"));
    if var("SOLI_ENCRYPTION_KEY").is_empty() {
        for missing in [None, Some("")] {
            assert!(resolve_aes_key(missing).is_err(), "{missing:?}");
        }
        assert!(encrypt_field("x", "a.b").is_err());
        assert!(decrypt_field("x", "a.b").is_err());
        return Ok(());
    }
    let key = derive_aes_key(b"of-the-environment");
    assert_eq!(resolve_aes_key(None)?, key);
    assert_eq!(resolve_aes_key(Some(""))?, key);
    let sealed = encrypt_field("secret", "users.ssn")?;
    assert_eq!(decrypt_field(&sealed, "users.ssn")?, "secret");
    assert_eq!(open_field(&sealed, "users.ssn", &key)?, "secret");
    assert!(open_field(&sealed, "users.ssn", &derive_aes_key(b"given")).is_err());
    Ok(())
}

#[test]
fn the_blob_keyring_is_the_current_key_then_the_old_ones() -> Outcome {
    use crate::blob_crypto::{keyring, open, open_with, seal, seal_with, BlobKey, DEFAULT_SEGMENT};
    if !is_child() {
        let test = "the_blob_keyring_is_the_current_key_then_the_old_ones";
        in_child(test, &[("SOLI_ENCRYPTION_KEY", "")])?;
        in_child(
            test,
            &[
                ("SOLI_ENCRYPTION_KEY", "now"),
                ("SOLI_ENCRYPTION_OLD_KEYS", " old1, ,old2,"),
            ],
        )?;
        return Ok(());
    }
    if var("SOLI_ENCRYPTION_KEY").is_empty() {
        assert!(keyring().is_err());
        assert!(seal(b"x", b"p").is_err());
        return Ok(());
    }
    let of = |material: &str| BlobKey::from_material(material.as_bytes());
    assert_eq!(keyring()?, [of("now"), of("old1"), of("old2")]);
    let sealed = seal(b"a file", b"p")?;
    assert_eq!(open(&sealed, b"p")?, b"a file");
    assert_eq!(open_with(&sealed, b"p", &[of("now")])?, b"a file");
    assert!(open(&sealed, b"other").is_err());
    let older = seal_with(b"a file", b"p", &of("old2"), DEFAULT_SEGMENT)?;
    assert_eq!(open(&older, b"p")?, b"a file");
    let unknown = seal_with(b"a file", b"p", &of("lost"), DEFAULT_SEGMENT)?;
    assert!(open(&unknown, b"p").is_err());
    Ok(())
}

/// What is not a code is refused before the secret is read.
#[test]
fn a_code_that_is_not_six_digits_matches_no_step() {
    for code in ["12345", "1234567", "12345x", "abcdef", ""] {
        assert_eq!(do_totp_step("!", code, 60, 30), Ok(None), "{code}");
    }
    assert!(do_totp_step("!", "123456", 60, 30).is_err());
}

/// Copied to another field or table, a value does not open; one written by
/// 3.7.5 or earlier opens anywhere, as it did.
#[test]
fn a_field_value_opens_only_where_it_was_written() -> Result<(), String> {
    let key = derive_aes_key(b"k");
    let sealed = seal_field("secret", "users.ssn", &key)?;
    assert!(sealed.starts_with("soli2:"), "{sealed}");
    assert_eq!(open_field(&sealed, "users.ssn", &key)?, "secret");
    for elsewhere in ["users.bio", "admins.ssn", "users.ssn ", ""] {
        assert!(open_field(&sealed, elsewhere, &key).is_err(), "{elsewhere}");
    }
    // Without its prefix it is not taken for an old value.
    assert!(open_field(&sealed["soli2:".len()..], "users.ssn", &key).is_err());
    let told = aes_decrypt(&sealed, &key).err().unwrap_or_default();
    assert!(told.contains("Crypto.decrypt_field"), "{told}");
    let old = aes_encrypt("secret", &key)?;
    assert_eq!(open_field(&old, "users.bio", &key)?, "secret");
    Ok(())
}
