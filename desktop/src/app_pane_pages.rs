//! A project tab's split panes, page by page (`splits-per-page`,
//! `Plans/split-panes.md` 2.1): each item of the sidebar has a layout of its
//! own ([`Page`]), kept by [`PaneHome`] in [`ShelbiWindow::panes`].
//!
//! - **Which page shows** is read off the route and the client's view
//!   ([`ShelbiWindow::pane_home`]), so every way of navigating follows the
//!   rule. What a change of page does to the panes is
//!   [`ShelbiWindow::sync_page`]'s: the page left lets its sessions go
//!   (they run on), the page shown attaches again. The places that navigate
//!   call it, and so does every frame. Settings has no page, and no panes.
//! - **Focus**: a page comes back to the pane that last had the keyboard
//!   there; a row picked in the sidebar gives it to the main pane
//!   ([`ShelbiWindow::arrive`]).
//! - **A page that goes away** (its review ended, its workspace was
//!   removed) is found on a fresh sidebar ([`ShelbiWindow::sweep_gone_pages`]):
//!   its panes say what they are doing, off the UI thread, and then all go at
//!   once. A shell at its prompt ends; a pane that runs something moves to
//!   the Orchestrator, its session untouched. The rules are
//!   [`shelbi_app::panes::pages`]'.

use std::collections::HashMap;

use gpui::{Context, Window};
use shelbi_app::panes::launch::program_label;
use shelbi_app::panes::pages::{self, Leaving};
use shelbi_app::panes::store::{self as layouts, Client};
use shelbi_app::panes::{Layout, PaneContent, PaneId, PaneLaunch};
use shelbi_app::session::PaneActivity;
use shelbi_app::toast::Toast;

use super::*;
use crate::panes::set::PaneSession;
use crate::panes::{self, PaneHome, PaneSet, QUICK_START};

impl ShelbiWindow {
    /// Where the panes that show belong: the shown project tab's page, or
    /// the shown shell tab. `None` on the New tab and the chooser, and over
    /// Settings, which has no splits.
    pub(crate) fn pane_home(&self) -> Option<PaneHome> {
        if self.settings_alone() {
            return None;
        }
        if self.chooser {
            return self.shell.as_deref().map(PaneHome::shell);
        }
        let page = match &self.route {
            Route::View => Page::of(self.client.view()),
            Route::Review | Route::Result => Page::Review(self.issue_shown.clone()?),
            Route::Settings(_) => return None,
        };
        Some(PaneHome::page(&self.shown_id(), page))
    }

