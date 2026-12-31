//! The window's half of simulator panes: Simulator › in the load menu,
//! Simulators… in the palette, Start Again, Stop and the settings, and Set Up
//! Simulators first while `simulators: limit:` is unset. The pane draws
//! itself ([`SimView`]); its set keeps it ([`PaneSet::sims`]).
//!
//! - **Opening one** that runs shows it at once. **Starting one** shows the
//!   pane starting while [`Simulators::start`] runs off the UI thread, then
//!   points the pane at the simulator it made.
//! - **Closing the pane** leaves the simulator running: the view goes, and its
//!   link with it. Stop (its header's) and Simulators…' Stop end it.
//! - **Its pill** goes on the pane it was opened from, when it has none
//!   ([`shelbi_app::panes::sim_pills::adopt`]): one started here, or one
//!   started in someone's own terminal. The pill is `app_sim_pills.rs`'s.
//! - **On another machine** (`sim-relay`): one split from a workspace there
//!   is that machine's, and a remote window's are its host's
//!   (`sim-remote-window`, [`crate::sims::sims_on`]), or the host's other
//!   machines', through the host. The machine keeps it, with its own setup
//!   and limit: setup here is only this Mac's.

use gpui::{Context, Window};
use shelbi_app::panes::sim_menu::{self, SimChoice};
use shelbi_app::panes::{PaneContent, PaneId, SimPane};
use shelbi_app::toast::Toast;
use shelbi_proto::sim::SimTextSize;
use shelbi_state::awareness::JobPlace;

use super::*;
use crate::panes::set::SimPaneView;
use crate::panes::PaneHome;
use crate::sims::StartRefused;
use crate::views::sim_view::{SimView, SimViewEvent};

/// A simulator picked before simulators were set up: where it goes, once
/// they are.
pub(crate) struct WaitingSim {
    at: PaneHome,
    /// The pane it was picked for; `None` for Simulators…' Open in Pane,
    /// which splits.
    pane: Option<PaneId>,
    choice: SimChoice,
    /// Where its pill goes ([`shelbi_app::panes::sim_pills::opened_from`]).
    from: Option<JobPlace>,
}

/// A simulator waiting for the split it opens in.
pub(crate) struct SimSplit {
    pub choice: SimChoice,
    /// Whether its pill goes on the pane split, when it has none: false for
    /// one opened from its pill, which has one.
    pub pill_there: bool,
    /// The pane to split, when it isn't the focused one: a pill's own.
    pub beside: Option<PaneId>,
}

impl ShelbiWindow {
    /// Simulator ›'s pick (the load menu's), or Simulators…' Open in Pane.
    pub(crate) fn open_simulator(&mut self, choice: SimChoice, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlay(window, cx);
        let Some(at) = self.pane_home() else {
            return;
        };
        let pane = self.panes_of(&at).and_then(|set| set.menu_for.take());
        // The load menu's pane was split from another. Open in Pane's pill
        // goes on the pane it splits, known once the page has its panes.
        let from = pane.as_ref().and_then(|pane| self.sim_opened_from(&at, Some(pane)));
        if self.sims_at(&at, cx).needs_setup(&self.sim_on(&at, choice.machine())) {
            self.sim_waiting_setup = Some(WaitingSim { at, pane, choice, from });
            self.open_sim_setup(window, cx);
            return;
        }
        self.place_simulator(&at, pane, choice, from, window, cx);
    }

    /// Where the pill of a simulator opened in pane `showing` of `at` (or in
    /// a split of its focused pane) goes: the pane it was opened from. `None`
    /// before the page has panes.
    pub(crate) fn sim_opened_from(&self, at: &PaneHome, showing: Option<&PaneId>) -> Option<JobPlace> {
        let set = self.panes.get(at)?;
        shelbi_app::panes::sim_pills::opened_from(at.page.as_ref(), &set.layout, showing)
    }

