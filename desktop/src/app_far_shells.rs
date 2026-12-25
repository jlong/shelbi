//! Shell tabs on another machine (`remote-shells`): in a window on a remote,
//! every shell opens on that remote.
//!
//! A remote shell tab is a shell tab like any other (`app_pane_restore.rs`):
//! a tab of panes with no main pane, saved with the window, each pane a
//! session named `/pane/<id>`, on the machine whose tab set it is in. What
//! is its own is that its machine may not be up:
//!
//! - **Waiting**: the tab opens at once, with no panes, and shows its
//!   window's machine screen. Once the app's registry has the machine
//!   connected ([`ShelbiWindow::wake_far_shells`]), a new shell asks where it
//!   opens there (the far config knows the project's folder and the
//!   workspace's worktree) and a restored one looks for its sessions.
//! - **A dropped link** is the panes' own to wait out, as a remote project
//!   tab's are: the sessions run on, and the views attach again.
//! - **A machine let go** (Disconnect), or connected again over a new link:
//!   its tabs go back to waiting ([`ShelbiWindow::check_far_links`]), and
//!   pick up where they were on the next connect.
//! - **Closing** ends the sessions there. One that can't be ended now is
//!   written down and ended on the next connect ([`crate::panes::far_ends`]),
//!   and a toast says it's still running.

use std::time::{Duration, Instant};

use gpui::{Context, Window};
use shelbi_app::launch::shell::ShellPlace;
use shelbi_app::panes::remote::{FarPlace, PlacedShell};
use shelbi_app::panes::{LaunchKind, PaneContent, PaneId, PaneLaunch, TabKind};
use shelbi_app::session::remote::RemotePaneError;
use shelbi_app::toast::Toast;

use super::*;
use crate::panes::far_ends::{self, FarEnd};
use crate::panes::remote::RemotePanes;
use crate::panes::set::{PaneMachine, PaneSession, PaneSet};
use crate::panes::{EndSession, PaneHome};
use crate::views::shell_tab::Waiting;
use crate::window_state::SavedShellTab;

/// How soon a shell that lost its machine mid-question asks again.
const ASK_AGAIN: Duration = Duration::from_secs(1);

/// How long quitting waits, in all, for the far shells it ends.
const QUIT_WAIT: Duration = Duration::from_secs(1);

/// One pane's session to end.
pub(crate) struct Ending {
    end: EndSession,
    background: bool,
    /// Its machine, when that is known to be out of reach now.
    out_of_reach: Option<String>,
}

impl PaneSet {
    /// What ends pane session `s` of this tab. `None` for one on another
    /// machine that's known to be over: nothing is left there to end, reached
    /// or not.
    pub(crate) fn ending(&self, s: &PaneSession) -> Option<Ending> {
        let far = matches!(self.machine, PaneMachine::Remote(_)) || s.launch.kind.machine().is_some();
        if far && s.is_over() {
            return None;
        }
        let out_of_reach = match &self.machine {
            PaneMachine::Local => None,
            PaneMachine::Remote(far) => (!far.link.is_up()).then(|| far.host.clone()),
        };
        Some(Ending {
            end: s.end.clone(),
            background: s.end_in_background,
            out_of_reach,
        })
    }

    /// The far panes still being looked for, whose sessions may run.
    fn far_unfound(&self) -> Vec<FarEnd> {
        match &self.machine {
            PaneMachine::Local => Vec::new(),
            PaneMachine::Remote(far) => self.restoring.iter().map(|id| far.far_end(id, None)).collect(),
        }
    }
}

/// The sessions a saved shell tab on `host` may have running there.
fn saved_ends(host: &str, saved: &SavedShellTab) -> Vec<FarEnd> {
    let Ok(layout) = saved.layout.clone().restore(TabKind::Shell) else {
        return Vec::new();
    };
    layout
        .panes()
        .filter(|(_, c)| matches!(c, PaneContent::Session(_)))
        .map(|(id, _)| FarEnd {
            host: host.to_string(),
            project: String::new(),
            id: id.clone(),
            on: None,
        })
        .collect()
}

impl ShelbiWindow {
    // ----- opening ---------------------------------------------------------------

