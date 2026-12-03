//! VAPID (Voluntary Application Server Identification) for Web Push.
//!
//! Native Soli builtins that replace the `web-push` Node module:
//!   * `vapid_generate_keys()` — fresh P-256 key pair (base64url).
//!   * `vapid_sign(priv, aud, sub, exp?)` — ES256 JWT for the `Authorization: vapid` header.
//!   * `vapid_encrypt(payload, subscription, public_key, private_key)` — RFC 8291 aes128gcm
//!     payload encryption.
//!   * `vapid_send(subscription, payload, priv, pub, subject, options?)` — sign + encrypt + POST
//!     to the endpoint.
//!
//! Subscription shape (matches `PushSubscription.toJSON()` in the browser):
//! ```ignore
//! {"endpoint": "https://...", "keys": {"p256dh": "<b64url>", "auth": "<b64url>"}}
//! ```
//!
//! The encryption keys used for the push payload are always *ephemeral* —
//! generated fresh inside `vapid_encrypt` per RFC 8291 §3.4 — so the VAPID
//! identity keys are never reused for ECDH. The `public_key`/`private_key`
//! parameters on `vapid_encrypt` are accepted for API symmetry with
//! `vapid_send` but are intentionally not consumed by the encryption step.

use std::cell::RefCell;
use std::rc::Rc;

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes128Gcm, Nonce,
};
use base64::{
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
    Engine as _,
};
use hkdf::Hkdf;
use p256::{
    ecdh::diffie_hellman,
    ecdsa::{signature::Signer, Signature, SigningKey},
    elliptic_curve::Generate,
    PublicKey, SecretKey,
};
use rand_core::{OsRng, RngCore};
use sha2::Sha256;

use crate::interpreter::environment::Environment;
use crate::interpreter::value::{HashKey, HashPairs, NativeFunction, Value};
use crate::platform::unix_now_secs as current_timestamp;

/// Default record size (rs) for aes128gcm. 4096 is the canonical value
/// used by every browser push service; tightening it just wastes a byte
/// per record without affecting interop.
const RECORD_SIZE: u32 = 4096;

/// Default VAPID JWT lifetime when the caller doesn't pass `expiry_seconds`.
/// 12 h matches the upper end web-push libraries use; RFC 8292 caps it at 24 h.
const DEFAULT_EXP_SECONDS: u64 = 12 * 3600;

/// Default `TTL` push-service header when not overridden via the
/// `vapid_send` options. 60 s is a safe "deliver now or drop" value.
const DEFAULT_TTL_SECONDS: i64 = 60;

/// Register VAPID builtins in the given environment.
pub fn register_vapid_builtins(env: &mut Environment) {
    env.define(
        "vapid_generate_keys".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "vapid_generate_keys",
            Some(0),
            |_args| Ok(generate_keys()),
        )),
    );

    env.define(
        "vapid_sign".to_string(),
        Value::NativeFunction(NativeFunction::new("vapid_sign", None, |args| {
            if !(3..=4).contains(&args.len()) {
                return Err(format!(
                    "vapid_sign() expects 3 or 4 arguments (private_key, audience, subject, expiry_seconds?), got {}",
                    args.len()
                ));
            }
            let private_key = arg_string(&args[0], "vapid_sign", "private_key")?;
            let audience = arg_string(&args[1], "vapid_sign", "audience")?;
            let subject = arg_string(&args[2], "vapid_sign", "subject")?;
            let exp = if args.len() == 4 {
                match &args[3] {
                    Value::Int(n) if *n > 0 => *n as u64,
                    Value::Int(n) => {
                        return Err(format!(
                            "vapid_sign() expiry_seconds must be positive, got {}",
                            n
                        ))
                    }
                    other => {
                        return Err(format!(
                            "vapid_sign() expects integer expiry_seconds, got {}",
                            other.type_name()
                        ))
                    }
                }
            } else {
                DEFAULT_EXP_SECONDS
            };
            sign_jwt(&private_key, &audience, &subject, exp).map(|s| Value::String(s.into()))
        })),
    );

    env.define(
        "vapid_encrypt".to_string(),
        Value::NativeFunction(NativeFunction::new("vapid_encrypt", None, |args| {
            // The trailing `private_key` / `public_key` args are accepted
            // to mirror the call sites in `vapid_send`, but per RFC 8291
            // the encryption uses fresh ephemeral keys generated inside
            // this function — VAPID identity keys are never reused for
            // ECDH.
            if !(2..=4).contains(&args.len()) {
                return Err(format!(
                    "vapid_encrypt() expects 2..=4 arguments (payload, subscription, public_key?, private_key?), got {}",
                    args.len()
                ));
            }
            let payload = arg_string(&args[0], "vapid_encrypt", "payload")?;
            let subscription = arg_subscription_keys(&args[1], "vapid_encrypt")?;
            encrypt_payload(payload.as_bytes(), &subscription.p256dh, &subscription.auth)
                .map(encrypted_to_hash)
        })),
    );

    env.define(
        "vapid_send".to_string(),
        Value::NativeFunction(NativeFunction::new("vapid_send", None, |args| {
            if !(5..=6).contains(&args.len()) {
                return Err(format!(
                    "vapid_send() expects 5 or 6 arguments (subscription, payload, private_key, public_key, subject, options?), got {}",
                    args.len()
                ));
            }
            let endpoint = arg_subscription_endpoint(&args[0], "vapid_send")?;
            let sub_keys = arg_subscription_keys(&args[0], "vapid_send")?;
            let payload = arg_string(&args[1], "vapid_send", "payload")?;
            let private_key = arg_string(&args[2], "vapid_send", "private_key")?;
            let public_key = arg_string(&args[3], "vapid_send", "public_key")?;
            let subject = arg_string(&args[4], "vapid_send", "subject")?;
            send_push(
                &endpoint,
                &sub_keys.p256dh,
                &sub_keys.auth,
                payload.as_bytes(),
                &private_key,
                &public_key,
                &subject,
                args.get(5),
            )
        })),
    );
}