    /// The simulators of `at`'s panes: a remote tab's are its host's. A page
    /// that has no panes yet is the shown tab's.
    pub(crate) fn sims_at(&self, at: &PaneHome, cx: &App) -> std::sync::Arc<dyn crate::sims::Simulators> {
        match self.panes.get(at) {
            Some(set) => crate::sims::sims_on(cx, &set.machine),
            None => self.sims_shown(cx),
        }
    }

    /// The simulators of the tab that shows: its host's in a remote window,
    /// also while its link isn't up, when none of them can be had.
    pub(crate) fn sims_shown(&self, cx: &App) -> std::sync::Arc<dyn crate::sims::Simulators> {
        match (self.pane_machine(), self.project_handle.key().host()) {
            (Some(machine), _) => crate::sims::sims_on(cx, &machine),
            (None, Some(host)) => crate::sims::sims_awaiting(cx, host),
            (None, None) => crate::sims::sims(cx),
        }
    }

    /// Where a simulator of `at`'s project on `machine` (`None`: its hub) is.
    pub(crate) fn sim_on(&self, at: &PaneHome, machine: Option<&str>) -> shelbi_app::sim_remote::SimOn {
        let project = self.panes.get(at).map_or_else(|| self.project_handle.key().name.clone(), |set| set.project.clone());
        shelbi_app::sim_remote::SimOn::new(project, machine.map(str::to_string))
    }

    /// Every pane of tab `tab` in this window, on any of its pages.
    pub(crate) fn tab_pane_ids(&self, tab: &str) -> Vec<String> {
        let sets = self.panes.iter().filter(|(at, _)| at.tab == tab);
        sets.flat_map(|(_, set)| set.layout.panes().map(|(id, _)| id.to_string())).collect()
    }

    /// Set Up Simulators saved: the simulator picked before it opens.
    pub(crate) fn sim_setup_done(&mut self, waiting: WaitingSim, window: &mut Window, cx: &mut Context<Self>) {
        let WaitingSim { at, pane, choice, from } = waiting;
        if !self.panes.contains_key(&at) && pane.is_some() {
            return;
        }
        self.place_simulator(&at, pane, choice, from, window, cx);
    }

    /// Show `choice` in pane `pane`, or in a new one split beside the page.
    fn place_simulator(
        &mut self,
        at: &PaneHome,
        pane: Option<PaneId>,
        choice: SimChoice,
        from: Option<JobPlace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match pane {
            Some(id) => {
                self.sim_into(at, &id, choice, from, window, cx);
                self.client.focus_main();
                self.focus_main_view(window, cx);
            }
            None => {
                self.sim_waiting_split = Some(SimSplit { choice, pill_there: true, beside: None });
                self.run_pane_command(shelbi_app::panes::PaneCommand::SplitRight, window, cx);
            }
        }
    }

    /// Pane `id`, still choosing (or a simulator pane starting again), shows
    /// `choice`. `from` is where its pill goes, when it has none: one it
    /// starts always does.
    pub(crate) fn sim_into(
        &mut self,
        at: &PaneHome,
        id: &PaneId,
        choice: SimChoice,
        from: Option<JobPlace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(set) = self.panes_of(at) else {
            return;
        };
        let Some(dir) = set.layout.pane(id).and_then(PaneContent::dir).cloned() else {
            return;
        };
        match choice {
            SimChoice::Open { id: ref sim, .. } => {
                let pane = choice.pane(sim, dir);
                if set.layout.show_simulator(id, pane.clone()).is_err() {
                    return;
                }
                set.choosing.remove(id);
                let sim = self.sim_on(at, choice.machine()).sim(sim);
                self.show_sim_view(at, id, pane, None, window, cx);
                if let Some(from) = from {
                    self.sim_pill_on(at, sim, from, cx);
                }
            }
            SimChoice::Start { ref start, .. } => {
                // It has no id until it starts: the pane says it is starting.
                let pane = choice.pane("", dir);
                if set.layout.show_simulator(id, pane.clone()).is_err() {
                    return;
                }
                set.choosing.remove(id);
                let on = self.sim_on(at, choice.machine());
                self.show_sim_view(at, id, pane.clone(), Some(Starting), window, cx);
                let place = from.unwrap_or_else(|| JobPlace::Pane(id.to_string()));
                self.start_simulator(at, id, on, start.clone(), place, pane, window, cx);
            }
        }
        cx.notify();
    }