    /// Open a login shell at `place` on `host`, the window's machine, in a
    /// tab `at` the New tab's place or after the others, and show it.
    /// `project` is the one `place` is in there (empty for the home folder).
    pub(crate) fn open_far_shell(
        &mut self,
        host: &str,
        project: String,
        place: ShellPlace,
        at: ShellTabAt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = crate::views::shell_tab::next_id();
        let changed = match at {
            ShellTabAt::NewTab => self.tabs.replace(NEW_TAB, &id),
            ShellTabAt::End => self.tabs.insert(&id),
        };
        let waiting = Waiting::Open {
            project,
            place,
            from_new_tab: at == ShellTabAt::NewTab,
            asking: false,
        };
        self.shells.insert(id.clone(), ShellTab::waiting(MachineId::Host(host.to_string()), waiting));
        if changed {
            self.tabs_changed(cx);
        }
        self.show_shell(&id, window, cx);
    }

    /// Start what waits on a machine that is connected now: a new shell asks
    /// where it opens, a restored tab gets its panes, which look for their
    /// sessions. A tab on a machine that isn't stays as it is.
    pub(crate) fn wake_far_shells(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let waiting: Vec<(String, String)> = self
            .shells
            .iter()
            .filter(|(_, tab)| tab.is_ready_to_ask())
            .filter_map(|(id, tab)| Some((id.clone(), tab.machine().host()?.to_string())))
            .collect();
        for (id, host) in waiting {
            let Some(far) = self.far_shell_panes(&host, cx) else {
                continue;
            };
            match self.shells.get_mut(&id).and_then(ShellTab::ask) {
                Some(Waiting::Open { project, place, .. }) => self.place_far_shell(&id, far, project, place, window, cx),
                Some(Waiting::Restore(saved)) => self.restore_far_shell(&id, far, *saved, window, cx),
                None => {}
            }
        }
    }

    /// What shell panes on `host` ride, while the app has it connected.
    fn far_shell_panes(&self, host: &str, cx: &mut Context<Self>) -> Option<RemotePanes> {
        let registry = self.registry.read(cx);
        if registry.status(host) != MachineStatus::Connected {
            return None;
        }
        let remote = registry.remote(host)?.clone();
        let (handle, sessions) =
            shelbi_app::remote_window::remote_handle(&remote.session, "", remote.link.clone(), remote.remote.clone());
        // The machine's watch hears what their reconnects are refused.
        self.registry.update(cx, |r, _| r.add_panes(host, &sessions));
        Some(RemotePanes {
            host: host.to_string(),
            project: String::new(),
            sessions,
            link: remote.link,
            files: handle.link,
            checkout: None,
            ends: self.far_ends.clone(),
        })
    }

    /// Ask `far` where tab `id`'s new shell opens, off the UI thread.
    fn place_far_shell(
        &mut self,
        id: &str,
        far: RemotePanes,
        project: String,
        place: ShellPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let work = cx.background_executor().spawn({
            let far = far.clone();
            async move { far.sessions.place_shell(&project, FarPlace::from(&place)) }
        });
        let id = id.to_string();
        cx.spawn_in(window, async move |this, cx| {
            let placed = work.await;
            this.update_in(cx, |this, window, cx| this.far_shell_placed(&id, far, placed, window, cx)).ok();
        })
        .detach();
    }

    /// Tab `id`'s new shell has its place there: it starts. One whose
    /// machine went away meanwhile waits for it; any other answer closes the
    /// tab and says why: no shell opens in its place, here or there.
    fn far_shell_placed(
        &mut self,
        id: &str,
        far: RemotePanes,
        placed: Result<PlacedShell, RemotePaneError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.shells.get_mut(id) else {
            // Closed while it asked.
            return;
        };
        match placed {
            Ok(shell) => {
                tab.opened(shell.label);
                let label = tab.label().to_string();
                let launch = PaneLaunch {
                    kind: LaunchKind::Shell,
                    dir: shell.dir,
                };
                self.start_shell_tab(id, PaneMachine::Remote(far), launch, window, cx);
                if self.shows(id) {
                    window.set_window_title(&label);
                    self.keep_shell_focus(window, cx);
                }
                cx.notify();
            }
            Err(RemotePaneError::Unreachable(why)) => {
                tracing::info!(host = far.host, why, "a shell's machine went away as it opened: it waits");
                tab.asked();
                self.wake_far_shells_soon(window, cx);
            }
            Err(error) => {
                let line = match &error {
                    RemotePaneError::ShellsUnsupported { .. } => error.to_string(),
                    _ => format!(
                        "Couldn't open a shell on {}: {error}",
                        shelbi_app::remote_window::bare_host(&far.host)
                    ),
                };
                self.drop_unopened_shell(id, window, cx);
                self.show_toast(Some(Toast::error(line)), cx);
            }
        }
    }

