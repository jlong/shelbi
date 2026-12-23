//! Split panes' sessions end to end, on the real `shelbi` binary
//! (`Plans/split-panes.md`, `sp-pane-sessions`).
//!
//! A pane's session is spawned by the client itself
//! ([`shelbi_app::session::PaneConnector`]), named `<project>/pane/<id>`, and
//! found again by that name from any other process. These tests cover the
//! catalog rows that need a real session process:
//!
//! - a pane spawned here is listed by a second process (`shelbi session ls`,
//!   with its kind) and ended by Quit Project with SIGHUP (row 7, quit half);
//! - a live but wedged session under the name is never spawned over (row 9);
//! - a relaunch waits for an exiting session under the name (row 10);
//! - restarting the hub daemon leaves an attached pane attached (row 4).
//!
//! Every test runs under its own short `SHELBI_HOME` in `/tmp` (macOS caps
//! socket paths at 104 bytes), with no inherited hub socket, so nothing here
//! can reach the live hub. They share the process's environment, so they run
//! one at a time.

// Unix only: homes and pane cwds are `/tmp` paths, panes run `/bin/sh`, and
// the quit half asserts SIGHUP delivery (ConPTY has no hangup).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use shelbi_app::panes::PaneId;
use shelbi_app::session::{
    pane_session_name, probe_pane, retry_connect, ConnectFailure, Connected, Connector, GridSize, PaneConnector,
    PaneProbe, PaneSpawn, RetryPolicy, SessionRef,
};
use shelbi_client::{PaneMeta, SessionEvent};

/// How long a wait lasts at most. Each ends as soon as what it waits for happens, so only
/// a stuck test gets there.
const TEST_WAIT: Duration = Duration::from_secs(60);

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

/// The per-project state subdir of a Shelbi home (see `daemon_lifecycle.rs`
/// for why it's a const).
const PROJECTS: &str = "projects";

static SERIAL: Mutex<()> = Mutex::new(());

/// An isolated Shelbi home for one test: `SHELBI_HOME` points at it, and no
/// hub socket is inherited. On drop it ends every session process that ran
/// in it and removes it.
struct Home {
    path: PathBuf,
    _serial: MutexGuard<'static, ()>,
}

