//! One page's panes, or one shell tab's ([`PaneSet`]): the layout, its
//! session panes' views and how each ended, and what the mouse is doing to
//! its dividers.
//!
//! The window owns one per [`super::PaneHome`] for as long as the tab is
//! open, shown or not. The gpui half (creating views, subscribing to them, moving
//! keyboard focus) is the window's (`app_panes.rs`); this is the state it
//! keeps and the questions it answers without a context.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use gpui::{App, Bounds, Entity, FocusHandle, Pixels, Point, SharedString, Subscription, Window};
use shelbi_app::Focus;
use shelbi_app::panes::program::Program;
use shelbi_app::panes::store::{SaveDebounce, SavedLayout};
use shelbi_app::panes::{
    self, Axis, DividerPath, Layout, LaunchKind, Metrics, Page, PaneContent, PaneId, PaneLaunch, Size, SplitDir,
    MAX_PANES,
};
use shelbi_app::session::{GridSize, PaneActivity, ShownSessions};

use super::remote::RemotePanes;
use super::store::Found;
use super::{EndSession, PaneEnv, PaneFacts, PaneLink};
use crate::theme::card;
use crate::views::session_view::SessionView;
use crate::views::sim_view::SimView;
use shelbi_app::panes::sim_menu::SimMenuFacts;

/// Where a tab's pane sessions run. A workspace's shell may run on another of
/// the project's machines, which its launch names (`on`): it is reached from
/// here all the same.
#[derive(Clone)]
pub enum PaneMachine {
    /// This Mac: spawned and attached by the window ([`super::PaneEnv`]).
    Local,
    /// The remote tab's machine, through its relay ([`RemotePanes`]).
    Remote(RemotePanes),
}

impl PaneMachine {
    /// The link for `project`'s pane `id` ([`PaneEnv::link`]).
    pub(crate) fn link(
        &self,
        env: &dyn PaneEnv,
        project: &str,
        id: &PaneId,
        launch: &PaneLaunch,
        size: GridSize,
        spawn: bool,
    ) -> PaneLink {
        match self {
            PaneMachine::Local => env.link(project, id, launch, size, spawn),
            PaneMachine::Remote(far) => far.link(id, launch, size, spawn),
        }
    }

    /// The attach-only look at pane `id`'s session. Blocking.
    pub(crate) fn probe(&self, env: &dyn PaneEnv, project: &str, id: &PaneId, on: Option<&str>) -> Result<Found, String> {
        match self {
            PaneMachine::Local => env.probe(project, id, on),
            PaneMachine::Remote(far) => far.probe(id, on),
        }
    }

    /// What pane `id`'s session is doing. Blocking.
    pub(crate) fn activity(&self, env: &dyn PaneEnv, project: &str, id: &PaneId, on: Option<&str>) -> PaneActivity {
        match self {
            PaneMachine::Local => env.activity(project, id, on),
            PaneMachine::Remote(far) => far.activity(id, on),
        }
    }
}

/// A split whose new pane has its place, waiting for the split area.
pub(crate) struct WaitingSplit {
    pub(crate) how: SplitDir,
    pub(crate) dir: PathBuf,
    /// What the new pane runs: `None` asks in the load menu.
    pub(crate) run: Option<LaunchKind>,
    /// The region that had the keyboard as it was asked for.
    pub(crate) asked_in: Focus,
}

