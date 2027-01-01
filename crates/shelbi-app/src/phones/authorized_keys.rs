//! Shelbi's edits to `authorized_keys`: add a line, and take away the lines
//! Shelbi wrote for a key (its comment says so: [`Ours`]). Every other line,
//! a line of the user's with the same key included, stays as it was, byte for
//! byte and in its place, and so does the file's mode.
//!
//! Shelbi changes the file only when asked to pair or remove a phone. An edit
//! writes the whole file to a new file beside it, with the same mode, and
//! renames it over the old one, so sshd never reads half a file. A symlinked
//! file is written where the link points, and the link stays.
//!
//! The lines Shelbi writes:
//!
//! ```text
//! restrict,expiry-time="202701011210",command="/usr/local/bin/shelbi remote pair-accept p1a2b3" ssh-ed25519 AAAA... shelbi-pairing
//! restrict,command="/usr/local/bin/shelbi relay --device johns-iphone" ecdsa-sha2-nistp256 AAAA... shelbi-phone:johns-iphone
//! ```
//!
//! `restrict` turns off port, agent and X11 forwarding, the terminal and
//! `~/.ssh/rc`, and `command` runs that and nothing else, whatever the client
//! asks for.

use std::io::Write;
use std::path::{Path, PathBuf};

use super::keys::{is_key_kind, PublicKey};

/// The file sshd reads by default: `~/.ssh/authorized_keys`.
pub fn default_path() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".ssh").join("authorized_keys"))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// The key a line authorizes, if it authorizes one (not a comment or a blank
/// line). Options come first and may quote spaces and commas.
pub fn key_of(line: &str) -> Option<PublicKey> {
    parse_line(line).map(|(key, _)| key)
}

/// A line's key and its comment (what follows the key, `""` when nothing).
fn parse_line(line: &str) -> Option<(PublicKey, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let words = split_words(line);
    let at = words.iter().position(|w| is_key_kind(w))?;
    let key = PublicKey::parse(&words[at..].join(" ")).ok()?;
    Some((key, words.get(at + 2..).unwrap_or_default().join(" ")))
}

/// Lines Shelbi wrote for a key: the ones with `key` whose comment starts
/// with `comment` (`shelbi-phone:`, `shelbi-pairing`). A line with the same
/// key and any other comment is the user's, and Shelbi leaves it alone.
#[derive(Debug, Clone, Copy)]
pub struct Ours<'a> {
    pub key: &'a PublicKey,
    pub comment: &'a str,
}

impl Ours<'_> {
    /// Whether `line` is one of these.
    pub fn matches(&self, line: &str) -> bool {
        parse_line(line).is_some_and(|(key, comment)| key.blob == self.key.blob && comment.starts_with(self.comment))
    }
}

/// The lines of the file at `path` that authorize `key`, whoever wrote them
/// (none when the file isn't there).
pub fn lines_of(path: &Path, key: &PublicKey) -> std::io::Result<Vec<String>> {
    let text = read(path)?;
    Ok(text
        .lines()
        .filter(|l| key_of(l).is_some_and(|k| k.blob == key.blob))
        .map(str::to_string)
        .collect())
}

