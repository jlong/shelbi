//! Split panes in the TUI (`Plans/split-panes.md`, `sp-tui-split`).
//!
//! The area right of the left column is a tree of panes
//! ([`shelbi_app::panes::Layout`]): the **main pane** shows what the TUI
//! always showed there (the orchestrator chat, the board, a workspace or a
//! review, and their own session managers, which stay in [`super::ShellState`]),
//! and every other pane runs a session of its own, named `<project>/pane/<id>`.
//!
//! [`PaneHost`] owns the tree, one [`SessionManager`] per session pane, and
//! the sizes last reported to each. The shell lays the tree out in its one
//! layout pass ([`PaneHost::lay_out`], from `ShellLayout`), draws the panes
//! that aren't the main one with [`PaneHost::render`], and hands it the keys,
//! mouse events, pastes and focus changes that land on one of them.
//!
//! A pane that was just split is `Choosing`: the shell opens the palette on
//! the load menu ([`shelbi_app::panes::menu::load_menu`]) for it, and the
//! pick starts its session ([`PaneHost::pick`]).
//!
//! The layout is the project's, kept in the `tui` section of its
//! `panes.json` (`sp-tui-restore`, plan 2.4 and 2.5): written 500ms after
//! a change and once more on exit or a project switch, and read back when
//! the TUI opens the project ([`PaneHost::open`]). A restored session pane
//! first looks for its session off the UI thread: a live one reattaches, a
//! shell that exited cleanly while nobody watched closes, and anything else
//! keeps an ended card with Relaunch (Relaunch All when a quit ended
//! several).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use shelbi_app::overlay::palette_menu::Menu;
use shelbi_app::panes::facts::MenuFacts;
use shelbi_app::panes::launch::{describe, LaunchEnv};
use shelbi_app::panes::store::{self, Client, SaveDebounce, SavedLayout};
use shelbi_app::panes::{
    self, Axis, Direction, DividerPath, Layout, LaunchKind, Metrics, PaneContent, PaneId,
    PaneLaunch, Solved, SplitDir, Step,
};
use shelbi_app::session::pane::EXIT_WAIT;
use shelbi_app::session::{
    exit_line, pane_session_name, probe_pane, ConnectFailure, Connected, Connector, GridSize,
    PaneConnector, PaneEnded, PaneProbe, SessionRef, Shown, ShownSessions,
};
use shelbi_app::source::ProjectKey;
use shelbi_state::keymap::PaneAction;
use shelbi_term::Size;

use super::session::{MainState, SessionManager};
use super::terminal_view::{self, MouseOutcome};
use crate::theme::palette;

/// How many session events one pane applies per tick: a pane streaming
/// output (`yes`) waits for the next tick rather than starving the rest
/// (catalog row 32).
pub(crate) const PUMP_BUDGET: usize = 256;

/// How long one tick spends applying the session panes' output, shared
/// between them.
pub(crate) const PUMP_TIME: Duration = Duration::from_millis(12);

/// A program that exits this soon after starting keeps its pane, whatever
/// its status, so a bad flag or a missing login shows its error instead of
/// a pane that blinks away (plan 4.5, open question 13).
pub(crate) const QUICK_EXIT: Duration = Duration::from_secs(2);

/// How long a Close Pane that asked first waits for the second press.
pub(crate) const CLOSE_CONFIRM: Duration = Duration::from_secs(3);

/// How many lines of a pane's last screen its ended card shows.
const CARD_LINES: usize = 6;

/// The divider-drag double-click window (equalizes that split).
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// How long an unfocused pane's border flashes for a bell.
const BELL_FLASH: Duration = Duration::from_millis(300);

/// The placeholder a pane still choosing shows (plan 9.2).
pub(crate) const CHOOSING_TEXT: &str = "Open a shell, editor, runner or agent · enter";

// ----- the environment: facts and sessions --------------------------------

/// What the load menu and the split's directory need to know about the
/// project, read off the UI thread ([`PaneEnv::facts`]).
#[derive(Debug, Clone)]
pub(crate) struct PaneFacts {
    pub menu: MenuFacts,
    pub home: PathBuf,
    /// The project's checkout: where a split from the main pane starts.
    pub checkout: Option<PathBuf>,
}

/// A pane's session link: the connector its [`SessionManager`] attaches
/// with, and how to end the session when the pane closes.
pub(crate) trait PaneLink: Connector {
    /// End the session (a hangup). Blocking, briefly.
    fn end(&self);
}

/// Where the pane host gets its facts and its sessions: the real machine,
/// or a test's fakes.
pub(crate) trait PaneEnv: Send + Sync {
    /// The load menu's facts for `project`. Blocking: it reads the config
    /// and the login `PATH`.
    fn facts(&self, project: &str) -> Result<PaneFacts, String>;
    /// The link for pane `id` running `launch`. With `spawn`, a connect
    /// starts the session when none runs under its name; without, it only
    /// attaches (a pane coming back after a project switch).
    fn link(&self, project: &str, id: &PaneId, launch: &PaneLaunch, size: GridSize, spawn: bool) -> Arc<dyn PaneLink>;
    /// The attach-only look at pane `id`'s session: live, on its way out,
    /// or gone and how. Blocking: a scan of the sessions directory.
    fn probe(&self, project: &str, id: &PaneId) -> Result<PaneProbe, String>;
    /// `project`'s layout file, `panes.json`. `None` when the Shelbi home
    /// can't be found: the layout then lives only as long as this run.
    fn layout_path(&self, project: &str) -> Option<PathBuf>;
}

/// The real machine: [`LaunchEnv::live`] for the facts, and
/// [`PaneConnector`] (spawned by this client, no daemon) for the sessions.
pub(crate) struct LivePaneEnv;

impl PaneEnv for LivePaneEnv {
    fn facts(&self, project: &str) -> Result<PaneFacts, String> {
        let env = LaunchEnv::live(Some(project))?;
        Ok(PaneFacts {
            menu: shelbi_app::panes::facts::menu_facts(&env),
            home: env.home.clone(),
            checkout: env.project.as_ref().and_then(|p| p.checkout.clone()),
        })
    }

    fn link(&self, project: &str, id: &PaneId, launch: &PaneLaunch, size: GridSize, spawn: bool) -> Arc<dyn PaneLink> {
        Arc::new(LaunchLink {
            project: project.to_string(),
            id: id.clone(),
            launch: launch.clone(),
            size,
            spawn,
            inner: Mutex::new(None),
            ended: AtomicBool::new(false),
        })
    }

    fn probe(&self, project: &str, id: &PaneId) -> Result<PaneProbe, String> {
        let root = shelbi_state::sessions_dir().map_err(|e| e.to_string())?;
        Ok(probe_pane(&root, &pane_session_name(project, id)))
    }

    fn layout_path(&self, project: &str) -> Option<PathBuf> {
        match store::path_for(&ProjectKey::local(project)) {
            Ok(path) => Some(path),
            Err(error) => {
                tracing::warn!(%error, project, "no place to keep the panes' layout");
                None
            }
        }
    }
}

/// A pane's link on this machine: it resolves the launch (the editor
/// setting, the agent's runner, the login `PATH`) on the connect worker,
/// the first time it connects, and then attaches or spawns by name.
struct LaunchLink {
    project: String,
    id: PaneId,
    launch: PaneLaunch,
    size: GridSize,
    spawn: bool,
    inner: Mutex<Option<Arc<PaneConnector>>>,
    ended: AtomicBool,
}

impl LaunchLink {
    fn name(&self) -> String {
        pane_session_name(&self.project, &self.id)
    }

