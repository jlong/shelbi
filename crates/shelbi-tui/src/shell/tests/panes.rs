//! Split panes in the TUI (`sp-tui-split`, `Plans/split-panes.md`): every
//! key and mouse event goes in through the shell's own handlers, frames draw
//! through `draw_frame` into a test terminal, and each pane's session is a
//! real `shelbi __session` host running in this process under a throwaway
//! `SHELBI_HOME` (never the real hub). Only the launch is faked: a
//! [`FakeEnv`] says what program each pane runs. Restores
//! (`sp-tui-restore`) find those sessions by name the real way
//! ([`probe_pane`]), and keep the layout in the real `panes.json` under the
//! throwaway home.

use super::*;
use crate::shell::panes::{
    PaneEnv, PaneFacts, PaneHost, PaneLink, PaneView, CHOOSING_TEXT, PUMP_BUDGET, PUMP_TIME,
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::TestBackend;
use shelbi_app::panes::facts::{EditorFact, MenuFacts};
use shelbi_app::panes::launch::Availability;
use shelbi_app::panes::store;
use shelbi_app::panes::{LaunchKind, PaneContent, PaneId, PaneLaunch, SplitDir};
use shelbi_app::panes::Page;
use shelbi_app::session::{pane_activity, probe_pane, GridSize, PaneActivity, PaneProbe};
use shelbi_app::source::ProjectKey;
use shelbi_client::Connection;
use shelbi_proto::capability;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

// ----- the fake launch: real sessions, chosen programs ----------------------

/// What each pane runs, by kind: the next launch of a kind takes this argv.
#[derive(Default)]
struct Programs {
    by_kind: HashMap<&'static str, Vec<String>>,
}

fn kind_key(kind: &LaunchKind) -> &'static str {
    match kind {
        LaunchKind::Shell | LaunchKind::WorkspaceShell(_) => "shell",
        LaunchKind::Editor => "editor",
        LaunchKind::Runner(_) => "runner",
        LaunchKind::Agent(_) => "agent",
    }
}

/// A program that echoes nothing and reads its input raw: what a pane at a
/// prompt looks like, and one that prints `text` first.
fn cat_with(text: &str) -> Vec<String> {
    sh(&format!("stty raw -echo 2>/dev/null; printf '{text}'; exec cat"))
}

fn sh(script: &str) -> Vec<String> {
    vec![shelbi_core::platform::posix_shell().to_string_lossy().into_owned(), "-c".into(), script.into()]
}

struct Shared {
    home: PathBuf,
    programs: Mutex<Programs>,
    /// Every session spawned, for the cleanup.
    sockets: Mutex<Vec<PathBuf>>,
    ends: AtomicUsize,
    facts_reads: AtomicUsize,
}

#[derive(Clone)]
struct FakeEnv(Arc<Shared>);

impl FakeEnv {
    fn new(home: &Path) -> Self {
        let mut programs = Programs::default();
        for k in ["shell", "editor", "runner", "agent"] {
            programs.by_kind.insert(k, cat_with(""));
        }
        FakeEnv(Arc::new(Shared {
            home: home.to_path_buf(),
            programs: Mutex::new(programs),
            sockets: Mutex::new(Vec::new()),
            ends: AtomicUsize::new(0),
            facts_reads: AtomicUsize::new(0),
        }))
    }

    /// The next `kind` pane runs `argv`.
    fn runs(&self, kind: &'static str, argv: Vec<String>) {
        self.0.programs.lock().unwrap().by_kind.insert(kind, argv);
    }

    fn ends(&self) -> usize {
        self.0.ends.load(Ordering::SeqCst)
    }
}

impl PaneEnv for FakeEnv {
    fn facts(&self, _project: &str) -> Result<PaneFacts, String> {
        self.0.facts_reads.fetch_add(1, Ordering::SeqCst);
        Ok(PaneFacts {
            menu: MenuFacts {
                has_project: true,
                shell: Some("sh".into()),
                editor: EditorFact { detail: "Vim (default)".into(), available: Availability::Ready },
                runners: vec![],
                agents: vec![],
            },
            home: self.0.home.clone(),
            checkout: Some(self.0.home.clone()),
        })
    }

    fn link(&self, project: &str, id: &PaneId, launch: &PaneLaunch, size: GridSize, spawn: bool) -> Arc<dyn PaneLink> {
        let argv = self.0.programs.lock().unwrap().by_kind[kind_key(&launch.kind)].clone();
        Arc::new(FakeLink {
            shared: self.0.clone(),
            name: shelbi_app::session::pane_session_name(project, id),
            argv,
            size,
            spawn,
            sock: Mutex::new(None),
            ended: AtomicBool::new(false),
        })
    }

    fn probe(&self, project: &str, id: &PaneId) -> Result<PaneProbe, String> {
        let name = shelbi_app::session::pane_session_name(project, id);
        Ok(probe_pane(&self.0.home.join("sessions"), &name))
    }

    fn activity(&self, project: &str, id: &PaneId) -> PaneActivity {
        let name = shelbi_app::session::pane_session_name(project, id);
        pane_activity(&self.0.home.join("sessions"), &name)
    }

    fn layout_path(&self, project: &str) -> Option<PathBuf> {
        // The pane store's own path, under the rig's `SHELBI_HOME`.
        Some(store::path_for(&ProjectKey::local(project)).expect("the rig's home resolves"))
    }
}

struct FakeLink {
    shared: Arc<Shared>,
    name: String,
    argv: Vec<String>,
    size: GridSize,
    spawn: bool,
    sock: Mutex<Option<PathBuf>>,
    ended: AtomicBool,
}

impl FakeLink {
    fn socket(&self) -> Result<PathBuf, session::ConnectFailure> {
        let mut sock = self.sock.lock().unwrap();
        if let Some(s) = sock.as_ref() {
            return Ok(s.clone());
        }
        // Attach only: to the live session under the name, as
        // `PaneConnector::attach_only` does. (A spawning link always spawns,
        // so a test can relaunch a pane whose program still runs.)
        if !self.spawn {
            return match probe_pane(&self.shared.home.join("sessions"), &self.name) {
                PaneProbe::Live(live) => {
                    *sock = Some(live.sock.clone());
                    Ok(live.sock)
                }
                _ => Err(session::ConnectFailure::Message(format!("no live session `{}`", self.name))),
            };
        }
        let path = spawn_session(&self.shared.home, &self.name, self.argv.clone(), self.size);
        self.shared.sockets.lock().unwrap().push(path.clone());
        *sock = Some(path.clone());
        Ok(path)
    }
}

impl session::Connector for FakeLink {
    fn connect(&self, _p: &str, _t: &SessionRef) -> Result<session::Connected, session::ConnectFailure> {
        if self.ended.load(Ordering::SeqCst) {
            return Err(session::ConnectFailure::Message("closed".into()));
        }
        let sock = self.socket()?;
        let (conn, events) = Connection::open(&sock, None, capability::ALL).map_err(|e| match &e {
            // The socket's file is there a moment before the session listens
            // on it: still starting, as `PaneConnector` has it.
            shelbi_client::ClientError::Io(io) if self.spawn && io.kind() == std::io::ErrorKind::ConnectionRefused => {
                session::ConnectFailure::Starting(e.to_string())
            }
            _ => session::ConnectFailure::Message(e.to_string()),
        })?;
        let size = match conn.info() {
            Ok(info) => GridSize::new(info.cols.max(1), info.rows.max(1)),
            Err(_) => self.size,
        };
        conn.attach(None).map_err(|e| session::ConnectFailure::Message(e.to_string()))?;
        Ok(session::Connected { conn, events, size, runner: None })
    }
}

impl PaneLink for FakeLink {
    fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        self.shared.ends.fetch_add(1, Ordering::SeqCst);
        // By its name, as `PaneConnector::end` does, when it never attached.
        let found = || match probe_pane(&self.shared.home.join("sessions"), &self.name) {
            PaneProbe::Live(live) => Some(live.sock),
            _ => None,
        };
        let sock = self.sock.lock().unwrap().clone().or_else(found);
        if let Some(sock) = sock {
            if let Ok((conn, _)) = Connection::open(&sock, None, capability::ALL) {
                let _ = conn.kill(Some(shelbi_core::platform::signal::SIGHUP));
            }
        }
    }
}

/// A real session host running `argv`, on a thread in this process (as
/// `session.rs`'s `spawn_cat_session`). The caller holds `ENV_LOCK` with
/// `SHELBI_HOME` at `home`.
fn spawn_session(home: &Path, name: &str, argv: Vec<String>, size: GridSize) -> PathBuf {
    use shelbi_session::layout::SessionPaths;
    use shelbi_session::RunArgs;
    let id = shelbi_session::layout::derive_id_now(name);
    let paths = SessionPaths::new(&home.join("sessions"), &id);
    let args = RunArgs {
        colors: None,
        env: Vec::new(),
        pane: None,
        id,
        name: name.to_string(),
        cwd: std::env::temp_dir(),
        cols: size.cols.max(1),
        rows: size.rows.max(1),
        task: None,
        raw_output_log: false,
        child_argv: argv,
        manage_daemon: false,
    };
    std::thread::spawn(move || shelbi_session::run(args));
    let sock = paths.sock();
    for _ in 0..3000 {
        if sock.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(sock.exists(), "the pane's session socket should appear");
    sock
}

// ----- the rig ---------------------------------------------------------------

/// A shell with panes on a fake launch, its throwaway home, and a test
/// terminal. Dropping it kills every session it spawned.
struct Rig {
    st: ShellState,
    term: Terminal<TestBackend>,
    env: FakeEnv,
    _home: tempfile::TempDir,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        for sock in self.env.0.sockets.lock().unwrap().iter() {
            if let Ok((conn, _)) = Connection::open(sock, None, capability::ALL) {
                let _ = conn.kill(Some(shelbi_core::platform::signal::SIGKILL));
            }
        }
        std::env::remove_var("SHELBI_HOME");
    }
}

impl Rig {
    fn new(cols: u16, rows: u16) -> Self {
        let lock = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("SHELBI_HOME", home.path());
        let env = FakeEnv::new(home.path());
        let mut st = test_state();
        st.panes = PaneHost::new("proj", Arc::new(env.clone()));
        // As the TUI's startup does: the project's saved layout (none yet).
        st.panes.open();
        let term = Terminal::new(TestBackend::new(cols, rows)).unwrap();
        let mut rig = Rig { st, term, env, _home: home, _lock: lock };
        rig.draw();
        rig
    }

