//! Clearing a cargo build folder that other programs may be using.
//!
//! Anyone can build in a shared `target/`: a worker's job, a person's own
//! `cargo`, another probe. None of them takes a lock of Shelbi's, so
//! [`clear`] looks for what they do leave: cargo's own locks, and programs
//! running from the folder.

use std::path::Path;

use shelbi_core::{Error, Host, Result};

/// Moves the folder away on its own machine, holding every cargo lock in it.
/// One script, so the same check runs here and over SSH.
const MOVE_AWAY: &str = include_str!("clear_target.sh");

/// What cleared folders are called while they are being deleted.
const CLEARED_PREFIX: &str = "cleared-target-";

/// What [`clear`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cleared {
    /// The folder is gone.
    Yes,
    /// Somebody is using it, so it was left alone. Says who.
    InUse(String),
}

/// Delete the build folder `target` on `host`, unless a cargo is building in it
/// or a program is running from it.
///
/// The folder is first moved into `holding`, a folder on the same disk, and
/// deleted there, so a build that starts meanwhile gets a fresh one.
pub(crate) fn clear(host: &Host, target: &Path, holding: &Path) -> Result<Cleared> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // `/` also on Windows, where the script cuts the name off at the last one.
    let away = format!("{}/{CLEARED_PREFIX}{}-{seq}", holding.to_string_lossy(), std::process::id());
    let dir = target.to_string_lossy();
    let said = crate::zen::probe_run_capture(
        host,
        ["sh", "-c", MOVE_AWAY, "sh", MOVE_AWAY, dir.as_ref(), &away, "start"],
    )?;
    let said = said.trim();
    let (what, detail) = said.split_once(' ').unwrap_or((said, ""));
    let in_use = |why: String| Ok(Cleared::InUse(why));
    match what {
        "moved" => {}
        "locked" => return in_use(format!("a cargo build holds {detail}")),
        "running" => return in_use(format!("a program is running from it: {detail}")),
        "changed" => return in_use("a cargo build just started in it".into()),
        "unlockable" => {
            return in_use("can't tell whether cargo is building in it without `flock` or `perl`".into())
        }
        // An open file is what stops the move there.
        "failed" if cfg!(windows) && !host.is_ssh() => {
            return in_use(format!("Windows wouldn't move it: {detail}"))
        }
        _ => return Err(Error::Other(format!("couldn't move {dir} out of the way: {said}"))),
    }
    delete_cleared(host, holding)?;
    Ok(Cleared::Yes)
}

/// Delete the folders [`clear`] moved into `holding`, including any left by one
/// that was stopped halfway.
pub(crate) fn delete_cleared(host: &Host, holding: &Path) -> Result<()> {
    let holding = holding.to_string_lossy();
    let script = format!(r#"rm -rf "$1"/{CLEARED_PREFIX}*"#);
    crate::zen::probe_run_capture(host, ["sh", "-c", &script, "sh", holding.as_ref()]).map(|_| ())
}

#[cfg(test)]
mod tests;