    fn connector(&self) -> Result<Arc<PaneConnector>, ConnectFailure> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = inner.as_ref() {
            return Ok(c.clone());
        }
        let connector = if self.spawn {
            let env = LaunchEnv::live(Some(&self.project)).map_err(ConnectFailure::Message)?;
            let resolved = shelbi_app::panes::launch::resolve(&env, &self.id, &self.launch)
                .map_err(|refused| ConnectFailure::Message(refused.to_string()))?;
            resolved
                .write_files()
                .map_err(|e| ConnectFailure::Message(format!("couldn't write the agent's instructions: {e}")))?;
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("shelbi"));
            PaneConnector::attach_or_spawn(self.name(), resolved.spawn, exe, self.size)
        } else {
            PaneConnector::attach_only(self.name())
        };
        let connector = Arc::new(connector);
        if self.ended.load(Ordering::SeqCst) {
            connector.end();
        }
        *inner = Some(connector.clone());
        Ok(connector)
    }
}

impl Connector for LaunchLink {
    fn connect(&self, project: &str, target: &SessionRef) -> Result<Connected, ConnectFailure> {
        self.connector()?.connect(project, target)
    }
}

impl PaneLink for LaunchLink {
    fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match inner {
            Some(c) => c.end(),
            None => PaneConnector::attach_only(self.name()).end(),
        }
    }
}

// ----- geometry -------------------------------------------------------------

fn cells(r: Rect) -> panes::Rect<u16> {
    panes::Rect::new(r.x, r.y, r.width, r.height)
}

fn rect(r: panes::Rect<u16>) -> Rect {
    Rect::new(r.x, r.y, r.w, r.h)
}

/// One frame's pane layout: where each pane and divider goes in the split
/// area, and the band row a zoomed or squeezed layout takes at its bottom.
/// Computed once per frame, with the rest of the shell's layout.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PaneLayout {
    /// Everything right of the left column.
    pub area: Rect,
    /// The bottom row a zoomed or squeezed layout says so in.
    pub band: Option<Rect>,
    pub solved: Solved<u16>,
    /// The main pane's rect, when it shows.
    pub main: Option<Rect>,
}

impl PaneLayout {
    /// `layout` in `area`. A layout of one pane is the area itself, exactly
    /// as before panes existed. A split layout keeps a band row at the
    /// bottom while zoomed or squeezed, and while `band` (the Relaunch All
    /// band after a quit, [`PaneHost::wants_band`]).
    pub fn of(layout: &Layout, area: Rect, band_wanted: bool) -> Self {
        let metrics = Metrics::cells();
        let mut solved = layout.solve(cells(area), &metrics);
        let mut band = None;
        if layout.len() > 1 && (band_wanted || solved.squeezed || layout.zoomed().is_some()) && area.height > 1 {
            let rest = Rect { height: area.height - 1, ..area };
            band = Some(Rect { y: area.bottom() - 1, height: 1, ..area });
            let squeezed = solved.squeezed;
            solved = layout.solve(cells(rest), &metrics);
            solved.squeezed |= squeezed;
        }
        let main = layout.main_pane().and_then(|id| solved.rect(id)).map(rect);
        PaneLayout { area, band, solved, main }
    }

    fn rect(&self, id: &PaneId) -> Option<Rect> {
        self.solved.rect(id).map(rect)
    }
}

// ----- pane sessions ----------------------------------------------------------

/// A session pane's runtime: its manager, its link, and how it ended.
struct PaneSession {
    manager: SessionManager,
    link: Arc<dyn PaneLink>,
    launch: PaneLaunch,
    started: Instant,
    /// The scrollback search being typed in this pane.
    search: Option<String>,
    /// Its program exited and the pane stays: the ended card.
    ended: Option<Ended>,
    /// A bell rang while it wasn't focused: its border flashes until then.
    bell_until: Option<Instant>,
}

/// An ended card's facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ended {
    /// How it ended: "exited with status 1".
    pub how: String,
    /// Its last lines on screen.
    pub lines: Vec<String>,
    /// A Quit Project or Quit Shelbi ended it: Relaunch All counts it.
    pub by_quit: bool,
}

/// What a restored session pane found under its name
/// ([`PaneHost::open`]).
#[derive(Debug, Clone)]
enum Restored {
    /// A live session: attach to it.
    Live,
    /// No session runs under the name, and this is how the last one ended.
    Gone(PaneEnded),
    /// The look itself failed, or the last session never let go.
    Failed(String),
}

/// What a session pane shows, for its card or its placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PaneView {
    /// Still choosing what to load.
    Choosing,
    /// Starting or attaching.
    Starting,
    /// A live terminal.
    Live,
    /// Its program exited and the pane kept its card.
    Ended(Ended),
    /// It couldn't start or attach.
    Failed(String),
}

/// What [`PaneHost::close_focused`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CloseStep {
    /// The pane closed; focus moved to this pane.
    Closed { focus: PaneId },
    /// It runs something: say this, and close on the next press.
    Confirm(String),
    /// Refused, with the reason.
    Refused(String),
}

/// What a key on a session (or choosing) pane asked of the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyStep {
    Handled,
    /// Open the load menu for this pane (Return on its placeholder).
    OpenMenu(PaneId),
    Ignored,
}

/// What a mouse event on the split area asked of the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MouseStep {
    /// Handled here: redraw. `focus` names the panes focus moved between.
    Handled { focus: Option<(PaneId, PaneId)> },
    /// A press focused the main pane from another; `deliver` says whether
    /// the shell passes the click on to the main view too.
    MainFocused { from: PaneId },
    /// A choosing pane was clicked: open its menu.
    OpenMenu(PaneId),
    /// Not the host's: the shell routes it as before.
    NotMine,
}

/// The press the mouse is holding.
#[derive(Debug, Clone, PartialEq)]
enum Capture {
    /// Dragging a divider: its path and axis.
    Divider(DividerPath, Axis),
    /// Selecting in a session pane: it stays in that pane, clamped at its
    /// edges, wherever the pointer goes.
    Select(PaneId),
}

/// What the host found when the shell polled it.
#[derive(Debug, Default)]
pub(crate) struct Polled {
    pub dirty: bool,
    /// The load menu to open now, for this pane (its facts just landed).
    pub menu: Option<(PaneId, Menu)>,
    /// A pane closed by itself (its program exited cleanly): focus is now
    /// here.
    pub closed: Option<PaneId>,
}

/// The TUI's panes: see the module docs.
pub(crate) struct PaneHost {
    project: String,
    layout: Layout,
    sessions: HashMap<PaneId, PaneSession>,
    /// The size last reported to each session pane's manager.
    reported: HashMap<PaneId, Size>,
    /// The last frame's layout, for hit-testing and the keyboard resize.
    laid: PaneLayout,
    shown: ShownSessions,
    env: Arc<dyn PaneEnv>,
    facts: Option<Arc<PaneFacts>>,
    facts_rx: Option<Receiver<Result<PaneFacts, String>>>,
    /// Open the load menu for this pane once the facts land.
    menu_wanted: Option<PaneId>,
    /// The load menu open in the palette belongs to this pane.
    menu_for: Option<PaneId>,
    capture: Option<Capture>,
    last_divider_press: Option<(DividerPath, Instant)>,
    confirm_close: Option<(PaneId, Instant)>,
    /// The project's `panes.json`, once [`Self::open`] found it.
    path: Option<PathBuf>,
    /// The layout as last written or read, so an unchanged one isn't
    /// written again.
    saved: Option<SavedLayout>,
    /// The layout as the last poll saw it: a difference starts the save's
    /// delay again.
    seen: Option<SavedLayout>,
    save_due: SaveDebounce,
    /// Restored session panes still looking for their sessions, and where
    /// the looks report.
    restoring: HashSet<PaneId>,
    restore_rx: Option<Receiver<(PaneId, Restored)>>,
    /// [`QUICK_EXIT`], which a test shortens.
    quick_exit: Duration,
    /// Which pane pumps first this tick.
    pump_turn: usize,
}

