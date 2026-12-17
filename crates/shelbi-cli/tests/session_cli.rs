//! End-to-end tests of the `shelbi session` debug subcommands against **real**
//! detached session processes.
//!
//! Each case drives the actual `shelbi` binary (`CARGO_BIN_EXE_shelbi`) as a
//! subprocess with an isolated `SHELBI_HOME`, so `new` spawns a genuine
//! `shelbi __session` owning a PTY and a `/bin/sh` + `cat` child, and `ls`,
//! `snapshot`, `send`, and `kill` drive it over its Unix socket — the same path
//! a user takes. `SHELBI_HOME` is passed per-subprocess (never set on the test
//! process), so these need no serial lock and never touch the real `~/.shelbi`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn shelbi(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shelbi"))
        .args(args)
        .env("SHELBI_HOME", home)
        .env_remove("SHELBI_ROOT")
        .env_remove("SHELBI_PROJECT")
        .env_remove("TASK_ID")
        .output()
        .expect("run shelbi")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Poll `f` until it returns `Some`, or the deadline passes.
fn wait_for<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Best-effort cleanup: kill the session even if an assertion panics, before
/// the temp home is removed.
struct KillGuard {
    home: PathBuf,
    id: String,
}

impl Drop for KillGuard {
    fn drop(&mut self) {
        let _ = shelbi(&self.home, &["session", "kill", &self.id]);
    }
}

#[test]
fn session_subcommands_drive_a_real_session_end_to_end() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();

    // new: spawn a detached session running a shell that prints a marker then
    // execs `cat` (a PTY echoes typed input, so `send` is observable).
    let sh = shelbi_core::platform::posix_shell();
    let new = shelbi(
        home.path(),
        &[
            "session",
            "new",
            "--name",
            "demo/ws/alpha",
            "--cwd",
            cwd.path().to_str().unwrap(),
            "--cols",
            "80",
            "--rows",
            "24",
            "--task",
            "t-7",
            "--",
            sh.to_str().unwrap(),
            "-c",
            "printf 'READYMARK\\n'; exec cat",
        ],
    );
    assert!(new.status.success(), "session new failed: {}", String::from_utf8_lossy(&new.stderr));
    let out = stdout(&new);
    // "started session <id> (demo/ws/alpha)"
    let id = out
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(2))
        .expect("new should print the session id")
        .to_string();
    assert!(!id.is_empty());
    let _guard = KillGuard {
        home: home.path().to_path_buf(),
        id: id.clone(),
    };

    // ls: the session shows up live and fully serving — size is queried over
    // the socket, so waiting for "80x24" also confirms it is accepting
    // connections (the lifetime lock is taken a touch before the listener).
    let listed = wait_for(Duration::from_secs(10), || {
        let out = stdout(&shelbi(home.path(), &["session", "ls"]));
        if out.contains("demo/ws/alpha") && out.contains("live") && out.contains("80x24") {
            Some(out)
        } else {
            None
        }
    })
    .expect("ls should list the live session with its size");
    assert!(listed.contains("t-7"), "ls should show the task:\n{listed}");
    assert!(listed.contains(&id), "ls should show the short id:\n{listed}");

    // snapshot: the child's startup marker is on screen.
    let snap = wait_for(Duration::from_secs(10), || {
        let out = stdout(&shelbi(home.path(), &["session", "snapshot", &id]));
        out.contains("READYMARK").then_some(out)
    })
    .expect("snapshot should show the child's marker");
    assert!(snap.contains("READYMARK"));

    // send: deliver text with a trailing Enter; the PTY echoes it and `cat`
    // prints it, so a later snapshot contains it.
    let sent = shelbi(home.path(), &["session", "send", &id, "hello-there", "--enter"]);
    assert!(sent.status.success(), "session send failed: {}", String::from_utf8_lossy(&sent.stderr));
    let after = wait_for(Duration::from_secs(10), || {
        let out = stdout(&shelbi(home.path(), &["session", "snapshot", &id]));
        out.contains("hello-there").then_some(out)
    })
    .expect("snapshot should show the sent text");
    assert!(after.contains("hello-there"));

    // kill: the session dies; `ls` reports it dead (list does not reap).
    let killed = shelbi(home.path(), &["session", "kill", &id]);
    assert!(killed.status.success(), "session kill failed: {}", String::from_utf8_lossy(&killed.stderr));
    let dead = wait_for(Duration::from_secs(10), || {
        let out = stdout(&shelbi(home.path(), &["session", "ls"]));
        // The session line is no longer "live"; it reads "dead" (optionally
        // with an exit code/signal).
        (out.contains(&id) && out.contains("dead")).then_some(out)
    });
    assert!(dead.is_some(), "ls should report the killed session as dead");
}