/// One page's (or shell tab's) panes. See the module docs.
pub struct PaneSet {
    /// The page they are on, which its layout is saved under. `None` for a
    /// shell tab.
    pub(crate) page: Option<Page>,
    /// The project the panes' sessions are named after (empty for a shell
    /// tab's: `/pane/<id>`).
    pub(crate) project: String,
    /// Where its sessions run.
    pub(crate) machine: PaneMachine,
    /// Its `panes.json` (a project tab's): `None` keeps nothing there (a
    /// shell tab's layout is saved with the window).
    pub(crate) path: Option<PathBuf>,
    /// The layout as last saved, and as last looked at (`store.rs`).
    pub(crate) saved: Option<SavedLayout>,
    pub(crate) seen: Option<SavedLayout>,
    pub(crate) save_due: SaveDebounce,
    /// The restored session panes whose sessions are being looked for.
    pub(crate) restoring: HashSet<PaneId>,
    /// Where each session pane's program was when last asked (a shell
    /// tab's, saved with it: `restore-session`).
    pub(crate) cwds: HashMap<PaneId, PathBuf>,
    pub(crate) layout: Layout,
    /// Each session pane's runtime.
    pub(crate) sessions: HashMap<PaneId, PaneSession>,
    /// Each pane still choosing: its placeholder's keyboard focus.
    pub(crate) choosing: HashMap<PaneId, FocusHandle>,
    /// Each simulator pane's view.
    pub(crate) sims: HashMap<PaneId, SimPaneView>,
    /// Simulator › in the load menu, read off the UI thread at each split.
    pub(crate) sim_facts: Option<SimMenuFacts>,
    /// One session in one pane at most (catalog row 25).
    pub(crate) shown: ShownSessions,
    /// The load menu's facts, read once off the UI thread.
    pub(crate) facts: Option<PaneFacts>,
    /// Where the split area was laid out last frame, in window coordinates.
    pub(crate) area: Option<Bounds<Pixels>>,
    /// The sizes the layout is solved with: the main pane's minimum and a
    /// session pane's (20 × 5 cells of the current font, plus its insets and header).
    pub(crate) metrics: Metrics<f32>,
    /// The terminal cell's size at the last layout, in points.
    pub(crate) cell: (f32, f32),
    /// A divider being dragged.
    pub(crate) drag: Option<DividerDrag>,
    /// The last press on a divider, for a double-click.
    pub(crate) divider_press: Option<(DividerPath, Instant)>,
    /// A Close Pane that asked first: the pane, and when it asked (on the
    /// executor's clock).
    pub(crate) close_confirm: Option<(PaneId, Instant)>,
    /// The pane the open load menu is for.
    pub(crate) menu_for: Option<PaneId>,
    /// A split waiting for its directory (and the first time, the facts).
    pub(crate) splitting: bool,
    /// A split whose directory is known, waiting for the split area to be
    /// measured.
    pub(crate) split_waiting: Option<WaitingSplit>,
    /// Whether the page shows: its session panes are attached.
    pub(crate) visible: bool,
    /// Its page is gone, and its panes are being asked what they do.
    pub(crate) asking: bool,
    /// A shell tab's last pane, whose shell exited while something over the
    /// tab was in use: it closes, and the tab with it, once that is done.
    pub(crate) closes: Option<PaneId>,
}

/// A session pane's runtime. Its times are the executor's
/// ([`gpui::BackgroundExecutor::now`]): the real clock in the app, and one
/// only a test moves under test.
pub struct PaneSession {
    pub(crate) view: Entity<SessionView>,
    pub(crate) launch: PaneLaunch,
    /// Whether its link may start the session (a new or relaunched pane),
    /// or only attaches (a restored one): Try Again keeps it.
    pub(crate) spawn: bool,
    /// When its program started (a quick exit keeps the card).
    pub(crate) started: Instant,
    /// Its program ended and the pane stays: the ended card.
    pub(crate) ended: Option<Ended>,
    /// The ended card's keyboard focus (Return relaunches).
    pub(crate) card_focus: FocusHandle,
    /// Its bell rang while it wasn't focused: its edge flashes until then.
    pub(crate) bell_until: Option<Instant>,
    /// How its session ends when the pane closes.
    pub(crate) end: EndSession,
    pub(crate) end_in_background: bool,
    pub(crate) _events: Subscription,
}

impl PaneSession {
    /// Whether its program is known to have ended (its card says how), so
    /// there is nothing left to end.
    pub(crate) fn is_over(&self) -> bool {
        self.ended.as_ref().is_some_and(|e| !e.cant_attach)
    }
}

/// A simulator pane's view, and what the window hears from it.
pub struct SimPaneView {
    /// The simulator it shows (empty while one starts).
    pub(crate) id: String,
    pub(crate) view: Entity<SimView>,
    pub(crate) _events: Subscription,
}

/// An ended card's facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    /// How it ended: "exited with status 1".
    pub how: String,
    /// Its last lines on screen.
    pub lines: Vec<String>,
    /// A Quit Project or Quit Shelbi ended it: Relaunch All counts it.
    pub by_quit: bool,
    /// Its session couldn't be attached to: the card says so, and offers
    /// Try Again.
    pub cant_attach: bool,
}

/// A divider the mouse holds.
#[derive(Debug, Clone, PartialEq)]
pub struct DividerDrag {
    pub path: DividerPath,
    pub axis: Axis,
    /// How far into the gap it was pressed, in points: it stays that far
    /// from the pointer.
    pub grab: f32,
    /// What was laid out when it was pressed ([`PaneSet::arrangement`]).
    pub(crate) among: (Vec<PaneId>, Vec<DividerPath>),
}

