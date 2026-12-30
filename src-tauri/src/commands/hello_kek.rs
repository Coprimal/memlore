//! The Windows Hello blob, v1: how the os_kek is wrapped at rest on Windows.
//!
//! Windows Hello gives an app no secret to store, only signatures. So the wrap
//! key is derived from a signature over a per-blob challenge: the same
//! credential and the same challenge give the same signature, and only after
//! the user has passed the Hello prompt. That holds for RSASSA-PKCS1-v1_5 and
//! not for a randomised scheme, which is why [`HelloSignature::accept`] is the
//! only way to get a signature into the key derivation.
//!
//! ```text
//! "MLHK" | 0x01 | salt (32) | nonce (12) | AES-256-GCM(os_kek) (32 + tag 16)
//!
//! challenge = SHA-256("memlore/windows-hello/challenge/v1" || salt)
//! signature = Hello RSASSA-PKCS1-v1_5 with SHA-256 over the challenge
//! wrap key  = HKDF-SHA256(ikm = signature, salt = salt,
//!                         info = "memlore/windows-hello/os-kek-wrap/v1")
//! AAD       = the 49 bytes before the ciphertext || credential name (UTF-8)
//! ```
//!
//! Pure code: it builds and is tested on every OS. The prompt is in
//! `windows::hello`. Frozen by the first Windows release (format doc:
//! `docs/memory/features/encryption-model.md`).

use std::mem::ManuallyDrop;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use rand::{rngs::OsRng, RngCore};
use rsa::pkcs8::DecodePublicKey;
use sha2::{Digest, Sha256};
use zeroize::{zeroize_flat_type, Zeroizing};

const MAGIC: &[u8; 4] = b"MLHK";
const VERSION: u8 = 1;
pub const SALT_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const SALT_START: usize = MAGIC.len() + 1;
/// Everything before the ciphertext: magic, version, salt, nonce.
const HEADER_LEN: usize = SALT_START + SALT_LEN + NONCE_LEN;
/// The header, the 32-byte os_kek and the GCM tag.
const BLOB_LEN: usize = HEADER_LEN + 32 + 16;

const CHALLENGE_DOMAIN: &[u8] = b"memlore/windows-hello/challenge/v1";
const WRAP_INFO: &[u8] = b"memlore/windows-hello/os-kek-wrap/v1";

/// Why a blob or a signature is refused.
///
/// For the key store (Windows plan 6.2): `UnsupportedVersion` maps to
/// `OsKekError::Unavailable`, the rest to `OsKekError::Other`. None of them is
/// ever `NotFound`: that makes the engine drop the boot file's os_kek wrap, and
/// after a downgrade the newer version still needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelloBlobError {
    /// Written by a newer Memlore.
    UnsupportedVersion,
    /// Not a Windows Hello blob, or cut short.
    Corrupt,
    /// Not a PKCS#1 v1.5 SHA-256 signature of this credential over the
    /// challenge. The text says why.
    SignatureRefused(String),
    /// The blob does not open: another credential or credential name, or
    /// changed bytes. AES-GCM cannot tell these apart.
    WrongKey,
}

/// A fresh random salt, one per blob.
pub fn new_salt() -> [u8; SALT_LEN] {
    let mut salt = [0u8; SALT_LEN];
    OsRng.fill_bytes(&mut salt);
    salt
}

/// What Windows Hello signs for a blob with this salt.
pub fn challenge(salt: &[u8; SALT_LEN]) -> [u8; 32] {
    Sha256::new()
        .chain_update(CHALLENGE_DOMAIN)
        .chain_update(salt)
        .finalize()
        .into()
}

/// The salt of a v1 blob, to rebuild its challenge before the prompt.
pub fn blob_salt(blob: &[u8]) -> Result<[u8; SALT_LEN], HelloBlobError> {
    // The version before the length: a later layout may have another one.
    match blob.strip_prefix(MAGIC).and_then(|rest| rest.first()) {
        Some(&VERSION) if blob.len() == BLOB_LEN => {}
        Some(&VERSION) | None => return Err(HelloBlobError::Corrupt),
        Some(_) => return Err(HelloBlobError::UnsupportedVersion),
    }
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&blob[SALT_START..][..SALT_LEN]);
    Ok(salt)
}

