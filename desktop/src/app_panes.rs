//! The window's half of split panes (`sp-desktop-panes`): the chords, the
//! split → load menu flow, focus, close, the panes' sessions and the mouse on
//! the dividers. The state is [`PaneSet`]'s (one per tab, kept by tab id in
//! [`ShelbiWindow::panes`]); the drawing is [`crate::panes::render`]'s.
//!
//! - **Split** (⌘\, ⇧⌘\) reads where the new pane starts off the UI thread
//!   (the focused session pane's live directory, else where it started; the
//!   main pane's workspace worktree, else the project's checkout), splits,
//!   and opens the palette's load menu for the new pane. Esc in the menu is
//!   a Shell.
//! - **Close** (⌘W, pane first): an editor, runner or agent still running,
//!   or a shell with a full-screen program in front, asks first; the second
//!   ⌘W within [`CLOSE_CONFIRM`] closes it. The main pane never closes, and
//!   ⌘W on it keeps the window's meaning.
//! - **Focus** stays on the focused pane across the palette, the sidebar
//!   and a tab switch ([`ShelbiWindow::focus_main_view`] asks the set);
//!   picking something in the sidebar focuses the main pane.

use std::time::Instant;

use gpui::{Bounds, Context, Pixels, Point, Window};
use shelbi_app::panes::{Axis, DividerPath, LaunchKind, PaneContent, PaneId, PaneLaunch, SplitDir, Step};
use shelbi_app::session::{GridSize, NoopRelauncher, ReconnectPolicy, RetryPolicy, SessionRef, Shown};
use shelbi_app::toast::Toast;

use super::*;
use crate::keys::PaneChord;
use crate::panes::set::{DividerDrag, Ended, PaneSession};
use crate::panes::{self, PaneSet, BELL_FLASH, CLOSE_CONFIRM, QUICK_EXIT, RESIZE_SHARE, SPLIT_INSET_X, SPLIT_INSET_Y};
use crate::views::session_view::{OnDeath, PaneExit, SessionDeps};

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
}

impl ShelbiWindow {
    // ----- the shown tab's set ---------------------------------------------------

    /// The shown project tab's panes, once it has split.
    pub(crate) fn shown_panes(&self) -> Option<&PaneSet> {
        if self.chooser {
            return None;
        }
        self.panes.get(&self.shown_id())
    }

    fn shown_panes_mut(&mut self) -> Option<&mut PaneSet> {
        if self.chooser {
            return None;
        }
        let id = self.shown_id();
        self.panes.get_mut(&id)
    }

    /// Tab `tab`'s panes while it shows: a handler from a frame drawn before
    /// a switch finds nothing.
    fn panes_of(&mut self, tab: &str) -> Option<&mut PaneSet> {
        if self.chooser || self.shown_id() != tab {
            return None;
        }
        self.panes.get_mut(tab)
    }

    /// The shown project tab's panes, made on its first split.
    fn ensure_shown_panes(&mut self) -> Option<&mut PaneSet> {
        if self.chooser {
            return None;
        }
        let id = self.shown_id();
        let project = self.project_handle.name().to_string();
        Some(self.panes.entry(id).or_insert_with(|| PaneSet::new(&project)))
    }

    /// Whether a divider is being dragged in the shown tab (the window
    /// holds its terminals' resizes until it's let go).
    pub(crate) fn panes_dragging(&self) -> bool {
        self.shown_panes().is_some_and(PaneSet::dragging)
    }

    // ----- keys ------------------------------------------------------------------

