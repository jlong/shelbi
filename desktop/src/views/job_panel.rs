//! One job's panel, the same wherever it opens: over the list on the Jobs
//! screen ([`super::jobs`], a click on a row), and over a pane from its pill
//! (`app_job_pills.rs`). Drawn exactly like the issue pane (the shared
//! [`super::floating_pane`]): floating over the right of what it opened on,
//! [`EDGE`](super::floating_pane::EDGE) in from the top, right and bottom, at
//! the window's task pane width (its left edge resizes it, and the board's
//! pane follows), sliding in and back out.
//!
//! ```text
//! ┌ what it opened over ───────────────────────────────────────┐
//! │                                     ┌──────────────────────┐ │
//! │ (at its full size under the panel,  │ j7 · bundle desktop ✕│ │
//! │  visible in its margins)            │ Status    ● Running  │ │
//! │                                     │ Duration  4m / 12m ▬ │ │
//! │                                     │ Command   zsh -c …   │ │
//! │                                     │ ┌ terminal ────────┐ │ │
//! │                                     │ │ …                │ │ │
//! │                                     │ └──────────────────┘ │ │
//! │                                     │         [Cancel job] │ │
//! │                                     └──────────────────────┘ │
//! └────────────────────────────────────────────────────────────┘
//! ```
//!
//! The Header reads `id · label`, then ✕. Under it, the job's Status (its
//! glyph and tone), Duration (with the estimate bar while it runs against
//! one), when it started and who started it, and its Command as property
//! rows, then a running command's live terminal (watched, never typed into)
//! or a finished one's saved output in a framed well, and Cancel while it
//! runs. Escape or ✕ closes it. It stays when its job finishes, saying how.
//!
//! The awareness store and the history have no change notification, so the
//! panel re-reads them every [`REFRESH_INTERVAL`] while it is active, off the
//! UI thread through the window's [`ProjectSource`] (a remote window's jobs
//! are its host's, and so are their terminals). Each read also repaints,
//! which is what ticks a running duration over. The Jobs screen draws its
//! list from the same reads; over a pane, there is no `JobPanel`, and so no
//! read, until a pill is clicked.

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, relative, AnyElement, App, ClickEvent, Context, Empty, Entity, EventEmitter, FocusHandle,
    KeyDownEvent, MouseDownEvent, Subscription, Task, Window,
};
use shelbi_app::jobs::{one_line, JobRow, JobsModel, JobsRead, SheetLoad, CANCEL_LABEL, GONE_TEXT, REFRESH_INTERVAL};
use shelbi_app::source::{ProjectHandle, ProjectSource};
use shelbi_state::awareness::JobKind;

use super::estimate_bar;
use super::floating_pane::{
    self, header_button, property_row, value_text, PaneFrame, PaneHost, PaneIds, PaneMotion, SlideOut, INSET,
};
use super::list_screen;
use super::session_view::MAIN_AREA_SURFACE;
use crate::assets::icons;
use crate::elements::terminal::metrics::PRIMARY_FAMILY;
use crate::elements::terminal::{session as term_session, PaneEvent, TerminalPane};
use crate::theme::style::{self, Type, Typography};
use crate::theme::Theme;

/// How often the panel drains its refresher.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Its ids: tests and the visual check find it by them.
const IDS: PaneIds = PaneIds {
    pane: "job-sheet",
    closing: "job-sheet-closing",
    resize: "job-sheet-resize",
    inert: "job-sheet-inert",
    slide_in: "job-sheet-in",
    slide_out: "job-sheet-out",
};

/// The terminal well's corners.
const WELL_RADIUS: f32 = 8.0;
/// The terminal well's room around the grid.
const WELL_PAD: f32 = 8.0;
/// The Duration row's estimate bar.
const BAR_W: f32 = 96.0;
const BAR_THICK: f32 = 4.0;

