use super::*;

type Done = Result<(), Box<dyn std::error::Error>>;

const KEY: &str = include_str!("../../../tests/fixtures/saml/sp.key");
const PKCS1_KEY: &str = include_str!("../../../tests/fixtures/pades/rsa_key.pem");
const WEAK_KEY: &str = include_str!("../../../tests/fixtures/pades/rsa_1024_key.pem");
const SHORT_KEY: &str = include_str!("../../../tests/fixtures/saml/sp_2047.key");
const VECTORS: &str = include_str!("../../../tests/fixtures/xmlenc/vectors.json");

const ALL: [OaepHash; 4] = [
    OaepHash::Sha1,
    OaepHash::Sha256,
    OaepHash::Sha384,
    OaepHash::Sha512,
];

fn hash_named(name: &str) -> OaepHash {
    match name {
        "sha1" => OaepHash::Sha1,
        "sha256" => OaepHash::Sha256,
        "sha384" => OaepHash::Sha384,
        _ => OaepHash::Sha512,
    }
}

fn public(pem: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    crate::rsa_key::parse_components(pem).map(|(n, e, _)| (n, e))
}

#[test]
fn what_openssl_encrypts_is_read() -> Done {
    let key = RsaDecryptionKey::from_pem(KEY)?;
    let vectors: serde_json::Value = serde_json::from_str(VECTORS)?;
    let rows = vectors["oaep"].as_array().ok_or("no vectors")?;
    assert_eq!(rows.len(), 6);
    for row in rows {
        let text = |field: &str| row[field].as_str().unwrap_or_default();
        let bytes = |field: &str| crate::hex::decode(text(field)).map_err(|e| format!("{e:?}"));
        let (hash, mask_hash) = (hash_named(text("hash")), hash_named(text("mask_hash")));
        let label = text("label").as_bytes();
        assert_eq!(
            key.decrypt(&bytes("ciphertext")?, hash, mask_hash, label)?,
            bytes("message")?,
            "{row}"
        );
        for (hash, mask_hash, label) in [
            (OaepHash::Sha384, OaepHash::Sha512, label),
            (hash, mask_hash, &b"another label"[..]),
        ] {
            assert!(key
                .decrypt(&bytes("ciphertext")?, hash, mask_hash, label)
                .is_err());
        }
    }
    Ok(())
}

#[test]
fn a_message_of_any_length_that_fits_comes_back() -> Done {
    for pem in [KEY, PKCS1_KEY] {
        let key = RsaDecryptionKey::from_pem(pem)?;
        let (n, e) = public(pem)?;
        for hash in ALL {
            let hashed = hash.digest(&[]).len();
            let most = 256 - 2 * hashed - 2;
            for length in [0, 1, 32, most] {
                let message = vec![1u8; length];
                let sealed = encrypt(&n, &e, &message, hash, OaepHash::Sha1, b"l")?;
                assert_eq!(sealed.len(), 256);
                assert_eq!(key.decrypt(&sealed, hash, OaepHash::Sha1, b"l")?, message);
            }
            let refused = encrypt(&n, &e, &vec![1u8; most + 1], hash, OaepHash::Sha1, b"l");
            assert_eq!(
                refused.err(),
                Some(format!("{} octets do not fit in a key of 256", most + 1))
            );
        }
    }
    Ok(())
}

#[test]
fn a_ciphertext_never_repeats() -> Done {
    let (n, e) = public(KEY)?;
    let once = || encrypt(&n, &e, b"key", OaepHash::Sha1, OaepHash::Sha1, b"");
    assert_ne!(once()?, once()?);
    Ok(())
}

/// Encrypt an encoded message built by hand: its first octet, then the data
/// block, under SHA-1 and an empty label.
fn encoded(first: u8, edit: impl Fn(&mut Vec<u8>)) -> Result<Vec<u8>, String> {
    let (n, e) = public(KEY)?;
    let mut block = OaepHash::Sha1.digest(&[b""]);
    block.resize(256 - 20 - 1 - 4, 0);
    block.extend_from_slice(&[1, b'k', b'e', b'y']);
    edit(&mut block);
    let mut seed = vec![7u8; 20];
    mask(OaepHash::Sha1, &seed, &mut block);
    mask(OaepHash::Sha1, &block, &mut seed);
    crate::crypto::do_modexp(&[&[first][..], &seed, &block].concat(), &e, &n)
}