    /// Bring the panes in line with the page that shows, when it changed:
    /// the page left is hidden ([`Self::hide_page`]), the one shown attaches
    /// again. Whether it changed.
    pub(crate) fn sync_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // A project switch attaches the panes once its first frame is drawn.
        if self.switch_hold.is_some() && !self.chooser {
            return false;
        }
        let at = self.pane_home();
        if at == self.panes_at {
            return false;
        }
        self.hide_page(cx);
        self.panes_at = at;
        let shown = self.shown_panes_mut().filter(|set| !set.visible).map(|set| {
            set.visible = true;
            set.sessions.values().filter(|s| s.ended.is_none()).map(|s| s.view.clone()).collect::<Vec<_>>()
        });
        for view in shown.into_iter().flatten() {
            view.update(cx, |v, cx| v.show(cx));
        }
        // The page that was left may be one that is gone.
        cx.defer_in(window, |this, window, cx| this.sweep_gone_pages(window, cx));
        cx.notify();
        true
    }

    /// The page whose panes are attached is leaving: they detach, their
    /// sessions running on, and attach again when it next shows. Its layout
    /// is written now (a tab that moves to another window reads it there).
    /// Its load menu goes with it, the pane it was for still choosing.
    pub(crate) fn hide_page(&mut self, cx: &mut Context<Self>) {
        let Some(at) = self.panes_at.take() else {
            return;
        };
        // A shell tab's panes stay attached (their exit closes the tab
        // wherever the window is).
        let Some(set) = self.panes.get_mut(&at).filter(|set| !set.is_shell_tab()) else {
            return;
        };
        set.write();
        set.visible = false;
        set.drag = None;
        set.splitting = false;
        set.split_waiting = None;
        set.close_confirm = None;
        let menu = set.menu_for.take().is_some();
        let views: Vec<_> = set.sessions.values().map(|s| s.view.clone()).collect();
        for view in views {
            view.update(cx, |v, cx| v.hide(cx));
        }
        if menu && matches!(&self.overlay, Some(ActiveOverlay::Palette { palette, .. }) if palette.menu_open()) {
            self.overlay = None;
            self.overlay_opened = None;
            self.client.close_overlay();
        }
    }

    /// The main area now shows what was asked for. A page arrived at keeps
    /// the focus it had. The main pane takes it for a row picked in the
    /// sidebar, and for the page that already showed.
    pub(crate) fn arrive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let arrived = self.sync_page(window, cx);
        let picked = self.picked.take();
        let page = self.pane_home().and_then(|at| at.page);
        if !arrived || (picked.is_some() && picked == page) {
            self.focus_main_pane();
        }
    }

    // ----- pages that are gone -----------------------------------------------------

    /// Whether `at` is a page of the shown project that its sidebar, read in
    /// full, no longer has.
    fn page_is_gone(&self, at: &PaneHome) -> bool {
        !self.chooser
            && self.sidebar_read
            && self.switch_hold.is_none()
            && at.page.as_ref().is_some_and(|page| page.is_gone(&self.model))
            && at.tab == self.shown_id()
    }

    /// See to the panes of the shown project's pages that are gone: once
    /// their sessions are found, each page's are asked what they do, off the
    /// UI thread, and [`Self::settle_page`] does the rest. A workspace that
    /// is gone while it shows its split gives way to the Orchestrator (a
    /// review leaves by itself).
    pub(crate) fn sweep_gone_pages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gone: Vec<PaneHome> = self
            .panes
            .iter()
            .filter(|(at, set)| set.is_split() && set.restoring.is_empty() && !set.asking && self.page_is_gone(at))
            .map(|(at, _)| at.clone())
            .collect();
        for at in gone {
            if self.pane_home().as_ref() == Some(&at) {
                if !matches!(at.page, Some(Page::Workspace(_))) {
                    continue;
                }
                self.workspace_return = None;
                self.perform(HostCall::ShowView(View::Session("orch".into())), window, cx);
            }
            let Some(set) = self.panes.get_mut(&at) else {
                continue;
            };
            set.asking = true;
            let ask: Vec<(PaneId, Option<String>)> = set
                .layout
                .panes()
                .filter(|(id, content)| pages::needs_asking(content, set.sessions.get(*id).is_some_and(PaneSession::is_over)))
                .map(|(id, content)| (id.clone(), content.machine().map(str::to_string)))
                .collect();
            let (env, project, machine) = (panes::env(cx), set.project.clone(), set.machine.clone());
            let work = cx.background_executor().spawn(async move {
                ask.into_iter()
                    .map(|(id, on)| {
                        let doing = machine.activity(&*env, &project, &id, on.as_deref());
                        (id, doing)
                    })
                    .collect::<HashMap<_, _>>()
            });
            cx.spawn_in(window, async move |this, cx| {
                let doing = work.await;
                this.update_in(cx, |this, window, cx| this.settle_page(&at, doing, window, cx)).ok();
            })
            .detach();
        }
    }

    /// The panes of page `at`, which is gone, said what they are `doing`:
    /// what is over goes, a shell at its prompt ends, and the rest move to
    /// the Orchestrator (or the next page with room). The layouts are
    /// written together, so no pane is ever saved on neither page.
    fn settle_page(&mut self, at: &PaneHome, doing: HashMap<PaneId, PaneActivity>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.panes.get_mut(at) else {
            return;
        };
        set.asking = false;
        // Back meanwhile (its issue is in review again), or shown.
        if !self.page_is_gone(at) || self.pane_home().as_ref() == Some(at) {
            return;
        }
        let Some(mut set) = self.panes.remove(at) else {
            return;
        };
        let now = cx.background_executor().now();
        let mut endings = Vec::new();
        let mut moved: Vec<(String, Page)> = Vec::new();
        let panes: Vec<(PaneId, PaneContent)> = set.layout.panes().map(|(id, c)| (id.clone(), c.clone())).collect();
        for (id, content) in panes {
            let session = set.sessions.remove(&id);
            // One that was just started can't be found by its name yet:
            // that isn't over.
            let starting = session
                .as_ref()
                .is_some_and(|s| s.spawn && s.ended.is_none() && now.saturating_duration_since(s.started) < QUICK_START);
            let doing = match doing.get(&id).copied().unwrap_or(PaneActivity::Unknown) {
                PaneActivity::Ended if starting => PaneActivity::Unknown,
                doing => doing,
            };
            match pages::leaving(&content, session.as_ref().is_some_and(PaneSession::is_over), doing) {
                Leaving::Drop => {
                    if let Some(s) = &session {
                        s.view.update(cx, |v, cx| v.hide(cx));
                    }
                }
                Leaving::Close => {
                    if let Some(s) = &session {
                        s.view.update(cx, |v, cx| {
                            v.note_deliberate_close();
                            v.hide(cx);
                        });
                        endings.extend(set.ending(s));
                    }
                }
                Leaving::Move => {
                    let tab = &at.tab;
                    let count = |page: &Page| self.panes.get(&PaneHome::page(tab, page.clone())).map_or(1, |s| s.layout.len());
                    let (Some(to), PaneContent::Session(launch)) = (pages::new_home(&count), &content) else {
                        // No room on any page: it stays, and is looked at
                        // again on a later sidebar.
                        if let Some(s) = session {
                            set.sessions.insert(id, s);
                        }
                        continue;
                    };
                    moved.push((program_label(&launch.kind), to.clone()));
                    self.take_in(&PaneHome::page(tab, to), &set, id.clone(), launch.clone(), session, window, cx);
                }
            }
            // Its main pane goes with the page.
            let _ = set.layout.close(&id);
        }
        let mut homes = vec![at.clone()];
        for (_, page) in &moved {
            homes.push(PaneHome::page(&at.tab, page.clone()));
        }
        self.panes.insert(at.clone(), set);
        self.write_together(&homes);
        if self.panes.get(at).is_some_and(|set| !set.is_split()) {
            self.panes.remove(at);
        }
        self.end_sessions(endings, cx);
        if let Some(note) = at.page.as_ref().and_then(|page| pages::moved_note(page, &moved)) {
            self.show_toast(Some(Toast::info(note)), cx);
        }
        cx.notify();
    }

    /// Put pane `id`, running `launch` on the gone page `from`, on page `to`
    /// of the same tab. Its session never notices; the focus there stays.
    #[allow(clippy::too_many_arguments)]
    fn take_in(
        &mut self,
        to: &PaneHome,
        from: &PaneSet,
        id: PaneId,
        launch: PaneLaunch,
        session: Option<PaneSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown = self.pane_home().as_ref() == Some(to);
        if !self.panes.contains_key(to) {
            let mut set = PaneSet::with_layout(&from.project, from.machine.clone(), Layout::project());
            set.page = to.page.clone();
            set.keep_in(from.path.clone());
            set.facts = from.facts.clone();
            set.visible = shown;
            self.panes.insert(to.clone(), set);
        }
        let Some(set) = self.panes.get_mut(to) else {
            return;
        };
        let taken = set.layout.adopt(&id, PaneContent::Session(launch));
        debug_assert!(taken, "the page has room, and pane ids are never reused");
        let Some(mut session) = session else {
            // Never looked for: it is now.
            self.look_for_pane(to, &id, window, cx);
            return;
        };
        let name = set.session_name(&id);
        if session.ended.is_none() {
            set.shown.show(&name, &id);
        }
        let attach = set.visible && session.ended.is_none();
        let view = session.view.clone();
        session._events = self.watch_pane(to, &id, &view, window, cx);
        if let Some(set) = self.panes.get_mut(to) {
            set.sessions.insert(id, session);
        }
        if attach {
            view.update(cx, |v, cx| v.show(cx));
        }
    }

    /// Write the layouts of `homes`, pages of one tab, in one go.
    fn write_together(&mut self, homes: &[PaneHome]) {
        let mut path = None;
        let mut changed: Vec<(Page, Layout)> = Vec::new();
        for at in homes {
            let Some(set) = self.panes.get_mut(at) else {
                continue;
            };
            path = path.or_else(|| set.path.clone());
            if let (Some(page), Some(_)) = (set.page.clone(), set.take_unsaved()) {
                changed.push((page, set.layout.clone()));
            }
        }
        let Some(path) = path.filter(|_| !changed.is_empty()) else {
            return;
        };
        let pages: Vec<(&Page, &Layout)> = changed.iter().map(|(page, layout)| (page, layout)).collect();
        if let Err(error) = layouts::save(&path, Client::Desktop, &pages) {
            tracing::warn!(%error, "couldn't save the panes' layouts");
        }
    }

    /// The ids of the panes on the other pages of `at`'s tab: a new pane
    /// takes none of them.
    pub(crate) fn pane_ids_beside(&self, at: &PaneHome) -> Vec<PaneId> {
        self.panes
            .iter()
            .filter(|(other, _)| other.tab == at.tab && *other != at)
            .flat_map(|(_, set)| set.layout.panes().map(|(id, _)| id.clone()))
            .collect()
    }
}
