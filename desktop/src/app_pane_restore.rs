//! The window's half of keeping split panes (`sp-desktop-restore`,
//! `Plans/split-panes.md` 2.4 to 2.6): saving each tab's layout, bringing
//! its panes back on their sessions, shell tabs as tabs of panes, and what
//! quitting leaves running.
//!
//! - **Project tabs**: the layout is the `desktop` section of the project's
//!   `panes.json`. It opens the first time the tab shows in this window (at
//!   launch, a tab switch, a tear-off into this window); each session pane's
//!   name is then looked up off the UI thread and the pane attaches, closes
//!   (a shell that exited cleanly while nobody watched) or keeps a card.
//! - **Shell tabs**: a layout with no main pane, saved with the window
//!   (`WindowState::shell_tabs`) and rebuilt when the window is.
//! - **Saving**: 500ms after the last change, as a tab leaves the window or
//!   is hidden, and on quit.
//! - **Quitting** (⌘Q, Detach) ends no pane: every session keeps running
//!   and reattaches at the next launch. Closing a shell tab ends its panes,
//!   and so does closing a window while others stay open (its slot isn't
//!   reopened, so nothing would bring the tab back).

use std::sync::Arc;
use std::time::Instant;

use gpui::{Context, Window};
use shelbi_app::launch::shell::ShellSpec;
use shelbi_app::panes::{Layout, PaneContent, PaneId, TabKind};

use super::*;
use crate::panes::set::{PaneMachine, PaneSet};
use crate::panes::store::{self as pane_store, Outcome, Restored};
use crate::panes::{self, SPLIT_INSET_X, SPLIT_INSET_Y};
use crate::project_tabs::is_shell_tab;
use crate::views::session_view::{TERMINAL_INSET_X, TERMINAL_INSET_Y};
use crate::views::shell_tab::ShellTab;
use crate::window_state::SavedShellTab;

