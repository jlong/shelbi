//! What quitting keeps for the next launch, and what that launch opens
//! again (`restart-reopens-tabs`).
//!
//! - **Launching**: a window that comes back has all its project tabs, but
//!   after Quit Shelbi no project is open, and the tabs follow the open set.
//!   So the window holds them ([`ShelbiWindow::held_tabs`]) from the start,
//!   and brings each project up again once bootstrap has reached the daemon
//!   ([`ShelbiWindow::restore_projects`]): all at once, each on a thread of
//!   its own, so one that hangs or fails holds up no other. A project that
//!   fails keeps its tab, which says why and offers Try Again.
//! - **Quitting**: Quit Shelbi closes every project, and ends every shell,
//!   before the app itself goes. What the next launch brings back is settled
//!   before that starts ([`settle_session`]): from then on neither the tabs
//!   nor what is saved follows what closes. Relaunching the app settles it
//!   too, so the new app reads it whole.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;

/// Windows that close within this long of the app's last one closed with it:
/// a desktop logging out (Omarchy's Log Out, Restart and Shut Down) closes an
/// app's windows one after another instead of quitting it.
const CLOSED_TOGETHER: Duration = Duration::from_secs(1);

/// A test's stand-in for bringing a project up: its name, and how it went
/// ([`ShelbiWindow::project_opened`]).
#[cfg(test)]
pub(crate) type BringUpStub = Arc<dyn Fn(&str) -> Result<bool, String> + Send + Sync>;

/// The newest generation of the window slots on disk, across the threads that
/// write them.
pub(super) type SavedGeneration = Arc<Mutex<u64>>;

/// The slots as they are now, for [`SlotsWrite::write`] on any thread.
pub(super) struct SlotsWrite {
    session: WindowSession,
    generation: u64,
    saved: SavedGeneration,
}

impl SlotsWrite {
    /// The write of the slots as they are now; `None` when this launch
    /// doesn't save them.
    pub(super) fn of(cx: &App) -> Option<SlotsWrite> {
        if !saves_session(cx) {
            return None;
        }
        let shell = cx.global::<Shell>();
        Some(SlotsWrite {
            session: shell.session.clone(),
            generation: shell.session_generation,
            saved: shell.session_saved.clone(),
        })
    }

    /// Write them, unless newer ones (or these) are already on disk.
    /// Blocking.
    pub(super) fn write(self) {
        let mut saved = self.saved.lock().unwrap_or_else(|p| p.into_inner());
        if self.generation <= *saved {
            return;
        }
        match self.session.save() {
            Ok(()) => *saved = self.generation,
            Err(e) => tracing::warn!(error = %e, "could not save the window slots"),
        }
    }
}

/// Write the window slots before returning: the app is on its way out.
fn save_session_now(cx: &mut App) {
    if cx.has_global::<Shell>() {
        cx.global_mut::<Shell>().session_generation += 1;
    }
    if let Some(write) = SlotsWrite::of(cx) {
        write.write();
    }
}

/// The app is about to go, and maybe every project with it: save each window
/// as it is now, and keep it so ([`settled`]) until the app quits or
/// [`unsettle_session`]. Not from inside a window's update (it reads them all).
pub(crate) fn settle_session(cx: &mut App) {
    if !cx.has_global::<Shell>() || settled(cx) {
        return;
    }
    if restores_session(cx) {
        for handle in shelbi_windows(cx) {
            let _ = handle.update(cx, |w, _, cx| {
                w.note_pane_cwds_now(cx);
                w.flush_pane_saves(cx);
                w.record_slot(cx);
            });
        }
    }
    save_session_now(cx);
    cx.global_mut::<Shell>().settled = true;
}

/// The quit didn't happen: the windows follow what is open again.
pub(crate) fn unsettle_session(cx: &mut App) {
    if cx.has_global::<Shell>() {
        cx.global_mut::<Shell>().settled = false;
    }
    sync_every_windows_tabs(cx);
}

/// Whether what the next launch brings back is settled ([`settle_session`]).
pub(crate) fn settled(cx: &App) -> bool {
    cx.try_global::<Shell>().is_some_and(|s| s.settled)
}

/// Window slot `slot` closed with others still open: it doesn't come back,
/// unless the rest follow within [`CLOSED_TOGETHER`] ([`last_window_closed`]).
pub(super) fn window_closed_before_others(slot: usize, cx: &mut App) {
    let now = cx.background_executor().now();
    let shell = cx.global_mut::<Shell>();
    shell.session.close(slot);
    shell.just_closed.retain(|(s, at)| *s != slot && now.saturating_duration_since(*at) <= CLOSED_TOGETHER);
    shell.just_closed.push((slot, now));
}

/// The last window closed, which quits the app: its slot stays open, and so
/// do the ones that closed with it.
pub(super) fn last_window_closed(cx: &mut App) {
    let now = cx.background_executor().now();
    let shell = cx.global_mut::<Shell>();
    let mut reopened = false;
    for (slot, at) in std::mem::take(&mut shell.just_closed) {
        if now.saturating_duration_since(at) <= CLOSED_TOGETHER {
            if let Some(slot) = shell.session.slots.get_mut(slot) {
                slot.open = true;
                reopened = true;
            }
        }
    }
    if reopened {
        // Now: the app won't wait for a save on another thread.
        save_session_now(cx);
    }
}

