//! RSAES-OAEP (RFC 8017, section 7.1): the key transport of XML Encryption.
//!
//! `ring` has no RSA decryption, and raising a ciphertext to the private
//! exponent with [`crate::crypto::do_modexp`] would leak the key's bits
//! through its timing. The exponentiation here is `crypto-bigint`'s
//! constant-time one, on a blinded ciphertext, and the padding is read
//! without a branch on what it holds: every failure is the same error, so
//! whoever sends the ciphertext learns nothing from it (Manger's attack
//! reads the first octet of the message through such a difference).
//!
//! PKCS#1 v1.5 decryption is left out on purpose: no error handling makes it
//! safe to offer to whoever can post a ciphertext (Bleichenbacher).

use crypto_bigint::modular::{BoxedMontyForm, BoxedMontyParams};
use crypto_bigint::{BoxedUint, Odd};
use rand_core::{OsRng, RngCore};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};
use subtle::{Choice, ConditionallySelectable, ConstantTimeEq};

/// Sizes `ring` signs with, and what a private key is held to here.
const MIN_BITS: usize = 2048;
const MAX_BITS: usize = 8192;

/// The one error a decryption gives, whatever went wrong.
const FAILED: &str = "the ciphertext cannot be decrypted with this key";

/// A hash OAEP is parameterised with: its label's, and its mask's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OaepHash {
    /// XML Encryption's default. OAEP does not rest on its collision
    /// resistance, which is what SHA-1 lost.
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl OaepHash {
    fn digest(self, parts: &[&[u8]]) -> Vec<u8> {
        fn of<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
            let mut hasher = D::new();
            for part in parts {
                hasher.update(part);
            }
            hasher.finalize().to_vec()
        }
        match self {
            OaepHash::Sha1 => of::<Sha1>(parts),
            OaepHash::Sha256 => of::<Sha256>(parts),
            OaepHash::Sha384 => of::<Sha384>(parts),
            OaepHash::Sha512 => of::<Sha512>(parts),
        }
    }
}

/// `data` XOR MGF1(`seed`) (RFC 8017, B.2.1).
fn mask(hash: OaepHash, seed: &[u8], data: &mut [u8]) {
    let size = hash.digest(&[]).len();
    for (counter, chunk) in data.chunks_mut(size).enumerate() {
        let block = hash.digest(&[seed, &(counter as u32).to_be_bytes()]);
        for (byte, mask) in chunk.iter_mut().zip(&block) {
            *byte ^= mask;
        }
    }
}

/// An RSA private key held for decryption.
pub struct RsaDecryptionKey {
    params: BoxedMontyParams,
    public_exponent: BoxedUint,
    private_exponent: BoxedUint,
    /// The modulus in octets: what every ciphertext measures.
    size: usize,
}

fn without_leading_zeros(bytes: &[u8]) -> &[u8] {
    let first = bytes.iter().position(|byte| *byte != 0);
    &bytes[first.unwrap_or(bytes.len())..]
}

impl RsaDecryptionKey {
    /// A PEM private key, PKCS#8 or PKCS#1, of 2048 to 8192 bits.
    pub fn from_pem(pem: &str) -> Result<Self, String> {
        let (n, e, d) = crate::rsa_key::parse_components(pem)?;
        let (n, e, d) = (
            without_leading_zeros(&n),
            without_leading_zeros(&e),
            without_leading_zeros(&d),
        );
        let bits = n.len() * 8 - n.first().map_or(0, |byte| byte.leading_zeros() as usize);
        if !(MIN_BITS..=MAX_BITS).contains(&bits) {
            return Err(format!(
                "the RSA private key is {bits} bits; {MIN_BITS} to {MAX_BITS} are accepted"
            ));
        }
        let malformed = || "the RSA private key is malformed".to_string();
        if e.is_empty() || d.is_empty() {
            return Err(malformed());
        }
        let precision = (n.len() * 8) as u32;
        let number = |bytes: &[u8]| {
            BoxedUint::from_be_slice(bytes, precision)
                // ignored: "longer than the modulus" is all it can say
                .map_err(|_| malformed())
        };
        let modulus = Odd::new(number(n)?).into_option().ok_or_else(malformed)?;
        Ok(Self {
            params: BoxedMontyParams::new_vartime(modulus),
            public_exponent: BoxedUint::from_be_slice_vartime(e),
            private_exponent: number(d)?,
            size: n.len(),
        })
    }

