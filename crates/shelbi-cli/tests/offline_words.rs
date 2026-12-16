//! What `workspace list`, `status` and `machine status` say about a machine
//! that can't be reached: with no `tailnet.json`, with an old one, and with one
//! that says the machine is offline or online. Golden output, from the real
//! binary in a home of its own, with a stub `ssh` that always fails and counts
//! its runs. No daemon runs, and no test runs the real `tailscale`.

#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::json;
use shelbi_state::test_support::{tailscale_offline, write_executable, write_tailnet_file};

const STUB_SSH: &str = "#!/bin/sh\n\
    echo run >> \"$STUB_SSH_LOG\"\n\
    echo 'ssh: connect to host devbox.example port 22: Connection refused' >&2\n\
    exit 255\n";

struct Sandbox {
    root: tempfile::TempDir,
}

impl Sandbox {
    /// Three idle workspaces, `alpha` here and two on `devbox`, plus `busy` on
    /// `devbox` with `fix-login` in progress.
    fn new() -> Sandbox {
        let sandbox = Sandbox { root: tempfile::Builder::new().prefix("ow-").tempdir().unwrap() };
        let work_dir = sandbox.path("repo");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(sandbox.path("bin")).unwrap();
        write_executable(sandbox.path("bin/ssh"), STUB_SSH);
        let projects = shelbi_state::projects_dir_in(&sandbox.home());
        std::fs::create_dir_all(&projects).unwrap();
        let work_dir = work_dir.display();
        let yaml = format!(
            "name: demo\nrepo: {work_dir}\ndefault_branch: main\n\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - {{ name: hub, kind: local, work_dir: {work_dir} }}\n\
             \x20 - {{ name: devbox, kind: ssh, host: devbox.example, work_dir: /srv/demo }}\n\
             workspaces:\n  - {{ name: alpha, machine: hub }}\n  - {{ name: busy, machine: devbox }}\n\
             \x20 - {{ name: delta, machine: devbox }}\n  - {{ name: echo, machine: devbox }}\n",
        );
        std::fs::write(projects.join("demo.yaml"), yaml).unwrap();
        let issue = "---\nid: fix-login\ntitle: Fix login\ncolumn: in-progress\npriority: 0\nassigned_to: busy\n\
                     created_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n---\n\nFix it.\n";
        let issues = projects.join("demo").join("tasks");
        std::fs::create_dir_all(&issues).unwrap();
        std::fs::write(issues.join("fix-login.md"), issue).unwrap();
        sandbox
    }

    fn path(&self, rest: &str) -> PathBuf {
        self.root.path().join(rest)
    }

    fn home(&self) -> PathBuf {
        self.path("sh")
    }

    fn tailscale_says(&self, age_secs: i64, known: serde_json::Value) {
        write_tailnet_file(&self.home(), age_secs, "devbox.example", known);
    }

    fn run(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_shelbi"))
            .args(args)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.path("bin").display()))
            .env("HOME", self.root.path())
            .env("USER", "tester")
            .env("SHELL", "/bin/sh")
            .env("SHELBI_HOME", self.home())
            .env("SHELBI_HUB_SOCK", self.home().join("hub.sock"))
            .env("SHELBI_CONTROL_SOCK", self.home().join("control.sock"))
            .env("SHELBI_ASKPASS", "never")
            .env("STUB_SSH_LOG", self.path("ssh.log"))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    }

    /// The STATE cells of `workspace list`, by workspace, in order.
    fn states(&self) -> [String; 4] {
        let out = self.run(&["--project", "demo", "workspace", "list"]);
        ["alpha", "busy", "delta", "echo"].map(|name| {
            let row = out.lines().find(|l| l.starts_with(name)).unwrap_or_else(|| panic!("no {name}:\n{out}"));
            // STATE is last, after the runner's integration mode.
            row.split_once("conventional ").unwrap_or_else(|| panic!("{row}")).1.trim().to_string()
        })
    }

    fn counts(&self) -> String {
        let out = self.run(&["--project", "demo", "status"]);
        out.lines().find(|l| l.starts_with("workspaces: ")).unwrap_or_else(|| panic!("{out}")).to_string()
    }

    /// `machine status`'s REACHABLE cell for devbox.
    fn reachable(&self) -> String {
        let out = self.run(&["--project", "demo", "machine", "status"]);
        let row = out.lines().find(|l| l.starts_with("devbox")).unwrap_or_else(|| panic!("{out}"));
        row.split("  ").map(str::trim).filter(|c| !c.is_empty()).nth(1).unwrap().to_string()
    }

    /// How many times `ssh` ran since the last call.
    fn ssh_runs(&self) -> usize {
        let log = std::fs::read_to_string(self.path("ssh.log")).unwrap_or_default();
        let _ = std::fs::remove_file(self.path("ssh.log"));
        log.lines().count()
    }
}

const TODAY: &str = "unreachable (relay to `devbox.example`: Connection refused)";

