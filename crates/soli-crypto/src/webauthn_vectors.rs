//! What the CBOR reader, the authenticator data, the COSE keys and the options
//! accept at their limits: written from the mutants nothing saw (#1161).
use super::*;

type Outcome = Result<(), String>;

fn number(bytes: &[u8]) -> Result<f64, String> {
    match cbor_decode_exact(bytes)? {
        Cbor::Float(f) => Ok(f),
        other => Err(format!("{other:?}")),
    }
}

#[test]
fn cbor_floats_are_rfc_8949s() -> Outcome {
    // RFC 8949, appendix A.
    for (bytes, value) in [
        (vec![0xf9, 0x00, 0x00], 0.0),
        (vec![0xf9, 0x3c, 0x00], 1.0),
        (vec![0xf9, 0x3e, 0x00], 1.5),
        (vec![0xf9, 0x7b, 0xff], 65504.0),
        (vec![0xf9, 0x00, 0x01], 5.960464477539063e-8),
        (vec![0xf9, 0x04, 0x00], 6.103515625e-5),
        (vec![0xf9, 0xc4, 0x00], -4.0),
        (vec![0xf9, 0x7c, 0x00], f64::INFINITY),
        (vec![0xf9, 0xfc, 0x00], f64::NEG_INFINITY),
        (vec![0xfa, 0x47, 0xc3, 0x50, 0x00], 100000.0),
        (
            vec![0xfb, 0x3f, 0xf1, 0x99, 0x99, 0x99, 0x99, 0x99, 0x9a],
            1.1,
        ),
    ] {
        assert_eq!(number(&bytes)?, value, "{bytes:x?}");
    }
    assert!(number(&[0xf9, 0x80, 0x00])?.is_sign_negative());
    assert!(number(&[0xf9, 0x7e, 0x00])?.is_nan());
    Ok(())
}

#[test]
fn cbor_items_are_rfc_8949s() -> Outcome {
    for (bytes, item) in [
        (vec![0x17], Cbor::Uint(23)),
        (vec![0x18, 0x18], Cbor::Uint(24)),
        (vec![0x19, 0x03, 0xe8], Cbor::Uint(1000)),
        (vec![0x1a, 0x00, 0x0f, 0x42, 0x40], Cbor::Uint(1_000_000)),
        (
            vec![0x1b, 0x00, 0x00, 0x00, 0xe8, 0xd4, 0xa5, 0x10, 0x00],
            Cbor::Uint(1_000_000_000_000),
        ),
        (vec![0x20], Cbor::Nint(-1)),
        (vec![0x39, 0x03, 0xe7], Cbor::Nint(-1000)),
        (vec![0xf4], Cbor::Bool(false)),
        (vec![0xf5], Cbor::Bool(true)),
        (vec![0xf6], Cbor::Null),
        (vec![0xf7], Cbor::Undefined),
        (vec![0xc1, 0x05], Cbor::Tag(1, Box::new(Cbor::Uint(5)))),
        (vec![0x43, 1, 2, 3], Cbor::Bytes(vec![1, 2, 3])),
        (vec![0x80], Cbor::Array(vec![])),
        (
            vec![0x82, 0x01, 0x40],
            Cbor::Array(vec![Cbor::Uint(1), Cbor::Bytes(vec![])]),
        ),
    ] {
        assert_eq!(cbor_decode_exact(&bytes)?, item, "{bytes:x?}");
    }
    // A byte string that says one byte more than there is, after another item:
    // what is left is counted from where the reader stands.
    for bytes in [vec![0x82, 0x00, 0x42, 1], vec![0xf8, 0x00], vec![0x1c]] {
        assert!(cbor_decode_exact(&bytes).is_err(), "{bytes:x?}");
    }
    Ok(())
}

/// The same item inside `depth` containers opened by `open`.
fn nested(open: &[u8], depth: usize) -> Vec<u8> {
    let mut bytes = open.repeat(depth);
    bytes.push(0x00);
    bytes
}

#[test]
fn cbor_nests_to_its_limit_and_no_deeper() {
    // An array of one, a map's value, a tag; a key is a level too.
    for open in [&[0x81u8][..], &[0xa1, 0x01], &[0xc1]] {
        assert!(cbor_decode_exact(&nested(open, MAX_CBOR_DEPTH)).is_ok());
        assert!(cbor_decode_exact(&nested(open, MAX_CBOR_DEPTH + 1)).is_err());
    }
    let keyed = |depth: usize| {
        let mut bytes = vec![0xa1; depth];
        bytes.push(0x00);
        bytes.extend(vec![0x00; depth]);
        bytes
    };
    assert!(cbor_decode_exact(&keyed(MAX_CBOR_DEPTH)).is_ok());
    assert!(cbor_decode_exact(&keyed(MAX_CBOR_DEPTH + 1)).is_err());
}