    /// Run a pane chord in the shown tab. Close isn't one: ⌘W reaches the
    /// window as its Close ([`Self::close_focused_pane`]).
    pub(crate) fn run_pane_chord(&mut self, cmd: PaneChord, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            PaneChord::SplitRight => return self.split_pane(SplitDir::Right, window, cx),
            PaneChord::SplitDown => return self.split_pane(SplitDir::Down, window, cx),
            PaneChord::Close => {
                self.close_focused_pane(window, cx);
                return;
            }
            _ => {}
        }
        let Some(set) = self.shown_panes_mut() else {
            return;
        };
        if !set.is_split() {
            return;
        }
        set.close_confirm = None;
        let area = set.area_rect();
        let metrics = set.metrics;
        let layout = &mut set.layout;
        let refocus = match cmd {
            PaneChord::Focus(dir) => layout.focus(dir).is_some(),
            PaneChord::FocusNext => layout.focus_next().is_some(),
            PaneChord::FocusPrevious => layout.focus_previous().is_some(),
            PaneChord::Resize(dir) => {
                if let Some(area) = area {
                    layout.resize(dir, Step::Share(RESIZE_SHARE), area, &metrics);
                }
                false
            }
            PaneChord::Swap(dir) => {
                layout.swap(dir);
                false
            }
            PaneChord::Zoom => {
                layout.zoom();
                false
            }
            PaneChord::Equalize => {
                layout.equalize();
                false
            }
            PaneChord::SplitRight | PaneChord::SplitDown | PaneChord::Close => false,
        };
        if refocus {
            self.client.focus_main();
            self.focus_main_view(window, cx);
        }
        cx.notify();
    }

    // ----- split and load --------------------------------------------------------

    /// Split the shown tab's focused pane `how`, once where the new pane
    /// starts is known, and open the load menu for it.
    fn split_pane(&mut self, how: SplitDir, window: &mut Window, cx: &mut Context<Self>) {
        if self.chooser {
            return;
        }
        if !self.project_handle.key().is_local() {
            self.show_toast(Some(Toast::info("Splitting a tab on another machine isn't available yet.")), cx);
            return;
        }
        let tab = self.shown_id();
        let workspace = self.main_pane_workspace(cx);
        let Some(set) = self.ensure_shown_panes() else {
            return;
        };
        if set.splitting {
            return;
        }
        if !set.can_split() {
            let why = shelbi_app::panes::SplitRefused::TooMany.to_string();
            self.show_toast(Some(Toast::info(why)), cx);
            return;
        }
        let from = match set.focused_session() {
            Some((id, s)) => StartFrom::Session(s.view.read(cx).ask_cwd(cx), set.start_dir(id)),
            None => match (set.main_focused(), workspace) {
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
        let env = panes::env(cx);
        let work = cx.background_executor().spawn(async move {
            let facts = match facts {
                Some(f) => Ok(f),
                None => env.facts(&project),
            };
            let dir = match from {
                StartFrom::Session(rx, start) => rx
                    .and_then(|rx| rx.recv_timeout(std::time::Duration::from_millis(500)).ok().flatten())
                    .or(start),
                StartFrom::Workspace(ws) => env.workspace_dir(&project, &ws),
                StartFrom::Checkout => None,
            };
            (facts, dir)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (facts, dir) = work.await;
            this.update_in(cx, |this, window, cx| this.finish_split(&tab, how, facts, dir, window, cx))
                .ok();
        })
        .detach();
    }

    /// The workspace the main pane shows (a workspace's view, or the slot a
    /// shown review is loaded on), where a split from it starts.
    fn main_pane_workspace(&self, cx: &App) -> Option<String> {
        match &self.route {
            Route::Review => self.review.as_ref().and_then(|r| r.read(cx).info()).map(|i| i.slot),
            Route::View => workspace_name(self.client.view()).map(str::to_string),
            Route::Settings(_) => None,
        }
    }

    fn finish_split(
        &mut self,
        tab: &str,
        how: SplitDir,
        facts: Result<panes::PaneFacts, String>,
        dir: Option<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(set) = self.panes_of(tab) else {
            return;
        };
        set.splitting = false;
        let facts = match facts {
            Ok(f) => f,
            Err(why) => {
                self.show_toast(Some(Toast::error(format!("Couldn't split: {why}"))), cx);
                return;
            }
        };
        let dir = dir
            .or_else(|| facts.checkout.clone())
            .unwrap_or_else(|| facts.home.clone());
        set.facts = Some(facts);
        // The split area is measured on the frame after the split was asked
        // for (a tab of one pane draws its view bare): until then it waits.
        set.split_waiting = Some((how, dir));
        cx.notify();
        self.run_waiting_split(window, cx);
    }

    /// Carry out the shown tab's split that waits for the split area's
    /// bounds, once a frame has measured them (each frame asks).
    pub(crate) fn run_waiting_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.shown_id();
        let Some(set) = self.panes_of(&tab) else {
            return;
        };
        let Some(area) = set.area_rect() else {
            return;
        };
        let Some((how, dir)) = set.split_waiting.take() else {
            return;
        };
        let tab = tab.as_str();
        let metrics = set.metrics;
        let sessions: Vec<PaneId> = set.sessions.keys().cloned().collect();
        let split = set.layout.split_avoiding(how, dir, area, &metrics, &|id| sessions.contains(id));
        match split {
            Ok(id) => {
                set.close_confirm = None;
                set.choosing.insert(id.clone(), cx.focus_handle());
                self.client.focus_main();
                self.focus_main_view(window, cx);
                self.pane_open_menu(tab, &id, window, cx);
            }
            Err(why) => self.show_toast(Some(Toast::info(why.to_string())), cx),
        }
        cx.notify();
    }

    /// Open the palette's load menu for pane `id` (a pane still choosing:
    /// just split, or left choosing when its menu went away).
    pub(crate) fn pane_open_menu(&mut self, tab: &str, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes_of(tab) else {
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
        let menu = shelbi_app::panes::menu::load_menu(&facts.menu, &dir, Some(&facts.home));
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
        let tab = self.shown_id();
        let Some(set) = self.panes_of(&tab) else {
            return;
        };
        let Some(id) = set.menu_for.take() else {
            return;
        };
        let Some(PaneContent::Choosing { dir }) = set.layout.pane(&id).cloned() else {
            return;
        };
        // A session another pane already shows isn't shown twice: that
        // pane takes focus, and this one stays choosing (catalog row 25).
        if let Some(other) = set.shown.pane_of(&set.session_name(&id)).filter(|o| **o != id).cloned() {
            set.layout.focus_pane(&other);
            self.client.focus_main();
            self.focus_main_view(window, cx);
            cx.notify();
            return;
        }
        let launch = PaneLaunch { kind, dir };
        if set.layout.load(&id, launch.clone()).is_err() {
            return;
        }
        set.choosing.remove(&id);
        self.start_pane(&tab, &id, launch, window, cx);
        self.client.focus_main();
        self.focus_main_view(window, cx);
        cx.notify();
    }

    /// Start (or attach to) pane `id`'s session, in a view of its own.
    fn start_pane(&mut self, tab: &str, id: &PaneId, launch: PaneLaunch, window: &mut Window, cx: &mut Context<Self>) {
        let env = panes::env(cx);
        let Some(set) = self.panes_of(tab) else {
            return;
        };
        let name = set.session_name(id);
        if let Shown::AlreadyIn(other) = set.shown.show(&name, id) {
            // One session in one pane at most (catalog row 25).
            set.layout.focus_pane(&other);
            return;
        }
        let project = set.project.clone();
        let size = set.grid_of(id);
        let link = env.link(&project, id, &launch, size);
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
            view.set_inset_x(SPLIT_INSET_X);
            view.set_inset_y(SPLIT_INSET_Y, SPLIT_INSET_Y);
            view.show(cx);
            view
        });
        let events = cx.subscribe_in(&view, window, {
            let (tab, id) = (tab.to_string(), id.clone());
            move |this, _, event: &SessionViewEvent, window, cx| this.pane_session_event(&tab, &id, event, window, cx)
        });
        let Some(set) = self.panes_of(tab) else {
            return;
        };
        if let Some(old) = set.sessions.insert(
            id.clone(),
            PaneSession {
                view,
                launch,
                started: Instant::now(),
                ended: None,
                bell_until: None,
                card_focus: cx.focus_handle(),
                end: link.end,
                end_in_background: link.end_in_background,
                _events: events,
            },
        ) {
            old.view.update(cx, |v, cx| v.hide(cx));
        }
    }

    /// What pane `id`'s view said.
    fn pane_session_event(
        &mut self,
        tab: &str,
        id: &PaneId,
        event: &SessionViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // Its terminal took focus (a click on the focused pane): the
            // pane is the focused one.
            SessionViewEvent::Focused => {
                if let Some(set) = self.panes_of(tab) {
                    set.layout.focus_pane(id);
                }
                self.client.focus_main();
                cx.notify();
            }
            SessionViewEvent::PaneEnded(exit) => self.pane_ended(tab, id, exit.clone(), window, cx),
            SessionViewEvent::Bell => {
                let Some(set) = self.panes_of(tab) else {
                    return;
                };
                if set.layout.focused() == id {
                    return;
                }
                if let Some(s) = set.sessions.get_mut(id) {
                    s.bell_until = Some(Instant::now() + BELL_FLASH);
                }
                let timer = cx.background_executor().timer(BELL_FLASH);
                cx.spawn(async move |this, cx| {
                    timer.await;
                    this.update(cx, |_, cx| cx.notify()).ok();
                })
                .detach();
                cx.notify();
            }
            SessionViewEvent::Ended => {}
        }
    }

    /// Pane `id`'s program ended. A shell or editor that exits cleanly,
    /// after its first [`QUICK_EXIT`], closes its pane (catalog row 1);
    /// anything else keeps it, with an ended card (rows 2 and 3).
    fn pane_ended(&mut self, tab: &str, id: &PaneId, exit: PaneExit, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes_of(tab) else {
            return;
        };
        let Some(session) = set.sessions.get_mut(id) else {
            return;
        };
        let clean = exit.exited.as_ref().is_some_and(|e| e.code == Some(0) && e.signal.is_none());
        let closes = clean
            && matches!(session.launch.kind, LaunchKind::Shell | LaunchKind::Editor)
            && session.started.elapsed() >= QUICK_EXIT;
        if closes {
            self.pane_close(tab, id, window, cx);
            return;
        }
        session.ended = Some(Ended {
            how: shelbi_app::session::exit_line(exit.exited.as_ref()),
            lines: exit.lines,
        });
        set.shown.release(id);
        // The card takes the keyboard where the terminal had it.
        if set.layout.focused() == id && self.client.focus() == Focus::Main && self.overlay.is_none() {
            self.focus_main_view(window, cx);
        }
        cx.notify();
    }

    /// The ended card's Relaunch: a fresh session under the same name.
    pub(crate) fn pane_relaunch(&mut self, tab: &str, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes_of(tab) else {
            return;
        };
        let Some(old) = set.sessions.remove(id) else {
            return;
        };
        set.shown.release(id);
        set.layout.focus_pane(id);
        let launch = old.launch.clone();
        old.view.update(cx, |v, cx| v.hide(cx));
        drop(old);
        self.start_pane(tab, id, launch, window, cx);
        self.client.focus_main();
        self.focus_main_view(window, cx);
        cx.notify();
    }

    // ----- close -----------------------------------------------------------------

    /// ⌘W, pane first: close the shown tab's focused pane when the tab is
    /// split and it isn't the main pane (asking first when it's busy).
    /// False when ⌘W is the window's.
    pub(crate) fn close_focused_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let tab = self.shown_id();
        let Some(set) = self.panes_of(&tab) else {
            return false;
        };
        if !set.is_split() || set.main_focused() {
            return false;
        }
        let id = set.layout.focused().clone();
        let now = Instant::now();
        let confirmed = matches!(&set.close_confirm, Some((p, at)) if *p == id && now.duration_since(*at) < CLOSE_CONFIRM);
        if !confirmed {
            if let Some(what) = self.pane_busy(&tab, &id, cx) {
                if let Some(set) = self.panes_of(&tab) {
                    set.close_confirm = Some((id, now));
                }
                let again = crate::keys::app_label("super-w");
                self.show_toast(Some(Toast::info(format!("{what} is running: {again} again to close its pane"))), cx);
                return true;
            }
        }
        self.pane_close(&tab, &id, window, cx);
        true
    }

    /// What pane `id` runs that a close should ask about: an editor, runner
    /// or agent still running, or a shell with a full-screen program in
    /// front (catalog row 26). A shell at its prompt, an ended card and a
    /// pane still choosing close at once.
    fn pane_busy(&self, tab: &str, id: &PaneId, cx: &App) -> Option<String> {
        let set = self.panes.get(tab)?;
        let s = set.sessions.get(id)?;
        if s.ended.is_some() {
            return None;
        }
        if s.launch.kind == LaunchKind::Shell && !s.view.read(cx).on_alt_screen(cx) {
            return None;
        }
        let home = set.facts.as_ref().map(|f| f.home.clone()).unwrap_or_default();
        Some(shelbi_app::panes::launch::describe(&s.launch, &home))
    }

    /// Close pane `id`, ending its session; focus goes to the pane focused
    /// before it. The main pane never closes (catalog row 27).
    pub(crate) fn pane_close(&mut self, tab: &str, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes_of(tab) else {
            return;
        };
        if let Err(why) = set.layout.close(id) {
            let why = why.to_string();
            self.show_toast(Some(Toast::info(why)), cx);
            return;
        }
        set.close_confirm = None;
        set.choosing.remove(id);
        set.shown.release(id);
        if set.menu_for.as_ref() == Some(id) {
            set.menu_for = None;
        }
        if let Some(s) = set.sessions.remove(id) {
            s.view.update(cx, |v, cx| {
                v.note_deliberate_close();
                v.hide(cx);
            });
            s.end_session();
        }
        self.client.focus_main();
        self.focus_main_view(window, cx);
        cx.notify();
    }

    // ----- focus -----------------------------------------------------------------

    /// The keyboard target of the shown tab's focused pane, when that isn't
    /// the main pane (whose view [`Self::focus_main_view`] picks as before).
    pub(crate) fn focused_pane_target(&self, cx: &App) -> Option<gpui::FocusHandle> {
        let set = self.shown_panes().filter(|s| s.is_split())?;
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
    pub(crate) fn pane_clicked(&mut self, tab: &str, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes_of(tab) else {
            return;
        };
        set.layout.focus_pane(id);
        set.close_confirm = None;
        self.client.focus_main();
        self.focus_main_view(window, cx);
        cx.notify();
    }

    /// A press in the main pane: it takes focus, and the press goes on to
    /// its view as it always did.
    pub(crate) fn pane_main_pressed(&mut self, tab: &str, cx: &mut Context<Self>) {
        let Some(set) = self.panes_of(tab) else {
            return;
        };
        if set.main_focused() {
            return;
        }
        if let Some(main) = set.layout.main_pane().cloned() {
            set.layout.focus_pane(&main);
        }
        self.client.focus_main();
        cx.notify();
    }

    /// The zoom chip: un-zoom.
    pub(crate) fn pane_unzoom(&mut self, tab: &str, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(set) = self.panes_of(tab) {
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
        if self.overlay.is_some() || self.tab_menu.is_open() || self.modal_open() || self.client.focus() != Focus::Main {
            return;
        }
        if !window.focused(cx).is_none_or(|f| f == self.focus_handle) {
            return;
        }
        if let Some(target) = self.focused_pane_target(cx) {
            target.focus(window, cx);
        }
    }

    // ----- showing and hiding ----------------------------------------------------

    /// The shown tab is leaving: its session panes detach (their sessions
    /// keep running), and attach again when it shows ([`Self::show_panes`]).
    pub(crate) fn hide_panes(&mut self, cx: &mut Context<Self>) {
        let Some(set) = self.shown_panes_mut() else {
            return;
        };
        set.visible = false;
        set.drag = None;
        set.splitting = false;
        set.split_waiting = None;
        let views: Vec<_> = set.sessions.values().map(|s| s.view.clone()).collect();
        for view in views {
            view.update(cx, |v, cx| v.hide(cx));
        }
    }

    /// The shown tab came back: its session panes attach again (an ended
    /// card stays a card).
    pub(crate) fn show_panes(&mut self, cx: &mut Context<Self>) {
        let Some(set) = self.shown_panes_mut() else {
            return;
        };
        if set.visible {
            return;
        }
        set.visible = true;
        let views: Vec<_> = set.sessions.values().filter(|s| s.ended.is_none()).map(|s| s.view.clone()).collect();
        for view in views {
            view.update(cx, |v, cx| v.show(cx));
        }
    }

    /// Let go of the panes of tabs no longer open (their sessions keep
    /// running: `sp-desktop-restore` brings them back with the tab).
    pub(crate) fn prune_panes(&mut self, cx: &mut Context<Self>) {
        let gone: Vec<String> = self
            .panes
            .keys()
            .filter(|id| !self.tabs.contains(id) && !(self.shown_id() == **id && !self.chooser))
            .cloned()
            .collect();
        for id in gone {
            if let Some(set) = self.panes.remove(&id) {
                for s in set.sessions.values() {
                    s.view.update(cx, |v, cx| v.hide(cx));
                }
            }
        }
    }

    // ----- the mouse -------------------------------------------------------------

    /// The split area's bounds this frame, and the cell size the panes'
    /// minimum follows.
    pub(crate) fn pane_area_laid_out(&mut self, tab: &str, bounds: Bounds<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let settings = cx.try_global::<TerminalSettings>().cloned().unwrap_or_default();
        let cell = crate::elements::terminal::metrics::CellMetrics::cached(window, &settings.font_family, settings.font_size);
        let Some(set) = self.panes_of(tab) else {
            return;
        };
        let min = shelbi_app::panes::Size::new(
            20.0 * cell.width.as_f32() + 2.0 * SPLIT_INSET_X,
            5.0 * cell.height.as_f32() + 2.0 * SPLIT_INSET_Y,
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
    pub(crate) fn pane_divider_pressed(&mut self, tab: &str, path: DividerPath, axis: Axis, clicks: usize, cx: &mut Context<Self>) {
        let Some(set) = self.panes_of(tab) else {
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
            set.drag = Some(DividerDrag { path, axis });
        }
        cx.notify();
    }

    /// The mouse moved while a divider is held: it follows.
    pub(crate) fn pane_divider_moved(&mut self, tab: &str, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(set) = self.panes_of(tab) else {
            return;
        };
        let (Some(drag), Some(bounds), Some(area)) = (set.drag.clone(), set.area, set.area_rect()) else {
            return;
        };
        let at = match drag.axis {
            Axis::Row => (pos.x - bounds.origin.x).as_f32(),
            Axis::Column => (pos.y - bounds.origin.y).as_f32(),
        };
        let metrics = set.metrics;
        if set.layout.drag(&drag.path, at, area, &metrics) {
            cx.notify();
        }
    }

    /// The divider was let go: the terminals take their new sizes.
    pub(crate) fn pane_divider_released(&mut self, tab: &str, cx: &mut Context<Self>) {
        if let Some(set) = self.panes_of(tab) {
            if set.drag.take().is_some() {
                cx.notify();
            }
        }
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
        let rows = ((rect.h - 2.0 * SPLIT_INSET_Y) / h).floor().max(1.0) as u16;
        GridSize { cols, rows }
    }
}
