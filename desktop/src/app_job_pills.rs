//! The running jobs of the pane that shows, as pills along its bottom
//! (`pane-job-pills`):
//!
//! ```text
//! ╭─ Orchestrator ────────────────────────────────╮
//! │                                               │
//! │  the session, or the page                     │
//! │                                               │
//! │  ( ● Desktop build )  ( ● Watch CI )          │
//! ╰───────────────────────────────────────────────╯
//! ```
//!
//! Which jobs are the pane's is shelbi-app's to say, by the sidebar of the
//! project that shows: a page's main pane has its own ([`Page::jobs`]: the
//! orchestrator's, or a worker's while its workspace or review slot is on the
//! task it started them for), and a session split beside it has those started
//! in it ([`pane_jobs`]). A job that is nobody's here is on the Jobs screen
//! alone. A click opens the job's panel over the pane (`app_job_panel.rs`).
//!
//! The row takes its height from what is over it, and is there only while a
//! job runs. It is one line however many jobs there are and however narrow
//! the pane: a long label is cut, and what doesn't fit scrolls sideways.
//!
//! The simulators of the pane come after its jobs (`sim-pills`), by the same
//! rules ([`Page::sims`], [`pane_sims`]): a phone and the device's name,
//! pulsing while it starts, red once it failed. What a click and the
//! right-click menu do is `app_sim_pills.rs`'s. A remote window's jobs and
//! simulators are its host's, which its sidebar carries.

use gpui::{div, px, AnyElement, ClickEvent, Context, Div, Role, SharedString, Stateful};
use gpui::{MouseButton, MouseDownEvent};
use shelbi_app::panes::pages::{pane_jobs, pane_sims};
use shelbi_app::panes::PaneId;
use shelbi_app::view::{RunningJob, RunningSim, SidebarModel};
use shelbi_state::simulators::SimState;

use super::*;
use crate::assets::heroicon;
use crate::elements::looping::looping;
use crate::theme::motion;
use crate::theme::style::{self, ButtonSize, Type, Typography};

/// A pill's height, an X-Small button's.
const PILL_H: f32 = ButtonSize::XSmall.height();
/// The longest a pill gets before its label is cut: in the narrowest main
/// pane one is whole, and the next one shows there is more.
const PILL_MAX_W: f32 = 220.0;
const PILL_PAD: f32 = 10.0;
const DOT: f32 = 6.0;
/// The row's room under it, and at its sides (a header's name starts there).
const FOOT: f32 = 12.0;
const SIDE: f32 = 16.0;
/// What the row takes from the pane over it.
pub(super) const ROW_H: f32 = PILL_H + FOOT;
/// A simulator pill's phone.
const PHONE: f32 = 12.0;
/// How often a starting simulator's phone breathes draws (the project dot's).
const PULSE_FPS: f32 = 15.0;

impl ShelbiWindow {
    /// `body`, the main pane's view, over the pills of the jobs running for
    /// it, and under the panel of the job that is open. `body` as it is with
    /// neither.
    pub(super) fn over_job_pills(&self, body: AnyElement, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.pane_home().and_then(|at| at.page) else {
            return body;
        };
        let main = self.shown_panes().and_then(|set| set.layout.main_pane().cloned());
        let sims = page.sims(&self.model, main.as_ref());
        let row = row(&page.key(), "job-pills", page.jobs(&self.model), sims, main, theme, cx);
        let panel = self.job_panel_over(None);
        if row.is_none() && panel.is_none() {
            return body;
        }
        over(body, panel, row).into_any_element()
    }

    /// Whether `pane` of the page that shows (`None`: its main pane) has a row
    /// of pills.
    pub(super) fn has_pills(&self, pane: Option<&PaneId>) -> bool {
        if let Some(id) = pane {
            return !pane_jobs(&self.model, id).is_empty() || !pane_sims(&self.model, id).is_empty();
        }
        let Some(page) = self.pane_home().and_then(|at| at.page) else {
            return false;
        };
        let main = self.shown_panes().and_then(|set| set.layout.main_pane());
        !page.jobs(&self.model).is_empty() || !page.sims(&self.model, main).is_empty()
    }

