use super::*;

type Done = Result<(), Box<dyn std::error::Error>>;

const VECTORS: &str = include_str!("../../../tests/fixtures/xmlenc/vectors.json");

const ALL: [Cipher; 6] = [
    Cipher::Aes128Gcm,
    Cipher::Aes192Gcm,
    Cipher::Aes256Gcm,
    Cipher::Aes128Cbc,
    Cipher::Aes192Cbc,
    Cipher::Aes256Cbc,
];

fn named(name: &str) -> Cipher {
    match name {
        "aes128-gcm" => Cipher::Aes128Gcm,
        "aes192-gcm" => Cipher::Aes192Gcm,
        "aes256-gcm" => Cipher::Aes256Gcm,
        "aes128-cbc" => Cipher::Aes128Cbc,
        "aes192-cbc" => Cipher::Aes192Cbc,
        _ => Cipher::Aes256Cbc,
    }
}

#[test]
fn what_openssl_seals_is_opened() -> Done {
    let vectors: serde_json::Value = serde_json::from_str(VECTORS)?;
    let rows = vectors["aes"].as_array().ok_or("no vectors")?;
    assert_eq!(rows.len(), 18);
    for row in rows {
        let text = |field: &str| row[field].as_str().unwrap_or_default();
        let bytes = |field: &str| crate::hex::decode(text(field)).map_err(|e| format!("{e:?}"));
        let opened = named(text("cipher")).open(&bytes("key")?, &bytes("sealed")?)?;
        assert_eq!(opened, text("plain").as_bytes(), "{row}");
    }
    Ok(())
}

#[test]
fn what_is_sealed_is_opened_with_its_key_only() -> Done {
    for cipher in ALL {
        for length in [0, 1, 15, 16, 17, 100] {
            let plain = vec![b'x'; length];
            let (key, sealed) = cipher.seal(&plain)?;
            assert_eq!(key.len(), cipher.key_len());
            assert_eq!(cipher.open(&key, &sealed)?, plain);
            let refused = cipher.open(&key[1..], &sealed);
            assert_eq!(refused.err(), Some(FAILED.to_string()));
        }
        let (first, second) = (cipher.seal(b"same")?, cipher.seal(b"same")?);
        assert_ne!(first.0, second.0);
        assert_ne!(first.1[..12], second.1[..12]);
    }
    Ok(())
}

#[test]
fn gcm_refuses_any_edit() -> Done {
    for cipher in &ALL[..3] {
        let (key, sealed) = cipher.seal(b"the assertion")?;
        for at in 0..sealed.len() {
            let mut edited = sealed.clone();
            edited[at] ^= 1;
            assert!(cipher.open(&key, &edited).is_err(), "octet {at}");
        }
        for length in [0, 11, 12, 27] {
            assert!(cipher.open(&key, &sealed[..length]).is_err());
        }
    }
    Ok(())
}

/// One block whose last octet decrypts to `added`.
fn padded_by(added: u8) -> Result<(Vec<u8>, Vec<u8>), String> {
    let (key, mut sealed) = Cipher::Aes256Cbc.seal(b"")?;
    // An empty text pads to sixteen 16s: the IV's last octet flips the last.
    sealed[15] ^= 16 ^ added;
    Ok((key, sealed))
}

#[test]
fn cbc_reads_the_padding_from_its_last_octet() -> Done {
    for (added, left) in [(1, 15), (2, 14), (16, 0)] {
        let (key, sealed) = padded_by(added)?;
        assert_eq!(Cipher::Aes256Cbc.open(&key, &sealed)?.len(), left);
    }
    for added in [0, 17, 255] {
        let (key, sealed) = padded_by(added)?;
        let refused = Cipher::Aes256Cbc.open(&key, &sealed);
        assert_eq!(refused.err(), Some(FAILED.to_string()), "{added}");
    }
    let (key, sealed) = Cipher::Aes256Cbc.seal(b"more than one block")?;
    for length in [0, 16, 31, 33, 47] {
        assert!(Cipher::Aes256Cbc.open(&key, &sealed[..length]).is_err());
    }
    Ok(())
}
