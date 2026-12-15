//! Every algorithm signed and verified with a key of its own, and what each
//! option decides: written from the mutants nothing saw (#1161).
use super::*;

type Outcome = Result<(), String>;

const SECRET: &str = "a shared secret of thirty-two by";

/// (algorithm, private PEM, public PEM)
const KEYS: [(&str, &str, &str); 3] = [
    (
        "RS256",
        include_str!("../../../tests/fixtures/pades/rsa_key.pem"),
        include_str!("../../../tests/fixtures/pades/rsa_pub.pem"),
    ),
    (
        "ES256",
        include_str!("../../../tests/fixtures/jwt/p256_key.pem"),
        include_str!("../../../tests/fixtures/jwt/p256_pub.pem"),
    ),
    (
        "EdDSA",
        include_str!("../../../tests/fixtures/jwt/ed25519_key.pem"),
        include_str!("../../../tests/fixtures/jwt/ed25519_pub.pem"),
    ),
];

fn hash(pairs: &[(&str, Value)]) -> Value {
    let mut out = HashPairs::default();
    for (key, value) in pairs {
        out.insert(HashKey::String((*key).into()), value.clone());
    }
    Value::Hash(Rc::new(RefCell::new(out)))
}

fn text(s: &str) -> Value {
    Value::String(s.into())
}

fn call(name: &str, args: &[Value]) -> Result<Value, String> {
    let mut env = Environment::new();
    register_jwt_builtins(&mut env);
    match env.get(name) {
        Some(Value::NativeFunction(native)) => (native.func)(args),
        _ => Err(format!("no {name}")),
    }
}

fn sign(
    payload: &[(&str, Value)],
    secret: &str,
    options: &[(&str, Value)],
) -> Result<String, String> {
    // jwt_verify wants an expiry: an hour, unless the options say otherwise.
    let options = [&[("expires_in", Value::Int(3600))], options].concat();
    match call("jwt_sign", &[hash(payload), text(secret), hash(&options)])? {
        Value::String(token) => Ok(token.to_string()),
        other => Err(other.to_string()),
    }
}

/// A claim of the token, or the refusal.
fn claim(
    token: &str,
    secret: &str,
    options: &[(&str, Value)],
    name: &str,
) -> Result<Value, String> {
    match call("jwt_verify", &[text(token), text(secret), hash(options)])? {
        Value::Hash(claims) => {
            let claims = claims.borrow();
            if let Some(error) = claims.get(&HashKey::String("message".into())) {
                return Err(error.to_string());
            }
            Ok(claims
                .get(&HashKey::String(name.into()))
                .cloned()
                .unwrap_or(Value::Null))
        }
        other => Err(other.to_string()),
    }
}

/// The token's header, undecoded by the code under test.
fn header(token: &str) -> Result<JsonValue, String> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;
    let part = token.split('.').next().unwrap_or_default();
    let bytes = URL_SAFE_NO_PAD.decode(part).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

#[test]
fn each_key_signs_its_algorithm_and_its_public_half_verifies() -> Outcome {
    let payload = [("sub", text("ada"))];
    for (algorithm, private, public) in KEYS {
        let alg = ("algorithm", text(algorithm));
        // The key as the second argument, and as the option.
        for token in [
            sign(&payload, private, std::slice::from_ref(&alg))?,
            sign(&payload, "", &[alg.clone(), ("key", text(private))])?,
        ] {
            assert_eq!(header(&token)?["alg"], JsonValue::from(algorithm));
            let key = ("key", text(public));
            for options in [vec![alg.clone(), key.clone()], vec![key.clone()]] {
                let sub = claim(&token, "", &options, "sub")?;
                assert_eq!(sub.to_string(), "ada", "{algorithm}");
            }
            for (other, _, other_public) in KEYS {
                if other != algorithm {
                    let options = [alg.clone(), ("key", text(other_public))];
                    assert!(claim(&token, "", &options, "sub").is_err());
                    let options = [("algorithm", text(other)), key.clone()];
                    assert!(claim(&token, "", &options, "sub").is_err());
                }
            }
            // Never as a shared secret.
            assert!(claim(&token, public, &[], "sub").is_err());
        }
    }
    Ok(())
}

