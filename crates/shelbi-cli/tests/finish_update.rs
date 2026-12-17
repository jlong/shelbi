//! `shelbi __finish-update`, what Update Shelbi runs on the updated machine: an
//! older daemon is restarted only while nothing is in progress there, whichever
//! project or hub started it (John's rule for `tn-setup-ui`, q-001).
//!
//! The older daemon is a stand-in on this test's own `hub.sock`: it answers the
//! version handshake and has no pid file, so a restart that was really tried is
//! refused and says so. Nothing here reaches a real daemon.
//!
//! Unix only: the stand-in daemon is a `std` Unix socket under `/tmp`.
#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

struct Home {
    path: PathBuf,
}

impl Home {
    fn new(tag: &str) -> Home {
        // Short: macOS caps Unix socket paths at about 104 bytes.
        let path = PathBuf::from(format!("/tmp/shb-fu-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Home { path }
    }

    fn shelbi(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(args)
            .env("SHELBI_HOME", &self.path)
            .env_remove("SHELBI_ROOT")
            .env_remove("SHELBI_HUB_SOCK")
            .env_remove("SHELBI_CONTROL_SOCK")
            .env("SHELBI_NO_RETIRE_UNITS", "1")
            .output()
            .unwrap()
    }

    /// Serve the version handshake as a daemon of `version`.
    fn daemon(&self, version: &'static str) {
        let listener = UnixListener::bind(self.path.join("hub.sock")).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let _ = stream.read(&mut [0; 16]);
                let _ = writeln!(stream, r#"{{"hello":"shelbi-daemon","version":"{version}","protocol":1}}"#);
            }
        });
    }

    fn finish(&self, args: &[&str]) -> serde_json::Value {
        let out = self.shelbi(&[&["__finish-update"], args].concat());
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// A live session named `name`, serving `issue`.
    fn session(&self, name: &str, issue: Option<&str>) {
        let mut args = vec!["session", "new", "--name", name];
        args.extend(issue.iter().flat_map(|i| ["--task", i]));
        args.extend(["--", "sleep", "60"]);
        let out = self.shelbi(&args);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let ls = self.shelbi(&["session", "ls"]);
            if String::from_utf8_lossy(&ls.stdout).lines().any(|l| l.starts_with(name) && l.contains(" live ")) {
                return;
            }
            assert!(Instant::now() < deadline, "{name} never came up");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // Only sessions under this home, by the names this test gave them.
        for name in ["api/ws/delta", "web/ws/echo/shell"] {
            let _ = self.shelbi(&["session", "kill", name]);
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn nothing_to_do_without_a_daemon_or_with_a_current_one() {
    let home = Home::new("cur");
    assert_eq!(home.finish(&[]), serde_json::json!({"daemon": "current"}));
    home.daemon(env!("CARGO_PKG_VERSION"));
    assert_eq!(home.finish(&[]), serde_json::json!({"daemon": "current"}));
}

#[test]
fn a_machine_with_work_in_progress_is_never_restarted() {
    let home = Home::new("busy");
    home.daemon("0.0.1");
    // Started by some other hub: no project here knows it.
    home.session("api/ws/delta", Some("fix-login"));
    let busy = serde_json::json!({"daemon": "stale", "running": ["fix-login (delta)"]});
    assert_eq!(home.finish(&["--check"]), busy);
    assert_eq!(home.finish(&[]), busy, "left alone");
}

#[test]
fn an_idle_machine_is_restarted_but_not_by_a_look() {
    let home = Home::new("idle");
    home.daemon("0.0.1");
    home.session("web/ws/echo/shell", None);
    assert_eq!(home.finish(&["--check"]), serde_json::json!({"daemon": "stale", "running": []}));
    let out = home.shelbi(&["__finish-update"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && said.contains("not restarting the hub daemon"), "it tried: {said}");
}