/// The cipher with its expanded key, overwritten where it lies when it goes.
/// `aes-gcm` does not wipe it, and `aes` only behind a feature that would change it
/// for the whole app. Not covered: copies that moves left on the stack, and the
/// state of HKDF.
struct WipedCipher(ManuallyDrop<Aes256Gcm>);

impl Drop for WipedCipher {
    fn drop(&mut self) {
        let cipher: *mut Aes256Gcm = &mut *self.0;
        // SAFETY: `cipher` points to a valid value that we own. Its bytes are
        // only overwritten, and nothing reads or drops it afterwards.
        unsafe { zeroize_flat_type(cipher) };
    }
}

/// A Hello signature that passed the gate: secret, since the wrap key comes
/// from it. It keeps the salt it was accepted for, so a blob cannot be sealed
/// with a salt whose challenge was never signed.
pub struct HelloSignature {
    signature: Zeroizing<Vec<u8>>,
    salt: [u8; SALT_LEN],
}

impl HelloSignature {
    /// Accepts only an RSASSA-PKCS1-v1_5 SHA-256 signature over the challenge of
    /// `salt` that verifies against the credential's public key (X.509
    /// SubjectPublicKeyInfo, DER). Any other scheme (PSS, ECDSA) may sign with a
    /// random value: the key derived today could not be derived again, so it is
    /// refused before anything is wrapped with it.
    pub fn accept(
        public_key_spki: &[u8],
        salt: &[u8; SALT_LEN],
        signature: Zeroizing<Vec<u8>>,
    ) -> Result<Self, HelloBlobError> {
        let refused = |what: &str, e: String| {
            HelloBlobError::SignatureRefused(format!("the Windows Hello {what}: {e}"))
        };
        let key = rsa::PublicKey::from_public_key_der(public_key_spki)
            .map_err(|e| refused("key is not a usable RSA key", e.to_string()))?;
        // `rsa::sha2` is a newer major version than this crate's `sha2`.
        key.pkcs1v15_verify::<rsa::sha2::Sha256>(&challenge(salt), &signature)
            .map_err(|e| refused("signature is not PKCS#1 v1.5 SHA-256", e.to_string()))?;
        Ok(Self {
            signature,
            salt: *salt,
        })
    }

    fn cipher(&self) -> WipedCipher {
        let mut key = Zeroizing::new([0u8; 32]);
        Hkdf::<Sha256>::new(Some(&self.salt), &self.signature)
            .expand(WRAP_INFO, key.as_mut())
            .expect("HKDF expand: 32 bytes is always within the 255*HashLen limit");
        let cipher = Aes256Gcm::new_from_slice(key.as_ref()).expect("the key is 32 bytes");
        WipedCipher(ManuallyDrop::new(cipher))
    }
}

/// Wraps the os_kek under the signature, in a blob with the signature's salt.
pub fn seal(os_kek: &[u8; 32], signature: &HelloSignature, credential_name: &str) -> Vec<u8> {
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    seal_with_nonce(os_kek, signature, &nonce, credential_name)
}

fn seal_with_nonce(
    os_kek: &[u8; 32],
    signature: &HelloSignature,
    nonce: &[u8; NONCE_LEN],
    credential_name: &str,
) -> Vec<u8> {
    let mut blob = Vec::with_capacity(BLOB_LEN);
    blob.extend_from_slice(MAGIC);
    blob.push(VERSION);
    blob.extend_from_slice(&signature.salt);
    blob.extend_from_slice(nonce);
    let payload = Payload {
        msg: os_kek,
        aad: &aad(&blob, credential_name),
    };
    let sealed = signature
        .cipher()
        .0
        .encrypt(Nonce::from_slice(nonce), payload)
        .expect("AES-GCM fails only on gigabytes of input");
    blob.extend_from_slice(&sealed);
    blob
}