/// Send a Web Push to a browser subscription, for callers composing transports
/// (see [`super::push`]) rather than calling `vapid_send` from Soli.
///
/// `subscription` is the `{endpoint, keys: {p256dh, auth}}` a browser produces;
/// `payload` is the already-serialized notification JSON.
pub fn send_to_subscription(
    subscription: &Value,
    payload: &str,
    private_key_b64: &str,
    public_key_b64: &str,
    subject: &str,
    options: Option<&Value>,
) -> Result<Value, String> {
    let endpoint = arg_subscription_endpoint(subscription, "Push")?;
    let keys = arg_subscription_keys(subscription, "Push")?;
    send_push(
        &endpoint,
        &keys.p256dh,
        &keys.auth,
        payload.as_bytes(),
        private_key_b64,
        public_key_b64,
        subject,
        options,
    )
}

// ---------- core crypto ---------------------------------------------------

/// A fresh P-256 VAPID key pair, `(public, private)`, both base64url without
/// padding — the shapes `vapid_generate_keys()` returns.
pub fn generate_key_pair() -> (String, String) {
    let secret = SecretKey::generate();
    let public = secret.public_key();
    (
        URL_SAFE_NO_PAD.encode(public.to_sec1_bytes()),
        URL_SAFE_NO_PAD.encode(secret.to_bytes()),
    )
}

fn generate_keys() -> Value {
    let (public_b64, private_b64) = generate_key_pair();

    let mut pairs: HashPairs = HashPairs::default();
    pairs.insert(
        HashKey::String("public_key".into()),
        Value::String(public_b64.into()),
    );
    pairs.insert(
        HashKey::String("private_key".into()),
        Value::String(private_b64.into()),
    );
    Value::Hash(Rc::new(RefCell::new(pairs)))
}

fn sign_jwt(
    private_key_b64: &str,
    audience: &str,
    subject: &str,
    exp_seconds: u64,
) -> Result<String, String> {
    let priv_bytes = decode_b64url(private_key_b64)
        .map_err(|e| format!("vapid_sign(): private_key is not valid base64url: {}", e))?;
    if priv_bytes.len() != 32 {
        return Err(format!(
            "vapid_sign(): private_key must decode to 32 bytes (P-256 scalar), got {}",
            priv_bytes.len()
        ));
    }

    // SEC: forbid relative `aud`. Browsers compute `aud` from the push
    // endpoint's origin, so it must be a real http(s) URL.
    if !audience.starts_with("http://") && !audience.starts_with("https://") {
        return Err(format!(
            "vapid_sign(): audience must be an http(s) origin, got '{}'",
            audience
        ));
    }

    let signing_key = SigningKey::from_slice(&priv_bytes)
        .map_err(|e| format!("vapid_sign(): invalid P-256 private key: {}", e))?;

    let exp = current_timestamp().saturating_add(exp_seconds);

    // Build header / claims manually so we don't pull in another JWT
    // crate — they're tiny, fixed-shape JSON objects.
    let header_b64 = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = format!(
        r#"{{"aud":{},"exp":{},"sub":{}}}"#,
        serde_json::Value::from(audience),
        exp,
        serde_json::Value::from(subject),
    );
    let claims_b64 = URL_SAFE_NO_PAD.encode(claims.as_bytes());

    let signing_input = format!("{}.{}", header_b64, claims_b64);
    let signature: Signature = signing_key.sign(signing_input.as_bytes());
    // ES256 = ECDSA P-256 / SHA-256 with the JWS "raw r||s" encoding.
    // `Signature::to_bytes` already gives that fixed-size 64-byte form.
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());

    Ok(format!("{}.{}", signing_input, sig_b64))
}

