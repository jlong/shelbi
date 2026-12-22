//! Workspaces the hub hasn't been able to poll for a while, so what is on
//! record about them may be out of date.
//!
//! One record per workspace, in `<project_dir>/poll-stalls.json` (`{ workspace
//! -> PollStall }`). The daemon's poll watch is the only writer
//! (`shelbi_orchestrator::poll_watch`); the sidebar model and `shelbi
//! workspace` read it, so neither shows an old state as the current one.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::{Error, Result};

use crate::{atomic_write, ensure_dir, project_dir};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollStall {
    /// The machine the workspace is on, as the project names it.
    pub machine: String,
    /// When the first poll that got nowhere began.
    pub since: DateTime<Utc>,
}

impl PollStall {
    /// How long it has been, in one unit: `7m`, `3h`, `2d`.
    pub fn age(&self, now: DateTime<Utc>) -> String {
        let minutes = (now - self.since).num_minutes().max(1);
        match minutes {
            m if m < 60 => format!("{m}m"),
            m if m < 24 * 60 => format!("{}h", m / 60),
            m => format!("{}d", m / (24 * 60)),
        }
    }
}

fn stalls_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("poll-stalls.json"))
}

/// `project`'s stalled workspaces. Unreadable reads as none.
pub fn poll_stalls(project: &str) -> BTreeMap<String, PollStall> {
    stalls_path(project)
        .ok()
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Replace `project`'s record. None left removes the file.
pub fn save_poll_stalls(project: &str, stalls: &BTreeMap<String, PollStall>) -> Result<()> {
    let path = stalls_path(project)?;
    if stalls.is_empty() {
        return match fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Error::Io(e)),
            _ => Ok(()),
        };
    }
    ensure_dir(&project_dir(project)?)?;
    let bytes = serde_json::to_vec_pretty(stalls).map_err(|e| Error::Other(format!("poll-stalls.json: {e}")))?;
    atomic_write(&path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_age_is_one_unit() {
        let now = Utc::now();
        let age = |minutes| PollStall { machine: "m".into(), since: now - chrono::Duration::minutes(minutes) }.age(now);
        assert_eq!([0, 5, 59, 60, 150, 1440, 4000].map(age), ["1m", "5m", "59m", "1h", "2h", "1d", "2d"]);
    }
}