    /// Give simulator `sim`, opened from `from`, its pill there when it has
    /// none, off the UI thread. The next read of the sidebar shows it.
    fn sim_pill_on(&mut self, at: &PaneHome, sim: shelbi_app::sim_remote::SimRef, from: JobPlace, cx: &mut Context<Self>) {
        let sims = self.sims_at(at, cx);
        let known = self.tab_pane_ids(&at.tab);
        cx.background_executor()
            .spawn(async move {
                if let Err(why) = sims.pill_on(&sim, from, known) {
                    tracing::info!(simulator = %sim.key(), %why, "the simulator's pill stays where it was");
                }
            })
            .detach();
    }

    /// Pane `id`'s view, for `pane`: connecting to it, or with `starting`
    /// waiting for one to be made. An existing view is pointed at it.
    pub(crate) fn show_sim_view(
        &mut self,
        at: &PaneHome,
        id: &PaneId,
        pane: SimPane,
        starting: Option<Starting>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sims = self.sims_at(at, cx);
        let project = self.sim_on(at, None).project;
        if let Some(existing) = self.panes.get_mut(at).and_then(|s| s.sims.get_mut(id)) {
            existing.id = pane.key();
            existing.view.update(cx, |v, cx| match starting {
                Some(Starting) => v.wait_for_start(pane, cx),
                None => v.retarget(pane, cx),
            });
            return;
        }
        let sim_id = pane.key();
        let view = cx.new(|cx| match starting {
            Some(Starting) => SimView::starting(pane, project, sims, cx),
            None => SimView::new(pane, project, sims, cx),
        });
        let (at_, id_) = (at.clone(), id.clone());
        let events = cx.subscribe_in(&view, window, move |this, _, event: &SimViewEvent, window, cx| match event {
            SimViewEvent::Pressed => this.pane_clicked(&at_, &id_, window, cx),
            SimViewEvent::StartAgain => this.sim_start_again(&at_, &id_, window, cx),
            SimViewEvent::Close => this.pane_close(&at_, &id_, window, cx),
        });
        if let Some(set) = self.panes.get_mut(at) {
            set.sims.insert(id.clone(), SimPaneView { id: sim_id, view, _events: events });
        }
    }

    /// Start `device` for pane `id` off the UI thread, then point the pane at
    /// it, or say why it didn't start.
    #[allow(clippy::too_many_arguments)]
    fn start_simulator(
        &mut self,
        at: &PaneHome,
        id: &PaneId,
        on: shelbi_app::sim_remote::SimOn,
        device: String,
        place: JobPlace,
        pane: SimPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sims = self.sims_at(at, cx);
        let work = cx.background_executor().spawn(async move { sims.start(&on, &device, place) });
        let (at, id) = (at.clone(), id.clone());
        cx.spawn_in(window, async move |this, cx| {
            let started = work.await;
            this.update_in(cx, |this, window, cx| this.simulator_started(&at, &id, pane, started, window, cx)).ok();
        })
        .detach();
    }

    fn simulator_started(
        &mut self,
        at: &PaneHome,
        id: &PaneId,
        pane: SimPane,
        started: Result<shelbi_state::simulators::Simulator, StartRefused>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Closed while it started: the simulator runs on, as a closed pane's does.
        let Some(set) = self.panes.get_mut(at) else {
            return;
        };
        if !matches!(set.layout.pane(id), Some(PaneContent::Simulator(_))) {
            return;
        }
        match started {
            Ok(sim) => {
                let pane = SimPane { id: sim.id.clone(), ..pane };
                let _ = set.layout.show_simulator(id, pane.clone());
                self.show_sim_view(at, id, pane, None, window, cx);
            }
            // Only this Mac's: another machine's start says how to set it up there.
            Err(StartRefused::NeedsSetup) => {
                // Set up after all (another client cleared the limit): the
                // pane says so; Start Again carries on once it is.
                if let Some(s) = set.sims.get(id) {
                    s.view.update(cx, |v, cx| v.fail("Simulators aren't set up on this Mac yet.".into(), cx));
                }
                self.open_sim_setup(window, cx);
            }
            Err(StartRefused::Other(why)) => {
                if let Some(s) = set.sims.get(id) {
                    s.view.update(cx, |v, cx| v.fail(why, cx));
                }
            }
        }
        cx.notify();
    }