    /// `ciphertext ^ d mod n`, over as many octets as the modulus.
    fn private_operation(&self, ciphertext: &[u8]) -> Option<Vec<u8>> {
        if ciphertext.len() != self.size {
            return None;
        }
        let precision = self.params.bits_precision();
        let number = BoxedUint::from_be_slice(ciphertext, precision).ok()?;
        if number >= *self.params.modulus().as_ref() {
            return None;
        }
        // Blinded: the exponentiation runs on `c · r^e`, a number the sender
        // did not choose, and `r` is divided out of the result. One octet
        // short of the modulus, `r` is below it.
        let mut random = vec![0u8; self.size - 1];
        OsRng.fill_bytes(&mut random);
        let random = BoxedUint::from_be_slice(&random, precision).ok()?;
        let random = BoxedMontyForm::new(random, &self.params);
        let unblind = random.invert().into_option()?;
        let blinded = BoxedMontyForm::new(number, &self.params) * random.pow(&self.public_exponent);
        let plain = (blinded.pow(&self.private_exponent) * unblind).retrieve();
        // Whole limbs: the octets above the modulus are zero.
        let octets = plain.to_be_bytes();
        Some(octets[octets.len() - self.size..].to_vec())
    }

    /// The message `ciphertext` carries. `label` is empty unless the sender
    /// names one (`OAEPparams`).
    pub fn decrypt(
        &self,
        ciphertext: &[u8],
        hash: OaepHash,
        mask_hash: OaepHash,
        label: &[u8],
    ) -> Result<Vec<u8>, String> {
        // Two hashes and two octets fit in the smallest key accepted here,
        // whatever the hash.
        let label = hash.digest(&[label]);
        let mut encoded = self
            .private_operation(ciphertext)
            .ok_or_else(|| FAILED.to_string())?;
        let (first, rest) = encoded.split_at_mut(1);
        let (seed, block) = rest.split_at_mut(label.len());
        mask(mask_hash, block, seed);
        mask(mask_hash, seed, block);

        // DB = lHash || 00… || 01 || message, read in full whatever it holds.
        let (found_label, padded) = block.split_at(label.len());
        let mut good = first[0].ct_eq(&0) & found_label.ct_eq(&label);
        let mut looking = Choice::from(1);
        let mut start = 0u32;
        for (at, byte) in padded.iter().enumerate() {
            let one = byte.ct_eq(&1);
            start.conditional_assign(&(at as u32 + 1), looking & one);
            looking &= !one;
            // Before the 01, nothing but zeros.
            good &= !looking | byte.ct_eq(&0);
        }
        good &= !looking;
        if bool::from(good) {
            Ok(padded[start as usize..].to_vec())
        } else {
            Err(FAILED.to_string())
        }
    }
}

/// `message` encrypted for the public key `(n, e)`: the other half, for a
/// spec that plays the sender.
pub fn encrypt(
    n: &[u8],
    e: &[u8],
    message: &[u8],
    hash: OaepHash,
    mask_hash: OaepHash,
    label: &[u8],
) -> Result<Vec<u8>, String> {
    let n = without_leading_zeros(n);
    let label = hash.digest(&[label]);
    if 2 * label.len() + 2 + message.len() > n.len() {
        return Err(format!(
            "{} octets do not fit in a key of {}",
            message.len(),
            n.len()
        ));
    }
    let mut seed = vec![0u8; label.len()];
    OsRng.fill_bytes(&mut seed);
    let mut block = label;
    block.resize(n.len() - seed.len() - 2 - message.len(), 0);
    block.push(1);
    block.extend_from_slice(message);
    mask(mask_hash, &seed, &mut block);
    mask(mask_hash, &block, &mut seed);
    let encoded = [&[0u8][..], &seed, &block].concat();
    crate::crypto::do_modexp(&encoded, e, n)
}

#[cfg(test)]
#[path = "rsa_oaep_tests.rs"]
mod tests;
