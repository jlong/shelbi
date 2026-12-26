//! Signing in through Tailscale's SSH server (`Plans/tailnet-machines.md`,
//! section 10).
//!
//! [`connection_opts`] is the one place that says what `ssh` needs to sign in
//! to a machine with the tailnet identity instead of the user's keys. The path
//! of a shared connection is a hash that includes `HostName`, so **every command
//! that opens, uses, checks or closes one has to pass them**, or it looks at
//! another connection.
//!
//! [`open_shared`] opens the shared connection of any machine with that server,
//! whichever way Shelbi signs in. Tailscale can hold a sign-in until someone
//! approves it in a browser, and only says so in a banner that `ssh` hides at
//! the usual `LogLevel`. A command that opened the connection itself would hang
//! there for half an hour.

use std::process::{Command, Output, Stdio};
use std::time::Duration;

use shelbi_core::Host;
use shelbi_state::tailnet::ssh::{self, Approval, ApprovalLink, Connection};

use crate::askpass::{Askpass, AskingClock, PromptWatch};
use crate::failure::{self, StderrTail};

/// What `ssh <host>` takes, ahead of its other options, to sign in the way
/// Shelbi signs in to `host` now. Nothing when that is with the user's keys.
pub fn connection_opts(host: &str) -> Vec<String> {
    opts_for(&ssh::in_force(host))
}

/// [`connection_opts`] for a machine that is signed in to as `connection`, such
/// as one whose connection was just replaced.
///
/// The host string stays what it was, so `User`, `ForwardAgent` and the rest of
/// the user's config for it still count.
pub fn opts_for(connection: &Connection) -> Vec<String> {
    let Connection::Tailscale { host_name } = connection else {
        return Vec::new();
    };
    // Without the file nothing is trusted, which is what its absence means.
    let keys = ssh::known_hosts_path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "none".into());
    let keys = if keys.contains(char::is_whitespace) { format!("\"{keys}\"") } else { keys };
    [
        format!("HostName={host_name}"),
        // Not `IdentityAgent=none`, which would end agent forwarding too.
        "PubkeyAuthentication=no".into(),
        format!("UserKnownHostsFile={keys}"),
        "GlobalKnownHostsFile=/dev/null".into(),
        "StrictHostKeyChecking=yes".into(),
        "UpdateHostKeys=no".into(),
    ]
    .into_iter()
    .flat_map(|option| ["-o".to_string(), option])
    .collect()
}

/// Goes ahead of the managed options, and wins: `ssh` keeps the first value it
/// sees for each option.
pub const AT_INFO: [&str; 2] = ["-o", "LogLevel=INFO"];

/// Whether to open connections to `host` with [`open_shared`] and at
/// `LogLevel=INFO`: it has Tailscale's SSH server, which says why it refuses
/// someone, or that it waits for an approval, in a login banner. `ssh` hides
/// that at the usual `ERROR`, where a refusal is an exit 255 and not one word.
///
/// Everyone else's `ssh` runs as it always has. Whoever opens one at `INFO`
/// reads its stderr through [`failure::without_chatter`].
pub fn has_tailscale_server(host: &str) -> bool {
    ssh::in_force(host).is_tailscale() || shelbi_state::tailnet::read().is_some_and(|file| file.offers_ssh(host))
}

/// [`has_tailscale_server`], and nobody is debugging with
/// `SHELBI_SSH_LOG_LEVEL`.
pub fn hears_tailscale(host: &Host) -> bool {
    let Host::Ssh { host } = host else { return false };
    level_is_ours() && has_tailscale_server(host)
}

fn level_is_ours() -> bool {
    std::env::var("SHELBI_SSH_LOG_LEVEL").map_or(true, |level| level.trim().is_empty())
}

/// Tailscale holds the sign-in until someone opens this link and approves it.
///
/// Commands return it as the error inside their [`std::io::Error`], where
/// [`approval_of`] finds it. It is never read back from what `ssh` printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeedsApproval(pub ApprovalLink);

impl std::fmt::Display for NeedsApproval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "approve the sign-in on Tailscale: {}", self.0)
    }
}