    /// Start Again on pane `id`'s card: a new simulator of the same device.
    fn sim_start_again(&mut self, at: &PaneHome, id: &PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(PaneContent::Simulator(sim)) = self.panes_of(at).and_then(|s| s.layout.pane(id).cloned()) else {
            return;
        };
        let choice = SimChoice::Start {
            start: sim.start_again(),
            device: sim.device.clone(),
            os: sim.os.clone(),
            machine: sim.machine.clone(),
        };
        let from = self.sim_opened_from(at, Some(id));
        if self.sims_at(at, cx).needs_setup(&self.sim_on(at, choice.machine())) {
            self.sim_waiting_setup = Some(WaitingSim { at: at.clone(), pane: Some(id.clone()), choice, from });
            self.open_sim_setup(window, cx);
            return;
        }
        self.sim_into(at, id, choice, from, window, cx);
    }

    /// Simulators…' Stop, and a pill's.
    pub(crate) fn stop_simulator(&mut self, sim: shelbi_app::sim_remote::SimRef, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlay(window, cx);
        let sims = self.sims_shown(cx);
        let name = sim.name();
        let work = cx.background_executor().spawn(async move { sims.stop(&sim) });
        cx.spawn_in(window, async move |this, cx| {
            let stopped = work.await;
            this.update_in(cx, |this, _, cx| {
                let toast = match stopped {
                    Ok(()) => Toast::info(format!("Stopping {name}.")),
                    Err(why) => Toast::error(format!("Couldn't stop {name}: {why}")),
                };
                this.show_toast(Some(toast), cx);
            })
            .ok();
        })
        .detach();
    }

    /// A simulator pane's Text Size…, picked.
    pub(crate) fn sim_text_size(&mut self, id: &str, size: SimTextSize, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlay(window, cx);
        let view = self.panes.values().find_map(|set| set.sim_pane(id)).map(|p| p.view.clone());
        if let Some(view) = view {
            view.update(cx, |v, cx| v.text_size(size, cx));
        }
    }

    /// Open Text Size… for the simulator pane showing `sim`.
    pub(crate) fn open_sim_text_size(&mut self, sim: &SimPane, window: &mut Window, cx: &mut Context<Self>) {
        let menu = sim_menu::text_size_menu(&sim.key(), &sim.device, sim.platform());
        let palette = shelbi_app::overlay::palette::Palette::for_menu(menu);
        self.open_overlay(ActiveOverlay::Palette { palette, scroll: gpui::ScrollHandle::new() }, window, cx);
    }

    /// Simulators…: this Mac's simulators, or in a remote window its
    /// project's, read off the UI thread, in the palette.
    pub(crate) fn list_simulators(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sims = self.sims_shown(cx);
        let host = sims.far_host();
        let project = self.project_handle.key().name.clone();
        let asked = project.clone();
        let work = cx.background_executor().spawn(async move { sims.list(&asked) });
        cx.spawn_in(window, async move |this, cx| {
            let listed = work.await;
            this.update_in(cx, |this, window, cx| match listed {
                Ok((here, far)) => {
                    let can_show = this.pane_home().is_some();
                    let menu = sim_menu::list_menu(&project, host.as_deref(), &here, &far, can_show);
                    let palette = shelbi_app::overlay::palette::Palette::for_menu(menu);
                    this.open_overlay(ActiveOverlay::Palette { palette, scroll: gpui::ScrollHandle::new() }, window, cx);
                }
                Err(why) => this.show_toast(Some(Toast::error(format!("Can't list the simulators: {why}"))), cx),
            })
            .ok();
        })
        .detach();
    }
}

/// A pane waiting for its simulator to be made.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Starting;
