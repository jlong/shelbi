//! The window's half of a job's panel over a pane (`job-pill-panel`): a click
//! on a job's pill (`app_job_pills.rs`) opens the panel the Jobs screen opens
//! for its row ([`JobPanel`]) over the pane the pill is on.
//!
//! ```text
//! ╭─ Orchestrator ─────────────────────────────────╮
//! │                         ╭ j4 · Desktop build ✕╮│
//! │  the session, at its    │ Status    ● Running ││
//! │  full size under it     │ ┌ terminal ───────┐ ││
//! │                         │ └─────────────────┘ ││
//! │                         ╰─────────────────────╯│
//! │  ( ● Desktop build )  ( ● Watch CI )           │
//! ╰────────────────────────────────────────────────╯
//! ```
//!
//! - It ends above the pills, so another job's pill can put that job in it,
//!   and the open job's pill can close it. When the last pill goes with the
//!   panel still open, it grows down into the row's room rather than jump.
//! - It has the keyboard while it is open, until the session under it is
//!   pressed. Closing it (✕, Escape, the pill) gives the keyboard to that
//!   session.
//! - The window has one at a time, and none until a pill is clicked: that is
//!   when its reads start, and they stop when it closes.
//! - Like an issue's pane over a session, it goes when its page does, or its
//!   pane, or the project, and isn't there on the way back.

use std::time::Instant;

use gpui::{div, px, AnyElement, Context, Entity, IntoElement, ParentElement, Styled, Subscription, Window};
use shelbi_app::panes::PaneId;

use super::*;
use crate::panes::PaneHome;
use crate::theme::motion::ease_out_expo;
use crate::views::column_swap::SLIDE;
use crate::views::job_panel::{JobPanel, JobPanelEvent};

/// The open panel, and what it is over.
pub(super) struct JobOver {
    panel: Entity<JobPanel>,
    /// What the main area showed.
    shown: Shown,
    at: PaneHome,
    /// The split pane it is over. `None`: the main pane.
    pane: Option<PaneId>,
    /// It had the keyboard when an overlay opened, and has it again once that
    /// closes.
    keys_after: bool,
    /// Whether there were pills under it at the last frame.
    over_pills: bool,
    /// When the last of them went, while it grows into their room.
    growing: Option<Instant>,
    /// How far it still is from the bottom of that room.
    lift: f32,
    _events: Subscription,
}

impl ShelbiWindow {
    /// The pill of job `id`, called `label`, was clicked on `pane` of the
    /// page that shows: its panel opens over that pane, shows this job in
    /// place of another, or closes when it is this job's already.
    pub(crate) fn job_pill_clicked(
        &mut self,
        id: &str,
        label: &str,
        pane: Option<PaneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.pane_home() else {
            return;
        };
        self.commit_rename(window, cx);
        let main = self.shown_panes().and_then(|set| set.layout.main_pane().cloned());
        let pane = pane.filter(|pane| Some(pane) != main.as_ref());
        self.focus_pane_under(pane.as_ref());
        if let Some(over) = self.job_over.as_ref().filter(|over| over.at == at && over.pane == pane) {
            let panel = over.panel.clone();
            panel.update(cx, |p, cx| if p.open_job() == Some(id) { p.close(cx) } else { p.show(id, label, cx) });
            cx.notify();
            return;
        }
        self.drop_job_panel(cx);
        // One floating pane at a time: an issue's over this page goes.
        if self.detail_over.take().is_some() {
            if let Some(issues) = self.issues.clone() {
                issues.update(cx, |v, cx| v.land(true, cx));
            }
        }
        let project = self.project_handle.clone();
        let width = self.window_state.task_pane_width;
        let panel = cx.new(|cx| {
            let mut panel = JobPanel::new(&project, cx);
            panel.set_pane_width(width, cx);
            panel.show(id, label, cx);
            panel
        });
        let events = cx.subscribe_in(&panel, window, |this, panel, ev: &JobPanelEvent, window, cx| {
            this.job_panel_said(panel, ev, window, cx);
        });
        self.job_over = Some(JobOver {
            panel,
            shown: self.shown(cx),
            at,
            pane,
            keys_after: false,
            over_pills: true,
            growing: None,
            lift: 0.0,
            _events: events,
        });
        cx.notify();
    }

    fn job_panel_said(&mut self, panel: &Entity<JobPanel>, ev: &JobPanelEvent, window: &mut Window, cx: &mut Context<Self>) {
        // One that was replaced has nothing more to say.
        let Some(over) = self.job_over.as_ref().filter(|over| over.panel == *panel) else {
            return;
        };
        let pane = over.pane.clone();
        match ev {
            JobPanelEvent::PaneWidth(width) => self.pane_width_chosen(*width, cx),
            JobPanelEvent::Pressed => self.focus_pane_under(pane.as_ref()),
            JobPanelEvent::Closed => {
                panel.update(cx, |p, _| p.set_active(false));
                self.focus_pane_under(pane.as_ref());
                self.focus_main_view(window, cx);
            }
            // Closed and opened again meanwhile, it stays.
            JobPanelEvent::Gone if !panel.read(cx).is_open() => self.drop_job_panel(cx),
            JobPanelEvent::Gone => {}
        }
        cx.notify();
    }