    fn draw(&mut self) {
        draw_frame(&mut self.term, &mut self.st).unwrap();
    }

    /// One turn of the run loop: the panes' output and state, then a frame.
    fn tick(&mut self) {
        let mut ring = false;
        self.st.poll_panes(&mut ring);
        self.draw();
    }

    /// Tick until `done`, up to 30s.
    fn until(&mut self, what: &str, done: impl FnMut(&mut Rig) -> bool) {
        self.until_within(Duration::from_secs(30), what, done);
    }

    /// Tick until `done`, up to `limit`.
    fn until_within(&mut self, limit: Duration, what: &str, mut done: impl FnMut(&mut Rig) -> bool) {
        let deadline = Instant::now() + limit;
        loop {
            self.tick();
            if done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}\n{}", self.screen());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn key(&mut self, k: KeyEvent) {
        self.st.handle_event(Event::Key(k));
        self.draw();
    }

    fn alt(&mut self, c: char) {
        self.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));
    }

    fn mouse(&mut self, m: MouseEvent) {
        self.st.handle_event(Event::Mouse(m));
        self.draw();
    }

    fn screen(&self) -> String {
        let buf = self.term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn row(&self, y: u16) -> String {
        let buf = self.term.backend().buffer();
        (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
    }

    fn focused(&self) -> PaneId {
        self.st.panes.focused().clone()
    }

    /// Quit the TUI: the layout is saved and every pane detaches (their
    /// sessions keep running). [`Self::open`] is the reopen.
    fn quit(&mut self) {
        self.st.panes.flush();
        let old = std::mem::replace(&mut self.st.panes, PaneHost::new("proj", Arc::new(self.env.clone())));
        drop(old);
        self.draw();
    }

    /// Open the TUI again on the project's saved layout.
    fn open(&mut self) {
        self.st.panes.open();
        self.draw();
    }

    /// The live session behind pane `id`.
    fn session_of(&self, id: &PaneId) -> Option<shelbi_client::DiscoveredSession> {
        let name = shelbi_app::session::pane_session_name("proj", id);
        match probe_pane(&self.env.0.home.join("sessions"), &name) {
            PaneProbe::Live(live) => Some(live),
            _ => None,
        }
    }

    /// Wait for pane `id`'s session to be gone, its exit written.
    fn until_gone(&mut self, id: &PaneId) {
        let name = shelbi_app::session::pane_session_name("proj", id);
        let sessions = self.env.0.home.join("sessions");
        let deadline = Instant::now() + Duration::from_secs(30);
        while !matches!(probe_pane(&sessions, &name), PaneProbe::Gone(_)) {
            assert!(Instant::now() < deadline, "pane {id}'s session never ended");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn layout_file(&self) -> PathBuf {
        self.env.layout_path("proj").expect("the rig's home resolves")
    }

    /// Every pane live, as the poll sees it.
    fn all_live(&mut self) -> bool {
        self.st
            .panes
            .layout()
            .panes()
            .filter(|(_, c)| matches!(c, PaneContent::Session(_)))
            .all(|(id, _)| self.view(id) == Some(PaneView::Live))
    }

    fn rect(&self, id: &PaneId) -> Rect {
        let r = self.st.panes.laid().solved.rect(id).expect("the pane is laid out");
        Rect::new(r.x, r.y, r.w, r.h)
    }

    fn view(&self, id: &PaneId) -> Option<PaneView> {
        self.st.panes.view(id)
    }

    fn palette_open(&self) -> bool {
        matches!(self.st.overlay, Some(ActiveOverlay::Palette(_)))
    }

    /// Split the focused pane by its key, and wait for the load menu.
    fn split(&mut self, how: SplitDir) -> PaneId {
        let before = self.st.panes.layout().len();
        self.alt(if how == SplitDir::Right { '\\' } else { '-' });
        assert_eq!(self.st.panes.layout().len(), before + 1, "the split happened\n{}", self.screen());
        let id = self.focused();
        self.until("the load menu", |r| r.palette_open());
        assert_eq!(self.st.panes.menu_for(), Some(&id));
        id
    }

    /// Split, pick `kind`'s row by Return on the top row (Shell) or by the
    /// pick event, and wait for the pane to go live.
    fn split_and_load(&mut self, how: SplitDir, kind: LaunchKind) -> PaneId {
        let id = self.split(how);
        if kind == LaunchKind::Shell {
            // The load menu's top row is Shell: Return picks it.
            self.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        } else {
            self.st.apply_overlay_event(OverlayEvent::LoadPane(kind));
        }
        assert!(!self.palette_open());
        self.until("the pane to go live", |r| r.view(&id) == Some(PaneView::Live));
        id
    }

    /// Run the palette row `id` as a user does: open the palette, type
    /// `title`, walk the selection down to it, and press Return.
    fn palette_run(&mut self, title: &str, id: &str) {
        self.key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        assert!(self.palette_open(), "the palette opens");
        for c in title.chars() {
            let mods = if c.is_uppercase() { KeyModifiers::SHIFT } else { KeyModifiers::NONE };
            self.key(KeyEvent::new(KeyCode::Char(c), mods));
        }
        loop {
            let Some(ActiveOverlay::Palette(p)) = &self.st.overlay else { panic!("the palette stays open") };
            let at = p
                .results()
                .iter()
                .position(|(e, _)| e.id == id)
                .unwrap_or_else(|| panic!("typing {title:?} finds {id}\n{}", self.screen()));
            if p.selected() == at {
                break;
            }
            assert!(p.selected() < at);
            self.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        self.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    }

    /// Type `text` into the focused pane.
    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            self.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
    }

    fn pane_text(&mut self, id: &PaneId) -> String {
        let r = self.rect(id);
        let buf = self.term.backend().buffer();
        let mut out = String::new();
        for y in r.top()..r.bottom() {
            for x in r.left()..r.right() {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }
}

fn press(col: u16, row: u16) -> MouseEvent {
    MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: col, row, modifiers: KeyModifiers::NONE }
}

fn drag(col: u16, row: u16) -> MouseEvent {
    MouseEvent { kind: MouseEventKind::Drag(MouseButton::Left), column: col, row, modifiers: KeyModifiers::NONE }
}

fn release(col: u16, row: u16) -> MouseEvent {
    MouseEvent { kind: MouseEventKind::Up(MouseButton::Left), column: col, row, modifiers: KeyModifiers::NONE }
}

fn centre(r: Rect) -> (u16, u16) {
    (r.x + r.width / 2, r.y + r.height / 2)
}

// ----- one pane ----------------------------------------------------------------

/// The layout pass with one pane lays out exactly what it did before panes:
/// the main pane is the whole area right of the sidebar, no divider, no band.
#[test]
fn one_pane_draws_exactly_as_before() {
    let mut st = test_state();
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    draw_frame(&mut term, &mut st).unwrap();
    let full = Rect::new(0, 0, 120, 40);
    let laid = ShellLayout::new(full, false, st.sidebar_width());
    let (sidebar, main) = layout(full, shelbi_app::nav::clamp_sidebar_width(st.sidebar_width(), 120));
    assert_eq!((laid.sidebar, laid.main, laid.split), (sidebar, main, main));
    assert!(laid.panes.solved.dividers.is_empty() && laid.panes.band.is_none());
    assert_eq!(st.main_rect, main);
    // The frame is the golden one the shell drew before panes existed
    // (`tests/snapshots/one_pane.txt`, cut from the commit before
    // `sp-tui-split`): every cell's symbol and style.
    let drawn = snapshot(term.backend().buffer());
    let golden = include_str!("snapshots/one_pane.txt");
    assert!(drawn == golden, "one pane draws differently from before:\n{drawn}");
}

/// Every cell of `buf`: its symbol, and its style where it has one.
pub(super) fn snapshot(buf: &ratatui::buffer::Buffer) -> String {
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    let mut last = None;
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let c = &buf[(x, y)];
            let style = (c.fg, c.bg, c.modifier);
            if last != Some(style) {
                out.push_str(&format!("{x},{y}: {:?} {:?} {:?}\n", c.fg, c.bg, c.modifier));
                last = Some(style);
            }
        }
    }
    out
}

// ----- the round trip ----------------------------------------------------------

/// Split, load, focus, resize and close, all by keys.
#[test]
fn a_split_load_focus_resize_close_round_trip_by_keys() {
    let mut r = Rig::new(160, 40);
    let main = r.focused();
    let shell = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    assert_ne!(shell, main);
    assert_eq!(r.focused(), shell);
    // The divider is drawn, the focused pane's edge in the accent color.
    let div = r.st.panes.laid().solved.dividers[0].rect;
    let cell = &r.term.backend().buffer()[(div.x, div.y + 1)];
    assert_eq!(cell.symbol(), "│");
    assert_eq!(cell.fg, palette().divider_active);
    // What's typed reaches the pane's program, not the main view.
    r.type_text("hello-pane");
    r.until("the echo", |r| r.pane_text(&shell).contains("hello-pane"));
    // Alt+h focuses the main pane; Alt+l comes back.
    r.alt('h');
    assert_eq!(r.focused(), main);
    r.alt('l');
    assert_eq!(r.focused(), shell);
    // Alt+Shift+← grows the focused pane leftward... the divider moves left.
    let before = r.rect(&shell);
    r.key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT | KeyModifiers::SHIFT));
    let after = r.rect(&shell);
    assert!(after.x < before.x && after.width > before.width, "{before:?} -> {after:?}");
    // Zoom and back: the band says so while zoomed.
    r.alt('m');
    assert_eq!(r.rect(&shell).width, r.st.split_rect.width);
    assert!(r.row(39).contains("[Z 2]"), "{}", r.row(39));
    r.alt('m');
    // Equalize puts the divider back in the middle.
    r.alt('=');
    let eq = r.rect(&shell);
    assert!((eq.width as i32 - r.rect(&main).width as i32).abs() <= 1, "{eq:?}");
    // Alt+w at a prompt closes at once, ends the session, and focus goes back.
    r.alt('w');
    assert_eq!(r.st.panes.layout().len(), 1);
    assert_eq!(r.focused(), main);
    r.until("the session's end", |r| r.env.ends() == 1);
    assert_eq!(r.st.main_rect, r.st.split_rect);
}