#[test]
fn each_hmac_is_its_own_algorithm() -> Outcome {
    let payload = [("sub", text("ada"))];
    for algorithm in ["HS256", "HS384", "HS512"] {
        let alg = ("algorithm", text(algorithm));
        let token = sign(&payload, SECRET, std::slice::from_ref(&alg))?;
        assert_eq!(header(&token)?["alg"], JsonValue::from(algorithm));
        assert_eq!(claim(&token, SECRET, &[], "sub")?.to_string(), "ada");
        assert_eq!(
            claim(&token, SECRET, std::slice::from_ref(&alg), "sub")?.to_string(),
            "ada"
        );
        for other in ["HS256", "HS384", "HS512"] {
            if other != algorithm {
                assert!(claim(&token, SECRET, &[("algorithm", text(other))], "sub").is_err());
            }
        }
        assert!(claim(&token, &SECRET.to_uppercase(), &[], "sub").is_err());
    }
    assert!(sign(&payload, SECRET, &[("algorithm", text("none"))]).is_err());
    assert!(sign(&payload, &SECRET[1..], &[]).is_err());
    Ok(())
}

#[test]
fn the_registered_claims_are_the_options() -> Outcome {
    let token = sign(
        &[("sub", text("ada")), ("role", text("admin"))],
        SECRET,
        &[
            ("jti", text("id-1")),
            ("iss", text("me")),
            ("kid", text("k1")),
            ("typ", text("at+jwt")),
        ],
    )?;
    let of = |name: &str| claim(&token, SECRET, &[], name).map(|v| v.to_string());
    for (name, value) in [
        ("jti", "id-1"),
        ("iss", "me"),
        ("sub", "ada"),
        ("role", "admin"),
    ] {
        assert_eq!(of(name)?, value);
    }
    assert_eq!(header(&token)?["kid"], JsonValue::from("k1"));
    assert_eq!(header(&token)?["typ"], JsonValue::from("at+jwt"));
    // A `sub` that is not a string is no subject.
    let token = sign(&[("sub", Value::Int(7))], SECRET, &[])?;
    assert!(matches!(claim(&token, SECRET, &[], "sub")?, Value::Null));
    Ok(())
}

#[test]
fn a_leeway_is_at_most_a_year() -> Outcome {
    let token = sign(&[], SECRET, &[("expires_in", Value::Int(60))])?;
    let with = |secs: i64| claim(&token, SECRET, &[("leeway", Value::Int(secs))], "iat");
    with(0)?;
    with(MAX_LEEWAY)?;
    let message = |secs: i64| with(secs).err().unwrap_or_default();
    assert!(message(MAX_LEEWAY + 1).contains("at most"));
    assert!(message(-1).contains("non-negative"));
    Ok(())
}

#[test]
fn a_token_issued_at_the_edge_of_the_leeway_is_accepted() {
    let now = current_timestamp();
    assert!(check_issued_at(None, 0).is_ok());
    assert!(check_issued_at(Some(now), 0).is_ok());
    assert!(check_issued_at(Some(now + 60), 60).is_ok());
    assert!(check_issued_at(Some(now + 3600), 60).is_err());
}

#[test]
fn several_audiences_need_the_authorized_party() {
    let claims = |aud: JsonValue| HashMap::from([("aud".to_string(), aud)]);
    let check = |claims: &HashMap<String, JsonValue>| check_authorized_party(claims, "me");
    assert!(check(&HashMap::new()).is_ok());
    assert!(check(&claims(serde_json::json!("a"))).is_ok());
    assert!(check(&claims(serde_json::json!(["a"]))).is_ok());
    assert!(check(&claims(serde_json::json!(["a", "b"]))).is_err());
    let mut named = claims(serde_json::json!(["a", "b"]));
    named.insert("azp".into(), serde_json::json!("me"));
    assert!(check(&named).is_ok());
    for other in [serde_json::json!("you"), serde_json::json!(1)] {
        named.insert("azp".into(), other);
        assert!(check(&named).is_err());
    }
}

