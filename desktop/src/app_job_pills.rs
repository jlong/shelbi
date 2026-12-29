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
//! Which jobs are the pane's is [`Page::jobs`]'s to say, by the sidebar of
//! the project that shows: the orchestrator's on the Orchestrator, a
//! workspace's on the workspace and on the review of the slot it is. They
//! belong to the page's main pane, so a split beside it leaves them there.
//! A click opens the job on the Jobs screen.
//!
//! The row takes its height from what is over it, and is there only while a
//! job runs. It is one line however many jobs there are and however narrow
//! the pane: a long label is cut, and what doesn't fit scrolls sideways.

use gpui::{div, px, AnyElement, ClickEvent, Context, Div, Role, SharedString, Window};
use shelbi_app::view::RunningJob;

use super::*;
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

impl ShelbiWindow {
    /// `body`, the main pane's view, over the pills of the jobs running for
    /// it. `body` as it is with none.
    pub(super) fn over_job_pills(&self, body: AnyElement, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.pane_home().and_then(|at| at.page) else {
            return body;
        };
        let jobs = page.jobs(&self.model);
        if jobs.is_empty() {
            return body;
        }
        let pills: Vec<_> = jobs.into_iter().map(|job| pill(job, theme, cx)).collect();
        let row = div()
            // Each page's row keeps its own scroll.
            .id(SharedString::from(format!("job-pills-{}", page.key())))
            .debug_selector(|| "job-pills".into())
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
        div()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_h_0()
            .min_w_0()
            .child(div().flex().flex_1().min_h_0().min_w_0().child(body))
            .child(row)
            .into_any_element()
    }

    /// Open job `id` on the Jobs screen, as its row there does.
    pub(super) fn open_job(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        // A split Jobs page gives the keyboard to the pane the job opens in.
        self.picked = Some(Page::Jobs);
        self.run(CommandKind::ShowView(View::Jobs), window, cx);
        if !matches!(self.client.view(), View::Jobs) {
            return;
        }
        if let Some(screen) = &self.jobs_reminders {
            screen.update(cx, |v, cx| v.open_job(id, cx));
        }
    }
}

/// One job's pill: a dot in the color of a running job, and its label.
fn pill(job: &RunningJob, theme: &Theme, cx: &mut Context<ShelbiWindow>) -> impl IntoElement {
    let id = SharedString::from(format!("job-pill-{}", job.id));
    let selector = id.clone();
    let open = job.id.clone();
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
        .on_click(cx.listener(move |w, _: &ClickEvent, window, cx| w.open_job(&open, window, cx)));
    motion::fill_layer(el, id, px(PILL_H / 2.0), [theme.background, theme.background_hover, theme.background_active])
        .child(dot)
        .child(div().min_w_0().truncate().child(job.label.clone()))
}
