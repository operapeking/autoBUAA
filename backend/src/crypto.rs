use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

/// Encrypts secrets at rest (campus password, upstream sessions, Bark key) with a key file.
pub struct Cipher(Aes256Gcm);

impl Cipher {
    pub fn load_or_create(path: &Path) -> std::io::Result<Self> {
        let key = match std::fs::read_to_string(path) {
            Ok(raw) => URL_SAFE_NO_PAD
                .decode(raw.trim().trim_end_matches('='))
                .ok()
                .filter(|k| k.len() == 32)
                .ok_or_else(|| std::io::Error::other("invalid secret key file"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut key = vec![0u8; 32];
                rand::fill(&mut key[..]);
                std::fs::write(path, URL_SAFE_NO_PAD.encode(&key))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
                }
                key
            }
            Err(e) => return Err(e),
        };
        Ok(Self(Aes256Gcm::new_from_slice(&key).expect("invalid key length")))
    }

    pub fn encrypt(&self, plaintext: &str) -> String {
        let mut nonce = [0u8; 12];
        rand::fill(&mut nonce);
        let mut out = nonce.to_vec();
        out.extend(self.0.encrypt(&Nonce::from(nonce), plaintext.as_bytes()).expect("aes-gcm encryption"));
        STANDARD.encode(out)
    }

    pub fn decrypt(&self, ciphertext: &str) -> Option<String> {
        let raw = STANDARD.decode(ciphertext).ok()?;
        let (nonce, body) = raw.split_at_checked(12)?;
        let nonce: [u8; 12] = nonce.try_into().ok()?;
        String::from_utf8(self.0.decrypt(&Nonce::from(nonce), body).ok()?).ok()
    }
}

pub fn hash_password(password: &str) -> String {
    Argon2::default().hash_password(password.as_bytes()).expect("argon2 hashing").to_string()
}

pub fn verify_password(password: &str, stored: &str) -> bool {
    PasswordHash::new(stored).is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

pub fn random_token() -> String {
    let mut buf = [0u8; 32];
    rand::fill(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

pub fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cipher_and_password_roundtrip() {
        let dir = std::env::temp_dir().join(format!("autobuaa-key-{}", random_token()));
        let cipher = Cipher::load_or_create(&dir).unwrap();
        let sealed = cipher.encrypt("密码 secret");
        assert_eq!(cipher.decrypt(&sealed).as_deref(), Some("密码 secret"));
        let reloaded = Cipher::load_or_create(&dir).unwrap();
        assert_eq!(reloaded.decrypt(&sealed).as_deref(), Some("密码 secret"));
        std::fs::remove_file(dir).unwrap();

        let hash = hash_password("hunter42");
        assert!(verify_password("hunter42", &hash));
        assert!(!verify_password("hunter43", &hash));
    }
}