impl std::error::Error for NeedsApproval {}

impl From<NeedsApproval> for std::io::Error {
    fn from(needs: NeedsApproval) -> Self {
        std::io::Error::other(needs)
    }
}

/// The link to approve, when that is what `e` is about.
pub fn approval_of(e: &std::io::Error) -> Option<&ApprovalLink> {
    e.get_ref()?.downcast_ref::<NeedsApproval>().map(|needs| &needs.0)
}

/// How long an `ssh` that seems to wait for an approval is watched before it's
/// believed.
const SETTLE: Duration = Duration::from_millis(200);

/// Open the shared connection to `host` by running `open`: an `ssh` that runs
/// `true` there and leaves the connection up. `is_up` asks whether it is
/// (`ssh -O check`). It gets `deadline`, not counting the time one of
/// `askpass`'s dialogs is open.
///
/// When Tailscale wants the sign-in approved, this fails at once with
/// [`NeedsApproval`], and the `ssh` stays: it becomes the shared connection once
/// someone approves. Until then nothing dials again, in any process, since that
/// would only make another link.
pub fn open_shared(
    host: &str,
    mut open: Command,
    askpass: Option<&Askpass>,
    deadline: Duration,
    is_up: &dyn Fn() -> bool,
) -> std::io::Result<Output> {
    // Unsupported on a Windows hub.
    crate::ssh_supported()?;
    if let Some(approval) = ssh::waiting_approval(host) {
        return Err(NeedsApproval(approval.link).into());
    }
    let mut watch = askpass.and_then(|askpass| {
        askpass.apply(&mut open);
        let watch = PromptWatch::new().ok()?;
        watch.apply(&mut open);
        Some(watch)
    });
    // In its own group, so a Ctrl+C meant for this process leaves it waiting.
    open.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    shelbi_core::platform::new_process_group(&mut open);
    tracing::debug!(?open, host, "ssh::open_shared");
    let mut child = open.spawn()?;
    let said = StderrTail::follow(child.stderr.take().expect("stderr was piped"));
    let mut clock = AskingClock::start(watch.as_mut());
    // The last word looked at as a link, and whether the sign-in is over.
    let (mut looked_at, mut signed_in) = (None, false);
    loop {
        if let Some(status) = child.try_wait()? {
            // The connection it leaves behind doesn't hold the pipe.
            said.wait_end(Duration::from_millis(500));
            if status.code() != Some(SSH_FAILED) {
                ssh::set_approval(host, None);
            }
            let stderr = failure::without_chatter(&said.text()).into_bytes();
            return Ok(Output { status, stdout: Vec::new(), stderr });
        }
        let asked = if signed_in { None } else { failure::asked_link(&said.text()) };
        if asked.is_some() && asked != looked_at {
            // `ssh` listens for others on the connection from the moment it's
            // signed in, before anything runs on the machine. So while nobody
            // can share it, what was printed came with the sign-in. An `ssh`
            // that just lost its connection can't be shared either, but ends.
            signed_in = is_up();
            if !signed_in {
                std::thread::sleep(SETTLE);
                if child.try_wait()?.is_some() {
                    continue;
                }
                signed_in = is_up();
            }
            let link = asked.as_deref().filter(|_| !signed_in).and_then(ApprovalLink::read);
            looked_at = asked;
            if let Some(link) = link {
                ssh::set_approval(host, Some(Approval::now(&link, child.id())));
                // Someone has to collect it, or it looks alive after it ended.
                let host = host.to_string();
                std::thread::spawn(move || {
                    if child.wait().is_ok_and(|status| status.code() != Some(SSH_FAILED)) {
                        ssh::set_approval(&host, None);
                    }
                });
                return Err(NeedsApproval(link).into());
            }
        }
        if clock.expired(deadline) {
            let _ = child.kill();
            let _ = child.wait();
            let why = format!("no answer after {}s", deadline.as_secs());
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, why));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The exit code `ssh` uses for its own failures.
const SSH_FAILED: i32 = 255;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_ssh_takes_nothing_more() {
        assert_eq!(opts_for(&Connection::Plain), Vec::<String>::new());
    }
}
