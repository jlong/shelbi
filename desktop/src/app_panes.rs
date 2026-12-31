//! The window's half of split panes (`sp-desktop-panes`): the chords, the
//! split → load menu flow, focus, close, the panes' sessions and the mouse on
//! the dividers. The state is [`PaneSet`]'s (one per page of a project tab,
//! one per shell tab, kept by [`PaneHome`] in [`ShelbiWindow::panes`]); which
//! page shows is `app_pane_pages.rs`'s; the drawing is
//! [`crate::panes::render`]'s. Everything here acts on the shown page's
//! panes, or on those of the page a handler came from.
//!
//! - **Split** (⌘\, ⇧⌘\) reads where the new pane starts off the UI thread
//!   (the focused session pane's live directory, else where it started; the
//!   main pane's workspace worktree, else the project's checkout), splits,
//!   and opens the palette's load menu for the new pane. Esc in the menu is
//!   a Shell.
//! - **A workspace's Shell** ([`ShelbiWindow::open_workspace_shell`]) is a
//!   split too, to the right of the page, whose pane runs a login shell in
//!   the worktree instead of asking. It runs on the workspace's machine, or
//!   not at all. A split from that pane, when its machine isn't the tab's,
//!   starts on the tab's machine in the project's folder, as every pane but
//!   it does.
//! - **Close** (⌘W, pane first): an editor, runner or agent still running,
//!   or a shell with a full-screen program in front, asks first; the second
//!   ⌘W within [`CLOSE_CONFIRM`] closes it. The main pane never closes, and
//!   ⌘W on it keeps the window's meaning.
//! - **Focus** stays on the focused pane across the palette, the sidebar
//!   and a page or tab switch ([`ShelbiWindow::focus_main_view`] asks the set);
//!   picking something in the sidebar focuses the main pane.

use std::time::Instant;

use gpui::{Bounds, Context, Pixels, Point, Window};
use shelbi_app::panes::{
    Arranged, Axis, DividerPath, LaunchKind, Page, PaneContent, PaneId, PaneLaunch, SplitDir, Step, WorkspaceShell,
};
use shelbi_app::session::{GridSize, NoopRelauncher, ReconnectPolicy, RetryPolicy, SessionRef, Shown};
use shelbi_app::toast::Toast;

use super::*;
use shelbi_app::panes::PaneCommand;
use crate::panes::header::HEADER_H;
use crate::panes::set::{Ended, PaneMachine, PaneSession, WaitingSplit};
use crate::panes::{self, PaneHome, PaneSet, BELL_FLASH, CLOSE_CONFIRM, RESIZE_SHARE, SPLIT_INSET_X, SPLIT_INSET_Y};
use crate::views::session_view::{OnDeath, PaneExit, SessionDeps, MAIN_AREA_SURFACE};

/// Two presses on a divider this close together are a double-click
/// (equalize), for a host whose clicks don't count themselves.
const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);

/// Where a split's new pane starts, before the facts are read.
enum StartFrom {
    /// The focused session pane: ask it, else where it started.
    Session(Option<std::sync::mpsc::Receiver<Option<std::path::PathBuf>>>, Option<std::path::PathBuf>),
    /// The main pane showing a workspace (or a review's slot): its worktree.
    Workspace(String),
    /// The main pane showing anything else: the project's checkout.
    Checkout,
    /// A workspace's Shell button: its worktree, on its machine. There is
    /// nowhere else for it to start.
    Shell(String),
}

/// What a split read off the UI thread.
struct SplitStart {
    facts: panes::PaneFacts,
    /// Where its new pane starts (`None`: the project's checkout).
    dir: Option<std::path::PathBuf>,
    /// What the new pane runs (`None`: the load menu asks).
    run: Option<LaunchKind>,
    /// Simulator › in its load menu.
    sims: shelbi_app::panes::sim_menu::SimMenuFacts,
}

impl ShelbiWindow {
    // ----- the shown page's set ---------------------------------------------------

    /// The shown page's panes, once it has split (or had a split layout
    /// saved); a shell tab's always.
    pub(crate) fn shown_panes(&self) -> Option<&PaneSet> {
        self.panes.get(&self.pane_home()?)
    }

    /// What the registry lists the pane commands by
    /// (`CommandModel::panes`): the shown page's layout, one that never split
    /// being one main pane. `None` for what can't split: Settings, the New
    /// tab, the chooser, and a remote tab whose machine isn't up (its
    /// machine screen).
    pub(crate) fn pane_model(&self) -> Option<shelbi_app::panes::PaneModel> {
        let at = self.pane_home()?;
        if let Some(set) = self.panes.get(&at) {
            return Some(set.layout.pane_model());
        }
        if self.chooser {
            return None;
        }
        self.pane_machine()?;
        Some(shelbi_app::panes::Layout::project().pane_model())
    }

    pub(crate) fn shown_panes_mut(&mut self) -> Option<&mut PaneSet> {
        let id = self.pane_home()?;
        self.panes.get_mut(&id)
    }

    /// The panes `at` while they show: a handler from a frame drawn before a
    /// page or tab switch finds nothing.
    pub(crate) fn panes_of(&mut self, at: &PaneHome) -> Option<&mut PaneSet> {
        if self.pane_home().as_ref() != Some(at) {
            return None;
        }
        self.panes.get_mut(at)
    }

    /// Whether the panes `at` are the ones that show.
    pub(crate) fn pane_home_shown(&self, at: &PaneHome) -> bool {
        self.pane_home().as_ref() == Some(at)
    }

    /// The shown page's panes, made on its first split (kept in the project's
    /// `panes.json` from then on). `None` when the tab's machine
    /// can't take panes yet (a remote tab still connecting).
    fn ensure_shown_panes(&mut self, cx: &App) -> Option<&mut PaneSet> {
        let id = self.pane_home()?;
        if !self.panes.contains_key(&id) {
            if self.chooser {
                // A shell tab always has its set.
                return None;
            }
            let machine = self.pane_machine()?;
            let project = self.project_handle.name().to_string();
            let mut set = PaneSet::with_layout(&project, machine, shelbi_app::panes::Layout::project());
            set.page = id.page.clone();
            // Read once per tab, not per page.
            set.facts = self.panes.iter().find(|(at, set)| at.tab == id.tab && set.facts.is_some()).and_then(|(_, set)| set.facts.clone());
            set.keep_in(panes::env(cx).layout_path(self.project_handle.key()));
            self.panes.insert(id.clone(), set);
        }
        self.panes.get_mut(&id)
    }

