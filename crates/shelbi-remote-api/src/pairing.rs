//! Pairing a phone with a machine: what the code on the machine's screen
//! holds, and the one exchange the phone has with the machine before it has a
//! key of its own there.
//!
//! 1. The machine shows a [`PairingCode`] as a QR code
//!    (`shelbi remote pair`, or Settings ▸ Phones ▸ Add Phone). It is a
//!    `shelbi-remote://pair?...` URL, so the system camera opens the app too.
//! 2. The phone makes its own key, connects to one of the code's
//!    [addresses](PairingCode::addresses), checks the host key against the
//!    code's [fingerprints](PairingCode::host_keys), and signs in as
//!    [`user`](PairingCode::user) with the code's one-time key. That key can
//!    only run the pairing command, which reads one [`PairRequest`] line on
//!    stdin and writes one [`PairAnswer`] line on stdout.
//! 3. From then on the phone signs in with its own key, which can only run
//!    `shelbi relay`.
//!
//! A code from a machine on Tailscale SSH has no one-time key
//! ([`PairingCode::tailscale_ssh`]): Tailscale SSH doesn't read
//! `authorized_keys`, so the phone signs in with its tailnet identity and
//! there is nothing to pair.
//!
//! Like the rest of this crate, only add: a parameter or a field is added,
//! never renamed, and a reader ignores what it doesn't know. [`CODE_VERSION`]
//! changes only if an older app would misread a newer code.

use serde::{Deserialize, Serialize};

/// The scheme and path a pairing code starts with.
pub const CODE_PREFIX: &str = "shelbi-remote://pair?";

/// The code's `v`. An app refuses a code with a higher one, saying to update
/// the app.
pub const CODE_VERSION: u32 = 1;

/// How long a code works: 10 minutes.
pub const CODE_LIFETIME_SECS: u64 = 10 * 60;

/// The most a [`PairRequest`] line may be, in bytes. The pairing command reads
/// no further.
pub const MAX_REQUEST_LEN: usize = 16 * 1024;

/// What the code on the machine's screen holds.
///
/// As a URL, with one-letter names so the QR code stays small enough for a
/// terminal (`shelbi-remote://pair?v=1&m=devbox&u=you&p=22&a=...
/// &h=ssh-ed25519:<fingerprint>&k=<seed>&x=<unix seconds>`):
///
/// | | |
/// |---|---|
/// | `v` | [`CODE_VERSION`] |
/// | `m` | the machine's name |
/// | `u` | the user |
/// | `p` | the port |
/// | `a` | an address; repeats, best first |
/// | `h` | a host key, `<type>:<fingerprint>`; repeats |
/// | `k` | the one-time Ed25519 key's 32-byte seed, unpadded base64url |
/// | `x` | when it expires, Unix seconds |
/// | `t` | `1`: the machine is on Tailscale SSH (instead of `k`) |
///
/// A host key's fingerprint is its SHA-256 in unpadded base64url. OpenSSH
/// prints the same bytes as `SHA256:` and standard base64
/// ([`HostKey::openssh_fingerprint`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PairingCode {
    /// The code's [`CODE_VERSION`].
    pub version: u32,
    /// The machine's name, to show.
    pub machine: String,
    /// Who to sign in as.
    pub user: String,
    /// The SSH port.
    pub port: u16,
    /// Where the machine can be reached (a name or an IP address), best first.
    pub addresses: Vec<String>,
    /// The host keys the machine's SSH server presents. The phone accepts no
    /// other, so it never asks to trust a fingerprint.
    pub host_keys: Vec<HostKey>,
    /// The one-time key's Ed25519 seed, base64url. `None` on Tailscale SSH.
    pub one_time_key: Option<String>,
    /// When the code stops working, in Unix seconds. `0`: it doesn't expire
    /// (a Tailscale SSH code, which grants nothing by itself).
    pub expires: u64,
    /// The machine is on Tailscale SSH: sign in with no key.
    pub tailscale_ssh: bool,
}

/// One host key, by its type and fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HostKey {
    /// `ssh-ed25519`, `ecdsa-sha2-nistp256`, `ssh-rsa`, ...
    pub kind: String,
    /// SHA-256 of the key, unpadded base64url.
    pub fingerprint: String,
}