#[test]
fn ls_on_an_empty_home_reports_no_sessions() {
    let home = tempfile::tempdir().unwrap();
    let out = shelbi(home.path(), &["session", "ls"]);
    assert!(out.status.success());
    assert!(stdout(&out).contains("no sessions"));
}

#[test]
fn selector_with_no_match_errors() {
    let home = tempfile::tempdir().unwrap();
    let out = shelbi(home.path(), &["session", "snapshot", "does-not-exist"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no session") || err.contains("no sessions"), "stderr was: {err}");
}

/// `shelbi session key` presses each named key as the raw bytes a terminal
/// sends for it. The child puts its PTY in raw mode (so `\r` and `C-c` reach it
/// unchanged) and writes every byte it reads, as hex, to a file. Runs under its
/// own `SHELBI_ROOT` with the hub's sockets unset, so it can never reach the
/// live hub or its sessions.
#[test]
fn session_key_delivers_each_named_key_as_its_bytes() {
    let root = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| -> Output {
        Command::new(env!("CARGO_BIN_EXE_shelbi"))
            .args(args)
            .env("SHELBI_ROOT", root.path())
            .env_remove("SHELBI_HOME")
            .env_remove("SHELBI_HUB_SOCK")
            .env_remove("SHELBI_CONTROL_SOCK")
            .env_remove("SHELBI_HUB_ADDR")
            .env_remove("SHELBI_PROJECT")
            .env_remove("TASK_ID")
            .current_dir(cwd.path())
            .output()
            .expect("run shelbi")
    };

    let keys: [(&str, &[u8]); 11] = [
        ("Escape", b"\x1b"),
        ("Enter", b"\r"),
        ("Up", b"\x1b[A"),
        ("Down", b"\x1b[B"),
        ("Left", b"\x1b[D"),
        ("Right", b"\x1b[C"),
        ("Tab", b"\t"),
        ("BTab", b"\x1b[Z"),
        ("Space", b" "),
        ("BSpace", b"\x7f"),
        ("C-c", b"\x03"),
    ];
    let expected: Vec<u8> = keys.iter().flat_map(|(_, b)| b.iter().copied()).collect();
    let out_file = cwd.path().join("keys.hex");
    let script = format!(
        "stty raw -echo; printf 'READYMARK\\n'; dd bs=1 count={} 2>/dev/null | od -An -tx1 -v > '{}'; printf 'DONEMARK\\n'; exec cat",
        expected.len(),
        out_file.display(),
    );
    // Git's `sh.exe` on Windows, where `/bin/sh` names nothing.
    let sh = shelbi_core::platform::posix_shell();
    let new = run(&[
        "session",
        "new",
        "--name",
        "demo/ws/keys",
        "--cwd",
        cwd.path().to_str().unwrap(),
        "--",
        sh.to_str().unwrap(),
        "-c",
        &script,
    ]);
    assert!(new.status.success(), "session new failed: {}", String::from_utf8_lossy(&new.stderr));
    let id = stdout(&new)
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(2))
        .expect("new should print the session id")
        .to_string();
    // `SHELBI_HOME` names the same root for the guard's `kill`.
    let _guard = KillGuard { home: root.path().to_path_buf(), id: id.clone() };

    // The child is in raw mode once its marker is on screen.
    let started = wait_for(Duration::from_secs(10), || {
        stdout(&run(&["session", "snapshot", &id])).contains("READYMARK").then_some(())
    });
    if started.is_none() {
        let shown = run(&["session", "snapshot", &id]);
        panic!("the child should start; the screen:\n{}\n{}", stdout(&shown), String::from_utf8_lossy(&shown.stderr));
    }

    // One invocation per key, by workspace selector.
    for (name, _) in &keys {
        let pressed = run(&["session", "key", "keys", name]);
        assert!(
            pressed.status.success(),
            "session key {name} failed: {}",
            String::from_utf8_lossy(&pressed.stderr)
        );
    }

    let hex = wait_for(Duration::from_secs(10), || {
        stdout(&run(&["session", "snapshot", &id]))
            .contains("DONEMARK")
            .then(|| std::fs::read_to_string(&out_file).ok())
            .flatten()
    })
    .expect("the child should read every key's bytes");
    let got: Vec<u8> = hex
        .split_whitespace()
        .map(|b| u8::from_str_radix(b, 16).expect("hex byte"))
        .collect();
    assert_eq!(got, expected, "bytes the child received");

    // An unknown key name is refused before anything is sent.
    let bad = run(&["session", "key", "keys", "F13"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown key"), "{bad:?}");
}