    /// Make `pane` (`None`: the main pane) the focused one, the keyboard left
    /// where it is.
    fn focus_pane_under(&mut self, pane: Option<&PaneId>) {
        match (pane, self.shown_panes_mut()) {
            (Some(pane), Some(set)) => {
                set.layout.focus_pane(pane);
            }
            _ => self.focus_main_pane(),
        }
        self.docs_column_over = None;
        self.client.focus_main();
    }

    /// Drop the panel at once, and with it its reads.
    pub(crate) fn drop_job_panel(&mut self, cx: &mut Context<Self>) {
        if let Some(over) = self.job_over.take() {
            over.panel.update(cx, |p, cx| {
                p.stop_workers();
                p.dismiss(cx);
            });
        }
    }

    /// The page the panel is over moved on, or its pane is gone: it goes too.
    pub(super) fn settle_job_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(over) = &self.job_over else {
            return;
        };
        let pane_there = |id: &PaneId| self.panes.get(&over.at).is_some_and(|set| set.layout.pane(id).is_some());
        if over.shown == self.shown(cx)
            && self.pane_home().as_ref() == Some(&over.at)
            && over.pane.as_ref().is_none_or(pane_there)
        {
            let pills = self.has_pills(over.pane.as_ref());
            self.lift_job_panel(pills, window, cx);
            return;
        }
        let had_keys = over.panel.read(cx).has_keys(window, cx);
        self.drop_job_panel(cx);
        if had_keys && self.main_may_take_keys(window, cx) {
            self.focus_main_view(window, cx);
        }
    }

    /// Where the panel's bottom is this frame, `pills` being whether there is
    /// a row of them under it.
    fn lift_job_panel(&mut self, pills: bool, window: &Window, cx: &App) {
        let now = cx.background_executor().now();
        let Some(over) = &mut self.job_over else {
            return;
        };
        if pills || cx.reduce_motion() {
            over.growing = None;
        } else if over.over_pills {
            over.growing = Some(now);
        }
        over.over_pills = pills;
        let done = over.growing.map_or(1.0, |from| now.saturating_duration_since(from).as_secs_f32() / SLIDE.as_secs_f32());
        if done < 1.0 {
            over.lift = super::job_pills::ROW_H * (1.0 - ease_out_expo(done));
            crate::frame_trace::request(window, "job-panel-grow");
        } else {
            over.growing = None;
            over.lift = 0.0;
        }
    }

    /// Whether the keyboard is in the panel.
    pub(crate) fn job_panel_has_keys(&self, window: &Window, cx: &App) -> bool {
        self.job_over.as_ref().is_some_and(|over| over.panel.read(cx).has_keys(window, cx))
    }

    /// An overlay opens, and takes the keyboard from whatever has it.
    pub(super) fn note_job_panel_keys(&mut self, window: &Window, cx: &App) {
        let has = self.job_panel_has_keys(window, cx);
        if let Some(over) = &mut self.job_over {
            over.keys_after = has;
        }
    }

    /// The overlay closed: the panel has the keyboard again if it did before.
    /// Whether it does. (Escape would otherwise close the overlay, then go to
    /// the agent under the panel.)
    pub(super) fn give_job_panel_keys(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(over) = self.job_over.as_mut() else {
            return false;
        };
        std::mem::take(&mut over.keys_after) && over.panel.update(cx, |p, cx| p.request_focus(cx))
    }

    /// Whether `handle` is in the open panel.
    pub(crate) fn job_panel_holds(&self, handle: &gpui::FocusHandle, window: &Window, cx: &App) -> bool {
        self.job_over.as_ref().is_some_and(|over| over.panel.read(cx).holds(handle, window))
    }

    /// The panel, when it is over `pane` of the page that shows (`None`: its
    /// main pane): to draw over what the pane shows.
    pub(crate) fn job_panel_over(&self, pane: Option<&PaneId>) -> Option<AnyElement> {
        let over = self.job_over.as_ref().filter(|over| over.pane.as_ref() == pane)?;
        let room = div().absolute().top_0().left_0().right_0().bottom(px(over.lift));
        Some(room.child(over.panel.clone()).into_any_element())
    }

    /// The panel's width, as every floating pane has it.
    pub(super) fn set_job_panel_width(&self, width: f32, cx: &mut Context<Self>) {
        if let Some(over) = &self.job_over {
            over.panel.update(cx, |p, cx| p.set_pane_width(width, cx));
        }
    }

    /// The open panel, for tests and the visual check.
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn offscreen_job_panel(&self) -> Option<Entity<JobPanel>> {
        self.job_over.as_ref().map(|over| over.panel.clone())
    }
}
