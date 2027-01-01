//! The print page as a file, for a browser to open and print where the app
//! has no print panel of its own (Linux, Windows).
//!
//! Pages go in a folder of their own under the system's temporary folder,
//! readable only by this user (0700 on Unix), each under a name no one can
//! guess. A page is removed once a browser has had time to read it
//! ([`KEEP_FOR`]): each new page sweeps out the old ones, and the app sweeps
//! them at quit ([`sweep`]). A page younger than that stays even then, since
//! a browser may still be opening it; the next print or quit takes it.

use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long a page stays for its browser: long enough to open it and print
/// (a print dialog left open keeps its own copy), short enough that no
/// document sits in the temporary folder for long.
pub const KEEP_FOR: Duration = Duration::from_secs(10 * 60);

/// The folder pages go in.
pub fn folder() -> PathBuf {
    std::env::temp_dir().join(format!("shelbi-print-{}", user_tag()))
}

/// A tag for this user, so two users' folders never collide on a shared
/// temporary folder.
fn user_tag() -> String {
    let names: &[&str] = if cfg!(unix) { &["USER", "LOGNAME"] } else { &["USERNAME"] };
    let name = names.iter().find_map(|n| std::env::var(n).ok()).unwrap_or_default();
    tag_of(&name)
}

/// `name` as a folder name's tail: only letters, digits, `-` and `_`, so no
/// name can climb out of the temporary folder.
fn tag_of(name: &str) -> String {
    let tag: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    if tag.is_empty() {
        "user".into()
    } else {
        tag
    }
}

/// A value no one can guess: the page's file name, and the nonce its one
/// script runs under.
pub fn random_token() -> String {
    let state = std::collections::hash_map::RandomState::new();
    let mut out = String::new();
    for round in 0..2u64 {
        let mut h = state.build_hasher();
        h.write_u64(round);
        h.write_u128(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos());
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// Write `page` as a new file in `dir` (created private when missing),
/// sweeping out pages older than [`KEEP_FOR`] first. Returns its path.
pub fn write_in(dir: &Path, page: &str) -> std::io::Result<PathBuf> {
    create_private(dir)?;
    sweep_in(dir, KEEP_FOR);
    let path = dir.join(format!("print-{}.html", random_token()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    file.write_all(page.as_bytes())?;
    file.flush()?;
    Ok(path)
}

/// [`write_in`] the [`folder`].
pub fn write(page: &str) -> std::io::Result<PathBuf> {
    write_in(&folder(), page)
}

/// Remove the pages in `dir` older than `age` (all of them at zero).
pub fn sweep_in(dir: &Path, age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("print-") && name.ends_with(".html")) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|at| now.duration_since(at).unwrap_or_default() >= age)
            .unwrap_or(true);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Remove the pages this user left that a browser has had time to read
/// (the app's quit): one still being opened stays.
pub fn sweep() {
    sweep_in(&folder(), KEEP_FOR);
}

fn create_private(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::symlink_metadata(dir)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(std::io::Error::other(format!("{} isn't a folder of its own", dir.display())));
        }
        // Only its owner can change its mode: a folder someone else made
        // first is refused here.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tag_tests {
    #[test]
    fn a_user_name_never_leaves_the_temporary_folder() {
        assert_eq!(super::tag_of("jlong"), "jlong");
        assert_eq!(super::tag_of("../../etc"), "etc");
        assert_eq!(super::tag_of("a/b\\c d"), "abcd");
        assert_eq!(super::tag_of("//"), "user");
        assert_eq!(super::tag_of(""), "user");
    }
}