impl HostKey {
    /// The fingerprint as OpenSSH prints it: `SHA256:` and unpadded standard
    /// base64.
    pub fn openssh_fingerprint(&self) -> String {
        let std: String = self
            .fingerprint
            .chars()
            .map(|c| match c {
                '-' => '+',
                '_' => '/',
                c => c,
            })
            .collect();
        format!("SHA256:{std}")
    }
}

/// Why a code didn't read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeError {
    /// Not a Shelbi pairing code at all.
    NotAPairingCode,
    /// A newer code than this app reads: update the app.
    TooNew { version: u32 },
    /// A part it needs is missing or doesn't read.
    Bad(&'static str),
}

impl std::fmt::Display for CodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CodeError::NotAPairingCode => f.write_str("This isn't a Shelbi pairing code."),
            CodeError::TooNew { .. } => {
                f.write_str("This code is from a newer Shelbi. Update Shelbi Remote to use it.")
            }
            CodeError::Bad(what) => write!(f, "This pairing code has no readable {what}."),
        }
    }
}

impl std::error::Error for CodeError {}

impl PairingCode {
    /// The code as the URL the QR code holds.
    pub fn to_url(&self) -> String {
        let mut out = String::from(CODE_PREFIX);
        let mut put = |key: &str, value: &str| {
            if !out.ends_with('?') {
                out.push('&');
            }
            out.push_str(key);
            out.push('=');
            out.push_str(&escape(value));
        };
        put("v", &self.version.to_string());
        put("m", &self.machine);
        put("u", &self.user);
        put("p", &self.port.to_string());
        for addr in &self.addresses {
            put("a", addr);
        }
        for key in &self.host_keys {
            put("h", &format!("{}:{}", key.kind, key.fingerprint));
        }
        if let Some(key) = &self.one_time_key {
            put("k", key);
        }
        if self.expires > 0 {
            put("x", &self.expires.to_string());
        }
        if self.tailscale_ssh {
            put("t", "1");
        }
        out
    }

    /// Read a code. Parameters it doesn't know are ignored.
    pub fn parse(url: &str) -> Result<PairingCode, CodeError> {
        let query = url.trim().strip_prefix(CODE_PREFIX).ok_or(CodeError::NotAPairingCode)?;
        let mut code = PairingCode::default();
        let mut version = None;
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = unescape(value).ok_or(CodeError::Bad("text"))?;
            match key {
                "v" => version = Some(value.parse::<u32>().map_err(|_| CodeError::Bad("version"))?),
                "m" => code.machine = value,
                "u" => code.user = value,
                "p" => code.port = value.parse().map_err(|_| CodeError::Bad("port"))?,
                "a" if !value.is_empty() => code.addresses.push(value),
                "h" => {
                    let (kind, fingerprint) = value.split_once(':').ok_or(CodeError::Bad("host key"))?;
                    if kind.is_empty() || fingerprint.is_empty() {
                        return Err(CodeError::Bad("host key"));
                    }
                    code.host_keys.push(HostKey { kind: kind.into(), fingerprint: fingerprint.into() });
                }
                "k" if !value.is_empty() => code.one_time_key = Some(value),
                "x" => code.expires = value.parse().map_err(|_| CodeError::Bad("expiry"))?,
                "t" => code.tailscale_ssh = value == "1",
                _ => {}
            }
        }
        code.version = version.ok_or(CodeError::Bad("version"))?;
        if code.version > CODE_VERSION {
            return Err(CodeError::TooNew { version: code.version });
        }
        if code.user.is_empty() {
            return Err(CodeError::Bad("user"));
        }
        if code.port == 0 {
            return Err(CodeError::Bad("port"));
        }
        if code.addresses.is_empty() {
            return Err(CodeError::Bad("address"));
        }
        if code.host_keys.is_empty() {
            return Err(CodeError::Bad("host key"));
        }
        if code.one_time_key.is_none() && !code.tailscale_ssh {
            return Err(CodeError::Bad("key"));
        }
        Ok(code)
    }

    /// Whether the code has stopped working at `now` (Unix seconds).
    pub fn is_expired(&self, now: u64) -> bool {
        self.expires > 0 && now >= self.expires
    }
}

/// What the phone sends the pairing command: one line of JSON.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PairRequest {
    /// The phone's name, to show in Settings ▸ Phones ("John's iPhone").
    #[serde(default)]
    pub name: String,
    /// The phone's public key, as an OpenSSH line: `<type> <base64>`. A
    /// comment after them is ignored.
    #[serde(default)]
    pub key: String,
}