// ----- Ctrl+H, J, K and L (`ctrl-hjkl-panes`) ---------------------------------

/// A program that shows every byte it reads, in hex (`[0a]`): what reached
/// it, and that nothing else did.
fn hex_echo() -> Vec<String> {
    sh(r#"stty raw -echo 2>/dev/null; printf 'ready'; while :; do c=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n'); printf '[%s]' "$c"; done"#)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

/// The task's drawing, by its keys: the main pane A, then B over C on the
/// right.
///
/// ```text
/// ┌─────────┬─────┬─────┐
/// │         │     │  B  │   From C:  Ctrl+K -> B, Ctrl+H -> A
/// │ sidebar │  A  ├─────┤   From A:  Ctrl+H -> sidebar, Ctrl+L -> the more recent
/// │         │     │  C  │   From the sidebar:  Ctrl+L -> the pane last focused
/// └─────────┴─────┴─────┘
/// ```
#[test]
fn ctrl_hjkl_walk_the_panes_with_the_sidebar_leftmost() {
    let mut r = Rig::new(160, 40);
    r.env.runs("shell", hex_echo());
    let a = r.focused();
    let b = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.until("B's program", |r| r.pane_text(&b).contains("ready"));
    // Side by side only: Ctrl+J and Ctrl+K are the program's, unchanged.
    r.key(ctrl('j'));
    r.key(ctrl('k'));
    assert_eq!(r.focused(), b);
    r.until("B got Ctrl+J and Ctrl+K", |r| r.pane_text(&b).contains("[0a][0b]"));

    let c = r.split_and_load(SplitDir::Down, LaunchKind::Shell);
    r.until("C's program", |r| r.pane_text(&c).contains("ready"));
    assert_eq!(r.focused(), c);
    // The bottom of the stack: Ctrl+J does nothing and sends nothing.
    r.key(ctrl('j'));
    assert_eq!(r.focused(), c);
    // From C: Ctrl+K to B, where Ctrl+K at the top does nothing either.
    r.key(ctrl('k'));
    assert_eq!(r.focused(), b);
    r.key(ctrl('k'));
    assert_eq!(r.focused(), b);
    r.key(ctrl('j'));
    assert_eq!(r.focused(), c);
    // Enter and Backspace reach the program, and move nothing.
    r.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    r.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    r.type_text("x");
    assert_eq!(r.focused(), c);
    r.until("C got Enter, Backspace and x", |r| r.pane_text(&c).contains("[0d][7f][78]"));
    assert!(!r.pane_text(&c).contains("[0a]"), "no Ctrl+J reached C\n{}", r.pane_text(&c));
    assert!(!r.pane_text(&b).contains("[0b][0b]"), "no Ctrl+K reached B after the split");
    // Ctrl+L at the right edge keeps focus.
    r.key(ctrl('l'));
    assert_eq!(r.focused(), c);
    assert_eq!(r.st.client.focus(), Focus::Main);

    // From C: Ctrl+H to A.
    r.key(ctrl('h'));
    assert_eq!(r.focused(), a);
    // From A: Ctrl+H to the sidebar; the layout keeps A.
    r.key(ctrl('h'));
    assert_eq!(r.st.client.focus(), Focus::Sidebar);
    assert_eq!(r.focused(), a);
    // From the sidebar Ctrl+J and Ctrl+K are the sidebar's, as before.
    r.key(ctrl('j'));
    r.key(ctrl('k'));
    assert_eq!(r.st.client.focus(), Focus::Sidebar);
    // Ctrl+L: back to A, then on to C (more recent than B).
    r.key(ctrl('l'));
    assert_eq!((r.st.client.focus(), r.focused()), (Focus::Main, a.clone()));
    r.key(ctrl('l'));
    assert_eq!(r.focused(), c);
    // Once B was the last there, B.
    r.key(ctrl('k'));
    r.key(ctrl('h'));
    assert_eq!(r.focused(), a);
    r.key(ctrl('l'));
    assert_eq!(r.focused(), b);
    // From B, to the sidebar and back: the pane last focused.
    r.key(ctrl('h'));
    r.key(ctrl('h'));
    assert_eq!(r.st.client.focus(), Focus::Sidebar);
    r.key(ctrl('l'));
    assert_eq!(r.focused(), a, "A was focused last on the way out");
    // The focused pane's edges carry the accent: C's, after Ctrl+L Ctrl+J.
    r.key(ctrl('l'));
    r.key(ctrl('j'));
    assert_eq!(r.focused(), c);
    let rc = r.rect(&c);
    let edge = &r.term.backend().buffer()[(rc.x - 1, rc.y + 1)];
    assert_eq!(edge.fg, palette().divider_active, "C's left edge");
    let rb = r.rect(&b);
    let off = &r.term.backend().buffer()[(rb.x - 1, rb.y + 1)];
    assert_ne!(off.fg, palette().divider_active, "B's left edge isn't");
}

/// While a review or workspace is open, its panel holds the sidebar's
/// column: Ctrl+H steps from a split pane to the main pane (its interface),
/// then to the panel; Ctrl+L comes back. With its content not live, the
/// main pane can't take the keys, so Ctrl+L from the panel goes on to the
/// pane beside it.
#[test]
fn ctrl_h_and_l_step_through_the_panes_then_the_panel() {
    for review in [true, false] {
        let mut r = Rig::new(160, 40);
        if review {
            r.st.main_view = MainView::Review("t-1".into());
            r.st.review = Some(ReviewInterface::new(
                "proj",
                r.st.connector.clone(),
                "t-1",
                "review-1",
                "/wt",
                "Vim",
                true,
                None,
            ));
        } else {
            r.st.main_view = MainView::Workspace("alpha".into());
            r.st.workspace = Some(WorkspaceInterface::new(
                "proj",
                r.st.connector.clone(),
                "alpha",
                "/wt/alpha",
                "Vim",
                "Developer",
                crate::shell::default_ws_status(),
                None,
            ));
        }
        r.st.client.focus_main();
        r.draw();
        let main = r.focused();
        // A pane beside the interface, left choosing (no session).
        let x = r.split(SplitDir::Right);
        r.st.overlay = None;
        r.draw();
        let panel = |r: &Rig| {
            if review {
                !r.st.review.as_ref().unwrap().content_focused()
            } else {
                !r.st.workspace.as_ref().unwrap().content_focused()
            }
        };
        // Ctrl+H: the main pane first, not straight to the panel.
        r.key(ctrl('h'));
        assert_eq!(r.focused(), main, "review={review}");
        r.key(ctrl('h'));
        assert_eq!(r.focused(), main);
        assert!(panel(&r));
        assert_eq!(r.st.client.focus(), Focus::Main, "never out to the nav sidebar");
        // Ctrl+L: through the main pane, whose content isn't live, to X.
        r.key(ctrl('l'));
        assert_eq!(r.focused(), x, "review={review}");
        // Ctrl+J and Ctrl+K: side by side, nothing to take.
        r.key(ctrl('j'));
        assert_eq!(r.focused(), x);
    }
}

/// The palette's pane rows (`sp-commands`) run through the same pane host as
/// the pane keys: Split Right splits and opens the load menu, and Focus Pane
/// Left, Zoom Pane, Unzoom Pane and Close Pane each act on the layout. The
/// TUI's half of `split_right_reaches_both_clients_pane_hosts`.
#[test]
fn split_right_from_the_palette_reaches_the_pane_host() {
    let mut r = Rig::new(160, 40);
    let main = r.focused();
    // One pane: only the splits are listed.
    r.palette_run("Split Right", "pane:split-right");
    assert_eq!(r.st.panes.layout().len(), 2, "the split happened\n{}", r.screen());
    let shell = r.focused();
    assert_ne!(shell, main);
    r.until("the load menu", |r| r.palette_open());
    assert_eq!(r.st.panes.menu_for(), Some(&shell));
    r.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    r.until("the pane to go live", |r| r.view(&shell) == Some(PaneView::Live));
    // The row shows the pane key that does the same.
    r.key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
    let Some(ActiveOverlay::Palette(p)) = &r.st.overlay else { panic!("the palette opens") };
    let split = p.results().into_iter().map(|(e, _)| e).find(|e| e.id == "pane:split-right").unwrap();
    assert!(split.shortcut.as_deref().is_some_and(|s| s.contains('\\')), "{split:?}");
    r.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    // Two panes: focus, zoom and close are listed and reach the host.
    r.palette_run("Focus Pane Left", "pane:focus-left");
    assert_eq!(r.focused(), main);
    r.palette_run("Focus Next Pane", "pane:focus-next");
    assert_eq!(r.focused(), shell);
    r.palette_run("Zoom Pane", "pane:zoom");
    assert_eq!(r.st.panes.layout().zoomed(), Some(&shell));
    r.palette_run("Unzoom Pane", "pane:zoom");
    assert_eq!(r.st.panes.layout().zoomed(), None);
    r.palette_run("Close Pane", "pane:close");
    assert_eq!(r.st.panes.layout().len(), 1);
    assert_eq!(r.focused(), main);
    r.until("the session's end", |r| r.env.ends() == 1);
}

/// The same round trip by the mouse: a click focuses, a divider drag
/// resizes, a double-click equalizes, the ended card's Close closes.
#[test]
fn a_split_load_focus_resize_close_round_trip_by_mouse() {
    let mut r = Rig::new(160, 40);
    let main = r.focused();
    let shell = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    // A click in the main pane focuses it.
    let (mx, my) = centre(r.rect(&main));
    r.mouse(press(mx, my));
    r.mouse(release(mx, my));
    assert_eq!(r.focused(), main);
    // A click in the shell focuses it, and doesn't reach its program.
    let (sx, sy) = centre(r.rect(&shell));
    r.mouse(press(sx, sy));
    assert_eq!(r.focused(), shell);
    r.mouse(release(sx, sy));
    // Dragging the divider resizes both sides.
    let div = r.st.panes.laid().solved.dividers[0].rect;
    let before = r.rect(&shell);
    r.mouse(press(div.x, div.y + 2));
    r.mouse(drag(div.x - 10, div.y + 2));
    r.mouse(release(div.x - 10, div.y + 2));
    let after = r.rect(&shell);
    assert_eq!(after.x + 10, before.x, "{before:?} -> {after:?}");
    // A double-click on the divider equalizes the split.
    let div = r.st.panes.laid().solved.dividers[0].rect;
    r.mouse(press(div.x, div.y + 2));
    r.mouse(release(div.x, div.y + 2));
    r.mouse(press(div.x, div.y + 2));
    r.mouse(release(div.x, div.y + 2));
    let eq = r.rect(&shell);
    assert!((eq.width as i32 - r.rect(&main).width as i32).abs() <= 1, "{eq:?}");
    // The program fails: its card's Close Pane button closes the pane.
    r.env.runs("shell", sh("echo gone; exit 4"));
    r.st.panes.relaunch(&shell);
    r.until("the ended card", |r| matches!(r.view(&shell), Some(PaneView::Ended(_))));
    let rect = r.rect(&shell);
    let in_pane = |r: &Rig, y: u16| -> String {
        let buf = r.term.backend().buffer();
        (rect.left()..rect.right()).map(|x| buf[(x, y)].symbol()).collect()
    };
    let row = (rect.top()..rect.bottom()).find(|y| in_pane(&r, *y).contains("[ Close Pane ]")).expect("the card's buttons");
    let col = rect.x + in_pane(&r, row).find("[ Close Pane ]").unwrap() as u16 + 2;
    r.mouse(press(col, row));
    r.mouse(release(col, row));
    assert_eq!(r.st.panes.layout().len(), 1, "{}", r.screen());
    assert_eq!(r.focused(), main);
}

// ----- exits (catalog rows 1-3) -------------------------------------------------

/// Row 1: a shell that exits cleanly closes its pane, and focus goes back.
#[test]
fn exiting_a_shell_closes_its_pane() {
    let mut r = Rig::new(160, 40);
    r.st.panes.set_quick_exit(Duration::ZERO);
    // The shell exits 0 on the first key it reads.
    r.env.runs("shell", sh("stty raw -echo 2>/dev/null; printf ready; head -c 1 >/dev/null; exit 0"));
    let main = r.focused();
    let shell = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.until("the prompt", |r| r.pane_text(&shell).contains("ready"));
    r.type_text("x");
    r.until("the pane to close", |r| r.st.panes.layout().len() == 1);
    assert_eq!(r.focused(), main);
    assert!(r.st.panes.layout().pane(&shell).is_none());
}

/// Row 2: a program that fails keeps its pane, with its last lines, how it
/// ended, and Relaunch / Close Pane; Return relaunches it.
#[test]
fn a_failed_pane_keeps_its_last_lines_and_offers_relaunch() {
    let mut r = Rig::new(160, 40);
    r.st.panes.set_quick_exit(Duration::ZERO);
    r.env.runs("shell", sh("echo first-line; echo boom-line; sleep 0.2; exit 3"));
    let shell = r.split(SplitDir::Right);
    r.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    r.until("the ended card", |r| matches!(r.view(&shell), Some(PaneView::Ended(_))));
    let Some(PaneView::Ended(ended)) = r.view(&shell) else { unreachable!() };
    assert_eq!(ended.how, "exited with status 3");
    assert!(ended.lines.iter().any(|l| l.contains("boom-line")), "{:?}", ended.lines);
    let text = r.pane_text(&shell);
    for want in ["Shell in", "exited with status 3", "boom-line", "[ Relaunch ]", "[ Close Pane ]"] {
        assert!(text.contains(want), "the card shows {want}:\n{text}");
    }
    // Return relaunches: a fresh session, live again.
    r.env.runs("shell", cat_with("again"));
    r.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    r.until("the relaunch", |r| r.view(&shell) == Some(PaneView::Live) && r.pane_text(&shell).contains("again"));
}

/// Row 3: an agent that exits at once, even cleanly, keeps its pane with the
/// reason; nothing restarts it.
#[test]
fn an_agent_that_exits_at_once_keeps_its_pane_with_the_reason() {
    let mut r = Rig::new(160, 40);
    r.env.runs("agent", sh("echo 'agent: no API key'; exit 0"));
    let agent = r.split(SplitDir::Right);
    r.st.apply_overlay_event(OverlayEvent::LoadPane(LaunchKind::Agent("dev".into())));
    r.until("the ended card", |r| matches!(r.view(&agent), Some(PaneView::Ended(_))));
    let Some(PaneView::Ended(ended)) = r.view(&agent) else { unreachable!() };
    assert_eq!(ended.how, "exited with status 0");
    assert!(ended.lines.iter().any(|l| l.contains("no API key")), "{:?}", ended.lines);
    // A shell that exits cleanly within the quick-exit window stays too.
    r.env.runs("shell", sh("exit 0"));
    let shell = r.split(SplitDir::Down);
    r.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    r.until("the shell's card", |r| matches!(r.view(&shell), Some(PaneView::Ended(_))));
    for _ in 0..20 {
        r.tick();
    }
    assert_eq!(r.st.panes.layout().len(), 3, "no pane closed and nothing restarted");
    assert!(matches!(r.view(&agent), Some(PaneView::Ended(_))));
}

// ----- the load menu (rows 19, 20) ------------------------------------------------

/// Row 20: a menu closed without a pick leaves its pane choosing, with the
/// placeholder; Return or a click reopens the menu.
#[test]
fn a_pane_left_choosing_offers_its_menu_again() {
    let mut r = Rig::new(160, 40);
    let id = r.split(SplitDir::Right);
    r.st.apply_overlay_event(OverlayEvent::Close);
    r.draw();
    assert!(!r.palette_open());
    assert_eq!(r.view(&id), Some(PaneView::Choosing));
    let shown = r.pane_text(&id).split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(shown.contains(CHOOSING_TEXT), "{}", r.screen());
    // Return on the placeholder reopens it.
    r.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(r.palette_open());
    assert_eq!(r.st.panes.menu_for(), Some(&id));
    r.st.apply_overlay_event(OverlayEvent::Close);
    // So does a click on the pane, once focused.
    let (x, y) = centre(r.rect(&id));
    r.mouse(press(x, y));
    r.mouse(release(x, y));
    assert!(r.palette_open());
    // Esc at the menu's top opens a shell (row 19).
    r.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!r.palette_open());
    assert!(matches!(r.st.panes.layout().pane(&id), Some(PaneContent::Session(l)) if l.kind == LaunchKind::Shell));
    // The facts were read once, off the UI thread, and kept.
    assert_eq!(r.env.0.facts_reads.load(Ordering::SeqCst), 1);
}

// ----- refusals (rows 21, 26, 27) -------------------------------------------------

/// Row 21: a split with no room, and the seventeenth pane, are refused with
/// the reason; the layout doesn't change.
#[test]
fn splitting_past_the_minimum_size_is_refused() {
    let mut r = Rig::new(70, 20);
    let before = r.st.panes.layout().clone();
    r.alt('\\');
    assert_eq!(r.st.panes.layout(), &before);
    assert!(r.screen().contains("No room to split"), "{}", r.screen());
}

#[test]
fn the_seventeenth_pane_is_refused() {
    let mut r = Rig::new(400, 200);
    for i in 0..15 {
        let how = if i % 2 == 0 { SplitDir::Right } else { SplitDir::Down };
        r.st.panes.split(how, std::env::temp_dir()).unwrap();
        r.draw();
    }
    assert_eq!(r.st.panes.layout().len(), 16);
    let before = r.st.panes.layout().clone();
    r.alt('\\');
    assert_eq!(r.st.panes.layout(), &before);
    assert!(r.st.status.as_deref().is_some_and(|s| s.contains("16")), "{:?}", r.st.status);
}

/// Row 26: Close on an editor, a runner, an agent, or a shell running a
/// full-screen program asks first; a shell at its prompt closes at once.
#[test]
fn closing_a_busy_pane_asks_first() {
    let mut r = Rig::new(200, 50);
    let editor = r.split_and_load(SplitDir::Right, LaunchKind::Editor);
    r.alt('w');
    assert!(r.st.panes.layout().pane(&editor).is_some(), "an editor asks first");
    assert!(r.st.status.as_deref().is_some_and(|s| s.contains("is running")), "{:?}", r.st.status);
    // The second press closes it.
    r.alt('w');
    assert!(r.st.panes.layout().pane(&editor).is_none());
    // A shell with a full-screen program in front asks too. (Unix only: a
    // ConPTY keeps the alternate screen inside conhost and never passes
    // `ESC[?1049h` through, so the pane can't see it.)
    #[cfg(unix)]
    {
        r.env.runs("shell", sh("stty raw -echo 2>/dev/null; printf '\\033[?1049hfullscreen'; exec cat"));
        let busy = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
        r.until("the alt screen", |r| r.st.panes.terminal_mut(&busy).is_some_and(|p| p.on_alt_screen()));
        let now = Instant::now();
        assert!(matches!(r.st.panes.close_focused(now), crate::shell::panes::CloseStep::Confirm(_)));
        // Any other key forgets the first press.
        r.type_text("q");
        r.alt('w');
        assert!(r.st.panes.layout().pane(&busy).is_some(), "the first press was forgotten");
        r.alt('w');
        assert!(r.st.panes.layout().pane(&busy).is_none());
    }
    // A shell at its prompt closes at once.
    r.env.runs("shell", cat_with("$ "));
    let idle = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.alt('w');
    assert!(r.st.panes.layout().pane(&idle).is_none());
}

/// Row 27: the main pane never closes.
#[test]
fn the_main_pane_is_never_closed() {
    let mut r = Rig::new(160, 40);
    r.alt('w');
    assert_eq!(r.st.status.as_deref(), Some("The project view stays; zoom a pane to hide it"));
    let _shell = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.alt('h');
    r.alt('w');
    assert_eq!(r.st.panes.layout().len(), 2);
    assert_eq!(r.st.status.as_deref(), Some("The project view stays; zoom a pane to hide it"));
}

// ----- the window (row 22) --------------------------------------------------------

/// Row 22: a window too small for the layout shows the focused pane with the
/// band; the weights don't change, and growing brings the layout back.
#[test]
fn a_window_too_small_for_its_layout_shows_the_focused_pane_only() {
    let mut r = Rig::new(200, 50);
    for how in [SplitDir::Right, SplitDir::Down, SplitDir::Right] {
        r.st.panes.split(how, std::env::temp_dir()).unwrap();
        r.draw();
    }
    let layout = r.st.panes.layout().clone();
    let focused = r.focused();
    r.term.backend_mut().resize(80, 20);
    r.draw();
    assert!(r.st.panes.laid().solved.squeezed);
    assert_eq!(r.st.panes.laid().solved.panes.len(), 1);
    assert_eq!(r.st.panes.laid().solved.panes[0].0, focused);
    assert!(r.row(19).contains("[squeezed 4] Window too small for 4 panes"), "{}", r.row(19));
    assert_eq!(r.st.panes.layout(), &layout, "weights unchanged");
    r.term.backend_mut().resize(200, 50);
    r.draw();
    assert!(!r.st.panes.laid().solved.squeezed);
    assert_eq!(r.st.panes.laid().solved.panes.len(), 4);
}

// ----- one session, one pane (row 25) ---------------------------------------------

/// Row 25: a session another pane already shows isn't shown twice: that
/// pane takes focus.
#[test]
fn a_session_is_shown_in_one_pane_at_most() {
    let mut r = Rig::new(160, 40);
    let first = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    let second = r.split(SplitDir::Down);
    r.st.apply_overlay_event(OverlayEvent::Close);
    assert_eq!(r.focused(), second);
    let launch = PaneLaunch { kind: LaunchKind::Shell, dir: std::env::temp_dir() };
    let link = PaneEnv::link(&r.env, "proj", &first, &launch, GridSize::new(80, 24), false);
    let shown = r.st.panes.show_session(&second, SessionRef::Pane(first.clone()), link, launch);
    assert!(!shown);
    assert_eq!(r.focused(), first);
    assert_eq!(r.view(&second), Some(PaneView::Choosing));
}

// ----- focus, paste, copy, search ------------------------------------------------

/// A paste goes to the focused pane's program, and focus events follow the
/// pane focus.
#[test]
fn a_paste_reaches_the_focused_pane() {
    let mut r = Rig::new(160, 40);
    let shell = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.st.handle_event(Event::Paste("pasted-text".into()));
    r.until("the paste", |r| r.pane_text(&shell).contains("pasted-text"));
}

/// A selection started in a pane stays in it, clamped at its edges, however
/// far the pointer goes.
#[test]
fn selection_never_leaves_its_pane() {
    let mut r = Rig::new(160, 40);
    r.env.runs("shell", cat_with("left-side-text"));
    let left = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.env.runs("shell", cat_with("right-side-text"));
    let right = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.until("both texts", |r| r.pane_text(&left).contains("left-side") && r.pane_text(&right).contains("right-side"));
    let rr = r.rect(&right);
    // Press at the right pane's first cell, drag far into the left pane and
    // below the window.
    r.mouse(press(rr.x, rr.y));
    let lr = r.rect(&left);
    r.mouse(drag(lr.x + 1, rr.bottom() + 5));
    let copied = r.st.panes.terminal_mut(&right).and_then(|p| p.selection_copy()).unwrap_or_default();
    assert!(copied.contains("right-side-text"), "{copied:?}");
    assert!(!copied.contains("left-side"), "{copied:?}");
    assert!(r.st.panes.terminal_mut(&left).and_then(|p| p.selection_copy()).is_none());
    r.mouse(release(lr.x + 1, rr.bottom() + 5));
    // The release ended the gesture: the next press is a fresh one.
    assert_eq!(r.focused(), right);
}

/// The scrollback search runs in the focused pane, its prompt on that pane's
/// bottom row.
#[test]
fn search_runs_in_the_focused_pane() {
    let mut r = Rig::new(160, 40);
    // Each prints more than a screen, so there's scrollback to search.
    let lines = |tag: &str| sh(&format!("seq 1 100 | sed 's/^/{tag}-/'; printf 'needle-{tag}'; stty raw -echo 2>/dev/null; exec cat"));
    r.env.runs("shell", lines("left"));
    let left = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.env.runs("shell", lines("right"));
    let right = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.until("both texts", |r| r.pane_text(&left).contains("needle-left") && r.pane_text(&right).contains("needle-right"));
    // Shift+PageUp enters the right pane's scrollback; `/` opens its search.
    r.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::SHIFT));
    r.type_text("/needle-r");
    assert_eq!(r.st.panes.search_text(&right), Some("needle-r"));
    assert_eq!(r.st.panes.search_text(&left), None);
    assert!(r.st.search_input.is_none(), "the main view's search is untouched");
    let rr = r.rect(&right);
    assert!(r.row(rr.bottom() - 1).contains("search: needle-r"), "{}", r.row(rr.bottom() - 1));
    r.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(r.st.panes.terminal_mut(&right).unwrap().in_scrollback(), "the right pane is searching");
    assert!(!r.st.panes.terminal_mut(&left).unwrap().in_scrollback(), "the left pane isn't");
}

