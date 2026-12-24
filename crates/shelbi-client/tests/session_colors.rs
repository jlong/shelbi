//! A session follows the colors of the client showing it: [`colors::report`]
//! driving real [`shelbi_session::run`] processes, over a socket and through a
//! relay, with a program that turned on color-scheme updates (DEC private mode
//! 2031) and prints whatever it is sent.
//!
//! The reported colors are this process's, so the tests run one at a time.
#![cfg(unix)]

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use shelbi_client::{colors, Connection, RelayChannel, SessionEvents};
use shelbi_core::platform::ipc::{accept_within, UnixListener, UnixStream};
use shelbi_proto::{
    capability, decode_any, AnyFrame, ClientColors, ExtFrame, Frame, Hello, Rgb, PROTOCOL_VERSION,
};
use shelbi_session::{layout::SessionPaths, RunArgs};

const DEADLINE: Duration = Duration::from_secs(20);

const DARK: ClientColors = ClientColors {
    foreground: Rgb { r: 0xf2, g: 0xf3, b: 0xf7 },
    background: Rgb { r: 0x1e, g: 0x23, b: 0x30 },
};
const LIGHT: ClientColors = ClientColors {
    foreground: Rgb { r: 0x02, g: 0x03, b: 0x03 },
    background: Rgb { r: 0xff, g: 0xff, b: 0xff },
};

/// The OSC 11 replies, as [`PROGRAM`] prints them.
const DARK_REPLY: &str = "^]11;rgb:1e1e/2323/3030~";
const LIGHT_REPLY: &str = "^]11;rgb:ffff/ffff/ffff~";
/// The mode 2031 reports, likewise.
const TOLD_DARK: &str = "^[?997;1n";
const TOLD_LIGHT: &str = "^[?997;2n";

/// Turns on mode 2031, then prints its input with ESC as `^` and BEL as `~`,
/// asking for the background at each `q` it reads.
const PROGRAM: &str = r#"$|=1; system("stty raw -echo"); print "\e[?2031hready ";
while (sysread(STDIN, $b, 256)) {
  $ask = $b =~ s/q//g; $b =~ s/\e/^/g; $b =~ s/\a/~/g; print "$b ";
  print "\e]11;?\a" if $ask;
}"#;

fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct Session {
    paths: SessionPaths,
    /// Never attaches or reports colors: it types and reads the screen.
    probe: Connection,
    _events: SessionEvents,
    root: PathBuf,
    _home: tempfile::TempDir,
}

impl Session {
    fn start(colors: Option<ClientColors>) -> Self {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("SHELBI_HOME", home.path());
        let root = home.path().join("sessions");
        let id = shelbi_session::layout::derive_id_now("demo/ws/a");
        let paths = SessionPaths::new(&root, &id);
        let args = RunArgs {
            colors,
            env: Vec::new(),
            pane: None,
            id,
            name: "demo/ws/a".into(),
            cwd: std::env::temp_dir(),
            cols: 200,
            rows: 50,
            task: None,
            raw_output_log: false,
            child_argv: ["perl", "-e", PROGRAM].map(String::from).to_vec(),
            manage_daemon: false,
        };
        std::thread::spawn(move || shelbi_session::run(args));
        wait_for("the session's socket", || UnixStream::connect(paths.sock()).is_ok());
        let (probe, events) = Connection::open(&paths.sock(), None, capability::ALL).unwrap();
        let session = Self { paths, probe, _events: events, root, _home: home };
        wait_for("the program", || session.screen().contains("ready"));
        session
    }

    fn screen(&self) -> String {
        self.probe.snapshot(None).unwrap().text.replace('\n', "")
    }

    fn count(&self, needle: &str) -> usize {
        self.screen().matches(needle).count()
    }

    /// Have the program ask for the background: `reply` is what it's told.
    fn assert_background(&self, reply: &str) {
        let before = self.count("^]11;");
        self.probe.input(b"q").unwrap();
        wait_for("a reply to OSC 11", || self.count("^]11;") > before);
        let screen = self.screen();
        let last = &screen[screen.rfind("^]11;").unwrap()..];
        assert!(last.starts_with(reply), "wanted {reply}, got {last:?} in {screen:?}");
    }

