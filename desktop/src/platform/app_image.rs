//! Whether the app on disk is still the build this process runs.
//!
//! A version string can't tell a same-version rebuild from the running build
//! (a dev build, a reinstall of the same release), and the daemon only knows
//! its own version. What the app checks instead is the file it was started
//! from: its identity (size, modified time, and on Unix its device and inode),
//! read once at launch. `brew upgrade` swaps the bundle and `cargo build`
//! writes a new binary, so either gives the path a new identity; a
//! `shelbi reload` that changed neither leaves it as it was.
//!
//! On macOS the file is the executable inside the `.app` bundle, the path
//! [`super::relaunch`] starts again; on Linux it is the path `/proc/self/exe`
//! named at launch (a replaced file there is a new inode at the same path).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

/// What identifies one build of the app's executable on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    len: u64,
    modified: Option<SystemTime>,
    /// `(device, inode)` on Unix.
    file: Option<(u64, u64)>,
}

impl Identity {
    fn read(path: &Path) -> std::io::Result<Identity> {
        let meta = std::fs::metadata(path)?;
        Ok(Identity {
            len: meta.len(),
            modified: meta.modified().ok(),
            file: file_id(&meta),
        })
    }
}

#[cfg(unix)]
fn file_id(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_id(_: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

/// The running app's executable and the identity it had at launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppImage {
    path: Option<PathBuf>,
    /// `Err` when it couldn't be read at launch: the check then can't vouch
    /// for the build and says so.
    launched: Result<Identity, String>,
}

/// How the app on disk compares with the running build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageCheck {
    /// The same file the app started from.
    Same,
    /// Another build is there (or none is): a relaunch runs what is on disk.
    Replaced { detail: String },
    /// The app can't tell (its executable couldn't be read at launch).
    Unknown { detail: String },
}

impl AppImage {
    /// The identity of `path` now, as the build to compare later reads with.
    pub fn capture(path: &Path) -> AppImage {
        AppImage {
            path: Some(path.to_path_buf()),
            launched: Identity::read(path).map_err(|e| format!("{}: {e}", path.display())),
        }
    }

    /// This process's image, captured the first time it is asked for. `main`
    /// asks before anything else runs, so "first" is launch.
    pub fn running() -> &'static AppImage {
        static RUNNING: OnceLock<AppImage> = OnceLock::new();
        RUNNING.get_or_init(|| match std::env::current_exe() {
            Ok(exe) => AppImage::capture(&exe),
            Err(e) => AppImage {
                path: None,
                launched: Err(format!("the app's own path: {e}")),
            },
        })
    }

    /// Compare the file on disk with the build that launched.
    pub fn check(&self) -> ImageCheck {
        let launched = match &self.launched {
            Ok(identity) => identity,
            Err(e) => return ImageCheck::Unknown { detail: e.clone() },
        };
        let Some(path) = &self.path else {
            return ImageCheck::Unknown {
                detail: "the app's own path is unknown".into(),
            };
        };
        match Identity::read(path) {
            Ok(now) if now == *launched => ImageCheck::Same,
            Ok(_) => ImageCheck::Replaced {
                detail: format!("{} is another build", path.display()),
            },
            Err(e) => ImageCheck::Replaced {
                detail: format!("{} can't be read: {e}", path.display()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("shb-image-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_untouched_file_is_the_same_build() {
        let dir = dir("same");
        let exe = dir.join("shelbi-desktop");
        std::fs::write(&exe, b"build one").unwrap();
        let image = AppImage::capture(&exe);
        assert_eq!(image.check(), ImageCheck::Same);
        // Reading it again changes nothing.
        let _ = std::fs::read(&exe).unwrap();
        assert_eq!(image.check(), ImageCheck::Same);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_swapped_in_at_the_same_path_is_another_build() {
        // What `brew upgrade` and an installer do: write the new build beside
        // it and rename it over the path. Same size, same version string.
        let dir = dir("swap");
        let exe = dir.join("shelbi-desktop");
        std::fs::write(&exe, b"build one").unwrap();
        let image = AppImage::capture(&exe);
        let next = dir.join("shelbi-desktop.new");
        std::fs::write(&next, b"build two").unwrap();
        // Off Unix the identity is only the length and the modified time, and
        // two writes this close can land in one tick of Windows' clock. Real
        // builds are never that close, so date this one clearly later.
        #[cfg(not(unix))]
        std::fs::OpenOptions::new()
            .write(true)
            .open(&next)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(2))
            .unwrap();
        std::fs::rename(&next, &exe).unwrap();
        assert!(matches!(image.check(), ImageCheck::Replaced { .. }), "{:?}", image.check());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_file_is_replaced_and_an_unreadable_launch_is_unknown() {
        let dir = dir("gone");
        let exe = dir.join("shelbi-desktop");
        std::fs::write(&exe, b"build one").unwrap();
        let image = AppImage::capture(&exe);
        std::fs::remove_file(&exe).unwrap();
        assert!(matches!(image.check(), ImageCheck::Replaced { .. }));
        // Never readable: the check can't vouch for it either way.
        let never = AppImage::capture(&dir.join("never"));
        assert!(matches!(never.check(), ImageCheck::Unknown { .. }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_running_test_binary_is_its_own_build() {
        assert_eq!(AppImage::running().check(), ImageCheck::Same);
    }
}
