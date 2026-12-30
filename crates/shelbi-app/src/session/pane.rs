//! A split pane's session (`Plans/split-panes.md`, section 2.2).
//!
//! Every session pane runs its own daemon-free session, named
//! `<project>/pane/<id>` ([`super::pane_session_name`]). The name is stable,
//! so any client finds the session again after a quit and reopen or a hub
//! restart. Local panes are spawned **by the client**, the way a desktop
//! shell tab always has been: no daemon, no control-protocol request.
//!
//! - [`PaneConnector`] is attach-or-spawn by name. It attaches to the live
//!   session under its name when there is one, and otherwise spawns one
//!   from its [`PaneSpawn`] (at most once: a pane that ended stays ended
//!   until the user asks for a relaunch, which is a fresh connector). With
//!   no [`PaneSpawn`] it only attaches. [`PaneConnector::end`] ends the
//!   session with a hangup, as closing a terminal does.
//! - [`probe_pane`] is the attach-only look a restore takes first: is the
//!   session live, still on its way out, or gone, and if gone, how it ended
//!   ([`PaneEnded`]: its exit record, its last lines, a quit's reason).
//! - [`ShownSessions`] keeps one session in one pane per client: two panes
//!   on one session would fight over its size.
//!
//! Two rules keep a name to one process:
//!
//! - A session under the name that holds its lock is never spawned over.
//!   One that is live but won't answer (a wedged socket) is
//!   [`ConnectFailure::Starting`]: the client's retry rides it out and then
//!   says it can't attach.
//! - One that is on its way out (its `exit.json` written, its lock still
//!   held) is waited for, up to [`EXIT_WAIT`], before a spawn takes the
//!   name. Discovery never picks an exiting session to attach to.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use shelbi_client::{ClientError, Connection, DiscoveredSession, ExitRecord, PaneMeta, SpawnSpec};
use shelbi_proto::capability;

use super::{last_final_line, ConnectFailure, Connected, Connector, GridSize, SessionRef};
use crate::panes::PaneId;

/// What ending a pane sends its process group: a hangup, as closing a
/// terminal does. An interactive shell ignores the session's default
/// SIGTERM.
pub const HANGUP: i32 = 1;

/// How long a just-spawned session may take to bind its socket.
const BIND_DEADLINE: Duration = Duration::from_secs(5);

/// How long a spawn waits for an exiting session under the same name to
/// let go of it (catalog row 10).
pub const EXIT_WAIT: Duration = Duration::from_secs(2);

/// How many of a gone session's last lines an ended card shows.
pub const ENDED_LINES: usize = 6;

/// What a [`PaneConnector`] spawns when its name has no live session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneSpawn {
    /// The child's working directory.
    pub cwd: PathBuf,
    /// The child program and its arguments.
    pub argv: Vec<String>,
    /// Variables on top of the login environment (`SHELBI_PANE`, ...).
    pub env: Vec<(String, String)>,
    /// What the pane launched, for `meta.json` (`None` for a shell tab).
    pub pane: Option<PaneMeta>,
}

/// Attach-or-spawn by name. See the module docs.
pub struct PaneConnector {
    name: String,
    /// What the pane is called in its messages ("The shell was closed.").
    noun: String,
    spawn: Option<PaneSpawn>,
    /// The `shelbi` that runs a spawned session (`shelbi __session`).
    exe: PathBuf,
    /// The terminal's size at spawn.
    size: GridSize,
    /// Where sessions live; `None` is `shelbi_state::sessions_dir()`.
    root: Option<PathBuf>,
    /// Held while a connect decides between attaching and spawning, so two
    /// connects on one connector never both spawn. `true` once it spawned.
    spawned: Mutex<bool>,
    /// The session it spawned, for [`Self::end`] in the moment before the
    /// session's `meta.json` makes it findable by name.
    sock: Mutex<Option<PathBuf>>,
    /// Ended (its pane closed): nothing spawns, and a session that comes up
    /// meanwhile ends.
    ended: AtomicBool,
    /// How long to wait for an exiting session ([`EXIT_WAIT`]).
    exit_wait: Duration,
}

impl PaneConnector {
    /// Attach to `name`'s live session, or spawn `spawn` under that name
    /// when there is none.
    pub fn attach_or_spawn(name: impl Into<String>, spawn: PaneSpawn, exe: PathBuf, size: GridSize) -> Self {
        Self::new(name.into(), Some(spawn), exe, size)
    }

