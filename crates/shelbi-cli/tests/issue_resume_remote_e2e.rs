//! A worker on another machine reports through the hub daemon's forward however
//! it was started, so it still reports after the SSH connection drops and comes
//! back (`resume-keeps-reporting`). Over the two machines of [`two_machines`].

#![cfg(unix)]

mod two_machines;

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use two_machines::{exists, ok, wait_for, Machines};

/// Both machines ready for a dispatch, whose agent is a script that writes down
/// where it was told to report.
fn dispatchable(m: &Machines) {
    let told = told(m);
    let agent = format!(
        "#!/bin/sh\nprintf %s \"$SHELBI_HUB_ADDR\" > '{told}.tmp'\nmv '{told}.tmp' '{told}'\nexec sleep 600\n",
        told = told.display()
    );
    m.dispatchable("agent", &agent, "workspaces:\n  - { name: charlie, machine: box }\n");
}

fn told(m: &Machines) -> PathBuf {
    m.root.join("told")
}

/// Run `shelbi -p demo issue <args>` on the hub, in a process with a landing
/// name of its own on the worker's machine, as every process has one. The
/// socket the worker it launched was told to report to.
fn launch(m: &Machines, args: &[&str]) -> PathBuf {
    let _ = std::fs::remove_file(told(m));
    let out = m
        .on_hub(&["-p", "demo", "issue"])
        .args(args)
        .env("SHELBI_REMOTE_HUB_SOCK", m.root.join("far/command.sock"))
        .output()
        .unwrap();
    ok(&out);
    wait_for("the worker", || exists(&told(m)));
    let addr = std::fs::read_to_string(told(m)).unwrap();
    PathBuf::from(addr.strip_prefix("unix:").unwrap_or_else(|| panic!("a Unix address: {addr:?}")))
}

/// One report, as a worker sends it. `None` when nobody took it.
fn report(to: &Path, note: &str) -> Option<()> {
    let mut hub = UnixStream::connect(to).ok()?;
    hub.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let line = serde_json::json!({"verb": "event", "project": "demo", "line": format!("workspace=charlie note={note}")});
    writeln!(hub, "{line}").ok()?;
    let mut said = [0; 2];
    hub.read_exact(&mut said).ok()?;
    (&said == b"ok").then_some(())
}

/// The SSH connection drops, and every forward goes with it. Only a process
/// still running can ask for its own again.
fn drop_connection(m: &Machines) {
    for end in [m.landing.clone(), m.root.join("far/command.sock")] {
        let _ = std::fs::remove_file(end);
    }
}

#[test]
fn a_resumed_remote_worker_reports_after_the_connection_drops() {
    let mut m = Machines::new("resume", false);
    dispatchable(&m);
    m.start_daemon("l1.sock");
    ok(&m.on_hub(&["-p", "demo", "issue", "add", "Try it", "--id", "t1", "--status", "todo"]).output().unwrap());

    for (started, args) in [
        ("dispatched", &["start", "t1", "--workspace", "charlie"][..]),
        ("resumed", &["resume", "t1"][..]),
    ] {
        let hub = launch(&m, args);
        wait_for(&format!("a report from the {started} worker"), || report(&hub, started));
        drop_connection(&m);
        let after = format!("{started}-after");
        wait_for(&format!("a report from the {started} worker after the drop"), || report(&hub, &after));
        assert!(m.events().contains(&format!("note={after}")), "{}", m.events());
        assert_eq!(hub, m.landing, "the {started} worker reports through the daemon's forward");
    }
}

/// The hub's user has a shell the worker's machine doesn't, such as a Homebrew
/// fish: [`Machines`]'s `login-shell` is one. The worker starts all the same,
/// under the shell its own machine has (`remote-worker-shell`).
#[test]
fn a_remote_worker_starts_without_the_hubs_shell() {
    let mut m = Machines::new("shell", false);
    dispatchable(&m);
    m.start_daemon("l1.sock");
    ok(&m.on_hub(&["-p", "demo", "issue", "add", "Try it", "--id", "t1", "--status", "todo"]).output().unwrap());

    launch(&m, &["start", "t1", "--workspace", "charlie"]);
    launch(&m, &["resume", "t1"]);
}
