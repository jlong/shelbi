//! The durable "the daemon isn't in the macOS login session" marker.
//!
//! Detection runs inside the hub daemon (see the daemon's `session_health`
//! module), but the *warning* has to reach every attached TUI, `shelbi status`,
//! and `shelbi doctor` — none of which share the daemon's process. So the daemon
//! records the condition as a small JSON file under the shelbi root and the
//! surfaces read it back. Clearing the file retracts the warning everywhere at
//! once: a daemon clears it as soon as it reads a healthy session, which a fresh
//! daemon checks the moment it starts, so a clean reopen retracts it too.
//!
//! The file also carries the recovery bookkeeping: whether the daemon has
//! already tried to re-exec itself into the live GUI session. A fresh daemon
//! reads it at startup so an attempt that didn't take can't turn into a re-exec
//! loop.
//!
//! This module is only the file. The daemon's `session_health` module owns the
//! lifecycle, and keeps this marker and the spawn gate in step.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use shelbi_core::Result;

const LOGGED_OUT: &str = "Shelbi lost its macOS login session (you logged out/in). \
     Run `shelbi quit` and reopen to restore DNS, SSH and user lookups.";
const MOVING: &str = "Shelbi is moving into this Mac's login session. \
     Agents can start again in a moment.";
const OUTSIDE: &str = "Shelbi was started outside this Mac's login session (over SSH), so \
     agents may not reach your keychain or SSH keys. \
     Run `shelbi daemon restart` in a terminal on that Mac.";
const NOBODY_THERE: &str = "Nobody is logged in at this Mac's screen, so agents may not reach \
     your keychain or SSH keys. Log in there and Shelbi moves over by itself.";
const NOBODY_THERE_BLOCKED: &str = "Nobody is logged in at this Mac's screen, so Shelbi can't \
     start agents. Log in there and reopen Shelbi, or run `shelbi daemon restart` over SSH.";

/// Why the daemon isn't in the login session at the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutsideCause {
    /// Its session is gone. Whatever it starts has no DNS, user lookups or SSH
    /// agent, so it starts nothing.
    LoggedOut,
    /// It was started outside it, over SSH. Its session is live, so agents
    /// work as far as anything does over SSH.
    StartedOutside,
}

/// How far the daemon has gotten trying to recover from a lost session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecoveryState {
    /// Loss detected; no recovery attempted (warn-only mode, not yet tried, or
    /// nobody is at the screen, so there is no session to move to).
    NotAttempted,
    /// A re-exec into the GUI session was launched. A fresh daemon that finds
    /// this and is *still* lost escalates to [`RecoveryState::GaveUp`] rather
    /// than re-execing again. Transient: a daemon that finds this always settles
    /// it, on a healthy reading (marker cleared) or a confirmed lost one.
    Attempted,
    /// Recovery was tried and did not restore a healthy session (the re-exec
    /// could not launch, its successor could not take over, or the successor
    /// found itself still lost). Warn-only from here.
    GaveUp,
}

/// The on-disk record describing a lost macOS login session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLostRecord {
    /// Machine-readable reason tokens (e.g.
    /// `launchctl-managername-not-aqua,dns-unresolved`).
    pub reason: String,
    /// When the loss was first detected (RFC 3339).
    pub detected_at: String,
    /// How far recovery has progressed.
    pub recovery: RecoveryState,
    /// Why the daemon is outside. `None` from a daemon that predates the
    /// distinction and called everything a logout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<OutsideCause>,
    /// Nobody was logged in at the screen when the daemon last looked.
    #[serde(default)]
    pub nobody_at_screen: bool,
    /// Why the last recovery failed, in the words of whatever failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// The daemon this is about, once it has confirmed it from its own readings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_pid: Option<u32>,
}

impl SessionLostRecord {
    /// A freshly-detected record stamped `now`, with the given recovery state.
    pub fn now(reason: impl Into<String>, recovery: RecoveryState) -> Self {
        Self {
            reason: reason.into(),
            detected_at: chrono::Utc::now().to_rfc3339(),
            recovery,
            cause: None,
            nobody_at_screen: false,
            failure: None,
            daemon_pid: None,
        }
    }

    /// The user-facing warning. One canonical text, so the TUI and desktop
    /// banners, `shelbi status` and `shelbi doctor` all say the same thing.
    pub fn banner(&self) -> &'static str {
        let started_outside = self.cause == Some(OutsideCause::StartedOutside);
        match (started_outside, self.nobody_at_screen) {
            (true, true) => NOBODY_THERE,
            (false, true) => NOBODY_THERE_BLOCKED,
            (true, false) if self.recovery == RecoveryState::Attempted => MOVING,
            (true, false) => OUTSIDE,
            (false, false) => LOGGED_OUT,
        }
    }

    /// Whether the daemon must not start agents. From a dead session they would
    /// start broken; during a move they would start on the wrong side of it.
    pub fn blocks_agents(&self) -> bool {
        self.cause != Some(OutsideCause::StartedOutside)
            || self.recovery == RecoveryState::Attempted
    }
}

/// Path to the marker file under the shelbi root.
pub fn session_lost_path() -> Result<PathBuf> {
    Ok(crate::root()?.join("daemon-session-lost.json"))
}