/// What the host of a [`JobPanel`] acts on.
#[derive(Debug, Clone, PartialEq)]
pub enum JobPanelEvent {
    /// A drag of its left edge ended on this width, for the window to save.
    PaneWidth(f32),
    /// The user pressed somewhere in it.
    Pressed,
    /// It was closed, and slides out: the keyboard is its host's again.
    Closed,
    /// Closed, it has slid out: nothing of it shows.
    Gone,
}

pub struct JobPanel {
    project: String,
    source: Arc<dyn ProjectSource>,
    model: Rc<JobsModel>,
    /// How many reads have landed.
    reads: u64,
    /// The open job.
    sheet: Option<JobSheet>,
    /// A closed one sliding back out.
    closing: SlideOut<JobSheet>,
    /// Its width (the window's task pane width) and a drag of its edge.
    pane_frame: PaneFrame,
    focus: FocusHandle,
    needs_focus: bool,
    refresher: shelbi_app::Refresher<JobsRead>,
    last_refresh: Instant,
    /// Whether it asks for reads.
    active: bool,
    _poll: Task<()>,
}

/// The job the panel shows.
struct JobSheet {
    id: String,
    /// What it is called until a read has its row.
    label: String,
    /// Its row as last read, for when it leaves the model (pruned, or the
    /// store can't be read). `None` until a read has it.
    row: Option<JobRow>,
    /// The reads that had landed when it opened, or when it last needed its
    /// terminal again.
    opened_at: u64,
    body: SheetBody,
    /// Its terminal went away while it ran, or never came: load it again
    /// once a read lands.
    reload: bool,
    /// A cancel was asked for and the row still says running.
    canceling: bool,
    /// Why the cancel failed, when it did.
    cancel_error: Option<String>,
    load: Option<Task<()>>,
}

enum SheetBody {
    Loading,
    /// The live terminal, or the saved output replayed.
    Terminal {
        pane: Entity<TerminalPane>,
        _events: Subscription,
    },
    Message(String),
}

impl EventEmitter<JobPanelEvent> for JobPanel {}

impl PaneHost for JobPanel {
    fn pane_frame(&mut self) -> &mut PaneFrame {
        &mut self.pane_frame
    }

    fn pane_resized(&mut self, width: f32, cx: &mut Context<Self>) {
        cx.emit(JobPanelEvent::PaneWidth(width));
    }
}

impl Drop for JobPanel {
    fn drop(&mut self) {
        // Not waiting on a read in flight (a far one can be slow).
        self.refresher.stop_without_waiting();
    }
}

