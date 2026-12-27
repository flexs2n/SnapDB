use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, OsRng, Payload, rand_core::RngCore};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use zeroize::Zeroizing;

use crate::AnonymizeError;

pub const ENCRYPTED_MAGIC: &[u8; 8] = b"SNAPENC1";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const HEADER_LEN: usize = 8 + SALT_LEN + NONCE_LEN;

pub fn is_encrypted(data: &[u8]) -> bool {
    data.len() >= ENCRYPTED_MAGIC.len() && &data[..8] == ENCRYPTED_MAGIC
}

pub fn encrypt_bytes(plaintext: &[u8], passphrase: &str) -> Result<Vec<u8>, AnonymizeError> {
    if passphrase.is_empty() {
        return Err(AnonymizeError::Crypto(
            "encryption passphrase must not be empty".to_string(),
        ));
    }

    let mut salt = [0u8; SALT_LEN];
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce_bytes);

    let key = derive_key(passphrase, &salt)?;
    let cipher = ChaCha20Poly1305::new((&*key).into());

    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend_from_slice(ENCRYPTED_MAGIC);
    header.extend_from_slice(&salt);
    header.extend_from_slice(&nonce_bytes);

    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad: &header,
            },
        )
        .map_err(|_| AnonymizeError::Crypto("failed to encrypt bundle".to_string()))?;

    let mut out = Vec::with_capacity(HEADER_LEN + ciphertext.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

pub fn decrypt_bytes(data: &[u8], passphrase: &str) -> Result<Vec<u8>, AnonymizeError> {
    if !is_encrypted(data) || data.len() <= HEADER_LEN {
        return Err(AnonymizeError::DecryptionFailed);
    }
    let header = &data[..HEADER_LEN];
    let salt = &data[8..8 + SALT_LEN];
    let nonce_bytes = &data[8 + SALT_LEN..HEADER_LEN];
    let ciphertext = &data[HEADER_LEN..];

    let key = derive_key(passphrase, salt)?;
    let cipher = ChaCha20Poly1305::new((&*key).into());
    let nonce = Nonce::from_slice(nonce_bytes);

    cipher
        .decrypt(
            nonce,
            Payload {
                msg: ciphertext,
                aad: header,
            },
        )
        .map_err(|_| AnonymizeError::DecryptionFailed)
}

fn derive_key(passphrase: &str, salt: &[u8]) -> Result<Zeroizing<[u8; 32]>, AnonymizeError> {
    let params = Params::new(19_456, 2, 1, Some(32))
        .map_err(|e| AnonymizeError::Crypto(format!("argon2 params error: {e}")))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, &mut *key)
        .map_err(|e| AnonymizeError::Crypto(format!("argon2 kdf error: {e}")))?;
    Ok(key)
}