impl Home {
    fn new(tag: &str) -> Self {
        let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let path = PathBuf::from(format!("/tmp/shb-pane-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join(PROJECTS)).unwrap();
        std::env::set_var("SHELBI_HOME", &path);
        for var in ["SHELBI_ROOT", "SHELBI_HUB_SOCK", "SHELBI_HUB_ADDR", "SHELBI_CONTROL_SOCK"] {
            std::env::remove_var(var);
        }
        Home { path, _serial: serial }
    }

    fn sessions(&self) -> PathBuf {
        self.path.join("sessions")
    }

    /// Register project `name` (a minimal config) with its open flag.
    fn project(&self, name: &str, open: bool) {
        std::fs::write(
            self.path.join(PROJECTS).join(format!("{name}.yaml")),
            format!(
                "name: {name}\nrepo: /tmp\ndefault_branch: main\n\
                 orchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                 machines:\n  - name: local\n    kind: local\n    work_dir: /tmp\n"
            ),
        )
        .unwrap();
        let dir = self.path.join(PROJECTS).join(name);
        std::fs::create_dir_all(dir.join("tasks")).unwrap();
        std::fs::write(dir.join("state.json"), format!(r#"{{"open":{open}}}"#)).unwrap();
    }

    /// `shelbi <args>` against this home.
    fn shelbi(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .env("SHELBI_HOME", &self.path)
            .env_remove("SHELBI_ROOT")
            .env_remove("SHELBI_HUB_SOCK")
            .env_remove("SHELBI_HUB_ADDR")
            .env_remove("SHELBI_CONTROL_SOCK")
            .env("SHELBI_NO_RETIRE_UNITS", "1")
            .env("SHELBI_DAEMON_IDLE_GRACE_MS", "400")
            .env("SHELBI_DAEMON_IDLE_POLL_MS", "200")
            .env("SHELBI_YES", "0")
            .stdin(std::process::Stdio::null());
        cmd
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // Close every project, so a daemon started here idles out.
        if let Ok(entries) = std::fs::read_dir(self.path.join(PROJECTS)) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    let _ = std::fs::write(entry.path().join("state.json"), br#"{"open":false}"#);
                }
            }
        }
        // End every session process this home started, by the pid its own
        // meta.json recorded (never by name pattern), and never our group.
        for session in shelbi_client::list(&self.sessions()).unwrap_or_default() {
            let pid = session.meta.pid as i32;
            if pid > 1 && session.lock_held() {
                unsafe {
                    let pgid = libc::getpgid(pid);
                    if pgid > 1 && pgid != libc::getpgid(0) {
                        libc::killpg(pgid, libc::SIGKILL);
                    }
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
        wait_until(TEST_WAIT, || !self.path.join("hub.sock").exists() || !answers(&self.path));
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn wait_until(deadline: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if cond() {
            return true;
        }
        if start.elapsed() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether the hub daemon of the home at `home` answers its hello.
fn answers(home: &Path) -> bool {
    use std::io::BufRead;
    let Ok(stream) = std::os::unix::net::UnixStream::connect(home.join("hub.sock")) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(TEST_WAIT));
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut line = Vec::new();
    std::io::BufReader::new(&stream).read_until(b'\n', &mut line).is_ok_and(|n| n > 0)
}

/// Connect as a client does: through `retry_connect`, which rides out a
/// session still binding its socket (the first run of a fresh binary, a
/// slow login shell).
fn attach(pane: &PaneConnector, project: &str, id: &PaneId) -> Result<Connected, ConnectFailure> {
    retry_connect(pane, project, &SessionRef::Pane(id.clone()), RetryPolicy::default())
}

fn pane_id(text: &str) -> PaneId {
    PaneId::parse(text).unwrap()
}

/// A connector that spawns `script` (run by `/bin/sh -c`) as pane `id` of
/// `project`.
fn shell_pane(project: &str, id: &PaneId, script: &str) -> PaneConnector {
    let spawn = PaneSpawn {
        cwd: std::env::temp_dir(),
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        env: vec![("SHELBI_PANE".into(), id.to_string())],
        pane: Some(PaneMeta { kind: "shell".into(), dir: std::env::temp_dir() }),
    };
    PaneConnector::attach_or_spawn(pane_session_name(project, id), spawn, PathBuf::from(BIN), GridSize::new(80, 24))
}

/// Read output from `connected` until it holds `want`.
fn read_until(connected: &Connected, want: &str, deadline: Duration) -> bool {
    let start = Instant::now();
    let mut seen = Vec::new();
    while start.elapsed() < deadline {
        match connected.events.try_recv() {
            Some(SessionEvent::Output { data, .. }) => seen.extend(data),
            Some(SessionEvent::Resync { replay, .. }) => seen.extend(replay),
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(20)),
        }
        if String::from_utf8_lossy(&seen).contains(want) {
            return true;
        }
    }
    false
}

/// A fake session directory under `home` that runs as `name`: its lock held
/// (by the returned guard) and no socket. With `exiting`, it has written its
/// `exit.json`, as a session on its way out has.
fn held_session(home: &Home, id: &str, name: &str, exiting: bool) -> (PathBuf, shelbi_session::lock::SessionLock) {
    let dir = home.sessions().join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let meta = shelbi_session::Meta {
        id: id.into(),
        name: name.into(),
        argv: vec!["/bin/sh".into()],
        cwd: "/tmp".into(),
        task: None,
        launched_at: chrono::Utc::now().to_rfc3339(),
        protocol_version: shelbi_proto::PROTOCOL_VERSION,
        pid: 0,
        pane: None,
    };
    std::fs::write(dir.join("meta.json"), meta.to_json().unwrap()).unwrap();
    if exiting {
        std::fs::write(dir.join("exit.json"), r#"{"code":0,"exited_at":"2026-12-12T00:00:00Z"}"#).unwrap();
    }
    let lock = shelbi_session::lock::SessionLock::acquire(&dir.join("lock")).unwrap();
    (dir, lock)
}

fn sessions_named(home: &Home, name: &str) -> Vec<shelbi_client::DiscoveredSession> {
    shelbi_client::list(&home.sessions())
        .unwrap()
        .into_iter()
        .filter(|s| s.meta.name == name)
        .collect()
}

#[test]
fn a_pane_session_is_found_by_name_and_ended_by_quit_project_with_sighup() {
    let home = Home::new("quit");
    home.project("demo", true);
    let id = pane_id("k3v7q2xa");
    let name = pane_session_name("demo", &id);
    let marker = home.path.join("signal.txt");
    // Records which signal ended it. An interactive shell ignores SIGTERM,
    // so a pane must be ended with a hangup.
    let script = format!(
        "trap 'echo HUP > {m}; exit 0' HUP; trap 'echo TERM > {m}; exit 0' TERM; \
         echo ready; while :; do sleep 0.1; done",
        m = marker.display()
    );
    let pane = shell_pane("demo", &id, &script);
    let connected = attach(&pane, "demo", &id).expect("spawn and attach");
    assert!(read_until(&connected, "ready", Duration::from_secs(10)), "the pane's program runs");

    // A second process finds it by name, with its kind.
    let out = home.shelbi(&["session", "ls"]).output().unwrap();
    let listing = String::from_utf8_lossy(&out.stdout);
    let row = listing.lines().find(|l| l.starts_with(&name)).unwrap_or_else(|| panic!("{listing}"));
    assert!(row.contains("live") && row.contains("pane:shell"), "{row}");

    // So does an attach-only connector: what a restore uses.
    let again = PaneConnector::attach_only(name.clone());
    assert!(attach(&again, "demo", &id).is_ok(), "attach by name");

    // Quit Project ends it with a hangup.
    let out = shelbi_orchestrator::quit::quit_project_with(
        "demo",
        Arc::new(shelbi_orchestrator::quit::BackendSessions),
    );
    assert!(out.ended.contains(&name), "{:?}", out.ended);
    assert!(
        wait_until(Duration::from_secs(10), || std::fs::read_to_string(&marker).is_ok_and(|s| !s.is_empty())),
        "the pane's program saw a signal"
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "HUP");

    // Gone, and a restore can tell the quit ended it.
    assert!(wait_until(Duration::from_secs(10), || matches!(probe_pane(&home.sessions(), &name), PaneProbe::Gone(_))));
    let PaneProbe::Gone(ended) = probe_pane(&home.sessions(), &name) else { unreachable!() };
    assert!(ended.ended_by_quit(), "{ended:?}");
    assert!(!ended.exited_cleanly());
}

#[test]
fn a_wedged_pane_session_is_never_duplicated() {
    let home = Home::new("wedged");
    let id = pane_id("wwwwwwww");
    let name = pane_session_name("demo", &id);
    // Alive by its lock, but it never binds a socket: wedged.
    let (_dir, _lock) = held_session(&home, "0000000000000001", &name, false);

    let pane = shell_pane("demo", &id, "exec sleep 30");
    let policy = RetryPolicy { deadline: Duration::from_millis(800), backoff: Duration::from_millis(100) };
    match retry_connect(&pane, "demo", &SessionRef::Pane(id.clone()), policy) {
        Err(ConnectFailure::Message(m)) => assert!(m.contains("not reachable"), "{m}"),
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("attached to a wedged session"),
    }
    assert_eq!(sessions_named(&home, &name).len(), 1, "nothing was spawned over the live one");
}

#[test]
fn relaunch_waits_for_the_old_session_to_exit() {
    let home = Home::new("relaunch");
    let id = pane_id("rrrrrrrr");
    let name = pane_session_name("demo", &id);

    // Still exiting past the wait: it refuses rather than spawn beside it.
    let (_dir, lock) = held_session(&home, "0000000000000002", &name, true);
    let pane = shell_pane("demo", &id, "echo relaunched; exec sleep 30").with_exit_wait(Duration::from_millis(300));
    match pane.connect("demo", &SessionRef::Pane(id.clone())) {
        Err(ConnectFailure::Starting(m)) => assert!(m.contains("still exiting"), "{m}"),
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("spawned beside an exiting session"),
    }
    assert_eq!(sessions_named(&home, &name).len(), 1);

    // It lets go a moment later: the relaunch waits for that, then spawns.
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        drop(lock);
    });
    let pane = shell_pane("demo", &id, "echo relaunched; exec sleep 30");
    let started = Instant::now();
    let connected = attach(&pane, "demo", &id).expect("relaunched");
    assert!(started.elapsed() >= Duration::from_millis(400), "it waited for the old session");
    assert!(read_until(&connected, "relaunched", Duration::from_secs(10)));
    release.join().unwrap();
    let live: Vec<_> = sessions_named(&home, &name).into_iter().filter(|s| s.alive).collect();
    assert_eq!(live.len(), 1, "one live session under the name");
    assert_ne!(live[0].short_id, "0000000000000002");
}

#[test]
fn pane_sessions_stay_attached_across_a_daemon_restart() {
    let home = Home::new("daemon");
    // The daemon serves project p. The pane belongs to q, which isn't open,
    // so its session's own daemon watchdog stays out of the way.
    home.project("p", true);
    let ensure = |home: &Home| {
        let status = home.shelbi(&["__ensure-daemon"]).status().unwrap();
        assert!(status.success());
        assert!(wait_until(Duration::from_secs(10), || answers(&home.path)), "the daemon answers");
    };
    ensure(&home);

    let id = pane_id("dddddddd");
    let pane = shell_pane("q", &id, "exec cat");
    let connected = attach(&pane, "q", &id).expect("spawn and attach");
    connected.conn.input(b"before\n").unwrap();
    assert!(read_until(&connected, "before", Duration::from_secs(10)));

    // The daemon goes away (its last project quit) and comes back.
    home.project("p", false);
    assert!(wait_until(Duration::from_secs(10), || !answers(&home.path)), "the daemon stopped");
    home.project("p", true);
    ensure(&home);

    // The same connection still works: nothing had to reconnect.
    connected.conn.input(b"after\n").unwrap();
    assert!(read_until(&connected, "after", Duration::from_secs(10)), "still attached");
    pane.end();
}
