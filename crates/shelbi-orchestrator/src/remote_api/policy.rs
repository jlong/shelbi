//! Which remote API features this machine offers: `remote.yaml` in the
//! Shelbi home.
//!
//! ```yaml
//! # Off for every device.
//! turned_off: [review.diff]
//! # Per device (the name `shelbi relay --device <name>` runs for, which the
//! # phone's `authorized_keys` line sets): what it may not use.
//! devices:
//!   johns-iphone:
//!     not_allowed: [review.accept, zen.set]
//! # A device that isn't listed above. Absent: no limits. `"*"` is every
//! # feature, here and in the lists above.
//! other_devices:
//!   not_allowed: ["*"]
//! ```
//!
//! No file offers everything: a feature isn't a permission, and every request
//! is checked anyway. A file that is there but can't be read or parsed, or is
//! empty, fails closed: the last policy that read stays, and with none every
//! feature is missing as [`Missing::Unsettled`], the notice saying what is
//! wrong (a half-written or truncated file must never give a phone back what
//! it was denied). A file that read and then vanishes (an editor saving by
//! deleting and writing again) keeps what it said for one recheck before it
//! counts as removed. A connection reads the file again while it is open
//! (`super::RECHECK`), so a change reaches a phone that is connected.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use shelbi_remote_api::Missing;

/// In a list, every feature.
pub const EVERY_FEATURE: &str = "*";

/// What one device may not use.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevicePolicy {
    #[serde(default)]
    pub not_allowed: BTreeSet<String>,
}

/// `remote.yaml`. A key it doesn't know makes the file broken (so it fails
/// closed), never an empty policy: a typo can't give a device back what it
/// was denied.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyFile {
    #[serde(default)]
    pub turned_off: BTreeSet<String>,
    #[serde(default)]
    pub devices: BTreeMap<String, DevicePolicy>,
    /// What a device not in `devices` may not use. `None`: no limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_devices: Option<DevicePolicy>,
}

/// What one connection is offered: the file, for its device.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeaturePolicy {
    /// Off on this machine.
    pub turned_off: BTreeSet<String>,
    /// Not for this device.
    pub not_allowed: BTreeSet<String>,
    /// The file can't be read and nothing read before it, so nothing is
    /// offered: why, for the welcome's notice.
    pub unsettled: Option<String>,
}

impl FeaturePolicy {
    /// Nothing offered, because the policy can't be read: `why`.
    pub fn unsettled(why: impl Into<String>) -> Self {
        FeaturePolicy {
            unsettled: Some(why.into()),
            ..FeaturePolicy::default()
        }
    }

    /// Why `feature` is missing here, or `None` when it is offered. A policy
    /// that can't be read wins, then turned off: allowing the device wouldn't
    /// help.
    pub fn why_missing(&self, feature: &str) -> Option<Missing> {
        let lists = |set: &BTreeSet<String>| set.contains(feature) || set.contains(EVERY_FEATURE);
        if self.unsettled.is_some() {
            Some(Missing::Unsettled)
        } else if lists(&self.turned_off) {
            Some(Missing::TurnedOff)
        } else if lists(&self.not_allowed) {
            Some(Missing::NotAllowed)
        } else {
            None
        }
    }
}

impl PolicyFile {
    /// The policy for `device` (`None`: this machine's own user).
    pub fn for_device(&self, device: Option<&str>) -> FeaturePolicy {
        let limits = device.and_then(|d| self.devices.get(d).or(self.other_devices.as_ref()));
        FeaturePolicy {
            turned_off: self.turned_off.clone(),
            not_allowed: limits.map(|d| d.not_allowed.clone()).unwrap_or_default(),
            unsettled: None,
        }
    }

    /// Read the file at `path`: `Ok(None)` when there is none, `Err` with
    /// why when it is there but can't be read or parsed, or is empty (a save
    /// that truncates first is caught empty, and must not read as "no
    /// limits"). The why names the file only, never where it is: it goes to
    /// the phone.
    pub fn read(path: &Path) -> Result<Option<PolicyFile>, String> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "remote.yaml".to_string());
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{name} can't be read: {e}")),
        };
        if text.trim().is_empty() {
            return Err(format!("{name} is empty"));
        }
        yaml_serde::from_str(&text)
            .map(Some)
            .map_err(|e| format!("{name} doesn't read: {e}"))
    }
}

/// Reads `remote.yaml` for one relay, keeping the last policy that read so a
/// file caught half-written, empty, or broken by hand changes nothing, and
/// one that vanishes changes nothing until [`PolicyReader::grace`] has passed.
pub struct PolicyReader {
    path: Option<PathBuf>,
    /// How long a file that read and then vanished keeps what it said.
    grace: Duration,
    state: Mutex<ReadState>,
}

#[derive(Default)]
struct ReadState {
    /// What the file said when it last read. `None` when it never has, or
    /// was removed since: no file means the defaults.
    last_good: Option<PolicyFile>,
    /// When a read first found the file gone after it had read.
    gone_since: Option<Instant>,
}

