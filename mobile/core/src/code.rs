//! Reading what the user scanned, pasted or typed into what the confirm
//! sheet shows ([`PairingOffer`]).
//!
//! Three ways in, one shape out:
//!
//! - **A pairing code**, scanned or pasted (`shelbi remote pair --url`
//!   prints it): it names the host key, so nothing is asked.
//! - **A Tailscale SSH machine's code**: the same, with no one-time key.
//! - **A Tailscale SSH machine by address** ([`tailnet_code`]): the phone
//!   reads the host key from the machine and shows it once to check, since it
//!   can't read the tailnet's list of keys itself.

use shelbi_remote_api::pairing::{CodeError, HostKey, PairingCode, CODE_VERSION};

use crate::error::CoreError;
use crate::hostkey::{self, KnownKey};
use crate::store::Machine;

/// What the confirm sheet shows, and what [`crate::Core::add`] takes back.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PairingOffer {
    /// The code, as read: handed back to add the machine.
    pub code: String,
    /// The machine's name.
    pub machine: String,
    pub user: String,
    pub port: u16,
    /// The first (best) address.
    pub address: String,
    /// The host key, shortened (`SHA256:q3Xh…Lw9fA`).
    pub host_key: String,
    /// The host key in full, as OpenSSH prints it.
    pub host_key_full: String,
    /// The host key's type (`ssh-ed25519`).
    pub host_key_kind: String,
    /// On Tailscale SSH: no key is added, the phone signs in by tailnet
    /// identity.
    pub tailscale_ssh: bool,
    /// The host key was read from the machine rather than a code, so the
    /// sheet shows it to check.
    pub confirm_host_key: bool,
    /// When the code stops working, Unix seconds.
    pub expires_at: Option<i64>,
    /// A machine already on this phone that this one replaces (same user,
    /// same host key), by id.
    pub replaces: Option<String>,
}

/// Read `text` (a `shelbi-remote://pair?…` link) at `now`.
pub fn offer(text: &str, now: i64, machines: &[Machine]) -> Result<PairingOffer, CoreError> {
    let code = PairingCode::parse(text.trim()).map_err(|e| match e {
        CodeError::NotAPairingCode => CoreError::BadCode {
            message: "That isn't a Shelbi pairing code. On the machine, run shelbi remote pair, or choose Settings ▸ \
                      Phones ▸ Add Phone."
                .into(),
        },
        other => CoreError::BadCode { message: other.to_string() },
    })?;
    if code.is_expired(now.max(0) as u64) {
        return Err(CoreError::Expired {
            message: format!(
                "This code has expired. Show a new one on {}.",
                name_of(&code)
            ),
        });
    }
    let key = KnownKey::from(&code.host_keys[0]);
    let known: Vec<KnownKey> = code.host_keys.iter().map(KnownKey::from).collect();
    let replaces = machines
        .iter()
        .find(|m| m.user == code.user && known.iter().any(|k| hostkey::matches(&m.host_keys, k)))
        .map(|m| m.id.clone());
    Ok(PairingOffer {
        code: text.trim().to_string(),
        machine: name_of(&code),
        user: code.user.clone(),
        port: code.port,
        address: code.addresses[0].clone(),
        host_key: key.short(),
        host_key_full: key.openssh(),
        host_key_kind: key.kind.clone(),
        tailscale_ssh: code.tailscale_ssh,
        confirm_host_key: false,
        expires_at: (code.expires > 0).then_some(code.expires as i64),
        replaces,
    })
}

/// The machine's name from a code: its own, or its first address's first
/// label.
pub fn name_of(code: &PairingCode) -> String {
    if !code.machine.trim().is_empty() {
        return code.machine.trim().to_string();
    }
    code.addresses
        .first()
        .map(|a| short_name(a))
        .unwrap_or_else(|| "machine".into())
}

fn short_name(address: &str) -> String {
    if address.parse::<std::net::IpAddr>().is_ok() {
        return address.to_string();
    }
    address.split('.').next().unwrap_or(address).to_string()
}