impl JobPanel {
    /// The panel for `handle`'s jobs, closed. It reads them from now on.
    pub fn new(handle: &ProjectHandle, cx: &mut Context<Self>) -> Self {
        let source = handle.source.clone();
        let reader = source.clone();
        let refresher = shelbi_app::spawn_worker(move |_| reader.jobs());
        refresher.request();
        let poll = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(POLL_INTERVAL).await;
            if this.update(cx, |panel, cx| panel.poll(cx)).is_err() {
                break;
            }
        });
        JobPanel {
            project: handle.name().to_string(),
            source,
            model: Rc::default(),
            reads: 0,
            sheet: None,
            closing: SlideOut::default(),
            pane_frame: PaneFrame::default(),
            focus: cx.focus_handle(),
            needs_focus: false,
            refresher,
            last_refresh: Instant::now(),
            active: true,
            _poll: poll,
        }
    }

    /// Stop its reads for good, without waiting on one in flight.
    pub fn stop_workers(&mut self) {
        self.refresher.stop_without_waiting();
    }

    /// Whether it asks for reads. Told to again, it reads at once.
    pub fn set_active(&mut self, active: bool) {
        if active && !self.active {
            self.refresh();
        }
        self.active = active;
    }

    #[cfg(test)]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// The jobs as last read.
    pub fn model(&self) -> &JobsModel {
        &self.model
    }

    /// [`Self::model`], to keep while something else borrows the app.
    pub fn shared_model(&self) -> Rc<JobsModel> {
        self.model.clone()
    }

    /// The job it is open on.
    pub fn open_job(&self) -> Option<&str> {
        self.sheet.as_ref().map(|s| s.id.as_str())
    }

    pub fn is_open(&self) -> bool {
        self.sheet.is_some()
    }

    /// Whether it is open and the keyboard is in it.
    pub fn has_keys(&self, window: &Window, cx: &App) -> bool {
        self.is_open() && (self.needs_focus || self.focus.contains_focused(window, cx))
    }

    /// Take the keyboard at the next frame. Whether it is open to.
    pub fn request_focus(&mut self, cx: &mut Context<Self>) -> bool {
        self.needs_focus = self.is_open();
        cx.notify();
        self.needs_focus
    }

    /// Whether `handle` is in it.
    pub fn holds(&self, handle: &FocusHandle, window: &Window) -> bool {
        self.is_open() && self.focus.contains(handle, window)
    }

    /// The window's saved task pane width, which it shares.
    pub fn set_pane_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if self.pane_frame.set_saved(width) {
            cx.notify();
        }
    }

    /// Its chosen width.
    #[cfg(test)]
    pub fn pane_width(&self) -> f32 {
        self.pane_frame.wanted()
    }

    /// Whether, closed, it is still sliding out.
    #[cfg(test)]
    pub fn is_closing(&self) -> bool {
        self.closing.get().is_some()
    }

    /// Whether it has the job's terminal (loaded, not a message).
    #[cfg(feature = "visual-check")]
    pub fn has_terminal(&self) -> bool {
        self.sheet.as_ref().is_some_and(|s| matches!(s.body, SheetBody::Terminal { .. }))
    }

    /// The open job and what its terminal shows (`None` while it loads or
    /// shows a message), for tests.
    #[cfg(test)]
    pub fn text(&self, cx: &App) -> Option<(String, Option<String>)> {
        let sheet = self.sheet.as_ref()?;
        let text = match &sheet.body {
            SheetBody::Terminal { pane, .. } => Some(pane.read(cx).terminal_text()),
            _ => None,
        };
        Some((sheet.id.clone(), text))
    }

    /// The line in place of its terminal, for tests.
    #[cfg(test)]
    pub fn message(&self) -> Option<String> {
        match &self.sheet.as_ref()?.body {
            SheetBody::Message(why) => Some(why.clone()),
            _ => None,
        }
    }

    /// The open job's row, current from the model.
    #[cfg(test)]
    pub fn row(&self) -> Option<&JobRow> {
        self.sheet.as_ref()?.row.as_ref()
    }

    /// The Header's title.
    #[cfg(test)]
    pub fn title(&self) -> Option<String> {
        self.sheet.as_ref().map(JobSheet::title)
    }

    /// Ask for a read now.
    pub fn refresh(&mut self) {
        self.refresher.request();
        self.last_refresh = Instant::now();
    }

    /// Fold in a read that landed, and ask for the next one when it is due.
    pub fn poll(&mut self, cx: &mut Context<Self>) {
        if let Some(read) = self.refresher.latest() {
            self.model = Rc::new(JobsModel::from_read(read));
            self.reads += 1;
            // Also when nothing changed: the ages tick over.
            cx.notify();
        }
        if self.active && self.last_refresh.elapsed() >= REFRESH_INTERVAL {
            self.refresh();
        }
    }

    /// Open on `row`'s job, in place of another's. Its own again stays as it
    /// is. The keyboard stays where it is.
    pub fn open_row(&mut self, row: JobRow, cx: &mut Context<Self>) {
        let label = row.description.clone();
        self.open(row.id.clone(), label, Some(row), cx);
    }

    /// Open on job `id`, called `label`, before a read has it, and take the
    /// keyboard: what is known shows at once, and the rest once it is read.
    pub fn show(&mut self, id: &str, label: &str, cx: &mut Context<Self>) {
        self.needs_focus = true;
        self.set_active(true);
        self.open(id.to_string(), label.to_string(), None, cx);
        cx.notify();
    }

    fn open(&mut self, id: String, label: String, row: Option<JobRow>, cx: &mut Context<Self>) {
        if self.open_job() == Some(id.as_str()) {
            return;
        }
        if row.is_none() {
            // The last read may be older than the job.
            self.refresh();
        }
        // One opened while another slides out shows at once.
        self.closing.clear();
        self.sheet = Some(JobSheet {
            id,
            label,
            row,
            opened_at: self.reads,
            body: SheetBody::Loading,
            reload: true,
            canceling: false,
            cancel_error: None,
            load: None,
        });
        cx.notify();
    }

    /// Close it (✕, Escape, its job's pill): it slides back out, inert.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        let Some(sheet) = self.sheet.take() else {
            return;
        };
        self.needs_focus = false;
        // A drag of its edge goes with it.
        self.pane_frame.cancel_resize();
        cx.emit(JobPanelEvent::Closed);
        self.closing.start(sheet, |this: &mut Self| &mut this.closing, |_, cx| cx.emit(JobPanelEvent::Gone), cx);
        // Under Reduce Motion it is gone already.
        if self.closing.get().is_none() {
            cx.emit(JobPanelEvent::Gone);
        }
        cx.notify();
    }

    /// Close it at once, without sliding it out: nothing would see it go.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.needs_focus = false;
        self.pane_frame.cancel_resize();
        self.closing.clear();
        if self.sheet.take().is_some() {
            cx.notify();
        }
    }

    /// Bring the open job in line with the last read: its row, what it shows
    /// when it can't be read, and its terminal once there is a row to load it
    /// by.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reads = self.reads;
        let Some(sheet) = self.sheet.as_mut() else {
            return;
        };
        if let Some(row) = self.model.rows().iter().find(|r| r.id == sheet.id) {
            sheet.row = Some(row.clone());
        }
        let Some(row) = sheet.row.clone() else {
            // The read in flight when it opened may be from before the job.
            let missing = reads >= sheet.opened_at + 2;
            let why = match &*self.model {
                JobsModel::Unavailable | JobsModel::Failed(_) => self.model.message(),
                JobsModel::Rows(_) | JobsModel::Empty if missing => Some(GONE_TEXT.to_string()),
                _ => None,
            };
            sheet.body = why.map_or(SheetBody::Loading, SheetBody::Message);
            return;
        };
        // One that just opened loads now; one that lost its terminal, after
        // the next read that worked (until then its last output stays).
        let due = matches!(sheet.body, SheetBody::Loading)
            || (reads > sheet.opened_at && matches!(*self.model, JobsModel::Rows(_)));
        if !sheet.reload || sheet.load.is_some() || !due {
            return;
        }
        sheet.reload = false;
        sheet.opened_at = reads;
        let (source, id) = (self.source.clone(), row.id.clone());
        let background = cx.background_executor().clone();
        sheet.load = Some(cx.spawn_in(window, async move |this, cx| {
            let (load, row) = background.spawn(async move { (source.open_job(&row), row) }).await;
            let _ = this.update_in(cx, |panel, window, cx| panel.loaded(&id, &row, load, window, cx));
        }));
    }

    /// What job `id` shows, as `row` had it when it was asked for.
    fn loaded(&mut self, id: &str, row: &JobRow, load: SheetLoad, window: &mut Window, cx: &mut Context<Self>) {
        let reads = self.reads;
        let Some(sheet) = self.sheet.as_mut().filter(|s| s.id == id) else {
            return;
        };
        // A terminal it replaces may have the keyboard.
        if let SheetBody::Terminal { pane: old, .. } = &sheet.body {
            self.needs_focus |= gpui::Focusable::focus_handle(old.read(cx), cx).contains_focused(window, cx);
        }
        let name = shelbi_state::awareness::job_session_name(&self.project, id);
        let shows = match load {
            SheetLoad::Live(c) => {
                let size = shelbi_term::Size::new(c.size.cols, c.size.rows);
                term_session::wire(c.conn, c.events, size, name)
                    .map(|connected| cx.new(|cx| TerminalPane::watching(connected, window, cx)))
            }
            SheetLoad::Saved(bytes) => Ok(cx.new(|cx| TerminalPane::replay(name, bytes, window, cx))),
            SheetLoad::Message(why) => Err(why),
        };
        sheet.body = match shows {
            Ok(pane) => {
                pane.update(cx, |p, _| p.set_surface(MAIN_AREA_SURFACE));
                let ended = cx.subscribe(&pane, |panel: &mut Self, pane, ev: &PaneEvent, _| {
                    // The connection went, not the program: a link that
                    // dropped. (An exit is the job's own end, and stays.)
                    let of_it = |s: &&mut JobSheet| matches!(&s.body, SheetBody::Terminal { pane: p, .. } if *p == pane);
                    if let (PaneEvent::Closed, Some(sheet)) = (ev, panel.sheet.as_mut().filter(of_it)) {
                        sheet.reload = true;
                        sheet.opened_at = panel.reads;
                    }
                });
                SheetBody::Terminal { pane, _events: ended }
            }
            Err(why) => {
                // Only a command has a terminal to come back for.
                sheet.reload = row.is_running() && row.kind == JobKind::Command;
                sheet.opened_at = reads;
                SheetBody::Message(why)
            }
        };
        sheet.load = None;
        cx.notify();
    }

    /// `shelbi job cancel` for the open job, off the UI thread: its row
    /// moves under Finished on the next read.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        let Some(sheet) = self.sheet.as_mut().filter(|s| !s.canceling && s.row.as_ref().is_some_and(JobRow::can_cancel))
        else {
            return;
        };
        sheet.canceling = true;
        sheet.cancel_error = None;
        let (source, id) = (self.source.clone(), sheet.id.clone());
        let background = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let (done, id) = background.spawn(async move { (source.cancel_job(&id), id) }).await;
            let _ = this.update(cx, |panel, cx| {
                if let (Err(e), Some(sheet)) = (done, panel.sheet.as_mut().filter(|s| s.id == id)) {
                    sheet.canceling = false;
                    sheet.cancel_error = Some(e);
                }
                // Read now, so the row moves without waiting out the cadence.
                panel.refresh();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The floating pane, while a job is open or sliding out: its Header
    /// (`id · label`, ✕), the job's properties, the terminal, and Cancel
    /// while the job runs.
    fn render_pane(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (sheet, motion) = match (&self.sheet, self.closing.get()) {
            (Some(sheet), _) => (sheet, PaneMotion::In),
            (None, Some(sheet)) => (sheet, PaneMotion::Out),
            (None, None) => return None,
        };
        // It floats over what it opened on, so it is solid, on the main
        // area's surface, as the issue pane is.
        let theme = &theme.solid();
        let now = super::activity::now();
        let close = header_button("job-sheet-close", icons::X_MARK, false, theme)
            .tooltip(style::tooltip("Close (Esc)"))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx)));
        let header = floating_pane::header("job-sheet-title", sheet.title(), vec![close.into_any_element()], theme);
        let terminal = match &sheet.body {
            SheetBody::Loading => message_body("Loading…", theme),
            SheetBody::Message(m) => message_body(m, theme),
            SheetBody::Terminal { pane, .. } => div()
                .debug_selector(|| "job-sheet-terminal".into())
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .child(pane.clone())
                .into_any_element(),
        };
        // The terminal in its well: the panel's own canvas, framed.
        let well = div()
            .debug_selector(|| "job-sheet-well".into())
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .mx(px(INSET))
            .when(sheet.row.is_none(), |d| d.mt(px(INSET)))
            .overflow_hidden()
            .rounded(px(WELL_RADIUS))
            .border_1()
            .border_color(theme.divider)
            .bg(theme.canvas)
            // The grid clear of the frame.
            .p(px(WELL_PAD))
            .child(terminal);
        let row = sheet.row.as_ref();
        let footer = row.filter(|r| r.can_cancel()).map(|_| {
            list_screen::action(
                "job",
                CANCEL_LABEL,
                sheet.canceling,
                sheet.cancel_error.clone(),
                cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx)),
                theme,
            )
        });
        let body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .pb(px(INSET))
            .children(row.map(|row| sheet_properties(row, sheet.canceling, now, theme)))
            .child(well)
            .children(footer)
            .into_any_element();
        let keys = |pane: gpui::Stateful<gpui::Div>, cx: &mut Context<Self>| {
            pane.track_focus(&self.focus)
                .key_context("JobPanel")
                // Ahead of the terminal, which would otherwise take the key.
                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                    if ev.keystroke.key == "escape" && this.is_open() {
                        this.close(cx);
                        cx.stop_propagation();
                    }
                }))
                .capture_any_mouse_down(cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(JobPanelEvent::Pressed)))
        };
        Some(floating_pane::render(&self.pane_frame, IDS, motion, header, body, keys, theme, cx))
    }
}