    /// Where the shown project tab's panes run: here, or on the remote
    /// tab's machine over its link (`None` while that isn't up).
    pub(crate) fn pane_machine(&self) -> Option<PaneMachine> {
        let key = self.project_handle.key();
        let Some(host) = key.host() else {
            return Some(PaneMachine::Local);
        };
        let remote = self.hosts.get(host)?.remote.as_ref()?;
        let sessions = remote.sessions()?.clone();
        let checkout = Some(remote.session.path.clone()).filter(|p| !p.is_empty()).map(std::path::PathBuf::from);
        Some(PaneMachine::Remote(panes::remote::RemotePanes {
            host: host.to_string(),
            project: key.name.clone(),
            sessions,
            link: remote.link.clone(),
            files: self.project_handle.link.clone(),
            checkout,
            ends: self.far_ends.clone(),
        }))
    }

    /// Whether the window draws panes: not Settings alone, the New tab, the
    /// chooser or a machine screen, which take the main area's place.
    pub(crate) fn panes_show(&self, cx: &App) -> bool {
        !self.settings_alone() && (!self.chooser || (self.shell.is_some() && self.new_tab.is_none())) && self.machine_screen(cx).is_none()
    }

    /// Whether a divider is being dragged in the shown page (the window
    /// holds its terminals' resizes until it's let go).
    pub(crate) fn panes_dragging(&self) -> bool {
        self.shown_panes().is_some_and(PaneSet::dragging)
    }

    // ----- keys ------------------------------------------------------------------

    /// Run a pane command in the shown page: a pane chord, the palette's pane
    /// rows or a Window ▸ Panes item (the registry's `Effect::Pane`). The
    /// shared arrange moves focus, resizes (5% a step), swaps, zooms and
    /// equalizes; a split and Close Pane are this window's own. ⌘W reaches
    /// Close Pane through the window's Close ([`Self::close_focused_pane`]).
    pub(crate) fn run_pane_command(&mut self, cmd: PaneCommand, window: &mut Window, cx: &mut Context<Self>) {
        // A name's field would keep the keyboard from the pane.
        self.commit_rename(window, cx);
        let arranged = match cmd {
            PaneCommand::SplitRight => Arranged::Split(SplitDir::Right),
            PaneCommand::SplitDown => Arranged::Split(SplitDir::Down),
            PaneCommand::Close => Arranged::Close,
            _ => {
                let Some(set) = self.shown_panes_mut() else {
                    return;
                };
                if !set.is_split() {
                    return;
                }
                set.close_confirm = None;
                let area = set.area_rect();
                let metrics = set.metrics;
                set.layout.arrange(cmd, Step::Share(RESIZE_SHARE), area, &metrics)
            }
        };
        match arranged {
            Arranged::Split(how) => return self.split_pane(how, window, cx),
            Arranged::Close => {
                self.close_focused_pane(window, cx);
                return;
            }
            Arranged::Focused { .. } => {
                self.client.focus_main();
                self.focus_main_view(window, cx);
            }
            Arranged::InPlace => {}
        }
        cx.notify();
    }

    // ----- split and load --------------------------------------------------------

    /// Split the shown page's focused pane `how`, once where the new pane
    /// starts is known, and open the load menu for it.
    fn split_pane(&mut self, how: SplitDir, window: &mut Window, cx: &mut Context<Self>) {
        self.split(how, None, window, cx);
    }

