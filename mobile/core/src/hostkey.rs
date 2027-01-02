//! Host keys: the one check that keeps the phone from signing in to the wrong
//! machine.
//!
//! A pairing code names the machine's host key by its SHA-256 fingerprint
//! (unpadded base64url, [`shelbi_remote_api::pairing::HostKey`]). The phone
//! accepts no other key: there is never a "trust this fingerprint?" question
//! for a machine added from a code, and a changed key stops the connection
//! before anything is signed.

use russh::keys::{HashAlg, PublicKey};
use serde::{Deserialize, Serialize};
use shelbi_remote_api::pairing::HostKey;

/// A host key as the phone keeps it: its type and SHA-256 fingerprint
/// (unpadded base64url, as the pairing code writes it).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KnownKey {
    pub kind: String,
    pub fingerprint: String,
}

impl KnownKey {
    /// The key a server presented.
    pub fn of(key: &PublicKey) -> KnownKey {
        let fp = key.fingerprint(HashAlg::Sha256);
        KnownKey {
            kind: key.algorithm().as_str().to_string(),
            fingerprint: data_encoding::BASE64URL_NOPAD.encode(fp.as_bytes()),
        }
    }

    /// `SHA256:` and standard base64, as OpenSSH prints it.
    pub fn openssh(&self) -> String {
        HostKey {
            kind: self.kind.clone(),
            fingerprint: self.fingerprint.clone(),
        }
        .openssh_fingerprint()
    }

    /// The fingerprint shortened for a line of text: `SHA256:q3Xh…Lw9fA`.
    pub fn short(&self) -> String {
        let full = self.openssh();
        let body = full.trim_start_matches("SHA256:");
        let chars: Vec<char> = body.chars().collect();
        if chars.len() <= 12 {
            return full;
        }
        let head: String = chars[..4].iter().collect();
        let tail: String = chars[chars.len() - 5..].iter().collect();
        format!("SHA256:{head}…{tail}")
    }
}

impl From<&HostKey> for KnownKey {
    fn from(key: &HostKey) -> Self {
        KnownKey {
            kind: key.kind.clone(),
            fingerprint: key.fingerprint.clone(),
        }
    }
}

/// Whether `presented` is one of `known`. The fingerprint decides; the type
/// is compared too, so a fingerprint can't be reused across types.
pub fn matches(known: &[KnownKey], presented: &KnownKey) -> bool {
    known.iter().any(|k| {
        k.fingerprint == presented.fingerprint && (k.kind.is_empty() || k.kind == presented.kind)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::ssh_key::private::{Ed25519Keypair, KeypairData};
    use russh::keys::PrivateKey;

    fn key(seed: u8) -> PublicKey {
        let pair = Ed25519Keypair::from_seed(&[seed; 32]);
        PrivateKey::new(KeypairData::Ed25519(pair), "")
            .unwrap()
            .public_key()
            .clone()
    }

    #[test]
    fn a_key_matches_itself_and_nothing_else() {
        let a = KnownKey::of(&key(1));
        let b = KnownKey::of(&key(2));
        assert_eq!(a.kind, "ssh-ed25519");
        assert!(matches(&[b.clone(), a.clone()], &a));
        assert!(!matches(std::slice::from_ref(&b), &a));
        assert!(!matches(&[], &a));
        // Same fingerprint, another type: not a match.
        let other_kind = KnownKey {
            kind: "ssh-rsa".into(),
            ..a.clone()
        };
        assert!(!matches(&[other_kind], &a));
    }

    #[test]
    fn the_fingerprint_reads_as_openssh_prints_it() {
        let k = key(1);
        let known = KnownKey::of(&k);
        assert_eq!(known.openssh(), k.fingerprint(HashAlg::Sha256).to_string());
        let short = known.short();
        assert!(
            short.starts_with("SHA256:") && short.contains('…') && short.len() < 24,
            "{short}"
        );
    }
}