impl PaneHost {
    pub fn new(project: &str, env: Arc<dyn PaneEnv>) -> Self {
        Self {
            project: project.to_string(),
            layout: Layout::project(),
            sessions: HashMap::new(),
            reported: HashMap::new(),
            laid: PaneLayout::of(&Layout::project(), Rect::default(), false),
            shown: ShownSessions::default(),
            env,
            facts: None,
            facts_rx: None,
            menu_wanted: None,
            menu_for: None,
            capture: None,
            last_divider_press: None,
            confirm_close: None,
            path: None,
            saved: None,
            seen: None,
            save_due: SaveDebounce::default(),
            restoring: HashSet::new(),
            restore_rx: None,
            quick_exit: QUICK_EXIT,
            pump_turn: 0,
        }
    }

    // ----- reading ------------------------------------------------------------

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Whether the area is split (more than the main pane).
    pub fn is_split(&self) -> bool {
        self.layout.len() > 1
    }

    pub fn focused(&self) -> &PaneId {
        self.layout.focused()
    }

    /// Whether the main pane has the split area's focus.
    pub fn main_focused(&self) -> bool {
        self.layout.focused_content().is_main()
    }

    /// The main pane's id.
    pub fn main_id(&self) -> PaneId {
        self.layout.main_pane().cloned().expect("a project layout has a main pane")
    }

    /// The last frame's layout.
    #[cfg(test)]
    pub fn laid(&self) -> &PaneLayout {
        &self.laid
    }

    /// What pane `id` shows now.
    pub fn view(&self, id: &PaneId) -> Option<PaneView> {
        match self.layout.pane(id)? {
            PaneContent::Main => None,
            PaneContent::Choosing { .. } => Some(PaneView::Choosing),
            PaneContent::Session(_) => {
                // Restored and still looking for its session.
                let Some(s) = self.sessions.get(id) else { return Some(PaneView::Starting) };
                Some(match (&s.ended, s.manager.state()) {
                    (Some(ended), _) => PaneView::Ended(ended.clone()),
                    (None, MainState::Live(_)) => PaneView::Live,
                    (None, MainState::Failed(_, error)) => PaneView::Failed(error.to_string()),
                    (None, MainState::GaveUp(line)) => PaneView::Failed(line.to_string()),
                    (None, _) => PaneView::Starting,
                })
            }
        }
    }

    /// The status band's marker for the frame laid out as `laid`: `[Z 3]`
    /// zoomed, `[squeezed 4] …` too small.
    pub fn marker(&self, laid: &PaneLayout) -> Option<String> {
        let n = self.layout.len();
        if n < 2 {
            return None;
        }
        if laid.solved.squeezed {
            Some(format!("[squeezed {n}] Window too small for {n} panes"))
        } else if self.layout.zoomed().is_some() {
            Some(format!("[Z {n}]"))
        } else {
            None
        }
    }

    /// The pane the load menu in the palette was opened for.
    #[cfg(test)]
    pub fn menu_for(&self) -> Option<&PaneId> {
        self.menu_for.as_ref()
    }

    /// Pane `id`'s terminal, while it has one.
    #[cfg(test)]
    pub fn terminal_mut(&mut self, id: &PaneId) -> Option<&mut super::terminal_view::TerminalPane> {
        self.sessions.get_mut(id)?.manager.live_pane_mut()
    }

    /// The scrollback search being typed in pane `id`.
    #[cfg(test)]
    pub fn search_text(&self, id: &PaneId) -> Option<&str> {
        self.sessions.get(id)?.search.as_deref()
    }

    /// Shorten how soon an exit counts as quick.
    #[cfg(test)]
    pub fn set_quick_exit(&mut self, quick: Duration) {
        self.quick_exit = quick;
    }

    // ----- layout and size -------------------------------------------------

    /// Record the frame's layout and report each session pane's size to its
    /// session when it changed since the last report. A pane that doesn't
    /// show (zoomed or squeezed away) keeps its last size.
    pub fn apply(&mut self, laid: &PaneLayout) {
        self.laid = laid.clone();
        for (id, r) in &laid.solved.panes {
            let Some(s) = self.sessions.get_mut(id) else { continue };
            let size = Size::new(r.w, r.h);
            if self.reported.get(id) != Some(&size) {
                s.manager.resize(size.cols, size.rows);
                self.reported.insert(id.clone(), size);
            }
        }
    }

    fn grid_of(&self, id: &PaneId) -> GridSize {
        match self.laid.rect(id) {
            Some(r) => GridSize::new(r.width.max(1), r.height.max(1)),
            None => GridSize::new(80, 24),
        }
    }

    // ----- splitting and loading --------------------------------------------

    /// Split the focused pane (`how`), the new pane starting in `dir`. It
    /// takes focus as a pane still choosing. Refused with the reason when the
    /// area has no room or the tab is full.
    pub fn split(&mut self, how: SplitDir, dir: PathBuf) -> Result<PaneId, String> {
        let area = cells(self.laid.area);
        let id = self
            .layout
            .split(how, dir, area, &Metrics::cells())
            .map_err(|refused| refused.to_string())?;
        self.confirm_close = None;
        Ok(id)
    }

    /// The load menu for pane `id`, when the facts are at hand. Otherwise
    /// they are read off the UI thread, and [`Self::poll`] hands the menu
    /// over once they land.
    pub fn menu(&mut self, id: &PaneId) -> Option<Menu> {
        let dir = match self.layout.pane(id)? {
            PaneContent::Choosing { dir } => dir.clone(),
            _ => return None,
        };
        match self.facts.clone() {
            Some(facts) => {
                self.menu_wanted = None;
                Some(shelbi_app::panes::menu::load_menu(&facts.menu, &dir, Some(&facts.home)))
            }
            None => {
                self.menu_wanted = Some(id.clone());
                self.fetch_facts();
                None
            }
        }
    }

    /// Read the facts in the background, if no read is running.
    pub fn fetch_facts(&mut self) {
        if self.facts_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let env = self.env.clone();
        let project = self.project.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-pane-facts".into())
            .spawn(move || {
                let _ = tx.send(env.facts(&project));
            });
        if spawned.is_ok() {
            self.facts_rx = Some(rx);
        }
    }

    /// The facts, once read.
    pub fn facts(&self) -> Option<&PaneFacts> {
        self.facts.as_deref()
    }

    /// The palette now shows pane `id`'s load menu.
    pub fn menu_opened(&mut self, id: PaneId) {
        self.menu_for = Some(id);
    }

    /// The palette closed without a pick: the pane stays choosing, and its
    /// placeholder offers the menu again.
    pub fn menu_dismissed(&mut self) {
        self.menu_for = None;
    }

    /// The load menu's pick: load it into the pane the menu was for.
    /// `None` when that pane is gone or already loaded.
    pub fn pick(&mut self, kind: LaunchKind) -> Option<PaneId> {
        let id = self.menu_for.take()?;
        let dir = match self.layout.pane(&id)? {
            PaneContent::Choosing { dir } => dir.clone(),
            _ => return None,
        };
        self.load(&id, PaneLaunch { kind, dir }).then_some(id)
    }

    /// Load `launch` into pane `id` (still choosing) and start its session.
    pub fn load(&mut self, id: &PaneId, launch: PaneLaunch) -> bool {
        if self.layout.load(id, launch.clone()).is_err() {
            return false;
        }
        self.start(id, launch, true);
        true
    }

    /// Start (or attach to) pane `id`'s session.
    fn start(&mut self, id: &PaneId, launch: PaneLaunch, spawn: bool) {
        let size = self.grid_of(id);
        let link = self.env.link(&self.project, id, &launch, size, spawn);
        self.show_session(id, SessionRef::Pane(id.clone()), link, launch);
    }

    /// Show session `target` in pane `id` through `link`. A session another
    /// pane already shows isn't shown twice: that pane takes focus instead
    /// (catalog row 25), and this one keeps what it had.
    pub(crate) fn show_session(&mut self, id: &PaneId, target: SessionRef, link: Arc<dyn PaneLink>, launch: PaneLaunch) -> bool {
        let name = shelbi_app::session::discovery_name(&self.project, &target);
        if let Shown::AlreadyIn(other) = self.shown.show(&name, id) {
            self.layout.focus_pane(&other);
            return false;
        }
        self.insert_session(id, link, launch, None).manager.show(target);
        true
    }