impl PaneSet {
    /// A tab's panes laid out as `layout` (a restored one, or a shell tab's),
    /// their sessions on `machine`. Nothing is attached yet.
    pub fn with_layout(project: &str, machine: PaneMachine, layout: Layout) -> Self {
        PaneSet {
            page: None,
            project: project.to_string(),
            machine,
            path: None,
            saved: None,
            seen: None,
            save_due: SaveDebounce::default(),
            restoring: HashSet::new(),
            cwds: HashMap::new(),
            layout,
            sessions: HashMap::new(),
            choosing: HashMap::new(),
            sims: HashMap::new(),
            sim_facts: None,
            shown: ShownSessions::default(),
            facts: None,
            area: None,
            metrics: Metrics::points(Size::new(200.0, 100.0)),
            cell: (0.0, 0.0),
            drag: None,
            divider_press: None,
            close_confirm: None,
            menu_for: None,
            splitting: false,
            split_waiting: None,
            visible: true,
            asking: false,
            closes: None,
        }
    }

    /// The pane with the shell workspace `ws`'s Shell button opened here.
    pub(crate) fn workspace_shell(&self, ws: &str) -> Option<PaneId> {
        self.layout.panes().find_map(|(id, content)| match content {
            PaneContent::Session(PaneLaunch { kind: LaunchKind::WorkspaceShell(shell), .. }) if shell.workspace == ws => {
                Some(id.clone())
            }
            _ => None,
        })
    }

    #[cfg(any(test, feature = "visual-check"))]
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Whether the tab has more than its main pane.
    pub fn is_split(&self) -> bool {
        self.layout.len() > 1
    }

    /// Whether this is a shell tab's (no main pane).
    pub fn is_shell_tab(&self) -> bool {
        self.layout.tab() == panes::TabKind::Shell
    }

    /// The panes a quit ended that still show their card, in id order
    /// (Relaunch All's).
    pub fn quit_ended(&self) -> Vec<PaneId> {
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
    pub fn wants_relaunch_all(&self) -> bool {
        self.quit_ended().len() >= 2
    }

    /// Whether another pane fits under [`MAX_PANES`].
    pub fn can_split(&self) -> bool {
        self.layout.len() < MAX_PANES
    }

    /// The split area at the origin, in points: what the layout is solved
    /// in. `None` before the first frame laid it out.
    pub fn area_rect(&self) -> Option<panes::Rect<f32>> {
        let a = self.area?;
        Some(panes::Rect::new(0.0, 0.0, a.size.width.as_f32(), a.size.height.as_f32()))
    }

    /// The panes and dividers shown, in order: what a divider's path is good
    /// for. A pane that closes under a drag may leave another divider at it.
    pub(crate) fn arrangement(&self) -> Option<(Vec<PaneId>, Vec<DividerPath>)> {
        let solved = self.layout.solve(self.area_rect()?, &self.metrics);
        let panes = solved.panes.into_iter().map(|(id, _)| id).collect();
        Some((panes, solved.dividers.into_iter().map(|d| d.path).collect()))
    }

    /// The divider at `path` held from a press at `at`, in window
    /// coordinates.
    pub(crate) fn hold_divider(&self, path: DividerPath, axis: Axis, at: Point<Pixels>) -> Option<DividerDrag> {
        let solved = self.layout.solve(self.area_rect()?, &self.metrics);
        let gap = solved.dividers.iter().find(|d| d.path == path)?.rect;
        let start = if axis == Axis::Row { gap.x } else { gap.y };
        Some(DividerDrag { grab: self.along(axis, at)? - start, path, axis, among: self.arrangement()? })
    }

    /// How far `at`, in window coordinates, is into the split area.
    fn along(&self, axis: Axis, at: Point<Pixels>) -> Option<f32> {
        let into = at - self.area?.origin;
        Some(if axis == Axis::Row { into.x } else { into.y }.as_f32())
    }

    /// Bring the held divider to the pointer, `to` in window coordinates, or
    /// as near as its neighbours' minimums let it. Whether anything changed.
    /// The panes having changed under it, it is let go of.
    pub(crate) fn drag_divider(&mut self, to: Point<Pixels>) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        if self.arrangement().as_ref() != Some(&drag.among) {
            return true;
        }
        let place = self.along(drag.axis, to).zip(self.area_rect());
        let metrics = self.metrics;
        let moved = place.is_some_and(|(at, area)| self.layout.drag(&drag.path, at - drag.grab, area, &metrics));
        self.drag = Some(drag);
        if moved {
            // The next press on it is no second click.
            self.divider_press = None;
        }
        moved
    }

