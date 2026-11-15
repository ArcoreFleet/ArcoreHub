//! Portable recovery wrapping, independent of Windows DPAPI.
//! Recovery codes are random 256-bit secrets, not user passwords. Never log them.
use crate::StorageError;
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub const ACKNOWLEDGMENT: &str = "I understand that I must keep my recovery key in a safe place, separate from my database backups. I will need it to restore encrypted data on another device. If I lose both access to this Windows account and my recovery key, ArcoreHub cannot recover my encrypted data.";

/// Deliberately has no Debug or Serialize implementation.
pub struct RecoveryKey(Zeroizing<[u8; 32]>);

impl RecoveryKey {
    pub fn generate() -> Result<Self, StorageError> {
        let mut key = Zeroizing::new([0; 32]);
        getrandom::fill(key.as_mut()).map_err(|_| error())?;
        Ok(Self(key))
    }
    /// Caller must display/export only in the trusted recovery flow, never logs.
    pub fn export(&self) -> Zeroizing<String> {
        Zeroizing::new(format!(
            "ARCORE1-{}",
            URL_SAFE_NO_PAD.encode(self.0.as_ref())
        ))
    }
    pub fn parse(text: &str) -> Result<Self, StorageError> {
        let encoded = text.trim().strip_prefix("ARCORE1-").ok_or_else(error)?;
        if encoded.len() != 43 {
            return Err(error());
        }
        let bytes = Zeroizing::new(URL_SAFE_NO_PAD.decode(encoded).map_err(|_| error())?);
        let key: [u8; 32] = bytes.as_slice().try_into().map_err(|_| error())?;
        Ok(Self(Zeroizing::new(key)))
    }
}

/// Portable backup metadata; contains no plaintext database or recovery key.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryEnvelope {
    version: u32,
    /// Canonical identity supplied by trusted runtime: authority/account/app/database.
    context: String,
    nonce: [u8; 12],
    ciphertext: Vec<u8>,
}

fn error() -> StorageError {
    StorageError::Key("recovery key or recovery metadata is invalid".into())
}

impl RecoveryEnvelope {
    pub fn wrap(
        key: &[u8; 32],
        recovery: &RecoveryKey,
        context: &str,
    ) -> Result<Self, StorageError> {
        if context.is_empty() || context.len() > 1024 {
            return Err(error());
        }
        let mut nonce = [0; 12];
        getrandom::fill(&mut nonce).map_err(|_| error())?;
        let cipher = Aes256Gcm::new_from_slice(recovery.0.as_ref()).map_err(|_| error())?;
        let aad = format!("arcore-recovery-v1:{context}");
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: key,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| error())?;
        Ok(Self {
            version: 1,
            context: context.into(),
            nonce,
            ciphertext,
        })
    }
    pub fn unwrap(
        &self,
        recovery: &RecoveryKey,
        expected_context: &str,
    ) -> Result<Zeroizing<Vec<u8>>, StorageError> {
        if self.version != 1 || self.context != expected_context || self.ciphertext.len() != 48 {
            return Err(error());
        }
        let cipher = Aes256Gcm::new_from_slice(recovery.0.as_ref()).map_err(|_| error())?;
        let aad = format!("arcore-recovery-v1:{expected_context}");
        let key = cipher
            .decrypt(
                Nonce::from_slice(&self.nonce),
                Payload {
                    msg: &self.ciphertext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| error())?;
        Ok(Zeroizing::new(key))
    }
}

/// Pending setup cannot produce confirmed encryption until the saved key is re-entered.
pub struct PendingEncryption {
    key: Zeroizing<[u8; 32]>,
    recovery: RecoveryKey,
    envelope: RecoveryEnvelope,
}

pub struct ConfirmedEncryption {
    key: Zeroizing<[u8; 32]>,
    pub envelope: RecoveryEnvelope,
}

impl PendingEncryption {
    pub fn new(context: &str) -> Result<Self, StorageError> {
        let mut key = Zeroizing::new([0; 32]);
        getrandom::fill(key.as_mut()).map_err(|_| error())?;
        let recovery = RecoveryKey::generate()?;
        let envelope = RecoveryEnvelope::wrap(&key, &recovery, context)?;
        Ok(Self {
            key,
            recovery,
            envelope,
        })
    }
    pub fn recovery_key(&self) -> Zeroizing<String> {
        self.recovery.export()
    }
    pub fn confirm(
        self,
        saved_key: &str,
        acknowledged: bool,
    ) -> Result<ConfirmedEncryption, StorageError> {
        if !acknowledged {
            return Err(StorageError::Invalid(
                "recovery acknowledgment is required".into(),
            ));
        }
        let supplied = RecoveryKey::parse(saved_key)?;
        // Authenticated decryption verifies the re-entered code without a secret string comparison.
        self.envelope.unwrap(&supplied, &self.envelope.context)?;
        Ok(ConfirmedEncryption {
            key: self.key,
            envelope: self.envelope,
        })
    }
}

impl ConfirmedEncryption {
    pub fn database_key(&self) -> &[u8; 32] {
        &self.key
    }
    pub fn seal_locally(
        &self,
        protector: &dyn crate::KeyProtector,
    ) -> Result<Vec<u8>, StorageError> {
        Ok(protector.seal(self.key.as_ref())?)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn recovery_requires_acknowledgment_and_correct_saved_code() {
        let pending = PendingEncryption::new("authority/account/app/db").unwrap();
        let code = pending.recovery_key();
        assert!(pending.confirm(&code, false).is_err());
        let pending = PendingEncryption::new("authority/account/app/db").unwrap();
        assert!(pending.confirm(&code, true).is_err());
    }
    #[test]
    fn portable_recovery_rejects_wrong_context_tampering_and_wrong_key() {
        let pending = PendingEncryption::new("authority/account/app/db").unwrap();
        let code = pending.recovery_key();
        let confirmed = pending.confirm(&code, true).unwrap();
        let json = serde_json::to_string(&confirmed.envelope).unwrap();
        assert!(!json.contains(code.as_str()));
        let mut imported: RecoveryEnvelope = serde_json::from_str(&json).unwrap();
        let key = RecoveryKey::parse(&code).unwrap();
        assert_eq!(
            imported
                .unwrap(&key, "authority/account/app/db")
                .unwrap()
                .as_slice(),
            confirmed.database_key()
        );
        assert!(imported.unwrap(&key, "other/account/app/db").is_err());
        assert!(
            imported
                .unwrap(
                    &RecoveryKey::generate().unwrap(),
                    "authority/account/app/db"
                )
                .is_err()
        );
        imported.ciphertext[0] ^= 1;
        assert!(imported.unwrap(&key, "authority/account/app/db").is_err());
    }
}