/// What ends one shell-tab pane's session (`Shell::shell_ends`).
pub(crate) type PaneEnder = Arc<dyn Fn() + Send + Sync>;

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

    /// The shown project tab's saved layout, opened the first time it shows
    /// in this window: a tab whose layout was split gets its set back, and
    /// its session panes are looked for. A tab never split stays as it was
    /// (no set until its first split).
    pub(crate) fn restore_shown_panes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chooser {
            return;
        }
        let tab = self.shown_id();
        if self.panes.contains_key(&tab) || !self.panes_checked.insert(tab.clone()) {
            return;
        }
        let Some(path) = panes::env(cx).layout_path(self.project_handle.key()) else {
            return;
        };
        let layout = pane_store::load(&path);
        if layout.len() <= 1 {
            return;
        }
        let Some(machine) = self.pane_machine() else {
            // A remote tab whose link isn't up: looked at again once it is.
            self.panes_checked.remove(&tab);
            return;
        };
        let project = self.project_handle.name().to_string();
        let mut set = PaneSet::with_layout(&project, machine, layout);
        set.keep_in(Some(path));
        self.adopt_panes(&tab, set, window, cx);
    }

    /// Make `set` tab `tab`'s, its choosing panes waiting for their menu and
    /// its session panes looked for.
    pub(crate) fn adopt_panes(&mut self, tab: &str, mut set: PaneSet, window: &mut Window, cx: &mut Context<Self>) {
        let choosing: Vec<PaneId> = set
            .layout
            .panes()
            .filter(|(_, c)| matches!(c, PaneContent::Choosing { .. }))
            .map(|(id, _)| id.clone())
            .collect();
        for id in choosing {
            set.choosing.insert(id, cx.focus_handle());
        }
        self.panes.insert(tab.to_string(), set);
        self.look_for_sessions(tab, window, cx);
        cx.notify();
    }

    /// Look for each of tab `tab`'s session panes' sessions, off the UI
    /// thread; each pane attaches, closes or keeps a card as its answer
    /// comes back ([`Self::pane_restored`]).
    fn look_for_sessions(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) {
        let env = panes::env(cx);
        let Some(set) = self.panes.get_mut(tab) else {
            return;
        };
        let ids: Vec<PaneId> = set
            .layout
            .panes()
            .filter(|(id, c)| matches!(c, PaneContent::Session(_)) && !set.sessions.contains_key(*id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            set.restoring.insert(id.clone());
            let project = set.project.clone();
            let machine = set.machine.clone();
            let env = env.clone();
            let look = id.clone();
            let work = cx.background_executor().spawn(async move {
                pane_store::look_for_session(&|| match &machine {
                    PaneMachine::Local => env.probe(&project, &look),
                    PaneMachine::Remote(far) => far.probe(&look),
                })
            });
            let tab = tab.to_string();
            cx.spawn_in(window, async move |this, cx| {
                let restored = work.await;
                this.update_in(cx, |this, window, cx| this.pane_restored(&tab, &id, restored, window, cx))
                    .ok();
            })
            .detach();
        }
    }

    /// Restored pane `id` found `restored` under its name (plan 2.5).
    fn pane_restored(&mut self, tab: &str, id: &PaneId, restored: Restored, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes.get_mut(tab) else {
            return;
        };
        if !set.restoring.remove(id) || set.sessions.contains_key(id) {
            // Closed, or relaunched, while it looked.
            return;
        }
        let Some(PaneContent::Session(launch)) = set.layout.pane(id).cloned() else {
            return;
        };
        match pane_store::outcome(&launch, restored) {
            Outcome::Attach => self.start_pane(tab, id, launch, false, None, window, cx),
            Outcome::Close => self.pane_close(tab, id, window, cx),
            Outcome::Card(ended) => self.start_pane(tab, id, launch, false, Some(ended), window, cx),
        }
        // The pane that has focus takes the keyboard as it comes up.
        let focused = self.panes.get(tab).is_some_and(|s| s.layout.focused() == id);
        if focused && self.pane_tab_shown(tab) && self.client.focus() == Focus::Main && self.overlay.is_none() {
            self.focus_main_view(window, cx);
        }
        cx.notify();
    }

    /// Tab `tab` is moving to another window (a drag, a tear-off, Move to
    /// Window): its layout is written for that window to read, and its
    /// views here let go of their sessions, which keep running
    /// (`a_torn_off_tab_keeps_its_panes`).
    pub(crate) fn release_tab_panes(&mut self, tab: &str, cx: &mut Context<Self>) {
        self.panes_checked.remove(tab);
        if let Some(mut set) = self.panes.remove(tab) {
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
        for (tab, set) in self.panes.iter_mut() {
            let Some(due) = set.note_changes(now) else {
                continue;
            };
            if set.save_is_due(now) {
                if is_shell_tab(tab) {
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

    /// Write every layout with a change now (quitting, a tab leaving), the
    /// shell tabs' into the window's state.
    pub(crate) fn flush_pane_saves(&mut self, cx: &mut Context<Self>) {
        for (tab, set) in self.panes.iter_mut() {
            if !is_shell_tab(tab) {
                set.write();
            }
        }
        self.save_shell_tabs(cx);
    }

    /// The window's shell tabs as it saves them: each one's place in its
    /// tab set, its label and its layout.
    pub(crate) fn saved_shell_tabs(&self) -> Vec<SavedShellTab> {
        let sets = std::iter::once((self.machine.host().map(str::to_string), &self.tabs))
            .chain(self.away.values().map(|set| (set.machine().host().map(str::to_string), &set.tabs)));
        let mut saved = Vec::new();
        for (host, tabs) in sets {
            for (index, id) in tabs.order().iter().enumerate() {
                let (Some(tab), Some(set)) = (self.shells.get(id), self.panes.get(id)) else {
                    continue;
                };
                saved.push(SavedShellTab {
                    index,
                    label: tab.label().to_string(),
                    set: host.clone(),
                    layout: set.layout.save(),
                });
            }
        }
        saved
    }

    /// Save the shell tabs with the window's state, if they changed.
    pub(crate) fn save_shell_tabs(&mut self, cx: &mut Context<Self>) {
        let saved = self.saved_shell_tabs();
        for (tab, set) in self.panes.iter_mut() {
            if is_shell_tab(tab) {
                set.take_unsaved();
            }
        }
        if self.window_state.shell_tabs != saved {
            self.window_state.shell_tabs = saved;
            self.schedule_save(cx);
        }
    }

    // ----- shell tabs --------------------------------------------------------

    /// A new shell tab `id` for `spec`: one Shell pane in its folder,
    /// started now.
    pub(crate) fn add_shell_tab(&mut self, id: &str, spec: &ShellSpec, window: &mut Window, cx: &mut Context<Self>) {
        let launch = ShellTab::first_pane(spec);
        let layout = Layout::shell_tab(PaneContent::Session(launch.clone()));
        let first = layout.focused().clone();
        let mut set = PaneSet::with_layout("", PaneMachine::Local, layout);
        set.keep_in(None);
        self.shells.insert(id.to_string(), ShellTab::for_spec(spec));
        self.panes.insert(id.to_string(), set);
        self.start_pane(id, &first, launch, true, None, window, cx);
        self.save_shell_tabs(cx);
    }

    /// The shell tabs a saved window had: each back in its set at its place,
    /// its panes reattaching (`a_shell_tab_comes_back_after_quit`). A layout
    /// that doesn't read is dropped (logged).
    pub(crate) fn restore_shell_tabs(&mut self, saved: Vec<SavedShellTab>, window: &mut Window, cx: &mut Context<Self>) {
        let mut saved = saved;
        saved.sort_by_key(|s| s.index);
        for tab in saved {
            let layout = match tab.layout.restore(TabKind::Shell) {
                Ok(layout) => layout,
                Err(error) => {
                    tracing::warn!(%error, "a saved shell tab's layout was set aside");
                    continue;
                }
            };
            let id = crate::views::shell_tab::next_id();
            let machine = shelbi_app::launch::machines::MachineId::from_host(tab.set.as_deref());
            let placed = if machine == self.machine {
                self.tabs.insert_shell_at(&id, tab.index)
            } else {
                self.away.get_mut(&machine).is_some_and(|set| set.tabs.insert_shell_at(&id, tab.index))
            };
            if !placed {
                continue;
            }
            let mut set = PaneSet::with_layout("", PaneMachine::Local, layout);
            set.keep_in(None);
            self.shells.insert(id.clone(), ShellTab::labelled(tab.label));
            self.adopt_panes(&id, set, window, cx);
        }
        self.save_shell_tabs(cx);
        self.sync_shell_ends(window, cx);
    }

    /// End every pane of shell tab `id` (its tab is closing) and let its set
    /// go.
    pub(crate) fn end_shell_tab_panes(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.shells.remove(id);
        if let Some(set) = self.panes.remove(id) {
            for s in set.sessions.values() {
                s.view.update(cx, |v, cx| {
                    v.note_deliberate_close();
                    v.hide(cx);
                });
                s.end_session();
            }
        }
        self.sync_shell_ends(window, cx);
        self.save_shell_tabs(cx);
    }

    /// Tell the app what ends this window's shell-tab sessions, for when
    /// the window closes while others stay open ([`window_closed`]).
    pub(crate) fn sync_shell_ends(&self, window: &Window, cx: &mut App) {
        let ends: Vec<PaneEnder> = self
            .panes
            .iter()
            .filter(|(tab, _)| is_shell_tab(tab))
            .flat_map(|(_, set)| set.sessions.values().map(|s| s.end.clone()))
            .collect();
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