    /// Only attach to `name`'s live session: a restored pane whose session
    /// is gone shows its ended card instead of starting something.
    pub fn attach_only(name: impl Into<String>) -> Self {
        Self::new(name.into(), None, PathBuf::new(), GridSize::new(80, 24))
    }

    fn new(name: String, spawn: Option<PaneSpawn>, exe: PathBuf, size: GridSize) -> Self {
        PaneConnector {
            name,
            noun: "pane".to_string(),
            spawn,
            exe,
            size,
            root: None,
            spawned: Mutex::new(false),
            sock: Mutex::new(None),
            ended: AtomicBool::new(false),
            exit_wait: EXIT_WAIT,
        }
    }

    /// What its messages call the pane (`shell`: "The shell was closed.").
    pub fn with_noun(mut self, noun: impl Into<String>) -> Self {
        self.noun = noun.into();
        self
    }

    /// Look for sessions under `root` instead of the Shelbi home's. A spawn
    /// still lands in the home's, so outside a test the two must agree.
    pub fn with_root(mut self, root: PathBuf) -> Self {
        self.root = Some(root);
        self
    }

    /// Wait this long for an exiting session under the name ([`EXIT_WAIT`]).
    pub fn with_exit_wait(mut self, wait: Duration) -> Self {
        self.exit_wait = wait;
        self
    }

    /// The session's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What it spawns, when it may spawn.
    pub fn spawn_spec(&self) -> Option<&PaneSpawn> {
        self.spawn.as_ref()
    }

    /// Whether [`Self::end`] was called.
    pub fn is_ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    fn root(&self) -> Result<PathBuf, ConnectFailure> {
        match &self.root {
            Some(root) => Ok(root.clone()),
            None => shelbi_state::sessions_dir().map_err(|e| ConnectFailure::Message(e.to_string())),
        }
    }

    fn closed(&self) -> ConnectFailure {
        ConnectFailure::Message(format!("The {} was closed.", self.noun))
    }

    /// The socket to attach to, and whether this call just spawned it.
    fn socket(&self) -> Result<(PathBuf, bool), ConnectFailure> {
        let root = self.root()?;
        let mut spawned = self.spawned.lock().unwrap_or_else(|e| e.into_inner());
        let waited_until = Instant::now() + self.exit_wait;
        loop {
            if self.is_ended() {
                return Err(self.closed());
            }
            match probe_pane(&root, &self.name) {
                PaneProbe::Live(session) => return Ok((session.sock, false)),
                PaneProbe::Exiting if Instant::now() < waited_until => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                PaneProbe::Exiting => {
                    return Err(ConnectFailure::Starting(format!(
                        "the last session `{}` is still exiting",
                        self.name
                    )));
                }
                PaneProbe::Gone(ended) => {
                    let Some(spec) = self.spawn.as_ref().filter(|_| !*spawned) else {
                        return Err(ConnectFailure::Message(super::no_live_session_error(
                            &self.name,
                            ended.last_lines.last().map(String::as_str),
                        )));
                    };
                    let spawn = SpawnSpec {
                        name: self.name.clone(),
                        cwd: spec.cwd.clone(),
                        cols: self.size.cols.max(1),
                        rows: self.size.rows.max(1),
                        task: None,
                        raw_output_log: false,
                        child_argv: spec.argv.clone(),
                        env: spec.env.clone(),
                        pane: spec.pane.clone(),
                    };
                    let session = shelbi_client::spawn_with_exe(&self.exe, &spawn)
                        .map_err(|e| ConnectFailure::Message(e.to_string()))?;
                    *spawned = true;
                    *self.sock.lock().unwrap_or_else(|e| e.into_inner()) = Some(session.sock.clone());
                    return Ok((session.sock, true));
                }
            }
        }
    }

