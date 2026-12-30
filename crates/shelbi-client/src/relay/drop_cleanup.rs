//! Removing the drops nobody uses any more ([`super::drops`] saves them).
//!
//! A drop goes once nothing in it was changed or read for [`KEEP_DROPS`]. A
//! read counts as far as the disk records it: Linux does so about once a day,
//! macOS often only the first time. A drop still being copied stays, however
//! old it looks (a computer that slept through the copy, a clock that was put
//! right): its [`CopyLock`] says so, and goes with the process that holds it.
//!
//! Only real directories with a name [`fresh_private_dir`] gives are looked at,
//! so whatever else someone put there stays. Links are never followed, neither
//! to tell a drop's age nor to remove it.
//!
//! [`fresh_private_dir`]: super::services::fresh_private_dir

use std::ffi::OsStr;
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use shelbi_session::lock::{is_held, SessionLock};

/// How long a drop stays after it was last used.
pub const KEEP_DROPS: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Told, in one line, why an old drop couldn't be removed.
pub type DropLog = Arc<dyn Fn(&str) + Send + Sync>;

/// The file in a drop's directory that is locked while the drop is copied.
const LOCK: &str = "lock";

/// Says that a drop is still being copied, for as long as it's held.
pub(super) struct CopyLock {
    path: PathBuf,
    held: Option<SessionLock>,
}

impl CopyLock {
    /// Lock the drop in `dir`. A disk that has no locks doesn't stop the drop:
    /// its age alone keeps it then.
    pub(super) fn take(dir: &Path) -> CopyLock {
        let path = dir.join(LOCK);
        let held = SessionLock::acquire(&path).ok();
        CopyLock { path, held }
    }
}

impl Drop for CopyLock {
    fn drop(&mut self) {
        // Closed first: Windows doesn't remove an open file.
        self.held = None;
        let _ = std::fs::remove_file(&self.path);
    }
}

/// [`remove_old_drops`] on a thread of its own, so nothing waits for it.
pub fn remove_old_drops_in_background(root: PathBuf, log: Option<DropLog>) {
    // No thread to be had: the next drop tries again.
    let _ = std::thread::Builder::new().name("shelbi-old-drops".into()).spawn(move || {
        remove_old_drops(&root, SystemTime::now(), &|why| {
            if let Some(log) = &log {
                log(why);
            }
        })
    });
}

/// Remove the drops under `root` that nobody used in the [`KEEP_DROPS`] before
/// `now`. One that can't be removed is told to `log`, and the others still go.
pub(super) fn remove_old_drops(root: &Path, now: SystemTime, log: &dyn Fn(&str)) {
    let failed = |path: &Path, e: io::Error| {
        // Another cleanup got there first.
        if e.kind() != io::ErrorKind::NotFound {
            log(&format!("couldn't remove old dropped files in {}: {e}", path.display()));
        }
    };
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) => return failed(root, e),
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        // Of the entry itself: a link to a directory isn't one.
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if !is_dir || !is_drop_name(&entry.file_name()) || is_being_copied(&dir) {
            continue;
        }
        match used_since(&dir, now, KEEP_DROPS) {
            Ok(true) => {}
            Ok(false) => {
                if let Err(e) = std::fs::remove_dir_all(&dir) {
                    failed(&dir, e);
                }
            }
            Err(e) => failed(&dir, e),
        }
    }
}

/// Whether `name` is one [`fresh_private_dir`] gives:
/// `<pid in hex>-<nanoseconds in hex>-<number>`.
///
/// [`fresh_private_dir`]: super::services::fresh_private_dir
fn is_drop_name(name: &OsStr) -> bool {
    let parts: Vec<&str> = name.to_str().unwrap_or_default().split('-').collect();
    let all = |part: &str, is: fn(&u8) -> bool| !part.is_empty() && part.bytes().all(|b| is(&b));
    matches!(parts[..], [pid, nanos, seq]
        if all(pid, u8::is_ascii_hexdigit) && all(nanos, u8::is_ascii_hexdigit) && all(seq, u8::is_ascii_digit))
}

fn is_being_copied(dir: &Path) -> bool {
    let lock = dir.join(LOCK);
    // A drop from before there were locks can hold anything by that name.
    std::fs::symlink_metadata(&lock).is_ok_and(|m| m.is_file()) && is_held(&lock)
}

/// Whether anything in `dir`, or `dir` itself, was used in the `keep` before
/// `now`. Stops at the first that was, so a new drop costs one look.
fn used_since(dir: &Path, now: SystemTime, keep: Duration) -> io::Result<bool> {
    // A time ahead of `now` is a clock that was put right: used.
    let recent = |m: &Metadata| last_used(m).is_ok_and(|at| now.duration_since(at).map_or(true, |age| age < keep));
    if recent(&std::fs::symlink_metadata(dir)?) {
        return Ok(true);
    }
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            // Of a link itself, not of what it points to.
            let meta = entry.metadata()?;
            if recent(&meta) {
                return Ok(true);
            }
            if meta.is_dir() {
                dirs.push(entry.path());
            }
        }
    }
    Ok(false)
}

/// When it was last changed or, for a file, read. A directory's reads don't
/// count: looking through it here is one.
fn last_used(meta: &Metadata) -> io::Result<SystemTime> {
    let changed = meta.modified()?;
    Ok(match meta.accessed() {
        Ok(read) if meta.is_file() => changed.max(read),
        _ => changed,
    })
}

#[cfg(test)]
mod tests {
    use super::super::services::fresh_private_dir;
    use super::*;
    use std::cell::RefCell;

    const HOUR: Duration = Duration::from_secs(60 * 60);