    /// The shown workspace's Shell (its toolbar's button, its panel's row and
    /// that row's key): the shell this already opened on the page takes the
    /// keyboard, started again in its place when it has ended; with none, one
    /// opens to the right.
    pub(crate) fn open_workspace_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.pane_home() else {
            return;
        };
        let Some(Page::Workspace(ws)) = at.page.clone() else {
            return;
        };
        let Some((set, id)) = self.panes.get_mut(&at).and_then(|set| {
            let id = set.workspace_shell(&ws)?;
            Some((set, id))
        }) else {
            self.split(SplitDir::Right, Some(ws), window, cx);
            return;
        };
        if set.sessions.get(&id).is_some_and(|s| s.ended.is_some()) {
            self.restart_pane(&at, &id, Some(true), window, cx);
            return;
        }
        set.close_confirm = None;
        set.layout.focus_pane(&id);
        self.client.focus_main();
        self.focus_main_view(window, cx);
        cx.notify();
    }

    /// Split the shown page `how`: its focused pane, the new one asking what
    /// to run, or, for the `shell_of` a workspace, its main pane, the new one
    /// running that shell.
    fn split(&mut self, how: SplitDir, shell_of: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.pane_home() else {
            return;
        };
        let workspace = if self.chooser { None } else { self.main_pane_workspace(cx) };
        let page_workspace = workspace.clone();
        let asked_in = self.client.focus();
        let Some(set) = self.ensure_shown_panes(cx) else {
            // A simulator waiting for this split would open in the next one.
            self.sim_waiting_split = None;
            if !self.chooser {
                self.show_toast(Some(Toast::info("This tab's machine isn't connected yet.")), cx);
            }
            return;
        };
        if set.splitting || set.split_waiting.is_some() {
            self.sim_waiting_split = None;
            return;
        }
        if !set.can_split() {
            self.sim_waiting_split = None;
            let why = shelbi_app::panes::SplitRefused::TooMany.to_string();
            self.show_toast(Some(Toast::info(why)), cx);
            return;
        }
        let from = match (shell_of, set.focused_session()) {
            (Some(ws), _) => StartFrom::Shell(ws),
            // Its folder is another machine's, where the new pane won't be.
            (None, Some((_, s))) if s.launch.kind.machine().is_some() => StartFrom::Checkout,
            (None, Some((id, s))) => StartFrom::Session(s.view.read(cx).ask_cwd(cx), set.start_dir(id)),
            (None, None) => match (set.main_focused(), workspace) {
                (true, Some(ws)) => StartFrom::Workspace(ws),
                (true, None) => StartFrom::Checkout,
                // A pane still choosing: where it was going to start.
                (false, _) => StartFrom::Session(None, set.start_dir(&set.layout.focused().clone())),
            },
        };
        set.splitting = true;
        // Measured afresh: the window may have changed since the last split.
        set.area = None;
        let facts = set.facts.clone();
        let project = set.project.clone();
        let machine = set.machine.clone();
        let env = panes::env(cx);
        let sims = crate::sims::sims_on(cx, &machine);
        let source = self.project_handle.source.clone();
        // Simulator › is the machine's the page's workspace runs on: the
        // hub's (this Mac, or a remote tab's host), or another of the
        // project's machines'.
        let sim_workspace = page_workspace;
        let work = cx.background_executor().spawn(async move {
            // Simulator › is read while the rest is: the tools, or another
            // machine, take a moment.
            let sim_facts = {
                let (tx, rx) = std::sync::mpsc::channel();
                let (env, project, machine, source) = (env.clone(), project.clone(), machine.clone(), source.clone());
                std::thread::spawn(move || {
                    let place = |ws: String| match &machine {
                        PaneMachine::Local => env.workspace_place(&project, &ws),
                        PaneMachine::Remote(far) => far.workspace_place(&*source, &ws),
                    };
                    let on = sim_workspace.and_then(|ws| place(ws).ok()).and_then(|p| p.machine);
                    let _ = tx.send(sims.menu_facts(&shelbi_app::sim_remote::SimOn::new(project, on)));
                });
                rx
            };
            let facts = match (facts, &machine) {
                (Some(f), _) => Ok(f),
                (None, PaneMachine::Local) => env.facts(&project),
                (None, PaneMachine::Remote(far)) => far.facts(),
            };
            // A far Shelbi too old for panes says so (catalog row 31).
            let facts = facts.map_err(|why| format!("Couldn't split: {why}"))?;
            let place = |ws: &str| match &machine {
                PaneMachine::Local => env.workspace_place(&project, ws),
                PaneMachine::Remote(far) => far.workspace_place(&*source, ws),
            };
            let mut run = None;
            let dir = match from {
                StartFrom::Session(rx, start) => {
                    // A far pane's answer crosses the link.
                    let wait = match &machine {
                        PaneMachine::Local => std::time::Duration::from_millis(500),
                        PaneMachine::Remote(_) => std::time::Duration::from_secs(3),
                    };
                    rx.and_then(|rx| rx.recv_timeout(wait).ok().flatten()).or(start)
                }
                StartFrom::Workspace(ws) => match place(&ws) {
                    Ok(place) => place.machine.is_none().then_some(place.dir),
                    Err(error) => {
                        tracing::info!(ws, %error, "no worktree to split in");
                        None
                    }
                },
                StartFrom::Shell(ws) => {
                    let place = place(&ws).map_err(|why| format!("Couldn't open a shell: {why}"))?;
                    run = Some(LaunchKind::WorkspaceShell(WorkspaceShell { workspace: ws, machine: place.machine }));
                    Some(place.dir)
                }
                StartFrom::Checkout => None,
            };
            // Another machine's answer crosses a link.
            let wait = std::time::Duration::from_secs(if matches!(machine, PaneMachine::Local) { 2 } else { 4 });
            let sims = sim_facts.recv_timeout(wait).unwrap_or_else(|_| {
                shelbi_app::panes::sim_menu::SimMenuFacts::unavailable(
                    "The simulator tools didn't answer in time. Split again to look again.",
                )
            });
            Ok(SplitStart { facts, dir, run, sims })
        });
        cx.spawn_in(window, async move |this, cx| {
            let start = work.await;
            this.update_in(cx, |this, window, cx| this.finish_split(&at, how, asked_in, start, window, cx)).ok();
        })
        .detach();
    }

    /// The workspace the main pane shows (a workspace's view, or the slot a
    /// shown review is loaded on), where a split from it starts.
    fn main_pane_workspace(&self, cx: &App) -> Option<String> {
        match &self.route {
            Route::Review => self.review.as_ref().and_then(|r| r.read(cx).info()).map(|i| i.slot),
            Route::View => workspace_name(self.client.view()).map(str::to_string),
            Route::Settings(_) | Route::Result => None,
        }
    }

    /// The split `how` of the panes `at` has what it needs, or the line that
    /// says why it can't be made.
    fn finish_split(
        &mut self,
        at: &PaneHome,
        how: SplitDir,
        asked_in: Focus,
        start: Result<SplitStart, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(set) = self.panes_of(at) else {
            return;
        };
        set.splitting = false;
        let SplitStart { facts, dir, run, sims } = match start {
            Ok(start) => start,
            Err(line) => {
                self.sim_waiting_split = None;
                let Some(set) = self.panes_of(at) else {
                    return;
                };
                // The tab stays as it was.
                if !set.is_split() && !set.is_shell_tab() {
                    set.write();
                    self.panes.remove(at);
                }
                self.show_toast(Some(Toast::error(line)), cx);
                return;
            }
        };
        let dir = dir
            .or_else(|| facts.checkout.clone())
            .unwrap_or_else(|| facts.home.clone());
        set.facts = Some(facts);
        set.sim_facts = Some(sims);
        // The split area is measured on the frame after the split was asked
        // for (a tab of one pane draws its view bare): until then it waits.
        set.split_waiting = Some(WaitingSplit { how, dir, run, asked_in });
        cx.notify();
        self.run_waiting_split(window, cx);
    }

    /// Carry out the shown page's split that waits for the split area's
    /// bounds, once a frame has measured them (each frame asks). The new pane
    /// takes the keyboard, and its load menu opens, unless the user has been
    /// to something else since they asked: then it waits there, its menu a
    /// press or Return away.
    pub(crate) fn run_waiting_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.pane_home() else {
            return;
        };
        let beside = self.pane_ids_beside(&at);
        let free = self.main_may_take_keys(window, cx);
        // Still in the sidebar it was asked from is nowhere else.
        let in_sidebar = self.client.focus() == Focus::Sidebar && !self.keys_in_use(window, cx);
        let menu_up = self.pane_menu.is_open() || self.image_menu.is_some() || self.sim_pill_menu.is_some();
        // Simulators…' Open in Pane waits for this split.
        let ready = self.panes_of(&at).is_some_and(|s| s.area_rect().is_some() && s.split_waiting.is_some());
        let sim = if ready { self.sim_waiting_split.take() } else { None };
        let Some(set) = self.panes_of(&at) else {
            return;
        };
        let Some(area) = set.area_rect() else {
            return;
        };
        let Some(WaitingSplit { how, dir, run, asked_in }) = set.split_waiting.take() else {
            return;
        };
        let take_keys = !menu_up && (free || (in_sidebar && asked_in == Focus::Sidebar));
        let at = &at;
        let metrics = set.metrics;
        let sessions: Vec<PaneId> = set.sessions.keys().cloned().collect();
        // A workspace's shell opens beside the page, whichever pane has focus,
        // and a pill's simulator beside the pill's pane.
        let focused = set.layout.focused().clone();
        if let Some(main) = set.layout.main_pane().filter(|_| run.is_some()).cloned() {
            set.layout.focus_pane(&main);
        }
        if let Some(beside) = sim.as_ref().and_then(|s| s.beside.as_ref()) {
            set.layout.focus_pane(beside);
        }
        // Open in Pane's simulator has its pill on the pane split, if it has none.
        let sim_from = sim
            .as_ref()
            .filter(|s| s.pill_there)
            .and_then(|_| shelbi_app::panes::sim_pills::opened_from(at.page.as_ref(), &set.layout, None));
        let split = set.layout.split_avoiding(how, dir, area, &metrics, &|id| sessions.contains(id) || beside.contains(id));
        match split {
            Ok(id) => {
                set.close_confirm = None;
                set.choosing.insert(id.clone(), cx.focus_handle());
                match run {
                    Some(kind) => self.load_into(at, &id, kind, take_keys, window, cx),
                    // Simulators…' Open in Pane: the new pane shows it.
                    None if sim.is_some() => {
                        let sim = sim.expect("just looked");
                        self.sim_into(at, &id, sim.choice, sim_from, window, cx);
                        if take_keys {
                            self.client.focus_main();
                            self.focus_main_view(window, cx);
                        }
                    }
                    None if !take_keys => {}
                    None => {
                        self.client.focus_main();
                        self.focus_main_view(window, cx);
                        self.pane_open_menu(at, &id, window, cx);
                    }
                }
            }
            Err(why) => {
                set.layout.focus_pane(&focused);
                self.show_toast(Some(Toast::info(why.to_string())), cx);
            }
        }
        cx.notify();
    }

    /// Open the palette's load menu for pane `id` (a pane still choosing:
    /// just split, or left choosing when its menu went away).
    pub(crate) fn pane_open_menu(&mut self, at: &PaneHome, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes_of(at) else {
            return;
        };
        let Some(PaneContent::Choosing { dir }) = set.layout.pane(id).cloned() else {
            return;
        };
        set.layout.focus_pane(id);
        let Some(facts) = set.facts.clone() else {
            return;
        };
        set.menu_for = Some(id.clone());
        let sims = set.sim_facts.clone();
        let menu = shelbi_app::panes::menu::load_menu(&facts.menu, &dir, Some(&facts.home), sims.as_ref());
        let palette = shelbi_app::overlay::palette::Palette::for_menu(menu);
        self.open_overlay(
            ActiveOverlay::Palette {
                palette,
                scroll: gpui::ScrollHandle::new(),
            },
            window,
            cx,
        );
    }

    /// The load menu's pick: the pane it was opened for loads it.
    pub(crate) fn load_pane(&mut self, kind: LaunchKind, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlay(window, cx);
        let Some(at) = self.pane_home() else {
            return;
        };
        let Some(set) = self.panes_of(&at) else {
            return;
        };
        let Some(id) = set.menu_for.take() else {
            return;
        };
        self.load_into(&at, &id, kind, true, window, cx);
    }

    /// Pane `id`, still choosing, runs `kind`, and with `take_keys` takes the
    /// keyboard.
    fn load_into(
        &mut self,
        at: &PaneHome,
        id: &PaneId,
        kind: LaunchKind,
        take_keys: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(set) = self.panes_of(at) else {
            return;
        };
        let Some(PaneContent::Choosing { dir }) = set.layout.pane(id).cloned() else {
            return;
        };
        // A session another pane already shows isn't shown twice: that
        // pane takes focus, and this one stays choosing (catalog row 25).
        if let Some(other) = set.shown.pane_of(&set.session_name(id)).filter(|o| *o != id).cloned() {
            set.layout.focus_pane(&other);
            if take_keys {
                self.client.focus_main();
                self.focus_main_view(window, cx);
            }
            cx.notify();
            return;
        }
        let launch = PaneLaunch { kind, dir };
        if set.layout.load(id, launch.clone()).is_err() {
            return;
        }
        set.choosing.remove(id);
        self.start_pane(at, id, launch, true, None, window, cx);
        if take_keys {
            self.client.focus_main();
            self.focus_main_view(window, cx);
        }
        cx.notify();
    }

    /// Start (or attach to) pane `id`'s session, in a view of its own: with
    /// `spawn`, a connect starts it when nothing runs under its name (a new
    /// or relaunched pane); without, it only attaches (a restored one). With
    /// `ended`, the pane shows that card instead, and its view stays idle
    /// until a Relaunch or Try Again. The page needn't show: a hidden page's
    /// view attaches when it next shows.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_pane(
        &mut self,
        at: &PaneHome,
        id: &PaneId,
        launch: PaneLaunch,
        spawn: bool,
        ended: Option<Ended>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let env = panes::env(cx);
        let Some(set) = self.panes.get_mut(at) else {
            return;
        };
        let name = set.session_name(id);
        if ended.is_none() {
            if let Shown::AlreadyIn(other) = set.shown.show(&name, id) {
                // One session in one pane at most (catalog row 25).
                set.layout.focus_pane(&other);
                return;
            }
        }
        let project = set.project.clone();
        let size = set.grid_of(id);
        let link = set.machine.link(&*env, &project, id, &launch, size, spawn);
        let (inset_x, inset_y) = set.pane_insets();
        let attach = ended.is_none() && set.visible;
        let deps = SessionDeps {
            connector: link.connector,
            relauncher: std::sync::Arc::new(NoopRelauncher),
            retry: RetryPolicy::default(),
            reconnect: ReconnectPolicy::default(),
            clock: std::rc::Rc::new(Instant::now),
        };
        let handle = window.window_handle();
        let view_name = format!("pane/{id}");
        let view = cx.new(|cx| {
            let mut view = SessionView::new(&project, SessionRef::Pane(id.clone()), &view_name, handle, deps, None, cx);
            view.set_on_death(OnDeath::Pane);
            view.set_surface(MAIN_AREA_SURFACE);
            view.set_inset_x(inset_x);
            view.set_inset_y(inset_y, inset_y);
            if attach {
                view.show(cx);
            }
            view
        });
        let events = self.watch_pane(at, id, &view, window, cx);
        let Some(set) = self.panes.get_mut(at) else {
            return;
        };
        let shell_tab = set.is_shell_tab();
        if let Some(old) = set.sessions.insert(
            id.clone(),
            PaneSession {
                view,
                launch,
                spawn,
                started: cx.background_executor().now(),
                ended,
                bell_until: None,
                card_focus: cx.focus_handle(),
                end: link.end,
                end_in_background: link.end_in_background,
                _events: events,
            },
        ) {
            old.view.update(cx, |v, cx| v.hide(cx));
        }
        if shell_tab {
            self.sync_shell_ends(window, cx);
        }
    }

    /// Hear what the view of pane `id`, one of the panes `at`, says.
    pub(crate) fn watch_pane(
        &mut self,
        at: &PaneHome,
        id: &PaneId,
        view: &Entity<SessionView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Subscription {
        let (at, id) = (at.clone(), id.clone());
        cx.subscribe_in(view, window, move |this, _, event: &SessionViewEvent, window, cx| {
            this.pane_session_event(&at, &id, event, window, cx)
        })
    }

    /// What pane `id`'s view said.
    fn pane_session_event(
        &mut self,
        at: &PaneHome,
        id: &PaneId,
        event: &SessionViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // Its terminal took focus (a click on the focused pane): the
            // pane is the focused one.
            SessionViewEvent::Focused => {
                if let Some(set) = self.panes_of(at) {
                    set.layout.focus_pane(id);
                    self.client.focus_main();
                    cx.notify();
                }
            }
            SessionViewEvent::PaneEnded(exit) => self.pane_ended(at, id, exit.clone(), window, cx),
            SessionViewEvent::PaneFailed(why) => self.pane_failed(at, id, why.clone(), window, cx),
            SessionViewEvent::Bell => {
                let Some(set) = self.panes.get_mut(at) else {
                    return;
                };
                if set.layout.focused() == id {
                    return;
                }
                if let Some(s) = set.sessions.get_mut(id) {
                    s.bell_until = Some(cx.background_executor().now() + BELL_FLASH);
                }
                let timer = cx.background_executor().timer(BELL_FLASH);
                cx.spawn(async move |this, cx| {
                    timer.await;
                    this.update(cx, |_, cx| cx.notify()).ok();
                })
                .detach();
                cx.notify();
            }
            // Its header says so, and its shell tab.
            SessionViewEvent::Program => cx.notify(),
            SessionViewEvent::Ended => {}
        }
    }

    /// Pane `id`'s program ended. A shell or editor that exits cleanly,
    /// after its first [`shelbi_app::panes::QUICK_EXIT`], closes its pane
    /// (catalog row 1); anything else keeps it, with an ended card (rows 2
    /// and 3). The rule is [`shelbi_app::panes::ExitRule`]'s.
    fn pane_ended(&mut self, at: &PaneHome, id: &PaneId, exit: PaneExit, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes.get_mut(at) else {
            return;
        };
        let Some(session) = set.sessions.get_mut(id) else {
            return;
        };
        let closes = shelbi_app::panes::ExitRule::default().closes(
            &session.launch.kind,
            exit.exited.as_ref(),
            cx.background_executor().now().saturating_duration_since(session.started),
        );
        // Quit Shelbi ends every session: none of them is the user's doing.
        if closes && !super::launch_host::settled(cx) {
            self.pane_closes(at, id, window, cx);
            return;
        }
        session.ended = Some(Ended {
            how: shelbi_app::session::exit_line(exit.exited.as_ref()),
            lines: exit.lines,
            by_quit: false,
            cant_attach: false,
        });
        set.shown.release(id);
        // The card takes the keyboard where the terminal had it.
        if self.pane_may_take_keys(at, id, window, cx) {
            self.focus_main_view(window, cx);
        }
        cx.notify();
    }

    /// Pane `id`'s session couldn't be attached to, after the connect's
    /// retries. Its name is looked under first: a session that ended while
    /// nobody watched (the tab hidden, the app quit) closes or shows how it
    /// ended, as a restore does (row 8); otherwise its card says it can't
    /// attach, with Try Again, Relaunch and Close Pane (plan 2.5). Never a
    /// second session under its name.
    fn pane_failed(&mut self, at: &PaneHome, id: &PaneId, why: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes.get_mut(at) else {
            return;
        };
        let Some(session) = set.sessions.get_mut(id) else {
            return;
        };
        session.view.update(cx, |v, cx| v.hide(cx));
        set.shown.release(id);
        let launch = session.launch.clone();
        let (project, machine) = (set.project.clone(), set.machine.clone());
        let env = panes::env(cx);
        let (look, on) = (id.clone(), launch.kind.machine().map(str::to_string));
        let work = cx.background_executor().spawn(async move {
            crate::panes::store::look_for_session(&|| machine.probe(&*env, &project, &look, on.as_deref()))
        });
        let (at, id) = (at.clone(), id.clone());
        cx.spawn_in(window, async move |this, cx| {
            let restored = work.await;
            this.update_in(cx, |this, window, cx| this.pane_failed_found(&at, &id, launch, restored, why, window, cx))
                .ok();
        })
        .detach();
    }

    /// What pane `id`'s name had behind it after its attach failed.
    #[allow(clippy::too_many_arguments)]
    fn pane_failed_found(
        &mut self,
        at: &PaneHome,
        id: &PaneId,
        launch: PaneLaunch,
        restored: crate::panes::store::Restored,
        why: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::panes::store::{outcome, Outcome, Restored};
        let ended = match restored {
            // Gone: closes, or its card says how it ended.
            Restored::Gone(_) => match outcome(&launch, restored) {
                Outcome::Close => {
                    self.pane_closes(at, id, window, cx);
                    return;
                }
                Outcome::Card(ended) => ended,
                Outcome::Attach | Outcome::Recreate => Ended::cant_attach(why),
            },
            // Running, but it wouldn't take the attach; or the look failed.
            Restored::Live | Restored::Unreachable | Restored::Failed(_) => Ended::cant_attach(why),
        };
        let Some(session) = self.panes.get_mut(at).and_then(|set| set.sessions.get_mut(id)) else {
            return;
        };
        session.ended = Some(ended);
        if self.pane_may_take_keys(at, id, window, cx) {
            self.focus_main_view(window, cx);
        }
        self.sync_shell_ends(window, cx);
        cx.notify();
    }

    /// The ended card's Relaunch: a fresh session under the same name, the
    /// launch resolved again now (the current editor setting, the agent's
    /// current runner) in the pane's saved directory.
    pub(crate) fn pane_relaunch(&mut self, at: &PaneHome, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        self.restart_pane(at, id, Some(true), window, cx);
    }

    /// The can't-attach card's Try Again: the same link again (a restored
    /// pane only attaches; a new one may still start its session).
    pub(crate) fn pane_try_again(&mut self, at: &PaneHome, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        self.restart_pane(at, id, None, window, cx);
    }

    /// Start pane `id` over: with `spawn` (a relaunch) or as it was linked
    /// (`None`: Try Again).
    fn restart_pane(&mut self, at: &PaneHome, id: &PaneId, spawn: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.pane_home_shown(at);
        let Some(set) = self.panes.get_mut(at) else {
            return;
        };
        let Some(old) = set.sessions.remove(id) else {
            return;
        };
        set.shown.release(id);
        if shown {
            set.layout.focus_pane(id);
        }
        let launch = old.launch.clone();
        let spawn = spawn.unwrap_or(old.spawn);
        old.view.update(cx, |v, cx| v.hide(cx));
        drop(old);
        self.start_pane(at, id, launch, spawn, None, window, cx);
        if shown {
            self.client.focus_main();
            self.focus_main_view(window, cx);
        }
        cx.notify();
    }

    /// The band's Relaunch All: every pane a quit ended, each under its own
    /// name (plan 2.5).
    pub(crate) fn pane_relaunch_all(&mut self, at: &PaneHome, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.panes.get(at).map(PaneSet::quit_ended).unwrap_or_default();
        for id in &ids {
            self.restart_pane(at, id, Some(true), window, cx);
        }
    }

    // ----- close -----------------------------------------------------------------

    /// ⌘W, pane first: close the shown page's focused pane when the tab is
    /// split and it isn't the main pane (asking first when it's busy).
    /// False when ⌘W is the window's.
    pub(crate) fn close_focused_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(at) = self.pane_home() else {
            return false;
        };
        let Some(set) = self.panes_of(&at) else {
            return false;
        };
        if !(set.is_split() || set.is_shell_tab()) || set.main_focused() {
            return false;
        }
        let id = set.layout.focused().clone();
        let now = cx.background_executor().now();
        let confirmed = matches!(&set.close_confirm, Some((p, at)) if *p == id && now.duration_since(*at) < CLOSE_CONFIRM);
        if !confirmed {
            if let Some(what) = self.pane_busy(&at, &id, cx) {
                if let Some(set) = self.panes_of(&at) {
                    set.close_confirm = Some((id, now));
                }
                let again = crate::keys::app_label("super-w");
                self.show_toast(Some(Toast::info(format!("{what} is running: {again} again to close its pane"))), cx);
                return true;
            }
        }
        self.pane_close(&at, &id, window, cx);
        true
    }

    /// What pane `id` runs that a close should ask about: an editor, runner
    /// or agent still running, or a shell with a full-screen program in
    /// front (catalog row 26). A shell at its prompt, an ended card and a
    /// pane still choosing close at once.
    fn pane_busy(&self, at: &PaneHome, id: &PaneId, cx: &App) -> Option<String> {
        let set = self.panes.get(at)?;
        let s = set.sessions.get(id)?;
        if s.ended.is_some() {
            return None;
        }
        if s.launch.kind.is_shell() && !s.view.read(cx).on_alt_screen(cx) {
            return None;
        }
        let home = set.facts.as_ref().map(|f| f.home.clone()).unwrap_or_default();
        Some(shelbi_app::panes::launch::describe(&s.launch, &home))
    }

    /// The user closes pane `id`: the keyboard goes to the pane focused
    /// before it.
    pub(crate) fn pane_close(&mut self, at: &PaneHome, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let take_keys = self.pane_home_shown(at);
        self.remove_pane(at, id, take_keys, window, cx);
    }

    /// Pane `id` closes by itself (its shell exited): the keyboard goes to
    /// the pane focused before it only if this one had it. The last pane of
    /// the shell tab that shows takes the tab and all over it along, so it
    /// waits until nothing there is in use
    /// ([`Self::close_waiting_shell_tabs`]). The tab's own name being edited
    /// is no reason to wait: it goes with the tab.
    pub(crate) fn pane_closes(&mut self, at: &PaneHome, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.panes.get(at).is_some_and(|set| set.is_shell_tab() && set.layout.len() == 1);
        if last && self.shows(&at.tab) && !self.renames(&at.tab) && !self.main_may_take_keys(window, cx) {
            if let Some(set) = self.panes.get_mut(at) {
                set.closes = Some(id.clone());
            }
            cx.notify();
            return;
        }
        let take_keys = self.pane_may_take_keys(at, id, window, cx);
        self.remove_pane(at, id, take_keys, window, cx);
    }

    /// The shell tabs whose last pane waited to close ([`Self::pane_closes`])
    /// and needn't any more: nothing over them is in use, or another tab
    /// shows.
    pub(crate) fn waiting_shell_tabs(&self, window: &Window, cx: &App) -> Vec<(PaneHome, PaneId)> {
        let waiting = self.panes.iter().filter_map(|(at, set)| Some((at.clone(), set.closes.clone()?)));
        waiting.filter(|(at, _)| !self.shows(&at.tab) || self.main_may_take_keys(window, cx)).collect()
    }

    /// Close [`Self::waiting_shell_tabs`].
    pub(crate) fn close_waiting_shell_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (at, id) in self.waiting_shell_tabs(window, cx) {
            if let Some(set) = self.panes.get_mut(&at) {
                set.closes = None;
            }
            self.pane_closes(&at, &id, window, cx);
        }
    }

    /// Close pane `id`, ending its session; focus goes to the pane focused
    /// before it, and with `take_keys` so does the keyboard. The main pane
    /// never closes (catalog row 27). A shell tab's last pane closes its tab.
    fn remove_pane(&mut self, at: &PaneHome, id: &PaneId, take_keys: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes.get_mut(at) else {
            return;
        };
        if set.is_shell_tab() && set.layout.len() == 1 {
            let tab = at.tab.clone();
            self.close_shell_tab(&tab, window, cx);
            return;
        }
        if let Err(why) = set.layout.close(id) {
            let why = why.to_string();
            self.show_toast(Some(Toast::info(why)), cx);
            return;
        }
        set.close_confirm = None;
        set.choosing.remove(id);
        // Its simulator keeps running: dropping the view lets go of its link.
        set.sims.remove(id);
        set.shown.release(id);
        if set.menu_for.as_ref() == Some(id) {
            set.menu_for = None;
        }
        let mut ending = None;
        if let Some(s) = set.sessions.remove(id) {
            s.view.update(cx, |v, cx| {
                v.note_deliberate_close();
                v.hide(cx);
            });
            ending = set.ending(&s);
        }
        set.restoring.remove(id);
        let shell_tab = set.is_shell_tab();
        self.end_sessions(ending.into_iter().collect(), cx);
        if shell_tab {
            self.sync_shell_ends(window, cx);
        }
        if take_keys {
            self.client.focus_main();
            self.focus_main_view(window, cx);
        }
        cx.notify();
    }

    // ----- focus -----------------------------------------------------------------

    /// Whether something other than the main area has the keyboard, whichever
    /// region is focused under it: an overlay, a dialog, Settings, a menu, a
    /// name being edited, a page's provider panel, a job's panel over a pane.
    pub(crate) fn keys_in_use(&self, window: &Window, cx: &App) -> bool {
        self.overlay.is_some()
            || self.modal_open()
            || matches!(self.route, Route::Settings(_))
            || self.tab_menu.is_open()
            || self.switcher.is_open()
            || self.renaming()
            || [&self.orch_switch, &self.worker_switch].into_iter().flatten().any(|p| p.read(cx).has_keys(window, cx))
            || self.job_panel_has_keys(window, cx)
    }

    /// Whether the main area may take the keyboard now. Whatever finishes on
    /// its own (a pane ending, failing to attach or coming back, a split's
    /// load menu) asks this before it moves the keyboard; what the user does
    /// to a pane moves it regardless.
    pub(crate) fn main_may_take_keys(&self, window: &Window, cx: &App) -> bool {
        self.client.focus() == Focus::Main && !self.keys_in_use(window, cx)
    }

    /// Whether pane `id`, which changed by itself, may take or hand on the
    /// keyboard: it is the shown page's focused pane, and
    /// [`Self::main_may_take_keys`].
    pub(crate) fn pane_may_take_keys(&self, at: &PaneHome, id: &PaneId, window: &Window, cx: &App) -> bool {
        self.pane_home_shown(at)
            && self.panes.get(at).is_some_and(|set| set.layout.focused() == id)
            && self.main_may_take_keys(window, cx)
    }

    /// What had the keyboard for a while closed: it goes back to `before`.
    /// When that is gone, or the focus has moved to another pane meanwhile
    /// (its own closed, a split was made), it goes to its region.
    pub(crate) fn give_keys_back(&mut self, before: Option<gpui::FocusHandle>, window: &mut Window, cx: &mut Context<Self>) {
        let in_main = self.client.focus() == Focus::Main;
        let pane = self.focused_pane_target(cx).filter(|_| in_main);
        let stands = |f: &gpui::FocusHandle| {
            // The switcher's button is in the tab bar, beside the element the
            // window's own focus is on.
            *f == self.switcher_focus
                || self.job_panel_holds(f, window, cx)
                || pane.as_ref().map_or(self.focus_handle.contains(f, window), |pane| pane.contains(f, window))
        };
        match before.filter(stands) {
            Some(before) => before.focus(window, cx),
            None if in_main => self.focus_main_view(window, cx),
            None => self.focus_handle.focus(window, cx),
        }
    }

    /// The keyboard target of the shown page's focused pane, when that isn't
    /// the main pane (whose view [`Self::focus_main_view`] picks as before).
    pub(crate) fn focused_pane_target(&self, cx: &App) -> Option<gpui::FocusHandle> {
        let set = self.shown_panes().filter(|s| s.is_split() || s.is_shell_tab())?;
        if set.main_focused() {
            return None;
        }
        set.focus_target(set.layout.focused(), cx)
    }

    /// Something was picked to show in the main pane (a sidebar row, a
    /// view's chord, a review): the main pane takes focus.
    pub(crate) fn focus_main_pane(&mut self) {
        if let Some(set) = self.shown_panes_mut() {
            if let Some(main) = set.layout.main_pane().cloned() {
                set.layout.focus_pane(&main);
            }
        }
    }

    /// A press on an unfocused session pane: it takes focus, and the press
    /// stops there (the program never sees it).
    pub(crate) fn pane_clicked(&mut self, at: &PaneHome, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_rename(window, cx);
        let Some(set) = self.panes_of(at) else {
            return;
        };
        set.layout.focus_pane(id);
        set.close_confirm = None;
        self.docs_column_over = None;
        self.client.focus_main();
        self.focus_main_view(window, cx);
        cx.notify();
    }

    /// A press in the main pane: it takes focus, and the press goes on to
    /// its view as it always did.
    pub(crate) fn pane_main_pressed(&mut self, at: &PaneHome, cx: &mut Context<Self>) {
        let Some(set) = self.panes_of(at) else {
            return;
        };
        if set.main_focused() && self.client.focus() == Focus::Main {
            return;
        }
        let Some(set) = self.panes_of(at) else {
            return;
        };
        if let Some(main) = set.layout.main_pane().cloned() {
            set.layout.focus_pane(&main);
        }
        self.client.focus_main();
        cx.notify();
    }

    /// The zoom chip: un-zoom.
    pub(crate) fn pane_unzoom(&mut self, at: &PaneHome, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(set) = self.panes_of(at) {
            if set.layout.zoomed().is_some() {
                set.layout.zoom();
            }
        }
        cx.notify();
    }

    /// Keep the keyboard on the focused pane while nothing else asked for it
    /// (a pane that closed took focus with it, say), as
    /// [`Self::keep_shell_keys`] does for a shell's tab.
    pub(crate) fn keep_pane_keys(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.main_may_take_keys(window, cx) {
            return;
        }
        if !window.focused(cx).is_none_or(|f| f == self.focus_handle) {
            return;
        }
        if let Some(target) = self.focused_pane_target(cx) {
            target.focus(window, cx);
        }
    }

    /// Keep the keyboard on what the Documentation's content pane shows,
    /// while the pane has it ([`DocsView::keep_content_keys`]).
    pub(crate) fn keep_docs_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.note_docs_column(window, cx);
        if self.column.target() != Occupant::Docs || !self.main_has_pane_focus() || !self.main_may_take_keys(window, cx) {
            return;
        }
        let lost = window.focused(cx).is_none_or(|f| f == self.focus_handle);
        if let Some(docs) = self.docs.clone() {
            docs.update(cx, |docs, cx| docs.keep_content_keys(lost, window, cx));
        }
    }

    /// Let go of the panes of tabs no longer open in this window, in any of
    /// its machines' sets (their sessions keep running: the tab's layout is
    /// written first, so it comes back wherever the tab opens next).
    pub(crate) fn prune_panes(&mut self, cx: &mut Context<Self>) {
        let shown = self.pane_home().map(|at| at.tab).or_else(|| (!self.chooser).then(|| self.shown_id()));
        let gone: HashSet<String> = self
            .panes
            .keys()
            .filter(|at| {
                !at.is_shell_tab()
                    && !self.tabs.contains(&at.tab)
                    && !self.away.values().any(|set| set.tabs.contains(&at.tab))
                    && shown.as_ref() != Some(&at.tab)
            })
            .map(|at| at.tab.clone())
            .collect();
        for tab in gone {
            self.release_tab_panes(&tab, cx);
        }
    }

    // ----- the mouse -------------------------------------------------------------

    /// The split area's bounds this frame, and the cell size the panes'
    /// minimum follows: 20 by 5 cells, their insets and the header.
    pub(crate) fn pane_area_laid_out(&mut self, at: &PaneHome, bounds: Bounds<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let settings = cx.try_global::<TerminalSettings>().cloned().unwrap_or_default();
        let cell = crate::elements::terminal::metrics::CellMetrics::cached(window, &settings.font_family, settings.font_size);
        let Some(set) = self.panes_of(at) else {
            return;
        };
        let min = shelbi_app::panes::Size::new(
            20.0 * cell.width.as_f32() + 2.0 * SPLIT_INSET_X,
            HEADER_H + 5.0 * cell.height.as_f32() + 2.0 * SPLIT_INSET_Y,
        );
        let metrics = shelbi_app::panes::Metrics::points(min);
        let cell = (cell.width.as_f32(), cell.height.as_f32());
        if set.area != Some(bounds) || set.metrics != metrics || set.cell != cell {
            set.area = Some(bounds);
            set.metrics = metrics;
            set.cell = cell;
            cx.notify();
        }
    }

    /// A press on a divider's grab area: start dragging it, or equalize its
    /// split on a double-click.
    pub(crate) fn pane_divider_pressed(&mut self, at: &PaneHome, path: DividerPath, axis: Axis, pos: Point<Pixels>, clicks: usize, cx: &mut Context<Self>) {
        let Some(set) = self.panes_of(at) else {
            return;
        };
        let now = Instant::now();
        let double = clicks >= 2
            || matches!(&set.divider_press, Some((p, at)) if *p == path && now.duration_since(*at) < DOUBLE_CLICK);
        if double {
            set.layout.equalize_split(&path.split);
            set.divider_press = None;
            set.drag = None;
        } else {
            set.divider_press = Some((path.clone(), now));
            set.drag = set.hold_divider(path, axis, pos);
        }
        cx.notify();
    }

    /// Follows a drag of the shown page's divider. The terminals take their
    /// new sizes once it is let go.
    pub(crate) fn pane_divider_edge(&self, cx: &Context<Self>) -> impl IntoElement {
        let axis = self.shown_panes().and_then(|set| set.drag.as_ref()).map(|drag| drag.axis);
        edge_drag::follow(
            "pane-divider-edge",
            axis.map(|axis| match axis {
                Axis::Row => CursorStyle::ResizeLeftRight,
                Axis::Column => CursorStyle::ResizeUpDown,
            }),
            |this: &mut Self| this.panes_dragging(),
            |this, to, _, cx| {
                let at = this.pane_home();
                if at.and_then(|at| this.panes_of(&at)).is_some_and(|set| set.drag_divider(to)) {
                    cx.notify();
                }
            },
            |this, cx| {
                let at = this.pane_home();
                if let Some(set) = at.and_then(|at| this.panes_of(&at)) {
                    set.drag = None;
                }
                cx.notify();
            },
            cx,
        )
    }
}

impl PaneSet {
    /// Pane `id`'s grid at the last layout, for the size a new session
    /// starts at (it resizes to its element once drawn).
    pub(crate) fn grid_of(&self, id: &PaneId) -> GridSize {
        let fallback = GridSize { cols: 80, rows: 24 };
        let Some(area) = self.area_rect() else {
            return fallback;
        };
        let Some(rect) = self.layout.solve(area, &self.metrics).rect(id) else {
            return fallback;
        };
        let (w, h) = self.cell;
        if w <= 0.0 || h <= 0.0 {
            return fallback;
        }
        let cols = ((rect.w - 2.0 * SPLIT_INSET_X) / w).floor().max(1.0) as u16;
        let rows = ((rect.h - HEADER_H - 2.0 * SPLIT_INSET_Y) / h).floor().max(1.0) as u16;
        GridSize { cols, rows }
    }
}