impl JobSheet {
    fn title(&self) -> String {
        let label = self.row.as_ref().map_or(&self.label, |r| &r.description);
        format!("{} · {}", self.id, one_line(label))
    }
}

impl Render for JobPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow(window, cx);
        if std::mem::take(&mut self.needs_focus) && self.is_open() {
            window.focus(&self.focus, cx);
        }
        self.render_pane(&Theme::of(cx), cx).unwrap_or_else(|| Empty.into_any_element())
    }
}

/// The sheet's properties, at the content's inset: Status (its glyph, in
/// its tone), Duration (against the estimate, with its bar while the job
/// runs against one) and Command (cut to one line, whole in a tooltip).
fn sheet_properties(row: &JobRow, canceling: bool, now: chrono::DateTime<chrono::Utc>, theme: &Theme) -> AnyElement {
    let status = if canceling && row.is_running() {
        "● Canceling…".to_string()
    } else {
        row.status_glyph_label(now)
    };
    let duration_color = row.duration_tone(now).map_or(theme.foreground, |t| theme.tone(t));
    let bar = row.bar(now).map(|bar| {
        let fill = estimate_bar::fill_color(&bar, theme);
        div()
            .debug_selector(|| "job-sheet-bar".into())
            .flex_none()
            .w(px(BAR_W))
            .h(px(BAR_THICK))
            .rounded_full()
            .bg(theme.search)
            .child(div().h_full().w(relative(bar.fraction())).rounded_full().bg(fill))
    });
    let command = row.command.clone();
    div()
        .debug_selector(|| "job-sheet-properties".into())
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(6.0))
        .w_full()
        .min_w_0()
        .p(px(INSET))
        .child(property_row(
            theme,
            "Status",
            value_text(theme)
                .debug_selector(|| "job-sheet-status".into())
                .when(row.failed() || row.overdue(now), |d| d.type_style(Type::SmallMedium))
                .text_color(theme.tone(row.status_tone_at(now)))
                .child(status),
        ))
        .child(property_row(
            theme,
            "Duration",
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .min_w_0()
                .child(
                    value_text(theme)
                        .debug_selector(|| "job-sheet-duration".into())
                        .text_color(duration_color)
                        .child(row.duration(now)),
                )
                .children(bar),
        ))
        .child(property_row(
            theme,
            "Started",
            value_text(theme).debug_selector(|| "job-sheet-started".into()).child(row.started(now)),
        ))
        .child(property_row(
            theme,
            "Started by",
            value_text(theme).debug_selector(|| "job-sheet-started-by".into()).child(row.started_by_detail()),
        ))
        .child(property_row(
            theme,
            "Command",
            value_text(theme)
                .id("job-sheet-command")
                .debug_selector(|| "job-sheet-command".into())
                .font_family(PRIMARY_FAMILY)
                .text_size(px(12.0))
                .line_height(px(18.0))
                .tooltip(style::tooltip(command))
                .child(one_line(&row.command)),
        ))
        .into_any_element()
}

/// A line in place of the sheet's terminal.
fn message_body(text: &str, theme: &Theme) -> AnyElement {
    div()
        .debug_selector(|| "job-sheet-message".into())
        .flex_1()
        .p(px(4.0))
        .type_style(Type::Small)
        .text_color(theme.muted)
        .child(text.to_string())
        .into_any_element()
}

