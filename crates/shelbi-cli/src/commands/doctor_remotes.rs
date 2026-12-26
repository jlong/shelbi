//! The Remotes section of `shelbi doctor`: for each machine the project reaches
//! over SSH, whether it's up, SSH gets in, Shelbi's connection starts there, and
//! which Shelbi answers.
//!
//! Each part is tried by itself, so a failure is never put down to the wrong
//! one: SSH over a plain connection of its own, and Shelbi's only when that
//! worked. What Tailscale knows is added where there is any
//! (`Plans/tailnet-machines.md`, section 9), and without it the rows are the
//! same less that part.

use std::time::Duration;

use chrono::Utc;
use shelbi_core::{Host, Project};
use shelbi_orchestrator::machine::{self as m, Compat, Os, RemoteExec, SshExec, Version};
use shelbi_orchestrator::{diagnosis, remote_session};
use shelbi_ssh::failure::{ConnectionFailure, FailedPart};
use shelbi_state::tailnet::{self, MachineState, Offline, Pong};

/// Tailscale's status is read again when it's older than this.
const STATUS_AGE: Duration = Duration::from_secs(5);
const VERSION_DEADLINE: Duration = Duration::from_secs(10);

/// One line of the report, shaped as `Plans/shelbi-doctor.md` has it.
#[derive(Debug, PartialEq, Eq)]
struct Finding {
    ok: bool,
    summary: String,
    detail: String,
    fix: Option<String>,
}

/// What was found out about one machine.
#[derive(Debug, Default)]
struct Checked {
    offline: Option<Offline>,
    /// Tailscale says it's online.
    online: bool,
    /// What it's called on the tailnet now, as a sentence that says what to do.
    renamed: Option<String>,
    os: Option<Os>,
    pong: Option<Pong>,
    /// `None` for what wasn't tried.
    ssh: Option<Result<(), ConnectionFailure>>,
    relay: Option<Result<(), ConnectionFailure>>,
    version: Option<Version>,
}

/// Print the section, a row as each machine answers. Nothing for a project with
/// no SSH machines. Takes up to half a minute when one doesn't answer.
pub fn report(project: &Project) {
    let remotes: Vec<(&str, String)> = project
        .machines
        .iter()
        .filter_map(|machine| match machine.host() {
            Host::Ssh { host } => Some((machine.name.as_str(), host)),
            Host::Local => None,
        })
        .collect();
    let Some(width) = remotes.iter().map(|(name, _)| name.chars().count()).max() else {
        return;
    };
    println!("Remotes");
    if let Err(e) = tailnet::refresh_if_older_than(STATUS_AGE) {
        tracing::debug!("couldn't read Tailscale's status: {e}");
    }
    std::thread::scope(|scope| {
        let checks: Vec<_> =
            remotes.iter().map(|(name, host)| (name, scope.spawn(move || check(name, host)))).collect();
        for (name, checking) in checks {
            let checked = checking.join().unwrap_or_else(|e| std::panic::resume_unwind(e));
            for line in rows(&finding(name, &checked, &m::hub_version()), width) {
                println!("{line}");
            }
        }
    });
    println!();
}

fn check(name: &str, host: &str) -> Checked {
    let target = Host::Ssh { host: host.to_string() };
    let mut found = Checked {
        os: tailnet::os_of(host).as_deref().and_then(Os::from_hint),
        ..Checked::default()
    };
    if let Some(MachineState::Offline(offline)) = tailnet::host_state(&target, None) {
        found.offline = Some(offline);
        return found;
    }
    let plain = diagnosis::plain_ssh(host);
    let ssh = m::try_ssh(&plain);
    let failure = ssh.as_ref().err().map(m::tailnet_failure);
    // Asked as a failure either way, since only that says what Tailscale adds.
    let asked = failure.clone().unwrap_or(tailnet::Failure {
        part: tailnet::FailedPart::Shelbi,
        line: None,
        approval: None,
    });
    match tailnet::host_state(&target, Some(asked)) {
        Some(MachineState::Offline(offline)) if ssh.is_err() => {
            found.offline = Some(offline);
            return found;
        }
        Some(MachineState::Unreachable(it)) => {
            found.online = it.online;
            found.renamed = it.sentence(name).filter(|_| it.renamed_to.is_some() && ssh.is_err());
        }
        // It answered a moment ago.
        Some(MachineState::Reachable) => found.online = true,
        _ => {}
    }
    if ssh.is_ok() {
        tailnet::note_answer(host);
        found.relay = Some(remote_session::try_relay(&target));
        if let Some(Ok(())) = found.relay {
            found.version = version(&target);
        }
    }
    // When all is well it says how the machine is reached. When only Shelbi's
    // part failed, the network isn't what to look at.
    let is_well = matches!(found.relay, Some(Ok(())));
    let ssh_didnt_connect = failure.is_some_and(|f| f.is_worth_a_ping() && !diagnosis::waits_for_sign_in(&f));
    if is_well || ssh_didnt_connect {
        found.pong = tailnet::ping(host, false);
    }
    found.ssh = Some(ssh);
    found
}