impl ShelbiWindow {
    /// This window came back at launch: hold its project tabs on this Mac
    /// (the ones waiting while it is on another machine too), and bring their
    /// projects up once Shelbi is ready. One on another machine opens over
    /// its host, as any does.
    pub(crate) fn restore_projects(&mut self, cx: &mut Context<Self>) {
        let sets = std::iter::once(&self.tabs).chain(self.away.values().map(|set| &set.tabs));
        let local: Vec<String> = sets.filter(|tabs| tabs.machine().is_local()).flat_map(|tabs| tabs.projects()).collect();
        self.held_tabs.extend(local.iter().cloned());
        self.unopened = local;
        self.open_unopened(cx);
    }

    /// Bring up the projects a launch restored and nothing has opened yet.
    /// Before Shelbi is ready they wait for it ([`Self::on_ready`]).
    pub(super) fn open_unopened(&mut self, cx: &mut Context<Self>) {
        if self.ready().is_none() || !self.brings_up() {
            return;
        }
        for id in std::mem::take(&mut self.unopened) {
            self.bring_up(&tab_key(&id).name, cx);
        }
    }

    /// Whether this window opens projects by itself: not one that reaches
    /// nothing (a test's, unless it says how it goes).
    fn brings_up(&self) -> bool {
        #[cfg(test)]
        if self.bring_up_stub.is_some() {
            return true;
        }
        !self.offline()
    }

    /// Bring `project`'s orchestrator up (and record the project open) off
    /// the UI thread, through the CLI bootstrap found, shown or not. Its tab
    /// stays while it comes up, however long that takes (a repo on a network
    /// drive), and if it fails. One already on its way is left to it.
    pub(super) fn bring_up(&mut self, project: &str, cx: &mut Context<Self>) {
        let Some(ready) = self.ready() else {
            return;
        };
        let (cli, env) = (ready.cli.path.clone(), ready.env.clone());
        let id = tab_id(&ProjectKey::local(project));
        self.held_tabs.insert(id.clone());
        self.unopened.retain(|p| *p != id);
        self.open_failures.remove(&id);
        if self.opening.contains_key(&id) {
            return;
        }
        self.openings += 1;
        let opening = self.openings;
        self.opening.insert(id.clone(), opening);
        let needs_onboarding = self.needs_onboarding;
        let name = project.to_string();
        #[cfg(test)]
        let stub = self.bring_up_stub.clone();
        // A project whose orchestrator was never set up shows the onboarding
        // and starts nothing (`orch-onboarding`); its Launch Orchestrator
        // comes back here. It is open all the same: the window has it, so
        // the daemon stays up under it and its tab survives a switch away.
        let work = move || {
            #[cfg(test)]
            if let Some(stub) = stub {
                return stub(&name);
            }
            if needs_onboarding(&name) {
                shelbi_app::onboarding::hold_open(&name);
                return Ok(false);
            }
            projects::open_project(&name, &cli, &env).map(|()| true)
        };
        let result = on_its_own_thread(work, cx);
        let project = project.to_string();
        cx.spawn(async move |this, cx| {
            let result = result.await;
            this.update(cx, |this, cx| {
                // Its tab closed (or left for another window) meanwhile, or
                // closed and opened again: not this one's news.
                if this.opening.get(&id) != Some(&opening) {
                    return;
                }
                this.opening.remove(&id);
                this.project_opened(&project, result, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Why the shown project didn't open, if it didn't.
    pub(super) fn open_failure(&self) -> Option<&str> {
        if self.chooser {
            return None;
        }
        self.open_failures.get(&self.shown_id()).map(String::as_str)
    }

    /// Let go of what is kept about bringing up projects that have no tab
    /// here any more, in any of the window's sets.
    pub(super) fn forget_closed_projects(&mut self) {
        let (tabs, away) = (&self.tabs, &self.away);
        let has = |id: &String| tabs.contains(id) || away.values().any(|set| set.tabs.contains(id));
        self.held_tabs.retain(|id| has(id));
        self.unopened.retain(|id| has(id));
        self.opening.retain(|id, _| has(id));
        self.open_failures.retain(|id, _| has(id));
    }
}

/// Run `work`, a project's bring-up, on a thread of its own: it can take
/// minutes (a repo on a network drive), and as many run at once as a launch
/// has projects, which would leave the background threads none to work with.
/// (A test's runs on its executor, in order.)
fn on_its_own_thread(
    work: impl FnOnce() -> Result<bool, String> + Send + 'static,
    cx: &App,
) -> futures::future::BoxFuture<'static, Result<bool, String>> {
    use futures::FutureExt;
    if cfg!(test) {
        return cx.background_executor().spawn(async move { work() }).boxed();
    }
    let (tx, rx) = futures::channel::oneshot::channel();
    let spawned = std::thread::Builder::new().name("shelbi-desktop-open".into()).spawn(move || {
        let _ = tx.send(work());
    });
    async move {
        spawned.map_err(|e| format!("couldn't start a thread to open it: {e}"))?;
        rx.await.unwrap_or_else(|_| Err("opening it stopped unexpectedly".into()))
    }
    .boxed()
}