    /// The focused split pane (offscreen pictures).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_focused_pane(&self) -> Option<PaneId> {
        self.shown_panes().map(|set| set.layout.focused().clone())
    }

    /// Job `id` runs, started in the focused split pane (offscreen pictures).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_pane_job(&mut self, id: &str, label: &str, cx: &mut Context<Self>) {
        let Some(pane) = self.shown_panes().map(|set| set.layout.focused().to_string()) else {
            return;
        };
        let started_in = Some(shelbi_state::awareness::JobPlace::Pane(pane));
        self.model.running_jobs.push(RunningJob { id: id.into(), label: label.into(), started_by: None, started_in });
        cx.notify();
    }

    /// Simulator `id`, a running `device`, started in the focused split pane
    /// (offscreen pictures).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_pane_sim(&mut self, id: &str, device: &str, cx: &mut Context<Self>) {
        let Some(pane) = self.shown_panes().map(|set| set.layout.focused().to_string()) else {
            return;
        };
        self.model.running_sims.push(RunningSim {
            id: id.into(),
            device: device.into(),
            os: "iOS 26.3".into(),
            state: SimState::Running,
            started_by: None,
            started_in: Some(shelbi_state::awareness::JobPlace::Pane(pane)),
            machine: None,
        });
        cx.notify();
    }
}

/// The pills of the jobs and simulators started in split pane `id` (or, for
/// a simulator, opened from it), to go under what it shows. `None` with
/// none.
pub(crate) fn split_pane_row(
    model: &SidebarModel,
    id: &PaneId,
    theme: &Theme,
    cx: &mut Context<ShelbiWindow>,
) -> Option<Stateful<Div>> {
    row(id.as_str(), &format!("job-pills-{id}"), pane_jobs(model, id), pane_sims(model, id), Some(id.clone()), theme, cx)
}

/// `body` over `row`, with `panel` over the body and clear of the row.
fn over(body: AnyElement, panel: Option<AnyElement>, row: Option<Stateful<Div>>) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .size_full()
        .min_h_0()
        .min_w_0()
        .child(div().relative().flex().flex_1().min_h_0().min_w_0().overflow_hidden().child(body).children(panel))
        .children(row)
}

/// The row of `jobs`' pills then `sims`', or none without any. `key` is whose
/// it is: each pane's row keeps its own scroll. `pane` is the pane it is
/// under, which a job's panel opens over and a simulator beside (`None`: the
/// main pane of a page that isn't split).
fn row(
    key: &str,
    selector: &str,
    jobs: Vec<&RunningJob>,
    sims: Vec<&RunningSim>,
    pane: Option<PaneId>,
    theme: &Theme,
    cx: &mut Context<ShelbiWindow>,
) -> Option<Stateful<Div>> {
    if jobs.is_empty() && sims.is_empty() {
        return None;
    }
    let selector = selector.to_string();
    let mut pills: Vec<AnyElement> = jobs.into_iter().map(|job| pill(job, pane.clone(), theme, cx).into_any_element()).collect();
    pills.extend(sims.into_iter().map(|sim| sim_pill(sim, pane.clone(), theme, cx)));
    let row = div()
        .id(SharedString::from(format!("job-pills-{key}")))
        .debug_selector(move || selector)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(8.0))
        .w_full()
        .min_w_0()
        .px(px(SIDE))
        .pb(px(FOOT))
        .overflow_x_scroll()
        .bg(theme.nested(theme.canvas))
        .children(pills);
    Some(row)
}