// ----- many panes (row 32) ----------------------------------------------------------

/// Row 32: fifteen panes streaming `yes` (sixteen with the main pane) keep
/// the UI responsive: the panes share one slice of time a tick, so a tick's
/// work is bounded however many there are and however fast they write.
///
/// It counts the events a tick applies instead of timing it. The slice runs
/// on a clock that only the pump moves, a fixed cost an event, so the bound
/// is exact and a slow or loaded machine can't change it.
#[test]
fn sixteen_busy_panes_keep_the_ui_responsive() {
    /// What applying one event costs on the test's clock.
    const EVENT_COST: Duration = Duration::from_micros(400);
    /// Only ends a test that hangs: nothing here is judged by how long it took.
    const HANG: Duration = Duration::from_secs(300);
    // The real slice fits in a frame, and no pane's budget outgrows it.
    const { assert!(PUMP_TIME.as_millis() <= 16 && PUMP_BUDGET <= 256) };
    let slice = (PUMP_TIME.as_micros() / EVENT_COST.as_micros()) as usize;

    let mut r = Rig::new(400, 120);
    let mut clock = Instant::now();
    r.st.panes.set_pump_clock(move || {
        clock += EVENT_COST;
        clock
    });
    // Each program waits for `go`, so the panes start on a quiet machine and
    // then all stream at once.
    let go = r.env.0.home.join("go");
    r.env.runs("shell", sh(&format!("until [ -e '{}' ]; do sleep 0.1; done; exec yes", go.display())));
    let mut ids = Vec::new();
    for i in 0..15 {
        let how = if i % 2 == 0 { SplitDir::Right } else { SplitDir::Down };
        let id = r.st.panes.split(how, std::env::temp_dir()).unwrap();
        r.st.panes.load(&id, PaneLaunch { kind: LaunchKind::Shell, dir: std::env::temp_dir() });
        r.until_within(HANG, "the pane to go live", |r| r.view(&id) == Some(PaneView::Live));
        ids.push(id);
    }
    std::fs::write(&go, "").unwrap();
    // Let the output pile up, then count ten full ticks' worth of it. The
    // slice is shared, and each pane may run over its part by one event.
    std::thread::sleep(Duration::from_millis(300));
    let most = slice + ids.len();
    let mut applied = 0;
    r.until_within(HANG, "ten ticks' worth of output", |r| {
        let events = r.st.panes.pumped();
        assert!(events <= most, "a tick applied {events} events from {} panes, over {most}", ids.len());
        applied += events;
        applied >= slice * 10
    });
    // And a key still lands at once.
    r.alt('h');
    assert_ne!(r.focused(), ids[14]);
}