/// Write (or replace) the marker. Atomic, so a reader never sees a torn file.
pub fn write_session_lost(record: &SessionLostRecord) -> Result<()> {
    let path = session_lost_path()?;
    let bytes = serde_json::to_vec_pretty(record)
        .map_err(|e| shelbi_core::Error::Other(format!("serialize session-lost marker: {e}")))?;
    crate::atomic_write(&path, &bytes)
}

/// Read the marker, or `None` when it is absent or unreadable. Read-only and
/// resilient: any IO/parse error is treated as "no marker" so a surface never
/// fails to render over a transient read.
pub fn read_session_lost() -> Option<SessionLostRecord> {
    let path = session_lost_path().ok()?;
    let bytes = std::fs::read(&path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether a session-lost marker is currently present.
pub fn session_lost_active() -> bool {
    read_session_lost().is_some()
}

/// Remove the marker (retract the warning). A no-op when it is already absent.
pub fn clear_session_lost() -> Result<()> {
    let path = session_lost_path()?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(shelbi_core::Error::Other(format!(
            "removing session-lost marker {}: {e}",
            path.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_lock::LOCK;
    use std::path::PathBuf;

    struct HomeGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev: Option<std::ffi::OsString>,
        home: PathBuf,
    }
    impl HomeGuard {
        fn new(tag: &str) -> Self {
            let lock = LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let home = std::env::temp_dir().join(format!(
                "shelbi-session-lost-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&home).unwrap();
            let prev = std::env::var_os("SHELBI_HOME");
            std::env::set_var("SHELBI_HOME", &home);
            Self {
                _lock: lock,
                prev,
                home,
            }
        }
    }
    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var("SHELBI_HOME", v),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    #[test]
    fn absent_marker_reads_as_none() {
        let _g = HomeGuard::new("absent");
        assert!(read_session_lost().is_none());
        assert!(!session_lost_active());
    }

    #[test]
    fn write_read_roundtrip_and_clear() {
        let _g = HomeGuard::new("roundtrip");
        let rec = SessionLostRecord::now("launchctl-managername-not-aqua", RecoveryState::Attempted);
        write_session_lost(&rec).unwrap();
        assert!(session_lost_active());
        let back = read_session_lost().unwrap();
        assert_eq!(back.reason, "launchctl-managername-not-aqua");
        assert_eq!(back.recovery, RecoveryState::Attempted);
        assert!(!back.detected_at.is_empty());

        clear_session_lost().unwrap();
        assert!(read_session_lost().is_none());
        // Clearing an already-absent marker is a no-op.
        clear_session_lost().unwrap();
    }

    fn record(
        cause: Option<OutsideCause>,
        nobody_at_screen: bool,
        recovery: RecoveryState,
    ) -> SessionLostRecord {
        SessionLostRecord { cause, nobody_at_screen, ..SessionLostRecord::now("r", recovery) }
    }

    #[test]
    fn a_logout_says_so_and_holds_agents_back() {
        use RecoveryState::*;
        for recovery in [NotAttempted, Attempted, GaveUp] {
            let rec = record(Some(OutsideCause::LoggedOut), false, recovery);
            assert!(rec.banner().contains("you logged out/in"));
            assert!(rec.blocks_agents());
        }
    }

    #[test]
    fn started_over_ssh_claims_no_logout_and_agents_still_start() {
        let rec = record(Some(OutsideCause::StartedOutside), false, RecoveryState::GaveUp);
        assert!(!rec.banner().contains("logged out"), "{}", rec.banner());
        assert!(rec.banner().contains("over SSH"));
        assert!(rec.banner().contains("shelbi daemon restart"));
        assert!(!rec.blocks_agents());
        // Seconds from now they would start in the right place.
        assert!(SessionLostRecord { recovery: RecoveryState::Attempted, ..rec }.blocks_agents());
    }

    #[test]
    fn nobody_at_the_screen_claims_no_logout_and_says_what_to_do() {
        for (cause, blocked) in
            [(OutsideCause::StartedOutside, false), (OutsideCause::LoggedOut, true)]
        {
            let rec = record(Some(cause), true, RecoveryState::NotAttempted);
            assert!(rec.banner().starts_with("Nobody is logged in"), "{}", rec.banner());
            assert!(!rec.banner().contains("logged out"), "{}", rec.banner());
            assert!(rec.banner().contains("Log in there"), "{}", rec.banner());
            assert_eq!(rec.blocks_agents(), blocked);
        }
    }

    #[test]
    fn a_marker_from_before_the_cause_was_recorded_still_reads() {
        let old = r#"{"reason":"r","detected_at":"2026-11-05T00:00:00Z","recovery":"gave-up"}"#;
        let rec: SessionLostRecord = serde_json::from_str(old).unwrap();
        assert_eq!(rec.cause, None);
        assert!(rec.banner().contains("you logged out/in"), "that daemon knew no other cause");
        assert!(rec.blocks_agents());
    }

    #[test]
    fn write_replaces_the_prior_record() {
        let _g = HomeGuard::new("replace");
        write_session_lost(&SessionLostRecord::now("a", RecoveryState::NotAttempted)).unwrap();
        write_session_lost(&SessionLostRecord::now("b", RecoveryState::GaveUp)).unwrap();
        let back = read_session_lost().unwrap();
        assert_eq!(back.reason, "b");
        assert_eq!(back.recovery, RecoveryState::GaveUp);
    }
}
