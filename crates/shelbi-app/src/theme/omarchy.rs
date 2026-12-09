//! Omarchy's active theme: where it lives, reading it, and noticing a
//! switch.
//!
//! On Omarchy (a Linux desktop built on Hyprland), every app takes its
//! colors from one theme: `omarchy-theme-set <name>` stages the theme's
//! files and swaps them into `~/.local/state/omarchy/current/theme/` (the
//! old directory removed, the staged one renamed into place), with the
//! theme's name in `current/theme.name`. Its `colors.toml` is a palette
//! ([`ThemeColors`]).
//!
//! A client following it polls [`Watch`] (a few cheap `stat`s, every
//! [`POLL`]) and repaints when it reports a change. Off Omarchy (no
//! `current/theme/colors.toml`) there's nothing to follow.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::ThemeColors;

/// How often a client checks the theme: a switch shows within a quarter
/// second of Omarchy finishing it.
pub const POLL: Duration = Duration::from_millis(250);

/// Omarchy's state directory (`$XDG_STATE_HOME/omarchy/current`, else
/// `~/.local/state/omarchy/current`). Never on macOS, which Omarchy doesn't
/// run on, and never in this crate's tests, which must not read the
/// machine's theme. A client's own tests guard their calls the same way.
pub fn state_dir() -> Option<PathBuf> {
    if cfg!(test) || cfg!(target_os = "macos") {
        return None;
    }
    state_dir_in(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"))
}

/// [`state_dir`] for the given `XDG_STATE_HOME` and `HOME`.
pub fn state_dir_in(xdg_state_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let state = xdg_state_home
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state.join("omarchy/current"))
}

/// The active theme's colors file under the state directory `dir`.
pub fn colors_path(dir: &Path) -> PathBuf {
    dir.join("theme/colors.toml")
}

/// Whether Omarchy has an active theme with colors: its `colors.toml` is
/// there under [`state_dir`].
pub fn is_present() -> bool {
    state_dir().is_some_and(|dir| colors_path(&dir).is_file())
}

/// The active Omarchy theme: its name and its palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTheme {
    /// `theme.name` (`tokyo-night`), empty when Omarchy didn't write one.
    pub name: String,
    pub colors: ThemeColors,
}

/// The theme in the state directory `dir` now, or `None` off Omarchy or
/// when its colors file can't be read as a palette.
pub fn load(dir: &Path) -> Option<ActiveTheme> {
    let text = std::fs::read_to_string(colors_path(dir)).ok()?;
    let colors = ThemeColors::parse(&text)?;
    let name = std::fs::read_to_string(dir.join("theme.name"))
        .map(|n| n.trim().to_string())
        .unwrap_or_default();
    Some(ActiveTheme { name, colors })
}

/// What changes when a file is replaced or rewritten: a theme switch swaps
/// the whole directory (a new inode), an edit rewrites the file. `None`
/// when the file isn't there.
pub type Signature = Option<(SystemTime, u64, u64)>;

/// `path`'s [`Signature`] now.
pub fn signature(path: &Path) -> Signature {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let ino = 0;
    Some((meta.modified().ok()?, ino, meta.len()))
}

/// Notices a switch of the active theme by stat'ing its colors file.
#[derive(Debug, Clone)]
pub struct Watch {
    dir: PathBuf,
    seen: Option<Signature>,
}

impl Watch {
    /// A watch on the state directory `dir`. Its first [`Watch::poll`]
    /// always reports.
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, seen: None }
    }

    /// The theme now, when its colors file changed (or appeared, or went)
    /// since the last poll: `Some(None)` when it went or can't be read as a
    /// palette. `None` when nothing changed.
    pub fn poll(&mut self) -> Option<Option<ActiveTheme>> {
        let now = signature(&colors_path(&self.dir));
        if self.seen == Some(now) {
            return None;
        }
        self.seen = Some(now);
        Some(load(&self.dir))
    }

    /// Whether the colors file was there at the last poll.
    pub fn present(&self) -> bool {
        self.seen.flatten().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::catalog;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("shelbi-app-omarchy-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Omarchy's switch: stage the theme, swap the directory in, write the
    /// name.
    fn switch_to(dir: &Path, id: &str) {
        let next = dir.join("next-theme");
        std::fs::create_dir_all(&next).unwrap();
        std::fs::write(next.join("colors.toml"), catalog::palette(id).unwrap().source).unwrap();
        let _ = std::fs::remove_dir_all(dir.join("theme"));
        std::fs::rename(&next, dir.join("theme")).unwrap();
        std::fs::write(dir.join("theme.name"), format!("{id}\n")).unwrap();
    }

    #[test]
    fn finds_the_state_directory() {
        assert_eq!(
            state_dir_in(Some("/x/state".into()), Some("/home/u".into())),
            Some(PathBuf::from("/x/state/omarchy/current"))
        );
        assert_eq!(
            state_dir_in(Some("".into()), Some("/home/u".into())),
            Some(PathBuf::from("/home/u/.local/state/omarchy/current")),
            "an empty XDG_STATE_HOME is unset"
        );
        assert_eq!(state_dir_in(None, None), None);
        assert!(state_dir().is_none(), "tests never read the machine's theme");
        assert!(!is_present());
    }

    #[test]
    fn loads_a_state_directory() {
        let tmp = TempDir::new("load");
        std::fs::create_dir_all(tmp.0.join("theme")).unwrap();
        assert!(load(&tmp.0).is_none(), "no colors.toml is off Omarchy");
        switch_to(&tmp.0, "catppuccin");
        let active = load(&tmp.0).unwrap();
        assert_eq!(active.name, "catppuccin");
        assert_eq!(active.colors, catalog::palette("catppuccin").unwrap().colors());
        std::fs::write(colors_path(&tmp.0), "not a theme").unwrap();
        assert!(load(&tmp.0).is_none(), "an unreadable palette is no theme");
    }

    #[test]
    fn a_watch_reports_each_switch_once() {
        let tmp = TempDir::new("watch");
        let mut watch = Watch::new(tmp.0.clone());
        assert_eq!(watch.poll(), Some(None), "the first poll reports, here no theme");
        assert!(!watch.present());
        assert_eq!(watch.poll(), None);

        switch_to(&tmp.0, "tokyo-night");
        let first = watch.poll().expect("a switch reports").unwrap();
        assert_eq!(first.name, "tokyo-night");
        assert!(watch.present());
        assert_eq!(watch.poll(), None, "nothing changed");

        switch_to(&tmp.0, "catppuccin-latte");
        let second = watch.poll().expect("a switch reports").unwrap();
        assert_eq!(second.name, "catppuccin-latte");

        std::fs::remove_dir_all(tmp.0.join("theme")).unwrap();
        assert_eq!(watch.poll(), Some(None), "Omarchy going away reports");
        assert!(!watch.present());
    }
}
