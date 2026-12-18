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

use std::process::{Command, ExitStatus, Output, Stdio};
use std::time::Duration;

use shelbi_core::Host;
use shelbi_state::tailnet::ssh::{self, Approval, Connection};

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

/// Open the shared connection to `host` by running `open`: an `ssh` that runs
/// `true` there and leaves the connection up. It gets `deadline`, not counting
/// the time one of `askpass`'s dialogs is open.
///
/// When Tailscale wants the sign-in approved, this returns at once with a
/// failure that says so ([`ssh::approval_line`]), and the `ssh` stays: it
/// becomes the shared connection once someone approves. Until then nothing
/// dials again, in any process, since that would only make another link.
pub fn open_shared(
    host: &str,
    mut open: Command,
    askpass: Option<&Askpass>,
    deadline: Duration,
) -> std::io::Result<Output> {
    // Unsupported on a Windows hub.
    crate::ssh_supported()?;
    if let Some(approval) = ssh::waiting_approval(host) {
        return Ok(needs_approval(&approval.link));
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
        if let Some(link) = failure::approval_link(&said.text()) {
            ssh::set_approval(host, Some(Approval::now(&link, child.id())));
            // Someone has to collect it, or it looks alive after it ended.
            let host = host.to_string();
            std::thread::spawn(move || {
                if child.wait().is_ok_and(|status| status.code() != Some(SSH_FAILED)) {
                    ssh::set_approval(&host, None);
                }
            });
            return Ok(needs_approval(&link));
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

/// The failure of an `ssh` that waits for `link`, for everything that reads
/// `ssh`'s failures.
fn needs_approval(link: &str) -> Output {
    Output {
        status: ssh_failed(),
        stdout: Vec::new(),
        stderr: format!("{}\n", ssh::approval_line(link)).into_bytes(),
    }
}

/// An exit status of [`SSH_FAILED`].
#[cfg(unix)]
fn ssh_failed() -> ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    ExitStatus::from_raw(SSH_FAILED << 8)
}

#[cfg(windows)]
fn ssh_failed() -> ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    ExitStatus::from_raw(SSH_FAILED as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_ssh_takes_nothing_more() {
        assert_eq!(opts_for(&Connection::Plain), Vec::<String>::new());
    }
}
