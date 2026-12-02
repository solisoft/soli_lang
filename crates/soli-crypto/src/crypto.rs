//! Cryptographic built-in functions and Crypto class.

use soli_core::interpreter::call_shape::CallShape;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use aes_gcm::{aead::Aead, Aes256Gcm, Nonce};
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Algorithm, Argon2, Params, Version,
};
use base64::Engine as _;
use curve25519_dalek::edwards::EdwardsPoint;
use curve25519_dalek::scalar::Scalar;
use hmac::{Hmac, Mac};
use md5::Md5;
use num_bigint::BigUint;
use rand_core::RngCore;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

use soli_core::interpreter::environment::Environment;
use soli_core::interpreter::value::{hash_from_pairs, Class, HashKey, NativeFunction, Value};

use super::args::value_to_raw_bytes;
use super::hex::{encode as bytes_to_hex, HexError};

const X25519_PRIVATE_KEY_LENGTH: usize = 32;
const X25519_PUBLIC_KEY_LENGTH: usize = 32;

/// The X25519 basepoint (9 in Montgomery form)
const X25519_BASEPOINT_BYTES: [u8; 32] = [
    9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

/// Helper to convert hex string to bytes
fn hex_to_bytes(hex: &str) -> Result<Vec<u8>, String> {
    super::hex::decode(hex).map_err(|e| match e {
        HexError::OddLength => "Invalid hex string: odd length".to_string(),
        HexError::InvalidPair(pair) => format!("Invalid hex byte: {}", pair),
    })
}

/// Helper to convert Value to bytes
fn value_to_bytes(value: &Value) -> Result<Vec<u8>, String> {
    match value {
        Value::String(s) => {
            if s.len() == X25519_PRIVATE_KEY_LENGTH * 2 && s.chars().all(|c| c.is_ascii_hexdigit())
            {
                hex_to_bytes(s)
            } else {
                Ok(s.as_bytes().to_vec())
            }
        }
        Value::Array(arr) => arr
            .borrow()
            .iter()
            .map(|v| match v {
                Value::Int(n) if (0..=255).contains(n) => Ok(*n as u8),
                Value::Int(n) => Err(format!("byte value {} out of range", n)),
                other => Err(format!("expected byte, got {}", other.type_name())),
            })
            .collect(),
        other => Err(format!(
            "expected string or array, got {}",
            other.type_name()
        )),
    }
}

/// Helper to convert bytes to Value (returns hex string)
fn bytes_to_value(bytes: &[u8]) -> Value {
    Value::String(bytes_to_hex(bytes).into())
}

/// Perform X25519 scalar multiplication (Montgomery curve).
///
/// SEC-088: previously this routed through `MontgomeryPoint::to_edwards(0).unwrap()`,
/// which panicked for any 32-byte point that didn't decode to an Edwards
/// point with sign bit 0 — including small-order, low-bit, and
/// adversarial inputs. The unwind would crash the request-handling
/// thread, giving any controller that does X25519 key agreement against
/// untrusted clients a cheap DoS primitive. Multiplying directly on the
/// Montgomery curve via `MontgomeryPoint * Scalar` is total over all
/// 32-byte points: no panic for any input. Callers that derive a shared
/// secret should additionally reject the all-zero output (small-order
/// peer keys) — that check lives at the call site so public-key
/// derivation against the standard basepoint stays unrestricted.
fn x25519_scalar_mult(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    use curve25519_dalek::montgomery::MontgomeryPoint;

    // RFC 7748: the scalar is clamped and used as it is. Reduced modulo the
    // group order, as it was, it gave another point than every other
    // implementation for a key that was not clamped, or a point with a
    // small-order part.
    MontgomeryPoint(*point).mul_clamped(*scalar).0
}

/// SEC-088: per RFC 7748 §6.1 / §6.2, an X25519 shared secret of all
/// zeros means the peer public key was a small-order point — accepting
/// it lets an attacker downgrade the shared secret to a known constant.
/// Used by the shared-secret entry points; not by public-key derivation
/// (which always multiplies by the well-formed standard basepoint and
/// can't produce an all-zero result for any clamped scalar).
fn x25519_is_small_order_output(shared: &[u8; 32]) -> bool {
    shared.iter().all(|&b| b == 0)
}

// ============================================================================
// Hash Functions Implementation
// ============================================================================

pub fn do_sha256(data: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data.as_bytes());
    bytes_to_hex(&hasher.finalize())
}

fn do_sha512(data: &str) -> String {
    let mut hasher = Sha512::new();
    hasher.update(data.as_bytes());
    bytes_to_hex(&hasher.finalize())
}

fn do_md5(data: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(data.as_bytes());
    bytes_to_hex(&hasher.finalize())
}

/// Render a hash key as its canonical string form (used to sort object keys
/// deterministically before hashing).
fn hashkey_to_canonical_string(key: &HashKey) -> String {
    match key {
        HashKey::String(s) | HashKey::Symbol(s) => s.to_string(),
        HashKey::Int(i) => i.to_string(),
        HashKey::Bool(b) => b.to_string(),
        HashKey::Null => "null".to_string(),
        HashKey::Decimal(d) => d.to_string(),
        HashKey::ValueObject(key) => key.to_value().to_string(),
    }
}

/// Serialize a value to canonical JSON — object keys sorted lexicographically,
/// recursively — so the same logical content always yields the same bytes (and
/// therefore the same hash). Only JSON-shaped values are supported; opaque
/// runtime values (functions, instances, futures, …) are rejected.
pub fn canonical_json_into(value: &Value, out: &mut String) -> Result<(), String> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Int(i) => out.push_str(&i.to_string()),
        Value::Float(f) => {
            if !f.is_finite() {
                return Err("Crypto.canonical_json(): NaN/Infinity are not valid JSON".to_string());
            }
            out.push_str(&format!("{}", f));
        }
        Value::Decimal(d) => out.push_str(&d.to_string()),
        Value::String(s) | Value::Symbol(s) => {
            out.push_str(&serde_json::to_string(s.as_str()).map_err(|e| e.to_string())?);
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.borrow().iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical_json_into(item, out)?;
            }
            out.push(']');
        }
        Value::Hash(pairs) => {
            let pairs = pairs.borrow();
            let mut entries: Vec<(String, &Value)> = Vec::with_capacity(pairs.len());
            for (k, v) in &*pairs {
                entries.push((hashkey_to_canonical_string(k), v));
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            out.push('{');
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k.as_str()).map_err(|e| e.to_string())?);
                out.push(':');
                canonical_json_into(v, out)?;
            }
            out.push('}');
        }
        other => {
            return Err(format!(
                "Crypto.canonical_json(): cannot serialize a {} value",
                other.type_name()
            ));
        }
    }
    Ok(())
}

/// Merkle root over a list of hex leaf hashes. Nodes are combined pairwise as
/// `sha256(left_hex ‖ right_hex)`; an odd node is paired with itself (Bitcoin
/// convention). The empty set hashes the empty string; a single leaf is its own
/// root. Deterministic and dependency-free (operates on the hex strings).
pub fn merkle_root_hex(leaves: &[String]) -> String {
    if leaves.is_empty() {
        return do_sha256("");
    }
    let mut level: Vec<String> = leaves.to_vec();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        for pair in level.chunks(2) {
            let right = if pair.len() == 2 { &pair[1] } else { &pair[0] };
            next.push(do_sha256(&format!("{}{}", pair[0], right)));
        }
        level = next;
    }
    level.into_iter().next().unwrap()
}

/// HMAC of `message` under `key` with `algorithm` (`sha1`, `sha256`,
/// `sha512`), as lowercase hex.
pub fn do_hmac(algorithm: &str, message: &[u8], key: &[u8]) -> Result<String, String> {
    let bytes = match algorithm {
        "sha256" => {
            let mut mac =
                Hmac::<Sha256>::new_from_slice(key).map_err(|e| format!("HMAC error: {}", e))?;
            mac.update(message);
            mac.finalize().into_bytes().to_vec()
        }
        "sha512" => {
            let mut mac =
                Hmac::<Sha512>::new_from_slice(key).map_err(|e| format!("HMAC error: {}", e))?;
            mac.update(message);
            mac.finalize().into_bytes().to_vec()
        }
        "sha1" => {
            let mut mac =
                Hmac::<Sha1>::new_from_slice(key).map_err(|e| format!("HMAC error: {}", e))?;
            mac.update(message);
            mac.finalize().into_bytes().to_vec()
        }
        other => {
            return Err(format!(
                "unsupported HMAC algorithm '{}' (expected sha1, sha256 or sha512)",
                other
            ))
        }
    };
    Ok(bytes_to_hex(&bytes))
}

fn do_hmac_sha256(message: &str, key: &str) -> Result<String, String> {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac =
        HmacSha256::new_from_slice(key.as_bytes()).map_err(|e| format!("HMAC error: {}", e))?;
    mac.update(message.as_bytes());
    Ok(bytes_to_hex(&mac.finalize().into_bytes()))
}

/// Raw-bytes HMAC-SHA256 (the builtin above returns hex). Used by the signed
/// cookie jar, whose wire format carries the MAC base64url-encoded.
pub fn hmac_sha256_bytes(message: &[u8], key: &[u8]) -> Vec<u8> {
    type HmacSha256 = Hmac<Sha256>;
    // HMAC accepts keys of any length, so new_from_slice cannot fail.
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

/// Constant-time string equality for secret values (CSRF tokens, HMACs, …).
///
/// Does **not** early-return on length mismatch — that leaks whether lengths
/// matched. Length inequality is folded into the accumulator, then every
/// byte of the longer input is walked (missing bytes of the shorter side
/// compare as `0`). Loop count still depends on `max(len_a, len_b)`, which
/// is acceptable for fixed-size tokens and preferable to a length oracle.
pub fn do_secure_compare(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    // `!=` as 0/1 so the branch is not a short-circuit on secrets.
    let mut diff: u8 = u8::from(ab.len() != bb.len());
    let max = ab.len().max(bb.len());
    let mut i = 0;
    while i < max {
        let x = ab.get(i).copied().unwrap_or(0);
        let y = bb.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
        i += 1;
    }
    diff == 0
}

/// Upper bound on a single random draw. Nothing in the token/key space needs
/// more, and a bound keeps a runaway argument from allocating unboundedly.
const MAX_RANDOM_BYTES: i64 = 1024;

/// Draw `n` cryptographically secure random bytes from the OS entropy source.
///
/// `n` is rejected at zero: an empty result silently used as a token or a key
/// is indistinguishable from a working one at the call site.
fn do_random_bytes(n: &Value, method: &str) -> Result<Vec<u8>, String> {
    let count = match n {
        Value::Int(i) if *i >= 1 && *i <= MAX_RANDOM_BYTES => *i as usize,
        Value::Int(i) => {
            return Err(format!(
                "{}() expects a byte count between 1 and {}, got {}",
                method, MAX_RANDOM_BYTES, i
            ))
        }
        other => {
            return Err(format!(
                "{}() expects int byte count, got {}",
                method,
                other.type_name()
            ))
        }
    };
    let mut bytes = vec![0u8; count];
    OsRng.fill_bytes(&mut bytes);

    Ok(bytes)
}

/// The cost a new password hash is made at.
///
/// `Argon2::default()` is the RFC 9106 profile — 19 MiB and two passes,
/// ~19 ms a hash on a developer's machine. That is the right price for a
/// real password and the wrong one for a fixture: a suite pays it twice per
/// authenticated test, once creating the user and once verifying at login.
/// Measured on one real application, 1 013 logins and as many fixture users:
/// 38 of the 106 seconds the suite took were argon2 and nothing else.
///
/// `SOLI_ARGON2_FAST=1` swaps in a deliberately weak profile. Two properties
/// make it safe to ship rather than alarming:
///
/// * It changes **hashing only**. `verify_password` reads m/t/p from the
///   stored PHC string, so a password hashed in production keeps its full
///   cost however this is set, and a fixture hashed cheaply is checked
///   cheaply without a second switch. A database may hold both.
/// * `soli test` sets it for its own process and for the servers it spawns.
///   Nothing else in the tree sets it.
///
/// It must never be set on a machine that stores real passwords: a hash made
/// under it carries its weakness for as long as it is stored.
fn argon2_hasher() -> Argon2<'static> {
    // `1` or `true`, and nothing else: `var_os(..).is_some()` would read an
    // empty `SOLI_ARGON2_FAST=` — how a shell says "off" — as on.
    static FAST: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        matches!(
            soli_platform::env::var("SOLI_ARGON2_FAST").as_deref(),
            Ok("1") | Ok("true")
        )
    });
    if !*FAST {
        return Argon2::default();
    }
    // 4 MiB and a single pass: milliseconds rather than tens of them. Still
    // a real Argon2id, so nothing downstream has to special-case the shape.
    match Params::new(4 * 1024, 1, 1, None) {
        Ok(params) => Argon2::new(Algorithm::Argon2id, Version::V0x13, params),
        // A profile the crate refuses is not worth failing a hash over.
        Err(_) => Argon2::default(),
    }
}

