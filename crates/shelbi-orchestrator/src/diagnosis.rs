//! What more there is to say about a connection that failed, found out after
//! its error is already on screen (`Plans/tailnet-machines.md`, section 9).
//!
//! First whose failure it is. A shared connection or a relay can die without
//! saying why, and then one plain `ssh` to the machine settles it: when that
//! works, the failure is Shelbi's and the network isn't mentioned. Then, only
//! when SSH itself didn't connect to a machine Tailscale has online, one
//! `tailscale ping` ([`tailnet::ping`], which is rate limited) says how far
//! Tailscale gets.
//!
//! All of it can take 16 seconds, so never hold an error back for it.

use std::time::Duration;

use shelbi_ssh::failure::ConnectionFailure;
use shelbi_state::tailnet::{self, FailedPart, Failure, MachineState};

use crate::machine::{tailnet_failure, try_ssh, RemoteExec, SshExec};

/// How long the plain `ssh` gets.
pub const PLAIN_SSH_DEADLINE: Duration = Duration::from_secs(10);

/// What to add to `failure`, a failed connection to `host`, as one or more
/// sentences about `name`. `again` when the user just asked to try again, which
/// is the only thing that pings a machine twice in five minutes. `None` when
/// there is nothing to add. Blocking.
pub fn explain(host: &str, name: &str, failure: &ConnectionFailure, again: bool) -> Option<String> {
    // The far side answered: whatever this is, it was already said.
    if failure.ssh_worked() {
        return None;
    }
    explain_failure(host, name, &tailnet_failure(failure), again)
}

/// [`explain`], for a failure kept without its exit code.
pub fn explain_failure(host: &str, name: &str, failure: &Failure, again: bool) -> Option<String> {
    explain_over(&plain_ssh(host), host, name, failure, again)
}

/// One `ssh` to `host` over a connection of its own.
pub fn plain_ssh(host: &str) -> SshExec {
    SshExec::fresh(host, PLAIN_SSH_DEADLINE)
}

/// [`explain_failure`], with `plain` as the plain `ssh` to the machine.
pub fn explain_over(
    plain: &dyn RemoteExec,
    host: &str,
    name: &str,
    failure: &Failure,
    again: bool,
) -> Option<String> {
    // An offline machine is said to be offline, and that is the whole answer.
    let target = shelbi_core::Host::Ssh { host: host.to_string() };
    if let Some(MachineState::Offline(_)) = tailnet::host_state(&target, None) {
        return None;
    }
    match failure.part {
        FailedPart::SignIn => None,
        FailedPart::Ssh => ping(host, name, failure, again),
        FailedPart::Shelbi => match try_ssh(plain) {
            Ok(()) => {
                tailnet::note_answer(host);
                let why = failure.line.as_ref().map(|line| format!(": {line}")).unwrap_or_default();
                Some(format!("SSH to {name} works, but Shelbi's connection to it didn't start{why}."))
            }
            Err(plain) => ping(host, name, &tailnet_failure(&plain), again),
        },
    }
}

fn ping(host: &str, name: &str, failure: &Failure, again: bool) -> Option<String> {
    if !failure.is_worth_a_ping() || waits_for_sign_in(failure) {
        return None;
    }
    tailnet::ping(host, again)?.explain(name, failure)
}