    /// How many times the program has been told anything about the scheme.
    fn told(&self) -> usize {
        self.count("^[?997;")
    }

    fn attach(&self) -> (Connection, SessionEvents) {
        let (conn, events) = Connection::open(&self.paths.sock(), None, capability::ALL).unwrap();
        conn.attach(None).unwrap();
        (conn, events)
    }

    /// A client of its own colors (another process, in real life).
    fn other_client(&self, colors: Option<ClientColors>) -> UnixStream {
        let mut s = UnixStream::connect(self.paths.sock()).unwrap();
        s.write_all(&hello(&[])).unwrap();
        if let Some(colors) = colors {
            s.write_all(&ExtFrame::Colors(colors).encode().unwrap()).unwrap();
        }
        s.write_all(&Frame::Attach(shelbi_proto::Attach { since_seq: None }).encode().unwrap()).unwrap();
        s
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.probe.kill(Some(9));
        let deadline = Instant::now() + DEADLINE;
        while !self.paths.exit().exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn hello(without: &[&str]) -> Vec<u8> {
    let capabilities = capability::ALL.iter().filter(|c| !without.contains(c)).map(|c| c.to_string()).collect();
    Frame::Hello(Hello { protocol_version: PROTOCOL_VERSION, colors: None, capabilities }).encode().unwrap()
}

#[test]
fn an_attached_session_follows_a_theme_change_without_reattaching() {
    let _g = serial();
    let session = Session::start(Some(LIGHT));
    // Nobody attached: the colors it was launched with.
    session.assert_background(LIGHT_REPLY);
    assert_eq!(session.told(), 0);

    colors::report(DARK);
    let (conn, _events) = session.attach();
    wait_for("dark", || session.count(TOLD_DARK) == 1);
    session.assert_background(DARK_REPLY);

    colors::report(LIGHT);
    wait_for("light", || session.count(TOLD_LIGHT) == 1);
    session.assert_background(LIGHT_REPLY);

    // The same colors again, and the same window coming back to the pane,
    // tell the program nothing.
    colors::report(LIGHT);
    drop(conn);
    let (conn, _events) = session.attach();
    conn.snapshot(None).unwrap();
    session.assert_background(LIGHT_REPLY);
    assert_eq!(session.told(), 2, "{}", session.screen());

    // Detached, it is told nothing more.
    conn.detach().unwrap();
    colors::report(DARK);
    std::thread::sleep(colors::SETTLE * 3);
    session.assert_background(LIGHT_REPLY);
    assert_eq!(session.told(), 2);
}

#[test]
fn a_session_across_a_relay_follows_the_window_showing_it() {
    let _g = serial();
    let session = Session::start(None);
    colors::report(LIGHT);
    let (hub, far) = UnixStream::pair().unwrap();
    let (root, far_read) = (session.root.clone(), far.try_clone().unwrap());
    std::thread::spawn(move || shelbi_client::serve_relay(Box::new(far_read), Box::new(far), &root));
    let relay = RelayChannel::new(Box::new(hub.try_clone().unwrap()), Box::new(hub)).unwrap();
    let short = relay.list_sessions().unwrap()[0].short_id.clone();
    let (conn, _events) =
        Connection::connect(Box::new(relay.open(&short).unwrap()), None, capability::ALL).unwrap();
    conn.attach(None).unwrap();
    wait_for("light", || session.count(TOLD_LIGHT) == 1);
    session.assert_background(LIGHT_REPLY);
    colors::report(DARK);
    wait_for("dark", || session.count(TOLD_DARK) == 1);
    session.assert_background(DARK_REPLY);
}

#[test]
fn the_client_that_came_first_keeps_the_colors_until_it_leaves() {
    let _g = serial();
    let session = Session::start(Some(DARK));
    let first = session.other_client(Some(LIGHT));
    wait_for("light", || session.count(TOLD_LIGHT) == 1);

    // A second window in dark: neither its arrival, its typing nor its
    // changes flip the program.
    let mut second = session.other_client(Some(DARK));
    second.write_all(&Frame::Input(shelbi_proto::Input { data: b"typed".to_vec() }).encode().unwrap()).unwrap();
    wait_for("the second client's typing", || session.screen().contains("typed"));
    second.write_all(&ExtFrame::Colors(DARK).encode().unwrap()).unwrap();
    session.assert_background(LIGHT_REPLY);
    assert_eq!(session.told(), 1, "{}", session.screen());

    // The first closes: the one still showing it takes over.
    drop(first);
    wait_for("dark", || session.count(TOLD_DARK) == 1);
    session.assert_background(DARK_REPLY);

    // The last one's colors stay when it goes.
    drop(second);
    std::thread::sleep(Duration::from_millis(100));
    session.assert_background(DARK_REPLY);
    assert_eq!(session.told(), 2);
}

/// An older client never sends colors, and a session sends it nothing it
/// doesn't know: it attaches and types as before.
#[test]
fn an_older_client_works_with_a_session_that_takes_colors() {
    let _g = serial();
    let session = Session::start(Some(LIGHT));
    let mut old = UnixStream::connect(session.paths.sock()).unwrap();
    old.set_read_timeout(Some(DEADLINE)).unwrap();
    old.write_all(&hello(&[capability::COLORS])).unwrap();
    old.write_all(&Frame::Attach(shelbi_proto::Attach { since_seq: None }).encode().unwrap()).unwrap();
    old.write_all(&Frame::Input(shelbi_proto::Input { data: b"typed".to_vec() }).encode().unwrap()).unwrap();
    let (mut buf, mut chunk, mut output) = (Vec::new(), [0u8; 4096], Vec::new());
    while !String::from_utf8_lossy(&output).contains("typed") {
        let n = old.read(&mut chunk).expect("the session keeps talking");
        assert!(n > 0, "the session hung up");
        buf.extend_from_slice(&chunk[..n]);
        while let Ok((frame, used)) = decode_any(&buf) {
            buf.drain(..used);
            match frame {
                AnyFrame::Ext(ExtFrame::Colors(_)) => panic!("a session never sends colors"),
                AnyFrame::Core(Frame::Output(o)) => output.extend(o.data),
                _ => {}
            }
        }
    }
    session.assert_background(LIGHT_REPLY);
    assert_eq!(session.told(), 0);
}

/// A session from before color reports hangs up on a frame it doesn't know,
/// so a new client must never send it one: not as it attaches, not later.
#[test]
fn an_older_session_is_never_sent_a_color_report() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let old_session = std::thread::spawn(move || {
        let mut s = accept_within(&listener, Duration::from_secs(60)).unwrap();
        s.set_read_timeout(Some(DEADLINE)).unwrap();
        s.write_all(&hello(&[capability::COLORS])).unwrap();
        let (mut buf, mut chunk, mut frames) = (Vec::new(), [0u8; 4096], Vec::new());
        loop {
            while let Ok((frame, used)) = decode_any(&buf) {
                buf.drain(..used);
                frames.push(frame);
            }
            match s.read(&mut chunk).unwrap() {
                0 => return frames,
                n => buf.extend_from_slice(&chunk[..n]),
            }
        }
    });
    colors::report(DARK);
    let (conn, _events) = Connection::open(&sock, None, capability::ALL).unwrap();
    conn.attach(None).unwrap();
    colors::report(LIGHT);
    std::thread::sleep(colors::SETTLE * 3);
    conn.input(b"still here").unwrap();
    drop(conn);
    let frames = old_session.join().unwrap();
    assert!(
        matches!(
            &frames[..],
            [AnyFrame::Core(Frame::Hello(_)), AnyFrame::Core(Frame::Attach(_)), AnyFrame::Core(Frame::Input(_))]
        ),
        "{frames:?}"
    );
}
