use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    XChaCha20Poly1305, XNonce,
};
use rand::{rngs::OsRng, RngCore};
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop};

const MAGIC: &[u8; 4] = b"ENG1";
const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;
const SALT_LEN: usize = 16;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("key derivation failed: {0}")]
    Kdf(String),
    #[error("encryption failed")]
    Encrypt,
    #[error("decryption failed (wrong passphrase or corrupted ciphertext)")]
    Decrypt,
    #[error("invalid ciphertext envelope")]
    InvalidEnvelope,
    #[error("invalid salt encoding: {0}")]
    InvalidSalt(String),
}

/// 256-bit vault encryption key derived from user passphrase + vault salt.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct VaultKey([u8; KEY_LEN]);

impl VaultKey {
    /// Generate a fresh random 16-byte salt encoded as base64.
    pub fn generate_salt_b64() -> String {
        let mut salt = [0u8; SALT_LEN];
        OsRng.fill_bytes(&mut salt);
        B64.encode(salt)
    }

    /// Derive a 256-bit key using Argon2id from passphrase + base64 salt.
    pub fn derive_from_passphrase(passphrase: &str, salt_b64: &str) -> Result<Self, CryptoError> {
        let salt = B64
            .decode(salt_b64.trim())
            .map_err(|e| CryptoError::InvalidSalt(e.to_string()))?;
        if salt.len() < 8 {
            return Err(CryptoError::InvalidSalt("salt must be >= 8 bytes".into()));
        }

        // Balanced interactive Argon2id parameters (64 MiB, 3 iterations, 1 lane).
        let params =
            Params::new(64 * 1024, 3, 1, Some(KEY_LEN)).map_err(|e| CryptoError::Kdf(e.to_string()))?;
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);

        let mut key = [0u8; KEY_LEN];
        argon2
            .hash_password_into(passphrase.as_bytes(), &salt, &mut key)
            .map_err(|e| CryptoError::Kdf(e.to_string()))?;

        Ok(Self(key))
    }

    /// Construct directly from raw 32 bytes (useful for Keychain-stored master keys and tests).
    pub fn from_raw_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    pub fn to_base64(&self) -> String {
        B64.encode(self.0)
    }

    pub fn from_base64(encoded: &str) -> Result<Self, CryptoError> {
        let raw = B64
            .decode(encoded.trim())
            .map_err(|e| CryptoError::InvalidSalt(e.to_string()))?;
        let arr: [u8; KEY_LEN] = raw
            .try_into()
            .map_err(|_| CryptoError::InvalidSalt("key must be 32 bytes".into()))?;
        Ok(Self(arr))
    }

    /// Encrypt arbitrary bytes with XChaCha20-Poly1305.
    /// Envelope layout: `ENG1` (4B) || `nonce` (24B) || `ciphertext + tag`.
    /// `aad` binds ciphertext to vault/path metadata so blobs cannot be swapped across paths.
    pub fn encrypt(&self, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let cipher = XChaCha20Poly1305::new((&self.0).into());
        let mut nonce_bytes = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = XNonce::from_slice(&nonce_bytes);

        let ciphertext = cipher
            .encrypt(
                nonce,
                chacha20poly1305::aead::Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| CryptoError::Encrypt)?;

        let mut out = Vec::with_capacity(MAGIC.len() + NONCE_LEN + ciphertext.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    /// Decrypt an `ENG1` envelope and verify AAD.
    pub fn decrypt(&self, envelope: &[u8], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if envelope.len() < MAGIC.len() + NONCE_LEN + 16 || &envelope[..4] != MAGIC {
            return Err(CryptoError::InvalidEnvelope);
        }
        let nonce = XNonce::from_slice(&envelope[4..4 + NONCE_LEN]);
        let ciphertext = &envelope[4 + NONCE_LEN..];

        let cipher = XChaCha20Poly1305::new((&self.0).into());
        cipher
            .decrypt(
                nonce,
                chacha20poly1305::aead::Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map_err(|_| CryptoError::Decrypt)
    }
}

/// Fast deterministic BLAKE3 hex digest for file deduplication & change detection.
pub fn blake3_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// Deterministic keyed hash of a relative path (prevents leaking path names if desired).
pub fn keyed_path_hash(key: &VaultKey, rel_path: &str) -> String {
    blake3::keyed_hash(&key.0, rel_path.as_bytes())
        .to_hex()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_encrypt_decrypt() {
        let salt = VaultKey::generate_salt_b64();
        let key = VaultKey::derive_from_passphrase("correct-horse-battery-staple", &salt).unwrap();
        let aad = b"vault-1:captures/test.md";
        let plaintext = b"save this video and show me when I ask for editing inspo";

        let enc = key.encrypt(plaintext, aad).unwrap();
        assert_ne!(&enc, plaintext);

        let dec = key.decrypt(&enc, aad).unwrap();
        assert_eq!(dec, plaintext);

        // Wrong AAD must fail
        assert!(key.decrypt(&enc, b"vault-1:captures/other.md").is_err());

        // Wrong passphrase must fail
        let wrong_key = VaultKey::derive_from_passphrase("wrong-passphrase", &salt).unwrap();
        assert!(wrong_key.decrypt(&enc, aad).is_err());
    }

    #[test]
    fn blake3_hash_is_deterministic() {
        assert_eq!(blake3_hex(b"hello"), blake3_hex(b"hello"));
        assert_ne!(blake3_hex(b"hello"), blake3_hex(b"world"));
    }
}