struct EncryptedPayload {
    body: Vec<u8>,
    salt: [u8; 16],
    server_public: Vec<u8>,
}

fn encrypted_to_hash(enc: EncryptedPayload) -> Value {
    let mut pairs: HashPairs = HashPairs::default();
    // `ciphertext` is the full RFC 8291 body (salt || rs || idlen ||
    // keyid || encrypted-record). Callers POST this directly with
    // `Content-Encoding: aes128gcm`.
    pairs.insert(
        HashKey::String("ciphertext".into()),
        Value::String(URL_SAFE_NO_PAD.encode(&enc.body).into()),
    );
    pairs.insert(
        HashKey::String("salt".into()),
        Value::String(URL_SAFE_NO_PAD.encode(enc.salt).into()),
    );
    pairs.insert(
        HashKey::String("server_public_key".into()),
        Value::String(URL_SAFE_NO_PAD.encode(&enc.server_public).into()),
    );
    Value::Hash(Rc::new(RefCell::new(pairs)))
}

fn encrypt_payload(
    payload: &[u8],
    p256dh_b64: &str,
    auth_b64: &str,
) -> Result<EncryptedPayload, String> {
    let p256dh = decode_b64url(p256dh_b64).map_err(|e| {
        format!(
            "vapid_encrypt(): subscription p256dh is not valid base64url: {}",
            e
        )
    })?;
    let auth = decode_b64url(auth_b64).map_err(|e| {
        format!(
            "vapid_encrypt(): subscription auth is not valid base64url: {}",
            e
        )
    })?;

    if p256dh.len() != 65 {
        return Err(format!(
            "vapid_encrypt(): p256dh must be a 65-byte uncompressed P-256 point, got {}",
            p256dh.len()
        ));
    }

    // `from_sec1_bytes` parses the SEC1 encoding and checks the point is on
    // the curve, so a malformed or off-curve key is refused here.
    let ua_public = PublicKey::from_sec1_bytes(&p256dh)
        .map_err(|_| "vapid_encrypt(): p256dh is not a valid P-256 public key".to_string())?;

    // Ephemeral keypair for this push — generated fresh per RFC 8291.
    let as_secret = SecretKey::generate();
    let as_public_bytes = as_secret.public_key().to_sec1_bytes().to_vec();
    if as_public_bytes.len() != 65 {
        return Err(format!(
            "vapid_encrypt(): ephemeral server key encoded to {} bytes, expected 65",
            as_public_bytes.len()
        ));
    }

    // Fresh salt per record (16 bytes).
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);

    // ECDH(server_priv, user_agent_pub).
    let shared = diffie_hellman(as_secret.to_nonzero_scalar(), ua_public.as_affine());
    let shared_secret = shared.raw_secret_bytes();

    // Step 1: IKM = HKDF-Expand(HKDF-Extract(auth_secret, ecdh_secret),
    //                           "WebPush: info\0" || ua_pub || as_pub,
    //                           32)
    let mut key_info = Vec::with_capacity(14 + 65 + 65);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(&p256dh);
    key_info.extend_from_slice(&as_public_bytes);
    let ikm = hkdf_extract_expand(&auth, shared_secret.as_ref(), &key_info, 32)?;

    // Step 2: CEK + nonce keyed off the per-record salt.
    let cek = hkdf_extract_expand(&salt, &ikm, b"Content-Encoding: aes128gcm\0", 16)?;
    let nonce_bytes = hkdf_extract_expand(&salt, &ikm, b"Content-Encoding: nonce\0", 12)?;

    // Pad: append the 0x02 "last record" marker to the cleartext.
    let mut plaintext = Vec::with_capacity(payload.len() + 1);
    plaintext.extend_from_slice(payload);
    plaintext.push(0x02);

    let cipher = Aes128Gcm::new_from_slice(&cek)
        .map_err(|e| format!("vapid_encrypt(): AES-128-GCM key error: {}", e))?;
    #[allow(deprecated)]
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: &plaintext,
                aad: &[],
            },
        )
        .map_err(|e| format!("vapid_encrypt(): AES-128-GCM encrypt failed: {}", e))?;

    // Encrypted record must fit within rs after subtracting the 16-byte
    // GCM tag, otherwise the push service will reject it.
    if ciphertext.len() as u32 > RECORD_SIZE {
        return Err(format!(
            "vapid_encrypt(): encrypted record {} bytes exceeds record size {}",
            ciphertext.len(),
            RECORD_SIZE
        ));
    }

    // Assemble RFC 8291 body:
    //   salt(16) || rs(4 BE) || idlen(1) || keyid (as_public, 65) || encrypted-record
    let mut body = Vec::with_capacity(16 + 4 + 1 + 65 + ciphertext.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(as_public_bytes.len() as u8);
    body.extend_from_slice(&as_public_bytes);
    body.extend_from_slice(&ciphertext);

    Ok(EncryptedPayload {
        body,
        salt,
        server_public: as_public_bytes,
    })
}

