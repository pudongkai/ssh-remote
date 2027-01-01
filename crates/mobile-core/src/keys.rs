//! Login keys created by the app.

use std::sync::Arc;

use russh::keys::ssh_key::LineEnding;
use russh::keys::{decode_secret_key, Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey};

use crate::ClientError;

/// A new key pair. The app keeps the private key in the Keychain or Keystore.
#[derive(uniffi::Record)]
pub struct KeyPair {
    /// OpenSSH format, not encrypted.
    pub private_key_pem: String,
    /// One line for `~/.ssh/authorized_keys`.
    pub public_key: String,
}

/// Creates an ed25519 key pair; `comment` ends the public key line and tells
/// the user which device it belongs to.
#[uniffi::export]
pub fn generate_ed25519(comment: String) -> Result<KeyPair, ClientError> {
    let invalid = |e: russh::keys::ssh_key::Error| ClientError::InvalidKey { reason: e.to_string() };
    let mut key = PrivateKey::random(&mut russh::keys::key::safe_rng(), Algorithm::Ed25519).map_err(invalid)?;
    // A line break would turn the rest of the comment into another entry.
    key.set_comment(comment.split_whitespace().collect::<Vec<_>>().join(" "));
    Ok(KeyPair {
        private_key_pem: key.to_openssh(LineEnding::LF).map_err(invalid)?.to_string(),
        public_key: key.public_key().to_openssh().map_err(invalid)?,
    })
}

pub(crate) fn parse_private_key(pem: &str) -> Result<PrivateKeyWithHashAlg, ClientError> {
    let key = decode_secret_key(pem, None).map_err(|e| ClientError::InvalidKey { reason: e.to_string() })?;
    if key.algorithm() != Algorithm::Ed25519 {
        return Err(ClientError::InvalidKey { reason: "只支持 ed25519 密钥".into() });
    }
    Ok(PrivateKeyWithHashAlg::new(Arc::new(key), None))
}

/// The form `ssh` and `ssh-keygen -l` show: `SHA256:...`.
pub(crate) fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_key_can_be_used_to_log_in() {
        let pair = generate_ed25519("我的 手机\nssh-ed25519 AAAA".into()).unwrap();
        assert!(pair.public_key.starts_with("ssh-ed25519 "), "{}", pair.public_key);
        assert_eq!(pair.public_key.lines().count(), 1);
        assert!(pair.public_key.ends_with("我的 手机 ssh-ed25519 AAAA"), "{}", pair.public_key);
        let private = parse_private_key(&pair.private_key_pem).unwrap();
        let public = PublicKey::from_openssh(&pair.public_key).unwrap();
        assert_eq!(private.public_key().key_data(), public.key_data());
        assert!(fingerprint(&public).starts_with("SHA256:"));
        assert_ne!(generate_ed25519(String::new()).unwrap().private_key_pem, pair.private_key_pem);
    }

    #[test]
    fn unusable_keys_are_refused() {
        assert!(matches!(parse_private_key("not a key"), Err(ClientError::InvalidKey { .. })));
    }
}