// ----- captures ----------------------------------------------------------------

/// `buf` as ANSI, for `cat` in a terminal: drawn by ratatui's own crossterm
/// backend into memory, one row a line.
fn ansi(buf: &ratatui::buffer::Buffer) -> String {
    use ratatui::backend::{Backend, CrosstermBackend};
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut bytes = Vec::<u8>::new();
        let row = (0..buf.area.width).map(|x| (x, 0u16, &buf[(x, y)]));
        CrosstermBackend::new(&mut bytes).draw(row).unwrap();
        // Drop its cursor moves (`ESC[1;<col>H`): the row is drawn left to
        // right, and a move only skips a wide glyph's second cell.
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let mut rest = text.as_str();
        while let Some(at) = rest.find("\x1b[1;") {
            out.push_str(&rest[..at]);
            let tail = &rest[at + 4..];
            let end = tail.find(|c: char| !c.is_ascii_digit()).unwrap_or(tail.len());
            if tail[end..].starts_with('H') {
                rest = &tail[end + 1..];
            } else {
                out.push_str(&rest[at..at + 4]);
                rest = tail;
            }
        }
        out.push_str(rest);
        out.push_str("\x1b[0m\n");
    }
    out
}

/// Writes the panes' frames to `$SHELBI_CAPTURE_DIR` (plain and ANSI):
/// three panes (a live shell, one still choosing, one ended), the load menu,
/// a zoomed pane and a squeezed window. Run by hand for the status doc.
#[test]
#[ignore = "writes captures for review; run with SHELBI_CAPTURE_DIR set"]
fn capture_panes() {
    let Ok(dir) = std::env::var("SHELBI_CAPTURE_DIR") else { return };
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let save = |r: &Rig, name: &str| {
        let buf = r.term.backend().buffer();
        std::fs::write(dir.join(format!("{name}.txt")), r.screen()).unwrap();
        std::fs::write(dir.join(format!("{name}.ansi")), ansi(buf)).unwrap();
    };
    let mut r = Rig::new(160, 40);
    save(&r, "after-one-pane");
    r.env.runs("shell", cat_with("$ ls\\r\\nCargo.toml  crates  desktop  site\\r\\n$ "));
    let _shell = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    let _menu = r.split(SplitDir::Down);
    save(&r, "after-load-menu");
    r.st.apply_overlay_event(OverlayEvent::Close);
    r.draw();
    save(&r, "after-choosing");
    r.env.runs("shell", sh("echo 'cargo: error: could not find Cargo.toml'; exit 101"));
    r.st.panes.set_quick_exit(Duration::ZERO);
    r.alt('\\');
    r.until("the menu", |r| r.palette_open());
    r.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let ended = r.focused();
    r.until("the card", |r| matches!(r.view(&ended), Some(PaneView::Ended(_))));
    save(&r, "after-three-panes-and-a-card");
    r.alt('m');
    save(&r, "after-zoomed");
    r.alt('m');
    r.term.backend_mut().resize(90, 20);
    r.draw();
    save(&r, "after-squeezed");
}

// ----- restore (`sp-tui-restore`) ------------------------------------------------