/// Split at spaces outside double quotes (a backslash escapes a quote).
fn split_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let (mut quoted, mut escaped) = (false, false);
    for c in line.chars() {
        match c {
            _ if escaped => {
                word.push(c);
                escaped = false;
            }
            '\\' => {
                word.push(c);
                escaped = true;
            }
            '"' => {
                word.push(c);
                quoted = !quoted;
            }
            ' ' | '\t' if !quoted => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            _ => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Quote `arg` for the shell sshd runs a forced command with.
pub fn shell_quote(arg: &str) -> String {
    if !arg.is_empty() && arg.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:@".contains(&b)) {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// `command="..."`, for `argv`: each argument quoted for the shell, then any
/// double quote escaped for `authorized_keys`.
pub fn command_option(argv: &[&str]) -> String {
    let command: Vec<String> = argv.iter().map(|a| shell_quote(a)).collect();
    format!("command=\"{}\"", command.join(" ").replace('"', "\\\""))
}

/// What an edit did to the file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Edit {
    /// The lines it took away, as they were.
    pub removed: Vec<String>,
    /// The line it added.
    pub added: Option<String>,
}

/// `text` with the lines `remove` matches taken away and `add` put at the
/// end. Everything else stays byte for byte, line endings too.
pub fn edited(text: &str, remove: &[Ours], add: Option<&str>) -> (String, Edit) {
    let mut out = String::with_capacity(text.len() + add.map_or(0, str::len) + 1);
    let mut edit = Edit::default();
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        if remove.iter().any(|r| r.matches(bare)) {
            edit.removed.push(bare.to_string());
        } else {
            out.push_str(line);
        }
    }
    if let Some(add) = add {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(add);
        out.push('\n');
        edit.added = Some(add.to_string());
    }
    (out, edit)
}

/// Take the lines `remove` matches out of the file at `path` and add `add`.
/// Nothing is written when nothing would change. A file that isn't there is
/// made (only with a line to add), mode 0600 in a `~/.ssh` of mode 0700.
pub fn edit(path: &Path, remove: &[Ours], add: Option<&str>) -> std::io::Result<Edit> {
    let target = real_path(path);
    let text = read(&target)?;
    let (new, edit) = edited(&text, remove, add);
    if new == text {
        return Ok(edit);
    }
    write_keeping_mode(&target, new.as_bytes())?;
    Ok(edit)
}

/// The file's text, `""` when it isn't there. Through a symlink.
fn read(path: &Path) -> std::io::Result<String> {
    match std::fs::read(real_path(path)) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} isn't text, so Shelbi won't change it", path.display()),
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// Where a symlinked file really is, so the link stays a link. A link to a
/// file that isn't there yet is followed too.
fn real_path(path: &Path) -> PathBuf {
    let mut at = path.to_path_buf();
    for _ in 0..16 {
        match std::fs::read_link(&at) {
            Ok(next) => at = at.parent().map(|p| p.join(&next)).unwrap_or(next),
            Err(_) => break,
        }
    }
    at
}

/// Write `bytes` to `path` through a new file beside it with the old file's
/// mode (0600 for a new one), renamed over it.
fn write_keeping_mode(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().ok_or_else(|| std::io::Error::other("authorized_keys has no folder"))?;
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
        set_mode(dir, 0o700)?;
    }
    let mode = existing_mode(path).unwrap_or(0o600);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.shelbi.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let write = || -> std::io::Result<()> {
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let mut file = open.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        set_mode(&tmp, mode)?;
        std::fs::rename(&tmp, path)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(unix)]
fn existing_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).ok().map(|m| m.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn existing_mode(_path: &Path) -> Option<u32> {
    None
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHiAbzKNxF6x7MyV7msAbTEysb9hlnTAGx0Bq5N6xYPH";

    fn other_key() -> String {
        // The same type with another blob.
        let mut bytes = crate::base64::decode("AAAAC3NzaC1lZDI1NTE5AAAAIHiAbzKNxF6x7MyV7msAbTEysb9hlnTAGx0Bq5N6xYPH").unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        format!("ssh-ed25519 {}", crate::base64::encode(&bytes))
    }

    #[test]
    fn a_line_s_key_is_found_after_quoted_options() {
        let line = format!(r#"from="10.0.0.1",command="echo \"a b\"",no-pty {ED} me@laptop"#);
        assert_eq!(key_of(&line).unwrap().line(), ED);
        assert_eq!(key_of(&format!("{ED} me")).unwrap().line(), ED);
        assert!(key_of("# ssh-ed25519 AAAA").is_none());
        assert!(key_of("   ").is_none());
        assert!(key_of("garbage line").is_none());
    }

    fn ours(key: &PublicKey) -> Ours<'_> {
        Ours { key, comment: "shelbi-phone:" }
    }

    #[test]
    fn everything_else_stays_byte_for_byte_and_in_order() {
        let other = other_key();
        let text =
            format!("# mine\r\n{other} laptop\r\n\n{ED} shelbi-phone:x\nenvironment=\"X=1\" {other} again");
        let phone = PublicKey::parse(ED).unwrap();
        let (out, edit) = edited(&text, &[ours(&phone)], Some("NEW LINE"));
        assert_eq!(out, format!("# mine\r\n{other} laptop\r\n\nenvironment=\"X=1\" {other} again\nNEW LINE\n"));
        assert_eq!(edit.removed, vec![format!("{ED} shelbi-phone:x")]);
        let (same, edit) = edited(&text, &[], None);
        assert_eq!((same, edit), (text.clone(), Edit::default()));
    }

    #[test]
    fn only_the_lines_shelbi_wrote_for_a_key_are_taken_out() {
        let phone = PublicKey::parse(ED).unwrap();
        let text = format!(
            "{ED} me@phone\nrestrict,command=\"x\" {ED} shelbi-phone:old\nfrom=\"10.0.0.1\" {ED}\n{ED} shelbi-pairing\n"
        );
        let (out, edit) = edited(&text, &[ours(&phone)], None);
        assert_eq!(out, format!("{ED} me@phone\nfrom=\"10.0.0.1\" {ED}\n{ED} shelbi-pairing\n"));
        assert_eq!(edit.removed, vec![format!("restrict,command=\"x\" {ED} shelbi-phone:old")]);
        // A line of the user's with a comment that only contains Shelbi's is theirs.
        assert!(!ours(&phone).matches(&format!("{ED} my shelbi-phone:x")));
        assert!(Ours { key: &phone, comment: "shelbi-pairing" }.matches(&format!("{ED} shelbi-pairing")));
    }

    #[test]
    fn every_line_with_a_key_is_found_whoever_wrote_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("authorized_keys");
        let phone = PublicKey::parse(ED).unwrap();
        assert!(lines_of(&path, &phone).unwrap().is_empty(), "no file, no lines");
        std::fs::write(&path, format!("# {ED}\r\n{} laptop\r\nno-pty {ED} mine\r\n{ED} shelbi-phone:p\n", other_key()))
            .unwrap();
        assert_eq!(lines_of(&path, &phone).unwrap(), vec![format!("no-pty {ED} mine"), format!("{ED} shelbi-phone:p")]);
    }

    #[cfg(unix)]
    #[test]
    fn an_edit_keeps_the_file_s_mode_and_a_symlink_stays_a_link() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real_keys");
        std::fs::write(&real, format!("{} laptop\n", other_key())).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.path().join("authorized_keys");
        std::os::unix::fs::symlink("real_keys", &link).unwrap();
        let phone = PublicKey::parse(ED).unwrap();

        edit(&link, &[], Some(&format!("{ED} shelbi-phone:p"))).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        let edit = edit(&link, &[ours(&phone)], None).unwrap();
        assert_eq!(edit.removed, vec![format!("{ED} shelbi-phone:p")]);
        assert_eq!(std::fs::read_to_string(&real).unwrap(), format!("{} laptop\n", other_key()));
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        // Nothing left beside it.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_missing_file_is_made_private_in_a_private_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".ssh").join("authorized_keys");
        assert_eq!(edit(&path, &[], None).unwrap(), Edit::default());
        assert!(!path.exists(), "nothing to add, nothing made");
        edit(&path, &[], Some("LINE")).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "LINE\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn a_forced_command_is_quoted_for_the_shell_and_the_file() {
        assert_eq!(
            command_option(&["/usr/local/bin/shelbi", "relay", "--device", "iphone"]),
            r#"command="/usr/local/bin/shelbi relay --device iphone""#
        );
        assert_eq!(
            command_option(&["/Users/j l/bin/shelbi", "a\"b", "it's"]),
            r#"command="'/Users/j l/bin/shelbi' 'a\"b' 'it'\''s'""#
        );
    }
}