impl PolicyReader {
    /// A reader of the file at `path` (`None`: the Shelbi home couldn't be
    /// found, so there is no policy to read, which fails closed). A file that
    /// vanishes counts as removed one recheck (`super::RECHECK`) after a read
    /// first finds it gone.
    pub fn new(path: Option<PathBuf>) -> Self {
        PolicyReader::with_grace(path, super::RECHECK)
    }

    /// [`PolicyReader::new`], a vanished file counting as removed `grace`
    /// after a read first finds it gone. By time rather than by reads, as the
    /// connections of one relay share a reader and each reads on its own
    /// recheck.
    pub fn with_grace(path: Option<PathBuf>, grace: Duration) -> Self {
        PolicyReader {
            path,
            grace,
            state: Mutex::new(ReadState::default()),
        }
    }

    /// How long a file that read and then vanished keeps what it said.
    pub fn grace(&self) -> Duration {
        self.grace
    }

    /// This machine's file: `<shelbi home>/remote.yaml`.
    pub fn live() -> Self {
        PolicyReader::new(path())
    }

    /// The policy for `device` now.
    pub fn read_for(&self, device: Option<&str>) -> FeaturePolicy {
        let Some(path) = &self.path else {
            return FeaturePolicy::unsettled(
                "Shelbi's home can't be found, so its settings for this app can't be read.",
            );
        };
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        match PolicyFile::read(path) {
            Ok(Some(file)) => {
                let policy = file.for_device(device);
                state.last_good = Some(file);
                state.gone_since = None;
                policy
            }
            Ok(None) => {
                // Gone. After a good read, give a save by delete-and-write
                // one recheck to put it back before the limits lift.
                if state.last_good.is_some() {
                    let since = *state.gone_since.get_or_insert_with(Instant::now);
                    if since.elapsed() < self.grace {
                        return state.last_good.as_ref().unwrap().for_device(device);
                    }
                }
                state.last_good = None;
                state.gone_since = None;
                PolicyFile::default().for_device(device)
            }
            Err(why) => match &state.last_good {
                Some(file) => {
                    tracing::warn!(error = %why, path = %path.display(), "remote.yaml didn't read; keeping the last policy that did");
                    file.for_device(device)
                }
                None => FeaturePolicy::unsettled(format!("{why}. Every feature is off until it's fixed.")),
            },
        }
    }
}