    /// Make sure a session runs under the name, spawning one when there is
    /// none, without attaching to it: the far side of a remote pane does
    /// this for a client that attaches over the relay
    /// ([`crate::panes::remote`]). `Ok(true)` when this call spawned it, and
    /// then only once the session is found by its name with its socket
    /// accepting (within the bind deadline), so the client's attach finds
    /// it at once. Failures are [`Self::connect`]'s. Blocking.
    pub fn ensure(&self) -> Result<bool, ConnectFailure> {
        let (sock, spawned) = self.socket()?;
        if !spawned {
            return Ok(false);
        }
        let root = self.root()?;
        let deadline = Instant::now() + BIND_DEADLINE;
        loop {
            let found = matches!(probe_pane(&root, &self.name), PaneProbe::Live(_));
            if found && shelbi_core::platform::ipc::UnixStream::connect(&sock).is_ok() {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Err(ConnectFailure::Starting(super::starting_error(&self.name)));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// End the session (its pane closed): it gets a hangup, and no later
    /// connect spawns another. Blocking, briefly (a scan of the sessions
    /// directory and one local socket).
    pub fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        let mut socks: Vec<PathBuf> = Vec::new();
        if let Ok(root) = self.root() {
            if let PaneProbe::Live(session) = probe_pane(&root, &self.name) {
                socks.push(session.sock);
            }
        }
        if let Some(sock) = self.sock.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            if !socks.contains(&sock) {
                socks.push(sock);
            }
        }
        for sock in socks {
            hang_up(&sock, &self.name);
        }
    }
}

/// Hang up the session listening on `sock` (`name` for the log).
pub fn hang_up(sock: &Path, name: &str) {
    match Connection::open(sock, None, capability::ALL) {
        Ok((conn, _events)) => {
            if let Err(error) = conn.kill(Some(HANGUP)) {
                tracing::warn!(session = %name, %error, "couldn't end the pane's session");
            }
        }
        // Gone already: its program exited.
        Err(error) => tracing::debug!(session = %name, %error, "the pane's session was gone"),
    }
}

impl Connector for PaneConnector {
    fn connect(&self, _: &str, _: &SessionRef) -> Result<Connected, ConnectFailure> {
        let (sock, just_spawned) = self.socket()?;
        // A session we just spawned binds its socket a beat later: wait for
        // it here. One found by name had its chance; a refusal there is the
        // caller's retry to ride out, never a reason to spawn over it.
        let deadline = Instant::now() + if just_spawned { BIND_DEADLINE } else { Duration::ZERO };
        let (conn, events) = loop {
            match Connection::open(&sock, None, capability::VIEWER) {
                Ok(opened) => break opened,
                Err(ClientError::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound
                            | std::io::ErrorKind::ConnectionRefused
                            | std::io::ErrorKind::NotConnected
                            | std::io::ErrorKind::BrokenPipe
                            | std::io::ErrorKind::ConnectionReset
                    ) =>
                {
                    if Instant::now() >= deadline {
                        return Err(ConnectFailure::Starting(super::starting_error(&self.name)));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(ConnectFailure::Message(e.to_string())),
            }
        };
        // Closed while it was coming up: it ends here rather than lingering.
        if self.is_ended() {
            let _ = conn.kill(Some(HANGUP));
            return Err(self.closed());
        }
        let size = match conn.info() {
            Ok(info) => GridSize::new(info.cols.max(1), info.rows.max(1)),
            Err(_) => self.size,
        };
        conn.attach(None).map_err(|e| ConnectFailure::Message(e.to_string()))?;
        Ok(Connected { conn, events, size })
    }
}

/// What a pane's name has behind it ([`probe_pane`]).
#[derive(Debug, Clone)]
pub enum PaneProbe {
    /// A live session to attach to.
    Live(DiscoveredSession),
    /// A session under the name has written its exit and is letting go: in
    /// a moment it is [`PaneProbe::Gone`].
    Exiting,
    /// No session is running under the name.
    Gone(PaneEnded),
}

/// How a pane's session ended, for its ended card (`Plans/split-panes.md`
/// section 2.5): from the newest session that ran under its name.
/// It rides the relay's `pane` service for a pane on another machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PaneEnded {
    /// Its `exit.json`. `None` when no session ran under the name here, or
    /// its host was killed before writing one.
    pub exit: Option<ExitRecord>,
    /// The last non-empty lines of its final screen (`final.txt`), oldest
    /// first, at most [`ENDED_LINES`].
    pub last_lines: Vec<String>,
    /// Why it was ended on purpose (`quit` when Quit Project or Quit Shelbi
    /// ended it), when it was.
    pub kill_reason: Option<String>,
    /// What it launched, from its `meta.json`.
    pub pane: Option<PaneMeta>,
    /// Whether any session ever ran under the name here.
    pub found: bool,
}

impl PaneEnded {
    /// Whether its program exited by itself with status 0: a shell pane
    /// that ended this way while nobody watched closes quietly.
    pub fn exited_cleanly(&self) -> bool {
        self.kill_reason.is_none() && self.exit.as_ref().is_some_and(|e| e.code == Some(0) && e.signal.is_none())
    }

