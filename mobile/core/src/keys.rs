//! The phone's keys.
//!
//! The private half of a key never reaches this core: the app keeps each key
//! in the platform's keystore (the Secure Enclave on an iPhone, the Android
//! Keystore later) and the core asks it for one thing, a signature
//! ([`PhoneKeys::sign`]). Each machine gets its own key, made when it is
//! added and deleted when it is removed from the phone.
//!
//! Keys are ECDSA P-256 (`ecdsa-sha2-nistp256`), the one kind the Secure
//! Enclave makes. The keystore answers CryptoKit's raw `r || s`; russh wants
//! the SSH signature blob after the signed data, so [`ForeignSigner`] wraps it.

use std::future::Future;
use std::sync::Arc;

use russh::keys::agent::AgentIdentity;
use russh::keys::HashAlg;

/// Why the keystore refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum KeyError {
    #[error("{message}")]
    Failed { message: String },
}

/// The platform's keystore, as the app provides it.
#[uniffi::export(with_foreign)]
pub trait PhoneKeys: Send + Sync {
    /// Make a new P-256 key named `tag` and answer its public half as an
    /// OpenSSH line (`ecdsa-sha2-nistp256 AAAA…`).
    fn create(&self, tag: String) -> Result<String, KeyError>;
    /// Sign `data` (ECDSA over SHA-256) with the key named `tag`, answering
    /// the raw 64-byte `r || s`.
    fn sign(&self, tag: String, data: Vec<u8>) -> Result<Vec<u8>, KeyError>;
    /// Delete the key named `tag`. A key that isn't there is fine.
    fn delete(&self, tag: String);
    /// Whether keys are made in hardware they can't be read out of (the
    /// Secure Enclave). False only on a simulator, which has none.
    fn hardware_backed(&self) -> bool;
}

/// The signature type the keys make.
pub const KEY_ALGORITHM: &str = "ecdsa-sha2-nistp256";

/// Why signing failed, for russh.
#[derive(Debug, thiserror::Error)]
pub enum SignError {
    #[error("the phone's key couldn't sign: {0}")]
    Key(String),
    #[error("the connection went away while signing")]
    Send(#[from] russh::SendError),
}

/// russh's outside signer, over the app's keystore.
pub struct ForeignSigner {
    pub keys: Arc<dyn PhoneKeys>,
    pub tag: String,
}

impl russh::Signer for ForeignSigner {
    type Error = SignError;

    fn auth_sign(
        &mut self,
        _key: &AgentIdentity,
        _hash_alg: Option<HashAlg>,
        mut to_sign: Vec<u8>,
    ) -> impl Future<Output = Result<Vec<u8>, Self::Error>> + Send {
        let keys = self.keys.clone();
        let tag = self.tag.clone();
        async move {
            let data = to_sign.clone();
            // The enclave (and any prompt it shows) may block: keep it off
            // the runtime's threads.
            let raw = tokio::task::spawn_blocking(move || keys.sign(tag, data))
                .await
                .map_err(|e| SignError::Key(e.to_string()))?
                .map_err(|e| SignError::Key(e.to_string()))?;
            let blob = ssh_signature(&raw)
                .ok_or_else(|| SignError::Key(format!("a {}-byte signature", raw.len())))?;
            put_string(&mut to_sign, &blob);
            Ok(to_sign)
        }
    }
}

/// `string("ecdsa-sha2-nistp256") || string(mpint r || mpint s)` from a raw
/// 64-byte `r || s`. `None` for any other length.
pub fn ssh_signature(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() != 64 {
        return None;
    }
    let mut inner = Vec::with_capacity(72);
    put_mpint(&mut inner, &raw[..32]);
    put_mpint(&mut inner, &raw[32..]);
    let mut sig = Vec::with_capacity(inner.len() + 32);
    put_string(&mut sig, KEY_ALGORITHM.as_bytes());
    put_string(&mut sig, &inner);
    Some(sig)
}

fn put_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// An SSH mpint of an unsigned big-endian number: no leading zeros, and a
/// zero byte in front when the top bit is set.
fn put_mpint(out: &mut Vec<u8>, bytes: &[u8]) {
    let start = bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len());
    let trimmed = &bytes[start..];
    if trimmed.first().is_some_and(|b| b & 0x80 != 0) {
        put_string(out, &[&[0u8][..], trimmed].concat());
    } else {
        put_string(out, trimmed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_raw_signature_becomes_an_ssh_one() {
        let mut raw = [0u8; 64];
        raw[0] = 0x80; // r needs a leading zero
        raw[31] = 1;
        raw[32] = 0; // s has leading zeros to drop
        raw[33] = 0x01;
        let sig = ssh_signature(&raw).unwrap();
        // string("ecdsa-sha2-nistp256")
        assert_eq!(&sig[..4], &19u32.to_be_bytes());
        assert_eq!(&sig[4..23], KEY_ALGORITHM.as_bytes());
        // string(mpint r || mpint s): r is 33 bytes with the 0x00, s is 31.
        let inner_len = u32::from_be_bytes(sig[23..27].try_into().unwrap()) as usize;
        assert_eq!(inner_len, 4 + 33 + 4 + 31);
        assert_eq!(&sig[27..31], &33u32.to_be_bytes());
        assert_eq!(sig[31], 0);
        assert_eq!(sig[32], 0x80);
        assert!(ssh_signature(&[0; 63]).is_none());
    }
}
