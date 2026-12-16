//! The live [`HostInstaller`]: Install Shelbi and Update Shelbi for the Connect
//! dialog and the desktop's machine screen (`shelbi_app::launch::setup`).
//!
//! It is the installer the machine forms and `shelbi machine setup` use
//! ([`machine::setup_watched`]), with two differences:
//!
//! - It runs over the connection the connect steps signed in
//!   (`shelbi_app::launch::ssh`), which may ask for a password in a dialog and
//!   carries no forward of this computer's hub.
//! - It wants exactly this build's version ([`Match::Exact`]), which the
//!   desktop's full window needs.
//!
//! After an update it asks the machine's new binary to finish the job
//! (`shelbi __finish-update`): restart the daemon that still runs the old
//! version, but only when nothing is in progress on that machine, from any
//! project or hub ([`DaemonRefresh`]).

use std::io;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use shelbi_app::launch::setup::{DaemonRefresh, HostInstaller, Installed, SetupFailure, SetupKind, SetupStep};
use shelbi_app::launch::ssh::{OpenSsh, SshTransport};

use crate::machine::{self as m, ExecOutput, HubFetch, Match, RemoteExec, SetupAction, SetupError, SetupProgress, Version};

/// One step that only runs a script (the machine downloads the release in it).
const STEP_DEADLINE: Duration = Duration::from_secs(120);
/// A step that sends the binary from here, over what may be a slow link.
const COPY_DEADLINE: Duration = Duration::from_secs(30 * 60);
/// A look at the machine's daemon.
const CHECK_DEADLINE: Duration = Duration::from_secs(25);

/// The live installer, over the user's own `ssh`.
pub fn installer() -> Arc<dyn HostInstaller> {
    Arc::new(Installer {
        ssh: Arc::new(OpenSsh),
        fetch: Arc::new(m::CurlHubFetch),
        hub: m::hub_version(),
    })
}

/// [`HostInstaller`] over `ssh`, for a hub at version `hub`.
pub struct Installer {
    pub ssh: Arc<dyn SshTransport>,
    pub fetch: Arc<dyn HubFetch + Send + Sync>,
    pub hub: Version,
}

/// [`RemoteExec`] over a remote session's connection.
struct SessionExec<'a> {
    ssh: &'a dyn SshTransport,
    host: &'a str,
    cancel: &'a AtomicBool,
}

impl SessionExec<'_> {
    fn run(&self, script: &str, stdin: Option<&[u8]>, deadline: Duration) -> io::Result<ExecOutput> {
        let out = self.ssh.run_fed(self.host, script, stdin, deadline, self.cancel)?;
        Ok(ExecOutput { code: out.code, stdout: out.stdout, stderr: out.stderr })
    }
}

impl RemoteExec for SessionExec<'_> {
    fn label(&self) -> &str {
        self.host
    }

    fn run_script(&self, script: &str) -> io::Result<ExecOutput> {
        self.run(script, None, STEP_DEADLINE)
    }

    fn run_script_with_stdin(&self, script: &str, stdin: &[u8]) -> io::Result<ExecOutput> {
        self.run(script, Some(stdin), COPY_DEADLINE)
    }
}

impl HostInstaller for Installer {
    fn install(
        &self,
        host: &str,
        kind: &SetupKind,
        cancel: &AtomicBool,
        step: &dyn Fn(SetupStep),
    ) -> Result<Installed, SetupFailure> {
        let exec = SessionExec { ssh: &*self.ssh, host, cancel };
        let progress = |p| match p {
            SetupProgress::Probed(platform) => {
                step(SetupStep::Connected);
                if let Ok(platform) = platform {
                    step(SetupStep::Platform(format!("{} {}", platform.os, platform.arch)));
                }
            }
            SetupProgress::Installing => step(SetupStep::Installing(self.hub.to_string())),
        };
        let action = m::setup_watched(&exec, &*self.fetch, &self.hub, Match::Exact, &progress)
            .map_err(|e| SetupFailure { message: failure_message(&e, host) })?;
        let version = match action {
            SetupAction::AlreadyCompatible { version, .. } | SetupAction::Installed { version, .. } => {
                version.to_string()
            }
        };
        step(SetupStep::Installed(version.clone()));
        let daemon = match kind {
            // There was no Shelbi, so no daemon of an older one.
            SetupKind::Install => Ok(DaemonRefresh::Current),
            SetupKind::Update { .. } => self.restart(host),
        };
        Ok(Installed { version, daemon })
    }