/// The column of `needle` on row `y`, by cells.
fn col_of(r: &Rig, y: u16, needle: &str) -> Option<u16> {
    let buf = r.term.backend().buffer();
    let cells: Vec<&str> = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
    let first = needle.chars().next()?.to_string();
    (0..cells.len()).find(|&x| {
        cells[x] == first && needle.chars().enumerate().all(|(i, c)| cells.get(x + i).is_some_and(|s| *s == c.to_string()))
    })
    .map(|x| x as u16)
}

/// The Orchestrator's layout as the TUI saved it in the project's
/// `panes.json`, when it reads.
fn saved_layout(r: &Rig) -> Option<shelbi_app::panes::SavedLayout> {
    saved_on(r, &Page::Orchestrator)
}

/// `page`'s layout as the TUI saved it.
fn saved_on(r: &Rig, page: &Page) -> Option<shelbi_app::panes::SavedLayout> {
    let bytes = std::fs::read(r.layout_file()).ok()?;
    let file = shelbi_app::panes::PanesFile::parse(&bytes).ok()?;
    file.pages(shelbi_app::panes::Client::Tui).remove(page)?.ok()
}

/// End pane `id`'s session as Quit Project does: the reason first, then a
/// hangup.
fn quit_session(r: &Rig, id: &PaneId) {
    let live = r.session_of(id).expect("the pane's session runs");
    live.record_kill_reason("quit").unwrap();
    let (conn, _) = Connection::open(&live.sock, None, capability::ALL).unwrap();
    conn.kill(Some(shelbi_core::platform::signal::SIGHUP)).unwrap();
}

/// Quit and reopen the TUI with four panes (the task's acceptance): the
/// layout, its sizes, focus and zoom come back, and every pane reattaches to
/// its own session (nothing new is spawned) with its screen replayed
/// (catalog row 5).
#[test]
fn a_restored_layout_reattaches_every_live_pane() {
    let mut r = Rig::new(200, 50);
    let mut panes = Vec::new();
    for (i, how) in [SplitDir::Right, SplitDir::Down, SplitDir::Right, SplitDir::Down].into_iter().enumerate() {
        r.env.runs("shell", cat_with(&format!("pane-{i}-here")));
        panes.push(r.split_and_load(how, LaunchKind::Shell));
    }
    for (i, id) in panes.iter().enumerate() {
        r.until("its greeting", |r| r.pane_text(id).contains(&format!("pane-{i}-here")));
    }
    // Sizes, focus and zoom to come back: a resize, focus on the second
    // pane, zoomed.
    r.key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT | KeyModifiers::SHIFT));
    let (x, y) = centre(r.rect(&panes[1]));
    r.mouse(press(x, y));
    r.mouse(release(x, y));
    assert_eq!(r.focused(), panes[1]);
    r.alt('m');
    // The change is written once it has been still for a moment, without
    // waiting for the quit.
    let want = r.st.panes.layout().save();
    assert_eq!(want.zoomed.as_ref(), Some(&panes[1]));
    r.until("the layout's save", |r| saved_layout(r).as_ref() == Some(&want));

    let spawned = r.env.0.sockets.lock().unwrap().len();
    r.quit();
    assert_eq!(r.st.panes.layout().len(), 1, "quitting detached every pane");
    r.open();
    assert_eq!(r.st.panes.layout().save(), want, "the same layout, focus and zoom");
    r.until("every pane to reattach", Rig::all_live);
    assert_eq!(r.env.0.sockets.lock().unwrap().len(), spawned, "nothing was spawned");
    assert_eq!(r.env.ends(), 0, "nothing was ended");
    // Unzoomed, each pane shows its own session's screen again.
    r.alt('m');
    for (i, id) in panes.iter().enumerate() {
        r.until("its replayed screen", |r| r.pane_text(id).contains(&format!("pane-{i}-here")));
    }
    // And it is still the program: what's typed reaches it.
    r.type_text("after-reopen");
    r.until("the echo", |r| r.pane_text(&panes[1]).contains("after-reopen"));
}

/// A pane whose session ended while the TUI was closed shows its card on
/// reopen, with how it ended and Relaunch; the others attach (row 6).
#[test]
fn a_pane_whose_session_is_gone_offers_relaunch() {
    let mut r = Rig::new(160, 40);
    let a = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.env.runs("shell", cat_with("second-pane"));
    let b = r.split_and_load(SplitDir::Down, LaunchKind::Shell);
    // Its output is on screen before it dies, so its card can show it (a
    // live session can still be starting its shell: slow on Windows).
    r.until("b's output", |r| r.pane_text(&b).contains("second-pane"));
    r.quit();
    // While the TUI is away, b's program is killed.
    let live = r.session_of(&b).expect("b's session runs");
    let (conn, _) = Connection::open(&live.sock, None, capability::ALL).unwrap();
    conn.kill(Some(shelbi_core::platform::signal::SIGKILL)).unwrap();
    drop(conn);
    r.until_gone(&b);
    let spawned = r.env.0.sockets.lock().unwrap().len();
    r.open();
    r.until("a live, b's card", |r| {
        r.view(&a) == Some(PaneView::Live) && matches!(r.view(&b), Some(PaneView::Ended(_)))
    });
    let Some(PaneView::Ended(ended)) = r.view(&b) else { unreachable!() };
    assert!(!ended.how.is_empty() && ended.how != "not found", "how it ended: {}", ended.how);
    assert!(!ended.by_quit);
    let card = r.pane_text(&b);
    assert!(card.contains("[ Relaunch ]") && card.contains("second-pane"), "{card}");
    assert!(!r.st.panes.wants_band(), "one gone pane is no Relaunch All");
    assert_eq!(r.env.0.sockets.lock().unwrap().len(), spawned, "a restore spawns nothing by itself");
    // Return on the card (b kept focus) relaunches it under the same name.
    assert_eq!(r.focused(), b);
    r.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    r.until("b live again", |r| r.view(&b) == Some(PaneView::Live));
    assert_eq!(r.env.0.sockets.lock().unwrap().len(), spawned + 1);
    assert!(r.session_of(&b).is_some(), "under the pane's own name");
}

/// Quit Project ended the panes (a recorded `quit`, then a hangup): reopening
/// shows each one's card and one Relaunch All band, which brings them all
/// back (row 7, the reopen half).
#[test]
fn reopening_after_quit_project_offers_relaunch_all() {
    let mut r = Rig::new(160, 40);
    let panes: Vec<PaneId> = [SplitDir::Right, SplitDir::Down, SplitDir::Down]
        .into_iter()
        .map(|how| r.split_and_load(how, LaunchKind::Shell))
        .collect();
    r.quit();
    for id in &panes {
        quit_session(&r, id);
    }
    for id in &panes {
        r.until_gone(id);
    }
    r.open();
    r.until("three quit cards", |r| {
        panes.iter().all(|id| matches!(r.view(id), Some(PaneView::Ended(e)) if e.by_quit))
    });
    let Some(PaneView::Ended(ended)) = r.view(&panes[0]) else { unreachable!() };
    assert_eq!(ended.how, "ended when the project was quit");
    assert!(r.st.panes.wants_band());
    let band = r.st.panes.laid().band.expect("the band's row");
    let row = r.row(band.y);
    assert!(row.contains("3 panes ended when the project was quit. [ Relaunch All ]"), "{row}");
    assert!(r.pane_text(&panes[2]).contains("a relaunch all"), "the card names the key");
    // A click on the band's button relaunches every one.
    let x = col_of(&r, band.y, "[ Relaunch All ]").expect("the button") + 2;
    r.mouse(press(x, band.y));
    r.mouse(release(x, band.y));
    r.until("every pane live again", Rig::all_live);
    assert!(!r.st.panes.wants_band() && r.st.panes.laid().band.is_none(), "the band went");
}

/// `a` on a quit card is Relaunch All from the keyboard.
#[test]
fn relaunch_all_from_a_card_by_its_key() {
    let mut r = Rig::new(160, 40);
    let a = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    let b = r.split_and_load(SplitDir::Down, LaunchKind::Shell);
    r.quit();
    quit_session(&r, &a);
    quit_session(&r, &b);
    r.until_gone(&a);
    r.until_gone(&b);
    r.open();
    r.until("two quit cards", |r| r.st.panes.wants_band());
    r.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    r.until("both live", Rig::all_live);
}

/// A pane's program exited while its project wasn't shown (the TUI switched
/// away): on the way back a shell that exited cleanly closes, and anything
/// else shows its card (row 8).
#[test]
fn a_pane_that_exited_while_hidden_closes_or_says_so() {
    let mut r = Rig::new(160, 40);
    let exits = |code: i32| sh(&format!("stty raw -echo 2>/dev/null; printf ready; head -c1 >/dev/null; exit {code}"));
    r.env.runs("shell", exits(0));
    let clean = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.env.runs("shell", exits(3));
    let failed = r.split_and_load(SplitDir::Down, LaunchKind::Shell);
    r.until("both ready", |r| r.pane_text(&clean).contains("ready") && r.pane_text(&failed).contains("ready"));
    let main = r.st.panes.main_id();

    r.st.panes.switch_project("beta");
    r.draw();
    assert_eq!(r.st.panes.layout().len(), 1, "beta was never split");
    for id in [&clean, &failed] {
        let live = r.session_of(id).expect("its session runs");
        let (conn, _) = Connection::open(&live.sock, None, capability::ALL).unwrap();
        conn.input(b"x").unwrap();
    }
    r.until_gone(&clean);
    r.until_gone(&failed);

    r.st.panes.switch_project("proj");
    r.draw();
    r.until("the clean shell closed, the other's card", |r| {
        r.st.panes.layout().pane(&clean).is_none() && matches!(r.view(&failed), Some(PaneView::Ended(_)))
    });
    let Some(PaneView::Ended(ended)) = r.view(&failed) else { unreachable!() };
    assert_eq!(ended.how, "exited with status 3");
    assert_eq!(r.st.panes.layout().len(), 2);
    assert!(r.st.panes.layout().pane(&main).is_some());
}

