//! XML Encryption, as SAML uses it: `EncryptedAssertion` and `EncryptedID`.
//!
//! An identity provider seals the element with a fresh AES key, and that key
//! with the service provider's RSA key. Anyone who has the certificate can do
//! as much: **decrypting proves nothing about who wrote the element**. What
//! comes out is parsed, held to the same limits as the message around it, and
//! trusted only for the signature it carries — or for the one over the
//! response, which covers the sealed form.
//!
//! Every failure past the choice of algorithms is one error. AES-CBC does not
//! authenticate: were a bad padding told apart from bad XML, whoever holds a
//! sealed assertion could read it one guess at a time. For the same reason an
//! application answers every refused response alike, and keeps the reason in
//! its log.
//!
//! RSA PKCS#1 v1.5 key transport is refused by name: offering it at all is
//! the oracle.

use soli_crypto::rsa_oaep::{encrypt, OaepHash, RsaDecryptionKey};
use soli_crypto::xml_cipher::Cipher;

use super::*;

const XENC_NS: &str = "http://www.w3.org/2001/04/xmlenc#";
const XENC11_NS: &str = "http://www.w3.org/2009/xmlenc11#";
const TYPE_ELEMENT: &str = "http://www.w3.org/2001/04/xmlenc#Element";
const OAEP_MGF1P: &str = "http://www.w3.org/2001/04/xmlenc#rsa-oaep-mgf1p";
const OAEP: &str = "http://www.w3.org/2009/xmlenc11#rsa-oaep";
const RSA_1_5: &str = "http://www.w3.org/2001/04/xmlenc#rsa-1_5";

/// The most private keys a caller may give (one, and the one it replaces),
/// and the most `EncryptedKey`s an element may carry (one per recipient).
/// Each pair is an RSA operation an unauthenticated message can ask for.
const MAX_KEYS: usize = 4;

/// The content ciphers, in the order the metadata announces them: those that
/// authenticate what they seal come first.
const CIPHERS: [(&str, &str, Cipher); 6] = [
    (
        "aes256-gcm",
        "http://www.w3.org/2009/xmlenc11#aes256-gcm",
        Cipher::Aes256Gcm,
    ),
    (
        "aes192-gcm",
        "http://www.w3.org/2009/xmlenc11#aes192-gcm",
        Cipher::Aes192Gcm,
    ),
    (
        "aes128-gcm",
        "http://www.w3.org/2009/xmlenc11#aes128-gcm",
        Cipher::Aes128Gcm,
    ),
    (
        "aes256-cbc",
        "http://www.w3.org/2001/04/xmlenc#aes256-cbc",
        Cipher::Aes256Cbc,
    ),
    (
        "aes192-cbc",
        "http://www.w3.org/2001/04/xmlenc#aes192-cbc",
        Cipher::Aes192Cbc,
    ),
    (
        "aes128-cbc",
        "http://www.w3.org/2001/04/xmlenc#aes128-cbc",
        Cipher::Aes128Cbc,
    ),
];

/// `private_key` and `private_keys`: what a sealed element may be opened with.
pub(super) fn decryption_keys(obj: &Json) -> Result<Vec<RsaDecryptionKey>, String> {
    let pems = strings(obj, &["private_key", "private_keys"])?;
    if pems.len() > MAX_KEYS {
        return Err(format!("private_keys holds more than {MAX_KEYS} keys"));
    }
    pems.iter()
        .filter(|pem| !pem.trim().is_empty())
        .map(|pem| RsaDecryptionKey::from_pem(pem).map_err(|e| format!("private_key: {e}")))
        .collect()
}

/// How an `EncryptedKey` seals the content's key.
struct Transport {
    hash: OaepHash,
    mask_hash: OaepHash,
    label: Vec<u8>,
    ciphertext: Vec<u8>,
}

fn oaep_digest(uri: &str) -> Result<OaepHash, String> {
    match uri {
        "http://www.w3.org/2000/09/xmldsig#sha1" => Ok(OaepHash::Sha1),
        "http://www.w3.org/2001/04/xmlenc#sha256" => Ok(OaepHash::Sha256),
        "http://www.w3.org/2001/04/xmldsig-more#sha384" => Ok(OaepHash::Sha384),
        "http://www.w3.org/2001/04/xmlenc#sha512" => Ok(OaepHash::Sha512),
        other => Err(format!("unsupported key transport digest {other}")),
    }
}