    /// Pane `id`'s runtime, its manager not yet showing anything: it shows
    /// the session next, or keeps `ended`'s card.
    fn insert_session(&mut self, id: &PaneId, link: Arc<dyn PaneLink>, launch: PaneLaunch, ended: Option<Ended>) -> &mut PaneSession {
        let connector: Arc<dyn Connector> = link.clone();
        let mut manager = SessionManager::new(self.project.clone(), connector).without_supervision();
        let size = self.grid_of(id);
        manager.resize(size.cols, size.rows);
        self.reported.insert(id.clone(), Size::new(size.cols, size.rows));
        let session = PaneSession {
            manager,
            link,
            launch,
            started: Instant::now(),
            search: None,
            ended,
            bell_until: None,
        };
        self.sessions.insert(id.clone(), session);
        self.sessions.get_mut(id).expect("just inserted")
    }

    /// Relaunch pane `id` (its ended or failed card's Relaunch): a fresh
    /// session under the same name, in its saved directory.
    pub fn relaunch(&mut self, id: &PaneId) -> bool {
        let Some(old) = self.sessions.remove(id) else {
            return false;
        };
        self.shown.release(id);
        self.reported.remove(id);
        let launch = old.launch.clone();
        retire(old);
        self.start(id, launch, true);
        true
    }

    /// The panes a quit ended that still show their card.
    fn quit_ended(&self) -> Vec<PaneId> {
        let mut ids: Vec<PaneId> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.ended.as_ref().is_some_and(|e| e.by_quit))
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// Whether the Relaunch All band shows: a quit ended several panes that
    /// still show their cards (plan 2.5).
    pub fn wants_band(&self) -> bool {
        self.quit_ended().len() >= 2
    }

    /// Relaunch every pane a quit ended (the band's Relaunch All). How many.
    pub fn relaunch_all(&mut self) -> usize {
        let ids = self.quit_ended();
        for id in &ids {
            self.relaunch(id);
        }
        ids.len()
    }

    /// The Relaunch All band's words before its button.
    fn relaunch_all_prefix(&self) -> Option<String> {
        let n = self.quit_ended().len();
        (n >= 2).then(|| format!("{n} panes ended when the project was quit. "))
    }

    /// The split area's band: Relaunch All first, then the zoomed or
    /// squeezed marker, then the status line.
    pub fn band_text(&self, laid: &PaneLayout, status: Option<String>) -> String {
        let all = self.relaunch_all_prefix().map(|p| format!("{p}{RELAUNCH_ALL_LABEL}"));
        [all, self.marker(laid), status].into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }

    /// Where the band draws Relaunch All's button: after its words, one
    /// cell in (the status band's leading space, `render_status`).
    fn relaunch_all_button(&self) -> Option<Rect> {
        use unicode_width::UnicodeWidthStr;
        let band = self.laid.band?;
        let prefix = self.relaunch_all_prefix()?;
        let x = band.x.saturating_add(1).saturating_add(prefix.width() as u16);
        Some(Rect::new(x, band.y, RELAUNCH_ALL_LABEL.len() as u16, 1).intersection(band))
    }

    // ----- closing --------------------------------------------------------------

    /// Close the focused pane (Alt+w). The main pane never closes. A pane
    /// running an editor, a runner, an agent or a full-screen program in a
    /// shell asks first: the second press within [`CLOSE_CONFIRM`] closes it.
    pub fn close_focused(&mut self, now: Instant) -> CloseStep {
        let id = self.layout.focused().clone();
        if self.layout.focused_content().is_main() {
            return CloseStep::Refused(panes::CloseRefused::Main.to_string());
        }
        let confirmed = matches!(&self.confirm_close, Some((p, at)) if *p == id && now.duration_since(*at) < CLOSE_CONFIRM);
        if !confirmed {
            if let Some(what) = self.busy(&id) {
                self.confirm_close = Some((id, now));
                return CloseStep::Confirm(format!("{what} is running: close its pane again to end it"));
            }
        }
        self.confirm_close = None;
        match self.close(&id) {
            Ok(focus) => CloseStep::Closed { focus },
            Err(reason) => CloseStep::Refused(reason),
        }
    }

    /// Forget a pending close confirmation (any other key).
    pub fn forget_close(&mut self) {
        self.confirm_close = None;
    }

    /// What pane `id` runs that a close should ask about, if anything: an
    /// editor, runner or agent still running, or a shell with a full-screen
    /// program in front. A shell at its prompt, an ended card and a pane
    /// still choosing close at once.
    fn busy(&self, id: &PaneId) -> Option<String> {
        let s = self.sessions.get(id)?;
        if s.ended.is_some() {
            return None;
        }
        let pane = s.manager.live_pane()?;
        if pane.exited.is_some() {
            return None;
        }
        let home = self.home();
        match s.launch.kind {
            LaunchKind::Shell if !pane.on_alt_screen() => None,
            _ => Some(describe(&s.launch, &home)),
        }
    }

    /// Close pane `id`, ending its session. Focus goes to the most recently
    /// focused pane still open, which this returns.
    pub fn close(&mut self, id: &PaneId) -> Result<PaneId, String> {
        let closed = self.layout.close(id).map_err(|e| e.to_string())?;
        if let Some(mut s) = self.sessions.remove(id) {
            s.manager.note_deliberate_close();
            // Ending scans the sessions directory and opens a socket, and
            // dropping a connection joins its reader: off the UI thread.
            let _ = std::thread::Builder::new()
                .name("shelbi-pane-end".into())
                .spawn(move || {
                    s.link.end();
                    drop(s);
                });
        }
        self.shown.release(id);
        self.reported.remove(id);
        if self.menu_for.as_ref() == Some(id) {
            self.menu_for = None;
        }
        if self.menu_wanted.as_ref() == Some(id) {
            self.menu_wanted = None;
        }
        Ok(closed.focus)
    }

    // ----- focus and arrangement ----------------------------------------------

    /// Focus pane `id`; the panes focus moved between, when it moved.
    pub fn focus_pane(&mut self, id: &PaneId) -> Option<(PaneId, PaneId)> {
        let from = self.layout.focused().clone();
        if from == *id || !self.layout.focus_pane(id) {
            return None;
        }
        self.confirm_close = None;
        Some((from, id.clone()))
    }

    /// Focus the main pane.
    pub fn focus_main(&mut self) -> Option<(PaneId, PaneId)> {
        let main = self.main_id();
        self.focus_pane(&main)
    }

    /// Carry out a pane key that arranges or moves focus (every
    /// [`PaneAction`] but the split and close, which need the shell). The
    /// panes focus moved between, when it moved.
    pub fn arrange(&mut self, action: PaneAction) -> Option<(PaneId, PaneId)> {
        let from = self.layout.focused().clone();
        let area = cells(self.laid.area);
        let metrics = Metrics::cells();
        let step = Step::By(2);
        match action {
            PaneAction::FocusLeft => {
                self.layout.focus(Direction::Left);
            }
            PaneAction::FocusRight => {
                self.layout.focus(Direction::Right);
            }
            PaneAction::FocusUp => {
                self.layout.focus(Direction::Up);
            }
            PaneAction::FocusDown => {
                self.layout.focus(Direction::Down);
            }
            PaneAction::FocusNext => {
                self.layout.focus_next();
            }
            PaneAction::FocusPrevious => {
                self.layout.focus_previous();
            }
            PaneAction::ResizeLeft => {
                self.layout.resize(Direction::Left, step, area, &metrics);
            }
            PaneAction::ResizeRight => {
                self.layout.resize(Direction::Right, step, area, &metrics);
            }
            PaneAction::ResizeUp => {
                self.layout.resize(Direction::Up, step, area, &metrics);
            }
            PaneAction::ResizeDown => {
                self.layout.resize(Direction::Down, step, area, &metrics);
            }
            PaneAction::SwapLeft => {
                self.layout.swap(Direction::Left);
            }
            PaneAction::SwapRight => {
                self.layout.swap(Direction::Right);
            }
            PaneAction::SwapUp => {
                self.layout.swap(Direction::Up);
            }
            PaneAction::SwapDown => {
                self.layout.swap(Direction::Down);
            }
            PaneAction::Zoom => {
                self.layout.zoom();
            }
            PaneAction::Equalize => self.layout.equalize(),
            PaneAction::SplitRight | PaneAction::SplitDown | PaneAction::Close => {}
        }
        let to = self.layout.focused().clone();
        if to != from {
            self.confirm_close = None;
            Some((from, to))
        } else {
            None
        }
    }

