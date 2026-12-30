//! The window's half of simulator pills (`sim-pills`): what a click on one
//! and its right-click menu do. The pill is drawn with the job pills
//! (`app_job_pills.rs`); what a click means is the shared model's
//! ([`shelbi_app::panes::sim_pills`]).
//!
//! - **A click** focuses the pane showing the simulator, when the page has
//!   one. Otherwise the simulator opens in a new pane, split to the right of
//!   the pill's own pane, the way Simulators…' Open in Pane splits. With no
//!   room for the split a toast says so, and the layout and focus are as they
//!   were. A click on a failed one says why it failed.
//! - **The menu** has Open (the same as a click), Take Screenshot (saved to
//!   the Desktop, as the pane's is, without opening the simulator) and Stop.
//!   A stopped one's pill goes at once, ahead of the next read of the store.

use gpui::{Context, Point, Pixels, Window};
use shelbi_app::panes::sim_menu::SimChoice;
use shelbi_app::panes::sim_pills::{self, Click, MenuAction};
use shelbi_app::panes::PaneId;
use shelbi_app::toast::Toast;
use shelbi_app::view::RunningSim;

use super::*;
use crate::app::sim_panes_host::SimSplit;
use crate::views::sim_pill_menu::SimPillMenu;

impl ShelbiWindow {
    /// Where the pill's simulator `sim` is: this window's project, and its
    /// machine.
    pub(crate) fn sim_ref(&self, sim: &RunningSim) -> shelbi_app::sim_remote::SimRef {
        let project = self.project_handle.key().name.clone();
        shelbi_app::sim_remote::SimOn::new(project, sim.machine.clone()).sim(&sim.id)
    }

    /// A click on the pill of the simulator whose key is `key` (`s3`, or
    /// `mac2:s3`), under pane `pane` (`None`: the main pane of a page that
    /// isn't split).
    pub(crate) fn sim_pill_clicked(&mut self, key: &str, pane: Option<PaneId>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sim) = self.model.running_sims.iter().find(|s| s.key() == key).cloned() else {
            return;
        };
        let click = sim_pills::click(&sim, self.shown_panes().map(|set| &set.layout));
        match click {
            Click::Why(why) => self.show_toast(Some(Toast::error(why)), cx),
            Click::Focus(shown) => {
                let Some(set) = self.shown_panes_mut() else {
                    return;
                };
                set.close_confirm = None;
                set.layout.focus_pane(&shown);
                self.client.focus_main();
                self.focus_main_view(window, cx);
                cx.notify();
            }
            Click::Open => {
                let choice = SimChoice::Open {
                    id: sim.id.clone(),
                    device: sim.device.clone(),
                    os: sim.os.clone(),
                    machine: sim.machine.clone(),
                };
                // It has its pill: this is where it is.
                self.sim_waiting_split = Some(SimSplit { choice, pill_there: false, beside: pane });
                self.run_pane_command(shelbi_app::panes::PaneCommand::SplitRight, window, cx);
            }
        }
    }

    /// A right-click on `sim`'s pill, under `pane`, at `at`: its menu there.
    pub(crate) fn open_sim_pill_menu(&mut self, sim: RunningSim, pane: Option<PaneId>, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.sim_pill_menu = Some(SimPillMenu::new(sim, pane, at));
        cx.notify();
    }

    /// Close the pill menu, if it's open; whether it was.
    pub(crate) fn close_sim_pill_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.sim_pill_menu.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    /// A row of the pill menu, picked.
    pub(crate) fn sim_pill_menu_pick(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(SimPillMenu { sim, pane, .. }) = self.sim_pill_menu.take() else {
            return;
        };
        cx.notify();
        match action {
            MenuAction::Open => self.sim_pill_clicked(&sim.key(), pane, window, cx),
            MenuAction::Screenshot => self.sim_pill_screenshot(sim, cx),
            MenuAction::Stop => {
                // Its pill goes now; the store says the same on the next read.
                self.model.running_sims.retain(|s| s.key() != sim.key());
                let sim = self.sim_ref(&sim);
                self.stop_simulator(sim, window, cx);
            }
        }
    }

    /// Take Screenshot: a picture of `sim`'s screen, upright, saved to the
    /// Desktop off the UI thread. The toast says where, or why not.
    fn sim_pill_screenshot(&mut self, sim: RunningSim, cx: &mut Context<Self>) {
        let sims = crate::sims::sims_on(cx, self.pane_machine().as_ref());
        let at = self.sim_ref(&sim);
        let work = cx.background_executor().spawn(async move {
            let (png, turn) = sims.screenshot(&at).map_err(|why| format!("Couldn't take a screenshot of {}: {why}", sim.device))?;
            let png = crate::views::sim_view::upright_png(png.clone(), turn).map_or(png, |(png, _)| png);
            let path = crate::views::sim_view::screenshot_dir().join(crate::views::sim_view::screenshot_name(&sim.device));
            std::fs::write(&path, png).map_err(|e| format!("Couldn't save the screenshot: {e}"))?;
            Ok::<_, String>(path)
        });
        cx.spawn(async move |this, cx| {
            let saved = work.await;
            let _ = this.update(cx, |this, cx| {
                let toast = match saved {
                    Ok(path) => Toast::info(format!("Saved {}", path.display())),
                    Err(why) => Toast::error(why),
                };
                this.show_toast(Some(toast), cx);
            });
        })
        .detach();
    }
}