/// Check what was typed for a Tailscale SSH machine: its address, the user
/// and the port.
pub fn check_tailnet_details(address: &str, user: &str, port: u16) -> Result<(), CoreError> {
    let bad = |message: &str| {
        Err(CoreError::BadCode {
            message: message.into(),
        })
    };
    if address.trim().is_empty() {
        return bad(
            "Type the machine's name on your tailnet, like devbox or devbox.tail4e2a.ts.net.",
        );
    }
    if address
        .trim()
        .chars()
        .any(|c| c.is_whitespace() || c == '/' || c == '@')
    {
        return bad("Type only the machine's name or address, without a user or a path.");
    }
    if user.trim().is_empty() || user.trim().chars().any(char::is_whitespace) {
        return bad("Type the user to sign in as on that machine.");
    }
    if port == 0 {
        return bad("The port has to be a number from 1 to 65535.");
    }
    Ok(())
}

/// A Tailscale SSH machine's code, made on the phone from what was typed and
/// the host key the machine presented.
pub fn tailnet_code(address: &str, user: &str, port: u16, key: &KnownKey) -> String {
    PairingCode {
        version: CODE_VERSION,
        machine: short_name(address.trim()),
        user: user.trim().to_string(),
        port,
        addresses: vec![address.trim().to_string()],
        host_keys: vec![HostKey {
            kind: key.kind.clone(),
            fingerprint: key.fingerprint.clone(),
        }],
        one_time_key: None,
        expires: 0,
        tailscale_ssh: true,
    }
    .to_url()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(expires: u64) -> String {
        PairingCode {
            version: 1,
            machine: "studio".into(),
            user: "sam".into(),
            port: 22,
            addresses: vec!["studio.tail4e2a.ts.net".into(), "studio.local".into()],
            host_keys: vec![HostKey {
                kind: "ssh-ed25519".into(),
                fingerprint: "q3XhAAAAbbbbCCCCddddEEEEffffLw9fA".into(),
            }],
            one_time_key: Some("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8".into()),
            expires,
            tailscale_ssh: false,
        }
        .to_url()
    }

    #[test]
    fn a_code_reads_into_what_the_sheet_shows() {
        let o = offer(&format!("  {}\n", code(2_000)), 1_000, &[]).unwrap();
        assert_eq!(
            (o.machine.as_str(), o.user.as_str(), o.port),
            ("studio", "sam", 22)
        );
        assert_eq!(o.address, "studio.tail4e2a.ts.net");
        assert_eq!(o.host_key, "SHA256:q3Xh…Lw9fA");
        assert_eq!(o.expires_at, Some(2_000));
        assert!(!o.tailscale_ssh && !o.confirm_host_key && o.replaces.is_none());
        assert_eq!(o.code, code(2_000), "handed back trimmed");
    }

    #[test]
    fn an_expired_code_or_something_else_is_refused_with_why() {
        assert!(
            matches!(offer(&code(2_000), 2_000, &[]), Err(CoreError::Expired { message }) if message.contains("studio"))
        );
        assert!(matches!(
            offer("https://example.com", 0, &[]),
            Err(CoreError::BadCode { .. })
        ));
        let newer = code(2_000).replace("v=1", "v=9");
        let Err(CoreError::BadCode { message }) = offer(&newer, 0, &[]) else {
            panic!()
        };
        assert!(message.contains("Update Shelbi Remote"), "{message}");
    }

    #[test]
    fn pairing_a_machine_again_replaces_the_old_one() {
        let mut old = crate::store::tests::machine("studio");
        old.id = "studio".into();
        old.host_keys = vec![KnownKey {
            kind: "ssh-ed25519".into(),
            fingerprint: "q3XhAAAAbbbbCCCCddddEEEEffffLw9fA".into(),
        }];
        assert_eq!(
            offer(&code(2_000), 0, &[old]).unwrap().replaces.as_deref(),
            Some("studio")
        );
    }

    #[test]
    fn a_tailnet_machine_by_address_becomes_a_code() {
        assert!(check_tailnet_details("devbox", "sam", 22).is_ok());
        assert!(check_tailnet_details("sam@devbox", "sam", 22).is_err());
        assert!(check_tailnet_details("devbox", "", 22).is_err());
        let key = KnownKey {
            kind: "ssh-ed25519".into(),
            fingerprint: "abcdEFGHijklMNOPqrst".into(),
        };
        let url = tailnet_code(" devbox.tail4e2a.ts.net ", "sam", 22, &key);
        let o = offer(&url, i64::MAX, &[]).unwrap();
        assert!(o.tailscale_ssh);
        assert_eq!(
            (o.machine.as_str(), o.address.as_str(), o.expires_at),
            ("devbox", "devbox.tail4e2a.ts.net", None)
        );
    }
}