fn base64(der: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(der)
}

/// DER `tag` around `content`, its length in the fewest bytes.
fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let len = content.len();
    let mut out = vec![tag];
    match len {
        0..=0x7f => out.push(len as u8),
        0x80..=0xff => out.extend([0x81, len as u8]),
        0x100..=0xffff => out.extend([0x82, (len >> 8) as u8, len as u8]),
        _ => out.extend([0x83, (len >> 16) as u8, (len >> 8) as u8, len as u8]),
    }
    out.extend(content);
    out
}

#[test]
fn key_material_is_recognised_whatever_its_armour() {
    for (_, private, public) in KEYS {
        for pem in [private, public] {
            assert!(looks_like_key_material(pem));
            assert!(looks_like_key_material(&format!("\n  {pem}")));
            let body: String = pem.lines().filter(|l| !l.starts_with("---")).collect();
            assert!(looks_like_key_material(&body), "{body}");
        }
    }
    assert!(looks_like_key_material("ssh-ed25519 AAAA"));
    for secret in [
        SECRET,
        "",
        "M",
        "MIIB",
        "deadbeef",
        "My secret passphrase of 32 chars!",
    ] {
        assert!(!looks_like_key_material(secret), "{secret}");
    }
}

#[test]
fn a_der_key_is_one_sequence_that_fits() {
    let key = |content: &[u8]| base64(&der(0x30, content));
    // Every way to write a length: one byte, two, three, four.
    for len in [30, 0x7d, 0x80, 0xfd, 0x100, 0xfffc, 0x1_0000] {
        for inner in [0x30, 0x02] {
            let text = key(&der(inner, &vec![1; len]));
            assert!(is_base64_der_key(&text), "{len} {inner}");
            assert!(is_base64_der_key(text.trim_end_matches('=')));
        }
    }
    // Exactly 32 bytes, the least; 31 is too short to be a key.
    assert!(is_base64_der_key(&key(&der(0x02, &[1; 28]))));
    assert!(!is_base64_der_key(&key(&der(0x02, &[1; 27]))));
    let mut longer = der(0x30, &der(0x02, &[1; 40]));
    longer.push(0);
    let mut shorter = der(0x30, &der(0x02, &[1; 40]));
    shorter.pop();
    let sequence = |length: &[u8], content: &[u8]| [&[0x30], length, content].concat();
    let inner = der(0x02, &[1; 200]);
    for (why, bytes) in [
        ("a byte after it", longer),
        ("a byte missing", shorter),
        ("an octet string inside", der(0x30, &der(0x04, &[1; 40]))),
        ("an inner length past the end", {
            let mut bytes = der(0x30, &der(0x02, &[1; 40]));
            bytes[3] += 1;
            bytes
        }),
        ("an indefinite length", sequence(&[0x80], &inner)),
        (
            "an indefinite length, read as 128",
            sequence(&[0x80], &der(0x02, &[1; 126])),
        ),
        (
            "a length of four bytes",
            sequence(&[0x84, 0, 0, 0, 203], &inner),
        ),
        (
            "a length with a zero in front",
            sequence(&[0x82, 0, 203], &inner),
        ),
        (
            "a long form for a short length",
            sequence(&[0x81, 0x7f], &der(0x02, &[1; 0x7d])),
        ),
        ("another tag", der(0x31, &der(0x02, &[1; 40]))),
    ] {
        assert!(!is_base64_der_key(&base64(&bytes)), "{why}");
    }
}

// --- `jwks`: verifying with a published key set (Apple, Google…) ----------

const JWKS: &str = include_str!("../../../tests/fixtures/jwt/jwks.json");

fn jwks_value(json: &str) -> Result<Value, String> {
    let parsed: JsonValue = serde_json::from_str(json).map_err(|e| e.to_string())?;
    json_to_value(parsed)
}

/// (algorithm, kid of its public half in JWKS)
const KIDS: [(&str, &str); 3] = [("RS256", "rsa-1"), ("ES256", "ec-1"), ("EdDSA", "ed-1")];