    /// A drop holding `src/a`, saved now.
    fn saved(root: &Path) -> PathBuf {
        let dir = fresh_private_dir(root, "").unwrap();
        std::fs::create_dir_all(dir.join("0/src")).unwrap();
        std::fs::write(dir.join("0/src/a"), "a").unwrap();
        dir
    }

    /// Clean up `root` as if `after` had passed, and answer what was logged.
    fn clean(root: &Path, after: Duration) -> Vec<String> {
        let logged = RefCell::new(Vec::new());
        remove_old_drops(root, SystemTime::now() + after, &|why| logged.borrow_mut().push(why.to_string()));
        logged.into_inner()
    }

    #[test]
    fn a_drop_goes_once_it_is_older_than_the_limit() {
        let root = tempfile::tempdir().unwrap();
        let dir = saved(root.path());
        assert_eq!(clean(root.path(), KEEP_DROPS - HOUR), [""; 0]);
        assert!(dir.join("0/src/a").exists());
        assert_eq!(clean(root.path(), KEEP_DROPS + HOUR), [""; 0]);
        assert!(!dir.exists());
        // Nothing was ever dropped here.
        assert_eq!(clean(&root.path().join("none"), KEEP_DROPS + HOUR), [""; 0]);
    }

    #[test]
    fn a_drop_with_a_file_changed_or_read_since_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let (changed, read, unused) = (saved(root.path()), saved(root.path()), saved(root.path()));
        let later = SystemTime::now() + 2 * HOUR;
        let touch = |dir: &Path, times| {
            let file = std::fs::File::options().write(true).open(dir.join("0/src/a")).unwrap();
            file.set_times(times).unwrap();
        };
        touch(&changed, std::fs::FileTimes::new().set_modified(later));
        touch(&read, std::fs::FileTimes::new().set_accessed(later));
        assert_eq!(clean(root.path(), KEEP_DROPS + HOUR), [""; 0]);
        assert!(changed.exists() && read.exists());
        assert!(!unused.exists());
    }

    #[test]
    fn a_drop_still_being_copied_is_kept_however_old_it_looks() {
        let root = tempfile::tempdir().unwrap();
        let (copying, stopped) = (saved(root.path()), saved(root.path()));
        let lock = CopyLock::take(&copying);
        // Its relay was killed halfway: the file is there, nobody holds it.
        std::fs::write(stopped.join(LOCK), "").unwrap();
        assert_eq!(clean(root.path(), 10 * KEEP_DROPS), [""; 0]);
        assert!(copying.join("0/src/a").exists());
        assert!(!stopped.exists());

        drop(lock);
        assert!(!copying.join(LOCK).exists());
        clean(root.path(), 10 * KEEP_DROPS);
        assert!(!copying.exists());
    }

    #[test]
    fn only_shelbis_own_drop_folders_are_removed() {
        let root = tempfile::tempdir().unwrap();
        let other = root.path().join("my-notes");
        std::fs::create_dir(&other).unwrap();
        let file = root.path().join("1a-2b-3");
        std::fs::write(&file, "a file by a drop's name").unwrap();
        assert_eq!(clean(root.path(), 10 * KEEP_DROPS), [""; 0]);
        assert!(other.exists() && file.exists());

        let own = fresh_private_dir(root.path(), "").unwrap();
        assert!(is_drop_name(own.file_name().unwrap()));
        for name in ["", "1a-2b", "1a-2b-c", "1a--3", "x1-2b-3", "1a-2b-3-4", ".1a-2b-3"] {
            assert!(!is_drop_name(OsStr::new(name)), "{name:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_are_removed_and_what_they_point_to_is_not() {
        use std::os::unix::fs::symlink;
        let (root, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (kept_dir, kept_file) = (outside.path().join("dir"), outside.path().join("dir/file"));
        std::fs::create_dir(&kept_dir).unwrap();
        std::fs::write(&kept_file, "keep").unwrap();
        // As used as can be: a link's target says nothing about the drop.
        let later = SystemTime::now() + 100 * KEEP_DROPS;
        std::fs::File::options().write(true).open(&kept_file).unwrap().set_modified(later).unwrap();

        let dir = saved(root.path());
        symlink(&kept_dir, dir.join("0/src/to-dir")).unwrap();
        symlink(&kept_file, dir.join("0/src/to-file")).unwrap();
        // A link in a drop's place isn't a drop.
        let posing = root.path().join("1a-2b-3");
        symlink(&kept_dir, &posing).unwrap();

        assert_eq!(clean(root.path(), KEEP_DROPS + HOUR), [""; 0]);
        assert!(!dir.exists());
        assert!(posing.symlink_metadata().is_ok());
        assert_eq!(std::fs::read_to_string(&kept_file).unwrap(), "keep");
    }

    #[cfg(unix)]
    #[test]
    fn a_drop_that_cant_be_removed_is_logged_and_the_others_still_go() {
        use std::os::unix::fs::PermissionsExt;
        if shelbi_core::platform::is_root() {
            return; // root removes it all the same
        }
        let root = tempfile::tempdir().unwrap();
        let (stuck, other) = (saved(root.path()), saved(root.path()));
        let mode = |mode| std::fs::set_permissions(stuck.join("0/src"), std::fs::Permissions::from_mode(mode)).unwrap();
        mode(0o500);
        let logged = clean(root.path(), KEEP_DROPS + HOUR);
        mode(0o700);
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert!(logged[0].contains(stuck.to_str().unwrap()), "{logged:?}");
        assert!(stuck.join("0/src/a").exists());
        assert!(!other.exists());
    }
}
