//! `shelbi relay` — bridge one stdio channel to every session on this machine,
//! and (relay protocol v2) to this machine's project reads, daemon control
//! socket and change notifications.
//!
//! Two kinds of client start this over SSH as a short-lived process:
//!
//! - the hub, to reach the sessions of a project's workspaces on this machine
//!   (`ssh <host> shelbi relay`);
//! - a remote desktop window on another machine, to show a project that lives
//!   here (`shelbi_app::launch::RemoteLink`), which also opens the services.
//!
//! It reads the [`shelbi_proto::relay`] envelope on stdin and writes it on
//! stdout. It holds no PTYs and no session state, so if it or the SSH
//! connection dies the client simply starts another. All the protocol
//! behavior lives in [`shelbi_client::serve_relay_with`]; this is the thin CLI
//! seam that injects the services:
//!
//! - `query`: `shelbi_orchestrator::source::QueryAnswers`, this machine's
//!   project source.
//! - `control`: this machine's `control.sock` (filtered by the relay).
//! - `changes`: this machine's `hub.sock` (subscribe only).
//! - `drop`: what a window on another machine drops on a terminal of a session
//!   here, saved under `~/.shelbi/tmp/drops`. Old ones are removed when a relay
//!   starts and at each drop ([`remove_old_drops`]). A session of a project here
//!   that runs on another of its machines has its drops passed on to that
//!   machine's relay (`shelbi_orchestrator::session_connect::relay_drops`).
//! - `session`: a session of a project here, on whichever of its machines it
//!   runs (`shelbi_orchestrator::session_connect::relay_opener`). One on
//!   another machine is reached through this machine's own relay to it, so a
//!   remote window streams it with no route of its own there (the second
//!   hop). That relay's SSH, and its `-R` forward, are this machine's.
//!
//! - `pane` (relay protocol v3): split panes of a project here. A remote
//!   window's split is resolved on this machine, with this machine's config
//!   (`editor:`, the project's agents and runners, the login `PATH`), and its
//!   session spawned here by this binary
//!   (`shelbi_app::panes::remote::FarPanes::live`). The window then attaches
//!   to it through `session` with the pane target.
//!
//! - `simulator` (relay protocol v4): this machine's simulators
//!   (`shelbi_orchestrator::sim_far`). Requests (list, start, stop, ...) are
//!   answered from this machine's store, an attach is bridged to a simulator's
//!   host here, its video paced by what the window says it has had, and a
//!   stream for another of the project's machines goes on through that
//!   machine's relay (a remote window's second hop).
//!
//! - `remote`: the remote API (`shelbi_orchestrator::remote_api`), what a
//!   phone reads and does on this machine's hub, agreed by feature rather than
//!   by version. `--device` names the paired phone it serves, so the
//!   per-device rules in `remote.yaml` apply.
//!
//! A relay started with `--device` serves a phone only while that phone is
//! paired (`shelbi_app::phones`): it won't start for one that isn't, and it
//! ends within half a second of the phone being removed. It offers only what a
//! phone needs: `remote`, and `session` for the orchestrator and workspace
//! agents the remote API names to attach to. Everything else (`query`,
//! `control`, `changes`, `pane`, `drop`, `simulator`, `session`'s other
//! targets, and the relay's own session list and `Open` by short id) is
//! refused, so the device limits in `remote.yaml` can't be gone
//! around through a same-version service they don't cover.
//!
//! Opening a service never starts the daemon: `control` and `changes` fail to
//! open while it is stopped. A remote API write starts it, as the same
//! `shelbi issue` command would. Not intended for direct use by hand.

use std::io::{stdin, stdout, Read, Write};

use anyhow::Result;
use clap::Parser;
use shelbi_client::RelayServices;

/// Arguments for `shelbi relay`. The relay serves the one stdio channel it was
/// started with and discovers sessions from the default `~/.shelbi/sessions/`
/// root.
#[derive(Debug, Parser)]
pub struct Args {
    /// The paired device this relay serves, by name: what the remote API's
    /// per-device rules in `remote.yaml` apply to. Set by a phone's
    /// `authorized_keys` line, never typed; without it the relay serves this
    /// machine's own user.
    #[arg(long, hide = true)]
    pub device: Option<String>,
}

/// Dispatch `shelbi relay`: serve the relay protocol over stdin/stdout until the
/// channel closes.
pub fn run(args: Args) -> Result<()> {
    if let Some(device) = &args.device {
        // Only while it is paired: removing it ends this relay.
        super::remote_phones::guard_relay(device)?;
    }
    let root = shelbi_state::sessions_dir()?;
    remove_old_drops();
    let read: Box<dyn Read + Send> = Box::new(stdin());
    let write: Box<dyn Write + Send> = Box::new(stdout());
    shelbi_client::serve_relay_with(read, write, &root, services(args.device))?;
    Ok(())
}