fn signed_with_kid(algorithm: &str, kid: &str) -> Result<String, String> {
    let (_, private, _) = KEYS
        .iter()
        .find(|(alg, _, _)| *alg == algorithm)
        .ok_or("no key")?;
    sign(
        &[("sub", text("someone"))],
        "",
        &[
            ("algorithm", text(algorithm)),
            ("key", text(private)),
            ("kid", text(kid)),
        ],
    )
}

#[test]
fn a_jwks_verifies_each_algorithm_by_the_kid_of_the_token() -> Outcome {
    for (algorithm, kid) in KIDS {
        let token = signed_with_kid(algorithm, kid)?;
        // The published set, then the bare array of keys.
        for set in [jwks_value(JWKS)?, {
            let parsed: JsonValue = serde_json::from_str(JWKS).map_err(|e| e.to_string())?;
            json_to_value(parsed["keys"].clone())?
        }] {
            let sub = claim(&token, "", &[("jwks", set.clone())], "sub")?;
            assert_eq!(sub.to_string(), "someone", "{algorithm}");
            let pinned = claim(
                &token,
                "",
                &[("jwks", set), ("algorithm", text(algorithm))],
                "sub",
            )?;
            assert_eq!(pinned.to_string(), "someone", "{algorithm} pinned");
        }
    }
    Ok(())
}

#[test]
fn a_jwks_refuses_an_unknown_kid_a_foreign_key_type_and_a_forged_signature() -> Outcome {
    let set = jwks_value(JWKS)?;
    let unknown = signed_with_kid("ES256", "rotated-away")?;
    let refusal = claim(&unknown, "", &[("jwks", set.clone())], "sub").unwrap_err();
    assert!(refusal.contains("no key in `jwks` has kid"), "{refusal}");

    // An ES256 token naming the RSA key: the key cannot verify that algorithm.
    let mismatched = signed_with_kid("ES256", "rsa-1")?;
    let refusal = claim(&mismatched, "", &[("jwks", set.clone())], "sub").unwrap_err();
    assert!(refusal.contains("RS256"), "{refusal}");

    // Signed by the RSA key but labelled as the EC one.
    let (_, rsa_private, _) = KEYS[0];
    let relabelled = sign(
        &[("sub", text("someone"))],
        "",
        &[
            ("algorithm", text("RS256")),
            ("key", text(rsa_private)),
            ("kid", text("ec-1")),
        ],
    )?;
    assert!(claim(&relabelled, "", &[("jwks", set.clone())], "sub").is_err());

    let token = signed_with_kid("ES256", "ec-1")?;
    let mut parts: Vec<String> = token.split('.').map(String::from).collect();
    let signature = parts.pop().ok_or("no signature")?;
    let flipped = if signature.starts_with('A') { "B" } else { "A" };
    parts.push(format!("{flipped}{}", &signature[1..]));
    assert!(claim(&parts.join("."), "", &[("jwks", set)], "sub").is_err());
    Ok(())
}

#[test]
fn a_token_without_kid_needs_a_set_of_one_key() -> Outcome {
    let (_, private, _) = KEYS[1];
    let token = sign(
        &[("sub", text("someone"))],
        "",
        &[("algorithm", text("ES256")), ("key", text(private))],
    )?;
    let refusal = claim(&token, "", &[("jwks", jwks_value(JWKS)?)], "sub").unwrap_err();
    assert!(refusal.contains("no `kid`"), "{refusal}");

    let parsed: JsonValue = serde_json::from_str(JWKS).map_err(|e| e.to_string())?;
    let only_ec = json_to_value(serde_json::json!([parsed["keys"][1].clone()]))?;
    assert_eq!(
        claim(&token, "", &[("jwks", only_ec)], "sub")?.to_string(),
        "someone"
    );
    Ok(())
}

