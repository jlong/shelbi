//! Signalling a child started as its own process group leader
//! (`Command::process_group(0)`, or [`crate::platform::new_process_group`]),
//! so a probe that spawns helpers stops them all.

use crate::platform::{self, signal};

/// Ask the group `pgid` leads to stop (`SIGTERM`), or make it (`SIGKILL`)
/// when `force`. Errors (the group is already gone) are ignored. On Windows
/// both terminate the whole process tree.
pub fn signal_process_group(pgid: u32, force: bool) {
    let sig = if force { signal::SIGKILL } else { signal::SIGTERM };
    let _ = platform::signal_group(pgid, sig);
}