#[test]
fn no_tailscale_changes_nothing() {
    let sandbox = Sandbox::new();
    let today = |case: &str| {
        assert_eq!(sandbox.states(), ["idle", "in_progress: fix-login", TODAY, TODAY], "{case}");
        assert_eq!(sandbox.counts(), "workspaces: 3 idle, 1 busy", "{case}");
        assert_eq!(sandbox.reachable(), "unreachable", "{case}");
        assert!(sandbox.ssh_runs() > 0, "{case}: the machine is really tried");
    };
    today("no file");
    assert!(!sandbox.home().join("tailnet.json").exists(), "and none is made");
    sandbox.tailscale_says(7200, tailscale_offline(10));
    today("an old file");
    sandbox.tailscale_says(1, json!({ "tailscale": "unknown" }));
    today("Tailscale doesn't know");
    sandbox.tailscale_says(1, tailscale_offline(10));
    std::fs::write(sandbox.home().join("config.yaml"), "tailscale:\n  enabled: false\n").unwrap();
    today("turned off");
}

#[test]
fn an_offline_machine_is_called_offline_without_trying_it() {
    let sandbox = Sandbox::new();
    let check = |idle: &str, busy: &str, counts: &str, reachable: &str| {
        assert_eq!(sandbox.states(), ["idle", busy, idle, idle]);
        assert_eq!(sandbox.counts(), counts);
        assert_eq!(sandbox.reachable(), reachable);
        assert_eq!(sandbox.ssh_runs(), 0);
    };
    sandbox.tailscale_says(1, tailscale_offline(125));
    check(
        "offline (devbox last seen 2h ago)",
        "in_progress: fix-login (devbox offline, last seen 2h ago)",
        "workspaces: 1 idle, 1 busy, 2 offline (devbox, last seen 2h ago)",
        "offline (2h ago)",
    );
    sandbox.tailscale_says(1, json!({ "tailscale": "offline" }));
    check(
        "offline (devbox)",
        "in_progress: fix-login (devbox offline)",
        "workspaces: 1 idle, 1 busy, 2 offline (devbox)",
        "offline",
    );
    sandbox.tailscale_says(1, json!({ "tailscale": "offline", "expired": true }));
    check(
        "offline (devbox: its Tailscale key has expired)",
        "in_progress: fix-login (devbox offline, its Tailscale key has expired)",
        "workspaces: 1 idle, 1 busy, 2 offline (devbox, its Tailscale key has expired)",
        "offline (Tailscale key expired)",
    );
}

#[test]
fn an_online_machine_that_fails_says_both() {
    let sandbox = Sandbox::new();
    sandbox.tailscale_says(1, json!({ "tailscale": "online" }));
    let down = "unreachable (devbox is online; relay: Connection refused)";
    assert_eq!(sandbox.states(), ["idle", "in_progress: fix-login", down, down]);
    assert_eq!(sandbox.counts(), "workspaces: 3 idle, 1 busy");
    assert_eq!(sandbox.reachable(), "unreachable");
    assert!(sandbox.ssh_runs() > 0);
}

/// What a recent ping found: below the table, once
/// for the machine, and a listing never pings.
#[test]
fn a_recent_ping_is_added_below_the_list() {
    let sandbox = Sandbox::new();
    let list = || sandbox.run(&["--project", "demo", "workspace", "list"]);
    let online = json!({ "tailscale": "online", "ip": "100.64.0.3" });
    sandbox.tailscale_says(1, online.clone());
    let before = list();
    assert!(!before.contains("Tailscale"), "{before}");
    let pinged = |mins: i64| {
        sandbox.tailscale_says(1, online.clone());
        let path = sandbox.home().join("tailnet.json");
        let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let at = chrono::Utc::now() - chrono::TimeDelta::minutes(mins);
        file["pings"] = json!({ "nTest": { "at": at, "answer": { "via": "direct", "ms": 6 } } });
        std::fs::write(&path, file.to_string()).unwrap();
        list()
    };
    let line = "\nTailscale reaches devbox directly (6 ms), but nothing accepted SSH there. \
                Check that its SSH server is running.\n";
    let after = pinged(1);
    assert_eq!(after, format!("{before}{line}"), "the table is the same");
    assert_eq!(pinged(6), before, "an old one says nothing");
}

/// What the user asks for runs for real, and its error is today's, after the
/// line that says the machine is offline.
#[test]
fn a_connection_the_user_asked_for_says_offline_before_its_error() {
    let sandbox = Sandbox::new();
    let said = |args: &[&str], name: &str| {
        let out = sandbox.run(&[&["--project", "demo"], args].concat());
        assert!(sandbox.ssh_runs() > 0, "{args:?} really tries it");
        out.replace(&format!("{name} is offline · last seen 2h ago. "), "<offline> ")
    };
    for (args, name) in [
        (&["machine", "check", "devbox"][..], "devbox"),
        (&["machine", "setup", "devbox"], "devbox"),
        (&["remote", "connect", "jlong@devbox.example"], "devbox.example"),
    ] {
        let _ = std::fs::remove_file(sandbox.home().join("tailnet.json"));
        let today = said(args, name);
        assert!(today.contains("Connection refused") && !today.contains("offline"), "{today}");
        let host = if args[0] == "remote" { args[2] } else { "devbox.example" };
        write_tailnet_file(&sandbox.home(), 1, host, tailscale_offline(125));
        let offline = said(args, name);
        assert_eq!(offline.replace("<offline> ", ""), today, "nothing else changes");
        assert_eq!(offline.matches("<offline> ").count(), 1, "{offline}");
    }
}