    /// Take tab `id` away: its shell never opened. One opened from the New
    /// tab gives it its place back.
    fn drop_unopened_shell(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let from_new_tab = matches!(
            self.shells.get(id).and_then(ShellTab::waits_for),
            Some(Waiting::Open { from_new_tab: true, .. })
        );
        if !from_new_tab || !self.tabs.contains(id) || self.tabs.contains(NEW_TAB) {
            self.close_shell_tab(id, window, cx);
            return;
        }
        let shown = self.shows(id);
        self.shells.remove(id);
        if shown {
            self.tabs.replace(id, NEW_TAB);
            self.shell = None;
            self.tabs_changed(cx);
            self.open_new_tab(window, cx);
        } else {
            self.tabs.remove(id);
            self.tabs_changed(cx);
        }
    }

    /// The keyboard goes to the shown shell tab's focused pane, unless
    /// something else has it.
    pub(crate) fn keep_shell_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.client.focus() == Focus::Main && self.overlay.is_none() && !self.renaming() {
            self.focus_main_view(window, cx);
        }
    }

    fn wake_far_shells_soon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let timer = cx.background_executor().timer(ASK_AGAIN);
        cx.spawn_in(window, async move |this, cx| {
            timer.await;
            this.update_in(cx, |this, window, cx| this.wake_far_shells(window, cx)).ok();
        })
        .detach();
    }

    // ----- bringing back -----------------------------------------------------------

    /// Tab `id`'s machine is up: its saved panes look for their sessions
    /// there.
    fn restore_far_shell(
        &mut self,
        id: &str,
        far: RemotePanes,
        saved: SavedShellTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // It's open again: nothing of it is left to end.
        self.far_ends.keep(&saved_ends(&far.host, &saved));
        let layout = match saved.layout.clone().restore(TabKind::Shell) {
            Ok(layout) => layout,
            Err(error) => {
                tracing::warn!(%error, "a saved shell tab's layout was set aside");
                self.close_shell_tab(id, window, cx);
                return;
            }
        };
        let label = self.shells.get(id).map(|tab| tab.label().to_string()).unwrap_or(saved.label);
        if let Some(tab) = self.shells.get_mut(id) {
            tab.opened(label);
        }
        let mut set = PaneSet::with_layout("", PaneMachine::Remote(far), layout);
        set.keep_in(None);
        set.cwds = saved.cwds.into_iter().collect();
        self.adopt_panes(&PaneHome::shell(id), set, window, cx);
        self.sync_shell_ends(window, cx);
        self.watch_pane_cwds(cx);
        if self.shows(id) {
            self.keep_shell_focus(window, cx);
        }
    }

    /// Pane `id`'s machine couldn't say whether its session runs: look
    /// again in a moment. Its machine screen, or the pane's Reattaching line,
    /// shows meanwhile.
    pub(crate) fn look_again(&mut self, at: &PaneHome, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes.get_mut(at) else {
            return;
        };
        set.restoring.insert(id.clone());
        let timer = cx.background_executor().timer(ASK_AGAIN);
        let (at, id) = (at.clone(), id.clone());
        cx.spawn_in(window, async move |this, cx| {
            timer.await;
            this.update_in(cx, |this, window, cx| {
                if this.panes.get(&at).is_some_and(|set| set.restoring.contains(&id)) {
                    this.look_for_pane(&at, &id, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Restored pane `id`'s session is gone from its machine: a fresh shell
    /// starts there, in the folder it was last in while that is still one
    /// ([`RemotePanes::folder`]).
    pub(crate) fn recreate_far_shell(
        &mut self,
        at: &PaneHome,
        id: &PaneId,
        far: RemotePanes,
        launch: PaneLaunch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(set) = self.panes.get_mut(at) else {
            return;
        };
        set.restoring.insert(id.clone());
        let cwd = set.cwds.get(id).cloned();
        let opened_in = launch.dir.clone();
        let last = cwd.clone();
        let work = cx
            .background_executor()
            .spawn(async move { far.folder(last.as_deref(), &opened_in) });
        let (at, id) = (at.clone(), id.clone());
        cx.spawn_in(window, async move |this, cx| {
            let found = work.await;
            this.update_in(cx, |this, window, cx| {
                if matches!(found, Err(RemotePaneError::Unreachable(_))) {
                    this.look_again(&at, &id, window, cx);
                    return;
                }
                let waited = this.panes.get_mut(&at).is_some_and(|set| set.restoring.remove(&id));
                if !waited {
                    // Closed meanwhile.
                    return;
                }
                let dir = match found {
                    Ok(shell) => shell.dir,
                    // The far side starts in the nearest folder it has.
                    Err(_) => cwd.unwrap_or(launch.dir),
                };
                let launch = PaneLaunch { kind: launch.kind, dir };
                this.start_pane(&at, &id, launch, true, None, window, cx);
                if this.pane_home_shown(&at) {
                    this.keep_shell_focus(window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ----- the machine's link --------------------------------------------------------

    /// Panes ride the link they were made on. Where the app has let that one
    /// go (Disconnect), or has another now (the machine connected afresh),
    /// let go of them too, their sessions running on: a shell tab waits for
    /// its machine again, and a project tab's panes come back when it next
    /// shows (their layout is in its `panes.json`).
    pub(crate) fn check_far_links(&mut self, window: &Window, cx: &mut Context<Self>) {
        let registry = self.registry.read(cx);
        let stale: HashSet<String> = self
            .panes
            .iter()
            .filter(|(_, set)| match &set.machine {
                PaneMachine::Local => false,
                PaneMachine::Remote(far) => {
                    !registry.remote(&far.host).is_some_and(|held| Arc::ptr_eq(&held.link, &far.link))
                }
            })
            .map(|(at, _)| at.tab.clone())
            .collect();
        self.let_go_of_panes(stale, window, cx);
    }

    fn let_go_of_panes(&mut self, tabs: HashSet<String>, window: &Window, cx: &mut Context<Self>) {
        for id in tabs {
            if !is_shell_tab(&id) {
                // The shown project's go with its views (its window leaves,
                // or its machine screen covers them).
                if self.chooser || self.shown_id() != id {
                    self.release_tab_panes(&id, cx);
                }
                continue;
            }
            let Some(saved) = self.saved_shell_tabs().into_iter().find(|(tab, _)| *tab == id).map(|(_, s)| s) else {
                continue;
            };
            if let Some(set) = self.panes.remove(&PaneHome::shell(&id)) {
                for s in set.sessions.values() {
                    s.view.update(cx, |v, cx| v.hide(cx));
                }
            }
            if let Some(tab) = self.shells.get_mut(&id) {
                tab.wait_for(Waiting::Restore(Box::new(saved)));
            }
            self.sync_shell_ends(window, cx);
            cx.notify();
        }
    }

    /// Reopen on the machine screen of a shell tab whose machine changed:
    /// its shells there wait, and the machine connects afresh.
    pub(crate) fn reopen_far_shells(&mut self, host: &str, window: &Window, cx: &mut Context<Self>) {
        let there = self
            .panes
            .iter()
            .filter(|(at, set)| {
                at.is_shell_tab() && matches!(&set.machine, PaneMachine::Remote(far) if far.host == host)
            })
            .map(|(at, _)| at.tab.clone())
            .collect();
        self.let_go_of_panes(there, window, cx);
        self.registry
            .update(cx, |r, cx| r.connect_machine(host, Box::new(|_, _| {}), cx));
    }

    /// The machine of the shown shell tab, while the tab waits for it.
    pub(crate) fn waiting_shell_host(&self) -> Option<&str> {
        let tab = self.shells.get(self.shell.as_ref().filter(|_| self.chooser)?)?;
        tab.waits_for()?;
        tab.machine().host()
    }

    // ----- ending --------------------------------------------------------------------

    /// End the sessions of panes that closed: off the UI thread for the real
    /// ones. One whose machine can't be reached runs on until the next
    /// connect, and a toast says so.
    pub(crate) fn end_sessions(&mut self, endings: Vec<Ending>, cx: &mut Context<Self>) {
        let out_of_reach = endings.iter().find_map(|e| e.out_of_reach.clone());
        let mut work = Vec::new();
        for Ending { end, background, .. } in endings {
            if background {
                work.push(cx.background_executor().spawn(async move { end() }));
            } else {
                // A test's.
                let _ = end();
            }
        }
        let told = out_of_reach.is_some();
        if let Some(host) = out_of_reach {
            self.show_toast(Some(Toast::info(far_ends::still_running(&host))), cx);
        }
        if work.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let mut left = None;
            for end in work {
                if let Err(line) = end.await {
                    left = Some(line);
                }
            }
            let Some(line) = left else {
                return;
            };
            this.update(cx, |this, cx| {
                if !told {
                    this.show_toast(Some(Toast::info(line)), cx);
                }
                this.settle_far_ends(cx);
            })
            .ok();
        })
        .detach();
    }

    /// End the far sessions of panes with no link to end them by (a tab that
    /// was waiting): written down, and ended now if their machine is up.
    fn end_unlinked(&mut self, ends: Vec<FarEnd>, cx: &mut Context<Self>) {
        let Some(host) = ends.first().map(|e| e.host.clone()) else {
            return;
        };
        self.far_ends.owe(ends);
        self.settle_far_ends(cx);
        if self.registry.read(cx).status(&host) != MachineStatus::Connected {
            self.show_toast(Some(Toast::info(far_ends::still_running(&host))), cx);
        }
    }

    /// End every session of shell tab `id`, which is closing: `tab` and
    /// `set` are what the window had of it.
    pub(crate) fn end_shell_tab(&mut self, tab: Option<ShellTab>, set: Option<PaneSet>, cx: &mut Context<Self>) {
        let mut unlinked = Vec::new();
        if let Some(set) = set {
            for s in set.sessions.values() {
                s.view.update(cx, |v, cx| {
                    v.note_deliberate_close();
                    v.hide(cx);
                });
            }
            unlinked = set.far_unfound();
            let endings = set.sessions.values().filter_map(|s| set.ending(s)).collect();
            self.end_sessions(endings, cx);
        } else if let Some(tab) = tab {
            unlinked = far_ends_of(&tab);
        }
        self.end_unlinked(unlinked, cx);
    }

    /// Ask every connected machine that has closed panes left to end them,
    /// and end those this Mac reaches by itself. No connection's change says
    /// when to try those again, so a round that leaves some comes back.
    pub(crate) fn settle_far_ends(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        for host in self.far_ends.due(now) {
            if host == far_ends::HERE {
                self.far_ends.begin(&host);
                let ends = self.far_ends.clone();
                let round = cx
                    .background_executor()
                    .spawn(async move { ends.settle(&host, &FarEnd::end_from_here, now) });
                cx.spawn(async move |this, cx| {
                    round.await;
                    cx.background_executor().timer(far_ends::RETRY).await;
                    this.update(cx, |this, cx| this.settle_far_ends(cx)).ok();
                })
                .detach();
                continue;
            }
            let Some(far) = self.far_shell_panes(&host, cx) else {
                continue;
            };
            self.far_ends.begin(&host);
            cx.background_executor()
                .spawn(async move {
                    let end = |end: &FarEnd| far.sessions.end_pane(&end.project, &end.id, end.on.as_deref());
                    far.ends.settle(&host, &end, now)
                })
                .detach();
        }
    }

    /// What ends this window's shell tabs' sessions, for when it closes
    /// while others stay open.
    pub(crate) fn shell_ends(&self) -> Vec<EndSession> {
        let mut ends: Vec<EndSession> = Vec::new();
        let mut unlinked = Vec::new();
        for (_, set) in self.panes.iter().filter(|(at, _)| at.is_shell_tab()) {
            ends.extend(set.sessions.values().filter_map(|s| set.ending(s)).map(|e| e.end));
            unlinked.extend(set.far_unfound());
        }
        unlinked.extend(self.shells.values().flat_map(far_ends_of));
        for end in unlinked {
            let list = self.far_ends.clone();
            ends.push(Arc::new(move || {
                list.owe([end.clone()]);
                Err(far_ends::still_running(&end.host))
            }));
        }
        ends
    }

    /// The app is quitting and nothing will bring the shell tabs back:
    /// their sessions end now. The far ones are written down first, and
    /// waited for only [`QUIT_WAIT`] in all: what is left ends the next time
    /// Shelbi has their machine.
    pub(crate) fn end_shell_tabs_on_quit(&mut self) {
        let mut far = Vec::new();
        let mut owed: Vec<FarEnd> = self.shells.values().flat_map(far_ends_of).collect();
        for (_, set) in self.panes.iter().filter(|(at, _)| at.is_shell_tab()) {
            match &set.machine {
                PaneMachine::Local => {
                    for s in set.sessions.values() {
                        let _ = (s.end)();
                    }
                }
                PaneMachine::Remote(there) => {
                    owed.extend(set.far_unfound());
                    for (id, s) in set.sessions.iter().filter(|(_, s)| !s.is_over()) {
                        owed.push(there.far_end(id, None));
                        far.push(s.end.clone());
                    }
                }
            }
        }
        self.far_ends.owe(owed);
        let (tx, rx) = std::sync::mpsc::channel();
        let asked = far.len();
        for end in far {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let _ = end();
                let _ = tx.send(());
            });
        }
        let deadline = Instant::now() + QUIT_WAIT;
        for _ in 0..asked {
            if rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_err() {
                break;
            }
        }
    }
}

/// The far sessions waiting tab `tab` may have running: a restored one's. A
/// new one hasn't started any.
fn far_ends_of(tab: &ShellTab) -> Vec<FarEnd> {
    match (tab.waits_for(), tab.machine().host()) {
        (Some(Waiting::Restore(saved)), Some(host)) => saved_ends(host, saved),
        _ => Vec::new(),
    }
}
