//! SSH public keys as `authorized_keys` and pairing handle them: reading an
//! OpenSSH key line, its fingerprint, and the one-time key a pairing code
//! carries.

use std::path::Path;

use sha2::{Digest, Sha256};

use crate::base64;

/// The key types a phone may pair with.
const PHONE_KEY_KINDS: &[&str] = &[
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-ed25519",
    "sk-ecdsa-sha2-nistp256@openssh.com",
    "sk-ssh-ed25519@openssh.com",
    "ssh-rsa",
];

/// Whether `word` names an SSH public key type, as the first word of a key
/// (after any options) in `authorized_keys`.
pub fn is_key_kind(word: &str) -> bool {
    word.starts_with("ssh-") || word.starts_with("ecdsa-sha2-") || word.starts_with("sk-")
}

/// A public key: its type and its blob, as OpenSSH writes them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PublicKey {
    pub kind: String,
    /// The key's blob, standard base64 as in the key line.
    pub blob: String,
}

impl PublicKey {
    /// Read `<type> <base64> [comment]`. The blob must decode and start with
    /// the same type it is written as.
    pub fn parse(line: &str) -> Result<PublicKey, String> {
        let mut words = line.split_whitespace();
        let (Some(kind), Some(blob)) = (words.next(), words.next()) else {
            return Err("The key isn't an OpenSSH public key (its type, then its base64).".into());
        };
        let bytes = base64::decode(blob).ok_or("The key's base64 doesn't read.")?;
        if read_string(&bytes, 0).map(|(s, _)| s) != Some(kind.as_bytes()) {
            return Err(format!("The key says it is {kind}, but its contents don't."));
        }
        Ok(PublicKey { kind: kind.into(), blob: blob.into() })
    }

    /// Read a key a phone sends, refusing a type a phone has no business
    /// pairing with.
    pub fn parse_phone_key(line: &str) -> Result<PublicKey, String> {
        let key = PublicKey::parse(line)?;
        if !PHONE_KEY_KINDS.contains(&key.kind.as_str()) {
            return Err(format!("A phone can't pair with a {} key.", key.kind));
        }
        Ok(key)
    }

    /// `<type> <base64>`.
    pub fn line(&self) -> String {
        format!("{} {}", self.kind, self.blob)
    }

    /// SHA-256 of the blob, as raw bytes.
    fn digest(&self) -> Vec<u8> {
        let bytes = base64::decode(&self.blob).unwrap_or_default();
        Sha256::digest(bytes).to_vec()
    }

    /// `SHA256:<unpadded base64>`, as `ssh-keygen -l` prints it.
    pub fn fingerprint(&self) -> String {
        format!("SHA256:{}", base64::encode(&self.digest()).trim_end_matches('='))
    }

    /// The fingerprint as a pairing code carries it: unpadded base64url.
    pub fn code_fingerprint(&self) -> String {
        url_safe(&base64::encode(&self.digest()))
    }
}

/// Standard base64 as unpadded base64url.
pub fn url_safe(b64: &str) -> String {
    b64.trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            c => c,
        })
        .collect()
}

/// A one-time key, made with `ssh-keygen`.
#[derive(Debug, Clone)]
pub struct OneTimeKey {
    pub public: PublicKey,
    /// Its Ed25519 seed, unpadded base64url: what the code carries.
    pub seed: String,
}