    /// The focused pane, when it is a session pane.
    pub fn focused_session(&self) -> Option<(&PaneId, &PaneSession)> {
        let id = self.layout.focused();
        self.sessions.get(id).map(|s| (id, s))
    }

    /// Whether the focused pane is the main pane.
    pub fn main_focused(&self) -> bool {
        self.layout.focused_content().is_main()
    }

    /// Pane `id`'s name among the window's regions ([`crate::theme::card`]).
    /// The main pane is the main area, split or not.
    pub fn region(&self, id: &PaneId) -> SharedString {
        match self.layout.main_pane() == Some(id) {
            true => card::MAIN.into(),
            false => format!("pane-{id}").into(),
        }
    }

    /// The keyboard target of pane `id`: its terminal (or its view, until
    /// it attaches), or a choosing pane's placeholder. `None` for the main
    /// pane, whose view the window focuses. An ended card has a focus of
    /// its own, its view being off screen.
    pub fn focus_target(&self, id: &PaneId, cx: &App) -> Option<FocusHandle> {
        if let Some(handle) = self.choosing.get(id) {
            return Some(handle.clone());
        }
        if let Some(sim) = self.sims.get(id) {
            return Some(sim.view.read(cx).focus_handle().clone());
        }
        let session = self.sessions.get(id)?;
        if session.ended.is_some() {
            return Some(session.card_focus.clone());
        }
        Some(session.view.read(cx).focus_target(cx))
    }

    /// The pane showing the simulator whose key is `sim` (`s3`, `mac2:s3`).
    pub fn sim_pane(&self, sim: &str) -> Option<&SimPaneView> {
        self.sims.values().find(|p| p.id == sim)
    }

    /// Whether a pane other than the main one has the keyboard.
    pub fn pane_has_keys(&self, window: &Window, cx: &App) -> bool {
        self.layout.panes().any(|(id, _)| self.focus_target(id, cx).is_some_and(|f| f.contains_focused(window, cx)))
    }

    /// Whether one of the panes' terminals holds keyboard focus (the window
    /// takes its chords from it in the capture phase).
    pub fn terminal_focused(&self, window: &Window, cx: &App) -> bool {
        self.sessions
            .values()
            .any(|s| s.ended.is_none() && s.view.read(cx).contains_focus(window, cx))
    }

    /// The directory a pane started in, for a split from it when its
    /// session can't say where it is now.
    pub fn start_dir(&self, id: &PaneId) -> Option<PathBuf> {
        self.layout.pane(id).and_then(PaneContent::dir).cloned()
    }

    /// The program in front of pane `id`'s shell, as its header and its tab
    /// show it. `None` for a shell at its prompt or a pane that runs none.
    pub fn program(&self, id: &PaneId, cx: &App) -> Option<Program> {
        let session = self.sessions.get(id).filter(|s| s.ended.is_none() && s.launch.kind.is_shell())?;
        session.view.read(cx).program(cx)
    }

    /// The icon and name in session pane `id`'s header.
    #[cfg(test)]
    pub fn header_says(&self, id: &PaneId, cx: &App) -> (Option<String>, String) {
        super::render::session_header(&self.sessions[id].launch.kind, self.program(id, cx)).says()
    }

    /// The panes' session names, for the session one pane at most shows.
    pub fn session_name(&self, id: &PaneId) -> String {
        shelbi_app::session::pane_session_name(&self.project, id)
    }

    /// Whether the split area is being measured: the tab is split, or a
    /// split is on its way. A shell tab's always is: its one pane is drawn
    /// as a pane.
    pub fn measures(&self) -> bool {
        self.is_split() || self.is_shell_tab() || self.splitting || self.split_waiting.is_some()
    }

    /// Whether each pane is drawn at its own place, on its own background
    /// (the main area under them has none): the split area was measured.
    pub fn lays_out(&self) -> bool {
        (self.is_split() || self.is_shell_tab()) && self.area.is_some()
    }

    /// Whether the tab's layout has a divider being dragged.
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }
}
