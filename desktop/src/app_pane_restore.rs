//! The window's half of keeping split panes (`sp-desktop-restore`,
//! `Plans/split-panes.md` 2.4 to 2.6): saving each tab's layout, bringing
//! its panes back on their sessions, shell tabs as tabs of panes, and what
//! quitting leaves running.
//!
//! - **Project tabs**: each page's layout is in the project's `panes.json`.
//!   They all open the first time the tab shows in this window (at launch, a
//!   tab switch, a tear-off into this window); each session pane's name is
//!   then looked up off the UI thread and the pane attaches (when its page
//!   shows), closes (a shell that exited cleanly while nobody watched) or
//!   keeps a card.
//! - **Shell tabs**: a layout with no main pane, saved with the window
//!   (`WindowState::shell_tabs`) and rebuilt when the window is, with where
//!   each pane's shell last was (asked every [`CWD_EVERY`], and on quit) and
//!   whether it was the selected tab. A pane whose session is gone (a
//!   reboot, a full quit) starts a fresh shell there (`restore-session`).
//! - **Saving**: 500ms after the last change, as a page is hidden or a tab
//!   leaves the window, and on quit.
//! - **Quitting** (⌘Q, Detach) ends no pane: every session keeps running
//!   and reattaches at the next launch. Closing a shell tab ends its panes,
//!   and so does closing a window while others stay open (its slot isn't
//!   reopened, so nothing would bring the tab back).

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use gpui::{Context, Window};
use shelbi_app::launch::shell::ShellSpec;
use shelbi_app::panes::{LaunchKind, Layout, PaneContent, PaneId, PaneLaunch, TabKind};
use shelbi_app::toast::Toast;

use super::*;
use crate::panes::set::{PaneMachine, PaneSet};
use crate::panes::store::{self as pane_store, Outcome, Restored};
use crate::panes::{self, PaneHome, SPLIT_INSET_X, SPLIT_INSET_Y};
use crate::views::session_view::{TERMINAL_INSET_X, TERMINAL_INSET_Y};
use crate::views::shell_tab::{ShellTab, Waiting};
use crate::window_state::SavedShellTab;

/// How often a shell tab's panes are asked where they are.
pub(crate) const CWD_EVERY: Duration = Duration::from_secs(5);

/// How long the panes' answers are waited for, all together: a round on the
/// background, or the last one as the app quits.
pub(crate) const CWD_WAIT: Duration = Duration::from_millis(300);

/// One pane asked where it is: its shell tab, its id, and the answer to come.
type CwdAsk = (PaneHome, PaneId, Receiver<Option<PathBuf>>);

/// The answers that came within `wait`, all asks together: each pane's
/// tab, id and directory. Blocking.
fn collect_cwds(asks: Vec<CwdAsk>, wait: Duration) -> Vec<(PaneHome, PaneId, PathBuf)> {
    let deadline = Instant::now() + wait;
    asks.into_iter()
        .filter_map(|(tab, id, rx)| {
            let dir = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).ok().flatten()?;
            Some((tab, id, dir))
        })
        .collect()
}

impl PaneSet {
    /// A session pane's insets: tighter in a split (plan 2.3), the main
    /// area's own with one pane (a shell tab's single pane).
    pub(crate) fn pane_insets(&self) -> (f32, f32) {
        if self.is_split() {
            (SPLIT_INSET_X, SPLIT_INSET_Y)
        } else {
            (TERMINAL_INSET_X, TERMINAL_INSET_Y)
        }
    }
}

impl ShelbiWindow {
    // ----- restore ---------------------------------------------------------------