    // ----- the session panes' I/O ---------------------------------------------

    /// Apply each session pane's output: at most [`PUMP_BUDGET`] events a
    /// pane, and [`PUMP_TIME`] across them all, each pane getting its share
    /// (and always one event), starting from a different pane every tick so
    /// none always goes last. A bell in an unfocused pane flashes its border;
    /// one in the focused pane rings the terminal (`ring`).
    pub fn pump(&mut self, ring: &mut bool, now: Instant) -> bool {
        let focused = self.layout.focused().clone();
        let mut ids: Vec<PaneId> = self.sessions.keys().cloned().collect();
        if ids.is_empty() {
            return false;
        }
        ids.sort();
        self.pump_turn = self.pump_turn.wrapping_add(1);
        let first = self.pump_turn % ids.len();
        ids.rotate_left(first);
        let share = PUMP_TIME / ids.len() as u32;
        let mut changed = false;
        for id in ids {
            let Some(s) = self.sessions.get_mut(&id) else { continue };
            let mut bell = false;
            let until = Instant::now() + share;
            changed |= s.manager.pump_output_at_most(&mut bell, PUMP_BUDGET, Some(until));
            if bell {
                if id == focused {
                    *ring = true;
                } else {
                    s.bell_until = Some(now + BELL_FLASH);
                    changed = true;
                }
            }
        }
        changed
    }

