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
//! - `put`: files a remote window drops on a terminal here, saved under this
//!   user's temp directory.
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
//! It never starts the daemon: `control` and `changes` fail to open while it
//! is stopped. Not intended for direct use by hand.

use std::io::{stdin, stdout, Read, Write};

use anyhow::Result;
use clap::Parser;
use shelbi_client::RelayServices;

/// Arguments for `shelbi relay`. There are none today: the relay serves the one
/// stdio channel it was started with and discovers sessions from the default
/// `~/.shelbi/sessions/` root.
#[derive(Debug, Parser)]
pub struct Args {}

/// Dispatch `shelbi relay`: serve the relay protocol over stdin/stdout until the
/// channel closes.
pub fn run(_args: Args) -> Result<()> {
    let root = shelbi_state::sessions_dir()?;
    let read: Box<dyn Read + Send> = Box::new(stdin());
    let write: Box<dyn Write + Send> = Box::new(stdout());
    shelbi_client::serve_relay_with(read, write, &root, services())?;
    Ok(())
}

/// The services this machine's relay offers.
fn services() -> RelayServices {
    RelayServices {
        // This machine's project source (`shelbi_orchestrator::source::
        // LocalSource`), the code a local window reads its project through,
        // so a remote window sees what a local one would.
        query: Some(shelbi_orchestrator::source::QueryAnswers::default().handler()),
        control_socket: shelbi_state::control_socket_path().ok(),
        hub_socket: shelbi_state::hub_socket_path().ok(),
        put_dir: put_dir(),
        session: Some(shelbi_orchestrator::session_connect::relay_opener()),
        pane: Some(
            shelbi_app::panes::remote::FarPanes::live(std::sync::Arc::new(shelbi_orchestrator::machine_panes::answer))
                .handler(),
        ),
    }
}

/// Where `put` saves the files a remote window drops on this machine's
/// terminals: this user's own temp directory (`$XDG_RUNTIME_DIR`, else
/// `$TMPDIR`), else `~/.shelbi/tmp`. Never a shared `/tmp`, where another
/// user could get there first.
fn put_dir() -> Option<std::path::PathBuf> {
    let private = ["XDG_RUNTIME_DIR", "TMPDIR"]
        .iter()
        .filter_map(std::env::var_os)
        .map(std::path::PathBuf::from)
        .find(|p| p.is_absolute() && p.is_dir() && p != std::path::Path::new("/tmp"));
    match private {
        Some(dir) => Some(dir.join("shelbi-drops")),
        None => shelbi_state::shelbi_home().ok().map(|home| home.join("tmp").join("drops")),
    }
}