    /// The shown project tab's saved layouts, opened the first time it shows
    /// in this window: every page whose layout was split gets its set back,
    /// shown or not, and its session panes are looked for, so work on the
    /// whole tab covers them all and a page that is gone is noticed. A page
    /// never split stays as it was (no set until its first split).
    pub(crate) fn restore_shown_panes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chooser {
            return;
        }
        let tab = self.shown_id();
        if !self.panes_checked.insert(tab.clone()) {
            return;
        }
        let Some(path) = panes::env(cx).layout_path(self.project_handle.key()) else {
            return;
        };
        let loaded = pane_store::load(&path);
        if let Some(notice) = loaded.notice {
            self.show_toast(Some(Toast::info(notice)), cx);
        }
        let pages = loaded.pages;
        if pages.is_empty() {
            return;
        }
        let Some(machine) = self.pane_machine() else {
            // A remote tab whose link isn't up: looked at again once it is.
            self.panes_checked.remove(&tab);
            return;
        };
        let project = self.project_handle.name().to_string();
        let shown = self.pane_home();
        for (page, layout) in pages {
            let at = PaneHome::page(&tab, page);
            // Split since, before this read.
            if layout.len() <= 1 || self.panes.contains_key(&at) {
                continue;
            }
            let mut set = PaneSet::with_layout(&project, machine.clone(), layout);
            set.page = at.page.clone();
            set.keep_in(Some(path.clone()));
            set.visible = shown.as_ref() == Some(&at);
            self.adopt_panes(&at, set, window, cx);
        }
    }

    /// Make `set` the panes `at`, its choosing panes waiting for their menu and
    /// its session panes looked for.
    pub(crate) fn adopt_panes(&mut self, at: &PaneHome, mut set: PaneSet, window: &mut Window, cx: &mut Context<Self>) {
        let choosing: Vec<PaneId> = set
            .layout
            .panes()
            .filter(|(_, c)| matches!(c, PaneContent::Choosing { .. }))
            .map(|(id, _)| id.clone())
            .collect();
        for id in choosing {
            set.choosing.insert(id, cx.focus_handle());
        }
        // A simulator pane looks for its simulator: running, or ended with
        // Start Again.
        let sims: Vec<(PaneId, shelbi_app::panes::SimPane)> = set
            .layout
            .panes()
            .filter_map(|(id, c)| match c {
                PaneContent::Simulator(sim) => Some((id.clone(), sim.clone())),
                _ => None,
            })
            .collect();
        self.panes.insert(at.clone(), set);
        for (id, sim) in sims {
            self.show_sim_view(at, &id, sim, None, window, cx);
        }
        self.look_for_sessions(at, window, cx);
        cx.notify();
    }

    /// Look for the session of each session pane `at`, off the UI
    /// thread; each pane attaches, closes or keeps a card as its answer
    /// comes back ([`Self::pane_restored`]).
    fn look_for_sessions(&mut self, at: &PaneHome, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes.get(at) else {
            return;
        };
        let ids: Vec<PaneId> = set
            .layout
            .panes()
            .filter(|(id, c)| matches!(c, PaneContent::Session(_)) && !set.sessions.contains_key(*id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.look_for_pane(at, &id, window, cx);
        }
    }

    /// Look for restored pane `id`'s session, off the UI thread.
    pub(crate) fn look_for_pane(&mut self, at: &PaneHome, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let env = panes::env(cx);
        let Some(set) = self.panes.get_mut(at) else {
            return;
        };
        set.restoring.insert(id.clone());
        let project = set.project.clone();
        let machine = set.machine.clone();
        let on = set.layout.pane(id).and_then(PaneContent::machine).map(str::to_string);
        let look = id.clone();
        let work = cx.background_executor().spawn(async move {
            pane_store::look_for_session(&|| machine.probe(&*env, &project, &look, on.as_deref()))
        });
        let (at, id) = (at.clone(), id.clone());
        cx.spawn_in(window, async move |this, cx| {
            let restored = work.await;
            this.update_in(cx, |this, window, cx| this.pane_restored(&at, &id, restored, window, cx))
                .ok();
        })
        .detach();
    }

    /// Restored pane `id` found `restored` under its name (plan 2.5).
    fn pane_restored(&mut self, at: &PaneHome, id: &PaneId, restored: Restored, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes.get_mut(at) else {
            return;
        };
        if !set.restoring.remove(id) || set.sessions.contains_key(id) {
            // Closed, or relaunched, while it looked.
            return;
        }
        let Some(PaneContent::Session(launch)) = set.layout.pane(id).cloned() else {
            return;
        };
        let cwd = set.cwds.get(id).cloned();
        let machine = set.machine.clone();
        if set.is_shell_tab() && matches!(restored, Restored::Unreachable) {
            self.look_again(at, id, window, cx);
            return;
        }
        // On another machine it ended there, by itself or with that machine:
        // nothing starts in its place.
        let is_gone = matches!((&machine, &restored), (PaneMachine::Remote(_), Restored::Gone(_)));
        if set.is_shell_tab() && is_gone {
            self.pane_closes(at, id, window, cx);
            cx.notify();
            return;
        }
        match pane_store::outcome_in(set.layout.tab(), &launch, restored) {
            Outcome::Attach => self.start_pane(at, id, launch, false, None, window, cx),
            Outcome::Close => self.pane_closes(at, id, window, cx),
            Outcome::Card(ended) => self.start_pane(at, id, launch, false, Some(ended), window, cx),
            // A shell tab's shell whose session is gone: a fresh one where
            // it last was (`restore-session`).
            Outcome::Recreate => {
                let home = shelbi_core::home_dir();
                let fresh = pane_store::fresh_launch(&launch, cwd.as_deref(), home.as_deref());
                self.start_pane(at, id, fresh, true, None, window, cx);
            }
        }
        // Its page may be one that is gone, waiting for the last answer.
        if self.panes.get(at).is_some_and(|set| set.restoring.is_empty()) {
            self.sweep_gone_pages(window, cx);
        }
        // The pane that has focus takes the keyboard as it comes up.
        if self.pane_may_take_keys(at, id, window, cx) {
            self.focus_main_view(window, cx);
        }
        cx.notify();
    }

    /// Tab `tab` is moving to another window (a drag, a tear-off, Move to
    /// Window) or closing: the layouts of all its pages are written for that
    /// window to read, and its views here let go of their sessions, which
    /// keep running (`a_torn_off_tab_keeps_its_panes`).
    pub(crate) fn release_tab_panes(&mut self, tab: &str, cx: &mut Context<Self>) {
        self.panes_checked.remove(tab);
        if self.panes_at.as_ref().is_some_and(|at| at.tab == tab) {
            self.panes_at = None;
        }
        for (_, mut set) in self.panes.extract_if(|at, _| at.tab == tab) {
            set.write();
            for s in set.sessions.values() {
                s.view.update(cx, |v, cx| v.hide(cx));
            }
        }
    }

    // ----- saving ----------------------------------------------------------------

    /// Each frame: note layout changes, and write those whose delay is up.
    /// A write still pending wakes the window when it is due.
    pub(crate) fn poll_pane_saves(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let mut shells_due = false;
        for (at, set) in self.panes.iter_mut() {
            let Some(due) = set.note_changes(now) else {
                continue;
            };
            if set.save_is_due(now) {
                if at.is_shell_tab() {
                    shells_due = true;
                } else {
                    set.write();
                }
            } else {
                next = Some(next.map_or(due, |n| n.min(due)));
            }
        }
        if shells_due {
            self.save_shell_tabs(cx);
        }
        if let Some(due) = next {
            if self.pane_save_wake.is_none_or(|w| w > due) {
                self.pane_save_wake = Some(due);
                let timer = cx.background_executor().timer(due.saturating_duration_since(now));
                cx.spawn(async move |this, cx| {
                    timer.await;
                    this.update(cx, |this, cx| {
                        this.pane_save_wake = None;
                        this.poll_pane_saves(cx);
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    /// What the app quitting does to this window's panes. Every pane keeps
    /// running (`sp-desktop-restore`): the layouts are written now, the
    /// shell tabs' with the window's slot, with where each shell is should
    /// its session not outlive this (`restore-session`), so the next launch
    /// brings them back. With Restore previous session on launch off nothing
    /// will: the shell tabs' sessions end now instead (a project tab's panes
    /// still keep running, kept in its `panes.json`).
    pub(crate) fn quit_panes(&mut self, cx: &mut Context<Self>) {
        if crate::app::restores_session(cx) {
            self.note_pane_cwds_now(cx);
            self.flush_pane_saves(cx);
            return;
        }
        for (at, set) in self.panes.iter_mut() {
            if !at.is_shell_tab() {
                set.write();
            }
        }
        // At once: the app is on its way out.
        self.end_shell_tabs_on_quit();
    }

    /// Write every layout with a change now (quitting, a tab leaving), the
    /// shell tabs' into the window's state.
    pub(crate) fn flush_pane_saves(&mut self, cx: &mut Context<Self>) {
        for (at, set) in self.panes.iter_mut() {
            if !at.is_shell_tab() {
                set.write();
            }
        }
        self.save_shell_tabs(cx);
    }

    /// The window's shell tabs as it saves them, by tab id: each one's
    /// place in its tab set, its machine, its label, its layout, where its
    /// panes' shells were, and whether it is the selected tab. One waiting
    /// for its machine is saved as it was; a new one that hasn't opened yet
    /// has nothing to come back to.
    pub(crate) fn saved_shell_tabs(&self) -> Vec<(String, SavedShellTab)> {
        let sets = std::iter::once((self.machine.host().map(str::to_string), &self.tabs))
            .chain(self.away.values().map(|set| (set.machine().host().map(str::to_string), &set.tabs)));
        let mut saved = Vec::new();
        for (host, tabs) in sets {
            for (index, id) in tabs.order().iter().enumerate() {
                let Some(tab) = self.shells.get(id) else {
                    continue;
                };
                let (layout, cwds) = match (self.panes.get(&PaneHome::shell(id)), tab.waits_for()) {
                    // On its way out: its shell is gone.
                    (Some(set), _) if set.closes.is_some() => continue,
                    (Some(set), _) => {
                        let cwds = set
                            .cwds
                            .iter()
                            .filter(|(id, _)| set.layout.pane(id).is_some())
                            .map(|(id, dir)| (id.clone(), dir.clone()))
                            .collect();
                        (set.layout.save(), cwds)
                    }
                    (None, Some(Waiting::Restore(was))) => (was.layout.clone(), was.cwds.clone()),
                    (None, _) => continue,
                };
                let tab = SavedShellTab {
                    index,
                    label: tab.label().to_string(),
                    named: Some(tab.is_named()),
                    set: host.clone(),
                    layout,
                    cwds,
                    selected: self.on_shell_tab() && self.shell.as_deref() == Some(id.as_str()),
                    there: tab.there().clone(),
                };
                saved.push((id.clone(), tab));
            }
        }
        saved
    }

    /// Bring the window's state in line with its shell tabs. Whether that
    /// changed it. Not before the saved ones are back: the state keeps them
    /// meanwhile.
    pub(crate) fn keep_shell_tabs(&mut self) -> bool {
        self.shells_restored && {
            let tabs = self.saved_shell_tabs().into_iter().map(|(_, tab)| tab).collect();
            self.window_state.set_shell_tabs(tabs)
        }
    }

    /// Save the shell tabs with the window's state, if they changed.
    pub(crate) fn save_shell_tabs(&mut self, cx: &mut Context<Self>) {
        for (at, set) in self.panes.iter_mut() {
            if at.is_shell_tab() {
                set.take_unsaved();
            }
        }
        if self.keep_shell_tabs() {
            self.schedule_save(cx);
        }
    }

    // ----- shell tabs --------------------------------------------------------

    /// A new shell tab `id` on this Mac for `spec`: one Shell pane in its
    /// folder, started now.
    pub(crate) fn add_shell_tab(&mut self, id: &str, spec: &ShellSpec, window: &mut Window, cx: &mut Context<Self>) {
        self.shells.insert(id.to_string(), ShellTab::for_spec(spec));
        self.start_shell_tab(id, PaneMachine::Local, ShellTab::first_pane(spec), window, cx);
    }

    /// Shell tab `id`'s first pane, running `launch` on `machine`.
    pub(crate) fn start_shell_tab(
        &mut self,
        id: &str,
        machine: PaneMachine,
        launch: PaneLaunch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let layout = Layout::shell_tab(PaneContent::Session(launch.clone()));
        let first = layout.focused().clone();
        let mut set = PaneSet::with_layout("", machine, layout);
        set.keep_in(None);
        let at = PaneHome::shell(id);
        self.panes.insert(at.clone(), set);
        self.start_pane(&at, &first, launch, true, None, window, cx);
        self.save_shell_tabs(cx);
        self.watch_pane_cwds(cx);
    }

    /// The shell tabs a saved window had: each back in its set at its place,
    /// its panes reattaching (`a_shell_tab_comes_back_after_quit`), or, their
    /// sessions gone, starting fresh shells where they were
    /// (`a_shell_tab_comes_back_after_a_reboot`). A window opened on no
    /// project (it was left on a shell tab) shows the one it showed. A
    /// layout that doesn't read is dropped (logged). One on another machine
    /// comes back waiting for it (`app_far_shells.rs`).
    pub(crate) fn restore_shell_tabs(&mut self, saved: Vec<SavedShellTab>, window: &mut Window, cx: &mut Context<Self>) {
        let mut saved = saved;
        saved.sort_by_key(|s| s.index);
        let mut first = None;
        let mut selected = None;
        for tab in saved {
            let layout = match tab.layout.clone().restore(TabKind::Shell) {
                Ok(layout) => layout,
                Err(error) => {
                    tracing::warn!(%error, "a saved shell tab's layout was set aside");
                    continue;
                }
            };
            let id = crate::views::shell_tab::next_id();
            let machine = MachineId::from_host(tab.set.as_deref());
            let tabs = if machine == self.machine {
                &mut self.tabs
            } else {
                // A set with no project tab isn't saved: its shells have it
                // back.
                self.parked_tabs(&machine)
            };
            if !tabs.insert_shell_at(&id, tab.index) {
                continue;
            }
            if machine == self.machine {
                first.get_or_insert_with(|| id.clone());
                if tab.selected {
                    selected = Some(id.clone());
                }
            }
            if !machine.is_local() {
                let waiting = Waiting::Restore(Box::new(tab));
                self.shells.insert(id, ShellTab::waiting(machine, waiting));
                continue;
            }
            let mut set = PaneSet::with_layout("", PaneMachine::Local, layout);
            set.keep_in(None);
            self.shells.insert(id.clone(), ShellTab::restored(&tab));
            set.cwds = tab.cwds.into_iter().collect();
            self.adopt_panes(&PaneHome::shell(&id), set, window, cx);
        }
        self.shells_restored = true;
        self.save_shell_tabs(cx);
        self.sync_shell_ends(window, cx);
        if !self.shells.is_empty() {
            self.watch_pane_cwds(cx);
        }
        // A window on no project, with nothing else showing: the shell tab
        // it was left on (else its first).
        let blank = self.chooser && self.shell.is_none() && self.new_tab.is_none() && self.pending.is_none();
        if let Some(id) = selected.or(first).filter(|_| blank) {
            self.show_shell(&id, window, cx);
        }
        self.match_tabs(window, cx);
        self.wake_far_shells(window, cx);
        self.note_waiting(cx);
    }

    /// The tabs `machine` has waiting here while the window is on another
    /// (an empty set for one with none yet).
    pub(crate) fn parked_tabs(&mut self, machine: &MachineId) -> &mut ProjectTabs {
        let set = self
            .away
            .entry(machine.clone())
            .or_insert_with(|| MachineTabs::new(ProjectTabs::empty_on(machine.clone()), None));
        &mut set.tabs
    }

    // ----- where each shell is -------------------------------------------------

    /// Ask, now and then, where each of the shell tabs' shells is
    /// ([`CWD_EVERY`]), so the place a tab saves for each pane follows its
    /// `cd`s. Once per window; it stops with the window.
    pub(crate) fn watch_pane_cwds(&mut self, cx: &mut Context<Self>) {
        if self.cwd_watch.is_some() {
            return;
        }
        self.cwd_watch = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(CWD_EVERY).await;
            let Ok(asks) = this.update(cx, |this, cx| this.ask_pane_cwds(cx)) else {
                return;
            };
            if asks.is_empty() {
                continue;
            }
            let answers = cx.background_executor().spawn(async move { collect_cwds(asks, CWD_WAIT) }).await;
            if this.update(cx, |this, cx| this.note_pane_cwds(answers, cx)).is_err() {
                return;
            }
        }));
    }

    /// Ask each running shell of the shell tabs where it is; the answers
    /// come on the receivers.
    fn ask_pane_cwds(&self, cx: &App) -> Vec<CwdAsk> {
        let mut asks = Vec::new();
        for (at, set) in self.panes.iter().filter(|(at, _)| at.is_shell_tab()) {
            for (id, s) in &set.sessions {
                if s.ended.is_some() || s.launch.kind != LaunchKind::Shell {
                    continue;
                }
                if let Some(rx) = s.view.read(cx).ask_cwd(cx) {
                    asks.push((at.clone(), id.clone(), rx));
                }
            }
        }
        asks
    }

    /// Where the shell tabs' shells said they are: kept, and saved with the
    /// window when any moved.
    pub(crate) fn note_pane_cwds(&mut self, answers: Vec<(PaneHome, PaneId, PathBuf)>, cx: &mut Context<Self>) {
        let mut moved = false;
        for (tab, id, dir) in answers {
            let Some(set) = self.panes.get_mut(&tab) else {
                continue;
            };
            if set.layout.pane(&id).is_some() && set.cwds.get(&id) != Some(&dir) {
                set.cwds.insert(id, dir);
                moved = true;
            }
        }
        if moved {
            self.save_shell_tabs(cx);
        }
    }

    /// Ask every shell where it is and wait (briefly, [`CWD_WAIT`] in all)
    /// for the answers: the app is quitting, and a `cd` since the last round
    /// should still be what the next launch starts in. Blocking.
    pub(crate) fn note_pane_cwds_now(&mut self, cx: &mut Context<Self>) {
        let asks = self.ask_pane_cwds(cx);
        if asks.is_empty() {
            return;
        }
        let answers = collect_cwds(asks, CWD_WAIT);
        self.note_pane_cwds(answers, cx);
    }

    /// End every pane of shell tab `id` (its tab is closing) and let its set
    /// go.
    pub(crate) fn end_shell_tab_panes(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (tab, set) = (self.shells.remove(id), self.panes.remove(&PaneHome::shell(id)));
        self.end_shell_tab(tab, set, cx);
        self.sync_shell_ends(window, cx);
        self.save_shell_tabs(cx);
    }

    /// Tell the app what ends this window's shell-tab sessions, for when
    /// the window closes while others stay open ([`window_closed`]).
    pub(crate) fn sync_shell_ends(&self, window: &Window, cx: &mut App) {
        let ends = self.shell_ends();
        if cx.has_global::<Shell>() {
            cx.global_mut::<Shell>().shell_ends.insert(window.window_handle().window_id(), ends);
        }
    }

    // ----- each frame ----------------------------------------------------------

    /// The shown set's session panes take the insets its shape asks for (a
    /// shell tab's lone pane the main area's, a split's the tighter ones).
    pub(crate) fn sync_pane_insets(&mut self, cx: &mut Context<Self>) {
        let Some(set) = self.shown_panes() else {
            return;
        };
        let (x, y) = set.pane_insets();
        let views: Vec<_> = set.sessions.values().map(|s| s.view.clone()).collect();
        for view in views {
            if view.read(cx).insets() != (x, y, y) {
                view.update(cx, |v, cx| {
                    v.set_inset_x(x);
                    v.set_inset_y(y, y);
                    cx.notify();
                });
            }
        }
    }
}