/// What a push says of its delivery. An option of another type, or an expiry
/// that is not positive, leaves the default.
#[derive(Debug, PartialEq)]
struct PushOptions {
    ttl: i64,
    urgency: Option<String>,
    topic: Option<String>,
    exp_seconds: u64,
}

impl PushOptions {
    fn read(options: Option<&Value>) -> Self {
        let get = |name: &str| match options {
            Some(Value::Hash(given)) => given.borrow().get(&HashKey::String(name.into())).cloned(),
            _ => None,
        };
        let text = |name| match get(name) {
            Some(Value::String(s)) => Some(s.to_string()),
            _ => None,
        };
        Self {
            ttl: match get("ttl") {
                Some(Value::Int(n)) => n,
                _ => DEFAULT_TTL_SECONDS,
            },
            urgency: text("urgency"),
            topic: text("topic"),
            exp_seconds: match get("expiry_seconds") {
                Some(Value::Int(n)) if n > 0 => n as u64,
                _ => DEFAULT_EXP_SECONDS,
            },
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn send_push(
    endpoint: &str,
    p256dh_b64: &str,
    auth_b64: &str,
    payload: &[u8],
    private_key_b64: &str,
    public_key_b64: &str,
    subject: &str,
    options: Option<&Value>,
) -> Result<Value, String> {
    let PushOptions {
        ttl,
        urgency,
        topic,
        exp_seconds,
    } = PushOptions::read(options);

    let audience = origin_of(endpoint).ok_or_else(|| {
        format!(
            "vapid_send(): subscription endpoint must be an absolute http(s) URL, got '{}'",
            endpoint
        )
    })?;

    let jwt = sign_jwt(private_key_b64, &audience, subject, exp_seconds)?;
    let encrypted = encrypt_payload(payload, p256dh_b64, auth_b64)?;

    // SEC: avoid an obviously invalid public_key value silently
    // producing a 401 from the push service. Decode it up-front so the
    // error surfaces here.
    let pub_bytes = decode_b64url(public_key_b64)
        .map_err(|e| format!("vapid_send(): public_key is not valid base64url: {}", e))?;
    if pub_bytes.len() != 65 {
        return Err(format!(
            "vapid_send(): public_key must decode to 65 bytes (uncompressed P-256 point), got {}",
            pub_bytes.len()
        ));
    }

    let authorization = format!("vapid t={}, k={}", jwt, public_key_b64);

    // The endpoint is attacker-supplied: it arrives in the subscription object
    // a browser (or anyone posting to the subscribe route) hands the app, and is
    // then stored and replayed on every push. A bare client here made it a
    // full-strength SSRF sink — `http://169.254.169.254/…` or a 302 into the
    // private network, with the response body handed back to Soli. Go through
    // the same gate and the same client as `HTTP.*`: blocklist up front,
    // DNS filtered at connect time (closing the rebinding TOCTOU), and
    // redirects re-validated per hop.
    if !endpoint.trim().to_ascii_lowercase().starts_with("https://") {
        return Err(format!(
            "vapid_send(): subscription endpoint must be an https:// URL, got '{}'",
            endpoint
        ));
    }
    crate::interpreter::builtins::http_class::validate_url_for_ssrf(endpoint)
        .map_err(|e| format!("vapid_send(): {}", e))?;

    let client = crate::interpreter::builtins::http_class::get_user_http_client().clone();
    let endpoint_owned = endpoint.to_string();
    let ttl_header = ttl.to_string();
    let (status, body) =
        crate::interpreter::builtins::http_class::block_on_user_http_local(async move {
            let mut req = client
                .post(&endpoint_owned)
                .header("Authorization", authorization)
                .header("Content-Encoding", "aes128gcm")
                .header("Content-Type", "application/octet-stream")
                .header("TTL", ttl_header)
                .body(encrypted.body);
            if let Some(u) = urgency {
                req = req.header("Urgency", u);
            }
            if let Some(t) = topic {
                req = req.header("Topic", t);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("vapid_send(): HTTP request failed: {}", e))?;
            let status = resp.status().as_u16() as i64;
            // Bounded read: a push service replies with a short error document,
            // so an unbounded body here only ever serves an attacker.
            let body = crate::interpreter::builtins::http_class::read_capped_text_async(resp)
                .await
                .unwrap_or_default();
            Ok::<(i64, String), String>((status, body))
        })?;

    let mut pairs: HashPairs = HashPairs::default();
    pairs.insert(HashKey::String("status".into()), Value::Int(status));
    pairs.insert(HashKey::String("body".into()), Value::String(body.into()));
    Ok(Value::Hash(Rc::new(RefCell::new(pairs))))
}

// ---------- helpers --------------------------------------------------------

fn arg_string(value: &Value, fn_name: &str, arg_name: &str) -> Result<String, String> {
    match value {
        Value::String(s) => Ok(s.clone().to_string()),
        other => Err(format!(
            "{}(): expects string {}, got {}",
            fn_name,
            arg_name,
            other.type_name()
        )),
    }
}

struct SubscriptionKeys {
    p256dh: String,
    auth: String,
}

fn arg_subscription_endpoint(value: &Value, fn_name: &str) -> Result<String, String> {
    match value {
        Value::Hash(hash) => match hash.borrow().get(&HashKey::String("endpoint".into())) {
            Some(Value::String(s)) => Ok(s.to_string()),
            _ => Err(format!(
                "{}(): subscription is missing string 'endpoint'",
                fn_name
            )),
        },
        other => Err(format!(
            "{}(): expects subscription hash, got {}",
            fn_name,
            other.type_name()
        )),
    }
}

fn arg_subscription_keys(value: &Value, fn_name: &str) -> Result<SubscriptionKeys, String> {
    let hash = match value {
        Value::Hash(h) => h.clone(),
        other => {
            return Err(format!(
                "{}(): expects subscription hash, got {}",
                fn_name,
                other.type_name()
            ))
        }
    };
    let borrow = hash.borrow();
    let keys = borrow.get(&HashKey::String("keys".into())).ok_or_else(|| {
        format!(
            "{}(): subscription is missing 'keys' hash with p256dh/auth",
            fn_name
        )
    })?;
    let keys_hash = match keys {
        Value::Hash(h) => h.borrow(),
        other => {
            return Err(format!(
                "{}(): subscription 'keys' must be a hash, got {}",
                fn_name,
                other.type_name()
            ))
        }
    };
    let p256dh = match keys_hash.get(&HashKey::String("p256dh".into())) {
        Some(Value::String(s)) => s.clone(),
        _ => {
            return Err(format!(
                "{}(): subscription keys.p256dh missing or not a string",
                fn_name
            ))
        }
    };
    let auth = match keys_hash.get(&HashKey::String("auth".into())) {
        Some(Value::String(s)) => s.clone(),
        _ => {
            return Err(format!(
                "{}(): subscription keys.auth missing or not a string",
                fn_name
            ))
        }
    };
    Ok(SubscriptionKeys {
        p256dh: p256dh.to_string(),
        auth: auth.to_string(),
    })
}

/// Decode a base64url string, tolerating optional padding. Browser
/// subscription payloads sometimes carry `=` padding and sometimes don't.
fn decode_b64url(input: &str) -> Result<Vec<u8>, base64::DecodeError> {
    let trimmed = input.trim();
    if trimmed.contains('=') {
        URL_SAFE.decode(trimmed)
    } else {
        URL_SAFE_NO_PAD.decode(trimmed)
    }
}

fn hkdf_extract_expand(
    salt: &[u8],
    ikm: &[u8],
    info: &[u8],
    out_len: usize,
) -> Result<Vec<u8>, String> {
    let hk = Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut out = vec![0u8; out_len];
    hk.expand(info, &mut out)
        .map_err(|e| format!("HKDF expand failed ({} bytes requested): {}", out_len, e))?;
    Ok(out)
}

/// Extract the `scheme://host[:port]` origin from a URL — VAPID `aud` per
/// RFC 8292 §2. Returns `None` if the URL doesn't parse or lacks a scheme/host.
fn origin_of(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = parsed.host_str()?;
    if let Some(port) = parsed.port() {
        Some(format!("{}://{}:{}", scheme, host, port))
    } else {
        Some(format!("{}://{}", scheme, host))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_env() -> Environment {
        let mut env = Environment::new();
        register_vapid_builtins(&mut env);
        env
    }

    fn vapid_fn(env: &Environment, name: &str) -> NativeFunction {
        match env.get(name) {
            Some(Value::NativeFunction(f)) => f.clone(),
            other => panic!("expected NativeFunction for {name}, got {other:?}"),
        }
    }

    fn hash_get<'a>(hash: &'a HashPairs, key: &str) -> Option<&'a Value> {
        hash.get(&HashKey::String(key.to_string().into()))
    }

    #[test]
    fn vapid_generate_keys_returns_b64url_pair() {
        let env = fresh_env();
        let gen = vapid_fn(&env, "vapid_generate_keys");
        let result = (gen.func)(&[]).unwrap();
        let hash = match result {
            Value::Hash(h) => h,
            other => panic!("expected hash, got {other:?}"),
        };
        let hash = hash.borrow();
        let pub_b64 = match hash_get(&hash, "public_key") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("expected public_key string, got {other:?}"),
        };
        let priv_b64 = match hash_get(&hash, "private_key") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("expected private_key string, got {other:?}"),
        };
        // 32-byte scalar → 43 chars, 65-byte point → 87 chars (no padding).
        assert_eq!(URL_SAFE_NO_PAD.decode(&*priv_b64).unwrap().len(), 32);
        assert_eq!(URL_SAFE_NO_PAD.decode(&*pub_b64).unwrap().len(), 65);
    }