/// The version of the `shelbi` whose relay answered.
fn version(host: &Host) -> Option<Version> {
    let exec = SshExec::with_deadline(host.clone(), "", VERSION_DEADLINE);
    let bin = shelbi_core::shell_escape(&remote_session::relay_bin_for_host(host));
    let out = exec.run_script(&format!("{bin} --version")).ok().filter(|out| out.success())?;
    m::parse_version_output(&out.stdout)
}

fn finding(name: &str, found: &Checked, hub: &Version) -> Finding {
    if let Some(offline) = &found.offline {
        let detail = offline.short(Utc::now());
        return Finding { ok: false, summary: name.into(), detail, fix: None };
    }
    let mut parts = Vec::new();
    parts.extend(found.online.then(|| "online".to_string()));
    parts.extend(found.pong.as_ref().and_then(Pong::short));
    for (part, tried) in [("ssh", &found.ssh), ("relay", &found.relay)] {
        parts.extend(tried.as_ref().map(|tried| match tried {
            Ok(()) => format!("{part} ok"),
            Err(failure) => format!("{part}: {}", failure.line.as_deref().unwrap_or("it ended without saying why")),
        }));
    }
    parts.extend(found.version.map(|v| format!("shelbi {v}")));
    let fix = match (&found.ssh, &found.relay) {
        (Some(Err(failure)), _) => Some(ssh_fix(name, found, failure)),
        (_, Some(Err(_))) => {
            Some(format!("SSH works. Shelbi's connection didn't start: shelbi machine setup {name}"))
        }
        _ => found.version.and_then(|there| match m::classify_compat(&there, hub) {
            Compat::Compatible => None,
            Compat::TooOld => Some(format!("This computer runs {hub}. Update the one there: shelbi machine setup {name}")),
            Compat::TooNew => Some(format!("This computer runs {hub}, which is older. Update Shelbi here.")),
        }),
    };
    Finding { ok: fix.is_none(), summary: name.into(), detail: parts.join(" · "), fix }
}

fn ssh_fix(name: &str, found: &Checked, failure: &ConnectionFailure) -> String {
    if let Some(renamed) = &found.renamed {
        return renamed.clone();
    }
    let known = m::tailnet_failure(failure);
    let refused = failure.line.as_ref().is_some_and(|l| l.to_ascii_lowercase().contains("connection refused"));
    let from_tailscale = failure.line.as_ref().is_some_and(|l| l.starts_with("tailscale:"));
    match (failure.part, &found.pong) {
        (FailedPart::SignIn, _) if from_tailscale => {
            format!("Your tailnet policy has to let this computer sign in to {name}.")
        }
        (FailedPart::SignIn, _) => format!("SSH reached {name} and couldn't sign in. See what it asks for: ssh {name}"),
        _ if diagnosis::waits_for_sign_in(&known) => {
            format!("SSH reached {name}, which is waiting for you to sign in: ssh {name}")
        }
        _ if refused => format!(
            "Nothing accepted SSH on {name}: {}",
            match found.os {
                Some(Os::Linux) => "sudo systemctl status ssh",
                Some(Os::Darwin) => "turn on Remote Login in System Settings ▸ General ▸ Sharing",
                None => "check that its SSH server is running",
            }
        ),
        (_, Some(Pong::NoReply)) => format!("{name} may have just gone to sleep."),
        (_, Some(Pong::Direct { .. } | Pong::Relay { .. } | Pong::PeerRelay { .. })) if known.is_worth_a_ping() => {
            "SSH got no answer. Check its SSH server, its firewall, and that your tailnet policy allows port 22.".into()
        }
        _ => format!("Check that {name} is on, and that its SSH host is right."),
    }
}

fn rows(finding: &Finding, width: usize) -> Vec<String> {
    let mark = if finding.ok { '✓' } else { '✗' };
    let mut rows = vec![format!("  {mark} {:<width$}  {}", finding.summary, finding.detail)];
    rows.extend(finding.fix.as_ref().map(|fix| format!("      → {fix}")));
    rows
}

#[cfg(test)]
mod tests {
    use shelbi_ssh::failure::classify_failure;

    use super::*;