fn mask_digest(uri: &str) -> Result<OaepHash, String> {
    match uri {
        "http://www.w3.org/2009/xmlenc11#mgf1sha1" => Ok(OaepHash::Sha1),
        "http://www.w3.org/2009/xmlenc11#mgf1sha256" => Ok(OaepHash::Sha256),
        "http://www.w3.org/2009/xmlenc11#mgf1sha384" => Ok(OaepHash::Sha384),
        "http://www.w3.org/2009/xmlenc11#mgf1sha512" => Ok(OaepHash::Sha512),
        other => Err(format!("unsupported key transport mask {other}")),
    }
}

/// The bytes of `<CipherData><CipherValue>`. A `CipherReference` would send
/// this server to fetch them: it is not followed.
fn cipher_value(sealed: &Scoped) -> Result<Vec<u8>, String> {
    let value = sealed
        .only(XENC_NS, "CipherData")?
        .only(XENC_NS, "CipherValue")?;
    decode_base64(&value.text(), "CipherValue")
}

fn transport(key: &Scoped) -> Result<Transport, String> {
    let method = key.only(XENC_NS, "EncryptionMethod")?;
    // XML Encryption 1.0 fixes the mask to SHA-1; 1.1 lets the message say.
    let mask_hash = match algorithm_of(&method, "EncryptionMethod")? {
        OAEP_MGF1P => OaepHash::Sha1,
        OAEP => match method.first(XENC11_NS, "MGF") {
            Some(mgf) => mask_digest(algorithm_of(&mgf, "MGF")?)?,
            None => OaepHash::Sha1,
        },
        RSA_1_5 => {
            return Err(
                "the key is sealed with RSA PKCS#1 v1.5, which gives the message \
                 away to whoever can post a response: switch the identity provider to RSA-OAEP"
                    .to_string(),
            )
        }
        other => return Err(format!("unsupported key transport {other}")),
    };
    let hash = match method.first(DSIG_NS, "DigestMethod") {
        Some(digest) => oaep_digest(algorithm_of(&digest, "DigestMethod")?)?,
        None => OaepHash::Sha1,
    };
    let label = match method.first(XENC_NS, "OAEPparams") {
        Some(params) => decode_base64(&params.text(), "OAEPparams")?,
        None => Vec::new(),
    };
    Ok(Transport {
        hash,
        mask_hash,
        label,
        ciphertext: cipher_value(key)?,
    })
}

/// The element sealed in `sealed` (an `EncryptedAssertion` or an
/// `EncryptedID`), as the only child of the root returned. The root declares
/// the namespaces in scope where it stood: an element is sealed as it was
/// written, and may count on declarations made above it.
pub(super) fn open(
    sealed: &Scoped,
    keys: &[RsaDecryptionKey],
    ids: &mut BTreeSet<String>,
) -> Result<Element, String> {
    let name = &sealed.el.local;
    if keys.is_empty() {
        return Err(format!(
            "the <{name}> is encrypted and no private_key was given: pass the service \
             provider's, or turn encryption off at the identity provider"
        ));
    }
    let data = sealed.only(XENC_NS, "EncryptedData")?;
    if let Some(kind) = data.attr("Type").filter(|kind| *kind != TYPE_ELEMENT) {
        return Err(format!("the <{name}> does not hold an element but {kind}"));
    }
    let method = data.only(XENC_NS, "EncryptionMethod")?;
    let algorithm = algorithm_of(&method, "EncryptionMethod")?;
    let cipher = CIPHERS
        .iter()
        .find(|(_, uri, _)| *uri == algorithm)
        .map(|(_, _, cipher)| *cipher)
        .ok_or_else(|| format!("unsupported content encryption {algorithm}"))?;
    let content = cipher_value(&data)?;

    // In the data's KeyInfo, or beside it.
    let mut wrapped = data
        .first(DSIG_NS, "KeyInfo")
        .map(|info| info.named(XENC_NS, "EncryptedKey"))
        .unwrap_or_default();
    wrapped.extend(sealed.named(XENC_NS, "EncryptedKey"));
    if wrapped.is_empty() || wrapped.len() > MAX_KEYS {
        return Err(format!(
            "the <{name}> carries {} encrypted keys; 1 to {MAX_KEYS} are accepted",
            wrapped.len()
        ));
    }
    let wrapped = wrapped
        .iter()
        .map(transport)
        .collect::<Result<Vec<_>, _>>()?;

    let opened = wrapped
        .iter()
        .flat_map(|key| keys.iter().map(move |private| (key, private)))
        .find_map(|(key, private)| {
            let content_key = private
                .decrypt(&key.ciphertext, key.hash, key.mask_hash, &key.label)
                .ok()?;
            cipher.open(&content_key, &content).ok()
        })
        .and_then(|plain| String::from_utf8(plain).ok())
        // Closing the root it is read in would leave the rest unread: the
        // reader stops after the first root.
        .filter(|xml| !xml.contains("</opened"))
        .and_then(|xml| parse_document(&in_scope_of(&data, &xml)).ok())
        .filter(holds_one_element)
        .ok_or_else(|| format!("the <{name}> cannot be read with the given private key"))?;
    refuse_hostile(&opened, ids)?;
    Ok(opened)
}