    fn check_restart(&self, host: &str) -> Result<DaemonRefresh, String> {
        let exec = SessionExec { ssh: &*self.ssh, host, cancel: &AtomicBool::new(false) };
        finish_update(host, &|script| exec.run(script, None, CHECK_DEADLINE), true)
    }

    fn restart(&self, host: &str) -> Result<DaemonRefresh, String> {
        let exec = SessionExec { ssh: &*self.ssh, host, cancel: &AtomicBool::new(false) };
        finish_update(host, &|script| exec.run(script, None, restart_deadline()), false)
    }
}

/// Longer than the far daemon may take to finish its jobs and start again.
pub(crate) fn restart_deadline() -> Duration {
    shelbi_state::DAEMON_JOB_DRAIN + Duration::from_secs(60)
}

/// [`SetupError::failure_message`] for `host` as someone reads it: without the user.
fn failure_message(error: &SetupError, host: &str) -> String {
    error.failure_message(host, shelbi_app::remote_window::bare_host(host))
}

/// The script that asks the managed copy to finish an update.
pub(crate) fn finish_script(check: bool) -> String {
    format!("\"$HOME/.shelbi/bin/shelbi\" __finish-update{}", if check { " --check" } else { "" })
}

/// Ask `host`'s managed copy to restart its daemon if it's idle (`check`: only
/// to look). The far side decides, so what it saw is what it acts on.
pub(crate) fn finish_update(
    host: &str,
    run: &dyn Fn(&str) -> io::Result<ExecOutput>,
    check: bool,
) -> Result<DaemonRefresh, String> {
    let host = shelbi_app::remote_window::bare_host(host);
    let failed = |why: &str| {
        let why = why.trim().trim_end_matches('.');
        let why = if why.is_empty() { String::new() } else { format!(" ({why})") };
        format!("Shelbi couldn’t restart on {host}{why}. Try again.")
    };
    let out = run(&finish_script(check)).map_err(|e| failed(&e.to_string()))?;
    let answer = out.stdout.lines().rev().find_map(|l| serde_json::from_str(l.trim()).ok());
    match answer {
        Some(answer) if out.success() => Ok(answer),
        _ => Err(failed(out.stderr.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or(""))),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use shelbi_app::launch::ssh::SshOutput;

    use super::*;
    use crate::machine_readiness::fake::{installed, Fetch, Remote};

    /// A host that answers each step in order, and keeps the scripts.
    #[derive(Default)]
    struct Host {
        answers: Mutex<VecDeque<io::Result<SshOutput>>>,
        scripts: Mutex<Vec<String>>,
    }

    impl Host {
        fn new(answers: Vec<io::Result<SshOutput>>) -> Arc<Host> {
            Arc::new(Host { answers: Mutex::new(answers.into()), ..Host::default() })
        }

        fn scripts(&self) -> Vec<String> {
            self.scripts.lock().unwrap().clone()
        }
    }

    impl SshTransport for Host {
        fn run(&self, _: &str, _: &str, _: Duration) -> io::Result<SshOutput> {
            unreachable!("setup steps can be cancelled")
        }

        fn run_fed(
            &self,
            host: &str,
            script: &str,
            _: Option<&[u8]>,
            _: Duration,
            _: &AtomicBool,
        ) -> io::Result<SshOutput> {
            assert_eq!(host, "jlong@devbox", "the host as it was typed");
            self.scripts.lock().unwrap().push(script.to_string());
            self.answers.lock().unwrap().pop_front().expect("another step")
        }
    }

    fn said(code: i32, stdout: &str, stderr: &str) -> io::Result<SshOutput> {
        Ok(SshOutput { code: Some(code), stdout: stdout.into(), stderr: stderr.into(), asked: false })
    }

    fn probed(remote: Remote) -> io::Result<SshOutput> {
        said(0, &remote.stdout(), "")
    }

    fn hub() -> Version {
        Version { major: 0, minor: 17, patch: 2 }
    }

    const INSTALL: SetupKind = SetupKind::Install;

    fn update() -> SetupKind {
        SetupKind::Update { from: "0.17.0".into() }
    }

    fn run(host: &Arc<Host>, kind: &SetupKind) -> (Result<Installed, SetupFailure>, Vec<SetupStep>) {
        let installer = Installer { ssh: host.clone(), fetch: Arc::new(Fetch::none()), hub: hub() };
        let steps = Mutex::new(Vec::new());
        let result =
            installer.install("jlong@devbox", kind, &AtomicBool::new(false), &|s| steps.lock().unwrap().push(s));
        (result, steps.into_inner().unwrap())
    }

    /// A host whose login PATH and managed copy report these versions.
    fn with<'a>(path: Option<&'a str>, managed: Option<&'a str>) -> Remote<'a> {
        Remote {
            path_bin: path.map(|v| ("/usr/local/bin/shelbi", v)),
            home_bin: managed.map(|v| ("/home/jlong/.shelbi/bin/shelbi", v)),
            ..Remote::default()
        }
    }

    #[test]
    fn a_host_without_shelbi_gets_it_and_nothing_is_restarted() {
        let host = Host::new(vec![probed(with(None, None)), said(0, &installed("0.17.2"), "")]);
        let (result, steps) = run(&host, &INSTALL);
        assert_eq!(result.unwrap(), Installed { version: "0.17.2".into(), daemon: Ok(DaemonRefresh::Current) });
        assert_eq!(
            steps,
            [
                SetupStep::Connected,
                SetupStep::Platform("Linux x86_64".into()),
                SetupStep::Installing("0.17.2".into()),
                SetupStep::Installed("0.17.2".into()),
            ]
        );
        assert_eq!(host.scripts().len(), 2);
    }

    /// A patch apart is enough for the hub's workers, not for the full window.
    #[test]
    fn an_update_goes_to_the_exact_version_then_asks_the_machine_to_restart() {
        let host = Host::new(vec![
            probed(with(None, Some("shelbi 0.17.0"))),
            said(0, &installed("0.17.2"), ""),
            said(0, "motd\n{\"daemon\":\"stale\",\"running\":[\"fix-login (delta)\"]}\n", ""),
        ]);
        let (result, _) = run(&host, &update());
        assert_eq!(result.unwrap().daemon, Ok(DaemonRefresh::Stale { running: vec!["fix-login (delta)".into()] }));
        let last = host.scripts().pop().unwrap();
        assert!(last.ends_with("__finish-update") && last.contains("$HOME/.shelbi/bin/shelbi"), "{last}");
    }

    #[test]
    fn a_restart_that_fails_is_not_a_failed_update() {
        let host = Host::new(vec![
            probed(with(None, Some("shelbi 0.17.0"))),
            said(0, &installed("0.17.2"), ""),
            said(1, "", "Error: not restarting the hub daemon: its pid file is gone\n"),
        ]);
        let (result, _) = run(&host, &update());
        let error = result.unwrap().daemon.unwrap_err();
        assert!(error.starts_with("Shelbi couldn’t restart on devbox (Error: not restarting"), "{error}");
    }

    #[test]
    fn someone_elses_shelbi_and_a_newer_one_are_left_alone() {
        let theirs = Host::new(vec![probed(with(Some("shelbi 0.17.0"), None))]);
        let message = run(&theirs, &update()).0.unwrap_err().message;
        assert!(message.contains("/usr/local/bin/shelbi") && message.contains("Nothing on devbox was changed"), "{message}");
        let newer = Host::new(vec![probed(with(None, Some("shelbi 0.17.3")))]);
        let message = run(&newer, &update()).0.unwrap_err().message;
        assert!(message.contains("0.17.3") && message.contains("0.17.2"), "{message}");
        assert_eq!((theirs.scripts().len(), newer.scripts().len()), (1, 1), "only looked");
        // Someone else got there first: nothing to install.
        let same = Host::new(vec![probed(with(None, Some("shelbi 0.17.2")))]);
        assert_eq!(run(&same, &INSTALL).0.unwrap().version, "0.17.2");
    }

    #[test]
    fn a_connection_that_drops_mid_install_says_its_safe_to_repeat() {
        let host = Host::new(vec![probed(with(None, None)), said(255, "", "Connection to devbox closed by remote host.")]);
        let (result, steps) = run(&host, &INSTALL);
        let message = result.unwrap_err().message;
        assert!(message.contains("The connection dropped") && message.contains("safe to repeat"), "{message}");
        assert!(matches!(steps.last(), Some(SetupStep::Installing(_))));
    }

    #[test]
    fn a_look_only_looks() {
        let host = Host::new(vec![said(0, "{\"daemon\":\"stale\",\"running\":[]}", "")]);
        let installer = Installer { ssh: host.clone(), fetch: Arc::new(Fetch::none()), hub: hub() };
        assert_eq!(installer.check_restart("jlong@devbox"), Ok(DaemonRefresh::Stale { running: vec![] }));
        assert!(host.scripts()[0].ends_with("__finish-update --check"));
    }
}