    #[test]
    fn vapid_sign_produces_three_segment_jwt() {
        let env = fresh_env();
        let gen = vapid_fn(&env, "vapid_generate_keys");
        let sign = vapid_fn(&env, "vapid_sign");

        let keys = (gen.func)(&[]).unwrap();
        let priv_key = match keys {
            Value::Hash(h) => match hash_get(&h.borrow(), "private_key") {
                Some(Value::String(s)) => s.clone(),
                other => panic!("expected priv string, got {other:?}"),
            },
            other => panic!("expected hash, got {other:?}"),
        };
        let token = (sign.func)(&[
            Value::String(priv_key),
            Value::String("https://fcm.googleapis.com".into()),
            Value::String("mailto:dev@example.com".into()),
        ])
        .unwrap();
        let token_str = match token {
            Value::String(s) => s,
            other => panic!("expected token string, got {other:?}"),
        };
        // ES256 JWT: header.payload.signature — exactly two dots.
        assert_eq!(token_str.matches('.').count(), 2);
        for segment in token_str.split('.') {
            URL_SAFE_NO_PAD
                .decode(segment)
                .expect("each JWT segment must be valid base64url");
        }
    }

    #[test]
    fn vapid_sign_rejects_relative_audience() {
        let env = fresh_env();
        let gen = vapid_fn(&env, "vapid_generate_keys");
        let sign = vapid_fn(&env, "vapid_sign");
        let keys = (gen.func)(&[]).unwrap();
        let priv_key = match keys {
            Value::Hash(h) => match hash_get(&h.borrow(), "private_key") {
                Some(Value::String(s)) => s.clone(),
                _ => panic!("private_key missing"),
            },
            _ => panic!("hash missing"),
        };
        let err = (sign.func)(&[
            Value::String(priv_key),
            Value::String("fcm.googleapis.com".into()),
            Value::String("mailto:dev@example.com".into()),
        ])
        .unwrap_err();
        assert!(err.contains("audience"), "got: {err}");
    }