    /// Advance connects, the facts read and exits. A shell or editor that
    /// exits with status 0, after [`QUICK_EXIT`], closes its pane (catalog
    /// row 1); any other exit keeps the pane with its ended card (rows 2,
    /// 3).
    pub fn poll(&mut self, now: Instant) -> Polled {
        let mut out = Polled::default();
        for s in self.sessions.values_mut() {
            out.dirty |= s.manager.poll();
            if s.bell_until.is_some_and(|t| now >= t) {
                s.bell_until = None;
                out.dirty = true;
            }
        }
        // Exits.
        let quick_exit = self.quick_exit;
        let mut close = Vec::new();
        for (id, s) in &mut self.sessions {
            if s.ended.is_some() {
                continue;
            }
            let Some(pane) = s.manager.live_pane() else { continue };
            let Some(exited) = pane.exited.as_ref() else { continue };
            let clean = exited.code == Some(0) && exited.signal.is_none();
            let quick = now.duration_since(s.started) < quick_exit;
            let closes = matches!(s.launch.kind, LaunchKind::Shell | LaunchKind::Editor);
            if clean && closes && !quick {
                close.push(id.clone());
            } else {
                s.ended = Some(Ended { how: exit_line(Some(exited)), lines: pane.last_lines(CARD_LINES), by_quit: false });
            }
            out.dirty = true;
        }
        for id in close {
            if let Ok(focus) = self.close(&id) {
                out.closed = Some(focus);
            }
        }
        // Restored panes whose looks came back.
        self.poll_restore(&mut out);
        // The layout's save, once it has been still for a moment.
        self.poll_save(now);
        // The facts.
        if let Some(rx) = &self.facts_rx {
            match rx.try_recv() {
                Ok(result) => {
                    self.facts_rx = None;
                    match result {
                        Ok(facts) => self.facts = Some(Arc::new(facts)),
                        Err(error) => tracing::warn!(%error, "couldn't read the load menu's facts"),
                    }
                    if let Some(id) = self.menu_wanted.take() {
                        if self.facts.is_some() && self.layout.focused() == &id {
                            if let Some(menu) = self.menu(&id) {
                                out.menu = Some((id, menu));
                            }
                        }
                    }
                    out.dirty = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.facts_rx = None,
            }
        }
        out
    }

    /// The focused pane's live directory: its session's cwd, else where it
    /// started. `None` for the main pane (the shell knows what it shows).
    pub fn focused_dir(&self) -> Option<PathBuf> {
        let id = self.layout.focused();
        match self.layout.pane(id)? {
            PaneContent::Main => None,
            PaneContent::Choosing { dir } => Some(dir.clone()),
            PaneContent::Session(launch) => Some(
                self.sessions
                    .get(id)
                    .and_then(|s| s.manager.live_dir())
                    .unwrap_or_else(|| launch.dir.clone()),
            ),
        }
    }

    /// Paste into the focused session pane. False when it isn't one.
    pub fn paste(&mut self, text: &str) -> bool {
        let Some(s) = self.focused_session_mut() else { return false };
        if let Some(q) = s.search.as_mut() {
            q.push_str(text);
        } else {
            s.manager.send_paste(text);
        }
        true
    }

    /// The terminal's focus changed: tell the focused session pane (when the
    /// program asked to know), and take its size on regaining focus.
    pub fn terminal_focus(&mut self, focused: bool) {
        if let Some(s) = self.focused_session_mut() {
            Self::tell_focus(s, focused);
        }
    }

    /// Focus moved between panes `from` and `to`: the session panes among
    /// them hear it, and `to` takes its session's size (plan 5).
    pub fn focus_moved(&mut self, from: &PaneId, to: &PaneId) {
        if let Some(s) = self.sessions.get_mut(from) {
            Self::tell_focus(s, false);
        }
        if let Some(s) = self.sessions.get_mut(to) {
            Self::tell_focus(s, true);
        }
    }

    fn tell_focus(s: &mut PaneSession, focused: bool) {
        if focused {
            s.manager.claim_size();
        }
        let bytes = s.manager.live_pane_mut().and_then(|p| p.encode_focus(focused));
        if let Some(bytes) = bytes {
            s.manager.send_input(&bytes);
        }
    }

    fn focused_session_mut(&mut self) -> Option<&mut PaneSession> {
        let id = self.layout.focused().clone();
        self.sessions.get_mut(&id)
    }

    /// A key for the focused pane (a session pane or one still choosing).
    pub fn key(&mut self, k: KeyEvent) -> KeyStep {
        let id = self.layout.focused().clone();
        match self.view(&id) {
            None => return KeyStep::Ignored,
            Some(PaneView::Choosing) => {
                return if k.code == KeyCode::Enter { KeyStep::OpenMenu(id) } else { KeyStep::Handled };
            }
            Some(PaneView::Ended(_) | PaneView::Failed(_)) => {
                match k.code {
                    KeyCode::Enter => {
                        self.relaunch(&id);
                    }
                    KeyCode::Char('a') if self.wants_band() => {
                        self.relaunch_all();
                    }
                    _ => {}
                }
                return KeyStep::Handled;
            }
            Some(PaneView::Starting) => return KeyStep::Handled,
            Some(PaneView::Live) => {}
        }
        let Some(s) = self.sessions.get_mut(&id) else { return KeyStep::Ignored };
        // Copy the selection, never forwarding the chord.
        if terminal_view::is_copy_key(&k) {
            if let Some(text) = s.manager.live_pane_mut().and_then(|p| p.selection_copy()) {
                super::copy_to_clipboard(&text);
            }
            return KeyStep::Handled;
        }
        // The scrollback search prompt, on this pane's bottom row.
        if let Some(mut q) = s.search.take() {
            match k.code {
                KeyCode::Esc => {
                    if let Some(p) = s.manager.live_pane_mut() {
                        p.clear_search();
                    }
                }
                KeyCode::Enter => {
                    if let Some(p) = s.manager.live_pane_mut() {
                        p.search(&q);
                    }
                }
                KeyCode::Backspace => {
                    q.pop();
                    s.search = Some(q);
                }
                KeyCode::Char(c) => {
                    q.push(c);
                    s.search = Some(q);
                }
                _ => s.search = Some(q),
            }
            return KeyStep::Handled;
        }
        let Some(p) = s.manager.live_pane_mut() else { return KeyStep::Handled };
        if p.in_scrollback() {
            let page = super::p_page();
            let used = match k.code {
                KeyCode::Up => {
                    p.scroll_up(1);
                    true
                }
                KeyCode::Down => {
                    p.scroll_down(1);
                    true
                }
                KeyCode::PageUp => {
                    p.scroll_up(page);
                    true
                }
                KeyCode::PageDown => {
                    p.scroll_down(page);
                    true
                }
                KeyCode::Char('/') => {
                    s.search = Some(String::new());
                    true
                }
                KeyCode::Char('n') => {
                    p.search_older();
                    true
                }
                KeyCode::Char('N') => {
                    p.search_newer();
                    true
                }
                KeyCode::Esc => {
                    p.clear_search();
                    p.scroll_to_bottom();
                    true
                }
                _ => false,
            };
            if used {
                return KeyStep::Handled;
            }
        }
        if k.code == KeyCode::PageUp && k.modifiers.contains(KeyModifiers::SHIFT) {
            p.scroll_up(10);
            return KeyStep::Handled;
        }
        if let Some(bytes) = p.encode_key(&k) {
            s.manager.send_input(&bytes);
        }
        KeyStep::Handled
    }

    // ----- the mouse ------------------------------------------------------------

    /// A mouse event over the split area. The host takes presses on a
    /// divider, on a pane that isn't the main one, and every event of a
    /// press it holds (a divider drag, a selection); the main pane's are the
    /// shell's, except the press that moves focus to it.
    pub fn mouse(&mut self, m: MouseEvent, now: Instant) -> MouseStep {
        let (col, row) = (m.column, m.row);
        // A held press goes where it started.
        if let Some(capture) = self.capture.clone() {
            match capture {
                Capture::Divider(path, axis) => {
                    match m.kind {
                        MouseEventKind::Drag(MouseButton::Left) => {
                            let pos = match axis {
                                Axis::Row => col,
                                Axis::Column => row,
                            };
                            self.layout.drag(&path, pos, cells(self.laid.area), &Metrics::cells());
                            // A press that dragged isn't half a double-click.
                            self.last_divider_press = None;
                        }
                        MouseEventKind::Up(_) => self.capture = None,
                        _ => {}
                    }
                    return MouseStep::Handled { focus: None };
                }
                Capture::Select(id) => {
                    if matches!(m.kind, MouseEventKind::Up(_)) {
                        self.capture = None;
                    }
                    self.deliver_mouse(&id, m);
                    return MouseStep::Handled { focus: None };
                }
            }
        }
        if !self.is_split() || !self.laid.area.contains((col, row).into()) {
            return MouseStep::NotMine;
        }
        let press = matches!(m.kind, MouseEventKind::Down(MouseButton::Left));
        if press && self.relaunch_all_button().is_some_and(|b| b.contains((col, row).into())) {
            self.relaunch_all();
            return MouseStep::Handled { focus: None };
        }
        if press {
            if let Some(d) = self.laid.solved.divider_at(col, row).cloned() {
                let double = matches!(&self.last_divider_press, Some((p, at)) if *p == d.path && now.duration_since(*at) < DOUBLE_CLICK);
                if double {
                    self.layout.equalize_split(&d.path.split);
                    self.last_divider_press = None;
                } else {
                    self.last_divider_press = Some((d.path.clone(), now));
                    self.capture = Some(Capture::Divider(d.path, d.axis));
                }
                return MouseStep::Handled { focus: None };
            }
        }
        let Some(id) = self.laid.solved.pane_at(col, row).cloned() else {
            // The band, or a cell no pane holds.
            return MouseStep::Handled { focus: None };
        };
        let is_main = self.layout.pane(&id).is_some_and(PaneContent::is_main);
        if is_main {
            if press {
                if let Some((from, _)) = self.focus_pane(&id) {
                    return MouseStep::MainFocused { from };
                }
            }
            return MouseStep::NotMine;
        }
        if press {
            if let Some(moved) = self.focus_pane(&id) {
                // The click that moves focus doesn't reach the program
                // (iTerm's rule), so it doesn't move vim's cursor.
                return MouseStep::Handled { focus: Some(moved) };
            }
            match self.view(&id) {
                Some(PaneView::Choosing) => return MouseStep::OpenMenu(id),
                Some(PaneView::Ended(_) | PaneView::Failed(_)) => {
                    match self.card_button_at(&id, col, row) {
                        Some(CardButton::Relaunch) => {
                            self.relaunch(&id);
                        }
                        Some(CardButton::Close) => {
                            if let Ok(focus) = self.close(&id) {
                                return MouseStep::Handled { focus: Some((id, focus)) };
                            }
                        }
                        None => {}
                    }
                    return MouseStep::Handled { focus: None };
                }
                _ => {}
            }
            self.capture = Some(Capture::Select(id.clone()));
        }
        self.deliver_mouse(&id, m);
        MouseStep::Handled { focus: None }
    }

    /// Hand `m` to pane `id`'s terminal, in its own coordinates, clamped to
    /// its edges (a selection never leaves its pane).
    fn deliver_mouse(&mut self, id: &PaneId, m: MouseEvent) {
        let Some(r) = self.laid.rect(id) else { return };
        if r.width == 0 || r.height == 0 {
            return;
        }
        let col = m.column.clamp(r.x, r.right() - 1) - r.x;
        let row = m.row.clamp(r.y, r.bottom() - 1) - r.y;
        let Some(s) = self.sessions.get_mut(id) else { return };
        let viewer = Size::new(r.width, r.height);
        let Some(p) = s.manager.live_pane_mut() else { return };
        match p.on_mouse(&m, col, row, viewer) {
            MouseOutcome::Forward(bytes) => s.manager.send_input(&bytes),
            MouseOutcome::Copy(text) => super::copy_to_clipboard(&text),
            MouseOutcome::Handled | MouseOutcome::Ignored => {}
        }
    }

    // ----- drawing ------------------------------------------------------------

    fn home(&self) -> PathBuf {
        self.facts
            .as_ref()
            .map(|f| f.home.clone())
            .or_else(shelbi_core::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    /// Draw every pane but the main one, the dividers and the band. Returns
    /// the cursor of the focused session pane, when `keyboard` (the split
    /// area has the keyboard) and it shows one.
    pub fn render(
        &self,
        laid: &PaneLayout,
        buf: &mut Buffer,
        keyboard: bool,
        truecolor: bool,
        close_chord: &str,
        now: Instant,
    ) -> Option<(u16, u16)> {
        let mut cursor = None;
        let home = self.home();
        for (id, r) in &laid.solved.panes {
            let r = rect(*r);
            let Some(content) = self.layout.pane(id) else { continue };
            match content {
                PaneContent::Main => continue,
                PaneContent::Choosing { .. } => {
                    clear(buf, r);
                    render_centered(buf, r, &[(CHOOSING_TEXT.to_string(), dim())]);
                }
                PaneContent::Session(launch) => {
                    let what = describe(launch, &home);
                    let all = self.wants_band();
                    match self.view(id) {
                        Some(PaneView::Live) => {
                            let Some(s) = self.sessions.get(id) else { continue };
                            if let MainState::Live(pane) = s.manager.state() {
                                let cur = pane.render(buf, r, truecolor);
                                if keyboard && self.layout.focused() == id && s.search.is_none() {
                                    cursor = cur;
                                }
                            }
                            if let Some(q) = &s.search {
                                search_prompt(buf, r, q);
                            }
                        }
                        Some(PaneView::Ended(ended)) => {
                            let all = all && ended.by_quit;
                            render_card(buf, r, &what, &ended.how, &ended.lines, close_chord, all);
                        }
                        Some(PaneView::Failed(error)) => {
                            render_card(buf, r, &format!("Can't start {what}"), &error, &[], close_chord, false);
                        }
                        _ => {
                            clear(buf, r);
                            render_centered(buf, r, &[(format!("Starting {what}…"), dim())]);
                        }
                    }
                }
            }
        }
        self.render_dividers(laid, buf, keyboard, now);
        cursor
    }

    /// The dividers: `│` and `─` with junctions where they meet, the edges
    /// of the focused pane in the accent color (tmux's
    /// `pane-active-border-style`) while the split area has the keyboard, and
    /// an unfocused pane's edges in the warning color while its bell flashes.
    fn render_dividers(&self, laid: &PaneLayout, buf: &mut Buffer, keyboard: bool, now: Instant) {
        if laid.solved.dividers.is_empty() {
            return;
        }
        let mut cells: HashMap<(u16, u16), Axis> = HashMap::new();
        for d in &laid.solved.dividers {
            let r = rect(d.rect);
            for y in r.top()..r.bottom() {
                for x in r.left()..r.right() {
                    cells.insert((x, y), d.axis);
                }
            }
        }
        let focused = if keyboard { laid.rect(self.layout.focused()) } else { None };
        let ringing: Vec<Rect> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.bell_until.is_some_and(|t| now < t))
            .filter_map(|(id, _)| laid.rect(id))
            .collect();
        let borders = |r: &Rect, x: u16, y: u16| {
            let left = r.x.checked_sub(1);
            let in_cols = x + 1 >= r.x && x <= r.right();
            let in_rows = y + 1 >= r.y && y <= r.bottom();
            (Some(x) == left || x == r.right()) && in_rows || (Some(y) == r.y.checked_sub(1) || y == r.bottom()) && in_cols
        };
        for (&(x, y), &axis) in &cells {
            let up = y.checked_sub(1).and_then(|y| cells.get(&(x, y)));
            let down = cells.get(&(x, y + 1));
            let left = x.checked_sub(1).and_then(|x| cells.get(&(x, y)));
            let right = cells.get(&(x + 1, y));
            let glyph = match axis {
                // A vertical line; a horizontal one meeting it from a side.
                Axis::Row => match (left == Some(&Axis::Column), right == Some(&Axis::Column)) {
                    (true, true) => "┼",
                    (true, false) => "┤",
                    (false, true) => "├",
                    (false, false) => "│",
                },
                Axis::Column => match (up == Some(&Axis::Row), down == Some(&Axis::Row)) {
                    (true, true) => "┼",
                    (true, false) => "┴",
                    (false, true) => "┬",
                    (false, false) => "─",
                },
            };
            let color = if focused.as_ref().is_some_and(|r| borders(r, x, y)) {
                palette().divider_active
            } else if ringing.iter().any(|r| borders(r, x, y)) {
                palette().ansi_yellow
            } else {
                palette().divider
            };
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(glyph);
                cell.set_style(Style::default().fg(color));
            }
        }
    }

    /// Where an ended or failed card's buttons are in pane `id`.
    fn card_button_at(&self, id: &PaneId, col: u16, row: u16) -> Option<CardButton> {
        let r = self.laid.rect(id)?;
        let (relaunch, close) = card_buttons(r);
        if relaunch.contains((col, row).into()) {
            Some(CardButton::Relaunch)
        } else if close.contains((col, row).into()) {
            Some(CardButton::Close)
        } else {
            None
        }
    }

    // ----- projects ---------------------------------------------------------------

    /// Open the project's saved layout (at startup; a project switch does
    /// it too): read the `tui` section of its `panes.json`, then look for
    /// each session pane's session off the UI thread ([`Self::poll`] takes
    /// the answers). A missing or bad file is the main pane alone; a bad one
    /// is kept as `panes.json.bad` and logged.
    pub fn open(&mut self) {
        self.path = self.env.layout_path(&self.project);
        let layout = match &self.path {
            Some(path) => {
                let loaded = store::load(path, Client::Tui);
                if let Some(problem) = &loaded.problem {
                    tracing::warn!(%problem, "the panes' saved layout was set aside");
                }
                loaded.layout
            }
            None => Layout::project(),
        };
        self.layout = layout;
        self.saved = Some(self.layout.save());
        self.seen = self.saved.clone();
        self.save_due = SaveDebounce::default();
        self.restore_sessions();
    }

    /// Look for every session pane's session, off the UI thread.
    fn restore_sessions(&mut self) {
        let ids: Vec<PaneId> = self
            .layout
            .panes()
            .filter(|(_, c)| matches!(c, PaneContent::Session(_)))
            .map(|(id, _)| id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let env = self.env.clone();
        let project = self.project.clone();
        let looking = ids.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-pane-restore".into())
            .spawn(move || {
                for id in looking {
                    let found = look_for_session(env.as_ref(), &project, &id);
                    if tx.send((id, found)).is_err() {
                        return;
                    }
                }
            });
        match spawned {
            Ok(_) => {
                self.restoring = ids.into_iter().collect();
                self.restore_rx = Some(rx);
            }
            // No thread: attach straight away, and let a gone session's
            // pane say it couldn't attach.
            Err(_) => {
                for id in ids {
                    self.restored(id, Restored::Live, &mut Polled::default());
                }
            }
        }
    }

    /// Fold in the restore looks that came back.
    fn poll_restore(&mut self, out: &mut Polled) {
        let Some(rx) = &self.restore_rx else { return };
        let mut found = Vec::new();
        let mut done = false;
        loop {
            match rx.try_recv() {
                Ok(one) => found.push(one),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            }
        }
        if done {
            self.restore_rx = None;
            self.restoring.clear();
        }
        for (id, restored) in found {
            self.restored(id, restored, out);
            out.dirty = true;
        }
    }

    /// Restored pane `id` found `restored` under its name (plan 2.5): a live
    /// session attaches; a shell that exited cleanly while nobody watched
    /// closes (row 8); anything else keeps its ended card (rows 6, 7).
    fn restored(&mut self, id: PaneId, restored: Restored, out: &mut Polled) {
        self.restoring.remove(&id);
        // Closed, or relaunched, while it looked.
        let Some(PaneContent::Session(launch)) = self.layout.pane(&id).cloned() else { return };
        if self.sessions.contains_key(&id) {
            return;
        }
        let ended = match restored {
            Restored::Live => {
                self.start(&id, launch, false);
                return;
            }
            Restored::Gone(ended) if launch.kind == LaunchKind::Shell && ended.exited_cleanly() => {
                let focused = self.layout.focused() == &id;
                if let Ok(focus) = self.close(&id) {
                    if focused {
                        out.closed = Some(focus);
                    }
                }
                return;
            }
            Restored::Gone(ended) => Ended {
                how: ended.how(),
                lines: ended.last_lines.clone(),
                by_quit: ended.ended_by_quit(),
            },
            Restored::Failed(why) => Ended {
                how: format!("can't attach: {why}"),
                lines: Vec::new(),
                by_quit: false,
            },
        };
        let size = self.grid_of(&id);
        let link = self.env.link(&self.project, &id, &launch, size, false);
        self.insert_session(&id, link, launch, Some(ended));
    }

    /// Write the layout once it has been unchanged for the save's delay.
    fn poll_save(&mut self, now: Instant) {
        let current = self.layout.save();
        if self.seen.as_ref() != Some(&current) {
            self.seen = Some(current);
            self.save_due.changed(now);
        }
        if self.save_due.take_due(now) {
            self.write();
        }
    }

    /// Write a pending change now (on exit, and before a project switch).
    pub fn flush(&mut self) {
        self.save_due.flush();
        self.write();
    }

    /// Write the layout to `panes.json`, unless it is what's there.
    fn write(&mut self) {
        let Some(path) = &self.path else { return };
        let current = self.layout.save();
        if self.saved.as_ref() == Some(&current) {
            return;
        }
        match store::save(path, Client::Tui, &self.layout) {
            Ok(()) => {}
            Err(error) => tracing::warn!(%error, "couldn't save the panes' layout"),
        }
        // Tried once per change: a file this build may not overwrite (a
        // newer Shelbi's) stays as it is.
        self.saved = Some(current.clone());
        self.seen = Some(current);
    }

    /// The TUI switched to `project`: this project's layout is saved and its
    /// panes detach (their sessions keep running), and `project`'s saved
    /// layout opens, each session pane reattaching by name.
    pub fn switch_project(&mut self, project: &str) {
        if project == self.project {
            return;
        }
        self.flush();
        retire(std::mem::take(&mut self.sessions));
        self.reported.clear();
        self.shown = ShownSessions::default();
        self.facts = None;
        self.facts_rx = None;
        self.menu_wanted = None;
        self.menu_for = None;
        self.capture = None;
        self.confirm_close = None;
        self.restoring.clear();
        self.restore_rx = None;
        self.project = project.to_string();
        self.open();
    }
}

/// Pane `id`'s session as a restore finds it: waiting out one that is on its
/// way out (up to [`EXIT_WAIT`] and a little), so a quit's last moments
/// aren't mistaken for a live session.
fn look_for_session(env: &dyn PaneEnv, project: &str, id: &PaneId) -> Restored {
    let deadline = Instant::now() + EXIT_WAIT + Duration::from_millis(500);
    loop {
        match env.probe(project, id) {
            Ok(PaneProbe::Live(_)) => return Restored::Live,
            Ok(PaneProbe::Gone(ended)) => return Restored::Gone(ended),
            Ok(PaneProbe::Exiting) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(PaneProbe::Exiting) => return Restored::Failed("its last session is still exiting".into()),
            Err(error) => return Restored::Failed(error),
        }
    }
}

/// Drop `old` off the UI thread: a session's connection joins its reader
/// thread when it drops.
fn retire<T: Send + 'static>(old: T) {
    let _ = std::thread::Builder::new().name("shelbi-pane-retire".into()).spawn(move || drop(old));
}

/// An ended card's buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CardButton {
    Relaunch,
    Close,
}