fn do_argon2_hash(password: &[u8]) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = argon2_hasher()
        .hash_password(password, &salt)
        .map_err(|e| format!("Failed to hash password: {}", e))?;
    Ok(hash.to_string())
}

fn do_argon2_verify(password: &[u8], hash_str: &str) -> Result<bool, String> {
    let parsed_hash =
        PasswordHash::new(hash_str).map_err(|e| format!("Invalid hash format: {}", e))?;
    let argon2 = Argon2::default();
    Ok(argon2.verify_password(password, &parsed_hash).is_ok())
}

fn do_x25519_keypair() -> (String, String) {
    let mut private_key = [0u8; X25519_PRIVATE_KEY_LENGTH];
    OsRng.fill_bytes(&mut private_key);
    private_key[0] &= 248;
    private_key[31] &= 127;
    private_key[31] |= 64;
    let public_key = x25519_scalar_mult(&private_key, &X25519_BASEPOINT_BYTES);
    (bytes_to_hex(&private_key), bytes_to_hex(&public_key))
}

fn do_ed25519_keypair() -> (String, String) {
    let mut seed = [0u8; 32];
    OsRng.fill_bytes(&mut seed);
    let scalar = Scalar::from_bytes_mod_order(seed);
    let public_key = EdwardsPoint::mul_base(&scalar).compress().to_bytes();
    (bytes_to_hex(&seed), bytes_to_hex(&public_key))
}

const BASE32_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

fn base32_decode(input: &str) -> Result<Vec<u8>, String> {
    let input = input.to_uppercase().replace('=', "");
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let mut output = Vec::with_capacity(input.len() * 5 / 8);
    let mut buffer: u64 = 0;
    let mut bits_in_buffer = 0;

    for c in input.chars() {
        let value = BASE32_ALPHABET
            .iter()
            .position(|&x| x == c as u8)
            .ok_or_else(|| format!("Invalid Base32 character: {}", c))?;
        buffer = (buffer << 5) | (value as u64);
        bits_in_buffer += 5;
        if bits_in_buffer >= 8 {
            bits_in_buffer -= 8;
            output.push((buffer >> bits_in_buffer) as u8);
            buffer &= (1 << bits_in_buffer) - 1;
        }
    }
    Ok(output)
}

fn base32_encode(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let mut buffer: u64 = 0;
    let mut bits_in_buffer = 0;
    for byte in bytes {
        buffer = (buffer << 8) | u64::from(*byte);
        bits_in_buffer += 8;
        while bits_in_buffer >= 5 {
            bits_in_buffer -= 5;
            output.push(BASE32_ALPHABET[((buffer >> bits_in_buffer) & 31) as usize] as char);
            buffer &= (1 << bits_in_buffer) - 1;
        }
    }
    if bits_in_buffer > 0 {
        output.push(BASE32_ALPHABET[((buffer << (5 - bits_in_buffer)) & 31) as usize] as char);
    }
    output
}

/// A fresh TOTP secret: 160 random bits (the size RFC 4226 recommends) as 32
/// Base32 characters.
fn do_totp_secret() -> String {
    let mut bytes = [0u8; 20];
    OsRng.fill_bytes(&mut bytes);
    base32_encode(&bytes)
}

/// The time step `code` is valid for, among the current one and its two
/// neighbours, or `None`. A caller that stores the step it last accepted and
/// refuses one at or before it has replay protection.
fn do_totp_step(secret: &str, code: &str, time: u64, period: u64) -> Result<Option<u64>, String> {
    let code_str = code.trim();
    if code_str.len() != 6 || !code_str.chars().all(|c| c.is_ascii_digit()) {
        return Ok(None);
    }
    let mut found = None;
    // No early exit: every window costs the same whichever one matches.
    for window_time in [time.saturating_sub(period), time, time + period] {
        let expected = do_totp_generate(secret, window_time, period)?;
        if do_secure_compare(&expected, code_str) && found.is_none() {
            found = Some(window_time / period);
        }
    }
    Ok(found)
}

fn do_totp_generate(secret: &str, time: u64, period: u64) -> Result<String, String> {
    let secret_bytes = base32_decode(secret)?;
    if secret_bytes.is_empty() {
        return Err("Secret cannot be empty".to_string());
    }
    let counter = time / period;
    let counter_bytes = counter.to_be_bytes();

    type HmacSha1 = hmac::Hmac<Sha1>;
    let mut mac =
        HmacSha1::new_from_slice(&secret_bytes).map_err(|e| format!("HMAC error: {}", e))?;
    mac.update(&counter_bytes);
    let result = mac.finalize().into_bytes();

    let offset = (result[19] & 0x0f) as usize;
    let code = ((result[offset] & 0x7f) as u32) << 24
        | (result[offset + 1] as u32) << 16
        | (result[offset + 2] as u32) << 8
        | (result[offset + 3] as u32);
    let code = code % 1_000_000;
    Ok(format!("{:06}", code))
}

fn do_totp_verify(secret: &str, code: &str, time: u64, period: u64) -> Result<bool, String> {
    let code_str = code.trim();
    if code_str.len() != 6 || !code_str.chars().all(|c| c.is_ascii_digit()) {
        return Err("Code must be 6 digits".to_string());
    }
    let windows = [time.saturating_sub(period), time, time + period];
    for window_time in windows {
        let expected = do_totp_generate(secret, window_time, period)?;
        if do_secure_compare(&expected, code_str) {
            return Ok(true);
        }
    }
    Ok(false)
}

// ============================================================================
// RSA primitives: modular exponentiation + PKCS#1 v1.5 padding
//
// These are the low-level building blocks for RSA signing/verification and,
// together with exclusive XML C14N (see `xml_c14n.rs`), for XML-DSig /
// WS-Security. They operate on octet strings (big-endian byte arrays), the
// representation RFC 8017 (PKCS#1) calls I2OSP/OS2IP.
// ============================================================================

/// Convert a Soli value to big-endian octets for the bignum / RSA primitives.
///
/// Unlike [`value_to_bytes`], a string is **always** interpreted as hex (with
/// an optional `0x` prefix), never as raw UTF-8. These primitives work on
/// octet strings — silently treating a hex-encoded 2048-bit modulus as UTF-8
/// bytes would be a dangerous, hard-to-debug surprise.
fn value_to_octets(value: &Value, what: &str) -> Result<Vec<u8>, String> {
    match value {
        Value::String(s) => {
            let trimmed = s
                .strip_prefix("0x")
                .or_else(|| s.strip_prefix("0X"))
                .unwrap_or(s);
            hex_to_bytes(trimmed).map_err(|e| format!("{}: {}", what, e))
        }
        Value::Array(arr) => arr
            .borrow()
            .iter()
            .map(|v| match v {
                Value::Int(n) if (0..=255).contains(n) => Ok(*n as u8),
                Value::Int(n) => Err(format!("{}: byte value {} out of range 0-255", what, n)),
                other => Err(format!(
                    "{}: expected byte (Int 0-255), got {}",
                    what,
                    other.type_name()
                )),
            })
            .collect(),
        other => Err(format!(
            "{}: expected hex string or byte array, got {}",
            what,
            other.type_name()
        )),
    }
}

/// Largest modulus / exponent `Crypto.modexp` accepts, in bits.
const MODEXP_MAX_BITS: u64 = 8192;

/// Modular exponentiation `base^exp mod modulus` over big-endian octet strings.
///
/// The result is left-padded with zero octets to the modulus length `k`
/// (`k = ceil(bits(modulus) / 8)`), matching the RSA convention where a
/// signature / ciphertext is always `k` octets wide. This makes the output
/// directly composable with the PKCS#1 padding helpers.
///
/// Operands are capped at [`MODEXP_MAX_BITS`] (the base at twice that): the
/// cost of `modpow` grows with `bits(exp) · bits(modulus)²`, so an unbounded
/// call with multi-megabit operands pins a worker for minutes. 8192 bits
/// covers every RSA key size in use.
pub fn do_modexp(base: &[u8], exp: &[u8], modulus: &[u8]) -> Result<Vec<u8>, String> {
    let m = BigUint::from_bytes_be(modulus);
    if m == BigUint::from(0u32) {
        return Err("modulus must be non-zero".to_string());
    }
    let b = BigUint::from_bytes_be(base);
    let e = BigUint::from_bytes_be(exp);
    for (name, bits, cap) in [
        ("modulus", m.bits(), MODEXP_MAX_BITS),
        ("exponent", e.bits(), MODEXP_MAX_BITS),
        ("base", b.bits(), 2 * MODEXP_MAX_BITS),
    ] {
        if bits > cap {
            return Err(format!(
                "{} is {} bits, above the {}-bit limit",
                name, bits, cap
            ));
        }
    }
    let result = b.modpow(&e, &m);

    let k = (m.bits().div_ceil(8) as usize).max(1);
    let raw = result.to_bytes_be();
    if raw.len() < k {
        let mut padded = vec![0u8; k - raw.len()];
        padded.extend_from_slice(&raw);
        Ok(padded)
    } else {
        // `result < modulus`, so `raw` can never be wider than `k`.
        Ok(raw)
    }
}

/// PKCS#1 v1.5 padding (RFC 8017 §7.2.1 / §9.2): `EM = 0x00 || BT || PS || 0x00 || data`.
///
/// `block_type` 1 (signatures) fills `PS` with `0xFF`; block type 2
/// (encryption) fills it with random non-zero octets. `PS` is always at least
/// 8 octets, so `data` must be at most `k - 11` octets long.
pub fn do_pkcs1_pad(data: &[u8], k: usize, block_type: u8) -> Result<Vec<u8>, String> {
    if k < 11 {
        return Err(format!(
            "key size {} too small for PKCS#1 v1.5 padding (need >= 11)",
            k
        ));
    }
    if data.len() > k - 11 {
        return Err(format!(
            "data length {} too long for key size {} (max {} octets)",
            data.len(),
            k,
            k - 11
        ));
    }
    let ps_len = k - 3 - data.len(); // >= 8, guaranteed by the check above
    let mut em = Vec::with_capacity(k);
    em.push(0x00);
    em.push(block_type);
    match block_type {
        1 => em.resize(em.len() + ps_len, 0xFFu8),
        2 => {
            // Random *non-zero* padding so the 0x00 separator is unambiguous.
            let mut written = 0;
            while written < ps_len {
                let mut b = [0u8; 1];
                OsRng.fill_bytes(&mut b);
                if b[0] != 0 {
                    em.push(b[0]);
                    written += 1;
                }
            }
        }
        other => {
            return Err(format!(
                "unsupported block type {} (use 1 for signatures, 2 for encryption)",
                other
            ))
        }
    }
    em.push(0x00);
    em.extend_from_slice(data);
    Ok(em)
}