/// Where the policy lives: `<shelbi home>/remote.yaml`.
pub fn path() -> Option<PathBuf> {
    shelbi_state::shelbi_home().ok().map(|home| home.join("remote.yaml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_turns_features_off_and_keeps_them_from_a_device() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("remote.yaml");
        std::fs::write(
            &file,
            "turned_off: [review.diff]\ndevices:\n  phone:\n    not_allowed: [zen.set, review.diff]\n",
        )
        .unwrap();
        let policy = PolicyFile::read(&file).unwrap().unwrap();
        let phone = policy.for_device(Some("phone"));
        assert_eq!(phone.why_missing("review.diff"), Some(Missing::TurnedOff));
        assert_eq!(phone.why_missing("zen.set"), Some(Missing::NotAllowed));
        assert_eq!(phone.why_missing("board.read"), None);
        let desk = policy.for_device(None);
        assert_eq!(desk.why_missing("zen.set"), None, "only that device is kept from it");
        assert_eq!(policy.for_device(Some("tablet")).why_missing("zen.set"), None, "no other_devices: no limits");
    }

    #[test]
    fn a_device_not_listed_gets_other_devices_limits() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("remote.yaml");
        std::fs::write(
            &file,
            "devices:\n  phone:\n    not_allowed: [zen.set]\nother_devices:\n  not_allowed: [\"*\"]\n",
        )
        .unwrap();
        let policy = PolicyFile::read(&file).unwrap().unwrap();
        assert_eq!(policy.for_device(Some("phone")).why_missing("board.read"), None, "a listed device");
        assert_eq!(policy.for_device(Some("tablet")).why_missing("board.read"), Some(Missing::NotAllowed));
        assert_eq!(policy.for_device(None).why_missing("board.read"), None, "this machine's own user");
    }

    #[test]
    fn no_file_offers_everything() {
        let dir = tempfile::tempdir().unwrap();
        let reader = PolicyReader::new(Some(dir.path().join("remote.yaml")));
        assert_eq!(reader.read_for(Some("phone")), FeaturePolicy::default());
    }

    #[test]
    fn a_broken_file_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("remote.yaml");
        let reader = PolicyReader::new(Some(file.clone()));

        // Broken from the start: nothing is offered, and it says why.
        std::fs::write(&file, "turned_off: {{{").unwrap();
        let policy = reader.read_for(Some("phone"));
        assert_eq!(policy.why_missing("board.read"), Some(Missing::Unsettled));
        assert!(policy.unsettled.as_deref().unwrap().contains("remote.yaml doesn't read"), "{policy:?}");

        // Once it reads, a half-written copy keeps what read last: the phone
        // doesn't get back what it was denied.
        std::fs::write(&file, "devices:\n  phone:\n    not_allowed: [review.accept]\n").unwrap();
        assert_eq!(reader.read_for(Some("phone")).why_missing("review.accept"), Some(Missing::NotAllowed));
        std::fs::write(&file, "devices:\n  phone:\n    not_allo").unwrap();
        let policy = reader.read_for(Some("phone"));
        assert_eq!(policy.why_missing("review.accept"), Some(Missing::NotAllowed));
        assert_eq!(policy.why_missing("board.read"), None);
        // A typo in a key is a broken file, not an empty policy.
        for typo in ["device:\n  phone:\n    not_allowed: []\n", "devices:\n  phone:\n    not_alowed: []\n"] {
            std::fs::write(&file, typo).unwrap();
            assert_eq!(reader.read_for(Some("phone")).why_missing("review.accept"), Some(Missing::NotAllowed), "{typo}");
        }
    }

    #[test]
    fn an_empty_file_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("remote.yaml");
        let reader = PolicyReader::new(Some(file.clone()));

        // Empty from the start: nothing is offered, and it says why.
        for empty in ["", "  \n\n"] {
            std::fs::write(&file, empty).unwrap();
            let policy = reader.read_for(Some("phone"));
            assert_eq!(policy.why_missing("board.read"), Some(Missing::Unsettled), "{empty:?}");
            assert!(policy.unsettled.as_deref().unwrap().starts_with("remote.yaml is empty"), "{policy:?}");
        }

        // A save that truncates first, caught between: what read last stays.
        std::fs::write(&file, "devices:\n  phone:\n    not_allowed: [review.accept]\n").unwrap();
        assert_eq!(reader.read_for(Some("phone")).why_missing("review.accept"), Some(Missing::NotAllowed));
        std::fs::write(&file, "").unwrap();
        let policy = reader.read_for(Some("phone"));
        assert_eq!(policy.why_missing("review.accept"), Some(Missing::NotAllowed), "truncated: still denied");
        assert_eq!(policy.why_missing("board.read"), None);
        assert_eq!(policy.unsettled, None);
    }

    #[test]
    fn a_file_that_vanishes_keeps_its_limits_for_one_recheck() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("remote.yaml");
        let grace = Duration::from_millis(100);
        let reader = PolicyReader::with_grace(Some(file.clone()), grace);
        std::fs::write(&file, "devices:\n  phone:\n    not_allowed: [review.accept]\n").unwrap();
        assert_eq!(reader.read_for(Some("phone")).why_missing("review.accept"), Some(Missing::NotAllowed));

        // Saved by delete and write: the read that finds it gone keeps it.
        std::fs::remove_file(&file).unwrap();
        assert_eq!(reader.read_for(Some("phone")).why_missing("review.accept"), Some(Missing::NotAllowed));
        // Back (with other limits) before the grace ran out: what it says now.
        std::fs::write(&file, "devices:\n  phone:\n    not_allowed: [zen.set]\n").unwrap();
        let policy = reader.read_for(Some("phone"));
        assert_eq!(policy.why_missing("zen.set"), Some(Missing::NotAllowed));
        assert_eq!(policy.why_missing("review.accept"), None);

        // Gone for good: kept on the first read, removed one recheck later.
        std::fs::remove_file(&file).unwrap();
        assert_eq!(reader.read_for(Some("phone")).why_missing("zen.set"), Some(Missing::NotAllowed));
        std::thread::sleep(grace + Duration::from_millis(20));
        assert_eq!(reader.read_for(Some("phone")), FeaturePolicy::default(), "removed: the defaults");
        // And stays removed: no file is the defaults, with no grace to run out.
        assert_eq!(reader.read_for(Some("phone")), FeaturePolicy::default());
    }

    #[test]
    fn a_file_never_there_means_the_defaults_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let reader = PolicyReader::with_grace(Some(dir.path().join("remote.yaml")), Duration::from_secs(3600));
        assert_eq!(reader.read_for(Some("phone")), FeaturePolicy::default());
        assert_eq!(reader.read_for(None), FeaturePolicy::default());
    }

    #[test]
    fn the_notice_names_the_file_never_where_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("remote.yaml");
        std::fs::write(&file, "turned_off: {{{").unwrap();
        let notice = PolicyReader::new(Some(file)).read_for(Some("phone")).unsettled.unwrap();
        assert!(notice.starts_with("remote.yaml doesn't read"), "{notice}");
        let dir_text = dir.path().display().to_string();
        assert!(!notice.contains(&dir_text), "the notice leaks the path: {notice}");
    }

    #[test]
    fn no_home_fails_closed() {
        assert_eq!(PolicyReader::new(None).read_for(None).why_missing("board.read"), Some(Missing::Unsettled));
    }
}