/// The services this machine's relay offers, to `device` (`None`: this
/// machine's own user).
fn services(device: Option<String>) -> RelayServices {
    if device.is_some() {
        return phone_services(device);
    }
    RelayServices {
        // This machine's project source (`shelbi_orchestrator::source::
        // LocalSource`), the code a local window reads its project through,
        // so a remote window sees what a local one would.
        query: Some(shelbi_orchestrator::source::QueryAnswers::default().handler()),
        control_socket: shelbi_state::control_socket_path().ok(),
        hub_socket: shelbi_state::hub_socket_path().ok(),
        drop_dir: drop_dir(),
        drop_log: Some(drop_log()),
        drop: Some(shelbi_orchestrator::session_connect::relay_drops()),
        session: Some(shelbi_orchestrator::session_connect::relay_opener()),
        pane: Some(
            shelbi_app::panes::remote::FarPanes::live(std::sync::Arc::new(shelbi_orchestrator::machine_panes::answer))
                .handler(),
        ),
        // This machine's simulators, for a window on another.
        simulator: Some(shelbi_orchestrator::sim_far::services()),
        // The remote API, agreed by feature: what a phone reads and does here.
        remote: Some(shelbi_orchestrator::remote_api::handler(device)),
        // This machine's own user: every session, by short id.
        refuse_local_sessions: false,
    }
}

/// What a relay for a paired device (a phone) offers: the remote API, whose
/// rules hold it to `remote.yaml`, and the terminals of the agents it names.
fn phone_services(device: Option<String>) -> RelayServices {
    RelayServices {
        session: Some(agents_only(shelbi_orchestrator::session_connect::relay_opener())),
        remote: Some(shelbi_orchestrator::remote_api::handler(device)),
        // No session by short id: those reach any terminal on this machine.
        refuse_local_sessions: true,
        ..RelayServices::default()
    }
}

/// `open`, refusing every target but the ones the remote API's sessions name
/// to attach to: the orchestrator and a workspace's agent.
fn agents_only(open: shelbi_client::SessionOpener) -> shelbi_client::SessionOpener {
    use shelbi_proto::SessionTarget;
    std::sync::Arc::new(move |project: &str, target: &SessionTarget| match target {
        SessionTarget::Orchestrator | SessionTarget::Workspace { .. } => open(project, target),
        _ => Err(shelbi_proto::SessionOpenError::Failed {
            message: "this device can open only the orchestrator's and the workspaces' agents".into(),
        }),
    })
}

/// Where `drop` saves what is dropped on this machine's terminals from another:
/// `~/.shelbi/tmp/drops`, each drop in a directory only this user can read. On
/// disk, as a drop can be large and stays there for days: `$XDG_RUNTIME_DIR` is
/// memory on Linux, and so may a `$TMPDIR` or `/tmp` be, which others may share
/// too.
fn drop_dir() -> Option<std::path::PathBuf> {
    shelbi_state::shelbi_home().ok().map(|home| home.join("tmp").join("drops"))
}

/// Remove the drops nobody uses any more, on a thread of its own. Called when
/// the daemon starts, and when a relay does: a machine that only runs agents
/// for another has no daemon.
pub(crate) fn remove_old_drops() {
    if let Some(root) = drop_dir() {
        shelbi_client::relay::drop_cleanup::remove_old_drops_in_background(root, Some(drop_log()));
    }
}

/// Where it's told that old drops couldn't be removed: this machine's
/// `events.log`. Not stderr, whose last line the other end of a relay's SSH
/// shows as the reason the connection was lost.
fn drop_log() -> shelbi_client::relay::drop_cleanup::DropLog {
    std::sync::Arc::new(|why| {
        let _ = shelbi_state::append_daemon_event("drop-cleanup-failed", why);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_support::{EnvGuard, ENV_LOCK};

    #[test]
    fn drops_are_saved_in_the_shelbi_home_whatever_the_temp_directories() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let env = EnvGuard::new(&["SHELBI_HOME", "XDG_RUNTIME_DIR", "TMPDIR"]);
        let (home, runtime) = (temp.path().join("home"), temp.path().join("runtime"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&runtime).unwrap();
        env.set("SHELBI_HOME", &home);
        env.set("XDG_RUNTIME_DIR", &runtime);
        env.set("TMPDIR", &runtime);
        assert_eq!(drop_dir(), Some(home.join("tmp").join("drops")));
    }

    #[test]
    fn a_relay_for_a_device_offers_only_what_a_phone_needs() {
        let phone = services(Some("phone".into()));
        assert!(phone.remote.is_some() && phone.session.is_some());
        assert!(phone.query.is_none() && phone.control_socket.is_none() && phone.hub_socket.is_none());
        assert!(phone.pane.is_none() && phone.simulator.is_none() && phone.drop.is_none() && phone.drop_dir.is_none());
        assert!(phone.refuse_local_sessions, "a phone can't list or open sessions by id");
        assert!(!services(None).refuse_local_sessions, "this machine's own user still can");

        // Its sessions: the agents, nothing else.
        let opened = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = opened.clone();
        let open = agents_only(std::sync::Arc::new(move |_: &str, target: &shelbi_proto::SessionTarget| {
            seen.lock().unwrap().push(target.clone());
            Err(shelbi_proto::SessionOpenError::Failed { message: "not here".into() })
        }));
        use shelbi_proto::SessionTarget;
        for target in [SessionTarget::Orchestrator, SessionTarget::Workspace { workspace: "alpha".into() }] {
            assert!(open("web", &target).is_err());
        }
        let pane = SessionTarget::Pane { id: "p1".into() };
        let Err(refused) = open("web", &pane) else { panic!("a pane opened") };
        assert!(refused.to_wire().contains("only the orchestrator"), "{}", refused.to_wire());
        assert_eq!(opened.lock().unwrap().len(), 2, "the pane never reached the opener");
    }
}
