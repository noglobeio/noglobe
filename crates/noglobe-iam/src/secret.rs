//! Sealing secrets (access-key secrets, TOTP secrets) under the cluster
//! master key: AES-256-GCM, random 96-bit nonce, associated data binding the
//! ciphertext to its purpose and owner so it cannot be moved to another
//! record.
//!
//! Sealed format: `version u8 (1) ‖ key id u32 BE ‖ nonce (12) ‖ ciphertext+tag`.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use zeroize::{Zeroize, ZeroizeOnDrop};

const VERSION: u8 = 1;
const NONCE_LEN: usize = 12;
const HEADER_LEN: usize = 1 + 4 + NONCE_LEN;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SecretError {
    #[error("sealed secret is malformed")]
    Malformed,
    #[error("sealed with unknown master key {0}")]
    UnknownKey(u32),
    #[error("sealed secret failed authentication (wrong key, purpose or owner, or tampered)")]
    Authentication,
}

/// A 256-bit master key with an id (for rotation). Zeroized on drop.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct MasterKey {
    id: u32,
    key: [u8; 32],
}

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MasterKey(id={})", self.id)
    }
}

impl MasterKey {
    #[must_use]
    pub fn generate(id: u32) -> Self {
        Self {
            id,
            key: crate::token::random_bytes::<32>(),
        }
    }

    #[must_use]
    pub fn from_bytes(id: u32, key: [u8; 32]) -> Self {
        Self { id, key }
    }

    #[must_use]
    pub fn id(&self) -> u32 {
        self.id
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.key
    }

    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new(&self.key.into())
    }
}

fn aad(purpose: &str, owner: &[u8]) -> Vec<u8> {
    let mut a = Vec::with_capacity(purpose.len() + owner.len() + 2);
    a.extend_from_slice(purpose.as_bytes());
    a.push(0);
    a.extend_from_slice(owner);
    a
}

/// Encrypt `plaintext` for (`purpose`, `owner`).
#[must_use]
pub fn seal(key: &MasterKey, purpose: &str, owner: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let nonce = crate::token::random_bytes::<NONCE_LEN>();
    let aad = aad(purpose, owner);
    #[allow(clippy::expect_used)]
    let ct = key
        .cipher()
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .expect("AES-GCM encryption of in-memory data cannot fail");
    let mut out = Vec::with_capacity(HEADER_LEN + ct.len());
    out.push(VERSION);
    out.extend_from_slice(&key.id.to_be_bytes());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    out
}

/// Decrypt a value produced by [`seal`], choosing the key by id.
pub fn open(
    keys: &[MasterKey],
    purpose: &str,
    owner: &[u8],
    sealed: &[u8],
) -> Result<Vec<u8>, SecretError> {
    if sealed.len() < HEADER_LEN + 16 || sealed[0] != VERSION {
        return Err(SecretError::Malformed);
    }
    let id = u32::from_be_bytes([sealed[1], sealed[2], sealed[3], sealed[4]]);
    let key = keys
        .iter()
        .find(|k| k.id == id)
        .ok_or(SecretError::UnknownKey(id))?;
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&sealed[5..HEADER_LEN]);
    let aad = aad(purpose, owner);
    key.cipher()
        .decrypt(
            &Nonce::from(nonce),
            Payload {
                msg: &sealed[HEADER_LEN..],
                aad: &aad,
            },
        )
        .map_err(|_| SecretError::Authentication)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_binding() {
        let k = MasterKey::generate(7);
        let s = seal(&k, "access-key", b"NKAAAA", b"top secret");
        assert_eq!(
            open(std::slice::from_ref(&k), "access-key", b"NKAAAA", &s).unwrap(),
            b"top secret"
        );
        assert_eq!(
            open(std::slice::from_ref(&k), "totp", b"NKAAAA", &s),
            Err(SecretError::Authentication)
        );
        assert_eq!(
            open(std::slice::from_ref(&k), "access-key", b"NKBBBB", &s),
            Err(SecretError::Authentication)
        );
        let mut t = s.clone();
        let last = t.len() - 1;
        t[last] ^= 1;
        assert_eq!(
            open(std::slice::from_ref(&k), "access-key", b"NKAAAA", &t),
            Err(SecretError::Authentication)
        );
        assert_eq!(
            open(&[MasterKey::generate(8)], "access-key", b"NKAAAA", &s),
            Err(SecretError::UnknownKey(7))
        );
        assert_eq!(
            open(&[k], "access-key", b"NKAAAA", &s[..10]),
            Err(SecretError::Malformed)
        );
    }

    #[test]
    fn rotation_keeps_old_keys_readable() {
        let old = MasterKey::generate(1);
        let new = MasterKey::generate(2);
        let s = seal(&old, "p", b"o", b"v");
        assert_eq!(open(&[new, old], "p", b"o", &s).unwrap(), b"v");
    }
}
