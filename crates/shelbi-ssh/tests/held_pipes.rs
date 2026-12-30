//! Every way Shelbi runs `ssh`, against a stand-in that leaves something else
//! holding the stdout and stderr it was given. The master of a shared
//! connection does that for each `ssh` that rides it: OpenSSH's client passes
//! it its own stdin, stdout and stderr, and the master keeps them until the far
//! side closes the channel. When the machine drops off the network that never
//! happens, and a reader that waits for the end of the output waits for ever.
//!
//! In its own test binary because `PATH` and `SHELBI_HOME` are process-wide.
//! Unix-only: SSH remotes are off on a Windows hub (`shelbi_ssh::ssh_supported`).
#![cfg(unix)]

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use shelbi_core::child_output::GRACE;
use shelbi_core::Host;
use shelbi_ssh::askpass::run_until_fed;
use shelbi_ssh::{
    build_command, enter_cancel_scope, master_alive, run, run_no_multiplex, run_with_deadline, run_with_stdin, sign_in,
};

/// The holder has a session of its own, as a master does, so killing the
/// process group of the `ssh` doesn't reach it. It has stdin too, so what fits
/// in that pipe can be written though nobody reads it. The `ssh` waits for the
/// holder to have its session before it goes on: ending sooner, it would take
/// the holder with it, and nothing would hold the pipes. The holder lets go
/// after 40 seconds. A command with `never-ends` in it doesn't end on its own.
const FAKE_SSH: &str = r#"#!/bin/sh
echo said
echo why >&2
perl -MPOSIX -e 'pipe(R, W); if (fork) { close(W); <R>; exit } POSIX::setsid(); close(W); sleep 40'
case " $* " in *never-ends*) exec sleep 40 ;; esac
exit 0
"#;

/// Longer than every limit under test, and shorter than the holder's hold, so
/// passing means the call didn't wait for the holder.
const SOON: Duration = Duration::from_secs(20);

/// The isolated home and the stand-in on `PATH`, set once for the process.
fn devbox() -> Host {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let root = PathBuf::from(format!("/tmp/shhp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home/ssh")).unwrap();
        shelbi_state::test_support::write_executable(root.join("ssh"), FAKE_SSH);
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{path}", root.display()));
        std::env::set_var("SHELBI_HOME", root.join("home"));
        for var in ["SHELBI_HUB_SOCK", "SHELBI_HUB_ADDR", "SHELBI_CONTROL_SOCK", "SHELBI_ROOT"] {
            std::env::remove_var(var);
        }
    });
    Host::Ssh { host: "devbox".into() }
}

fn soon<T>(what: &str, call: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = call();
    assert!(start.elapsed() < SOON, "{what} took {:?}", start.elapsed());
    result
}

/// [`soon`], for a command that ends on its own. It can't have returned before
/// the grace was over if the holder really had its pipes.
fn soon_though_held<T>(what: &str, call: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = soon(what, call);
    assert!(start.elapsed() >= GRACE, "nothing held the pipes of {what}: it took {:?}", start.elapsed());
    result
}

fn said(out: std::io::Result<std::process::Output>) {
    let out = out.unwrap();
    assert!(out.status.success());
    assert_eq!((out.stdout.as_slice(), out.stderr.as_slice()), (b"said\n".as_slice(), b"why\n".as_slice()));
}

#[test]
fn a_command_that_ended_returns_with_its_output() {
    let host = devbox();
    said(soon_though_held("run", || run(&host, ["true"])));
    said(soon_though_held("run_with_deadline", || run_with_deadline(&host, ["true"], Duration::from_secs(60))));
    said(soon_though_held("run_no_multiplex", || run_no_multiplex(&host, ["true"])));
}

#[test]
fn so_does_one_under_a_pollers_scope() {
    let host = devbox();
    let _scope = enter_cancel_scope(Duration::from_secs(60), Arc::new(AtomicBool::new(false)));
    said(soon_though_held("run", || run(&host, ["true"])));
    said(soon_though_held("run_no_multiplex", || run_no_multiplex(&host, ["true"])));
    let fed = soon_though_held("run_with_stdin", || run_with_stdin(&host, ["cat"], b"x"));
    assert_eq!(fed.unwrap(), "said\n");
}

#[test]
fn one_that_is_fed_returns_too_though_nobody_reads_all_of_it() {
    let host = devbox();
    // More than a pipe holds. The holder has the reading end too.
    let bytes = vec![b'x'; 1 << 20];
    let error = soon_though_held("run_with_stdin", || run_with_stdin(&host, ["cat"], &bytes)).unwrap_err();
    assert!(error.to_string().contains("before it read all its input"), "{error}");
    said(soon_though_held("run_until_fed", || {
        run_until_fed(&mut build_command(&host, ["cat"]), None, Duration::from_secs(60), Some(&bytes), None)
    }));
}

/// The call that wedged the pollers: the machine went away, the poll's `ssh`
/// was killed at its deadline, and the master still had its stderr.
#[test]
fn one_killed_at_its_deadline_returns_with_what_it_said() {
    let host = devbox();
    let limit = Duration::from_millis(500);
    let error = soon("run_with_deadline", || run_with_deadline(&host, ["never-ends"], limit)).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert!(error.to_string().contains("why"), "{error}");

    let _scope = enter_cancel_scope(limit, Arc::new(AtomicBool::new(false)));
    let error = soon("run", || run(&host, ["never-ends"])).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    let error = soon("run_no_multiplex", || run_no_multiplex(&host, ["never-ends"])).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert!(soon("run_with_stdin", || run_with_stdin(&host, ["never-ends"], b"x")).is_err());
}

#[test]
fn opening_and_checking_the_shared_connection_returns() {
    let host = devbox();
    soon("sign_in", || sign_in(&host, None, Duration::from_secs(60))).unwrap();
    assert!(soon("master_alive", || master_alive("devbox")));
}