    /// Whether a quit ended it (the card says "ended when the project was
    /// quit").
    pub fn ended_by_quit(&self) -> bool {
        self.kill_reason.is_some()
    }

    /// How it ended, for its card's second line: "ended when the project was
    /// quit", "exited with status 1", "killed by signal 9", "not found".
    pub fn how(&self) -> String {
        if let Some(reason) = &self.kill_reason {
            return match reason.as_str() {
                "quit" => "ended when the project was quit".to_string(),
                other => format!("ended ({other})"),
            };
        }
        if let Some(exit) = &self.exit {
            if let Some(reason) = exit.reason.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                return reason.to_string();
            }
            if let Some(code) = exit.code {
                return format!("exited with status {code}");
            }
            if let Some(signal) = exit.signal {
                return format!("killed by signal {signal}");
            }
            return "session exited".to_string();
        }
        if self.found {
            // Its host was killed before it could write how.
            "ended without saying how".to_string()
        } else {
            "not found".to_string()
        }
    }
}

/// The attach-only look at `name`'s session under `root` (the Shelbi
/// home's `sessions` directory). Blocking: a directory scan.
pub fn probe_pane(root: &Path, name: &str) -> PaneProbe {
    let sessions = shelbi_client::list(root).unwrap_or_default();
    if let Some(live) = shelbi_client::choose_session(&sessions, name) {
        return PaneProbe::Live(live);
    }
    let mine: Vec<&DiscoveredSession> = sessions.iter().filter(|s| s.meta.name == name).collect();
    if mine.iter().any(|s| s.lock_held()) {
        return PaneProbe::Exiting;
    }
    let Some(last) = mine.into_iter().max_by(|a, b| a.meta.launched_at.cmp(&b.meta.launched_at)) else {
        return PaneProbe::Gone(PaneEnded::default());
    };
    PaneProbe::Gone(PaneEnded {
        exit: last.exit_record(),
        last_lines: final_lines(&last.dir, ENDED_LINES),
        kill_reason: last.kill_reason(),
        pane: last.meta.pane.clone(),
        found: true,
    })
}

/// What a pane's session is doing, for a pane whose page is gone
/// ([`crate::panes::pages::leaving`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneActivity {
    /// Its program itself holds the terminal, and draws no full-screen
    /// interface: a shell sitting at its prompt.
    AtPrompt,
    /// Something runs in it.
    Running,
    /// No session runs under its name.
    Ended,
    /// Nobody can say: its session is from an older Shelbi, didn't answer,
    /// or its machine can't be reached.
    Unknown,
}

/// How long a session may take to say what it is doing.
const ACTIVITY_DEADLINE: Duration = Duration::from_secs(3);

/// What `name`'s session under `root` is doing. Blocking: a directory scan
/// and a short-lived connection that never attaches.
pub fn pane_activity(root: &Path, name: &str) -> PaneActivity {
    match probe_pane(root, name) {
        PaneProbe::Live(session) => ask_activity(move || Connection::open(&session.sock, None, &[capability::INFO])),
        PaneProbe::Exiting => PaneActivity::Unknown,
        PaneProbe::Gone(_) => PaneActivity::Ended,
    }
}

/// The activity the session `open` connects to reports, within
/// [`ACTIVITY_DEADLINE`]. `info` has no timeout of its own, so it is asked on
/// a thread: one that never answers is given up on.
fn ask_activity(
    open: impl FnOnce() -> Result<(Connection, shelbi_client::SessionEvents), ClientError> + Send + 'static,
) -> PaneActivity {
    let (tx, rx) = std::sync::mpsc::channel();
    let asked = std::thread::Builder::new().name("shelbi-pane-activity".into()).spawn(move || {
        let info = open().and_then(|(conn, _events)| conn.info());
        let _ = tx.send(info.map_or(PaneActivity::Unknown, |info| activity_of(&info)));
    });
    match asked {
        Ok(_) => rx.recv_timeout(ACTIVITY_DEADLINE).unwrap_or(PaneActivity::Unknown),
        Err(_) => PaneActivity::Unknown,
    }
}

/// What the session behind `transport`, a stream nothing was sent on yet, is
/// doing: a pane on another machine. Blocking, within [`ACTIVITY_DEADLINE`].
pub fn transport_activity(transport: Box<dyn shelbi_client::Transport>) -> PaneActivity {
    ask_activity(move || Connection::connect(transport, None, &[capability::INFO]))
}

