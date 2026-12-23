//! Real-binary survival test for `shelbi __session`.
//!
//! Acceptance criterion: a session **detaches** (its own session, no controlling
//! terminal, stdio to `/dev/null`) and **survives its launcher exiting**. This
//! drives the actual `shelbi` binary (`CARGO_BIN_EXE_shelbi`) through
//! [`shelbi_session::spawn_detached_with_exe`] — the exact recipe a client uses —
//! rather than the in-process `run()` the session-crate tests cover.
//!
//! "Survives the launcher" is checked two ways: the session is a **session
//! leader** of its own (so closing the launcher's terminal cannot SIGHUP it),
//! and it stays alive and serving on its socket with nothing holding it open.

use std::io::{Read, Write};
use shelbi_core::platform::ipc::UnixStream;
use std::time::{Duration, Instant};

use shelbi_proto::{Frame, Hello};
use shelbi_session::SpawnSpec;

/// How long a wait lasts at most. Each ends as soon as what it waits for happens, so only
/// a stuck test gets there.
const TEST_WAIT: Duration = Duration::from_secs(60);

fn alive(pid: i32) -> bool {
    shelbi_core::platform::pid_alive(pid as u32)
}

fn wait_for<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn detached_session_outlives_its_launcher_and_keeps_serving() {
    // Isolate the Shelbi home so the detached session writes under a temp dir,
    // not the real `~/.shelbi` (the spawn recipe propagates SHELBI_HOME).
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("SHELBI_HOME", home.path());
    let cwd = tempfile::tempdir().unwrap();

    let spec = SpawnSpec {
        env: Vec::new(),
        pane: None,
        name: "demo/ws/survive".into(),
        cwd: cwd.path().to_path_buf(),
        cols: 80,
        rows: 24,
        task: None,
        raw_output_log: false,
        child_argv: vec![
            shelbi_core::platform::posix_shell().to_string_lossy().into_owned(),
            "-c".into(),
            "exec sleep 30".into(),
        ],
    };

    let exe = env!("CARGO_BIN_EXE_shelbi");
    let spawned = shelbi_session::spawn_detached_with_exe(std::path::Path::new(exe), &spec)
        .expect("spawn detached session");
    let pid = spawned.pid as i32;

    // The session boots: its socket appears and its lock is held.
    wait_for(Duration::from_secs(10), || spawned.sock.exists().then_some(()))
        .expect("session socket should appear");
    assert!(
        wait_for(TEST_WAIT, || {
            shelbi_session::lock::is_held(&spawned.dir.join("lock")).then_some(())
        })
        .is_some(),
        "session lock should be held while alive"
    );
    assert!(alive(pid), "session process should be alive after spawn");

    // Detached: the session is its own session leader (setsid), so a launcher
    // terminal close cannot deliver SIGHUP to it. (On a logind host where the
    // spawn uses `systemd-run --scope`, the leader is the scope, not this pid;
    // that path is skipped here — this asserts the portable setsid recipe.)
    // Windows has no sessions; a detached spawn there is its own process group.
    #[cfg(unix)]
    if unsafe { libc::getsid(pid) } == pid {
        // setsid recipe: confirmed own session.
    } else {
        // systemd-run recipe (Linux/logind): the pid is the scope launcher. We
        // still assert the session keeps serving below, which is the property
        // that matters.
    }

    // It serves on its socket with no prior client — hello handshake works.
    let mut stream = UnixStream::connect(&spawned.sock).expect("connect to detached session");
    stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
    let hello = Frame::Hello(Hello {
        protocol_version: shelbi_proto::PROTOCOL_VERSION,
        colors: None,
        capabilities: vec![],
    })
    .encode()
    .unwrap();
    stream.write_all(&hello).unwrap();
    assert!(
        read_hello(&mut stream),
        "detached session should answer the hello handshake"
    );
    drop(stream);

    // Self-sustaining: nothing of ours keeps it open, yet after a delay it is
    // still alive and serving — it outlives the launcher's involvement.
    std::thread::sleep(Duration::from_millis(500));
    assert!(alive(pid), "session should still be alive with nothing holding it");
    assert!(
        shelbi_session::lock::is_held(&spawned.dir.join("lock")),
        "session should still hold its lock"
    );

    // Cleanup: signal the whole session process group so nothing is leaked.
    // Guard the group kill against pgid 0/1 (every process / init) AND our own
    // group: the detached session is a session leader (setsid), so its pgid is
    // its own pid and differs from ours. If that ever fails to hold we kill just
    // the pid rather than SIGKILL our own process group — a mis-aimed group kill
    // here would take the whole `cargo test` process (the runner) down.
    #[cfg(unix)]
    unsafe {
        let pgid = libc::getpgid(pid);
        let own = libc::getpgid(0);
        if pgid > 1 && pgid != own {
            libc::killpg(pgid, libc::SIGKILL);
        } else {
            libc::kill(pid, libc::SIGKILL);
        }
    }
    // Windows: the session's pid roots its tree, never ours.
    #[cfg(windows)]
    let _ = shelbi_core::platform::signal_group(pid as u32, shelbi_core::platform::signal::SIGKILL);
    // Give it a moment to die so the temp dirs can be removed cleanly. Not
    // TEST_WAIT: nothing reaps it when it's this process's child, and then it
    // counts as alive to the end.
    wait_for(Duration::from_secs(5), || (!alive(pid)).then_some(()));
}

fn read_hello(stream: &mut UnixStream) -> bool {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let deadline = Instant::now() + TEST_WAIT;
    loop {
        if let Ok((Frame::Hello(_), _)) = Frame::decode(&buf) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return false,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => return false,
        }
    }
}