    fn hub() -> Version {
        m::parse_version("0.17.0").unwrap()
    }

    fn failed(code: i32, stderr: &str) -> Option<Result<(), ConnectionFailure>> {
        Some(Err(classify_failure(Some(code), stderr)))
    }

    fn report(name: &str, found: Checked) -> String {
        rows(&finding(name, &found, &hub()), 10).join("\n")
    }

    const REFUSED: &str = "ssh: connect to host devbox port 22: Connection refused";
    const TIMED_OUT: &str = "ssh: connect to host devbox port 22: Operation timed out";

    /// The plan's four rows.
    #[test]
    fn remotes_read_as_planned() {
        let well = Checked {
            online: true,
            pong: Some(Pong::Direct { ms: 8 }),
            ssh: Some(Ok(())),
            relay: Some(Ok(())),
            version: m::parse_version("0.17.0"),
            ..Checked::default()
        };
        assert_eq!(report("mac2", well), "  ✓ mac2        online · direct, 8 ms · ssh ok · relay ok · shelbi 0.17.0");
        let refused = Checked {
            online: true,
            os: Some(Os::Linux),
            pong: Some(Pong::Direct { ms: 6 }),
            ssh: failed(255, REFUSED),
            ..Checked::default()
        };
        assert_eq!(
            report("devbox", refused),
            "  ✗ devbox      online · direct, 6 ms · ssh: Connection refused\n      \
             → Nothing accepted SSH on devbox: sudo systemctl status ssh"
        );
        let no_shelbi = Checked {
            online: true,
            ssh: Some(Ok(())),
            relay: failed(127, "shelbi: command not found"),
            ..Checked::default()
        };
        assert_eq!(
            report("studio", no_shelbi),
            "  ✗ studio      online · ssh ok · relay: shelbi: command not found\n      \
             → SSH works. Shelbi's connection didn't start: shelbi machine setup studio"
        );
        let last_seen = Some(Utc::now() - chrono::TimeDelta::minutes(125));
        let away = Checked { offline: Some(Offline { last_seen, expired: false }), ..Checked::default() };
        assert_eq!(report("ohmacky", away), "  ✗ ohmacky     offline · last seen 2h ago");
    }

    #[test]
    fn without_tailscale_the_rows_have_only_ssh_relay_and_shelbi() {
        let well = Checked {
            ssh: Some(Ok(())),
            relay: Some(Ok(())),
            version: m::parse_version("0.17.3"),
            ..Checked::default()
        };
        assert_eq!(report("mac2", well), "  ✓ mac2        ssh ok · relay ok · shelbi 0.17.3");
        let refused = report("devbox", Checked { ssh: failed(255, REFUSED), ..Checked::default() });
        assert!(refused.ends_with("→ Nothing accepted SSH on devbox: check that its SSH server is running"), "{refused}");
        let no_answer = report("devbox", Checked { ssh: failed(255, TIMED_OUT), ..Checked::default() });
        assert!(no_answer.contains("ssh: Operation timed out\n"), "{no_answer}");
        assert!(!no_answer.to_lowercase().contains("tail"), "{no_answer}");
    }

    #[test]
    fn the_fix_follows_what_failed() {
        let fix = |found: Checked| finding("devbox", &found, &hub()).fix.unwrap();
        let ssh = |stderr, pong| Checked { online: true, pong, ssh: failed(255, stderr), ..Checked::default() };
        let policy = fix(ssh(TIMED_OUT, Some(Pong::Direct { ms: 6 })));
        assert!(policy.contains("tailnet policy allows port 22"), "{policy}");
        assert!(fix(ssh(TIMED_OUT, Some(Pong::NoReply))).contains("gone to sleep"));
        assert!(!fix(ssh(TIMED_OUT, Some(Pong::Unreadable))).contains("tailnet"));
        assert!(fix(ssh("devbox: Permission denied (publickey).", None)).contains("couldn't sign in"));
        let policy = "tailscale: tailnet policy does not permit you to SSH as user \"me\"";
        assert!(fix(ssh(policy, None)).contains("Your tailnet policy has to let this computer sign in to devbox."));
        let there = |v| Checked { ssh: Some(Ok(())), relay: Some(Ok(())), version: m::parse_version(v), ..Checked::default() };
        assert!(fix(there("0.16.0")).contains("shelbi machine setup devbox"));
        assert!(fix(there("0.18.0")).contains("Update Shelbi here"));
        let silent = Checked { ssh: Some(Ok(())), relay: failed(255, ""), ..Checked::default() };
        assert_eq!(finding("devbox", &silent, &hub()).detail, "ssh ok · relay: it ended without saying why");
    }
}