    /// A record holds its payload, the marker and the tag.
    #[test]
    fn a_push_fills_its_record_and_no_more() -> Result<(), String> {
        let subscriber = SecretKey::generate();
        let p256dh = URL_SAFE_NO_PAD.encode(subscriber.public_key().to_sec1_bytes());
        let auth = URL_SAFE_NO_PAD.encode([7u8; 16]);
        let most = RECORD_SIZE as usize - 17;
        let full = encrypt_payload(&vec![b'a'; most], &p256dh, &auth)?;
        assert_eq!(full.body.len(), 86 + RECORD_SIZE as usize);
        for more in [1, 2] {
            let err = encrypt_payload(&vec![b'a'; most + more], &p256dh, &auth)
                .err()
                .ok_or("it was encrypted")?;
            assert!(err.contains("exceeds record size 4096"), "{err}");
        }
        Ok(())
    }

    #[test]
    fn vapid_encrypt_round_trips_against_generated_subscription() {
        let env = fresh_env();
        let gen = vapid_fn(&env, "vapid_generate_keys");
        let encrypt = vapid_fn(&env, "vapid_encrypt");

        // Fake a subscriber by generating a P-256 keypair: their p256dh
        // is the uncompressed public point, auth is a 16-byte secret.
        let ua_secret = SecretKey::generate();
        let ua_pub_b64 = URL_SAFE_NO_PAD.encode(ua_secret.public_key().to_sec1_bytes());
        let mut auth = [0u8; 16];
        OsRng.fill_bytes(&mut auth);
        let auth_b64 = URL_SAFE_NO_PAD.encode(auth);

        let mut sub_keys: HashPairs = HashPairs::default();
        sub_keys.insert(
            HashKey::String("p256dh".into()),
            Value::String(ua_pub_b64.into()),
        );
        sub_keys.insert(
            HashKey::String("auth".into()),
            Value::String(auth_b64.into()),
        );
        let mut sub: HashPairs = HashPairs::default();
        sub.insert(
            HashKey::String("endpoint".into()),
            Value::String("https://example.invalid/push/abc".into()),
        );
        sub.insert(
            HashKey::String("keys".into()),
            Value::Hash(Rc::new(RefCell::new(sub_keys))),
        );

        // Generate VAPID keys just to fill the trailing args.
        let vapid_keys = (gen.func)(&[]).unwrap();
        let (pub_key, priv_key) = match vapid_keys {
            Value::Hash(h) => {
                let h = h.borrow();
                let p = match hash_get(&h, "public_key") {
                    Some(Value::String(s)) => s.clone(),
                    _ => panic!(),
                };
                let s = match hash_get(&h, "private_key") {
                    Some(Value::String(s)) => s.clone(),
                    _ => panic!(),
                };
                (p, s)
            }
            _ => panic!(),
        };

        let result = (encrypt.func)(&[
            Value::String("{\"title\":\"Hi\"}".into()),
            Value::Hash(Rc::new(RefCell::new(sub))),
            Value::String(pub_key),
            Value::String(priv_key),
        ])
        .unwrap();
        let hash = match result {
            Value::Hash(h) => h,
            other => panic!("expected hash, got {other:?}"),
        };
        let hash = hash.borrow();
        let ciphertext = match hash_get(&hash, "ciphertext") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("expected ciphertext string, got {other:?}"),
        };
        let salt = match hash_get(&hash, "salt") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("expected salt string, got {other:?}"),
        };
        let server_pub = match hash_get(&hash, "server_public_key") {
            Some(Value::String(s)) => s.clone(),
            other => panic!("expected server_public_key string, got {other:?}"),
        };
        assert!(!ciphertext.is_empty());
        assert_eq!(URL_SAFE_NO_PAD.decode(&*salt).unwrap().len(), 16);
        assert_eq!(URL_SAFE_NO_PAD.decode(&*server_pub).unwrap().len(), 65);
    }

    #[test]
    fn origin_of_strips_path_and_query() {
        assert_eq!(
            origin_of("https://fcm.googleapis.com/fcm/send/abc?x=1").as_deref(),
            Some("https://fcm.googleapis.com"),
        );
        assert_eq!(
            origin_of("https://push.example.com:8443/p").as_deref(),
            Some("https://push.example.com:8443"),
        );
        assert_eq!(
            origin_of("http://push.example.com/p").as_deref(),
            Some("http://push.example.com"),
        );
        assert!(origin_of("file:///etc/passwd").is_none());
        assert!(origin_of("ftp://push.example.com/p").is_none());
    }

    fn text(s: &str) -> Value {
        Value::String(s.into())
    }

    fn hash(pairs: &[(&str, Value)]) -> Value {
        let mut found: HashPairs = HashPairs::default();
        for (key, value) in pairs {
            found.insert(HashKey::String((*key).into()), value.clone());
        }
        Value::Hash(Rc::new(RefCell::new(found)))
    }

    fn subscription(endpoint: &str) -> Value {
        let subscriber = SecretKey::generate();
        let p256dh = URL_SAFE_NO_PAD.encode(subscriber.public_key().to_sec1_bytes());
        let auth = URL_SAFE_NO_PAD.encode([7u8; 16]);
        let keys = hash(&[("p256dh", text(&p256dh)), ("auth", text(&auth))]);
        hash(&[("endpoint", text(endpoint)), ("keys", keys)])
    }

    fn call(name: &str, args: &[Value]) -> Result<Value, String> {
        (vapid_fn(&fresh_env(), name).func)(args)
    }

    /// The claims of a token that `public_key` verifies.
    fn claims(args: &[Value], public_key: &str) -> Result<serde_json::Value, String> {
        use p256::ecdsa::{signature::Verifier, VerifyingKey};
        let Value::String(token) = call("vapid_sign", args)? else {
            return Err("not a string".into());
        };
        let bytes = |s: &str| decode_b64url(s).map_err(|e| e.to_string());
        let (input, signature) = token.rsplit_once('.').ok_or("no signature")?;
        let signature = Signature::from_slice(&bytes(signature)?).map_err(|e| e.to_string())?;
        VerifyingKey::from_sec1_bytes(&bytes(public_key)?)
            .and_then(|key| key.verify(input.as_bytes(), &signature))
            .map_err(|e| e.to_string())?;
        let (header, body) = input.split_once('.').ok_or("no claims")?;
        assert_eq!(bytes(header)?, br#"{"typ":"JWT","alg":"ES256"}"#);
        serde_json::from_slice(&bytes(body)?).map_err(|e| e.to_string())
    }

    #[test]
    fn a_token_says_who_to_whom_and_until_when() -> Result<(), String> {
        let (public_key, private_key) = generate_key_pair();
        let audience = "https://push.example.com";
        let subject = "mailto:\"a\\b\"\n\t\r\u{1}@example.com";
        let mut args = vec![text(&private_key), text(audience), text(subject)];
        let lifetime = |claims: &serde_json::Value| -> Result<u64, String> {
            Ok(claims["exp"].as_u64().ok_or("no exp")? - current_timestamp())
        };

        let signed = claims(&args, &public_key)?;
        assert_eq!(signed["aud"], audience);
        assert_eq!(signed["sub"], subject);
        let left = lifetime(&signed)?;
        assert!((43_190..=43_200).contains(&left), "{left}");

        args.push(Value::Int(600));
        let left = lifetime(&claims(&args, &public_key)?)?;
        assert!((590..=600).contains(&left), "{left}");
        args[3] = Value::Int(1);
        assert!(claims(&args, &public_key).is_ok());
        for (no, says) in [
            (Value::Int(0), "must be positive, got 0"),
            (Value::Int(-1), "must be positive, got -1"),
            (text("60"), "expects integer expiry_seconds"),
        ] {
            args[3] = no;
            let err = call("vapid_sign", &args).err().ok_or("it was signed")?;
            assert!(err.contains(says), "{err}");
        }
        Ok(())
    }

    #[test]
    fn each_builtin_counts_its_arguments() -> Result<(), String> {
        for (name, least, most) in [
            ("vapid_sign", 3, 4),
            ("vapid_encrypt", 2, 4),
            ("vapid_send", 5, 6),
        ] {
            for n in [least - 1, least, most, most + 1] {
                let err = call(name, &vec![Value::Null; n])
                    .err()
                    .ok_or("nulls were taken")?;
                let counted = err.contains(&format!("?), got {n}"));
                assert_eq!(counted, n < least || n > most, "{name} {n}: {err}");
            }
        }
        Ok(())
    }

    #[test]
    fn push_options_are_read_by_name_and_type() {
        let defaults = || PushOptions {
            ttl: 60,
            urgency: None,
            topic: None,
            exp_seconds: 43_200,
        };
        assert_eq!(PushOptions::read(None), defaults());
        assert_eq!(PushOptions::read(Some(&Value::Null)), defaults());
        let given = hash(&[
            ("ttl", Value::Int(0)),
            ("urgency", text("high")),
            ("topic", text("news")),
            ("expiry_seconds", Value::Int(1)),
            ("other", Value::Int(9)),
        ]);
        let read = PushOptions {
            ttl: 0,
            urgency: Some("high".into()),
            topic: Some("news".into()),
            exp_seconds: 1,
        };
        assert_eq!(PushOptions::read(Some(&given)), read);
        for n in [0, -1] {
            let given = hash(&[("expiry_seconds", Value::Int(n))]);
            assert_eq!(PushOptions::read(Some(&given)), defaults());
        }
        let wrong = hash(&[
            ("ttl", text("1")),
            ("urgency", Value::Int(1)),
            ("topic", Value::Null),
            ("expiry_seconds", text("1")),
        ]);
        assert_eq!(PushOptions::read(Some(&wrong)), defaults());
    }

    /// Nothing leaves for an endpoint in clear, one that is not a URL, or with
    /// a key that is no point.
    #[test]
    fn a_refused_push_says_why() -> Result<(), String> {
        let (public_key, private_key) = generate_key_pair();
        let short = URL_SAFE_NO_PAD.encode([4u8; 64]);
        let clear = "http://push.example.invalid/a";
        for (endpoint, key, says) in [
            (clear, &public_key, "must be an https:// URL, got 'http:"),
            ("push.example", &public_key, "must be an absolute http(s)"),
            (clear, &short, "(uncompressed P-256 point), got 64"),
        ] {
            let args = [
                subscription(endpoint),
                text("{}"),
                text(&private_key),
                text(key),
                text("mailto:dev@example.com"),
            ];
            let err = call("vapid_send", &args).err().ok_or("it was sent")?;
            assert!(err.contains(says), "{err}");
        }
        Ok(())
    }

    #[test]
    fn a_subscription_has_an_endpoint() {
        let found = arg_subscription_endpoint(&subscription("https://a.example/b"), "Push");
        assert_eq!(found.as_deref(), Ok("https://a.example/b"));
        for no in [
            hash(&[]),
            hash(&[("endpoint", Value::Int(1))]),
            hash(&[("url", text("x"))]),
        ] {
            let err = "Push(): subscription is missing string 'endpoint'";
            assert_eq!(arg_subscription_endpoint(&no, "Push"), Err(err.to_string()));
        }
    }
}