impl OneTimeKey {
    /// Make one with `ssh-keygen` in `dir`, a folder only this user can open,
    /// and remove the files again.
    pub fn generate(dir: &Path) -> Result<OneTimeKey, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("couldn't make {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        let path = dir.join("key");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("pub"));
        let made = shelbi_core::platform::command("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "shelbi-pairing", "-f"])
            .arg(&path)
            .stdin(std::process::Stdio::null())
            .output();
        let read = || -> Result<OneTimeKey, String> {
            let out = made.map_err(|e| format!("couldn't run ssh-keygen: {e}"))?;
            if !out.status.success() {
                return Err(format!("ssh-keygen failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
            let private = std::fs::read_to_string(&path).map_err(|e| format!("couldn't read the new key: {e}"))?;
            let public = std::fs::read_to_string(path.with_extension("pub"))
                .map_err(|e| format!("couldn't read the new key: {e}"))?;
            let public = PublicKey::parse(&public)?;
            let seed = ed25519_seed(&private).ok_or("ssh-keygen wrote a key Shelbi can't read.")?;
            Ok(OneTimeKey { public, seed: url_safe(&base64::encode(&seed)) })
        };
        let key = read();
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("pub"));
        key
    }
}

/// The 32-byte seed of an unencrypted OpenSSH Ed25519 private key
/// (`-----BEGIN OPENSSH PRIVATE KEY-----`, format `openssh-key-v1`).
pub fn ed25519_seed(pem: &str) -> Option<Vec<u8>> {
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("-----"))
        .collect();
    let bytes = base64::decode(&body)?;
    let rest = bytes.strip_prefix(b"openssh-key-v1\0")?;
    let (cipher, at) = read_string(rest, 0)?;
    let (kdf, at) = read_string(rest, at)?;
    let (_kdf_options, at) = read_string(rest, at)?;
    if cipher != b"none" || kdf != b"none" || read_u32(rest, at)? != 1 {
        return None;
    }
    let (_public, at) = read_string(rest, at + 4)?;
    let (private, _) = read_string(rest, at)?;
    // Two check numbers, the type, the public key, then the private key:
    // the seed and the public key again.
    if read_u32(private, 0)? != read_u32(private, 4)? {
        return None;
    }
    let (kind, at) = read_string(private, 8)?;
    if kind != b"ssh-ed25519" {
        return None;
    }
    let (_public, at) = read_string(private, at)?;
    let (secret, _) = read_string(private, at)?;
    (secret.len() == 64).then(|| secret[..32].to_vec())
}

/// The unencrypted OpenSSH private key file for the Ed25519 key with seed
/// `seed` (unpadded base64url, as a code carries it) and public key `public`:
/// what `ssh -i` signs in with. For tests that play the phone; a phone builds
/// the key from the seed itself.
pub fn openssh_private_key(seed: &str, public: &PublicKey) -> Option<String> {
    let mut std = seed.replace('-', "+").replace('_', "/");
    while !std.len().is_multiple_of(4) {
        std.push('=');
    }
    let seed = base64::decode(&std).filter(|s| s.len() == 32)?;
    let blob = base64::decode(&public.blob)?;
    let (kind, at) = read_string(&blob, 0)?;
    let (point, _) = read_string(&blob, at)?;
    if kind != b"ssh-ed25519" || point.len() != 32 {
        return None;
    }
    let string = |out: &mut Vec<u8>, bytes: &[u8]| {
        out.extend((bytes.len() as u32).to_be_bytes());
        out.extend(bytes);
    };
    let mut private = Vec::new();
    private.extend([0x5e, 0x11, 0xb1, 0x00, 0x5e, 0x11, 0xb1, 0x00]);
    string(&mut private, b"ssh-ed25519");
    string(&mut private, point);
    string(&mut private, &[seed.as_slice(), point].concat());
    string(&mut private, b"");
    let mut pad = 1u8;
    while !private.len().is_multiple_of(8) {
        private.push(pad);
        pad += 1;
    }
    let mut file = b"openssh-key-v1\0".to_vec();
    string(&mut file, b"none");
    string(&mut file, b"none");
    string(&mut file, b"");
    file.extend(1u32.to_be_bytes());
    string(&mut file, &blob);
    string(&mut file, &private);
    let body = base64::encode(&file);
    let lines: Vec<&str> = body.as_bytes().chunks(70).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect();
    Some(format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----\n", lines.join("\n")))
}

fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// An SSH `string` at `at`: its bytes, and where the next field starts.
fn read_string(bytes: &[u8], at: usize) -> Option<(&[u8], usize)> {
    let len = read_u32(bytes, at)? as usize;
    let start = at + 4;
    Some((bytes.get(start..start.checked_add(len)?)?, start + len))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ssh-keygen -t ed25519 -N '' -C test` (a throwaway key).
    const PRIVATE: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACB4gG8yjcResezMle5rAG0xMrG/YZZ0wBsdAauTesWDxwAAAIgu1b0DLtW9
AwAAAAtzc2gtZWQyNTUxOQAAACB4gG8yjcResezMle5rAG0xMrG/YZZ0wBsdAauTesWDxw
AAAEC7G5rwvyKkhufHCap5dXRoseVvhhiTwOv+8iYEF/6ZRniAbzKNxF6x7MyV7msAbTEy
sb9hlnTAGx0Bq5N6xYPHAAAABHRlc3QB
-----END OPENSSH PRIVATE KEY-----";
    const PUBLIC: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHiAbzKNxF6x7MyV7msAbTEysb9hlnTAGx0Bq5N6xYPH test";

    #[test]
    fn a_public_key_reads_and_has_openssh_s_fingerprint() {
        let key = PublicKey::parse(PUBLIC).unwrap();
        assert_eq!(key.kind, "ssh-ed25519");
        assert_eq!(key.line(), PUBLIC.trim_end_matches(" test"));
        // `ssh-keygen -lf`'s.
        assert_eq!(key.fingerprint(), "SHA256:aVMcpwpYipOOw0428HmAFxnidzWJCGLOJynG8PKHzTk");
        let code = key.code_fingerprint();
        assert!(!code.contains(['+', '/', '=']));
        let hk = shelbi_remote_api::pairing::HostKey { kind: key.kind.clone(), fingerprint: code };
        assert_eq!(hk.openssh_fingerprint(), key.fingerprint());
    }

    #[test]
    fn a_key_whose_contents_disagree_with_its_type_is_refused() {
        let lying = PUBLIC.replace("ssh-ed25519 ", "ssh-rsa ");
        assert!(PublicKey::parse(&lying).is_err());
        assert!(PublicKey::parse("ssh-ed25519 not*base64").is_err());
        assert!(PublicKey::parse("").is_err());
        assert!(PublicKey::parse_phone_key(PUBLIC).is_ok());
    }

    #[test]
    fn the_seed_comes_out_of_an_openssh_private_key() {
        let seed = ed25519_seed(PRIVATE).unwrap();
        assert_eq!(base64::encode(&seed), "uxua8L8ipIbnxwmqeXV0aLHlb4YYk8Dr/vImBBf+mUY=");
        assert!(ed25519_seed("-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END").is_none());
    }

    #[test]
    fn a_private_key_file_is_rebuilt_from_a_seed_and_its_public_key() {
        let seed = url_safe(&base64::encode(&ed25519_seed(PRIVATE).unwrap()));
        let public = PublicKey::parse(PUBLIC).unwrap();
        let rebuilt = openssh_private_key(&seed, &public).unwrap();
        assert_eq!(ed25519_seed(&rebuilt), ed25519_seed(PRIVATE));
        assert!(openssh_private_key("short", &public).is_none());
    }

    #[test]
    fn ssh_keygen_makes_a_one_time_key_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let Ok(key) = OneTimeKey::generate(&dir.path().join("k")) else {
            eprintln!("no ssh-keygen here; skipped");
            return;
        };
        assert_eq!(key.public.kind, "ssh-ed25519");
        assert_eq!(key.seed.len(), 43);
        assert_eq!(std::fs::read_dir(dir.path().join("k")).unwrap().count(), 0);
    }
}