#[test]
fn cbor_containers_hold_to_their_limit() {
    let array = |len: usize| {
        let mut bytes = vec![0x99];
        bytes.extend((len as u16).to_be_bytes());
        bytes.extend(vec![0u8; len]);
        cbor_decode_exact(&bytes)
    };
    assert!(array(MAX_CBOR_ARRAY_ITEMS).is_ok());
    assert!(array(MAX_CBOR_ARRAY_ITEMS + 1).is_err());
    // Two items short of what it declares: truncated before it is too long.
    let mut short = vec![0x99];
    short.extend((MAX_CBOR_ARRAY_ITEMS as u16 + 1).to_be_bytes());
    short.extend(vec![0u8; MAX_CBOR_ARRAY_ITEMS - 1]);
    assert_eq!(cbor_decode_exact(&short), Err("truncated CBOR".to_string()));
    let map = |len: usize| {
        let mut bytes = vec![0xb9];
        bytes.extend((len as u16).to_be_bytes());
        for key in 0..len as u16 {
            bytes.push(0x19);
            bytes.extend(key.to_be_bytes());
            bytes.push(0x00);
        }
        cbor_decode_exact(&bytes)
    };
    assert!(map(MAX_CBOR_MAP_ENTRIES).is_ok());
    assert!(map(MAX_CBOR_MAP_ENTRIES + 1).is_err());
}

/// Authenticator data holding a credential id of `len` bytes and the key `key`.
fn with_credential(len: usize, key: &[u8]) -> Vec<u8> {
    let mut data = vec![1u8; 32];
    data.push(FLAG_AT);
    data.extend([0, 0, 0, 5]);
    data.extend([9u8; 16]);
    data.extend((len as u16).to_be_bytes());
    data.extend(vec![7u8; len]);
    data.extend(key);
    data
}

#[test]
fn authenticator_data_is_read_at_its_limits() -> Outcome {
    let mut bare = vec![1u8; 32];
    bare.push(0);
    bare.extend([0, 0, 1, 2]);
    let read = parse_auth_data(&bare)?;
    assert_eq!((read.flags, read.sign_count), (0, 258));
    assert!(read.attested.is_none());
    assert!(parse_auth_data(&bare[..36]).is_err());
    for len in [1, MAX_CREDENTIAL_ID] {
        let read = parse_auth_data(&with_credential(len, &[0xa0]))?;
        let credential = read.attested.ok_or("no credential")?;
        assert_eq!(credential.credential_id, vec![7u8; len]);
        assert_eq!(credential.cose_key, [0xa0]);
        assert_eq!(credential.aaguid, [9u8; 16]);
    }
    let message = |data: &[u8]| parse_auth_data(data).err().unwrap_or_default();
    for len in [0, MAX_CREDENTIAL_ID + 1] {
        assert!(message(&with_credential(len, &[0xa0])).contains("out of range"));
    }
    let whole = with_credential(4, &[]);
    assert!(message(&whole[..37]).contains("data is truncated"));
    assert!(message(&whole[..54]).contains("data is truncated"));
    // The id is declared and not there; the id is there and the key is not.
    assert!(message(&whole[..55]).contains("id is truncated"));
    assert!(message(&whole[..58]).contains("id is truncated"));
    assert!(message(&whole).contains("public key"));
    Ok(())
}

fn cose(pairs: &[(i64, Cbor)]) -> Vec<u8> {
    fn head(major: u8, n: u64, out: &mut Vec<u8>) {
        out.push(major << 5 | 27);
        out.extend(n.to_be_bytes());
    }
    let mut out = vec![0xa0 | pairs.len() as u8];
    for (key, value) in pairs {
        match *key {
            k if k < 0 => head(1, (-1 - k) as u64, &mut out),
            k => head(0, k as u64, &mut out),
        }
        match value {
            Cbor::Uint(n) => head(0, *n, &mut out),
            Cbor::Nint(n) => head(1, (-1 - n) as u64, &mut out),
            Cbor::Bytes(b) => {
                head(2, b.len() as u64, &mut out);
                out.extend(b);
            }
            _ => out.push(0xf6),
        }
    }
    out
}

fn refused(key: &[u8]) -> String {
    match parse_cose_key(key) {
        Ok(key) => format!("accepted: {}", key.algorithm()),
        Err(message) => message,
    }
}

#[test]
fn a_cose_key_holds_to_its_lengths() {
    let rsa = |n: usize, e: usize| {
        cose(&[
            (1, Cbor::Uint(3)),
            (3, Cbor::Nint(-257)),
            (-1, Cbor::Bytes(vec![0xff; n])),
            (-2, Cbor::Bytes(vec![1; e])),
        ])
    };
    let least = MIN_RSA_MODULUS_BYTES;
    assert!(refused(&rsa(least - 1, 3)).contains("shorter than 2048"));
    assert!(refused(&rsa(least, 0)).contains("exponent"));
    assert!(refused(&rsa(least, 9)).contains("exponent"));
    for e in [1, 3, 8] {
        assert_eq!(refused(&rsa(least, e)), "accepted: -257");
    }
    let ec = |x: usize, y: usize| {
        cose(&[
            (1, Cbor::Uint(2)),
            (3, Cbor::Nint(-7)),
            (-1, Cbor::Uint(1)),
            (-2, Cbor::Bytes(vec![1; x])),
            (-3, Cbor::Bytes(vec![1; y])),
        ])
    };
    // One coordinate short is refused for its length, not as a wrong point:
    // 33 and 31 make 64 bytes too.
    for (x, y) in [(31, 32), (32, 31), (33, 31), (31, 33)] {
        assert!(refused(&ec(x, y)).contains("must be 32 bytes"), "{x} {y}");
    }
}

