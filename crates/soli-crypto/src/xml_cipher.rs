//! The block ciphers of XML Encryption, over bytes: what an
//! `EncryptedAssertion` is sealed with. The XML around them is `Saml`'s.
//!
//! GCM authenticates what it decrypts. CBC does not: whoever holds a
//! ciphertext can edit it and learn from the answers (Jager and Somorovsky),
//! so a caller must not tell its failures apart, and what comes out is worth
//! only the signature it carries.

use aes_gcm::aead::consts::U12;
use aes_gcm::aead::Aead;
use aes_gcm::aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes_gcm::aes::{Aes128, Aes192, Aes256};
use aes_gcm::{Aes128Gcm, Aes256Gcm, AesGcm};
use rand_core::{OsRng, RngCore};

const BLOCK: usize = 16;
const GCM_NONCE: usize = 12;

/// The one error an opening gives, whatever went wrong.
const FAILED: &str = "the content cannot be decrypted with this key";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cipher {
    Aes128Gcm,
    Aes192Gcm,
    Aes256Gcm,
    Aes128Cbc,
    Aes192Cbc,
    Aes256Cbc,
}

impl Cipher {
    /// The key it takes, in octets.
    pub fn key_len(self) -> usize {
        match self {
            Cipher::Aes128Gcm | Cipher::Aes128Cbc => 16,
            Cipher::Aes192Gcm | Cipher::Aes192Cbc => 24,
            Cipher::Aes256Gcm | Cipher::Aes256Cbc => 32,
        }
    }

    /// What `sealed` (the IV, then the ciphertext) holds.
    pub fn open(self, key: &[u8], sealed: &[u8]) -> Result<Vec<u8>, String> {
        if key.len() != self.key_len() {
            return Err(FAILED.to_string());
        }
        match self {
            Cipher::Aes128Gcm => gcm_open::<Aes128Gcm>(key, sealed),
            Cipher::Aes192Gcm => gcm_open::<AesGcm<Aes192, U12>>(key, sealed),
            Cipher::Aes256Gcm => gcm_open::<Aes256Gcm>(key, sealed),
            Cipher::Aes128Cbc => cbc_open::<Aes128>(key, sealed),
            Cipher::Aes192Cbc => cbc_open::<Aes192>(key, sealed),
            Cipher::Aes256Cbc => cbc_open::<Aes256>(key, sealed),
        }
        .ok_or_else(|| FAILED.to_string())
    }

    /// `plain` under a fresh key and IV: `(key, sealed)`.
    pub fn seal(self, plain: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
        let mut key = vec![0u8; self.key_len()];
        OsRng.fill_bytes(&mut key);
        let sealed = match self {
            Cipher::Aes128Gcm => gcm_seal::<Aes128Gcm>(&key, plain),
            Cipher::Aes192Gcm => gcm_seal::<AesGcm<Aes192, U12>>(&key, plain),
            Cipher::Aes256Gcm => gcm_seal::<Aes256Gcm>(&key, plain),
            Cipher::Aes128Cbc => cbc_seal::<Aes128>(&key, plain),
            Cipher::Aes192Cbc => cbc_seal::<Aes192>(&key, plain),
            Cipher::Aes256Cbc => cbc_seal::<Aes256>(&key, plain),
        }
        .ok_or("the content cannot be encrypted")?;
        Ok((key, sealed))
    }
}

/// `IV (12) || ciphertext || tag (16)` (XML Encryption 1.1, 5.2.4).
fn gcm_open<C>(key: &[u8], sealed: &[u8]) -> Option<Vec<u8>>
where
    C: KeyInit + Aead + aes_gcm::AeadCore<NonceSize = U12>,
{
    let (nonce, ciphertext) = sealed.split_at_checked(GCM_NONCE)?;
    C::new_from_slice(key)
        .ok()?
        .decrypt(nonce.into(), ciphertext)
        .ok()
}

fn gcm_seal<C>(key: &[u8], plain: &[u8]) -> Option<Vec<u8>>
where
    C: KeyInit + Aead + aes_gcm::AeadCore<NonceSize = U12>,
{
    let mut sealed = vec![0u8; GCM_NONCE];
    OsRng.fill_bytes(&mut sealed);
    let ciphertext = C::new_from_slice(key)
        .ok()?
        .encrypt(sealed.as_slice().into(), plain)
        .ok()?;
    sealed.extend_from_slice(&ciphertext);
    Some(sealed)
}

/// `IV (16) || ciphertext`. The last octet says how many were added, itself
/// included; the others may hold anything (XML Encryption 1.1, 5.2.3).
fn cbc_open<C: KeyInit + BlockDecrypt>(key: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    if !sealed.len().is_multiple_of(BLOCK) {
        return None;
    }
    let cipher = C::new_from_slice(key).ok()?;
    let mut plain = Vec::with_capacity(sealed.len());
    for pair in sealed.windows(2 * BLOCK).step_by(BLOCK) {
        let (previous, current) = pair.split_at(BLOCK);
        let start = plain.len();
        plain.extend_from_slice(current);
        cipher.decrypt_block((&mut plain[start..]).into());
        for (byte, mask) in plain[start..].iter_mut().zip(previous) {
            *byte ^= mask;
        }
    }
    let added = usize::from(*plain.last()?);
    if !(1..=BLOCK).contains(&added) {
        return None;
    }
    plain.truncate(plain.len() - added);
    Some(plain)
}

fn cbc_seal<C: KeyInit + BlockEncrypt>(key: &[u8], plain: &[u8]) -> Option<Vec<u8>> {
    let cipher = C::new_from_slice(key).ok()?;
    let mut sealed = vec![0u8; BLOCK];
    OsRng.fill_bytes(&mut sealed);
    let added = BLOCK - plain.len() % BLOCK;
    let mut padded = plain.to_vec();
    padded.resize(plain.len() + added, added as u8);
    for block in padded.chunks(BLOCK) {
        let start = sealed.len();
        for (at, byte) in block.iter().enumerate() {
            sealed.push(byte ^ sealed[start - BLOCK + at]);
        }
        cipher.encrypt_block((&mut sealed[start..]).into());
    }
    Some(sealed)
}

#[cfg(test)]
#[path = "xml_cipher_tests.rs"]
mod tests;