/// Whether `root` holds one element, and nothing beside it but blanks.
fn holds_one_element(root: &Element) -> bool {
    let root = Scoped::root(root);
    root.children().len() == 1 && root.text().is_empty()
}

/// `xml` inside a root that declares the namespaces in scope at `place`.
fn in_scope_of(place: &Scoped, xml: &str) -> String {
    let mut root = String::from("<opened");
    for (prefix, uri) in place.inherited.flatten() {
        match prefix.as_str() {
            "xml" => {}
            "" => root.push_str(&format!(" xmlns=\"{}\"", escape(&uri))),
            _ => root.push_str(&format!(" xmlns:{prefix}=\"{}\"", escape(&uri))),
        }
    }
    format!("{root}>{xml}</opened>")
}

/// What the metadata says this service provider can open, for the
/// `KeyDescriptor` that carries its encryption certificate.
pub(super) fn encryption_methods() -> String {
    CIPHERS
        .iter()
        .map(|(_, uri, _)| *uri)
        .chain([OAEP, OAEP_MGF1P])
        .map(|uri| format!("<md:EncryptionMethod Algorithm=\"{uri}\"/>"))
        .collect()
}

/// `xml`, one element, sealed for `certificate` with the content cipher named
/// `cipher`: an `EncryptedData`, as a spec's identity provider sends it.
pub(super) fn seal(xml: &str, certificate: &str, cipher: Option<&str>) -> Result<String, String> {
    let wanted = cipher.unwrap_or(CIPHERS[0].0);
    let (_, uri, cipher) = CIPHERS
        .iter()
        .find(|(name, _, _)| *name == wanted)
        .ok_or_else(|| {
            let names: Vec<&str> = CIPHERS.iter().map(|(name, _, _)| *name).collect();
            format!("encryption must be one of {}", names.join(", "))
        })?;
    let key = certificate_key(certificate)?;
    let (content_key, content) = cipher.seal(xml.as_bytes())?;
    let wrapped = encrypt(
        &key.n,
        &key.e,
        &content_key,
        OaepHash::Sha1,
        OaepHash::Sha1,
        &[],
    )?;
    Ok(format!(
        "<xenc:EncryptedData xmlns:xenc=\"{XENC_NS}\" Type=\"{TYPE_ELEMENT}\">\
         <xenc:EncryptionMethod Algorithm=\"{uri}\"/>\
         <ds:KeyInfo xmlns:ds=\"{DSIG_NS}\"><xenc:EncryptedKey>\
         <xenc:EncryptionMethod Algorithm=\"{OAEP_MGF1P}\"/>\
         <xenc:CipherData><xenc:CipherValue>{}</xenc:CipherValue></xenc:CipherData>\
         </xenc:EncryptedKey></ds:KeyInfo>\
         <xenc:CipherData><xenc:CipherValue>{}</xenc:CipherValue></xenc:CipherData>\
         </xenc:EncryptedData>",
        STANDARD.encode(wrapped),
        STANDARD.encode(content),
    ))
}

#[cfg(test)]
#[path = "encryption_tests.rs"]
mod tests;