const RELAUNCH_LABEL: &str = "[ Relaunch ]";
const RELAUNCH_ALL_LABEL: &str = "[ Relaunch All ]";
const CLOSE_LABEL: &str = "[ Close Pane ]";

/// Where a card in `r` draws its two buttons: on its row under the centre.
fn card_buttons(r: Rect) -> (Rect, Rect) {
    let width = (RELAUNCH_LABEL.len() + 2 + CLOSE_LABEL.len()) as u16;
    let x = r.x + r.width.saturating_sub(width) / 2;
    let y = (r.y + r.height / 2 + 2).min(r.bottom().saturating_sub(1));
    let relaunch = Rect::new(x, y, RELAUNCH_LABEL.len() as u16, 1).intersection(r);
    let close = Rect::new(x + RELAUNCH_LABEL.len() as u16 + 2, y, CLOSE_LABEL.len() as u16, 1).intersection(r);
    (relaunch, close)
}

fn dim() -> Style {
    Style::default().fg(palette().ansi_dark_gray)
}

fn clear(buf: &mut Buffer, r: Rect) {
    for y in r.top()..r.bottom() {
        for x in r.left()..r.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.reset();
            }
        }
    }
}

/// `lines` centered in `r`, each wrapped at word boundaries to its width
/// (a word longer than the width is cut).
fn render_centered(buf: &mut Buffer, r: Rect, lines: &[(String, Style)]) {
    if r.width == 0 || r.height == 0 {
        return;
    }
    let wrapped: Vec<(String, Style)> = lines
        .iter()
        .flat_map(|(text, style)| wrap(text, r.width as usize).into_iter().map(move |l| (l, *style)))
        .collect();
    let top = r.y + r.height.saturating_sub(wrapped.len() as u16) / 2;
    for (i, (text, style)) in wrapped.iter().enumerate() {
        let y = top + i as u16;
        if y >= r.bottom() {
            break;
        }
        put_line(buf, r, y, text, *style, true);
    }
}

