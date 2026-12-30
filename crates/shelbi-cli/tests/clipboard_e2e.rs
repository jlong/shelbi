//! `shelbi clipboard` end to end: the real binary, run by a real `shelbi
//! __session`'s own shell, against a client that stands in for the desktop app
//! or the TUI. (The same over a relay, from another machine's pane, is in
//! `relay_panes.rs`.)
//!
//! Every session lives in a home of its own, ended by the pid it was spawned
//! with.

#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use shelbi_app::launch::remote::{FakeRemote, RemoteSession};
use shelbi_app::launch::terminal;
use shelbi_app::session::{Connector, GridSize};
use shelbi_client::{Connection, SessionEvent, SessionEvents};
use shelbi_proto::{capability, ClipboardOp, ClipboardOutcome, ClipboardReply, ClipboardRequest};
use shelbi_session::{SpawnSpec, SpawnedSession};

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");
/// How long a wait lasts at most; each ends as soon as it can.
const TEST_WAIT: Duration = Duration::from_secs(60);
const TEXT: &str = "héllo\n\ttwo 🦀\n\nno newline at the end";

/// A session running `/bin/sh`, which runs what is typed at it.
struct Pane {
    home: tempfile::TempDir,
    session: SpawnedSession,
}

impl Pane {
    fn open() -> Self {
        let home = tempfile::tempdir().unwrap();
        // This test binary's one home: it has one test.
        std::env::set_var("SHELBI_HOME", home.path());
        for var in ["SHELBI_ROOT", "SHELBI_HUB_SOCK", "SHELBI_HUB_ADDR", "SHELBI_CONTROL_SOCK"] {
            std::env::remove_var(var);
        }
        Self::named("demo/ws/clip", home)
    }

    /// A session called `name` whose shell starts in `home`.
    fn named(name: &str, home: tempfile::TempDir) -> Self {
        let spec = SpawnSpec {
            name: name.into(),
            cwd: home.path().to_path_buf(),
            cols: 100,
            rows: 30,
            task: None,
            raw_output_log: true,
            child_argv: vec!["/bin/sh".into()],
            env: Vec::new(),
            pane: None,
        };
        let session = shelbi_client::spawn_with_exe(Path::new(BIN), &spec).expect("spawn the session");
        let pane = Self { home, session };
        wait_for("the session to listen", || Connection::open(&pane.session.sock, None, &[]).ok());
        pane
    }

    fn client(&self, caps: &[&str]) -> (Connection, SessionEvents) {
        let (conn, events) = Connection::open(&self.session.sock, None, caps).expect("connect");
        conn.attach(None).expect("attach");
        (conn, events)
    }

    /// Type `command` with its output and status kept in files under `tag`.
    fn run(&self, conn: &Connection, tag: &str, command: &str) {
        let at = self.home.path().join(tag);
        let at = at.display();
        conn.input(format!("{{ {command}; }} >{at}.out 2>{at}.err; echo $? >{at}.tmp; mv {at}.tmp {at}.code\r").as_bytes())
            .unwrap();
    }

    /// How the command run as `tag` ended: status, stdout and stderr.
    fn ended(&self, tag: &str) -> (i32, String, String) {
        let read = |ext: &str| std::fs::read_to_string(self.home.path().join(format!("{tag}.{ext}")));
        let code = wait_for(tag, || read("code").ok());
        (code.trim().parse().unwrap(), read("out").unwrap(), read("err").unwrap())
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        // The pid this test spawned.
        unsafe { libc::kill(self.session.pid as i32, libc::SIGKILL) };
    }
}

fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(start.elapsed() < TEST_WAIT, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The next clipboard request `events` brings.
fn asked(events: &SessionEvents) -> ClipboardRequest {
    wait_for("a clipboard request", || {
        std::iter::from_fn(|| events.try_recv()).find_map(|ev| match ev {
            SessionEvent::ClipboardRequest(r) => Some(r),
            _ => None,
        })
    })
}

#[test]
fn a_pipe_copies_and_a_paste_reads_only_through_the_client_in_control() {
    let pane = Pane::open();
    let clipboard = format!("{BIN} clipboard");

    // Nobody shows the pane: a client that only types isn't one.
    let (typist, _) = Connection::open(&pane.session.sock, None, capability::ALL).unwrap();
    pane.run(&typist, "nobody", &format!("echo x | {clipboard} copy"));
    let (code, out, err) = pane.ended("nobody");
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("no Shelbi window controls this pane"), "{err}");

    // One that can't share its clipboard (`shelbi attach`, an old Shelbi).
    let (attached, _attached_events) = pane.client(capability::ALL);
    pane.run(&attached, "old", &format!("echo x | {clipboard} copy"));
    let (code, _, err) = pane.ended("old");
    assert!(code == 1 && err.contains("can't share its clipboard"), "{err}");
    drop(attached);

    let (here, here_events) = pane.client(capability::VIEWER);
    let (_other, other_events) = pane.client(capability::VIEWER);

    // Copy: the text arrives as piped, line breaks and all.
    std::fs::write(pane.home.path().join("text"), TEXT).unwrap();
    pane.run(&here, "copy", &format!("{clipboard} copy <{}/text", pane.home.path().display()));
    let request = asked(&here_events);
    let ClipboardOp::Copy { text } = &request.op else { panic!("{request:?}") };
    assert_eq!(text.as_str(), TEXT);
    here.answer_clipboard(ClipboardReply::new(request.id, ClipboardOutcome::Done)).unwrap();
    assert_eq!(pane.ended("copy"), (0, String::new(), String::new()));

    // Paste: byte for byte, and nothing until the client says so.
    pane.run(&here, "paste", &format!("{clipboard} paste"));
    let request = asked(&here_events);
    assert_eq!(request.op, ClipboardOp::Read);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!pane.home.path().join("paste.code").exists(), "it waits");
    here.answer_clipboard(ClipboardReply::read(request.id, TEXT.into())).unwrap();
    assert_eq!(pane.ended("paste"), (0, TEXT.into(), String::new()));

    // Denied: nothing on stdout.
    pane.run(&here, "denied", &format!("{clipboard} paste"));
    let request = asked(&here_events);
    here.answer_clipboard(ClipboardReply::new(request.id, ClipboardOutcome::Denied)).unwrap();
    let (code, out, err) = pane.ended("denied");
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("you denied it"), "{err}");

    // Unanswered: it gives up, and takes the question back.
    pane.run(&here, "late", &format!("{clipboard} paste --timeout 1"));
    let request = asked(&here_events);
    let (code, out, err) = pane.ended("late");
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("nobody answered within 1 seconds"), "{err}");
    wait_for("the request to be taken back", || {
        std::iter::from_fn(|| here_events.try_recv())
            .find(|ev| matches!(ev, SessionEvent::ClipboardCancel(id) if *id == request.id))
    });

    // The aliases, in this shell only.
    pane.run(&here, "alias", &format!("PATH={}:$PATH; eval \"$(shelbi clipboard aliases)\"; alias pbcopy", {
        Path::new(BIN).parent().unwrap().display()
    }));
    let (code, out, _) = pane.ended("alias");
    assert!(code == 0 && out.contains("shelbi clipboard copy"), "{out}");

    // An OSC 52 copy reaches the same client; a query gets an empty answer.
    pane.run(&here, "osc", "printf '\\033]52;c;b3NjLXNlY3JldA==\\a' >/dev/tty");
    let request = asked(&here_events);
    let ClipboardOp::Copy { text } = &request.op else { panic!("{request:?}") };
    assert_eq!(text.as_str(), "osc-secret");
    pane.ended("osc");

    // Someone who isn't in the pane has its socket's path, and gets nowhere.
    let outside = Command::new(BIN)
        .args(["clipboard", "paste"])
        .env(shelbi_core::SESSION_SOCK_VAR, &pane.session.sock)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!outside.status.success() && outside.stdout.is_empty());
    let err = String::from_utf8_lossy(&outside.stderr);
    assert!(err.contains("doesn't run in the pane"), "{err}");

    // The other client heard of none of it, and none of it was kept: not in
    // the output it was sent, the replay, or the log.
    let mut seen = Vec::new();
    while let Some(ev) = other_events.try_recv() {
        match ev {
            SessionEvent::ClipboardRequest(r) => panic!("the other client was asked: {r:?}"),
            SessionEvent::Output { data, .. } => seen.extend(data),
            SessionEvent::Resync { replay, .. } => seen.extend(replay),
            _ => {}
        }
    }
    let (_late, late_events) = pane.client(capability::VIEWER);
    let replay = wait_for("the replay", || match late_events.try_recv()? {
        SessionEvent::Resync { replay, .. } => Some(replay),
        SessionEvent::ClipboardRequest(r) => panic!("replayed: {r:?}"),
        _ => None,
    });
    let log = std::fs::read(pane.session.dir.join("raw.log")).expect("the raw log");
    assert!(!log.is_empty());
    for (what, kept) in [("output", seen), ("replay", replay), ("log", log)] {
        let kept = String::from_utf8_lossy(&kept);
        for secret in ["llo\n\ttwo", "two 🦀", "\x1b]52;c;b3Nj", "osc-secret"] {
            assert!(!kept.contains(secret), "{secret:?} is in the {what}");
        }
    }

    // The desktop's window on a Shelbi it reaches over `ssh`: what that prints
    // to copy reaches this device too.
    let far = RemoteSession {
        host: "devbox".into(),
        user: "dev".into(),
        project: "demo".into(),
        label: None,
        path: "~/demo".into(),
    };
    let window = Pane::named(&terminal::local_session_name(&far), tempfile::tempdir().unwrap());
    let connector = terminal::TerminalConnector {
        session: far.clone(),
        remote: std::sync::Arc::new(FakeRemote::new()),
        exe: BIN.into(),
        size: GridSize::new(100, 30),
    };
    let target = terminal::TerminalConnector::target(&far);
    let Ok(shown) = connector.connect("demo", &target) else { panic!("the window attaches") };
    window.run(&shown.conn, "far", "printf '\\033]52;c;b3NjLWZhcg==\\007' >/dev/tty");
    let ClipboardOp::Copy { text } = asked(&shown.events).op else { panic!("a copy") };
    assert_eq!(text.as_str(), "osc-far");
}