/// Unwraps the os_kek. Fails on any changed byte, another credential name or
/// another credential's signature.
pub fn open(
    blob: &[u8],
    signature: &HelloSignature,
    credential_name: &str,
) -> Result<Zeroizing<Vec<u8>>, HelloBlobError> {
    // Checks the layout. A salt other than the signature's fails in the AAD.
    blob_salt(blob)?;
    let (header, sealed) = blob.split_at(HEADER_LEN);
    let payload = Payload {
        msg: sealed,
        aad: &aad(header, credential_name),
    };
    signature
        .cipher()
        .0
        .decrypt(
            Nonce::from_slice(&header[HEADER_LEN - NONCE_LEN..]),
            payload,
        )
        .map(Zeroizing::new)
        .map_err(|_| HelloBlobError::WrongKey)
}

fn aad(header: &[u8], credential_name: &str) -> Vec<u8> {
    [header, credential_name.as_bytes()].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Made outside this code with a throwaway 2048-bit key (OpenSSL), whose
    // private half was deleted, and Python's `cryptography` for GOLDEN_BLOB:
    //   openssl dgst -sha256 -sign key.pem challenge.bin                    (PKCS1V15)
    //   ... -sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:32         (PSS)
    const SPKI: &str = "\
        30820122300d06092a864886f70d01010105000382010f003082010a0282010100c8c0a97880d2a87e66\
        cd06a4b603626ca0b4b7e83ef89a0785a9744fdd40ec34863bcbb901a75ee56f2edc87e94deb39d8f362\
        15adb0ced0a3caf942a49831ff5581b989fa35b4b099a17a0439e6f3b692b5abcde48181ab3c03cc86f3\
        04cdb2a8f975611380bd5490ddaf9eee4711dbeff92c12fd6ac4e335bfc3f53ec96c11e98d97f2d52bcc\
        afad80beffb18cfc296ff140dfb38f40b4e687e8523412e6ecbcc34c3b7124ec3783d783d74830d8174a\
        048dfd845ce826755ff75c06c3df7942396f8f357bc0686d2192ecca40f870a2476fd49d74dd9bd96396\
        4db79457d1254d02fc70d8b8bb9973558665437753264c6b46b54b8748ba0ce87e688a4f270203010001";
    const PKCS1V15: &str = "\
        96e2dee40f79ce9b7a0c0d37a9283761457041127ae3baffc91a4c4d627749e5e4c7c242fc6654fdadf2\
        4bc3c57654f108b81d5544b694ac0b17a53a702bb8548eb3bc67111b8087255f8d10c805c78149eabf3e\
        72a04908540e52053718a8041cdaebf7091b295851162d3374da69a6a6dbb4271a8064a494163b00e8b8\
        fd09aa9b60a4e39bff8341695c27a4351183bc44e7aa6a2acf61c53fec7648b7ca82a7d94284d976860d\
        70fa85a449848579d66be19e4aecdfd7bb88857c4396e71322ea96bda0e2150485b724e4631357d3b05a\
        e52b38ce960b8e519ea909c017ace322507cfbb72a49bd3acdcec136e41ab3e1121151e93ca837d108ce\
        39a7425b";
    const PSS: &str = "\
        8c600816bb50b0f182b0a3943c2db7e53e931238227d9f40a402434542857a186012d8ebcff22d55352c\
        385c46ae0fdcabde986d6b4b21fe71eaf32c0d2f44e0b85432ab4641dca190eef93fda5530f213cc5d86\
        fc080cffd6fb675cd45f1e71e665df99e102470cde2c6bc772ce2d72b97f01e94f1ec2cad5b2edaa3318\
        322b65eea4d9d9bc2c22f092ce41eb4508b403efff4f52eab7f1f9b2daafa4fa644fcceaf254bb095dea\
        59ea4ffa49a0eaf8ccb4b60d910c87224c3e19e93b40907aae641e4d10254f3866912f56b5eca26fb8f0\
        871941816f9a8383b34d122d8af18709ec057e4bc5dc0bf2baabae534797559b1b07337173bc12f52c99\
        004510e0";
    const GOLDEN_BLOB: &str = "\
        4d4c484b0111111111111111111111111111111111111111111111111111111111111111112222222222\
        222222222222221607b5ba93dc2c50120ba8cf66e774dee79731dfa3d1d458765418115ed07233ec0051\
        14b8af4aeb58503867ef608bf0";

    const SALT: [u8; SALT_LEN] = [0x11; SALT_LEN];
    const NONCE: [u8; NONCE_LEN] = [0x22; NONCE_LEN];
    const OS_KEK: [u8; 32] = [0x33; 32];
    const NAME: &str = "app.memlore.os-kek";

    fn accept(signature_hex: &str) -> Result<HelloSignature, HelloBlobError> {
        let signature = Zeroizing::new(hex::decode(signature_hex).unwrap());
        HelloSignature::accept(&hex::decode(SPKI).unwrap(), &SALT, signature)
    }

    /// Frozen from the first Windows release on (approved 2026-12-30): a blob on a
    /// user's disk must open in every later version. After that, never change
    /// this vector; a new layout is a new version byte.
    #[test]
    fn golden_blob_v1_is_frozen() {
        let signature = accept(PKCS1V15).unwrap();
        let blob = seal_with_nonce(&OS_KEK, &signature, &NONCE, NAME);
        assert_eq!(hex::encode(&blob), GOLDEN_BLOB);
        assert_eq!(blob_salt(&blob).unwrap(), SALT);
        assert_eq!(*open(&blob, &signature, NAME).unwrap(), OS_KEK);
    }

    #[test]
    fn tampered_blob_or_other_credential_name_is_refused() {
        let signature = accept(PKCS1V15).unwrap();
        let blob = hex::decode(GOLDEN_BLOB).unwrap();
        for i in 0..blob.len() {
            let mut bad = blob.clone();
            bad[i] ^= 1;
            assert!(open(&bad, &signature, NAME).is_err(), "byte {i}");
        }
        assert!(open(&blob[..BLOB_LEN - 1], &signature, NAME).is_err());
        assert!(open(&blob, &signature, "app.memlore.dev.os-kek").is_err());
    }

    /// After a downgrade the older version must see that the blob is newer, not
    /// take it for a damaged one.
    #[test]
    fn newer_blob_version_is_unsupported_not_corrupt() {
        let mut newer = hex::decode(GOLDEN_BLOB).unwrap();
        newer[4] = 0x02;
        newer.extend_from_slice(&[0; 8]);
        let signature = accept(PKCS1V15).unwrap();
        assert_eq!(blob_salt(&newer), Err(HelloBlobError::UnsupportedVersion));
        assert_eq!(
            open(&newer, &signature, NAME).unwrap_err(),
            HelloBlobError::UnsupportedVersion
        );
    }

    /// A PSS signature differs on every call, so a key derived from it is lost
    /// at once: the gate must refuse it even though it is valid.
    #[test]
    fn gate_accepts_pkcs1v15_and_refuses_everything_else() {
        assert!(accept(PKCS1V15).is_ok());

        let spki = hex::decode(SPKI).unwrap();
        rsa::PublicKey::from_public_key_der(&spki)
            .unwrap()
            .pss_verify::<rsa::sha2::Sha256>(&challenge(&SALT), &hex::decode(PSS).unwrap())
            .expect("the PSS vector is a valid signature");
        assert!(matches!(
            accept(PSS),
            Err(HelloBlobError::SignatureRefused(_))
        ));

        let other_salt = [0x12; SALT_LEN];
        let signature = Zeroizing::new(hex::decode(PKCS1V15).unwrap());
        assert!(HelloSignature::accept(&spki, &other_salt, signature).is_err());
    }
}