/// Whether SSH got through and then waited for someone to sign in, as Tailscale
/// SSH does when its policy asks for a check ("To authenticate, visit: …").
pub fn waits_for_sign_in(failure: &Failure) -> bool {
    let says_so = |line: &String| line.to_ascii_lowercase().contains("authenticat");
    failure.approval.is_some() || failure.line.as_ref().is_some_and(says_so)
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;
    use shelbi_ssh::failure::classify_failure;
    use shelbi_state::test_support::{write_executable, write_tailnet_file};

    use super::*;
    use crate::machine::ExecOutput;
    use crate::test_lock::{isolated_home, IsolatedHome};

    const HOST: &str = "devbox.example";

    /// A plain `ssh` that gives one answer, and counts.
    struct Plain(Result<(i32, &'static str), &'static str>, AtomicUsize);

    impl Plain {
        fn says(answer: Result<(i32, &'static str), &'static str>) -> Plain {
            Plain(answer, AtomicUsize::new(0))
        }
        fn runs(&self) -> usize {
            self.1.load(Ordering::Relaxed)
        }
    }

    impl RemoteExec for Plain {
        fn label(&self) -> &str {
            HOST
        }
        fn run_script(&self, _: &str) -> io::Result<ExecOutput> {
            self.1.fetch_add(1, Ordering::Relaxed);
            match self.0 {
                Ok((code, stderr)) => Ok(ExecOutput { code: Some(code), stdout: String::new(), stderr: stderr.into() }),
                Err(e) => Err(io::Error::new(io::ErrorKind::TimedOut, e)),
            }
        }
        fn run_script_with_stdin(&self, script: &str, _: &[u8]) -> io::Result<ExecOutput> {
            self.run_script(script)
        }
    }

    const REFUSES: Result<(i32, &str), &str> =
        Ok((255, "ssh: connect to host devbox.example port 22: Connection refused"));

    /// A home whose `tailscale ping` gets a direct answer, and counts.
    fn home(devbox: serde_json::Value) -> IsolatedHome {
        let home = isolated_home();
        let dir = shelbi_state::shelbi_home().unwrap();
        let cli = dir.join("tailscale");
        std::fs::write(dir.join("config.yaml"), format!("tools:\n  tailscale: {}\n", cli.display())).unwrap();
        write_executable(
            &cli,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}/pings'\necho 'pong from devbox (100.64.0.3) via 192.0.2.3:41641 in 6ms'\n",
                dir.display()
            ),
        );
        write_tailnet_file(&dir, 1, HOST, devbox);
        home
    }

    fn online() -> serde_json::Value {
        json!({ "tailscale": "online", "ip": "100.64.0.3" })
    }

    fn pings() -> usize {
        let log = shelbi_state::shelbi_home().unwrap().join("pings");
        std::fs::read_to_string(log).map_or(0, |s| s.lines().count())
    }

    fn says(plain: &Plain, stderr: &str) -> Option<String> {
        explain_over(plain, HOST, "devbox", &tailnet_failure(&classify_failure(Some(255), stderr)), true)
    }

    // Unix only: the ping is a `#!/bin/sh` stand-in for `tailscale`.
    #[cfg(unix)]
    #[test]
    fn ssh_that_didnt_connect_is_pinged_without_trying_it_again() {
        let _home = home(online());
        let plain = Plain::says(REFUSES);
        assert_eq!(
            says(&plain, "ssh: connect to host devbox.example port 22: Connection refused").unwrap(),
            "Tailscale reaches devbox directly (6 ms), but nothing accepted SSH there. Check that its SSH server is running."
        );
        assert_eq!((plain.runs(), pings()), (0, 1));
    }

    /// Row 34: SSH works and Shelbi's connection doesn't.
    #[test]
    fn a_relay_failure_is_shelbis_and_is_never_pinged() {
        let _home = home(online());
        let plain = Plain::says(Ok((0, "")));
        assert_eq!(
            says(&plain, "").unwrap(),
            "SSH to devbox works, but Shelbi's connection to it didn't start."
        );
        assert_eq!(
            says(&plain, "mux_client_request_session: read from master failed: Broken pipe").unwrap(),
            "SSH to devbox works, but Shelbi's connection to it didn't start: \
             mux_client_request_session: read from master failed: Broken pipe."
        );
        assert_eq!((plain.runs(), pings()), (2, 0));
        // The far side's own exit code already says SSH worked.
        let far = classify_failure(Some(127), "shelbi: command not found");
        assert_eq!(explain(HOST, "devbox", &far, true), None);
        assert_eq!(pings(), 0);
    }

    // Unix only: the ping is a `#!/bin/sh` stand-in for `tailscale`.
    #[cfg(unix)]
    #[test]
    fn a_silent_failure_that_was_ssh_after_all_is_pinged() {
        let _home = home(online());
        let plain = Plain::says(REFUSES);
        assert!(says(&plain, "").unwrap().contains("nothing accepted SSH there"));
        let hangs = Plain::says(Err("command did not finish within 10s"));
        assert!(says(&hangs, "").unwrap().contains("but SSH got no answer"));
        assert_eq!(pings(), 2);
    }

    #[test]
    fn a_refused_sign_in_is_never_pinged() {
        let _home = home(online());
        let plain = Plain::says(Ok((255, "devbox: Permission denied (publickey).")));
        for stderr in ["devbox: Permission denied (publickey).", "Host key verification failed.", ""] {
            assert_eq!(says(&plain, stderr), None, "{stderr}");
        }
        let waits = Plain::says(Err(
            "command did not finish within 10s; stderr before kill: # To authenticate, visit: https://login.tailscale.com/a/1",
        ));
        assert_eq!((says(&waits, ""), pings()), (None, 0));
    }

    #[test]
    fn a_machine_that_isnt_online_is_never_pinged() {
        let refused = "ssh: connect to host devbox.example port 22: Connection refused";
        for known in [json!({ "tailscale": "offline" }), json!({ "tailscale": "unknown" })] {
            let _home = home(known);
            assert_eq!((says(&Plain::says(REFUSES), refused), pings()), (None, 0));
        }
        // And an offline one isn't tried either.
        let _home = home(json!({ "tailscale": "offline" }));
        let plain = Plain::says(REFUSES);
        assert_eq!((says(&plain, ""), plain.runs()), (None, 0));
    }

    /// Row 1: a plain `ssh` still settles whose failure it is.
    #[test]
    fn without_tailscale_only_ssh_is_asked() {
        let _home = isolated_home();
        let refused = "ssh: connect to host devbox.example port 22: Connection refused";
        assert_eq!(says(&Plain::says(REFUSES), refused), None);
        assert_eq!(says(&Plain::says(REFUSES), ""), None);
        assert!(says(&Plain::says(Ok((0, ""))), "").unwrap().starts_with("SSH to devbox works"));
    }
}
