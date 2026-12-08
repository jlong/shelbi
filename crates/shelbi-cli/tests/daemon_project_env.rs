//! A daemon started from inside another project's pane must not carry that
//! project's identity (`worker-env-stale-shelbi-project`).
//!
//! On 2026-12-08 a `shelbi daemon run --takeover` typed in a `spritemachine`
//! pane gave the hub `SHELBI_PROJECT=spritemachine`; every session it started
//! inherited it, so the `shelbi` project's workers filed their jobs under
//! `spritemachine` and never heard back. A real `shelbi daemon` runs here in an
//! isolated home with that leaked environment, and its login-shell capture (the
//! first child it starts, and the one that seeds every session's environment)
//! records what the daemon's own environment holds by then.

#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

/// Long enough for a loaded machine; a test only waits this long to fail.
const SETTLE: Duration = Duration::from_secs(60);

struct Home {
    path: PathBuf,
    hub: PathBuf,
    control: PathBuf,
    daemon: Option<Child>,
}

impl Home {
    fn new(tag: &str) -> Self {
        let pid = std::process::id();
        let path = PathBuf::from(format!("/tmp/shb-penv-{tag}-{pid}"));
        let _ = std::fs::remove_dir_all(&path);
        for dir in ["projects/p", "bin", "tmp"] {
            std::fs::create_dir_all(path.join(dir)).unwrap();
        }
        std::fs::write(
            path.join("projects/p.yaml"),
            "name: p\nrepo: /tmp/p\ndefault_branch: main\n\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/p\n\
             workspaces:\n  - { name: dev, machine: local, runner: claude }\n",
        )
        .unwrap();
        // Keep the daemon up (the idle monitor exits when no project is open).
        std::fs::write(path.join("projects/p/state.json"), br#"{"open":true}"#).unwrap();
        // The daemon captures `$SHELL -l -i -c env`; this shell records the
        // environment it was started with (the daemon's own) and reports it.
        // It adds nothing, so what it records is exactly what the daemon held.
        let record = path.join("login-env");
        shelbi_state::test_support::write_executable(
            path.join("bin/login-shell"),
            format!("#!/bin/sh\nenv > '{}'\nexec env\n", record.display()),
        );
        let hub = PathBuf::from(format!("/tmp/shb-penv-{tag}-{pid}-h.sock"));
        let control = PathBuf::from(format!("/tmp/shb-penv-{tag}-{pid}-c.sock"));
        let _ = std::fs::remove_file(&hub);
        let _ = std::fs::remove_file(&control);
        Self { path, hub, control, daemon: None }
    }

    /// `shelbi <args>` in this home. Nothing of the test's own pane leaks in;
    /// the leaked project identity is added by the caller on purpose.
    fn shelbi(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .env("SHELBI_HOME", &self.path)
            .env("SHELBI_HUB_SOCK", &self.hub)
            .env("SHELBI_CONTROL_SOCK", &self.control)
            .env("SHELL", self.path.join("bin/login-shell"))
            .env("TMPDIR", self.path.join("tmp"))
            .env("SHELBI_NO_RETIRE_UNITS", "1")
            .env("SHELBI_YES", "0")
            .env_remove("SHELBI_ROOT")
            .env_remove("SHELBI_HUB_ADDR")
            .stdin(Stdio::null());
        for key in shelbi_core::PROJECT_SCOPED_VARS {
            cmd.env_remove(key);
        }
        cmd
    }

    fn login_env(&self) -> String {
        std::fs::read_to_string(self.path.join("login-env")).unwrap_or_default()
    }

    fn stderr(&self) -> String {
        std::fs::read_to_string(self.path.join("daemon.stderr")).unwrap_or_default()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // Only the daemon this test started: its own child, then whatever this
        // home's pid record names.
        if let Some(mut d) = self.daemon.take() {
            let _ = d.kill();
            let _ = d.wait();
        }
        let _ = self.shelbi(&["daemon", "stop"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        let _ = std::fs::remove_dir_all(&self.path);
        let _ = std::fs::remove_file(&self.hub);
        let _ = std::fs::remove_file(&self.control);
    }
}

fn wait_until(deadline: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

fn var<'a>(env: &'a str, key: &str) -> Option<&'a str> {
    env.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
}

#[test]
fn a_daemon_started_in_another_projects_pane_drops_that_projects_identity() {
    let mut home = Home::new("leak");
    let stderr = std::fs::File::create(home.path.join("daemon.stderr")).unwrap();
    let child = home
        .shelbi(&["daemon", "run"])
        // What a `spritemachine` worker / orchestrator pane exports.
        .env("SHELBI_PROJECT", "spritemachine")
        .env("SHELBI_SESSION", "shelbi-spritemachine")
        .env("SHELBI_WORKSPACE", "charlie")
        .env("SHELBI_AGENT", "developer")
        .env("SHELBI_MANAGED_CONTEXT", "1")
        .env("TASK_ID", "sm-task")
        .env("PROJECT", "spritemachine")
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .expect("spawn shelbi daemon");
    home.daemon = Some(child);

    assert!(
        wait_until(SETTLE, || !home.login_env().is_empty() && home.hub.exists()),
        "the daemon never captured its login env or bound its socket\nstderr:\n{}",
        home.stderr()
    );

    let env = home.login_env();
    for key in shelbi_core::PROJECT_SCOPED_VARS {
        assert_eq!(var(&env, key), None, "the daemon kept the inherited {key}:\n{env}");
    }
    // Hub-wide variables are untouched.
    assert_eq!(var(&env, "SHELBI_HOME"), Some(home.path.to_str().unwrap()), "{env}");
    assert_eq!(var(&env, "SHELBI_HUB_SOCK"), Some(home.hub.to_str().unwrap()), "{env}");
    // And the daemon says what it dropped.
    let log = home.stderr();
    assert!(
        log.contains("dropped inherited project variables:") && log.contains("SHELBI_PROJECT"),
        "{log}"
    );
}

#[test]
fn a_daemon_started_clean_reports_nothing_dropped() {
    let mut home = Home::new("clean");
    let stderr = std::fs::File::create(home.path.join("daemon.stderr")).unwrap();
    let child = home
        .shelbi(&["daemon", "run"])
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .expect("spawn shelbi daemon");
    home.daemon = Some(child);

    assert!(
        wait_until(SETTLE, || !home.login_env().is_empty() && home.hub.exists()),
        "the daemon never came up\nstderr:\n{}",
        home.stderr()
    );
    assert!(!home.stderr().contains("dropped inherited project variables"), "{}", home.stderr());
}