#[test]
fn a_jwks_never_lends_a_symmetric_key() -> Outcome {
    // An `oct` JWK holding the HMAC secret: an HS256 token signed with it
    // must not verify, whether or not the caller names HS256.
    let secret_b64 = {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine as _;
        URL_SAFE_NO_PAD.encode(SECRET)
    };
    let oct = jwks_value(
        &serde_json::json!({"keys": [{"kty": "oct", "kid": "hs", "k": secret_b64}]}).to_string(),
    )?;
    let hmac = sign(&[("sub", text("someone"))], SECRET, &[("kid", text("hs"))])?;
    assert!(claim(&hmac, "", &[("jwks", oct.clone())], "sub").is_err());
    let raised = call(
        "jwt_verify",
        &[
            text(&hmac),
            text(""),
            hash(&[("jwks", oct.clone()), ("algorithm", text("HS256"))]),
        ],
    )
    .unwrap_err();
    assert!(raised.contains("cannot verify"), "{raised}");

    // An RS256 token pointing at the oct key is refused too.
    let (_, rsa_private, _) = KEYS[0];
    let rs = sign(
        &[("sub", text("someone"))],
        "",
        &[
            ("algorithm", text("RS256")),
            ("key", text(rsa_private)),
            ("kid", text("hs")),
        ],
    )?;
    let refusal = claim(&rs, "", &[("jwks", oct)], "sub").unwrap_err();
    assert!(refusal.contains("kty \"oct\""), "{refusal}");
    Ok(())
}

#[test]
fn a_jwks_key_for_encryption_or_another_algorithm_is_refused() -> Outcome {
    let parsed: JsonValue = serde_json::from_str(JWKS).map_err(|e| e.to_string())?;
    let mut enc = parsed["keys"][1].clone();
    enc["use"] = JsonValue::String("enc".into());
    let token = signed_with_kid("ES256", "ec-1")?;
    let refusal = claim(
        &token,
        "",
        &[("jwks", json_to_value(serde_json::json!([enc]))?)],
        "sub",
    )
    .unwrap_err();
    assert!(refusal.contains("not for signatures"), "{refusal}");

    let mut other_alg = parsed["keys"][1].clone();
    other_alg["alg"] = JsonValue::String("ES384".into());
    let refusal = claim(
        &token,
        "",
        &[("jwks", json_to_value(serde_json::json!([other_alg]))?)],
        "sub",
    )
    .unwrap_err();
    assert!(refusal.contains("ES384"), "{refusal}");
    Ok(())
}

#[test]
fn a_jwks_keeps_the_audience_and_issuer_checks() -> Outcome {
    let (_, private, _) = KEYS[1];
    let token = sign(
        &[("sub", text("someone"))],
        "",
        &[
            ("algorithm", text("ES256")),
            ("key", text(private)),
            ("kid", text("ec-1")),
            ("aud", text("com.example.app")),
            ("iss", text("https://appleid.apple.com")),
        ],
    )?;
    let set = jwks_value(JWKS)?;
    let ok = claim(
        &token,
        "",
        &[
            ("jwks", set.clone()),
            ("audience", text("com.example.app")),
            ("issuer", text("https://appleid.apple.com")),
        ],
        "sub",
    )?;
    assert_eq!(ok.to_string(), "someone");
    assert!(claim(
        &token,
        "",
        &[("jwks", set.clone()), ("audience", text("other"))],
        "sub"
    )
    .is_err());
    assert!(claim(
        &token,
        "",
        &[("jwks", set), ("issuer", text("https://evil"))],
        "sub"
    )
    .is_err());
    Ok(())
}

#[test]
fn a_malformed_jwks_option_raises() -> Outcome {
    let token = signed_with_kid("ES256", "ec-1")?;
    let (_, _, public) = KEYS[1];
    let raise = |options: &[(&str, Value)]| {
        call("jwt_verify", &[text(&token), text(""), hash(options)]).unwrap_err()
    };
    assert!(raise(&[("jwks", jwks_value(JWKS)?), ("key", text(public))]).contains("not both"));
    assert!(raise(&[("jwks", jwks_value("{\"keys\": []}")?)]).contains("no key"));
    assert!(raise(&[("jwks", text("https://appleid.apple.com/auth/keys"))]).contains("JWK Set"));
    assert!(raise(&[("jwks", jwks_value("{\"keys\": [1]}")?)]).contains("every key"));
    Ok(())
}
