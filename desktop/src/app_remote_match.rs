//! A window's tabs on another machine follow what is open there.
//!
//! Each time the app connects to a machine, a window's tabs there become the
//! projects and shells open in that machine's own Shelbi app, in its order,
//! with its selected tab selected ([`ShelbiWindow::match_remote`]). It happens
//! once per connect, as the machine comes up under the window or the window
//! first arrives on it: after that the tabs are the window's own to move,
//! open and close until the next connect, and a listing read again, a link
//! that dropped and came back, or a switch to another machine and back move
//! none.
//!
//! - **Its shells** are attached to where they run, one tab each with its
//!   splits. Nothing here starts one again, or ends one but by closing its tab
//!   or pane: the panes that are that machine's own are
//!   [`ShellTab::there`](crate::views::shell_tab::ShellTab::there).
//! - **Shells this app opened there** aren't in that machine's list. They
//!   come after its tabs, in the order they had here, while they run.
//! - **Another window** on the machine keeps its tabs: two windows don't share
//!   one.
//! - **What the user did while it connected** stands: the tab they moved to
//!   stays selected, and a project they opened stays.

use std::collections::BTreeSet;

use gpui::{App, Context, Window};
use shelbi_app::launch::ssh::{RemoteShell, RemoteTab};
use shelbi_app::panes::{PaneId, SavedLayout, TabKind};

use super::*;
use crate::panes::PaneHome;
use crate::views::shell_tab::Waiting;
use crate::window_state::SavedShellTab;

/// What the other windows have on a machine.
#[derive(Default)]
struct Elsewhere {
    tabs: HashSet<String>,
    /// The sessions of their shell tabs.
    sessions: BTreeSet<PaneId>,
}

/// What windows other than `me` have on `machine`: the ones on it, and the
/// ones away whose set there is from connect `visit`. An older set is made
/// afresh when its window comes back, so it holds nothing.
fn held_elsewhere(machine: &MachineId, visit: u64, me: Option<WindowId>, cx: &App) -> Elsewhere {
    let mut held = Elsewhere::default();
    let others = shelbi_windows(cx).into_iter().filter(|h| Some(h.window_id()) != me);
    for w in others.filter_map(|h| h.read(cx).ok()) {
        let tabs = if &w.machine == machine {
            Some(&w.tabs)
        } else {
            let is_from_it = machine.host().and_then(|host| w.matched.get(host)) == Some(&visit);
            w.away.get(machine).filter(|_| is_from_it).map(|set| &set.tabs)
        };
        for id in tabs.into_iter().flat_map(|tabs| tabs.order()) {
            if is_shell_tab(id) {
                held.sessions.extend(w.shell_sessions(id));
            } else if is_project_tab(id) {
                held.tabs.insert(id.clone());
            }
        }
    }
    held
}

/// Shell tab layout `ours`, whose panes `there` are the machine's own, now
/// that its tab there is `theirs`: theirs, with the panes split here kept.
fn merged(theirs: &SavedLayout, ours: &SavedLayout, there: &BTreeSet<PaneId>) -> SavedLayout {
    let open: BTreeSet<&PaneId> = theirs.sessions().collect();
    let is_mine = |id: &PaneId| !there.contains(id) && !open.contains(id);
    let Some(mine) = ours.keeping(is_mine) else {
        return theirs.clone();
    };
    if there.iter().eq(open.iter().copied()) {
        // The same panes there: where the ones split here are stands.
        return ours.clone();
    }
    let beside = theirs.clone().restore(TabKind::Shell).and_then(|t| t.beside(mine.restore(TabKind::Shell)?));
    // Too many for one tab.
    beside.map_or_else(|_| ours.clone(), |layout| layout.save())
}

impl ShelbiWindow {
    /// Whether the window's tabs on `host` are from an earlier connect, or
    /// it has none yet, and the machine is up now.
    pub(crate) fn match_due(&self, host: &str, cx: &App) -> bool {
        let visit = self.registry.read(cx).visit(host);
        visit.is_some() && self.matched.get(host) != visit.as_ref()
    }

    /// Match `host`'s tabs again when the window is next on it, connected
    /// anew or not.
    pub(crate) fn match_again(&mut self, host: &str) {
        self.matched.remove(host);
    }