/// What the pairing command answers: one line of JSON.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PairAnswer {
    /// The phone's key is in place: sign in with it from now on.
    #[serde(default)]
    pub ok: bool,
    /// The name this machine knows the phone by (its `--device`), when `ok`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub device: String,
    /// Who to sign in as with the phone's own key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// Why not, when not `ok`: a sentence to show as it is.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// The Shelbi version on the machine, to show.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub shelbi_version: String,
}

/// Percent-escape everything but RFC 3986's unreserved characters and the
/// `:` and `@` a query may hold as they are.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b':' | b'@') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Undo [`escape`] (and a `+` for a space, as forms write it). `None` when an
/// escape or the text isn't valid.
fn unescape(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code() -> PairingCode {
        PairingCode {
            version: CODE_VERSION,
            machine: "John's devbox".into(),
            user: "jlong".into(),
            port: 22,
            addresses: vec!["devbox.tail4e2a.ts.net".into(), "192.168.1.20".into()],
            host_keys: vec![HostKey {
                kind: "ssh-ed25519".into(),
                fingerprint: "nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8".into(),
            }],
            one_time_key: Some("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8".into()),
            expires: 1_798_761_600,
            tailscale_ssh: false,
        }
    }

    #[test]
    fn a_code_reads_back_as_it_was_written() {
        let url = code().to_url();
        assert!(url.starts_with("shelbi-remote://pair?v=1&m=John%27s%20devbox&u=jlong&p=22&a="));
        assert!(url.contains("&h=ssh-ed25519:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8&k="));
        assert_eq!(PairingCode::parse(&url), Ok(code()));
    }

    /// What this version writes, kept: a later app must still read it.
    #[test]
    fn the_first_version_of_a_code_still_reads() {
        let recorded = "shelbi-remote://pair?v=1&m=devbox&u=jlong&p=2222\
            &a=100.101.102.103&h=ssh-ed25519:abc-_&h=ecdsa-sha2-nistp256%3Adef\
            &k=seed&x=1798761600";
        let code = PairingCode::parse(recorded).unwrap();
        assert_eq!(code.port, 2222);
        assert_eq!(code.host_keys.len(), 2);
        assert_eq!(code.host_keys[0].openssh_fingerprint(), "SHA256:abc+/");
        assert_eq!(code.one_time_key.as_deref(), Some("seed"));
        assert!(code.is_expired(1_798_761_600) && !code.is_expired(1_798_761_599));
    }

    #[test]
    fn unknown_parameters_are_ignored_and_a_newer_version_is_refused() {
        let url = format!("{}&later=thing", code().to_url());
        assert_eq!(PairingCode::parse(&url), Ok(code()));
        let newer = code().to_url().replace("v=1", "v=2");
        assert_eq!(PairingCode::parse(&newer), Err(CodeError::TooNew { version: 2 }));
        assert_eq!(PairingCode::parse("https://example.com"), Err(CodeError::NotAPairingCode));
    }

    #[test]
    fn a_code_without_a_key_is_only_good_for_tailscale_ssh() {
        let mut ts = code();
        ts.one_time_key = None;
        assert_eq!(PairingCode::parse(&ts.to_url()), Err(CodeError::Bad("key")));
        ts.tailscale_ssh = true;
        ts.expires = 0;
        let url = ts.to_url();
        assert!(url.ends_with("&t=1") && !url.contains("&x="));
        let read = PairingCode::parse(&url).unwrap();
        assert!(read.tailscale_ssh && !read.is_expired(u64::MAX));
    }

    #[test]
    fn the_messages_ignore_fields_they_dont_know() {
        let request: PairRequest =
            serde_json::from_str(r#"{"name":"iPhone","key":"ecdsa-sha2-nistp256 AAAA","later":1}"#).unwrap();
        assert_eq!(request.name, "iPhone");
        let answer = PairAnswer { ok: true, device: "iphone".into(), user: "jlong".into(), ..Default::default() };
        let line = serde_json::to_string(&answer).unwrap();
        assert_eq!(line, r#"{"ok":true,"device":"iphone","user":"jlong"}"#);
        let refused: PairAnswer = serde_json::from_str(r#"{"error":"This code expired."}"#).unwrap();
        assert!(!refused.ok);
    }
}