#[test]
fn every_malformed_padding_is_the_same_refusal() -> Done {
    let key = RsaDecryptionKey::from_pem(KEY)?;
    let open = |sealed: &[u8]| key.decrypt(sealed, OaepHash::Sha1, OaepHash::Sha1, b"");
    assert_eq!(open(&encoded(0, |_| {})?)?, b"key");

    let end = 256 - 20 - 1;
    let refused = [
        ("a first octet that is not zero", encoded(1, |_| {})?),
        ("another label", encoded(0, |block| block[0] ^= 1)?),
        ("another label's end", encoded(0, |block| block[19] ^= 1)?),
        ("no separator", encoded(0, |block| block[end - 4] = 0)?),
        (
            "an octet before it",
            encoded(0, |block| block[end - 5] = 2)?,
        ),
        (
            "an octet right after the label",
            encoded(0, |block| block[20] = 2)?,
        ),
    ];
    for (what, sealed) in refused {
        assert_eq!(open(&sealed).err(), Some(FAILED.to_string()), "{what}");
    }
    // The first 01 is the separator: a later one belongs to the message.
    let early = encoded(0, |block| block[end - 6] = 1)?;
    assert_eq!(open(&early)?, [0, 1, b'k', b'e', b'y']);
    Ok(())
}

#[test]
fn a_ciphertext_out_of_range_is_refused() -> Done {
    let key = RsaDecryptionKey::from_pem(KEY)?;
    let (n, _) = public(KEY)?;
    let modulus = without_leading_zeros(&n);
    let sealed = encoded(0, |_| {})?;
    let longer = [&[0u8][..], &sealed].concat();
    for bad in [&[][..], &sealed[1..], &longer, modulus, &[0xff; 256]] {
        assert!(key.private_operation(bad).is_none());
        let opened = key.decrypt(bad, OaepHash::Sha1, OaepHash::Sha1, b"");
        assert_eq!(opened.err(), Some(FAILED.to_string()));
    }
    Ok(())
}

#[test]
fn the_private_operation_is_the_plain_exponentiation() -> Done {
    let (n, _, d) = crate::rsa_key::parse_components(KEY)?;
    let key = RsaDecryptionKey::from_pem(KEY)?;
    let mut number = vec![3u8; 256];
    number[0] = 0;
    assert_eq!(
        key.private_operation(&number),
        Some(crate::crypto::do_modexp(&number, &d, &n)?)
    );
    Ok(())
}

#[test]
fn a_key_is_held_to_its_size() {
    let refused = |pem: &str| RsaDecryptionKey::from_pem(pem).err().unwrap_or_default();
    assert_eq!(
        refused(WEAK_KEY),
        "the RSA private key is 1024 bits; 2048 to 8192 are accepted"
    );
    assert_eq!(
        refused(SHORT_KEY),
        "the RSA private key is 2047 bits; 2048 to 8192 are accepted"
    );
    assert!(refused("not a key").contains("PEM"));
}

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let [.., high, low] = content.len().to_be_bytes();
    let length = match content.len() {
        0..=0x7f => vec![low],
        0x80..=0xff => vec![0x81, low],
        _ => vec![0x82, high, low],
    };
    [&[tag], &length[..], content].concat()
}

/// A PKCS#1 key of these numbers; its primes, which nothing here reads, are 1.
fn pem_of(numbers: [&[u8]; 3]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let integer = |number: &[u8]| {
        let mut number = without_leading_zeros(number).to_vec();
        if number.first().is_none_or(|first| *first >= 0x80) {
            number.insert(0, 0);
        }
        der(2, &number)
    };
    let mut key = integer(&[0]);
    for number in numbers.into_iter().chain([&[1][..]; 5]) {
        key.extend(integer(number));
    }
    let body = STANDARD.encode(der(0x30, &key));
    format!("-----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY-----\n")
}

#[test]
fn a_key_that_cannot_decrypt_is_refused_when_it_is_read() -> Done {
    let (n, e, d) = crate::rsa_key::parse_components(KEY)?;
    let (n, d) = (without_leading_zeros(&n), without_leading_zeros(&d));
    let mut even = n.to_vec();
    even[n.len() - 1] &= 0xfe;
    let long = [&[1], n].concat();
    assert!(RsaDecryptionKey::from_pem(&pem_of([n, &e, d])).is_ok());
    for numbers in [
        [&even[..], &e, d],
        [n, &[0], d],
        [n, &e, &[0]],
        [n, &e, &long],
    ] {
        assert_eq!(
            RsaDecryptionKey::from_pem(&pem_of(numbers)).err(),
            Some("the RSA private key is malformed".to_string())
        );
    }
    Ok(())
}

#[test]
fn leading_zeros_are_not_part_of_a_number() {
    assert_eq!(without_leading_zeros(&[0, 0, 5, 0]), [5, 0]);
    assert_eq!(without_leading_zeros(&[5]), [5]);
    assert!(without_leading_zeros(&[0, 0]).is_empty());
}