    /// Project `key` is asked for by name: if its machine's tabs are still to
    /// be matched, it has one there, selected.
    pub(crate) fn ask_for(&mut self, key: &ProjectKey, cx: &App) {
        let Some(host) = key.host() else {
            return;
        };
        if self.match_due(host, cx) || self.registry.read(cx).visit(host).is_none() {
            self.asked = Some(key.clone());
        }
    }

    /// The window waits for its machine: what is selected from now on is the
    /// user's doing ([`Self::match_remote`]).
    pub(crate) fn note_waiting(&mut self, cx: &App) {
        let waits = self.machine.host().is_some_and(|host| self.registry.read(cx).visit(host).is_none());
        self.waited_on = waits.then(|| MachineTabs::new(self.tabs.clone(), self.selected_tab()));
    }

    /// Match the window's tabs to its machine if that is due, and show the
    /// tab it lands on. Whether it was.
    pub(crate) fn match_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.match_remote(self.selected_tab(), window, cx) else {
            return false;
        };
        self.switch_to(&id, window, cx);
        true
    }

    /// Make the window's tabs what is open on its machine, once per connect
    /// (the module's docs say what stays): the tab to select, or `None` when
    /// it isn't due. `current` is the one selected now (or left selected, for
    /// a window on its way there).
    pub(crate) fn match_remote(
        &mut self,
        current: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let host = self.machine.host()?.to_string();
        // The saved shell tabs are still to come back among the tabs.
        if !self.shells_restored || !self.match_due(&host, cx) {
            return None;
        }
        let registry = self.registry.read(cx);
        let (visit, listing) = (registry.visit(&host)?, registry.remote(&host)?.listing.clone());
        self.matched.insert(host.clone(), visit);
        let me = self.handle.map(|h| h.window_id());
        let elsewhere = held_elsewhere(&self.machine, visit, me, cx);

        let before = self.tabs.clone();
        let waited_on = self.waited_on.take();
        let asked = self.asked.take().filter(|key| key.host() == Some(host.as_str())).map(|key| tab_id(&key));
        let in_settings = matches!(self.route, Route::Settings(_));
        let moved = in_settings || waited_on.as_ref().is_some_and(|was| was.selected != current);

        let (open, selected_there) = machine_tabs::open_there(&listing);
        let mut order: Vec<String> = Vec::new();
        let mut selected = None;
        for tab in &open {
            let id = match tab {
                RemoteTab::Project(name) => {
                    Some(tab_id(&ProjectKey::remote(&host, name))).filter(|id| !elsewhere.tabs.contains(id))
                }
                RemoteTab::Shell(session) => listing
                    .shells
                    .iter()
                    .find(|shell| shell.session == *session)
                    .and_then(|shell| self.take_their_shell(&host, shell, &elsewhere, cx)),
            };
            let Some(id) = id.filter(|id| !order.contains(id)) else {
                continue;
            };
            if selected_there.as_ref() == Some(tab) {
                selected = Some(id.clone());
            }
            order.push(id);
        }
        // The shells opened from here, and a tab that isn't there any more but
        // for the panes split here.
        for id in before.order().iter().filter(|id| is_shell_tab(id)) {
            if !order.contains(id) && self.keep_own_shell(id, cx) {
                order.push(id.clone());
            }
        }
        // Projects opened while it connected.
        let was_there = |id: &String| waited_on.as_ref().is_none_or(|was| was.tabs.contains(id));
        let opened = before.projects().into_iter().filter(|id| !was_there(id));
        for id in opened.chain(asked.clone()) {
            if !order.contains(&id) {
                order.push(id);
            }
        }
        if order.is_empty() || (moved && current.as_deref() == Some(NEW_TAB)) {
            order.push(NEW_TAB.to_string());
        }

        self.tabs = ProjectTabs::on(self.machine.clone(), order);
        for id in before.order().iter().filter(|id| !self.tabs.contains(id)).cloned().collect::<Vec<_>>() {
            if is_shell_tab(&id) {
                self.let_go_of_shell(&id, cx);
                self.shells.remove(&id);
                if self.shell.as_deref() == Some(id.as_str()) {
                    self.shell = None;
                }
            } else if is_project_tab(&id) {
                self.release_tab_panes(&id, cx);
            }
        }
        self.place_tab_pill = true;
        self.tabs_changed(cx);
        self.save_shell_tabs(cx);
        self.sync_shell_ends(window, cx);
        self.wake_far_shells(window, cx);
        tracing::info!(host, tabs = ?self.tabs.order(), "the window's tabs are what is open there");

        let current = current.filter(|id| self.tabs.contains(id));
        current
            .clone()
            .filter(|_| moved)
            .or(asked)
            .or(selected)
            .or(current)
            .or_else(|| self.tabs.order().first().cloned())
    }

    /// The tab for `shell`, open in `host`'s own app: the one this window has
    /// for it already, else a new one, waiting to attach to its sessions.
    /// `None` when another window has it, or it was closed here and only its
    /// end is still to reach the machine.
    fn take_their_shell(
        &mut self,
        host: &str,
        shell: &RemoteShell,
        elsewhere: &Elsewhere,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if shell.layout.sessions().any(|id| elsewhere.sessions.contains(id)) {
            return None;
        }
        let theirs = shell.layout.keeping(|id| !self.far_ends.owes(host, id))?;
        let there: BTreeSet<PaneId> = theirs.sessions().cloned().collect();
        let mine = self.tabs.order().iter().find(|id| !self.shell_sessions(id).is_disjoint(&there)).cloned();
        let saved = SavedShellTab {
            index: 0,
            label: shell.label.clone(),
            named: shell.named,
            set: Some(host.to_string()),
            layout: theirs,
            cwds: Default::default(),
            selected: false,
            there: there.clone(),
        };
        let Some(id) = mine else {
            let id = crate::views::shell_tab::next_id();
            let tab = ShellTab::waiting(self.machine.clone(), Waiting::Restore(Box::new(saved)));
            self.shells.insert(id.clone(), tab);
            return Some(id);
        };
        let ours = self.shell_layout(&id)?;
        let was_there = self.shells.get(&id)?.there().clone();
        // Attached to those panes as it is.
        let is_live = self.panes.contains_key(&PaneHome::shell(&id)) && there == was_there;
        let layout = merged(&saved.layout, &ours, &was_there);
        if !is_live {
            self.let_go_of_shell(&id, cx);
        }
        let tab = self.shells.get_mut(&id)?;
        tab.is_theirs(&saved);
        if !is_live {
            let (label, named) = (tab.label().to_string(), Some(tab.is_named()));
            tab.wait_for(Waiting::Restore(Box::new(SavedShellTab { label, named, layout, ..saved })));
        }
        Some(id)
    }

    /// Whether shell tab `id`, which isn't among the ones open in its
    /// machine's app, stays: with the panes that were opened from here.
    fn keep_own_shell(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let Some(there) = self.shells.get(id).map(|tab| tab.there().clone()) else {
            return false;
        };
        if there.is_empty() {
            return true;
        }
        let Some(layout) = self.shell_layout(id).and_then(|layout| layout.keeping(|id| !there.contains(id))) else {
            return false;
        };
        self.let_go_of_shell(id, cx);
        let Some(tab) = self.shells.get_mut(id) else {
            return false;
        };
        let saved = SavedShellTab {
            index: 0,
            label: tab.label().to_string(),
            named: Some(tab.is_named()),
            set: tab.machine().host().map(str::to_string),
            layout,
            cwds: Default::default(),
            selected: false,
            there: BTreeSet::new(),
        };
        tab.is_theirs(&saved);
        tab.wait_for(Waiting::Restore(Box::new(saved)));
        true
    }

    /// Shell tab `id`'s panes: open, or waiting for its machine.
    fn shell_layout(&self, id: &str) -> Option<SavedLayout> {
        if let Some(set) = self.panes.get(&PaneHome::shell(id)) {
            return Some(set.layout.save());
        }
        match self.shells.get(id)?.waits_for()? {
            Waiting::Restore(saved) => Some(saved.layout.clone()),
            Waiting::Open { .. } => None,
        }
    }

    /// The sessions of shell tab `id`'s panes.
    fn shell_sessions(&self, id: &str) -> BTreeSet<PaneId> {
        self.shell_layout(id).map(|layout| layout.sessions().cloned().collect()).unwrap_or_default()
    }
}