/// A corrupt `panes.json` opens the project with its main pane alone, keeps
/// the file as `panes.json.bad`, and the next save starts a good one (row
/// 24, the client half).
#[test]
fn a_corrupt_layout_file_falls_back_to_one_pane() {
    let mut r = Rig::new(160, 40);
    let path = r.layout_file();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{ not json").unwrap();
    r.open();
    assert_eq!(r.st.panes.layout().len(), 1);
    assert!(!path.exists());
    assert_eq!(
        std::fs::read(shelbi_app::panes::store::bad_path(&path)).unwrap(),
        b"{ not json",
        "the bad file is kept"
    );
    let id = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.quit();
    assert!(saved_layout(&r).is_some_and(|s| s.panes.contains_key(&id)));
    r.open();
    r.until("the pane back", Rig::all_live);
    assert!(r.st.panes.layout().pane(&id).is_some());
}

/// A `panes.json` from a newer Shelbi: one pane, the user told, and the file
/// as it was, whatever is split meanwhile.
#[test]
fn a_newer_shelbis_layout_file_is_left_alone_and_the_user_is_told() {
    let mut r = Rig::new(160, 40);
    let path = r.layout_file();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let newer = br#"{"version":9,"tui":{}}"#;
    std::fs::write(&path, newer).unwrap();
    r.open();
    assert_eq!(r.st.panes.layout().len(), 1);
    r.until("the notice", |r| {
        let toast = r.st.toast.current(Instant::now());
        toast.is_some_and(|t| t.text == shelbi_app::panes::store::NEWER_NOTICE)
    });
    r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.quit();
    assert_eq!(std::fs::read(&path).unwrap(), newer);
    assert!(!shelbi_app::panes::store::bad_path(&path).exists());
}

/// A pane still choosing when the TUI quit comes back choosing, its menu a
/// Return away.
#[test]
fn a_choosing_pane_comes_back_choosing() {
    let mut r = Rig::new(160, 40);
    let id = r.split(SplitDir::Right);
    r.st.apply_overlay_event(OverlayEvent::Close);
    r.draw();
    assert_eq!(r.view(&id), Some(PaneView::Choosing));
    r.quit();
    r.open();
    assert!(matches!(r.st.panes.layout().pane(&id), Some(PaneContent::Choosing { .. })));
    assert_eq!(r.view(&id), Some(PaneView::Choosing));
    assert_eq!(r.focused(), id);
    r.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    r.until("its menu", |r| r.palette_open());
    assert_eq!(r.st.panes.menu_for(), Some(&id));
}

// ----- a layout per page ---------------------------------------------------------

/// A shell with a prompt and job control, so a command run in it is in front
/// of it (the fakes above are one program each: always at their prompt).
#[cfg(unix)] // Used only by the gone-page tests, as are the helpers gated below.
fn prompt_shell() -> Vec<String> {
    let sh = shelbi_core::platform::posix_shell().to_string_lossy().into_owned();
    vec![sh, "-i".into()]
}

/// A sidebar read in full, with these workspaces and issues in review.
#[cfg(unix)]
fn sidebar(workspaces: &[&str], reviews: &[&str]) -> SidebarModel {
    let mut model = tagged_snapshot("proj").sidebar.unwrap();
    model.workspaces = workspaces.iter().map(|name| workspace_row(name)).collect();
    model.reviews = reviews.iter().map(|id| review_row(id)).collect();
    model
}

#[cfg(unix)]
fn workspace_row(name: &str) -> shelbi_app::view::WorkspaceRow {
    shelbi_app::view::WorkspaceRow {
        name: name.into(),
        machine: "hub".into(),
        is_remote: false,
        current_task: None,
        agent: None,
        badge: shelbi_app::view::WorkspaceBadge::Idle,
        pause_reason: None,
        pause_detail: None,
        waiting_on: None,
    }
}

#[cfg(unix)]
fn review_row(id: &str) -> shelbi_app::view::ReviewRow {
    shelbi_app::view::ReviewRow {
        task_id: id.into(),
        title: id.into(),
        branch: format!("me/{id}"),
        location: None,
        workspace: None,
        state: shelbi_app::view::ReviewState::Serving,
        number: None,
        pr: None,
        review_path: None,
        result: None,
    }
}

impl Rig {
    /// Open `target` as anything but the sidebar does (a shortcut, a notice).
    fn go(&mut self, target: RowTarget) {
        self.st.show(target);
        self.draw();
    }

    fn go_to(&mut self, view: View) {
        self.go(RowTarget::Native(view));
    }

    fn go_home(&mut self) {
        self.go(RowTarget::Session(SessionRef::Orchestrator));
    }

    /// Show a review or a workspace interface, whose own build needs a hub.
    fn stand_on(&mut self, view: MainView) {
        self.st.main_view = view;
        self.draw();
    }

    fn page(&self) -> Option<Page> {
        self.st.panes.page().cloned()
    }

    #[cfg(unix)]
    fn read_sidebar(&mut self, model: SidebarModel) {
        let mut snap = tagged_snapshot("proj");
        snap.sidebar = Some(model);
        self.st.apply_snapshot(snap);
        self.draw();
    }

    #[cfg(unix)]
    fn toast(&self) -> Option<String> {
        self.st.toast.current(Instant::now()).map(|t| t.text.clone())
    }
}

/// The task's first criterion: a split open beside the Orchestrator shows
/// there and nowhere else, runs on meanwhile, and is there on coming back,
/// its last screen up at once.
#[test]
fn a_split_shows_on_its_own_page_only() {
    let mut r = Rig::new(160, 40);
    r.env.runs("shell", cat_with("orch-shell"));
    let shell = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.until("its text", |r| r.pane_text(&shell).contains("orch-shell"));
    let was = r.st.panes.layout().save();
    for view in [View::Issues, View::Changelog, View::Activity, View::Machines, View::Jobs, View::Reminders, View::Docs] {
        r.go_to(view.clone());
        assert_eq!(r.page(), Some(Page::of(&view)));
        assert_eq!(r.st.panes.layout().len(), 1, "{view:?} was never split");
        assert!(!r.screen().contains("orch-shell"), "{view:?}\n{}", r.screen());
        assert!(r.session_of(&shell).is_some(), "it runs on");
    }
    assert_eq!(r.view(&shell), None, "nothing here is attached to it");
    let live = r.session_of(&shell).unwrap();
    let (conn, _events) = Connection::open(&live.sock, None, capability::ALL).unwrap();
    // Typed output while away is there on the way back.
    conn.input(b"-while-away").unwrap();
    drop(conn);

    r.go_home();
    assert_eq!(r.st.panes.layout().save(), was, "same panes, sizes, focus and zoom");
    assert!(r.pane_text(&shell).contains("orch-shell"), "no blank frame\n{}", r.screen());
    r.until("what it printed meanwhile", |r| {
        r.view(&shell) == Some(PaneView::Live) && r.pane_text(&shell).contains("-while-away")
    });
    assert_eq!(r.env.0.sockets.lock().unwrap().len(), 1, "nothing was spawned again");
    assert_eq!(r.env.ends(), 0, "nothing was ended");
}

/// Two pages, two workspaces and two reviews each keep their own panes,
/// sizes, focus and zoom, also over a quit and a reopen.
#[test]
fn every_page_keeps_its_own_layout() {
    let mut r = Rig::new(200, 50);
    let places = [
        MainView::Session,
        MainView::Native(View::Issues),
        MainView::Workspace("alpha".into()),
        MainView::Workspace("beta".into()),
        MainView::Review("t-1".into()),
        MainView::Review("t-2".into()),
    ];
    let mut want = Vec::new();
    for (i, place) in places.iter().enumerate() {
        r.stand_on(place.clone());
        assert_eq!(r.st.panes.layout().len(), 1, "{:?} starts whole", r.page());
        r.env.runs("shell", cat_with(&format!("on-page-{i}")));
        let id = r.split_and_load(if i % 2 == 0 { SplitDir::Right } else { SplitDir::Down }, LaunchKind::Shell);
        // A size of its own, and every other one zoomed.
        for _ in 0..=i {
            r.key(KeyEvent::new(if i % 2 == 0 { KeyCode::Left } else { KeyCode::Up }, KeyModifiers::ALT | KeyModifiers::SHIFT));
        }
        if i % 2 == 1 {
            r.alt('m');
        }
        want.push((id, r.st.panes.layout().save()));
    }
    for round in ["navigating", "reopening"] {
        for (i, place) in places.iter().enumerate() {
            r.stand_on(place.clone());
            let (id, layout) = &want[i];
            assert_eq!(&r.st.panes.layout().save(), layout, "{round}: {:?}", r.page());
            r.until("its own shell", |r| {
                r.view(id) == Some(PaneView::Live) && r.pane_text(id).contains(&format!("on-page-{i}"))
            });
        }
        if round == "navigating" {
            r.quit();
            assert_eq!(saved_on(&r, &Page::Workspace("beta".into())).as_ref(), Some(&want[3].1));
            r.open();
        }
    }
    assert_eq!(r.env.0.sockets.lock().unwrap().len(), places.len(), "nothing was spawned again");
    assert_eq!(r.env.ends(), 0);
}

/// A `panes.json` written before a page had a layout of its own: its one
/// layout is the Orchestrator's, its session still running, and no other
/// page's.
#[test]
fn a_layout_saved_before_pages_opens_on_the_orchestrator() {
    let mut r = Rig::new(160, 40);
    let shell = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.quit();
    let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(r.layout_file()).unwrap()).unwrap();
    file.as_object_mut().unwrap().remove("tui_pages");
    assert!(file["tui"].is_object(), "where the one layout always was: {file}");
    std::fs::write(r.layout_file(), serde_json::to_vec(&file).unwrap()).unwrap();
    r.open();
    r.stand_on(MainView::Session);
    r.until("the shell attached again", |r| r.view(&shell) == Some(PaneView::Live));
    assert_eq!(r.st.panes.layout().len(), 2);
    r.go_to(View::Issues);
    assert_eq!(r.st.panes.layout().len(), 1);
    assert_eq!(r.env.ends(), 0);
}

/// Arriving at a page focuses the pane that last had it there; picking the
/// page in the sidebar focuses its main pane.
#[test]
fn a_page_comes_back_with_its_focus_and_a_sidebar_pick_takes_the_main_pane() {
    let mut r = Rig::new(160, 40);
    let shell = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.go_to(View::Issues);
    assert!(r.st.panes.main_focused());
    r.go_home();
    assert_eq!(r.focused(), shell, "it had the focus there");
    r.go_to(View::Issues);
    r.st.pick_row(RowTarget::Session(SessionRef::Orchestrator));
    r.draw();
    assert!(r.st.panes.main_focused(), "the row that was picked is the main pane's");
    // Picked again while it shows: the same.
    r.st.panes.focus_pane(&shell);
    r.st.pick_row(RowTarget::Session(SessionRef::Orchestrator));
    r.draw();
    assert!(r.st.panes.main_focused());
}