/// Strip PKCS#1 v1.5 padding, returning the embedded data octets. Validates the
/// `0x00 || BT` prefix, the minimum 8-octet padding string, and (for block
/// type 1) that every padding octet is `0xFF`.
///
/// SECURITY: this validation is intentionally simple and is NOT constant-time —
/// distinct error messages and early returns reveal where the padding failed.
/// That is safe for its primary use (block type 1, RSA *signature*
/// verification, where the input is public). It is NOT safe as an RSA
/// *decryption* unpadding step (block type 2): exposing the pass/fail (or
/// distinct errors) to a remote party is a Bleichenbacher padding oracle.
/// If you build PKCS#1 v1.5 decryption on top of this, do not surface the
/// result — treat any failure as a generic decryption error and prefer
/// RSA-OAEP.
fn do_pkcs1_unpad(em: &[u8]) -> Result<Vec<u8>, String> {
    if em.len() < 11 {
        return Err("encoded message too short (need >= 11 octets)".to_string());
    }
    if em[0] != 0x00 {
        return Err(format!("first octet is 0x{:02x}, expected 0x00", em[0]));
    }
    let block_type = em[1];
    if block_type != 0x01 && block_type != 0x02 {
        return Err(format!(
            "unsupported block type 0x{:02x} (expected 0x01 or 0x02)",
            block_type
        ));
    }
    let mut sep = None;
    for (i, &b) in em.iter().enumerate().skip(2) {
        if b == 0x00 {
            sep = Some(i);
            break;
        }
        if block_type == 0x01 && b != 0xFF {
            return Err("block type 1 padding octet is not 0xFF".to_string());
        }
    }
    let sep = sep.ok_or("missing 0x00 separator after padding string")?;
    // PS must be >= 8 octets: separator index >= 2 + 8 = 10.
    if sep < 10 {
        return Err("padding string shorter than 8 octets".to_string());
    }
    Ok(em[sep + 1..].to_vec())
}

// ---------------------------------------------------------------------------
// Symmetric encryption (AES-256-GCM) — Crypto.encrypt/decrypt + model field
// encryption (see model `encrypts`). Output is base64(nonce ‖ ciphertext+tag).
// ---------------------------------------------------------------------------

/// Normalize arbitrary key material to a 32-byte AES key by SHA-256.
///
/// SECURITY: SHA-256 is a fast, unsalted hash — it is a KEY *normalizer*, not a
/// password KDF. `SOLI_ENCRYPTION_KEY` (and any explicit key) MUST therefore be
/// high-entropy material (e.g. 32 random bytes, hex/base64-encoded), NOT a
/// human-memorable passphrase: a low-entropy passphrase here is brute-forceable.
/// We deliberately do NOT switch to Argon2/PBKDF2: this hash defines the
/// at-rest key, so changing it would make every previously-encrypted value
/// (model `encrypts` fields, sealed bundles) permanently undecryptable. Enforce
/// key entropy operationally instead. See the docs for key-generation guidance.
/// The key of an encrypted bundle, stretched from its key material with
/// Argon2id — RFC 9106's second recommended option: 64 MiB, three passes,
/// four lanes — and a salt stored in the bundle. Paid once per process, at
/// start, against someone who pays it per guess. One SHA-256 of the material ([`derive_aes_key`]) is right
/// for a random key and wrong for a passphrase — a bundle is a file someone
/// may hold a copy of and try passphrases against at billions a second.
pub fn derive_bundle_key(material: &[u8], salt: &[u8]) -> Result<[u8; 32], String> {
    let params = Params::new(64 * 1024, 3, 4, Some(32))
        .map_err(|e| format!("bundle key derivation: {e}"))?;
    let mut key = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(material, salt, &mut key)
        .map_err(|e| format!("bundle key derivation: {e}"))?;
    Ok(key)
}

/// A fresh random salt for [`derive_bundle_key`].
pub fn bundle_salt() -> [u8; 16] {
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    salt
}

pub fn derive_aes_key(material: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(material);
    hasher.finalize().into()
}

/// Resolve the encryption key: an explicit string, else `SOLI_ENCRYPTION_KEY`.
fn resolve_aes_key(explicit: Option<&str>) -> Result<[u8; 32], String> {
    let material = match explicit {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => soli_platform::env::var("SOLI_ENCRYPTION_KEY")
            .ok()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "no encryption key: pass one or set SOLI_ENCRYPTION_KEY".to_string())?,
    };
    Ok(derive_aes_key(material.as_bytes()))
}

/// Encrypt raw bytes: returns `nonce[12] ‖ ciphertext+tag`. Binary twin of
/// `aes_encrypt`, shared with the encrypted-bundle container (`src/bundle.rs`).
pub fn aes_encrypt_bytes(plaintext: &[u8], key: &[u8; 32]) -> Result<Vec<u8>, String> {
    // Zero-length AAD is byte-identical to no AAD in GCM, so every existing
    // sealed value (sessions, bundles, model fields) stays decryptable.
    aes_encrypt_bytes_aad(plaintext, key, b"")
}

/// Decrypt `nonce[12] ‖ ciphertext+tag`. Binary twin of `aes_decrypt`.
pub fn aes_decrypt_bytes(data: &[u8], key: &[u8; 32]) -> Result<Vec<u8>, String> {
    aes_decrypt_bytes_aad(data, key, b"")
}

/// Encrypt raw bytes with additional authenticated data bound into the GCM
/// tag. The AAD is not stored in the output — the caller must supply the same
/// bytes to decrypt, which is what makes it a purpose binding (see the cookie
/// jar, which binds the cookie name so sealed values can't be swapped between
/// cookies).
pub fn aes_encrypt_bytes_aad(
    plaintext: &[u8],
    key: &[u8; 32],
    aad: &[u8],
) -> Result<Vec<u8>, String> {
    // Fully-qualified: `hmac::Mac` is also in scope and defines new_from_slice.
    let cipher = <Aes256Gcm as aes_gcm::aead::KeyInit>::new_from_slice(key)
        .map_err(|e| format!("bad key: {e}"))?;
    let mut nonce_bytes = [0u8; 12];
    OsRng.fill_bytes(&mut nonce_bytes);
    #[allow(deprecated)]
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            aes_gcm::aead::Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|e| format!("encryption failed: {e}"))?;
    let mut out = Vec::with_capacity(12 + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Decrypt `nonce[12] ‖ ciphertext+tag`, authenticating `aad` against the tag.
pub fn aes_decrypt_bytes_aad(data: &[u8], key: &[u8; 32], aad: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 12 {
        return Err("ciphertext too short".to_string());
    }
    let (nonce_bytes, ciphertext) = data.split_at(12);
    let cipher = <Aes256Gcm as aes_gcm::aead::KeyInit>::new_from_slice(key)
        .map_err(|e| format!("bad key: {e}"))?;
    #[allow(deprecated)]
    let nonce = Nonce::from_slice(nonce_bytes);
    cipher
        .decrypt(
            nonce,
            aes_gcm::aead::Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| "decryption failed (wrong key or corrupt data)".to_string())
}

fn aes_encrypt(plaintext: &str, key: &[u8; 32]) -> Result<String, String> {
    let out = aes_encrypt_bytes(plaintext.as_bytes(), key)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(out))
}

fn aes_decrypt(encoded: &str, key: &[u8; 32]) -> Result<String, String> {
    let data = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|e| format!("invalid base64: {e}"))?;
    let plaintext = aes_decrypt_bytes(&data, key)?;
    String::from_utf8(plaintext).map_err(|e| format!("decrypted data is not UTF-8: {e}"))
}

/// Encrypt a model field value using `SOLI_ENCRYPTION_KEY`. Used by `encrypts`.
pub fn encrypt_field(plaintext: &str) -> Result<String, String> {
    aes_encrypt(plaintext, &resolve_aes_key(None)?)
}

/// Decrypt a model field value using `SOLI_ENCRYPTION_KEY`. Used by `encrypts`.
pub fn decrypt_field(ciphertext: &str) -> Result<String, String> {
    aes_decrypt(ciphertext, &resolve_aes_key(None)?)
}