/// One job's pill: a dot in the color of a running job, and its label. A
/// click opens the job's panel over `pane`, or closes it.
fn pill(job: &RunningJob, pane: Option<PaneId>, theme: &Theme, cx: &mut Context<ShelbiWindow>) -> impl IntoElement {
    let id = SharedString::from(format!("job-pill-{}", job.id));
    let selector = id.clone();
    let (open, label) = (job.id.clone(), job.label.clone());
    let dot: Div = div().flex_none().size(px(DOT)).rounded_full().bg(theme.progress);
    let el = div()
        .id(id.clone())
        .debug_selector(move || selector.to_string())
        .role(Role::Button)
        .aria_label(SharedString::from(format!("Open running job {}", job.label)))
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .h(px(PILL_H))
        .max_w(px(PILL_MAX_W))
        .px(px(PILL_PAD))
        .rounded_full()
        .type_style(Type::XSmallMedium)
        .text_color(theme.text_loud)
        .cursor_pointer()
        .tooltip(style::tooltip(format!("{} · {}", job.id, job.label)))
        .on_click(cx.listener(move |w, _: &ClickEvent, window, cx| w.job_pill_clicked(&open, &label, pane.clone(), window, cx)));
    motion::fill_layer(el, id, px(PILL_H / 2.0), [theme.background, theme.background_hover, theme.background_active])
        .child(dot)
        .child(div().min_w_0().truncate().child(job.label.clone()))
}

/// One simulator's pill: a phone and the device's name. The phone breathes
/// while it starts (held at its peak under Reduce Motion), and the pill is red
/// once it failed. A click opens it beside `pane`, focuses its pane, or says
/// why it failed; a right-click opens its menu at the pointer.
fn sim_pill(sim: &RunningSim, pane: Option<PaneId>, theme: &Theme, cx: &mut Context<ShelbiWindow>) -> AnyElement {
    let id = SharedString::from(format!("sim-pill-{}", sim.key()));
    let selector = id.clone();
    let failed = sim.failed().is_some();
    let ink = if failed { theme.error } else { theme.text_loud };
    let phone = heroicon(crate::assets::icons::DEVICE_PHONE_MOBILE).size(px(PHONE)).text_color(ink);
    let phone = if sim.state == SimState::Starting {
        let theme = *theme;
        looping(phone, SharedString::from(format!("sim-pill-pulse-{}", sim.key())), "sim-pill-pulse", shelbi_app::theme::PROJECT_PULSE_PERIOD, PULSE_FPS, move |d, t| {
            d.text_color(theme.text_loud.opacity(shelbi_app::theme::project_pulse_alpha(t + 0.5).max(0.25)))
        })
        .into_any_element()
    } else {
        phone.into_any_element()
    };
    let state = match &sim.state {
        SimState::Starting => "starting".to_string(),
        SimState::Running => "running".to_string(),
        SimState::Failed { reason } => format!("failed: {reason}"),
    };
    let named = sim.machine.as_deref().map_or_else(|| sim.id.clone(), |m| format!("{} on {m}", sim.id));
    let tip = [sim.device.as_str(), sim.os.as_str(), named.as_str(), state.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    let what = if failed { "Simulator failed" } else { "Open simulator" };
    let (open, menu_sim, menu_pane) = (sim.key(), sim.clone(), pane.clone());
    let el = div()
        .id(id.clone())
        .debug_selector(move || selector.to_string())
        .role(Role::Button)
        .aria_label(SharedString::from(format!("{what} {}", sim.device)))
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .h(px(PILL_H))
        .max_w(px(PILL_MAX_W))
        .px(px(PILL_PAD))
        .rounded_full()
        .type_style(Type::XSmallMedium)
        .text_color(ink)
        .cursor_pointer()
        .tooltip(style::tooltip(tip))
        .on_click(cx.listener(move |w, _: &ClickEvent, window, cx| w.sim_pill_clicked(&open, pane.clone(), window, cx)))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |w, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                w.open_sim_pill_menu(menu_sim.clone(), menu_pane.clone(), ev.position, cx);
            }),
        );
    let fills = if failed {
        [theme.error.opacity(0.12), theme.error.opacity(0.18), theme.error.opacity(0.24)]
    } else {
        [theme.background, theme.background_hover, theme.background_active]
    };
    motion::fill_layer(el, id, px(PILL_H / 2.0), fills)
        .child(phone)
        .child(div().min_w_0().truncate().child(sim.device.clone()))
        .into_any_element()
}