fn activity_of(info: &shelbi_proto::InfoData) -> PaneActivity {
    match info.child_in_front {
        _ if info.alt_screen => PaneActivity::Running,
        Some(true) => PaneActivity::AtPrompt,
        Some(false) => PaneActivity::Running,
        None => PaneActivity::Unknown,
    }
}

/// The last `n` non-empty lines of a gone session's `final.txt`, oldest
/// first, trimmed at the end.
fn final_lines(dir: &Path, n: usize) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(dir.join("final.txt")) else {
        // An older session's last line, if the file reads some other way.
        return last_final_line(dir).into_iter().collect();
    };
    let mut lines: Vec<String> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    let skip = lines.len().saturating_sub(n);
    lines.drain(..skip);
    lines
}

/// Which pane shows which session, in one client: a session is shown in one
/// pane at most (catalog row 25). Two panes on one session would fight over
/// its size, so asking to show a session that already has a pane focuses
/// that pane instead.
#[derive(Debug, Clone, Default)]
pub struct ShownSessions {
    by_name: HashMap<String, PaneId>,
}

/// What [`ShownSessions::show`] decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    /// The pane now shows the session.
    Showing,
    /// Another pane already shows it: focus that one.
    AlreadyIn(PaneId),
}

impl ShownSessions {
    /// Show session `name` in `pane`, unless another pane already shows it.
    pub fn show(&mut self, name: &str, pane: &PaneId) -> Shown {
        match self.by_name.get(name) {
            Some(other) if other != pane => Shown::AlreadyIn(other.clone()),
            _ => {
                self.by_name.insert(name.to_string(), pane.clone());
                Shown::Showing
            }
        }
    }

    /// `pane` no longer shows anything (it closed, or its tab detached).
    pub fn release(&mut self, pane: &PaneId) {
        self.by_name.retain(|_, p| p != pane);
    }