fn expected_with(key: &str, value: Json) -> Result<Expected, String> {
    let mut expected = json!({"challenge": "c", "origin": "https://a", "rp_id": "a"});
    expected[key] = value;
    Expected::from_json(&expected)
}

#[test]
fn what_is_expected_is_not_empty_and_not_misspelt() -> Outcome {
    for key in ["challenge", "origin", "rp_id"] {
        assert!(expected_with(key, json!("")).is_err(), "{key}");
        assert!(expected_with(key, json!(1)).is_err(), "{key}");
    }
    assert!(expected_with("origins", json!([])).is_err());
    assert!(expected_with("origins", json!(["https://a", ""])).is_err());
    assert_eq!(
        expected_with("origins", json!(["https://a", "https://b"]))?.origins,
        ["https://a", "https://b"]
    );
    let key = "require_user_verification";
    assert!(expected_with(key, json!(true))?.require_user_verification);
    assert!(!expected_with(key, json!(false))?.require_user_verification);
    assert!(!expected_with(key, Json::Null)?.require_user_verification);
    assert!(expected_with(key, json!("true")).is_err());
    assert!(expected_with("require_user_verificaton", json!(true)).is_err());
    assert!(expected_with("algorithms", json!([])).is_err());
    assert!(expected_with("algorithms", json!([-999])).is_err());
    assert_eq!(expected_with("algorithms", json!([-8]))?.algorithms, [-8]);
    assert_eq!(
        expected_with("algorithms", Json::Null)?.algorithms,
        SUPPORTED_ALGORITHMS
    );
    Ok(())
}

fn options_with(key: &str, value: Json) -> Result<Json, String> {
    let mut options = json!({"rp_id": "a", "user_id": "u", "user_name": "n"});
    options[key] = value;
    registration_options(&options).map(|made| made["options"].clone())
}

#[test]
fn registration_options_hold_to_their_limits() -> Outcome {
    let longest = "u".repeat(MAX_USER_HANDLE);
    assert_eq!(
        options_with("user_id", json!(longest))?["user"]["id"],
        json!(b64url_encode(longest.as_bytes()))
    );
    assert!(options_with("user_id", json!(format!("{longest}u"))).is_err());
    assert!(options_with("user_id", json!("")).is_err());
    assert!(options_with("user_id", Json::Null).is_err());
    assert_eq!(
        options_with("user_id", json!(42))?["user"]["id"],
        json!(b64url_encode(b"42"))
    );
    // An empty name is no name.
    for (key, at) in [("rp_name", "rp"), ("display_name", "user")] {
        let field = if at == "rp" { "name" } else { "displayName" };
        let fallback = if at == "rp" { "a" } else { "n" };
        assert_eq!(options_with(key, json!(""))?[at][field], json!(fallback));
        assert_eq!(
            options_with(key, json!("Given"))?[at][field],
            json!("Given")
        );
    }
    for timeout in [0, -1] {
        assert!(options_with("timeout", json!(timeout)).is_err());
    }
    assert_eq!(options_with("timeout", json!(1))?["timeout"], json!(1));
    assert_eq!(
        options_with("timeout", Json::Null)?["timeout"],
        json!(DEFAULT_TIMEOUT_MS)
    );
    let key = "authenticator_attachment";
    for attachment in ["platform", "cross-platform"] {
        assert_eq!(
            options_with(key, json!(attachment))?["authenticatorSelection"]
                ["authenticatorAttachment"],
            json!(attachment)
        );
    }
    assert!(options_with(key, json!("usb")).is_err());
    assert!(options_with(key, Json::Null)?["authenticatorSelection"]
        .get("authenticatorAttachment")
        .is_none());
    assert!(options_with("rp_nam", json!("x")).is_err());
    // A transport list is kept, an empty one is not.
    let excluded = |transports: Json| {
        options_with(
            "exclude_credentials",
            json!([{"id": "YQ", "transports": transports}]),
        )
        .map(|options| options["excludeCredentials"][0].clone())
    };
    assert_eq!(
        excluded(json!(["usb"]))?,
        json!({"type": "public-key", "id": "YQ", "transports": ["usb"]})
    );
    assert_eq!(
        excluded(json!([]))?,
        json!({"type": "public-key", "id": "YQ"})
    );
    Ok(())
}
