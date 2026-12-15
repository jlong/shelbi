//! `shelbi __finish-update`: the second half of Update Shelbi, run on the
//! machine that was updated by the binary that was just put in place.
//!
//! Replacing `~/.shelbi/bin/shelbi` leaves a running hub daemon on the old
//! version. This restarts it, but only when no workspace on this machine has
//! an issue in progress, from any project or hub: another hub's agents and
//! relays run through this machine's daemon too. Otherwise it restarts nothing
//! and says what is running, and the client offers the restart once it's done.
//!
//! What counts as running, so that no hub has to be asked:
//!
//! - a live session on this machine that serves an issue, whichever hub started
//!   it (a workspace that finished its issue has no session);
//! - an issue this machine's own boards have in progress in one of its local
//!   workspaces, whether or not its session is up yet.
//!
//! `--check` only looks. Either way the answer is one line of JSON
//! ([`DaemonRefresh`]).

use std::collections::BTreeSet;

use anyhow::{anyhow, Result};
use shelbi_app::launch::setup::DaemonRefresh;
use shelbi_core::MachineKind;
use shelbi_state::DaemonProbe;

/// Run `shelbi __finish-update [--check]`.
pub fn finish_update(check: bool) -> Result<()> {
    println!("{}", serde_json::to_string(&refresh(check)?)?);
    Ok(())
}

fn refresh(check: bool) -> Result<DaemonRefresh> {
    if !stale(&shelbi_state::probe_daemon_hello()) {
        return Ok(DaemonRefresh::Current);
    }
    let running = running_here()?;
    if check || !running.is_empty() {
        return Ok(DaemonRefresh::Stale { running });
    }
    super::lifecycle::restart_quietly()?;
    Ok(DaemonRefresh::Restarted)
}

/// Whether a daemon is running that isn't this binary's version.
fn stale(probe: &DaemonProbe) -> bool {
    match probe {
        DaemonProbe::NotRunning => false,
        DaemonProbe::NoHello => true,
        DaemonProbe::Hello(hello) => hello.version != shelbi_state::CLIENT_VERSION,
    }
}

/// What's in progress on this machine, as `fix-login (delta)`, sorted.
fn running_here() -> Result<Vec<String>> {
    let root = shelbi_state::sessions_dir().map_err(|e| anyhow!(e))?;
    let mut out = BTreeSet::new();
    for s in shelbi_client::list(&root).map_err(|e| anyhow!("listing sessions: {e}"))? {
        if let Some(issue) = s.meta.task.as_deref().filter(|_| s.alive) {
            if let Some(workspace) = agent_workspace(&s.meta.name) {
                out.insert(label(issue, workspace));
            }
        }
    }
    // A project that can't be read adds nothing: what it has running is a
    // session, counted above.
    for project in shelbi_state::list_projects().map_err(|e| anyhow!(e))? {
        let Ok(project) = shelbi_state::load_project(&project.name) else {
            continue;
        };
        let Ok(board) = shelbi_state::BoardOccupancy::read(&project) else {
            continue;
        };
        for file in board.working() {
            let Some(name) = file.task.assigned_to.as_deref() else {
                continue;
            };
            let here = project.workspaces.iter().find(|w| w.name == name).is_some_and(|w| {
                project.machines.iter().any(|m| m.name == w.machine && m.kind == MachineKind::Local)
            });
            if here {
                out.insert(label(&file.task.id, name));
            }
        }
    }
    Ok(out.into_iter().collect())
}

fn label(issue: &str, workspace: &str) -> String {
    format!("{issue} ({workspace})")
}

/// The workspace whose agent the session `name` runs. `None` for a viewer
/// beside it (`<project>/ws/<workspace>/diff`, `…/shell`), which a restart
/// doesn't concern.
fn agent_workspace(name: &str) -> Option<&str> {
    let parts: Vec<&str> = name.split('/').collect();
    match parts.as_slice() {
        [.., "diff" | "shell"] if parts.len() > 3 => None,
        [_, "ws" | "review", workspace, ..] => Some(workspace),
        // Not a name this build knows, but it serves an issue: count it.
        _ => Some(name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_daemon_of_another_version_is_stale() {
        let hello = |version: &str| {
            let json = format!(r#"{{"hello":"shelbi-daemon","version":"{version}","protocol":1}}"#);
            DaemonProbe::Hello(serde_json::from_str(&json).unwrap())
        };
        assert!(!stale(&DaemonProbe::NotRunning));
        assert!(stale(&DaemonProbe::NoHello), "older than the handshake");
        assert!(!stale(&hello(shelbi_state::CLIENT_VERSION)));
        assert!(stale(&hello("0.0.1")));
    }

    #[test]
    fn agents_count_and_the_viewers_beside_them_dont() {
        assert_eq!(agent_workspace("api/ws/delta"), Some("delta"));
        assert_eq!(agent_workspace("api/review/review/agent"), Some("review"));
        assert_eq!(agent_workspace("api/ws/delta/diff"), None);
        assert_eq!(agent_workspace("api/ws/delta/shell"), None);
        assert_eq!(agent_workspace("api/ws/diff"), Some("diff"), "a workspace named diff");
        assert_eq!(agent_workspace("something-new"), Some("something-new"));
    }
}