    /// The pane showing session `name`, if one does.
    pub fn pane_of(&self, name: &str) -> Option<&PaneId> {
        self.by_name.get(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> PaneId {
        PaneId::parse(text).unwrap()
    }

    #[test]
    fn a_session_is_shown_in_one_pane_at_most() {
        let (a, b) = (id("aaaaaaaa"), id("bbbbbbbb"));
        let mut shown = ShownSessions::default();
        assert_eq!(shown.show("demo/pane/aaaaaaaa", &a), Shown::Showing);
        // Showing it again in the same pane is fine (a reattach).
        assert_eq!(shown.show("demo/pane/aaaaaaaa", &a), Shown::Showing);
        // A second pane asking for it is pointed at the first.
        assert_eq!(shown.show("demo/pane/aaaaaaaa", &b), Shown::AlreadyIn(a.clone()));
        assert_eq!(shown.pane_of("demo/pane/aaaaaaaa"), Some(&a));
        // Once the first pane lets go, the second may show it.
        shown.release(&a);
        assert_eq!(shown.show("demo/pane/aaaaaaaa", &b), Shown::Showing);
    }

    #[test]
    fn nothing_under_a_name_is_gone_and_never_found() {
        let root = tempfile::tempdir().unwrap();
        match probe_pane(root.path(), "demo/pane/aaaaaaaa") {
            PaneProbe::Gone(ended) => {
                assert!(!ended.found);
                assert_eq!(ended, PaneEnded::default());
                assert!(!ended.exited_cleanly());
            }
            other => panic!("{other:?}"),
        }
    }

    /// A session directory that ran under `name` and ended as `exit` says.
    fn dead_session(root: &Path, id: &str, name: &str, launched_at: &str, exit: Option<&str>, final_txt: &str) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let meta = shelbi_client::Meta {
            id: id.into(),
            name: name.into(),
            argv: vec!["/bin/zsh".into()],
            cwd: "/tmp".into(),
            task: None,
            launched_at: launched_at.into(),
            protocol_version: shelbi_proto::PROTOCOL_VERSION,
            pid: 0,
            pane: Some(PaneMeta { kind: "shell".into(), dir: "/tmp".into() }),
        };
        std::fs::write(dir.join("meta.json"), meta.to_json().unwrap()).unwrap();
        if let Some(exit) = exit {
            std::fs::write(dir.join("exit.json"), exit).unwrap();
        }
        std::fs::write(dir.join("final.txt"), final_txt).unwrap();
    }

    #[test]
    fn a_gone_pane_reads_how_its_newest_session_ended() {
        let root = tempfile::tempdir().unwrap();
        let name = "demo/pane/aaaaaaaa";
        dead_session(
            root.path(),
            "old",
            name,
            "2026-12-01T00:00:00Z",
            Some(r#"{"code":0,"exited_at":"2026-12-01T00:00:01Z"}"#),
            "bye\n",
        );
        dead_session(
            root.path(),
            "new",
            name,
            "2026-12-02T00:00:00Z",
            Some(r#"{"code":1,"exited_at":"2026-12-02T00:00:01Z"}"#),
            "one\n\ntwo\nthree\nfour\nfive\nsix\nseven  \n\n",
        );
        let PaneProbe::Gone(ended) = probe_pane(root.path(), name) else { panic!("not gone") };
        assert!(ended.found);
        assert_eq!(ended.exit.as_ref().and_then(|e| e.code), Some(1), "the newest session's record");
        assert_eq!(ended.last_lines, ["two", "three", "four", "five", "six", "seven"]);
        assert!(!ended.exited_cleanly());
        assert_eq!(ended.pane.as_ref().map(|p| p.kind.as_str()), Some("shell"));

        // A clean exit nobody asked for closes a shell pane quietly; one a
        // quit ended doesn't count as clean.
        std::fs::remove_dir_all(root.path().join("new")).unwrap();
        let PaneProbe::Gone(ended) = probe_pane(root.path(), name) else { panic!("not gone") };
        assert!(ended.exited_cleanly());
        std::fs::write(root.path().join("old").join("kill-reason"), "quit").unwrap();
        let PaneProbe::Gone(ended) = probe_pane(root.path(), name) else { panic!("not gone") };
        assert!(!ended.exited_cleanly());
        assert!(ended.ended_by_quit());
    }

    #[test]
    fn an_ended_pane_says_how_it_ended() {
        let exit = |code: Option<i32>, signal: Option<i32>, reason: Option<&str>| ExitRecord {
            code,
            signal,
            exited_at: "2026-12-12T00:00:00Z".into(),
            reason: reason.map(str::to_string),
            sender_pid: None,
            sender: None,
        };
        let ended = |exit: Option<ExitRecord>, kill: Option<&str>, found: bool| PaneEnded {
            exit,
            kill_reason: kill.map(str::to_string),
            found,
            ..PaneEnded::default()
        };
        let cases = [
            (ended(Some(exit(Some(0), None, None)), Some("quit"), true), "ended when the project was quit"),
            (ended(Some(exit(Some(1), None, None)), None, true), "exited with status 1"),
            (ended(Some(exit(None, Some(9), None)), None, true), "killed by signal 9"),
            (ended(Some(exit(Some(1), None, Some(" out of memory "))), None, true), "out of memory"),
            (ended(None, None, true), "ended without saying how"),
            (ended(None, None, false), "not found"),
            (ended(None, Some("reap"), true), "ended (reap)"),
        ];
        for (ended, how) in cases {
            assert_eq!(ended.how(), how, "{ended:?}");
        }
    }

    #[test]
    fn an_attach_only_pane_never_spawns() {
        let root = tempfile::tempdir().unwrap();
        let c = PaneConnector::attach_only("demo/pane/aaaaaaaa").with_root(root.path().to_path_buf());
        match c.connect("demo", &SessionRef::Pane(id("aaaaaaaa"))) {
            Err(ConnectFailure::Message(m)) => assert!(m.contains("no live session"), "{m}"),
            Err(other) => panic!("{other:?}"),
            Ok(_) => panic!("connected"),
        }
        assert!(shelbi_client::list(root.path()).unwrap().is_empty(), "nothing was spawned");
    }

    #[test]
    fn an_ended_pane_spawns_nothing() {
        let root = tempfile::tempdir().unwrap();
        let c = PaneConnector::attach_or_spawn(
            "demo/pane/aaaaaaaa",
            PaneSpawn { cwd: "/".into(), argv: vec!["/bin/sh".into()], env: vec![], pane: None },
            PathBuf::from("/nonexistent/shelbi"),
            GridSize::new(80, 24),
        )
        .with_root(root.path().to_path_buf());
        c.end();
        match c.connect("demo", &SessionRef::Pane(id("aaaaaaaa"))) {
            Err(ConnectFailure::Message(m)) => assert_eq!(m, "The pane was closed."),
            Err(other) => panic!("{other:?}"),
            Ok(_) => panic!("connected"),
        }
    }
}