/// Settings shows no splits and can't be split; Back shows them again.
#[test]
fn settings_has_no_splits() {
    let mut r = Rig::new(160, 40);
    let shell = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.st.open_settings();
    r.draw();
    assert_eq!(r.page(), None);
    assert_eq!(r.st.panes.layout().len(), 1);
    r.alt('\\');
    assert_eq!(r.st.panes.layout().len(), 1, "Settings can't be split");
    r.st.settings_return = None;
    r.draw();
    assert_eq!(r.focused(), shell);
    r.until("the shell again", |r| r.view(&shell) == Some(PaneView::Live));
}

/// Going to another page with the load menu open leaves the menu, and the
/// split still choosing on the page it was made on. A late pick of that
/// menu loads nothing on the page now shown.
#[test]
fn a_split_still_choosing_stays_on_its_page() {
    let mut r = Rig::new(160, 40);
    let id = r.split(SplitDir::Right);
    // A notice opens a page under the menu.
    r.go_to(View::Issues);
    assert!(r.st.overlay.is_none(), "the menu went with its page");
    assert_eq!(r.st.panes.layout().len(), 1);
    r.st.apply_overlay_event(OverlayEvent::LoadPane(LaunchKind::Shell));
    r.draw();
    assert_eq!(r.st.panes.layout().len(), 1);
    assert!(r.env.0.sockets.lock().unwrap().is_empty(), "nothing started");
    r.go_home();
    assert_eq!(r.view(&id), Some(PaneView::Choosing));
    assert!(!r.palette_open());
}

/// A shell that exits while its page isn't shown closes when the page is
/// shown again, and the page now shown is never touched.
#[test]
fn a_shell_that_exits_on_a_hidden_page_closes_there() {
    let mut r = Rig::new(160, 40);
    r.env.runs("shell", sh("stty raw -echo 2>/dev/null; printf ready; head -c1 >/dev/null; exit 0"));
    let gone = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    r.until("ready", |r| r.pane_text(&gone).contains("ready"));
    r.go_to(View::Issues);
    r.env.runs("shell", cat_with("stays"));
    let stays = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    let live = r.session_of(&gone).unwrap();
    let (conn, _) = Connection::open(&live.sock, None, capability::ALL).unwrap();
    conn.input(b"x").unwrap();
    r.until_gone(&gone);
    r.tick();
    assert_eq!(r.st.panes.layout().len(), 2, "Issues keeps its own");
    assert!(r.st.panes.layout().pane(&stays).is_some());
    r.go_home();
    r.until("it closed", |r| r.st.panes.layout().len() == 1);
}

/// A review that leaves the board takes the shell at its prompt with it. A
/// shell that runs something moves to the Orchestrator, still running, and a
/// toast says so.
#[test]
#[cfg(unix)] // Whether a shell is at its prompt is only known where it has a process group.
fn a_gone_page_ends_its_idle_shell_and_moves_the_busy_one() {
    let mut r = Rig::new(200, 50);
    r.read_sidebar(sidebar(&["alpha"], &["t-1", "t-2"]));
    r.stand_on(MainView::Review("t-1".into()));
    r.env.runs("shell", prompt_shell());
    let idle = r.split_and_load(SplitDir::Right, LaunchKind::Shell);
    let busy = r.split_and_load(SplitDir::Down, LaunchKind::Shell);
    let live = r.session_of(&busy).unwrap();
    let (conn, _events) = Connection::open(&live.sock, None, capability::ALL).unwrap();
    conn.input(b"sleep 300\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while conn.info().unwrap().child_in_front != Some(false) {
        assert!(Instant::now() < deadline, "sleep never came to the front");
        std::thread::sleep(Duration::from_millis(20));
    }
    r.go_home();
    // A failed board read is no news of any page.
    let mut failed = sidebar(&[], &[]);
    failed.board_failed = true;
    r.read_sidebar(failed);
    std::thread::sleep(Duration::from_millis(100));
    r.tick();
    assert_eq!(r.st.panes.layout_of(&Page::Review("t-1".into())).map(|l| l.len()), Some(3));

    r.read_sidebar(sidebar(&["alpha"], &["t-2"]));
    r.until("the busy shell on the Orchestrator", |r| r.st.panes.layout().pane(&busy).is_some());
    assert_eq!(r.st.panes.layout().len(), 2, "only that one");
    assert!(r.st.panes.main_focused(), "the focus stays where it was");
    assert_eq!(r.st.panes.layout_of(&Page::Review("t-1".into())), None);
    assert_eq!(
        r.toast().as_deref(),
        Some("Shell moved to the Orchestrator: review t-1 closed while something ran in it.")
    );
    r.until("it is live there", |r| r.view(&busy) == Some(PaneView::Live));
    assert_eq!(conn.info().unwrap().child_in_front, Some(false), "still running");
    r.until_gone(&idle);
    assert_eq!(r.env.ends(), 1, "only the idle one was ended");
    // Both changes were written, together.
    assert_eq!(saved_on(&r, &Page::Review("t-1".into())), None);
    assert!(saved_layout(&r).is_some_and(|s| s.panes.contains_key(&busy)));
}

/// The page shown when it goes away: the shell leaves it, and its panes are
/// seen to all the same.
#[test]
#[cfg(unix)]
fn a_shown_workspace_that_is_removed_is_left() {
    let mut r = Rig::new(200, 50);
    r.read_sidebar(sidebar(&["alpha", "beta"], &[]));
    r.stand_on(MainView::Workspace("alpha".into()));
    r.env.runs("editor", cat_with("notes.md"));
    let editor = r.split_and_load(SplitDir::Right, LaunchKind::Editor);
    r.read_sidebar(sidebar(&["beta"], &[]));
    assert_eq!(r.page(), Some(Page::Orchestrator));
    r.until("the editor on the Orchestrator", |r| {
        r.st.panes.layout().pane(&editor).is_some() && r.view(&editor) == Some(PaneView::Live)
    });
    assert_eq!(
        r.toast().as_deref(),
        Some("Editor moved to the Orchestrator: workspace alpha was removed while something ran in it.")
    );
    assert_eq!(r.env.ends(), 0);
}

/// Inside tmux, a root table that takes pane chords gets one notice naming
/// them (row 29, the shell's half).
#[test]
fn a_tmux_that_takes_pane_keys_says_so_once() {
    let mut st = test_state();
    let table = "bind-key    -T root   M-h    select-pane -L\nbind-key    -T root   M-l    select-pane -R\n";
    assert!(st.tmux_root_table_read(table));
    let text = st.notice_text(Instant::now()).expect("the notice shows");
    assert!(text.contains("Your tmux takes") && text.contains("Settings ▸ Keybindings"), "{text}");
    let later = Instant::now() + Duration::from_secs(NOTICE_SECS + 1);
    assert!(st.notice_text(later).is_none());
    assert!(st.notice_text(Instant::now()).is_none(), "once");
    // A table that takes none of them says nothing.
    assert!(!st.tmux_root_table_read("bind-key -T root C-q kill-server\n"));
}

/// The notice spans the top row, sidebar included, and nothing drawn after
/// it (the sidebar's divider line, painted last) cuts through its text.
#[test]
fn the_tmux_notice_reads_whole_across_the_sidebar() {
    let mut r = Rig::new(160, 40);
    let table = "bind-key -T root M-h select-pane -L\nbind-key -T root M-l select-pane -R\n";
    assert!(r.st.tmux_root_table_read(table));
    let text = r.st.notice_text(Instant::now()).expect("the notice shows");
    r.draw();
    let top = r.row(0);
    assert!(top.contains(text.as_str()), "the notice was cut: {top:?}");
}

/// Frames of a restore, as text and with their colors: before the quit
/// (three panes live), and after reopening (one killed pane's card, then a
/// quit's cards with the Relaunch All band). Run by hand for the status doc.
#[test]
#[ignore = "writes captures for review; run with SHELBI_CAPTURE_DIR set"]
fn capture_restore() {
    let Ok(dir) = std::env::var("SHELBI_CAPTURE_DIR") else { return };
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let save = |r: &Rig, name: &str| {
        let buf = r.term.backend().buffer();
        std::fs::write(dir.join(format!("{name}.txt")), r.screen()).unwrap();
        std::fs::write(dir.join(format!("{name}.ansi")), ansi(buf)).unwrap();
    };
    let mut r = Rig::new(160, 40);
    let mut panes = Vec::new();
    for (text, how) in [
        ("$ cargo test -p shelbi-tui\\r\\n   Compiling shelbi-tui\\r\\n", SplitDir::Right),
        ("$ tail -f tui.log\\r\\n", SplitDir::Down),
        ("$ git status\\r\\nOn branch jlong/sp-tui-restore\\r\\n$ ", SplitDir::Down),
    ] {
        r.env.runs("shell", cat_with(text));
        panes.push(r.split_and_load(how, LaunchKind::Shell));
    }
    for id in &panes {
        r.until("its text", |r| r.pane_text(id).contains('$'));
    }
    save(&r, "before-quit");
    r.quit();
    save(&r, "after-quit-unsplit");
    let live = r.session_of(&panes[1]).unwrap();
    let (conn, _) = Connection::open(&live.sock, None, capability::ALL).unwrap();
    conn.kill(Some(shelbi_core::platform::signal::SIGKILL)).unwrap();
    r.until_gone(&panes[1]);
    r.open();
    r.until("one card", |r| matches!(r.view(&panes[1]), Some(PaneView::Ended(_))) && r.view(&panes[0]) == Some(PaneView::Live));
    r.until("replayed", |r| r.pane_text(&panes[2]).contains("git status"));
    save(&r, "after-reopen-one-gone");
    r.quit();
    for id in [&panes[0], &panes[2]] {
        quit_session(&r, id);
        r.until_gone(id);
    }
    r.open();
    r.until("the band", |r| r.st.panes.wants_band());
    r.until("every card", |r| panes.iter().all(|id| matches!(r.view(id), Some(PaneView::Ended(_)))));
    save(&r, "after-reopen-quit-relaunch-all");
}