/// Register cryptographic functions and Crypto class in the given environment.
pub fn register_crypto_builtins(env: &mut Environment) {
    // Build Crypto static methods
    let mut crypto_static_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();

    // Crypto.encrypt(plaintext, key?) -> String (base64 nonce‖ciphertext)
    crypto_static_methods.insert(
        "encrypt".to_string(),
        Rc::new(NativeFunction::checked(
            "Crypto.encrypt",
            CallShape::up_to(2),
            |args| {
                let plaintext = match args.first() {
                    Some(Value::String(s)) => s.to_string(),
                    _ => return Err("Crypto.encrypt(plaintext, key?) expects a string".to_string()),
                };
                let key = match args.get(1) {
                    Some(Value::String(s)) => Some(s.to_string()),
                    None | Some(Value::Null) => None,
                    Some(other) => {
                        return Err(format!(
                            "Crypto.encrypt key must be a string, got {}",
                            other.type_name()
                        ))
                    }
                };
                Ok(Value::String(
                    aes_encrypt(&plaintext, &resolve_aes_key(key.as_deref())?)?.into(),
                ))
            },
        )),
    );

    // Crypto.decrypt(ciphertext, key?) -> String
    crypto_static_methods.insert(
        "decrypt".to_string(),
        Rc::new(NativeFunction::checked(
            "Crypto.decrypt",
            CallShape::up_to(2),
            |args| {
                let ciphertext = match args.first() {
                    Some(Value::String(s)) => s.to_string(),
                    _ => {
                        return Err("Crypto.decrypt(ciphertext, key?) expects a string".to_string())
                    }
                };
                let key = match args.get(1) {
                    Some(Value::String(s)) => Some(s.to_string()),
                    None | Some(Value::Null) => None,
                    Some(other) => {
                        return Err(format!(
                            "Crypto.decrypt key must be a string, got {}",
                            other.type_name()
                        ))
                    }
                };
                Ok(Value::String(
                    aes_decrypt(&ciphertext, &resolve_aes_key(key.as_deref())?)?.into(),
                ))
            },
        )),
    );

    // Crypto.sha256(data) -> String
    crypto_static_methods.insert(
        "sha256".to_string(),
        Rc::new(NativeFunction::new("Crypto.sha256", Some(1), |args| {
            let data = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "Crypto.sha256() expects string, got {}",
                        other.type_name()
                    ))
                }
            };
            Ok(Value::String(do_sha256(&data).into()))
        })),
    );

    // Crypto.sha256_base64(b64) -> String: the SHA-256 (hex) of the *bytes* a
    // base64 string holds — what `sha256sum file` prints for a PDF, an upload
    // or an attachment, which builtins hand around as base64.
    crypto_static_methods.insert(
        "sha256_base64".to_string(),
        Rc::new(NativeFunction::new(
            "Crypto.sha256_base64",
            Some(1),
            |args| {
                let Value::String(data) = &args[0] else {
                    return Err(format!(
                        "Crypto.sha256_base64() expects a base64 string, got {}",
                        args[0].type_name()
                    ));
                };
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data.trim())
                    .map_err(|e| format!("Crypto.sha256_base64(): not valid base64: {e}"))?;
                let mut hasher = Sha256::new();
                hasher.update(&bytes);
                Ok(Value::String(bytes_to_hex(&hasher.finalize()).into()))
            },
        )),
    );

    // Crypto.sha512(data) -> String
    crypto_static_methods.insert(
        "sha512".to_string(),
        Rc::new(NativeFunction::new("Crypto.sha512", Some(1), |args| {
            let data = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "Crypto.sha512() expects string, got {}",
                        other.type_name()
                    ))
                }
            };
            Ok(Value::String(do_sha512(&data).into()))
        })),
    );

    // Crypto.canonical_json(value) -> String
    // Deterministic JSON (recursively sorted object keys) for stable hashing —
    // the building block for tamper-evident hash-chained ledgers.
    crypto_static_methods.insert(
        "canonical_json".to_string(),
        Rc::new(NativeFunction::new(
            "Crypto.canonical_json",
            Some(1),
            |args| {
                let mut out = String::new();
                canonical_json_into(&args[0], &mut out)?;
                Ok(Value::String(out.into()))
            },
        )),
    );

    // Crypto.ledger_hash(prev_hash, seq, data) -> String
    // The leaf hash of a hash-chained ledger record:
    //   sha256(prev_hash ":" seq ":" canonical_json(data)).
    // A single Rust definition shared by the Ledger chain-on-create hook and the
    // native chain verifier, so the two can never drift.
    crypto_static_methods.insert(
        "ledger_hash".to_string(),
        Rc::new(NativeFunction::new("Crypto.ledger_hash", Some(3), |args| {
            let prev = match &args[0] {
                Value::String(s) => s.to_string(),
                other => {
                    return Err(format!(
                        "Crypto.ledger_hash() prev_hash must be a string, got {}",
                        other.type_name()
                    ))
                }
            };
            let seq = match &args[1] {
                Value::Int(n) => *n,
                other => {
                    return Err(format!(
                        "Crypto.ledger_hash() seq must be an int, got {}",
                        other.type_name()
                    ))
                }
            };
            let mut canon = String::new();
            canonical_json_into(&args[2], &mut canon)?;
            Ok(Value::String(
                do_sha256(&format!("{}:{}:{}", prev, seq, canon)).into(),
            ))
        })),
    );

    // Crypto.merkle_root(hashes) -> String
    // Merkle root of an array of hex leaf hashes (single hash proving the set).
    crypto_static_methods.insert(
        "merkle_root".to_string(),
        Rc::new(NativeFunction::new("Crypto.merkle_root", Some(1), |args| {
            let arr = match &args[0] {
                Value::Array(items) => items.borrow(),
                other => {
                    return Err(format!(
                        "Crypto.merkle_root() expects an array, got {}",
                        other.type_name()
                    ))
                }
            };
            let mut leaves: Vec<String> = Vec::with_capacity(arr.len());
            for item in arr.iter() {
                match item {
                    Value::String(s) => leaves.push(s.to_string()),
                    other => {
                        return Err(format!(
                            "Crypto.merkle_root() expects an array of hex-string hashes, got a {}",
                            other.type_name()
                        ))
                    }
                }
            }
            Ok(Value::String(merkle_root_hex(&leaves).into()))
        })),
    );

    // Crypto.md5(data) -> String
    crypto_static_methods.insert(
        "md5".to_string(),
        Rc::new(NativeFunction::new("Crypto.md5", Some(1), |args| {
            let data = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "Crypto.md5() expects string, got {}",
                        other.type_name()
                    ))
                }
            };
            Ok(Value::String(do_md5(&data).into()))
        })),
    );

    // Crypto.hmac(message, key, algorithm?) -> String (hex). `key` and
    // `message` are strings or byte arrays; `algorithm` is "sha256" (default),
    // "sha512" or "sha1".
    crypto_static_methods.insert(
        "hmac".to_string(),
        Rc::new(NativeFunction::new("Crypto.hmac", None, |args| {
            if args.len() < 2 || args.len() > 3 {
                return Err(format!(
                    "Crypto.hmac() expects 2-3 arguments (message, key, algorithm?), got {}",
                    args.len()
                ));
            }
            let message = value_to_raw_bytes(&args[0], "Crypto.hmac() message")?;
            let key = value_to_raw_bytes(&args[1], "Crypto.hmac() key")?;
            let algorithm = match args.get(2) {
                None | Some(Value::Null) => "sha256".to_string(),
                Some(Value::String(s)) => s.to_lowercase().to_string(),
                Some(other) => {
                    return Err(format!(
                        "Crypto.hmac() expects string algorithm, got {}",
                        other.type_name()
                    ))
                }
            };
            let result =
                do_hmac(&algorithm, &message, &key).map_err(|e| format!("Crypto.hmac(): {}", e))?;
            Ok(Value::String(result.into()))
        })),
    );

    // Crypto.sha1(data) -> String (hex). For protocols that still mandate it
    // (RSA-SHA1 signatures from payment gateways); prefer sha256 otherwise.
    crypto_static_methods.insert(
        "sha1".to_string(),
        Rc::new(NativeFunction::new("Crypto.sha1", Some(1), |args| {
            let data = value_to_raw_bytes(&args[0], "Crypto.sha1() data")?;
            let mut hasher = Sha1::new();
            hasher.update(&data);
            Ok(Value::String(bytes_to_hex(&hasher.finalize()).into()))
        })),
    );

    // Crypto.secure_compare(a, b) -> Bool — constant-time string equality
    crypto_static_methods.insert(
        "secure_compare".to_string(),
        Rc::new(NativeFunction::new(
            "Crypto.secure_compare",
            Some(2),
            |args| {
                let a = match &args[0] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "Crypto.secure_compare() expects string, got {}",
                            other.type_name()
                        ))
                    }
                };
                let b = match &args[1] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "Crypto.secure_compare() expects string, got {}",
                            other.type_name()
                        ))
                    }
                };
                Ok(Value::Bool(do_secure_compare(&a, &b)))
            },
        )),
    );

    // Crypto.random_hex(n) -> String — `n` is a BYTE count, so the result is
    // 2n characters. Matches `openssl rand -hex 32`, which jwt_sign's own
    // error message already tells users to run for a 32-byte secret.
    crypto_static_methods.insert(
        "random_hex".to_string(),
        Rc::new(NativeFunction::new("Crypto.random_hex", Some(1), |args| {
            let bytes = do_random_bytes(&args[0], "Crypto.random_hex")?;

            Ok(Value::String(bytes_to_hex(&bytes).into()))
        })),
    );

    // Crypto.random_bytes(n) -> Array[Int]
    crypto_static_methods.insert(
        "random_bytes".to_string(),
        Rc::new(NativeFunction::new(
            "Crypto.random_bytes",
            Some(1),
            |args| {
                let bytes = do_random_bytes(&args[0], "Crypto.random_bytes")?;
                let values: Vec<Value> = bytes.iter().map(|&b| Value::Int(b as i64)).collect();

                Ok(Value::Array(Rc::new(RefCell::new(values))))
            },
        )),
    );

    // Crypto.random_token(n = 32) -> String — unpadded base64url, the form
    // OAuth/OIDC wants for authorization codes, refresh tokens, `state`,
    // `nonce` and PKCE verifiers. 32 bytes -> 43 chars -> 256 bits.
    crypto_static_methods.insert(
        "random_token".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            "Crypto.random_token",
            None,
            |args| {
                let n = args.first().cloned().unwrap_or(Value::Int(32));
                let bytes = do_random_bytes(&n, "Crypto.random_token")?;

                Ok(Value::String(
                    base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .encode(&bytes)
                        .into(),
                ))
            },
        )),
    );

    // Crypto.argon2_hash(password) -> String
    crypto_static_methods.insert(
        "argon2_hash".to_string(),
        Rc::new(NativeFunction::new("Crypto.argon2_hash", Some(1), |args| {
            let password = match &args[0] {
                Value::String(s) => s.as_bytes().to_vec(),
                other => {
                    return Err(format!(
                        "Crypto.argon2_hash() expects string, got {}",
                        other.type_name()
                    ))
                }
            };
            let hash = do_argon2_hash(&password)?;
            Ok(Value::String(hash.into()))
        })),
    );

    // Crypto.argon2_verify(password, hash) -> Bool
    crypto_static_methods.insert(
        "argon2_verify".to_string(),
        Rc::new(NativeFunction::new(
            "Crypto.argon2_verify",
            Some(2),
            |args| {
                let password = match &args[0] {
                    Value::String(s) => s.as_bytes().to_vec(),
                    other => {
                        return Err(format!(
                            "Crypto.argon2_verify() expects string password, got {}",
                            other.type_name()
                        ))
                    }
                };
                let hash = match &args[1] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "Crypto.argon2_verify() expects string hash, got {}",
                            other.type_name()
                        ))
                    }
                };
                let is_valid = do_argon2_verify(&password, &hash)?;
                Ok(Value::Bool(is_valid))
            },
        )),
    );

    // Crypto.password_hash(password) -> String (alias for argon2_hash)
    crypto_static_methods.insert(
        "password_hash".to_string(),
        Rc::new(NativeFunction::new(
            "Crypto.password_hash",
            Some(1),
            |args| {
                let password = match &args[0] {
                    Value::String(s) => s.as_bytes().to_vec(),
                    other => {
                        return Err(format!(
                            "Crypto.password_hash() expects string, got {}",
                            other.type_name()
                        ))
                    }
                };
                let hash = do_argon2_hash(&password)?;
                Ok(Value::String(hash.into()))
            },
        )),
    );

    // Crypto.password_verify(password, hash) -> Bool (alias for argon2_verify)
    crypto_static_methods.insert(
        "password_verify".to_string(),
        Rc::new(NativeFunction::new(
            "Crypto.password_verify",
            Some(2),
            |args| {
                let password = match &args[0] {
                    Value::String(s) => s.as_bytes().to_vec(),
                    other => {
                        return Err(format!(
                            "Crypto.password_verify() expects string password, got {}",
                            other.type_name()
                        ))
                    }
                };
                let hash = match &args[1] {
                    Value::String(s) => s.clone(),
                    other => {
                        return Err(format!(
                            "Crypto.password_verify() expects string hash, got {}",
                            other.type_name()
                        ))
                    }
                };
                let is_valid = do_argon2_verify(&password, &hash)?;
                Ok(Value::Bool(is_valid))
            },
        )),
    );

    // Crypto.x25519_keypair() -> {private: String, public: String}
    crypto_static_methods.insert(
        "x25519_keypair".to_string(),
        Rc::new(NativeFunction::new(
            "Crypto.x25519_keypair",
            Some(0),
            |_args| {
                let (private, public) = do_x25519_keypair();
                Ok(hash_from_pairs([
                    ("private".to_string(), Value::String(private.into())),
                    ("public".to_string(), Value::String(public.into())),
                ]))
            },
        )),
    );

    // Crypto.x25519_shared_secret(private_key, public_key) -> String
    crypto_static_methods.insert(
        "x25519_shared_secret".to_string(),
        Rc::new(NativeFunction::new(
            "Crypto.x25519_shared_secret",
            Some(2),
            |args| {
                let private_bytes = value_to_bytes(&args[0])
                    .map_err(|e| format!("Crypto.x25519_shared_secret(): {}", e))?;
                if private_bytes.len() != X25519_PRIVATE_KEY_LENGTH {
                    return Err(format!(
                        "Crypto.x25519_shared_secret(): private key must be {} bytes, got {}",
                        X25519_PRIVATE_KEY_LENGTH,
                        private_bytes.len()
                    ));
                }
                let public_bytes = value_to_bytes(&args[1])
                    .map_err(|e| format!("Crypto.x25519_shared_secret(): {}", e))?;
                if public_bytes.len() != X25519_PUBLIC_KEY_LENGTH {
                    return Err(format!(
                        "Crypto.x25519_shared_secret(): public key must be {} bytes, got {}",
                        X25519_PUBLIC_KEY_LENGTH,
                        public_bytes.len()
                    ));
                }
                let mut private_key = [0u8; X25519_PRIVATE_KEY_LENGTH];
                private_key.copy_from_slice(&private_bytes[..X25519_PRIVATE_KEY_LENGTH]);
                private_key[0] &= 248;
                private_key[31] &= 127;
                private_key[31] |= 64;
                let mut public_array = [0u8; 32];
                public_array.copy_from_slice(&public_bytes[..32]);
                let shared = x25519_scalar_mult(&private_key, &public_array);
                if x25519_is_small_order_output(&shared) {
                    return Err("Crypto.x25519_shared_secret(): invalid X25519 public key \
                         (small-order point produced an all-zero shared secret)"
                        .to_string());
                }
                Ok(bytes_to_value(&shared))
            },
        )),
    );

    // Crypto.x25519_public_key(private_key) -> String
    crypto_static_methods.insert(
        "x25519_public_key".to_string(),
        Rc::new(NativeFunction::new(
            "Crypto.x25519_public_key",
            Some(1),
            |args| {
                let private_bytes = value_to_bytes(&args[0])
                    .map_err(|e| format!("Crypto.x25519_public_key(): {}", e))?;
                if private_bytes.len() != X25519_PRIVATE_KEY_LENGTH {
                    return Err(format!(
                        "Crypto.x25519_public_key(): private key must be {} bytes, got {}",
                        X25519_PRIVATE_KEY_LENGTH,
                        private_bytes.len()
                    ));
                }
                let mut private_key = [0u8; X25519_PRIVATE_KEY_LENGTH];
                private_key.copy_from_slice(&private_bytes[..X25519_PRIVATE_KEY_LENGTH]);
                private_key[0] &= 248;
                private_key[31] &= 127;
                private_key[31] |= 64;
                let public_key = x25519_scalar_mult(&private_key, &X25519_BASEPOINT_BYTES);
                Ok(bytes_to_value(&public_key))
            },
        )),
    );

    // Crypto.ed25519_keypair() -> {private: String, public: String}
    crypto_static_methods.insert(
        "ed25519_keypair".to_string(),
        Rc::new(NativeFunction::new(
            "Crypto.ed25519_keypair",
            Some(0),
            |_args| {
                let (private, public) = do_ed25519_keypair();
                Ok(hash_from_pairs([
                    ("private".to_string(), Value::String(private.into())),
                    ("public".to_string(), Value::String(public.into())),
                ]))
            },
        )),
    );

    // Crypto.totp_generate(secret, time?, period?) -> String
    crypto_static_methods.insert(
        "totp_generate".to_string(),
        Rc::new(NativeFunction::new("Crypto.totp_generate", None, |args| {
            if args.is_empty() || args.len() > 3 {
                return Err(format!(
                    "Crypto.totp_generate() expects 1-3 arguments (secret, time?, period?), got {}",
                    args.len()
                ));
            }
            let secret = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "Crypto.totp_generate() expects string secret, got {}",
                        other.type_name()
                    ))
                }
            };
            let time = if args.len() > 1 {
                match &args[1] {
                    Value::Int(t) => *t as u64,
                    other => {
                        return Err(format!(
                            "Crypto.totp_generate() expects optional Int time, got {}",
                            other.type_name()
                        ))
                    }
                }
            } else {
                web_time::SystemTime::now()
                    .duration_since(web_time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_secs()
            };
            let period = if args.len() > 2 {
                match &args[2] {
                    Value::Int(p) => {
                        // SEC-089: reject zero / negative periods. The previous
                        // `*p as u64` cast turned 0 into a divide-by-zero panic
                        // in `do_totp_generate`, and any negative value into a
                        // huge positive `u64` via wrap-around.
                        if *p <= 0 {
                            return Err(format!(
                                "Crypto.totp_generate() period must be positive, got {}",
                                p
                            ));
                        }
                        *p as u64
                    }
                    other => {
                        return Err(format!(
                            "Crypto.totp_generate() expects optional Int period, got {}",
                            other.type_name()
                        ))
                    }
                }
            } else {
                30
            };
            let code = do_totp_generate(&secret, time, period)?;
            Ok(Value::String(code.into()))
        })),
    );

    // Crypto.totp_verify(secret, code, time?, period?) -> Bool
    crypto_static_methods.insert(
        "totp_verify".to_string(),
        Rc::new(NativeFunction::new("Crypto.totp_verify", None, |args| {
            if args.len() < 2 || args.len() > 4 {
                return Err(format!(
                    "Crypto.totp_verify() expects 2-4 arguments (secret, code, time?, period?), got {}",
                    args.len()
                ));
            }
            let secret = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "Crypto.totp_verify() expects string secret, got {}",
                        other.type_name()
                    ))
                }
            };
            let code = match &args[1] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "Crypto.totp_verify() expects string code, got {}",
                        other.type_name()
                    ))
                }
            };
            let time = if args.len() > 2 {
                match &args[2] {
                    Value::Int(t) => *t as u64,
                    other => {
                        return Err(format!(
                            "Crypto.totp_verify() expects optional Int time, got {}",
                            other.type_name()
                        ))
                    }
                }
            } else {
                web_time::SystemTime::now()
                    .duration_since(web_time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_secs()
            };
            let period = if args.len() > 3 {
                match &args[3] {
                    Value::Int(p) => {
                        // SEC-089: reject zero / negative periods (see the
                        // matching guard in Crypto.totp_generate above).
                        if *p <= 0 {
                            return Err(format!(
                                "Crypto.totp_verify() period must be positive, got {}",
                                p
                            ));
                        }
                        *p as u64
                    }
                    other => {
                        return Err(format!(
                            "Crypto.totp_verify() expects optional Int period, got {}",
                            other.type_name()
                        ))
                    }
                }
            } else {
                30
            };
            let valid = do_totp_verify(&secret, &code, time, period)?;
            Ok(Value::Bool(valid))
        })),
    );

    // Crypto.totp_secret() -> String
    crypto_static_methods.insert(
        "totp_secret".to_string(),
        Rc::new(NativeFunction::new("Crypto.totp_secret", Some(0), |_| {
            Ok(Value::String(do_totp_secret().into()))
        })),
    );

    // Crypto.totp_step(secret, code, time?, period?) -> Int | nil
    crypto_static_methods.insert(
        "totp_step".to_string(),
        Rc::new(NativeFunction::new("Crypto.totp_step", None, |args| {
            if args.len() < 2 || args.len() > 4 {
                return Err(format!(
                    "Crypto.totp_step() expects 2-4 arguments (secret, code, time?, period?), got {}",
                    args.len()
                ));
            }
            let secret = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "Crypto.totp_step() expects string secret, got {}",
                        other.type_name()
                    ))
                }
            };
            // Whatever a form sent: a code that is not a string is no code.
            let code = match &args[1] {
                Value::String(s) => s.clone(),
                _ => return Ok(Value::Null),
            };
            let time = match args.get(2) {
                Some(Value::Int(t)) if *t >= 0 => *t as u64,
                Some(other) => {
                    return Err(format!(
                        "Crypto.totp_step() expects optional non-negative Int time, got {}",
                        other.type_name()
                    ))
                }
                None => web_time::SystemTime::now()
                    .duration_since(web_time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_secs(),
            };
            let period = match args.get(3) {
                Some(Value::Int(p)) if *p > 0 => *p as u64,
                Some(_) => {
                    return Err("Crypto.totp_step() period must be a positive Int".to_string())
                }
                None => 30,
            };
            Ok(match do_totp_step(&secret, &code, time, period)? {
                Some(step) => Value::Int(step as i64),
                None => Value::Null,
            })
        })),
    );

    // Crypto.totp_uri(secret, account_name?, issuer?, period?) -> String
    crypto_static_methods.insert(
        "totp_uri".to_string(),
        Rc::new(NativeFunction::new("Crypto.totp_uri", None, |args| {
            if args.is_empty() || args.len() > 4 {
                return Err(format!(
                    "Crypto.totp_uri() expects 1-4 arguments (secret, account_name?, issuer?, period?), got {}",
                    args.len()
                ));
            }
            let secret = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "Crypto.totp_uri() expects string secret, got {}",
                        other.type_name()
                    ))
                }
            };
            let account_name = if args.len() > 1 {
                match &args[1] {
                    Value::String(s) => Some(s.clone()),
                    other if other.type_name() == "Null" => None,
                    other => {
                        return Err(format!(
                            "Crypto.totp_uri() expects optional string account_name, got {}",
                            other.type_name()
                        ))
                    }
                }
            } else {
                None
            };
            let issuer = if args.len() > 2 {
                match &args[2] {
                    Value::String(s) => Some(s.clone()),
                    other if other.type_name() == "Null" => None,
                    other => {
                        return Err(format!(
                            "Crypto.totp_uri() expects optional string issuer, got {}",
                            other.type_name()
                        ))
                    }
                }
            } else {
                None
            };
            let period = if args.len() > 3 {
                match &args[3] {
                    Value::Int(p) => *p as u32,
                    other => {
                        return Err(format!(
                            "Crypto.totp_uri() expects optional Int period, got {}",
                            other.type_name()
                        ))
                    }
                }
            } else {
                30
            };

            // Build otpauth:// URI
            // Format: otpauth://totp/ISSUER:ACCOUNT?secret=SECRET&issuer=ISSUER&algorithm=SHA1&digits=6&period=30
            let mut uri = String::from("otpauth://totp/");

            if let (Some(i), Some(a)) = (&issuer, &account_name) {
                uri.push_str(&urlencoding::encode(i));
                uri.push(':');
                uri.push_str(&urlencoding::encode(a));
            } else if let Some(a) = &account_name {
                uri.push_str(&urlencoding::encode(a));
            } else if let Some(i) = &issuer {
                uri.push_str(&urlencoding::encode(i));
            }

            uri.push_str("?secret=");
            uri.push_str(&secret);
            uri.push_str("&algorithm=SHA1&digits=6&period=");
            uri.push_str(&period.to_string());

            if let Some(i) = &issuer {
                uri.push_str("&issuer=");
                uri.push_str(&urlencoding::encode(i));
            }

            Ok(Value::String(uri.into()))
        })),
    );

    // Crypto.modexp(base, exp, modulus) -> String (big-endian hex, k octets wide)
    crypto_static_methods.insert(
        "modexp".to_string(),
        Rc::new(NativeFunction::new("Crypto.modexp", Some(3), |args| {
            let base = value_to_octets(&args[0], "Crypto.modexp() base")?;
            let exp = value_to_octets(&args[1], "Crypto.modexp() exponent")?;
            let modulus = value_to_octets(&args[2], "Crypto.modexp() modulus")?;
            let result =
                do_modexp(&base, &exp, &modulus).map_err(|e| format!("Crypto.modexp(): {}", e))?;
            Ok(Value::String(bytes_to_hex(&result).into()))
        })),
    );

    // Crypto.pkcs1_pad(data, key_size, block_type?) -> String (hex)
    crypto_static_methods.insert(
        "pkcs1_pad".to_string(),
        Rc::new(NativeFunction::new("Crypto.pkcs1_pad", None, |args| {
            if args.len() < 2 || args.len() > 3 {
                return Err(format!(
                    "Crypto.pkcs1_pad() expects 2-3 arguments (data, key_size, block_type?), got {}",
                    args.len()
                ));
            }
            let data = value_to_octets(&args[0], "Crypto.pkcs1_pad() data")?;
            let key_size = match &args[1] {
                Value::Int(n) if *n > 0 => *n as usize,
                Value::Int(n) => {
                    return Err(format!(
                        "Crypto.pkcs1_pad() key_size must be positive, got {}",
                        n
                    ))
                }
                other => {
                    return Err(format!(
                        "Crypto.pkcs1_pad() expects Int key_size, got {}",
                        other.type_name()
                    ))
                }
            };
            let block_type = if args.len() == 3 {
                match &args[2] {
                    Value::Int(t @ (1 | 2)) => *t as u8,
                    Value::Int(t) => {
                        return Err(format!(
                            "Crypto.pkcs1_pad() block_type must be 1 or 2, got {}",
                            t
                        ))
                    }
                    other => {
                        return Err(format!(
                            "Crypto.pkcs1_pad() expects Int block_type, got {}",
                            other.type_name()
                        ))
                    }
                }
            } else {
                1
            };
            let em = do_pkcs1_pad(&data, key_size, block_type)
                .map_err(|e| format!("Crypto.pkcs1_pad(): {}", e))?;
            Ok(Value::String(bytes_to_hex(&em).into()))
        })),
    );

    // Crypto.pkcs1_unpad(encoded_message) -> String (hex of the embedded data)
    crypto_static_methods.insert(
        "pkcs1_unpad".to_string(),
        Rc::new(NativeFunction::new("Crypto.pkcs1_unpad", Some(1), |args| {
            let em = value_to_octets(&args[0], "Crypto.pkcs1_unpad() encoded message")?;
            let data = do_pkcs1_unpad(&em).map_err(|e| format!("Crypto.pkcs1_unpad(): {}", e))?;
            Ok(Value::String(bytes_to_hex(&data).into()))
        })),
    );

    // Create and register the Crypto class
    let crypto_class = Class {
        name: "Crypto".to_string(),
        superclass: None,
        methods: Rc::new(RefCell::new(HashMap::new())),
        static_methods: HashMap::new(),
        native_static_methods: crypto_static_methods,
        native_methods: HashMap::new(),
        static_fields: Rc::new(RefCell::new(HashMap::new())),
        fields: HashMap::new(),
        constructor: None,
        nested_classes: Rc::new(RefCell::new(HashMap::new())),
        ..Default::default()
    };
    env.define("Crypto".to_string(), Value::Class(Rc::new(crypto_class)));

    // ========================================================================
    // Standalone functions for backward compatibility
    // ========================================================================

    // sha256(data) -> String
    env.define(
        "sha256".to_string(),
        Value::NativeFunction(NativeFunction::new("sha256", Some(1), |args| {
            let data = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "sha256() expects string, got {}",
                        other.type_name()
                    ))
                }
            };
            Ok(Value::String(do_sha256(&data).into()))
        })),
    );

    // sha512(data) -> String
    env.define(
        "sha512".to_string(),
        Value::NativeFunction(NativeFunction::new("sha512", Some(1), |args| {
            let data = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "sha512() expects string, got {}",
                        other.type_name()
                    ))
                }
            };
            Ok(Value::String(do_sha512(&data).into()))
        })),
    );

    // md5(data) -> String
    env.define(
        "md5".to_string(),
        Value::NativeFunction(NativeFunction::new("md5", Some(1), |args| {
            let data = match &args[0] {
                Value::String(s) => s.clone(),
                other => return Err(format!("md5() expects string, got {}", other.type_name())),
            };
            Ok(Value::String(do_md5(&data).into()))
        })),
    );

    // hmac(message, key) -> String
    env.define(
        "hmac".to_string(),
        Value::NativeFunction(NativeFunction::new("hmac", Some(2), |args| {
            let message = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "hmac() expects string message, got {}",
                        other.type_name()
                    ))
                }
            };
            let key = match &args[1] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "hmac() expects string key, got {}",
                        other.type_name()
                    ))
                }
            };
            let result = do_hmac_sha256(&message, &key)?;
            Ok(Value::String(result.into()))
        })),
    );

    // secure_compare(a, b) -> Bool — constant-time string equality
    env.define(
        "secure_compare".to_string(),
        Value::NativeFunction(NativeFunction::new("secure_compare", Some(2), |args| {
            let a = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "secure_compare() expects string, got {}",
                        other.type_name()
                    ))
                }
            };
            let b = match &args[1] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "secure_compare() expects string, got {}",
                        other.type_name()
                    ))
                }
            };
            Ok(Value::Bool(do_secure_compare(&a, &b)))
        })),
    );

    // argon2_hash(password) -> String
    env.define(
        "argon2_hash".to_string(),
        Value::NativeFunction(NativeFunction::new("argon2_hash", Some(1), |args| {
            let password = match &args[0] {
                Value::String(s) => s.as_bytes().to_vec(),
                other => {
                    return Err(format!(
                        "argon2_hash() expects string, got {}",
                        other.type_name()
                    ))
                }
            };
            let hash = do_argon2_hash(&password)?;
            Ok(Value::String(hash.into()))
        })),
    );

    // argon2_verify(password, hash) -> Bool
    env.define(
        "argon2_verify".to_string(),
        Value::NativeFunction(NativeFunction::new("argon2_verify", Some(2), |args| {
            let password = match &args[0] {
                Value::String(s) => s.as_bytes().to_vec(),
                other => {
                    return Err(format!(
                        "argon2_verify() expects string password, got {}",
                        other.type_name()
                    ))
                }
            };
            let hash = match &args[1] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "argon2_verify() expects string hash, got {}",
                        other.type_name()
                    ))
                }
            };
            let is_valid = do_argon2_verify(&password, &hash)?;
            Ok(Value::Bool(is_valid))
        })),
    );

    // password_hash(password) -> String
    env.define(
        "password_hash".to_string(),
        Value::NativeFunction(NativeFunction::new("password_hash", Some(1), |args| {
            let password = match &args[0] {
                Value::String(s) => s.as_bytes().to_vec(),
                other => {
                    return Err(format!(
                        "password_hash() expects string, got {}",
                        other.type_name()
                    ))
                }
            };
            let hash = do_argon2_hash(&password)?;
            Ok(Value::String(hash.into()))
        })),
    );

    // password_verify(password, hash) -> Bool
    env.define(
        "password_verify".to_string(),
        Value::NativeFunction(NativeFunction::new("password_verify", Some(2), |args| {
            let password = match &args[0] {
                Value::String(s) => s.as_bytes().to_vec(),
                other => {
                    return Err(format!(
                        "password_verify() expects string password, got {}",
                        other.type_name()
                    ))
                }
            };
            let hash = match &args[1] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "password_verify() expects string hash, got {}",
                        other.type_name()
                    ))
                }
            };
            let is_valid = do_argon2_verify(&password, &hash)?;
            Ok(Value::Bool(is_valid))
        })),
    );

    // x25519_keypair() -> {private: String, public: String}
    env.define(
        "x25519_keypair".to_string(),
        Value::NativeFunction(NativeFunction::new("x25519_keypair", Some(0), |_args| {
            let (private, public) = do_x25519_keypair();
            Ok(hash_from_pairs([
                ("private".to_string(), Value::String(private.into())),
                ("public".to_string(), Value::String(public.into())),
            ]))
        })),
    );

    // x25519_shared_secret(private_key, public_key) -> String
    env.define(
        "x25519_shared_secret".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "x25519_shared_secret",
            Some(2),
            |args| {
                let private_bytes = value_to_bytes(&args[0])
                    .map_err(|e| format!("x25519_shared_secret(): {}", e))?;
                if private_bytes.len() != X25519_PRIVATE_KEY_LENGTH {
                    return Err(format!(
                        "x25519_shared_secret(): private key must be {} bytes, got {}",
                        X25519_PRIVATE_KEY_LENGTH,
                        private_bytes.len()
                    ));
                }
                let public_bytes = value_to_bytes(&args[1])
                    .map_err(|e| format!("x25519_shared_secret(): {}", e))?;
                if public_bytes.len() != X25519_PUBLIC_KEY_LENGTH {
                    return Err(format!(
                        "x25519_shared_secret(): public key must be {} bytes, got {}",
                        X25519_PUBLIC_KEY_LENGTH,
                        public_bytes.len()
                    ));
                }
                let mut private_key = [0u8; X25519_PRIVATE_KEY_LENGTH];
                private_key.copy_from_slice(&private_bytes[..X25519_PRIVATE_KEY_LENGTH]);
                private_key[0] &= 248;
                private_key[31] &= 127;
                private_key[31] |= 64;
                let mut public_array = [0u8; 32];
                public_array.copy_from_slice(&public_bytes[..32]);
                let shared = x25519_scalar_mult(&private_key, &public_array);
                if x25519_is_small_order_output(&shared) {
                    return Err("x25519_shared_secret(): invalid X25519 public key \
                         (small-order point produced an all-zero shared secret)"
                        .to_string());
                }
                Ok(bytes_to_value(&shared))
            },
        )),
    );

    // x25519_public_key(private_key) -> String
    env.define(
        "x25519_public_key".to_string(),
        Value::NativeFunction(NativeFunction::new("x25519_public_key", Some(1), |args| {
            let private_bytes =
                value_to_bytes(&args[0]).map_err(|e| format!("x25519_public_key(): {}", e))?;
            if private_bytes.len() != X25519_PRIVATE_KEY_LENGTH {
                return Err(format!(
                    "x25519_public_key(): private key must be {} bytes, got {}",
                    X25519_PRIVATE_KEY_LENGTH,
                    private_bytes.len()
                ));
            }
            let mut private_key = [0u8; X25519_PRIVATE_KEY_LENGTH];
            private_key.copy_from_slice(&private_bytes[..X25519_PRIVATE_KEY_LENGTH]);
            private_key[0] &= 248;
            private_key[31] &= 127;
            private_key[31] |= 64;
            let public_key = x25519_scalar_mult(&private_key, &X25519_BASEPOINT_BYTES);
            Ok(bytes_to_value(&public_key))
        })),
    );

    // x25519(basepoint, scalar) -> String
    env.define(
        "x25519".to_string(),
        Value::NativeFunction(NativeFunction::new("x25519", Some(2), |args| {
            let basepoint_bytes =
                value_to_bytes(&args[0]).map_err(|e| format!("x25519(): {}", e))?;
            if basepoint_bytes.len() != X25519_PUBLIC_KEY_LENGTH {
                return Err(format!(
                    "x25519(): basepoint must be {} bytes, got {}",
                    X25519_PUBLIC_KEY_LENGTH,
                    basepoint_bytes.len()
                ));
            }
            let scalar_bytes = value_to_bytes(&args[1]).map_err(|e| format!("x25519(): {}", e))?;
            if scalar_bytes.len() != X25519_PRIVATE_KEY_LENGTH {
                return Err(format!(
                    "x25519(): scalar must be {} bytes, got {}",
                    X25519_PRIVATE_KEY_LENGTH,
                    scalar_bytes.len()
                ));
            }
            let mut basepoint_array = [0u8; 32];
            basepoint_array.copy_from_slice(&basepoint_bytes[..32]);
            let mut scalar_array = [0u8; 32];
            scalar_array.copy_from_slice(&scalar_bytes[..32]);
            let result = x25519_scalar_mult(&scalar_array, &basepoint_array);
            // SEC-088: same all-zero rejection as the shared-secret
            // helpers — a caller passing a small-order basepoint would
            // otherwise get a known-constant result they could confuse
            // with a real DH shared secret.
            if x25519_is_small_order_output(&result) {
                return Err(
                    "x25519(): invalid basepoint (small-order point produced an all-zero result)"
                        .to_string(),
                );
            }
            Ok(bytes_to_value(&result))
        })),
    );

    // ed25519_keypair() -> {private: String, public: String}
    env.define(
        "ed25519_keypair".to_string(),
        Value::NativeFunction(NativeFunction::new("ed25519_keypair", Some(0), |_args| {
            let (private, public) = do_ed25519_keypair();
            Ok(hash_from_pairs([
                ("private".to_string(), Value::String(private.into())),
                ("public".to_string(), Value::String(public.into())),
            ]))
        })),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The property the whole `SOLI_ARGON2_FAST` design rests on: a hash is
    /// verified at the cost it was *made* at, because `verify_password` reads
    /// m/t/p from the stored PHC string rather than from the verifier. So one
    /// database may hold a cheap fixture hash beside a production one, each
    /// checked at its own price, and no second switch exists to get wrong.
    #[test]
    fn a_hash_is_verified_at_the_cost_it_was_made_at() {
        let params = Params::new(4 * 1024, 1, 1, None).expect("a 4 MiB single-pass profile");
        let cheap = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let salt = SaltString::generate(&mut OsRng);
        let hash = cheap
            .hash_password(b"correct horse", &salt)
            .expect("hashing")
            .to_string();
        assert!(
            hash.contains("m=4096") && hash.contains("t=1"),
            "the cost is recorded in the hash itself: {hash}"
        );
        // `do_argon2_verify` builds a *default* verifier, and still accepts it.
        assert_eq!(do_argon2_verify(b"correct horse", &hash), Ok(true));
        assert_eq!(do_argon2_verify(b"wrong", &hash), Ok(false));
    }

    /// A hash made at the default cost says so, whatever the environment —
    /// the fast profile never reaches an existing stored password.
    #[test]
    fn the_default_profile_is_the_rfc_9106_one() {
        let salt = SaltString::generate(&mut OsRng);
        let hash = Argon2::default()
            .hash_password(b"correct horse", &salt)
            .expect("hashing")
            .to_string();
        assert!(hash.contains("m=19456"), "RFC 9106 low-memory: {hash}");
        assert_eq!(do_argon2_verify(b"correct horse", &hash), Ok(true));
    }

    #[test]
    fn random_hex_length_is_twice_the_byte_count() {
        let hex = do_random_bytes(&Value::Int(32), "Crypto.random_hex").unwrap();
        assert_eq!(hex.len(), 32, "n is a byte count, not a character count");
        let encoded = bytes_to_hex(&hex);
        assert_eq!(encoded.len(), 64);
        assert!(encoded.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn random_bytes_differ_between_draws() {
        let a = do_random_bytes(&Value::Int(32), "Crypto.random_bytes").unwrap();
        let b = do_random_bytes(&Value::Int(32), "Crypto.random_bytes").unwrap();
        assert_ne!(a, b, "two draws from the CSPRNG must not collide");
    }

    /// Zero would hand back an empty token that looks like a working one at
    /// the call site; the upper bound stops a runaway argument allocating.
    #[test]
    fn random_bytes_rejects_out_of_range_counts() {
        for n in [0, -1, MAX_RANDOM_BYTES + 1] {
            let err = do_random_bytes(&Value::Int(n), "Crypto.random_bytes")
                .expect_err("out-of-range byte count must error");
            assert!(err.contains("between 1 and"), "{}", err);
        }
    }

    #[test]
    fn random_bytes_rejects_non_int_count() {
        let err = do_random_bytes(&Value::String("32".into()), "Crypto.random_bytes")
            .expect_err("string byte count must error");
        assert!(err.contains("expects int byte count"), "{}", err);
    }

    #[test]
    fn canonical_json_sorts_object_keys() {
        // Inserted b,a — canonical output must be sorted a,b.
        let h = hash_from_pairs([("b", Value::Int(1)), ("a", Value::Int(2))]);
        let mut out = String::new();
        canonical_json_into(&h, &mut out).unwrap();
        assert_eq!(out, r#"{"a":2,"b":1}"#);
    }

    #[test]
    fn canonical_json_is_insertion_order_independent() {
        let a = hash_from_pairs([("x", Value::Int(1)), ("y", Value::Int(2))]);
        let b = hash_from_pairs([("y", Value::Int(2)), ("x", Value::Int(1))]);
        let (mut sa, mut sb) = (String::new(), String::new());
        canonical_json_into(&a, &mut sa).unwrap();
        canonical_json_into(&b, &mut sb).unwrap();
        assert_eq!(
            sa, sb,
            "same content, different key order → identical bytes"
        );
    }

    #[test]
    fn canonical_json_primitives_arrays_and_nesting() {
        let inner = hash_from_pairs([("n", Value::Null), ("s", Value::String("a\"b".into()))]);
        let arr = Value::Array(Rc::new(RefCell::new(vec![
            Value::Int(1),
            Value::Bool(true),
        ])));
        let h = hash_from_pairs([("arr", arr), ("obj", inner)]);
        let mut out = String::new();
        canonical_json_into(&h, &mut out).unwrap();
        assert_eq!(out, r#"{"arr":[1,true],"obj":{"n":null,"s":"a\"b"}}"#);
    }

    #[test]
    fn canonical_json_rejects_opaque_values() {
        let f = Value::NativeFunction(NativeFunction::new("x", Some(0), |_| Ok(Value::Null)));
        let mut out = String::new();
        assert!(canonical_json_into(&f, &mut out).is_err());
    }

    #[test]
    fn merkle_root_edge_cases() {
        assert_eq!(merkle_root_hex(&[]), do_sha256(""));
        assert_eq!(merkle_root_hex(&["aa".to_string()]), "aa");
        assert_eq!(
            merkle_root_hex(&["aa".to_string(), "bb".to_string()]),
            do_sha256("aabb")
        );
        // Odd count: the last node pairs with itself.
        let three = ["aa", "bb", "cc"].map(String::from);
        let expected = do_sha256(&format!("{}{}", do_sha256("aabb"), do_sha256("cccc")));
        assert_eq!(merkle_root_hex(&three), expected);
    }

    #[test]
    fn merkle_root_is_order_sensitive() {
        let ab = merkle_root_hex(&["aa".to_string(), "bb".to_string()]);
        let ba = merkle_root_hex(&["bb".to_string(), "aa".to_string()]);
        assert_ne!(ab, ba);
    }

    #[test]
    fn secure_compare_equal_strings() {
        assert!(do_secure_compare("hello", "hello"));
        assert!(do_secure_compare("", ""));
        let hash = do_hmac_sha256("payload", "key").unwrap();
        assert!(do_secure_compare(&hash, &hash));
    }

    #[test]
    fn secure_compare_unequal_strings() {
        assert!(!do_secure_compare("hello", "world"));
        assert!(!do_secure_compare("hello", "Hello"));
        assert!(!do_secure_compare("foo", "foobar"));
        assert!(!do_secure_compare("foobar", "foo"));
    }

    #[test]
    fn secure_compare_unicode_safe() {
        assert!(do_secure_compare("café", "café"));
        assert!(!do_secure_compare("café", "cafe"));
    }

    // SEC-088 — X25519 must never panic on arbitrary 32-byte input.

    fn clamped_scalar(seed: u8) -> [u8; 32] {
        let mut s = [seed; 32];
        s[0] &= 248;
        s[31] &= 127;
        s[31] |= 64;
        s
    }

    #[test]
    fn x25519_scalar_mult_does_not_panic_on_arbitrary_inputs() {
        // Sweep a handful of "would have panicked" candidates: the
        // previous `to_edwards(0).unwrap()` failed for any 32-byte point
        // that didn't decode to an Edwards point with sign bit 0.
        // Every byte pattern below now produces a well-formed result
        // — the only contract we assert here is "no panic".
        let scalar = clamped_scalar(0x42);
        for point in [
            [0u8; 32],  // all-zeros (small-order)
            [0xff; 32], // all-ones (would unwind to_edwards on the old impl)
            [1u8; 32],  // smooth pattern
            [0x80; 32], // high bit on
            {
                // The standard X25519 basepoint (u=9) — should always work.
                let mut p = [0u8; 32];
                p[0] = 9;
                p
            },
        ] {
            let _ = x25519_scalar_mult(&scalar, &point);
        }
    }

    /// RFC 7748 §5.2, both vectors.
    #[test]
    fn x25519_gives_the_vectors_of_rfc_7748() -> Result<(), String> {
        for (scalar, point, expected) in [
            (
                "a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4",
                "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c",
                "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552",
            ),
            (
                "4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d",
                "e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493",
                "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957",
            ),
        ] {
            let bytes = |hex: &str| -> Result<[u8; 32], String> {
                hex_to_bytes(hex)?.try_into().map_err(|_| hex.to_string())
            };
            let shared = x25519_scalar_mult(&bytes(scalar)?, &bytes(point)?);
            assert_eq!(bytes_to_hex(&shared), expected);
        }
        Ok(())
    }

    #[test]
    fn x25519_small_order_output_detected_for_zero_point() {
        // The all-zero point is a canonical small-order generator: any
        // scalar multiplication produces the all-zero output, which the
        // SEC-088 small-order guard rejects at the call site.
        let scalar = clamped_scalar(0x55);
        let zero_point = [0u8; 32];
        let shared = x25519_scalar_mult(&scalar, &zero_point);
        assert!(
            x25519_is_small_order_output(&shared),
            "all-zero point must produce all-zero shared secret"
        );
    }

    #[test]
    fn x25519_small_order_output_passes_for_real_keypair() {
        // Generate two real keypairs, derive both shared secrets, confirm
        // (a) they agree, (b) they're not all-zero. This is the
        // round-trip sanity check from the SEC-088 acceptance criteria.
        let (priv_a, pub_a) = do_x25519_keypair();
        let (priv_b, pub_b) = do_x25519_keypair();
        let priv_a_bytes = hex_to_bytes(&priv_a).unwrap();
        let priv_b_bytes = hex_to_bytes(&priv_b).unwrap();
        let pub_a_bytes = hex_to_bytes(&pub_a).unwrap();
        let pub_b_bytes = hex_to_bytes(&pub_b).unwrap();
        let mut sa = [0u8; 32];
        sa.copy_from_slice(&priv_a_bytes);
        let mut sb = [0u8; 32];
        sb.copy_from_slice(&priv_b_bytes);
        let mut pa = [0u8; 32];
        pa.copy_from_slice(&pub_a_bytes);
        let mut pb = [0u8; 32];
        pb.copy_from_slice(&pub_b_bytes);
        let secret_ab = x25519_scalar_mult(&sa, &pb);
        let secret_ba = x25519_scalar_mult(&sb, &pa);
        assert_eq!(secret_ab, secret_ba, "shared secret must be symmetric");
        assert!(
            !x25519_is_small_order_output(&secret_ab),
            "real keypair must not produce all-zero shared secret"
        );
    }

    // SEC-089 — TOTP helpers must not panic on zero / negative periods.

    fn crypto_static(name: &str) -> Rc<NativeFunction> {
        let mut env = Environment::new();
        register_crypto_builtins(&mut env);
        let crypto = env
            .get("Crypto")
            .unwrap_or_else(|| panic!("Crypto class not registered"));
        let class = match &crypto {
            Value::Class(c) => c.clone(),
            other => panic!("Crypto is not a Class: {:?}", other),
        };
        class
            .native_static_methods
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("Crypto.{} not registered", name))
    }

    #[test]
    fn totp_generate_rejects_zero_period() {
        let f = crypto_static("totp_generate");
        let err = (f.func)(&[
            Value::String("JBSWY3DPEHPK3PXP".into()),
            Value::Int(1_700_000_000),
            Value::Int(0),
        ])
        .expect_err("period=0 must error, not panic with divide-by-zero");
        assert!(err.contains("period must be positive"), "{}", err);
    }

    #[test]
    fn totp_generate_rejects_negative_period() {
        // The previous `*p as u64` cast turned -30 into a huge positive
        // period value, producing wildly wrong codes silently.
        let f = crypto_static("totp_generate");
        let err = (f.func)(&[
            Value::String("JBSWY3DPEHPK3PXP".into()),
            Value::Int(1_700_000_000),
            Value::Int(-30),
        ])
        .expect_err("negative period must error");
        assert!(err.contains("period must be positive"), "{}", err);
    }

    #[test]
    fn totp_generate_default_period_still_works() {
        // The 30-second default path (no period arg) must remain
        // unchanged.
        let f = crypto_static("totp_generate");
        let result = (f.func)(&[
            Value::String("JBSWY3DPEHPK3PXP".into()),
            Value::Int(1_700_000_000),
        ])
        .expect("default 30s period must still produce a code");
        match result {
            Value::String(code) => assert_eq!(code.len(), 6, "expected 6-digit code, got {}", code),
            other => panic!("expected String, got {:?}", other),
        }
    }

    #[test]
    fn totp_verify_rejects_zero_period() {
        let f = crypto_static("totp_verify");
        let err = (f.func)(&[
            Value::String("JBSWY3DPEHPK3PXP".into()),
            Value::String("000000".into()),
            Value::Int(1_700_000_000),
            Value::Int(0),
        ])
        .expect_err("period=0 must error before reaching the divide");
        assert!(err.contains("period must be positive"), "{}", err);
    }

    #[test]
    fn totp_verify_rejects_negative_period() {
        let f = crypto_static("totp_verify");
        let err = (f.func)(&[
            Value::String("JBSWY3DPEHPK3PXP".into()),
            Value::String("000000".into()),
            Value::Int(1_700_000_000),
            Value::Int(-1),
        ])
        .expect_err("negative period must error");
        assert!(err.contains("period must be positive"), "{}", err);
    }

    #[test]
    fn totp_generate_then_verify_round_trip() {
        // Acceptance criterion: existing valid TOTP behaviour unchanged.
        let gen = crypto_static("totp_generate");
        let ver = crypto_static("totp_verify");
        let secret = Value::String("JBSWY3DPEHPK3PXP".into());
        let time = Value::Int(1_700_000_000);
        let code = match (gen.func)(&[secret.clone(), time.clone()]).unwrap() {
            Value::String(s) => s,
            other => panic!("expected String code, got {:?}", other),
        };
        let valid = (ver.func)(&[secret, Value::String(code), time]).unwrap();
        assert!(matches!(valid, Value::Bool(true)));
    }

    #[test]
    fn totp_secret_is_160_random_bits_of_base32() {
        let secret = do_totp_secret();
        assert_eq!(secret.len(), 32);
        assert_eq!(base32_decode(&secret).unwrap().len(), 20);
        assert_ne!(secret, do_totp_secret());
        // RFC 4648 test vector.
        assert_eq!(base32_encode(b"foobar"), "MZXW6YTBOI");
    }

    #[test]
    fn totp_step_names_the_step_a_code_is_valid_for() {
        let secret = "JBSWY3DPEHPK3PXP";
        let now = 1_700_000_000u64;
        let code = do_totp_generate(secret, now, 30).unwrap();
        assert_eq!(
            do_totp_step(secret, &code, now, 30).unwrap(),
            Some(now / 30)
        );
        // The previous step's code is still accepted, and says it is older.
        let earlier = do_totp_generate(secret, now - 30, 30).unwrap();
        assert_eq!(
            do_totp_step(secret, &earlier, now, 30).unwrap(),
            Some(now / 30 - 1)
        );
        // Two steps back is outside the window; a malformed code is no code.
        let stale = do_totp_generate(secret, now - 90, 30).unwrap();
        assert_eq!(do_totp_step(secret, &stale, now, 30).unwrap(), None);
        assert_eq!(do_totp_step(secret, "12345", now, 30).unwrap(), None);
        assert_eq!(do_totp_step(secret, "abcdef", now, 30).unwrap(), None);
    }

    // ---- RSA primitives: modexp + PKCS#1 v1.5 ----

    #[test]
    fn modexp_small_known_value() {
        // 4^13 mod 497 = 445 (classic textbook modexp example).
        // 497 = 0x01F1, 445 = 0x01BD; modulus needs 9 bits -> k = 2 octets.
        let out = do_modexp(&[4], &[13], &[0x01, 0xF1]).unwrap();
        assert_eq!(out, vec![0x01, 0xBD]);
    }

    #[test]
    fn modexp_rejects_oversized_operands() {
        // 8193-bit values: a leading 0x01 byte followed by 1024 bytes.
        let mut big = vec![0x01u8];
        big.extend(std::iter::repeat_n(0xFFu8, 1024));
        let err = do_modexp(&[2], &[3], &big).unwrap_err();
        assert!(
            err.contains("modulus") && err.contains("8192-bit"),
            "{}",
            err
        );
        let err = do_modexp(&[2], &big, &[0x01, 0xF1]).unwrap_err();
        assert!(err.contains("exponent"), "{}", err);
        // Exactly 8192 bits (with leading zero octets that don't count) is fine.
        let mut max = vec![0x00u8, 0x00];
        max.extend(std::iter::repeat_n(0xFFu8, 1024));
        assert_eq!(do_modexp(&[2], &[3], &max).unwrap().len(), 1024);
    }

    #[test]
    fn modexp_rejects_zero_modulus() {
        let err = do_modexp(&[2], &[3], &[0]).unwrap_err();
        assert!(err.contains("non-zero"), "{}", err);
    }

    #[test]
    fn modexp_rsa_roundtrip() {
        // Tiny RSA: p=61, q=53, n=3233, e=17, d=2753.
        // Message 65 -> cipher 65^17 mod 3233 = 2790 -> 2790^2753 mod 3233 = 65.
        let n = 3233u32.to_be_bytes();
        let cipher = do_modexp(&[65], &[17], &n[2..]).unwrap();
        let plain = do_modexp(&cipher, &2753u32.to_be_bytes()[2..], &n[2..]).unwrap();
        // k = ceil(12/8) = 2 octets.
        assert_eq!(plain, vec![0x00, 0x41]); // 0x41 == 65
    }

    #[test]
    fn pkcs1_type1_pad_unpad_roundtrip() {
        let data = b"hello";
        let em = do_pkcs1_pad(data, 64, 1).unwrap();
        assert_eq!(em.len(), 64);
        assert_eq!(em[0], 0x00);
        assert_eq!(em[1], 0x01);
        // All padding octets are 0xFF up to the separator.
        assert!(em[2..64 - data.len() - 1].iter().all(|&b| b == 0xFF));
        assert_eq!(em[64 - data.len() - 1], 0x00);
        let recovered = do_pkcs1_unpad(&em).unwrap();
        assert_eq!(recovered, data);
    }

    #[test]
    fn pkcs1_type2_pad_is_random_nonzero_and_unpads() {
        let data = b"secret";
        let em = do_pkcs1_pad(data, 64, 2).unwrap();
        assert_eq!(em[1], 0x02);
        // Padding string (between BT and separator) must be all non-zero.
        let sep = em.iter().skip(2).position(|&b| b == 0).unwrap() + 2;
        assert!(sep >= 10, "PS must be >= 8 octets");
        assert!(em[2..sep].iter().all(|&b| b != 0));
        assert_eq!(do_pkcs1_unpad(&em).unwrap(), data);
    }

    #[test]
    fn pkcs1_pad_rejects_overlong_data() {
        // k=11 leaves room for 0 data octets (k-11); 1 octet must fail.
        let err = do_pkcs1_pad(b"x", 11, 1).unwrap_err();
        assert!(err.contains("too long"), "{}", err);
    }

    #[test]
    fn pkcs1_unpad_rejects_bad_prefix() {
        let mut em = do_pkcs1_pad(b"data", 32, 1).unwrap();
        em[0] = 0x01; // corrupt leading octet
        assert!(do_pkcs1_unpad(&em).is_err());
    }

    #[test]
    fn pkcs1_unpad_rejects_short_padding() {
        // 0x00 01 FF 00 <data...> — only 1 padding octet, below the 8 minimum.
        let em = [0x00, 0x01, 0xFF, 0x00, 0xAA, 0xBB];
        assert!(do_pkcs1_unpad(&em).is_err());
    }

    #[test]
    fn hmac_sha512_matches_rfc4231_case_1() {
        let key = vec![0x0bu8; 20];
        assert_eq!(
            do_hmac("sha512", b"Hi There", &key).unwrap(),
            "87aa7cdea5ef619d4ff0b4241a1d6cb02379f4e2ce4ec2787ad0b30545e17cdedaa833b7d6b8a702038b274eaea3f4e4be9d914eeb61f1702e696c203a126854"
        );
        assert_eq!(
            do_hmac("sha256", b"Hi There", &key).unwrap(),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert!(do_hmac("md5", b"x", &key).is_err());
    }

    #[test]
    fn hmac_key_bytes_from_array_differ_from_hex_string() {
        // Paybox signs with the hex-decoded key, not the hex text.
        let as_array = Value::Array(Rc::new(RefCell::new(vec![
            Value::Int(0xab),
            Value::Int(0xcd),
        ])));
        assert_eq!(
            value_to_raw_bytes(&as_array, "k").unwrap(),
            vec![0xab, 0xcd]
        );
        assert_eq!(
            value_to_raw_bytes(&Value::String("abcd".into()), "k").unwrap(),
            b"abcd".to_vec()
        );
        assert!(value_to_raw_bytes(
            &Value::Array(Rc::new(RefCell::new(vec![Value::Int(300)]))),
            "k"
        )
        .is_err());
    }

    #[test]
    fn value_to_octets_treats_string_as_hex() {
        let v = Value::String("0x00ff10".into());
        assert_eq!(value_to_octets(&v, "test").unwrap(), vec![0x00, 0xff, 0x10]);
    }

    #[test]
    fn aes_bytes_round_trip_non_utf8() {
        let key = derive_aes_key(b"bundle-test-key");
        // Deliberately invalid UTF-8 — the bytes API must not care.
        let payload = vec![0u8, 159, 146, 150, 255, 0, 42];
        let sealed = aes_encrypt_bytes(&payload, &key).unwrap();
        assert_ne!(sealed[12..], payload[..]);
        assert_eq!(aes_decrypt_bytes(&sealed, &key).unwrap(), payload);
    }

    #[test]
    fn aes_bytes_wrong_key_fails() {
        let sealed = aes_encrypt_bytes(b"secret", &derive_aes_key(b"key-a")).unwrap();
        assert!(aes_decrypt_bytes(&sealed, &derive_aes_key(b"key-b")).is_err());
    }

    #[test]
    fn aes_string_delegates_to_bytes_container() {
        // The string API must still produce base64(nonce ‖ ct+tag) decodable
        // by the bytes API — the refactor must not have changed the wire.
        let key = derive_aes_key(b"shared");
        let encoded = aes_encrypt("hello", &key).unwrap();
        let raw = base64::engine::general_purpose::STANDARD
            .decode(&encoded)
            .unwrap();
        assert_eq!(aes_decrypt_bytes(&raw, &key).unwrap(), b"hello");
        assert_eq!(aes_decrypt(&encoded, &key).unwrap(), "hello");
    }
}