/// `text` in lines of at most `width` columns, broken between words.
fn wrap(text: &str, width: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthStr;
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        if !line.is_empty() && line.width() + 1 + word.width() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// Write `text` on row `y` of `r`, cut to fit, centered or from the left.
fn put_line(buf: &mut Buffer, r: Rect, y: u16, text: &str, style: Style, center: bool) {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let max = r.width as usize;
    let mut cut = String::new();
    let mut w = 0;
    for ch in text.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw > max {
            break;
        }
        cut.push(ch);
        w += cw;
    }
    let x = if center { r.x + ((max - cut.width()) / 2) as u16 } else { r.x };
    buf.set_string(x, y, &cut, style);
}

/// An ended (or failed) pane's card: what it was, how it ended, its last
/// lines, and Relaunch / Close Pane.
fn render_card(buf: &mut Buffer, r: Rect, what: &str, how: &str, lines: &[String], close_chord: &str, all: bool) {
    clear(buf, r);
    if r.width == 0 || r.height == 0 {
        return;
    }
    let (relaunch, close) = card_buttons(r);
    let head_y = relaunch.y.saturating_sub(3).max(r.y);
    put_line(buf, r, head_y, what, Style::default().add_modifier(Modifier::BOLD), true);
    if head_y + 1 < r.bottom() {
        put_line(buf, r, head_y + 1, how, Style::default().fg(palette().ansi_yellow), true);
    }
    buf.set_string(relaunch.x, relaunch.y, &RELAUNCH_LABEL[..relaunch.width as usize], Style::default().add_modifier(Modifier::BOLD));
    buf.set_string(close.x, close.y, &CLOSE_LABEL[..close.width as usize], Style::default());
    let hint_y = relaunch.y + 1;
    if hint_y < r.bottom() {
        let all = if all { " · a relaunch all" } else { "" };
        put_line(buf, r, hint_y, &format!("enter relaunch{all} · {close_chord} close"), dim(), true);
    }
    // The program's last lines, under the buttons, from the left.
    let inner = Rect { x: r.x + 1, width: r.width.saturating_sub(2), ..r };
    for (i, line) in lines.iter().enumerate() {
        let y = hint_y + 2 + i as u16;
        if y >= r.bottom() {
            break;
        }
        put_line(buf, inner, y, line, dim(), false);
    }
}

/// The scrollback search prompt on `r`'s bottom row.
fn search_prompt(buf: &mut Buffer, r: Rect, query: &str) {
    if r.height == 0 || r.width == 0 {
        return;
    }
    let y = r.bottom() - 1;
    let label = format!(" search: {query}▏");
    let style = Style::default().add_modifier(Modifier::REVERSED);
    for (x, ch) in (r.left()..r.right()).zip(label.chars().chain(std::iter::repeat(' '))) {
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_char(ch);
            cell.set_style(style);
        }
    }
}

/// The directory a split from the main pane starts in when nothing better
/// is known: `dir` if it exists, else the project's checkout, else home.
pub(crate) fn main_dir(worktree: Option<&str>, facts: Option<&PaneFacts>) -> PathBuf {
    if let Some(w) = worktree.filter(|w| !w.is_empty()) {
        let w = Path::new(w);
        if w.is_dir() {
            return w.to_path_buf();
        }
    }
    if let Some(dir) = facts.and_then(|f| f.checkout.clone()) {
        return dir;
    }
    if let Ok(dir) = std::env::current_dir() {
        return dir;
    }
    facts
        .map(|f| f.home.clone())
        .or_else(shelbi_core::home_dir)
        .unwrap_or_else(|| PathBuf::from("/"))
}
