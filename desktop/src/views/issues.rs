//! The Issues view: the kanban board, rendered from `shelbi_app::IssuesModel`.
//!
//! The view is a thin gpui shell over [`BoardState`] (`board_state.rs`): it
//! feeds the state from two background refreshers (the open board from the
//! daemon's index, and the done/canceled history on its own refresher so it
//! fills in after the open board without blocking it), turns keystrokes into
//! chords for the state's key map, draws the model, and carries out the
//! state's [`Intent`]s. Issue mutations never run on the UI thread: each goes
//! out on its own thread through `execute_mutation_expecting`, carrying the
//! state the card was read at, and its answer comes back over a channel the
//! view polls.
//!
//! Each expanded column's cards are a virtualized list (`board_list.rs`): only
//! the cards in view are built, so a board of a thousand done issues draws
//! as fast as a small one. A background read that finds the board unchanged
//! isn't folded in (the model isn't rebuilt every refresh).
//!
//! Commands leave the view as [`IssuesEvent::Command`] so the window runs them
//! through the one exhaustive dispatch (`crate::commands`), which hands the
//! issue mutations back to [`IssuesView::run_issue_command`].
//!
//! Drag and drop: a card body is a drag source ([`CardDrag`], drawn by a
//! [`CardGhost`] under the pointer); every column is a drop target, and the
//! cards of the dragged card's own column are reorder targets. Legality comes
//! from the state ([`BoardState::drop_target`]): a refused column is dimmed
//! with its reason and never highlights under the pointer; a drop on it sends
//! nothing and puts the reason in the status line. A legal drop becomes the
//! same registry command the keys send, so it goes through the window's
//! dispatch and the daemon like any other move.
//!
//! A card opens in the floating task pane (`task_detail.rs`), over the
//! board's right side: not modal, so the board keeps its layout and stays
//! usable beside it, and a click on another card shows that one. The pane
//! can also open over another screen ([`IssuesView::open_task_over`], the
//! Review and Workspace panels' More, `dt-more-opens-detail`): the view then
//! draws only the pane and what it opens, as a layer the window puts over
//! its main area, and keeps its own keys, editor and commands. The board
//! itself isn't drawn until the window shows it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, relative, AnyElement, AnyWindowHandle, App, ClickEvent, Context, Entity, EventEmitter,
    FocusHandle, Focusable, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, ScrollHandle, SharedString,
    Stateful, Subscription, Task, Window,
};
use shelbi_app::nav::View;
use shelbi_app::board::DropTarget;
use gpui_kit::component::input::{Enter, Escape, Input, InputEvent, InputState};
use shelbi_app::board::{BoardRead, ClosedPage, MoreRequest};
use shelbi_app::board_search::SearchWorker;
use shelbi_app::tracker_connect::{import_copy, ImportWatch};
use shelbi_app::source::{ProjectHandle, ProjectLink};
use shelbi_app::state_write::{self, StateWrite};
use shelbi_app::{
    CommandKind, ExecError, ExpectedState, IssueCard, IssueColumn, TaskDetailModel,
};
use shelbi_app::view::{ReviewRow, WorkspaceRow};
use shelbi_state::keymap::{DisplayStyle, KanbanAction, Keymaps};

use super::board_list::{self, ColumnList, Item};
use super::board_scroll::{self, BoardScroll};
use super::board_state::{BoardState, Intent, Mode, MutationJob, Property, Scroll};
use shelbi_app::issue_edit::{self, Field, SaveJob, SharedEdits};
use super::doc_editor::layout::Field as DocField;
use super::doc_editor::{DocEditor, DocEvent};
use super::external_edit::{self, EditorEvent};
use super::pane_session::{MainShows, PaneSession};
use super::floating_pane::{PaneFrame, PaneHost, SlideOut};
use super::pane_width::PaneLayout;
use super::session_view::{SessionDeps, SessionView};
use super::estimate_bar;
use super::task_detail;
use crate::assets::{heroicon, icons};
use crate::elements::placed::MenuScroll;
use crate::elements::rotated_text::rotated_text;
use crate::keys::chord_from_keystroke;
use crate::panes::header::{self, MenuEntry, PaneHeader};
use crate::refresh::SessionSink;
use crate::theme::style;
use crate::theme::Theme;
use crate::theme::style::{ButtonKind, ButtonSize, Type, Typography};

/// The fallback refresh cadence (the TUI's).
const REFRESH_INTERVAL: Duration = Duration::from_millis(750);
/// The re-read cadence for a project on another machine: each read is a
/// round trip over the host's relay link.
const REMOTE_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
/// How often the view drains its channels.
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// An expanded column's width.
const COLUMN_WIDTH: f32 = 272.0;
/// How far a card's title runs past its content box into the right padding.
const TITLE_OVERHANG: f32 = 6.0;
/// How many lines a card's excerpt keeps (the Figma card's description).
const SUMMARY_LINES: usize = 4;
/// The excerpt's width: Figma's description box is 244px, 4px short of the
/// card's content.
const SUMMARY_WIDTH: f32 = 244.0;
/// A card's corner radius (the Figma card's: 12px, rounder than a button's
/// 6px).
const CARD_RADIUS: f32 = 12.0;
/// A collapsed column's width (Figma's turned column heading: 24pt).
const COLLAPSED_WIDTH: f32 = 24.0;
/// The toolbar's search field's width (Figma's Searchbox in the Header).
const SEARCH_W: f32 = 180.0;
/// The least of the search field a narrow pane leaves: its magnifying glass.
const SEARCH_MIN_W: f32 = 32.0;
/// The least of a filter chip: the start of its label and its chevron.
const CHIP_MIN_W: f32 = 44.0;
/// The key-hint footer's height, its rule included (Figma: a 1px divider
/// over a 28px row).
const FOOTER_H: f32 = 29.0;
/// How far a column's scroll clip reaches past the column on every side, so
/// the selected card's focus glow (4px outside it) isn't cut off while the
/// cards keep the column's full width.
const GLOW_ROOM: f32 = 6.0;

/// What the view asks of the window.
#[derive(Debug, Clone)]
pub enum IssuesEvent {
    /// Run this registry command through `commands::dispatch_command`.
    Command(CommandKind),
    /// The pane's session terminal took keyboard focus: the window's focus
    /// model moves to the main area.
    Focused,
    /// A drag of the task pane's left edge ended on this width: the window
    /// saves it (`WindowState::task_pane_width`).
    PaneWidth(f32),
    /// Open Settings on this page (the header's ⋮ ▸ Settings).
    OpenSettings(shelbi_app::settings::SettingsPage),
    /// Print issue `id` (More ▸ Print…, or a card menu's).
    Print(String),
}

/// The value a card drag carries.
#[derive(Debug, Clone)]
pub struct CardDrag {
    pub id: String,
}

/// The card that follows the pointer during a drag.
pub struct CardGhost {
    title: SharedString,
    id: SharedString,
}

impl Render for CardGhost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Opaque: it floats over the board with a drop shadow.
        let theme = Theme::of(cx).opaque();
        div()
            .w(px(COLUMN_WIDTH))
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded(px(CARD_RADIUS))
            .bg(theme.card)
            .shadow(style::popover_shadow(&theme))
            .opacity(0.95)
            .type_style(Type::Base)
            .child(
                div()
                    .type_style(Type::BaseMedium)
                    .text_color(theme.text_loud)
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(self.title.clone()),
            )
            .child(div().type_style(Type::XSmall).text_color(theme.muted).child(self.id.clone()))
    }
}

/// A background result.
enum Done {
    Mutation {
        id: String,
        /// The ack carries the issue's post-change state, when reported.
        result: Result<Option<ExpectedState>, ExecError>,
    },
    /// A save finished (its answer is already in the shared draft store).
    /// A test's saves are recorded, not run.
    #[cfg_attr(test, allow(dead_code))]
    Saved { id: String },
    More(MoreRequest, Result<ClosedPage, String>),
    Persisted(Result<(), String>),
}

/// A mutation's worker: send `job`, record the answer in the project's draft
/// store (so the issue's lane comes free even if the view is gone by then),
/// and tell the view.
fn run_mutation(
    link: &ProjectLink,
    project: &str,
    job: MutationJob,
    edits: &SharedEdits,
    tx: &Sender<Done>,
    deadline: Duration,
) {
    let result = match job.mutation(project) {
        Some(m) => link.mutate_within(deadline, &m, job.expected.clone()),
        None => Err(ExecError::Backend("not an issue mutation".into())),
    };
    BoardState::record_mutation(edits, &job, &result);
    let _ = tx.send(Done::Mutation { id: job.id, result });
}

/// The open task's title and body editors.
pub(crate) struct PaneEditors {
    pub id: String,
    pub title: Entity<DocEditor>,
    pub body: Entity<DocEditor>,
    _subs: Vec<Subscription>,
}

pub struct IssuesView {
    /// The filter controls, measured so their menus open under them.
    workflow_anchor: style::Anchor,
    workspace_anchor: style::Anchor,
    /// The open filter menu's scroll, following its cursor.
    dropdown_scroll: MenuScroll,
    /// The task pane's More button, measured so its menu opens under it,
    /// and the menu's scroll, following its cursor.
    pub(super) pane_menu_anchor: style::Anchor,
    pub(super) pane_menu_scroll: MenuScroll,
    /// Where the pointer was when a card's context menu opened (a
    /// zero-size box the menu opens under), and the menu's scroll.
    pub(super) card_menu_anchor: style::Anchor,
    pub(super) card_menu_scroll: MenuScroll,
    /// The open property picker's value, measured so the picker opens
    /// under it (one picker is open at a time), and the picker's scroll.
    pub(super) property_anchor: style::Anchor,
    pub(super) picker_scroll: ScrollHandle,
    pub(super) state: BoardState,
    pub(super) focus: FocusHandle,
    pub(super) needs_focus: bool,
    open_refresher: shelbi_app::Refresher<(BoardRead, u64)>,
    closed_refresher: shelbi_app::Refresher<(Result<ClosedPage, String>, u64)>,
    /// The next closed read is the Done column's Retry.
    history_retry: Arc<AtomicBool>,
    /// The fingerprints of the last reads folded in: a refresh that reads
    /// the same board again (most of them) is not folded, which would
    /// rebuild the whole model on the UI thread every 750 ms.
    open_print: Option<u64>,
    closed_print: Option<u64>,
    /// The open detail's model, by issue id and the board generation it was
    /// built at (building it merges every task on the board).
    detail_cache: Option<(String, u64, Option<TaskDetailModel>)>,
    /// The minute the estimates were last painted at
    /// ([`shelbi_app::estimate::minute_of`]): a new one repaints the board
    /// while an issue has an estimate, so its bar and elapsed time advance
    /// with nothing else changing.
    estimate_minute: i64,
    done_tx: Sender<Done>,
    done_rx: Receiver<Done>,
    editor_tx: Sender<EditorEvent>,
    editor_rx: Receiver<EditorEvent>,
    last_refresh: Instant,
    /// A tracker connection's first import, watched until a read of the new
    /// tracker lands (`tracker-connect`), then the toast saying so (its
    /// title, its line, and when it went up).
    import: Option<Entity<ImportWatch>>,
    import_toast: Option<(String, String, Instant)>,
    board_scroll: BoardScroll,
    /// Each expanded column's virtualized card list, by status id (a column
    /// keeps its scroll position across a filter change or a collapse).
    column_lists: HashMap<String, ColumnList>,
    /// The column lists a search shows, kept apart so the board's own lists
    /// (and their scroll) are where the user left them when it's cleared.
    /// Emptied when a new search starts, so its results start at the top.
    search_lists: HashMap<String, ColumnList>,
    pub(super) detail_scroll: ScrollHandle,
    /// The task pane's layout at its last paint and where its body started
    /// in [`Self::detail_scroll`] then: a change of layout keeps a reader in
    /// the body on their line (`task_detail::body_probe`).
    pub(super) body_anchor: Option<task_detail::BodyAnchor>,
    /// The open task's title and body editors. They edit the issue's draft
    /// (`issue_edit`), which saves itself.
    pub(crate) pane_editors: Option<PaneEditors>,
    /// The saves a test's view sent (a test never reaches the daemon).
    #[cfg(test)]
    sent_saves: Vec<SaveJob>,
    /// The toolbar's search field, made on first draw (an input needs the
    /// window).
    search_input: Option<Entity<InputState>>,
    /// Runs the board's GitHub searches off the UI thread, started on the
    /// first one (a local board never starts it).
    search_worker: Option<SearchWorker>,
    /// The window's project: every read goes through its source, every
    /// mutation through its link.
    project: ProjectHandle,
    display_style: DisplayStyle,
    /// Drawn over another screen: the detail alone, no board.
    floating: bool,
    /// The pane's live session, once the window hosts one
    /// ([`Self::host_sessions`]; offscreen boards have none).
    pub(super) pane_session: Option<PaneSession>,
    /// The task pane's chosen width and a drag of its edge
    /// (`dt-task-pane-resize`).
    pub(super) pane_frame: PaneFrame,
    /// A closed pane sliding back out, drawn until its [`SLIDE`](super::column_swap::SLIDE) is up.
    pane_closing: SlideOut<ClosingPane>,
    _subscriptions: Vec<Subscription>,
    _poll: Task<()>,
}

impl EventEmitter<IssuesEvent> for IssuesView {}

impl IssuesView {
    pub fn new(handle: &ProjectHandle, cx: &mut Context<Self>) -> Self {
        let project = handle.name().to_string();
        let (keymaps, diagnostics) = handle.source.project_keymap();
        for d in diagnostics {
            tracing::warn!("keys.yaml: {d:?}");
        }
        let source = handle.source.clone();
        let open_refresher = shelbi_app::spawn_worker(move |_| {
            let read = source.open_board();
            let print = fingerprint(&read);
            (read, print)
        });
        let source = handle.source.clone();
        let history_retry = Arc::new(AtomicBool::new(false));
        let retry = history_retry.clone();
        let closed_refresher = shelbi_app::spawn_worker(move |_| {
            let page = if retry.swap(false, Ordering::Relaxed) {
                source.retry_closed_page()
            } else {
                source.closed_page()
            };
            let print = fingerprint(&page);
            (page, print)
        });
        open_refresher.request();
        closed_refresher.request();
        let (done_tx, done_rx) = mpsc::channel();
        let (editor_tx, editor_rx) = mpsc::channel();
        let poll = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(POLL_INTERVAL).await;
            if this.update(cx, |view, cx| view.tick(cx)).is_err() {
                break;
            }
        });
        IssuesView {
            state: BoardState::new(project, keymaps),
            focus: cx.focus_handle(),
            needs_focus: true,
            open_refresher,
            closed_refresher,
            history_retry,
            open_print: None,
            closed_print: None,
            detail_cache: None,
            estimate_minute: shelbi_app::estimate::minute_of(chrono::Utc::now()),
            done_tx,
            done_rx,
            editor_tx,
            editor_rx,
            last_refresh: Instant::now(),
            import: None,
            import_toast: None,
            board_scroll: BoardScroll::default(),
            column_lists: HashMap::new(),
            search_lists: HashMap::new(),
            workflow_anchor: Default::default(),
            dropdown_scroll: Default::default(),
            workspace_anchor: Default::default(),
            pane_menu_anchor: Default::default(),
            pane_menu_scroll: Default::default(),
            card_menu_anchor: Default::default(),
            card_menu_scroll: Default::default(),
            property_anchor: Default::default(),
            picker_scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            body_anchor: None,
            pane_editors: None,
            #[cfg(test)]
            sent_saves: Vec::new(),
            search_input: None,
            search_worker: None,
            project: handle.clone(),
            display_style: DisplayStyle::detect(),
            floating: false,
            pane_session: None,
            pane_frame: PaneFrame::default(),
            pane_closing: SlideOut::default(),
            _subscriptions: Vec::new(),
            _poll: poll,
        }
    }

    /// Give the pane a live session for the task it shows, in `window`, on
    /// `deps` (whose relauncher [`PaneSession`] replaces: the pane never
    /// launches anything).
    pub fn host_sessions(&mut self, window: AnyWindowHandle, deps: SessionDeps, sink: Option<SessionSink>, cx: &mut Context<Self>) {
        let project = self.state.project.clone();
        self.pane_session = Some(PaneSession::new(window, &project, deps, sink, cx));
    }

    /// The sidebar's refreshed workspace and review rows: which session works
    /// the pane's task.
    pub fn set_task_rows(&mut self, workspaces: Vec<WorkspaceRow>, reviews: Vec<ReviewRow>, cx: &mut Context<Self>) {
        let changed = self.pane_session.as_mut().is_some_and(|p| p.set_rows(workspaces, reviews));
        if changed {
            self.sync_session(true, cx);
            cx.notify();
        }
    }

    /// Whether the window shows the board, or this view floating over
    /// another screen, and what that screen shows. A hidden board's pane
    /// keeps its task but detaches its session.
    pub fn set_shown(&mut self, shown: bool, main_shows: MainShows, cx: &mut Context<Self>) {
        let changed = self.pane_session.as_mut().is_some_and(|p| p.set_shown(shown, main_shows));
        if changed {
            self.sync_session(false, cx);
            cx.notify();
        }
    }

    /// The project is being quit (`on`), so the pane session's exit is not
    /// restarted, or the quit failed (`!on`).
    pub fn note_deliberate_close(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some(p) = &self.pane_session {
            p.view().update(cx, |v, _| if on { v.note_deliberate_close() } else { v.clear_deliberate_close() });
        }
    }

    /// Whether the pane's session terminal holds keyboard focus.
    pub fn session_focused(&self, window: &Window, cx: &App) -> bool {
        self.pane_session.as_ref().is_some_and(|p| p.contains_focus(window, cx))
    }

    /// The pane's session view, while it shows one.
    pub fn pane_session_view(&self) -> Option<&Entity<SessionView>> {
        self.pane_session.as_ref().filter(|p| p.attached().is_some()).map(PaneSession::view)
    }

    /// Attach the pane's session to what its task needs now.
    fn sync_session(&mut self, rows_changed: bool, cx: &mut Context<Self>) {
        // A pane closed since: it keeps its session as it slides out.
        self.note_pane_close(cx);
        if self.pane_session.is_none() {
            return;
        }
        // Only a task the board has: a deleted or missing one shows none.
        let task = self.detail_model().map(|d| d.id).or_else(|| {
            self.pane_closing
                .get()
                .filter(|c| matches!(c.snapshot, task_detail::PaneSnapshot::Task(_)))
                .map(|c| c.id.clone())
        });
        if let Some(p) = self.pane_session.as_mut() {
            p.sync(task.as_deref(), rows_changed, cx);
        }
    }

    /// Open the pane's session in its own screen (the session header's Open
    /// Workspace): the same workspace or review, through the registry. The
    /// pane closes; its attach goes with it, the agent stays as it is.
    pub(super) fn open_session_workspace(&mut self, cx: &mut Context<Self>) {
        let Some(command) = self.pane_session.as_ref().and_then(|p| p.attached()).map(|s| s.open_command()) else {
            return;
        };
        self.close_pane(cx);
        self.sync_session(false, cx);
        cx.emit(IssuesEvent::Command(command));
    }

    /// The keyboard's split resize (the handle's ↑ / ↓, the pane's ⌥↑ /
    /// ⌥↓): `grow` gives the session one step more.
    pub(super) fn step_split(&mut self, grow: bool, cx: &mut Context<Self>) -> bool {
        let Some(p) = self.pane_session.as_mut().filter(|p| p.attached().is_some()) else {
            return false;
        };
        let Some(bounds) = p.bounds else {
            return false;
        };
        p.split.step(grow, bounds.size.height.as_f32());
        cx.notify();
        true
    }

    /// The board's workflow filter (what a project switch saves).
    pub fn workflow_filter(&self) -> Option<String> {
        self.state.filters().workflow.clone()
    }

    /// Put back the workflow filter a project was left with, quietly (no
    /// status note: the user didn't just choose it).
    pub fn restore_workflow_filter(&mut self, filter: Option<String>, cx: &mut Context<Self>) {
        if self.state.filters().workflow != filter {
            self.state.set_workflow_filter(filter);
            self.state.status = None;
            cx.notify();
        }
    }

    /// The window is dropping this view (a project switch): stop its
    /// background reads without waiting on one in flight, so the UI thread
    /// never joins a slow read.
    pub fn stop_workers(&mut self) {
        self.open_refresher.stop_without_waiting();
        self.closed_refresher.stop_without_waiting();
        // Send what's typed. The answers land in the project's draft store,
        // which keeps a draft that fails for when the project is back.
        self.close_editors();
        for intent in self.state.flush_all_edits() {
            if let Intent::Save(job) = intent {
                self.spawn_save(job);
            }
        }
    }

    /// Take keyboard focus on the next frame (the window calls this when the
    /// view is shown).
    pub fn request_focus(&mut self) {
        self.needs_focus = true;
    }

    /// Whether the view's own handle has the keys, for the window's tests.
    #[cfg(test)]
    pub(crate) fn has_keys(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// What the board has read (the palette searches its issues).
    pub fn board_input(&self) -> &shelbi_app::board::BoardInput {
        self.state.input()
    }

    /// The board's state, for the window's tests.
    #[cfg(test)]
    pub fn state_for_test(&mut self) -> &mut BoardState {
        &mut self.state
    }

    /// The board's state, for the offscreen renders.
    #[cfg(feature = "visual-check")]
    pub fn state_mut(&mut self) -> &mut BoardState {
        &mut self.state
    }

    /// Whether the open detail has its issue to show (the board has loaded),
    /// for the offscreen renders.
    #[cfg(feature = "visual-check")]
    pub fn detail_loaded(&self) -> bool {
        self.state.detail_id().is_some() && !self.state.model().loading
    }

    /// Drain the board's reads now, for the offscreen renders.
    #[cfg(feature = "visual-check")]
    pub fn poll(&mut self, cx: &mut Context<Self>) {
        self.tick(cx);
    }

    /// Each column's category and card count (`--bench-board`).
    #[cfg(feature = "visual-check")]
    pub fn bench_model_columns(&self) -> Vec<(shelbi_core::StatusCategory, usize)> {
        self.state.model().columns.iter().map(|c| (c.category, c.cards.len())).collect()
    }

    /// What the board says about its load (`--bench-board`).
    #[cfg(feature = "visual-check")]
    pub fn bench_status(&self) -> String {
        let m = self.state.model();
        format!("loading={} error={:?} status={:?} banner={:?}", m.loading, m.error, self.state.status, m.banner)
    }

    /// Column `ci`'s rectangle in the window as last drawn, scrolled
    /// (`--bench-board`).
    #[cfg(feature = "visual-check")]
    pub fn bench_column_rect(&self, ci: usize) -> Option<gpui::Bounds<gpui::Pixels>> {
        let b = self.board_scroll.handle.bounds_for_item(ci)?;
        Some(gpui::Bounds::new(b.origin + self.board_scroll.handle.offset(), b.size))
    }

    /// One refresh of the board's reads (`--bench-board`): waits for both
    /// reads, then times folding them in as the poll does. `changed` folds
    /// them as reads that differ from the last ones.
    #[cfg(feature = "visual-check")]
    pub fn bench_refresh(&mut self, changed: bool, cx: &mut Context<Self>) -> Duration {
        self.refresh();
        let wait = Duration::from_secs(30);
        let open = self.open_refresher.recv_timeout(wait);
        let closed = self.closed_refresher.recv_timeout(wait);
        if changed {
            self.open_print = None;
            self.closed_print = None;
        }
        let start = Instant::now();
        if self.fold_reads(open, closed) {
            cx.notify();
        }
        start.elapsed()
    }

    /// Put the keyboard's selection on row `ri` of column `ci`
    /// (`--bench-board`).
    #[cfg(feature = "visual-check")]
    pub fn bench_select(&mut self, ci: usize, ri: usize, cx: &mut Context<Self>) {
        self.state.select(ci, ri);
        self.scroll_selection_into_view();
        cx.notify();
    }

    /// Open task `id`'s detail (from an Activity row). A task the board hasn't
    /// loaded yet fills in when its read lands.
    pub fn open_task(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.pane_editors.as_ref().is_some_and(|e| e.id != id) {
            self.close_editors();
        }
        self.state.open_detail(id);
        self.needs_focus = true;
        cx.notify();
    }

    /// Open task `id`'s detail over another screen (the Review or Workspace
    /// panel's More): the view draws the detail, and the assign picker it
    /// opens, without the board, for the window to lay over its main area
    /// until [`Self::overlay_open`] goes false.
    pub fn open_task_over(&mut self, id: &str, cx: &mut Context<Self>) {
        self.floating = true;
        self.open_task(id, cx);
    }

    /// The window's saved task pane width.
    pub fn set_pane_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if self.pane_frame.set_saved(width) {
            cx.notify();
        }
    }

    /// The task pane's chosen width.
    #[cfg(test)]
    pub fn pane_width(&self) -> f32 {
        self.pane_frame.wanted()
    }

    /// Where the task pane puts its properties, from the width it shows
    /// (live while its edge is dragged).
    pub(crate) fn pane_layout(&self) -> PaneLayout {
        PaneLayout::for_width(self.pane_frame.shown())
    }

    /// Whether the view draws over another screen.
    pub fn is_floating(&self) -> bool {
        self.floating
    }

    /// Whether the keys are in the view (its pane or an editor in it), not
    /// in the screen around it (a terminal under a floating pane).
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    /// Whether the detail, or a picker over the board, is up.
    pub fn overlay_open(&self) -> bool {
        self.state.mode != Mode::Board
    }

    /// A right-click on card `id` at `at`: its context menu opens there,
    /// with the keys (out of a pane editor that had them), the board's
    /// cursor on the card. Nothing else happens: no drag, no pane.
    fn open_card_menu(&mut self, id: &str, at: gpui::Point<gpui::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state.open_card_menu(id) {
            return;
        }
        self.card_menu_anchor.set(Some(gpui::Bounds::new(at, gpui::Size::default())));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Stop drawing over another screen. `close` closes the detail too (the
    /// screen it opened over went away); without it the detail stays open,
    /// for the board.
    pub fn land(&mut self, close: bool, cx: &mut Context<Self>) {
        // A pane just closed over the screen slides out over it.
        self.note_pane_close(cx);
        self.floating = false;
        if close {
            self.close_editors();
            self.state.close_pane();
            // The screen it was over went away: so does the pane, at once.
            self.state.take_closed();
            self.pane_closing.clear();
        }
        cx.notify();
    }

    /// Whether a pane closed over another screen is still sliding out (the
    /// window keeps this view laid over the main area until it is gone).
    pub fn closing_over(&self) -> bool {
        self.pane_closing.get().is_some_and(|c| c.over)
    }

    /// Whether a closed pane is still sliding out.
    #[cfg(test)]
    pub fn pane_closing(&self) -> bool {
        self.pane_closing.get().is_some()
    }

    /// A pane closed (by any path: [`BoardState::take_closed`]): keep it
    /// drawn as it slides back out for one [`SLIDE`](super::column_swap::SLIDE), then drop it. With
    /// Reduce Motion it goes at once, as it opens in place.
    fn note_pane_close(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.state.take_closed() else {
            return;
        };
        if cx.reduce_motion() {
            return;
        }
        let snapshot = match TaskDetailModel::build(self.state.input(), &id) {
            Some(d) => task_detail::PaneSnapshot::Task(Box::new(d)),
            None if self.state.model().loading => task_detail::PaneSnapshot::Loading,
            None => match self.state.model().error.clone() {
                Some(e) => task_detail::PaneSnapshot::Failed(e),
                None => task_detail::PaneSnapshot::Missing,
            },
        };
        let closing = ClosingPane { id, over: self.floating, snapshot };
        self.pane_closing.start(closing, |this: &mut Self| &mut this.pane_closing, |this, cx| this.sync_session(false, cx), cx);
    }

    /// Close the task pane (its Close, or Esc on it). An in-place edit with
    /// changes is saved rather than dropped; the keys go back to the board,
    /// whose selection, filters and scroll are as they were (over another
    /// screen, the window hands them back to it).
    pub(super) fn close_pane(&mut self, cx: &mut Context<Self>) {
        self.close_editors();
        self.state.close_pane();
        self.needs_focus = true;
        cx.notify();
    }

    /// Wire the task pane's pointer and keys: over another screen the pane is
    /// the view's focus target (the screen around it keeps its own clicks);
    /// on the board a press in it brings the keys back from, say, the search
    /// field or an editor, unless something inside took them (a press in an
    /// editor puts its caret there).
    pub(super) fn pane_focus(&self, pane: Stateful<gpui::Div>, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        if self.floating {
            return pane
                .track_focus(&self.focus)
                .key_context("IssuesBoard")
                .on_key_down(cx.listener(Self::on_key));
        }
        pane.on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                if !window.default_prevented() {
                    window.focus(&this.focus, cx);
                }
            }),
        )
    }

    /// The issue the task pane shows, by id, with its title as the board
    /// last read it (empty when the board doesn't have it yet): what Print
    /// names. Cheap enough for every frame.
    pub fn shown_issue(&self) -> Option<(String, String)> {
        let id = self.state.detail_id()?;
        let title = self.state.input().open.iter().find(|f| f.task.id == id).map(|f| f.task.title.clone());
        Some((id.to_string(), title.unwrap_or_default()))
    }

    /// Issue `id` as a page to print: its details as the board read them,
    /// its title and body as the task pane holds them when it shows the
    /// issue (an edit in place, unsaved, too).
    pub fn print_doc(&self, id: &str, cx: &App) -> Option<shelbi_app::print::PrintDoc> {
        let detail = TaskDetailModel::build(self.state.input(), id)?;
        let (title, body) = match self.pane_editors.as_ref().filter(|e| e.id == detail.id) {
            Some(e) => (e.title.read(cx).text().to_string(), e.body.read(cx).text().to_string()),
            None => (detail.title.clone(), detail.body.clone()),
        };
        Some(shelbi_app::print::issue_doc(&detail, &title, &body))
    }

    /// The open detail's task, title and body, as the board last read them.
    pub fn detail_text(&mut self) -> Option<(String, String, String)> {
        self.detail_model().map(|d| (d.id, d.title, d.body))
    }

    /// Whether one of the pane's editors has the keys.
    fn editor_focused(&self, cx: &App) -> bool {
        self.pane_editors
            .as_ref()
            .is_some_and(|e| e.title.read(cx).is_focused() || e.body.read(cx).is_focused())
    }

    /// Drain the refreshers and background results; re-read on the cadence.
    fn tick(&mut self, cx: &mut Context<Self>) {
        let open = self.open_refresher.latest();
        let closed = self.closed_refresher.latest();
        let mut changed = self.fold_reads(open, closed);
        changed |= self.observe_import(cx);
        if self.import_toast.as_ref().is_some_and(|(_, _, at)| at.elapsed() >= import_copy::TOAST_LIFETIME) {
            self.import_toast = None;
            changed = true;
        }
        while let Ok(done) = self.done_rx.try_recv() {
            changed = true;
            match done {
                Done::Mutation { id, result } => {
                    let intents = self.state.finish_mutation(&id, result);
                    self.apply_intents_bg(intents, cx);
                }
                Done::Saved { id } => {
                    let intents = self.state.finish_save(&id);
                    self.apply_intents_bg(intents, cx);
                }
                Done::More(request, page) => self.state.apply_more(&request, page),
                Done::Persisted(result) => {
                    // The next read is folded either way: it carries what
                    // was persisted (or puts back what wasn't).
                    self.open_print = None;
                    if let Err(e) = result {
                        self.state.status = Some(e);
                    }
                }
            }
        }
        while let Ok(ev) = self.editor_rx.try_recv() {
            changed = true;
            match ev {
                EditorEvent::Saved { id, body } => {
                    let intents = self.state.save_external_edit(&id, body);
                    self.apply_intents_bg(intents, cx);
                }
                EditorEvent::Failed { id, error } => {
                    self.state.status = Some(format!("{id}: {error}"));
                }
            }
        }
        if self.pump_search() {
            self.scroll_selection_into_view();
            changed = true;
        }
        // A drag released off the board (or cancelled) never reaches a drop
        // handler; let go of its column styling.
        if self.state.dragging().is_some() && !cx.has_active_drag() {
            self.state.end_drag();
            changed = true;
        }
        // Saves whose pause in typing is over, and text the store changed
        // under the editor.
        let saves = self.state.poll_saves(Instant::now());
        changed |= !saves.is_empty();
        self.apply_intents_bg(saves, cx);
        // The editors show the draft (or the read): catch them up when the
        // store changed it (compared at render, not queued: another window on
        // the project may have taken the store's updates).
        changed |= !self.state.take_text_updates().is_empty();
        if self.pane_editors.as_ref().is_some_and(|e| self.text_behind(e, cx)) {
            changed = true;
        }
        // Leaving the task (closing the pane, opening another card) closes
        // its editors, saving what's typed.
        if self.pane_editors.as_ref().is_some_and(|e| self.state.detail_id() != Some(e.id.as_str())) {
            self.close_editors();
            changed = true;
        }
        let minute = shelbi_app::estimate::minute_of(chrono::Utc::now());
        if minute != self.estimate_minute {
            self.estimate_minute = minute;
            changed |= self.state.has_estimates() || self.state.model().done_stale.is_some();
        }
        let interval = if self.project.key().is_local() {
            REFRESH_INTERVAL
        } else {
            REMOTE_REFRESH_INTERVAL
        };
        if self.last_refresh.elapsed() >= interval {
            self.refresh();
        }
        if changed {
            cx.notify();
        }
    }

    /// Fold in the reads that arrived; true when the board changed. A read
    /// the same as the last one folded changes nothing, unless a change is
    /// in flight: a read is what settles it.
    fn fold_reads(
        &mut self,
        open: Option<(BoardRead, u64)>,
        closed: Option<(Result<ClosedPage, String>, u64)>,
    ) -> bool {
        let pending = self.state.has_pending();
        let open = to_fold(open, &mut self.open_print, pending);
        let closed = to_fold(closed, &mut self.closed_print, pending);
        let changed = open.is_some() || closed.is_some();
        self.state.apply_reads(open, closed);
        changed
    }

    /// A card was dropped: run what the state makes of it.
    fn handle_drop(&mut self, intents: Vec<Intent>, window: &mut Window, cx: &mut Context<Self>) {
        self.needs_focus = true;
        self.apply_intents(intents, window, cx);
        cx.notify();
    }

    /// The workflows New task offers, and the project's default (the
    /// board's read).
    pub fn new_task_workflows(&self) -> (Vec<shelbi_core::Workflow>, String) {
        self.state.new_task_workflows()
    }

    /// The board rules the New task dialog offers (see
    /// [`super::board_state::BoardState::new_task_rules`]).
    pub fn new_task_rules(&self) -> Option<shelbi_core::matching::NewIssueOptions> {
        self.state.new_task_rules()
    }

    /// Watch for a tracker connection's import: the next read of the new
    /// tracker's board is it. The watch says so (the connection flow's
    /// Importing step follows it) and the board shows its toast.
    pub fn watch_import(&mut self, watch: Entity<ImportWatch>, cx: &mut Context<Self>) {
        self.import = Some(watch);
        cx.notify();
    }

    /// Fold the read into the watched import; true when it landed.
    fn observe_import(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(watch) = self.import.clone() else { return false };
        let input = self.state.input();
        let (tracker, loading, error, open) = (input.tracker, input.loading, input.error.is_some(), input.open.len());
        let landed = watch.update(cx, |w, cx| {
            let hit = w.observe(tracker, loading, error, open);
            if hit {
                cx.notify();
            }
            hit
        });
        if !landed {
            return false;
        }
        let source = watch.read(cx).source().to_string();
        self.import = None;
        self.import_toast =
            Some((import_copy::toast_title(open), import_copy::toast_detail(&source), Instant::now()));
        true
    }

    /// Fold `read` as a refresh would (tests hand in what the board reads).
    #[cfg(test)]
    pub fn fold_read_for_test(&mut self, read: BoardRead, cx: &mut Context<Self>) {
        self.state.apply_reads(Some(read), None);
        self.observe_import(cx);
        cx.notify();
    }

    /// The import toast, while it's up (its title and line).
    #[cfg(test)]
    pub fn import_toast(&self) -> Option<(&str, &str)> {
        self.import_toast.as_ref().map(|(t, d, _)| (t.as_str(), d.as_str()))
    }

    /// The import toast at the board's bottom right (08-connected-board):
    /// "✓ 64 issues imported" in green over "acme/app · Synced just now". A
    /// click dismisses it; it goes by itself after a few seconds.
    fn render_import_toast(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (title, detail, _) = self.import_toast.as_ref()?;
        Some(
            style::popover(div().id("board-import-toast"), theme)
                .debug_selector(|| "board-import-toast".into())
                .role(gpui::Role::Status)
                .absolute()
                .right(px(16.0))
                .bottom(px(FOOTER_H + 12.0))
                .w(px(360.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .px(px(16.0))
                .py(px(12.0))
                .cursor_pointer()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .type_style(Type::BaseMedium)
                        .text_color(theme.green)
                        .child(heroicon(icons::CHECK).text_color(theme.green))
                        .child(title.clone()),
                )
                .child(div().type_style(Type::Small).text_color(theme.muted).child(detail.clone()))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.import_toast = None;
                    cx.notify();
                })),
        )
    }

    /// Read the board again now (New task created an issue).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.refresh();
        cx.notify();
    }

    fn refresh(&mut self) {
        self.open_refresher.request();
        self.closed_refresher.request();
        self.last_refresh = Instant::now();
    }

    /// The Done column's Retry: read the history from the tracker again now,
    /// and fold the answer even when it's the same failure as before.
    fn retry_history(&mut self) {
        self.state.mark_history_retrying();
        self.closed_print = None;
        self.history_retry.store(true, Ordering::Relaxed);
        self.closed_refresher.request();
    }

    /// The open detail's model, rebuilt only when the detail or the board
    /// changes.
    fn detail_model(&mut self) -> Option<TaskDetailModel> {
        let Some(id) = self.state.detail_id() else {
            self.detail_cache = None;
            return None;
        };
        let generation = self.state.generation();
        match &self.detail_cache {
            Some((cached, at, model)) if cached == id && *at == generation => model.clone(),
            _ => {
                let model = TaskDetailModel::build(self.state.input(), id);
                self.detail_cache = Some((id.to_string(), generation, model.clone()));
                model
            }
        }
    }

    /// The window hands an issue mutation back here after dispatch.
    pub fn run_issue_command(
        &mut self,
        kind: &CommandKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.state.begin_mutation(kind) {
            Ok(job) => self.spawn_mutation(job),
            Err(intents) => self.apply_intents(intents, window, cx),
        }
        cx.notify();
    }

    fn spawn_mutation(&self, job: MutationJob) {
        let project = self.state.project.clone();
        let link = self.project.link.clone();
        let edits = self.state.edits();
        let tx = self.done_tx.clone();
        std::thread::spawn(move || {
            run_mutation(&link, &project, job, &edits, &tx, issue_edit::WRITE_DEADLINE);
        });
    }

    /// Send a draft's save. Its answer goes straight into the project's
    /// shared draft store (so it lands even if this view is gone by then);
    /// the view is only told to catch up.
    fn spawn_save(&mut self, job: SaveJob) {
        #[cfg(test)]
        self.sent_saves.push(job);
        #[cfg(not(test))]
        self.run_save(job);
    }

    #[cfg(not(test))]
    fn run_save(&self, job: SaveJob) {
        let project = self.state.project.clone();
        let link = self.project.link.clone();
        let edits = self.state.edits();
        let tx = self.done_tx.clone();
        std::thread::spawn(move || {
            let result = link.mutate_within(issue_edit::WRITE_DEADLINE, &job.mutation(&project), job.expected.clone());
            if let Err(e) = &result {
                tracing::warn!("saving {}/{} failed: {e}", project, job.id);
            }
            BoardState::record_save(&edits, &job, result);
            let _ = tx.send(Done::Saved { id: job.id });
        });
    }

    /// Intents that need no window (from a background result, or the tick).
    fn apply_intents_bg(&mut self, intents: Vec<Intent>, cx: &mut Context<Self>) {
        for intent in intents {
            match intent {
                Intent::Refresh => self.refresh(),
                Intent::Save(job) => self.spawn_save(job),
                // A change held for the issue's lane, now its turn.
                Intent::Command(kind) => cx.emit(IssuesEvent::Command(kind)),
                _ => {}
            }
        }
    }

    pub(super) fn apply_intents(
        &mut self,
        intents: Vec<Intent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for intent in intents {
            match intent {
                Intent::Command(kind) => cx.emit(IssuesEvent::Command(kind)),
                Intent::Refresh => self.refresh(),
                Intent::OpenUrl(url) => cx.open_url(&url),
                Intent::LoadMore => self.load_more(),
                Intent::PersistWorkspaceFilter(filter) => {
                    let filter = filter.map(|f| f.to_disk());
                    self.persist(StateWrite::SetWorkspaceFilter { filter }, "filter");
                }
                Intent::PersistColumnOverride {
                    workflow,
                    status_id,
                    value,
                } => {
                    let write = StateWrite::SetColumnOverride {
                        workflow,
                        status: status_id,
                        value: Some(state_write::column_override(value)),
                    };
                    self.persist(write, "column override");
                }
                Intent::ScrollDetail(s) => self.scroll_detail(s),
                Intent::BeginEdit(id) => self.begin_edit(&id, window, cx),
                Intent::Save(job) => self.spawn_save(job),
                Intent::OpenInEditor(id) => self.open_in_editor(&id),
                Intent::FocusSearch => {
                    let input = self.search_field(window, cx);
                    input.update(cx, |s, cx| s.focus(window, cx));
                }
                Intent::Copy(text) => cx.write_to_clipboard(gpui::ClipboardItem::new_string(text)),
                Intent::OpenSettings(page) => cx.emit(IssuesEvent::OpenSettings(page)),
                Intent::Print(id) => cx.emit(IssuesEvent::Print(id)),
                Intent::ClearSearchField => {
                    if let Some(input) = &self.search_input {
                        input.update(cx, |s, cx| s.set_value("", window, cx));
                    }
                }
            }
        }
    }

    /// Write a board setting (the workspace filter, a column override) off
    /// the UI thread, through the project's daemon: this machine's, or the
    /// far host's for a remote window. `what` names it in a failure.
    fn persist(&self, write: StateWrite, what: &'static str) {
        let link = self.project.link.clone();
        let tx = self.done_tx.clone();
        std::thread::spawn(move || {
            let result = link
                .write_state(write)
                .map_err(|e| format!("{what} persist failed: {e}"));
            let _ = tx.send(Done::Persisted(result));
        });
    }

    /// The search's worker, started on first use.
    fn search_worker(&mut self) -> &SearchWorker {
        let source = self.project.source.clone();
        self.search_worker.get_or_insert_with(|| SearchWorker::over(source))
    }

    /// Send the search that's due and fold in the answers; true when the
    /// board changed.
    fn pump_search(&mut self) -> bool {
        if self.state.search_due() {
            self.search_worker();
        }
        match &self.search_worker {
            Some(worker) => self.state.pump_search(worker, Instant::now()),
            None => false,
        }
    }

    fn load_more(&mut self) {
        // While the search's results show, "load more" pages them.
        if self.state.search_showing_results() {
            if let Some(req) = self.state.search_load_more() {
                self.search_worker().send(req);
            }
            return;
        }
        let Some(request) = self.state.begin_more() else {
            return;
        };
        let source = self.project.source.clone();
        let tx = self.done_tx.clone();
        std::thread::spawn(move || {
            let page = source.more_closed(&request.cursor);
            let _ = tx.send(Done::More(request, page));
        });
    }

    fn scroll_detail(&mut self, s: Scroll) {
        let step = px(40.0);
        let page = px(400.0);
        let mut offset = self.detail_scroll.offset();
        let max = self.detail_scroll.max_offset();
        offset.y = match s {
            Scroll::Up => offset.y + step,
            Scroll::Down => offset.y - step,
            Scroll::PageUp => offset.y + page,
            Scroll::PageDown => offset.y - page,
            Scroll::Top => px(0.0),
        };
        offset.y = offset.y.min(px(0.0)).max(-max.y);
        self.detail_scroll.set_offset(offset);
    }

    fn body_of(&self, id: &str) -> Option<String> {
        self.state
            .input()
            .tasks()
            .into_iter()
            .find(|tf| tf.task.id == id)
            .map(|tf| tf.body)
    }

    /// The Edit command: the body editor takes the keys, the caret at the
    /// end of the text.
    fn begin_edit(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_pane_editors(window, cx);
        if let Some(e) = self.pane_editors.as_ref().filter(|e| e.id == id) {
            let body = e.body.clone();
            body.update(cx, |b, cx| b.focus_at(true, window, cx));
        }
    }

    /// Keep the pane's editors on its task: made when a task shows, dropped
    /// (saving) when it goes, and showing its draft or, with none, the read.
    fn sync_pane_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.state.detail_id().map(str::to_string);
        if self.pane_editors.as_ref().is_some_and(|e| Some(&e.id) != open.as_ref()) {
            self.close_editors();
        }
        let Some(id) = open else {
            return;
        };
        let Some(d) = self.detail_model() else {
            return;
        };
        if self.pane_editors.is_none() {
            self.pane_editors = Some(self.make_editors(&d, window, cx));
        }
        let title = self.state.draft_text(&id, Field::Title).unwrap_or(d.title);
        let body = self.state.draft_text(&id, Field::Body).unwrap_or(d.body);
        let shown = shelbi_app::board::body_without_title(&title, &body);
        if let Some(e) = &self.pane_editors {
            e.title.update(cx, |t, cx| t.set_from_outside(&title, cx));
            e.body.update(cx, |b, cx| b.set_from_outside(shown, cx));
        }
    }

    /// Task `id`'s title and body as the pane has them: the draft's while
    /// there is one, else the read's.
    fn title_and_body(&self, id: &str) -> (Option<String>, Option<String>) {
        let read = self.state.input().tasks().into_iter().find(|tf| tf.task.id == id);
        let title = self.state.draft_text(id, Field::Title).or_else(|| read.as_ref().map(|tf| tf.task.title.clone()));
        let body = self.state.draft_text(id, Field::Body).or_else(|| read.as_ref().map(|tf| tf.body.clone()));
        (title, body)
    }

    /// The heading the body editor leaves out of task `id`'s body, because
    /// it only repeats the title shown above it
    /// ([`shelbi_app::board::split_title_heading`]); empty when there's none.
    /// An edit puts it back in front, so the saved body keeps it.
    fn hidden_body_heading(&self, id: &str) -> String {
        match self.title_and_body(id) {
            (Some(title), Some(body)) => shelbi_app::board::split_title_heading(&title, &body).0.to_string(),
            _ => String::new(),
        }
    }

    /// Whether an editor's text trails the draft (or the read).
    fn text_behind(&self, e: &PaneEditors, cx: &App) -> bool {
        let (title, body) = self.title_and_body(&e.id);
        let shown = body.map(|b| match &title {
            Some(t) => shelbi_app::board::body_without_title(t, &b).to_string(),
            None => b,
        });
        title.is_some_and(|t| t != e.title.read(cx).text()) || shown.is_some_and(|b| b != e.body.read(cx).text())
    }

    /// The title and body editors for task `d`.
    fn make_editors(&mut self, d: &TaskDetailModel, window: &mut Window, cx: &mut Context<Self>) -> PaneEditors {
        let title_text = self.state.draft_text(&d.id, Field::Title).unwrap_or_else(|| d.title.clone());
        let body_text = self.state.draft_text(&d.id, Field::Body).unwrap_or_else(|| d.body.clone());
        // A first heading that repeats the title isn't shown under it.
        let body_text = shelbi_app::board::body_without_title(&title_text, &body_text).to_string();
        let scroll = self.detail_scroll.clone();
        let s = scroll.clone();
        let title = cx.new(|cx| DocEditor::new(&title_text, DocField::Title, "Untitled", "Task title", Some(s), window, cx));
        let body = cx.new(|cx| {
            DocEditor::new(&body_text, DocField::Body, "Write a description…", "Task description", Some(scroll), window, cx)
        });
        let subs = [(title.clone(), Field::Title), (body.clone(), Field::Body)]
            .into_iter()
            .map(|(ed, field)| {
                let id = d.id.clone();
                cx.subscribe_in(&ed, window, move |this, ed, ev: &DocEvent, window, cx| {
                    this.doc_event(&id, field, ed, ev, window, cx)
                })
            })
            .collect();
        PaneEditors {
            id: d.id.clone(),
            title,
            body,
            _subs: subs,
        }
    }

    /// What one of the pane's editors said.
    fn doc_event(
        &mut self,
        id: &str,
        field: Field,
        ed: &Entity<DocEditor>,
        ev: &DocEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saves = match ev {
            DocEvent::Changed => {
                let mut text = ed.read(cx).text().to_string();
                if field == Field::Body {
                    text.insert_str(0, &self.hidden_body_heading(id));
                }
                self.state.edit_text(id, field, &text, Instant::now());
                Vec::new()
            }
            DocEvent::Focused => {
                self.state.editor_focused(id);
                Vec::new()
            }
            // The keys going to the other field (Tab, Enter) keep the
            // pane's editing (its focus can land before this blur does);
            // either way what's typed saves now.
            DocEvent::Blurred if self.editor_focused(cx) => self.state.flush_edit(id),
            DocEvent::Blurred => self.state.editor_blurred(id),
            DocEvent::Save => self.state.flush_edit(id),
            DocEvent::Escape => {
                window.focus(&self.focus, cx);
                Vec::new()
            }
            // Enter in the title goes on to the body.
            DocEvent::Submit => {
                match (&self.pane_editors, field) {
                    (Some(e), Field::Title) => e.body.clone().update(cx, |n, cx| n.focus_at(false, window, cx)),
                    _ => window.focus(&self.focus, cx),
                }
                Vec::new()
            }
            // The pane's one Tab order, in reading order: the title, Status,
            // Workflow, Priority, the body, then the session (when it shows
            // one) or back off the values.
            DocEvent::Tab { back } => {
                let to = match (field, back) {
                    (Field::Title, false) => Some(Property::Status),
                    (Field::Body, true) => Some(Property::Priority),
                    _ => None,
                };
                let session = (field == Field::Body && !back)
                    .then(|| self.pane_session_view().cloned())
                    .flatten();
                self.state.set_pane_focus(to);
                match session {
                    Some(view) => {
                        let target = view.read(cx).focus_target(cx);
                        window.focus(&target, cx);
                    }
                    None => window.focus(&self.focus, cx),
                }
                Vec::new()
            }
        };
        for intent in saves {
            if let Intent::Save(job) = intent {
                self.spawn_save(job);
            }
        }
        cx.notify();
    }

    /// Drop the pane's editors (leaving the task), saving what's typed. A
    /// draft that can't be saved stays in the store and comes back with
    /// the task.
    fn close_editors(&mut self) {
        let Some(e) = self.pane_editors.take() else {
            return;
        };
        for intent in self.state.end_edit(&e.id) {
            if let Intent::Save(job) = intent {
                self.spawn_save(job);
            }
        }
    }

    fn open_in_editor(&mut self, id: &str) {
        let Some(body) = self.body_of(id) else {
            return;
        };
        let (editor, _) = shelbi_state::resolve_editor_choice();
        self.state.status = Some(format!(
            "editing {id} in {}; saves are sent as you write",
            editor.display_name()
        ));
        external_edit::open(&self.state.project, id, &body, self.editor_tx.clone());
    }

    /// The toolbar's search field: typing narrows the board as it goes.
    fn search_field(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(input) = &self.search_input {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx));
        let sub = cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, _, cx| {
            if let InputEvent::Change = ev {
                let query = input.read(cx).value().to_string();
                this.state.set_search(&query);
                this.scroll_selection_into_view();
                cx.notify();
            }
        });
        self._subscriptions.push(sub);
        self.search_input = Some(input.clone());
        input
    }

    fn search_focused(&self, window: &Window, cx: &App) -> bool {
        self.search_input
            .as_ref()
            .is_some_and(|s| s.read(cx).focus_handle(cx).is_focused(window))
    }

    /// Leave the search field for the board: `clear` empties the search too
    /// (Esc), else it stays (Enter, to walk the cards it left).
    fn leave_search(&mut self, clear: bool, window: &mut Window, cx: &mut Context<Self>) {
        if clear {
            self.clear_search(window, cx);
        }
        self.needs_focus = true;
        cx.notify();
    }

    /// Empty the search (the board shows every card under the other
    /// filters again), leaving the keyboard where it is.
    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.set_search("");
        if let Some(input) = &self.search_input {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.scroll_selection_into_view();
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The search field owns its keys (its Esc and Enter come in as
        // actions, caught in `render_search`), and the pane's session its
        // own: a typed `j` or an Esc there is the agent's, never the board's.
        if self.search_focused(window, cx) || self.session_focused(window, cx) {
            return;
        }
        let Some(chord) = chord_from_keystroke(&ev.keystroke) else {
            return;
        };
        if self.pane_tab_key(ev, window, cx) || self.pane_session_key(ev, window, cx) {
            cx.stop_propagation();
            return;
        }
        let before = (self.state.selected_column, self.state.selected_row);
        let Some(intents) = self.state.handle_key(chord) else {
            return;
        };
        cx.stop_propagation();
        self.apply_intents(intents, window, cx);
        if before != (self.state.selected_column, self.state.selected_row) {
            self.scroll_selection_into_view();
        }
        self.scroll_picker_to_cursor();
        cx.notify();
    }

    /// Tab / Shift+Tab from the pane into its editors, at their places in
    /// the pane's order (see the `DocEvent::Tab` arm): off the values, Tab
    /// goes to the title and Shift+Tab to the body; past Priority, Tab goes
    /// to the body; before Status, Shift+Tab to the title.
    fn pane_tab_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Mode::Detail { id, editing: false } = &self.state.mode else {
            return false;
        };
        let Some(e) = self.pane_editors.as_ref().filter(|e| &e.id == id) else {
            return false;
        };
        let ks = &ev.keystroke;
        let m = &ks.modifiers;
        if ks.key != "tab" || m.alt || m.platform || m.control || m.function {
            return false;
        }
        let into = match (self.state.pane_focus(), m.shift) {
            (None, false) => (e.title.clone(), false),
            (None, true) => (e.body.clone(), true),
            (Some(Property::Priority), false) => (e.body.clone(), false),
            (Some(Property::Status), true) => (e.title.clone(), true),
            _ => return false,
        };
        self.state.clear_pane_focus();
        let (editor, end) = into;
        editor.update(cx, |n, cx| n.focus_at(end, window, cx));
        cx.notify();
        true
    }

    /// The pane's keys for its session, while it shows one and has the keys
    /// (no menu or editor over it): ⌥↑ / ⌥↓ resize the split, and, for a
    /// pane without its editors, Tab past the last property puts the keys in
    /// the terminal (with them, the body comes first: [`Self::pane_tab_key`]).
    fn pane_session_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.state.mode, Mode::Detail { editing: false, .. }) {
            return false;
        }
        let Some(view) = self.pane_session_view().cloned() else {
            return false;
        };
        let ks = &ev.keystroke;
        let m = &ks.modifiers;
        match ks.key.as_str() {
            "up" | "down" if m.alt && !m.platform && !m.control && !m.shift => self.step_split(ks.key == "up", cx),
            "tab" if !m.modified() && self.state.pane_focus() == Some(Property::Priority) => {
                self.state.clear_pane_focus();
                let target = view.read(cx).focus_target(cx);
                window.focus(&target, cx);
                true
            }
            _ => false,
        }
    }

    /// Keep an open property picker's keyboard row in view.
    pub(super) fn scroll_picker_to_cursor(&self) {
        if let Mode::PropertyPicker { cursor, .. } = self.state.mode {
            self.picker_scroll.scroll_to_item(cursor);
        }
    }

    fn scroll_selection_into_view(&mut self) {
        self.board_scroll.handle.scroll_to_item(self.state.selected_column);
        // The list learns of a model change at render; catch it up first so
        // the row it reveals is the selected card's.
        self.sync_column_lists();
        let column = self.state.model().columns.get(self.state.selected_column);
        if let Some(list) = column.and_then(|c| self.lists().get(&c.status_id)) {
            list.reveal(self.state.selected_row);
        }
    }

    /// Bring each expanded column's list in line with the model (a no-op for
    /// a column that hasn't changed).
    fn sync_column_lists(&mut self) {
        let searching = self.state.model().search.is_some();
        if !searching {
            self.search_lists.clear();
        }
        let model = self.state.model();
        let lists = if searching { &mut self.search_lists } else { &mut self.column_lists };
        for col in model.columns.iter().filter(|c| !c.collapsed) {
            let rows = column_rows(col, model);
            match lists.get_mut(&col.status_id) {
                Some(list) => list.sync(col, &rows),
                None => {
                    let mut list = ColumnList::new();
                    list.sync(col, &rows);
                    lists.insert(col.status_id.clone(), list);
                }
            }
        }
    }

    /// The column lists on screen: the search's while one is active.
    fn lists(&self) -> &HashMap<String, ColumnList> {
        if self.state.model().search.is_some() {
            &self.search_lists
        } else {
            &self.column_lists
        }
    }

    pub(super) fn hint(&self, chord: Option<&shelbi_state::keymap::KeyChord>) -> String {
        chord.map_or_else(|| "–".to_string(), |c| crate::keys::chord_text(c, self.display_style))
    }

    fn keymaps(&self) -> &Keymaps {
        self.state.keymaps()
    }

    // ---- rendering --------------------------------------------------------

    /// The header: the page's name, `Filter:` and the workflow and workspace
    /// chips, then at the right the notes, the search field and New issue.
    fn render_header(&mut self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let model = self.state.model();
        let filters = self.state.filters();
        // Unfiltered, a chip reads as the Header draws it (`Workspaces`, in
        // the Default style); set, it names the filter in the Select style.
        let workflow_label = match filters.workflow {
            Some(_) => model.workflow_filter_label.clone(),
            None => "Workflows".to_string(),
        };
        let workspace_label = match filters.workspace {
            Some(_) => model.workspace_filter_label.clone(),
            None => "Workspaces".to_string(),
        };
        let (workflow_set, workspace_set) = (filters.workflow.is_some(), filters.workspace.is_some());
        let banner = model.banner.clone();
        let connection = model.connection.clone();
        // The search's note beside its field: the match count, or that the
        // board shows local results because GitHub's search is unavailable.
        let search_note = model.search.as_ref().and_then(|s| s.label());
        let search = self.render_search(theme, window, cx);
        let chip = |el: gpui::Stateful<gpui::Div>| header::gives_way(el, CHIP_MIN_W);
        let mut head = PaneHeader::page(&View::Issues)
            .left_note(
                // The gap after it goes with it in a narrow pane.
                header::gives_way_first(div())
                    .flex()
                    .mr(px(-8.0))
                    .whitespace_nowrap()
                    .type_style(Type::SmallMedium)
                    .text_color(theme.form_hint)
                    .child(div().flex_none().child("Filter:"))
                    .child(div().flex_none().w(px(8.0))),
            )
            .left(chip(
                style::filter_chip(
                    "workflow-chip",
                    workflow_label,
                    workflow_set,
                    matches!(self.state.mode, Mode::WorkflowDropdown { .. }),
                    theme,
                )
                .child(style::anchor_probe(&self.workflow_anchor))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.state.open_workflow_dropdown();
                    cx.notify();
                })),
            ))
            .left(chip(
                style::filter_chip(
                    "workspace-chip",
                    workspace_label,
                    workspace_set,
                    matches!(self.state.mode, Mode::WorkspaceDropdown { .. }),
                    theme,
                )
                .child(style::anchor_probe(&self.workspace_anchor))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.state.open_workspace_dropdown();
                    cx.notify();
                })),
            ));
        if let Some(banner) = banner {
            head = head.left_note(header::note("board-banner", banner, theme));
        }
        if self.state.has_pending() {
            head = head.right_note(heroicon(icons::ARROW_PATH).flex_none().text_color(theme.icon));
        }
        if let Some(note) = search_note {
            head = head.right_note(header::note("board-search-note", note, theme));
        }
        if let Some(connection) = connection {
            head = head.right_note(
                header::note("board-connection", connection, theme).type_style(Type::Small).text_color(theme.foreground),
            );
        }
        head.right(search)
            .right(
                style::toolbar_button("new-issue", icons::PLUS, "New issue", theme)
                    .flex_none()
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let intents = this.state.begin_add();
                        this.apply_intents(intents, window, cx);
                        cx.notify();
                    })),
            )
            .items(self.menu_items(cx))
            .render(theme, cx)
    }

    /// The page's own rows of its ⋮ menu (Figma 2753:11687): "Connect to
    /// issue tracker…" while the project is on the local board, then Settings
    /// (only Settings once a tracker is connected, 2753:12123).
    fn menu_items(&self, cx: &Context<Self>) -> Vec<MenuEntry> {
        use super::board_state::HeaderItem;
        let items = self.state.header_items().into_iter().map(|item| {
            let icon = match item {
                HeaderItem::ConnectTracker => icons::SQUARES_PLUS,
                HeaderItem::Settings => icons::COG_6_TOOTH,
            };
            let id = format!("board-menu-{}", item.slug());
            MenuEntry::on_view(id, item.label(), cx, move |this: &mut Self, window, cx| {
                let intents = this.state.choose_header_item(item);
                this.apply_intents(intents, window, cx);
                cx.notify();
            })
            .icon(icon)
        });
        items.enumerate().map(|(ix, item)| if ix > 0 { item.ruled() } else { item }).collect()
    }

    /// The header's search field (Figma's Searchbox): the input with its
    /// own look off inside [`style::search_box`], and `Search` in
    /// `form_hint` while it is empty. Esc clears it and Enter keeps it, both
    /// handing the keyboard back to the board.
    fn render_search(&mut self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = self.search_field(window, cx);
        let focused = input.read(cx).focus_handle(cx).is_focused(window);
        let empty = self.state.search().is_empty();
        let searching = self.state.model().search.as_ref().is_some_and(|s| s.searching);
        let field = div()
            .debug_selector(|| "board-search-field".into())
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .type_style(Type::Small)
            .text_color(theme.foreground)
            .child(
                Input::new(&input)
                    .appearance(false)
                    .px(px(0.0))
                    .py(px(0.0))
                    .h_full()
                    .type_style(Type::Small),
            )
            .when(empty, |d| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .text_color(theme.form_hint)
                        .child("Search"),
                )
            });
        let focus = input.read(cx).focus_handle(cx);
        let refocus = focus.clone();
        header::gives_way_next(style::search_box("board-search", field, focused, theme), SEARCH_MIN_W)
            .w(px(SEARCH_W))
            .on_click(move |_, window, cx| window.focus(&focus, cx))
            // A GitHub search on its way: a quiet spinner glyph at the end
            // of the field.
            .when(searching, |d| {
                d.child(
                    div()
                        .debug_selector(|| "board-search-searching".into())
                        .flex_none()
                        .child(heroicon(icons::ARROW_PATH).text_color(theme.muted)),
                )
            })
            // The clear button keeps the keyboard in the field, for the
            // next search.
            .when(!empty, |d| {
                d.child(style::search_clear("board-search-clear", theme).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        this.clear_search(window, cx);
                        window.focus(&refocus, cx);
                        cx.stop_propagation();
                    },
                )))
            })
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.leave_search(true, window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                this.leave_search(false, window, cx);
                cx.stop_propagation();
            }))
    }

    fn render_board(&mut self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_column_lists();
        let children: Vec<_> = self
            .state
            .model()
            .columns
            .iter()
            .enumerate()
            .map(|(ci, col)| {
                if col.collapsed {
                    self.render_collapsed(ci, col, theme, cx).into_any_element()
                } else {
                    self.render_column(ci, col, theme, cx).into_any_element()
                }
            })
            .collect();
        let board = board_scroll::board_row(
            div()
                .id("board-columns")
                .debug_selector(|| "board-columns".into())
                .flex()
                .flex_row()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .gap_3()
                // No bottom padding: a long column runs under the footer's
                // rule, as Figma draws it.
                .pt_3()
                .px_3(),
            &self.board_scroll,
        )
        .children(children);
        board_scroll::with_board_wheel(board, &self.board_scroll)
    }

    fn render_collapsed(
        &self,
        ci: usize,
        col: &IssueColumn,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let focused = ci == self.state.selected_column;
        let drop = self.state.dragging().map(|id| self.state.drop_target(id, ci));
        let refused = matches!(drop, Some(DropTarget::Refused(_)));
        let theme = *theme;
        // Figma's collapsed column (node 2165:94) is the column heading
        // turned 90° clockwise down a 24pt strip: the glyph at the top (kept
        // upright, as the expanded heading draws it), then the caps label
        // and the count reading down. The label takes the strip's height
        // and is cut with an ellipsis only where it would run past it; the
        // count is never cut.
        let label_color = if focused { theme.text_loud } else { theme.muted };
        div()
            .id(("collapsed", ci))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.0))
            .flex_none()
            .w(px(COLLAPSED_WIDTH))
            .h_full()
            .py(px(4.0))
            .overflow_hidden()
            .rounded_lg()
            .cursor_pointer()
            .hover(move |s| s.bg(theme.background))
            .child(div().flex_none().size(px(16.0)).child(style::status_icon(col.category, &theme)))
            .child(
                rotated_text(col.label.to_uppercase(), Type::XSmallSemibold, label_color).truncate(),
            )
            .child(rotated_text(col.cards.len().to_string(), Type::XSmall, theme.muted))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                let intents = this.state.toggle_column(ci);
                this.apply_intents(intents, window, cx);
                cx.notify();
            }))
            .when(refused, |d| d.opacity(0.35))
            .when(drop.is_some() && !refused, |d| {
                d.drag_over::<CardDrag>(move |s, _, _, _| drop_highlight(s, &theme))
            })
            // A refused target still takes the drop, so the state can say why
            // (it sends nothing).
            .when(drop.is_some(), |d| {
                d.on_drop(cx.listener(move |this, drag: &CardDrag, window, cx| {
                    let intents = this.state.drop_on_column(&drag.id, ci);
                    this.handle_drop(intents, window, cx);
                }))
            })
    }

    fn render_column(
        &self,
        ci: usize,
        col: &IssueColumn,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let focused = ci == self.state.selected_column;
        let drop = self.state.dragging().map(|id| self.state.drop_target(id, ci));
        let refused = match &drop {
            Some(DropTarget::Refused(msg)) => Some(msg.clone()),
            _ => None,
        };
        let drop_hint = match &drop {
            Some(DropTarget::Move { merge: true }) => Some("Drop to run the gated merge"),
            Some(DropTarget::Move { merge: false }) => Some("Drop to move here"),
            _ => None,
        };
        // The Figma column heading: the status glyph, the label in caps
        // (loud on the keyboard's column) and the count.
        let header = div()
            .id(("header", ci))
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_1()
            .h(px(24.0))
            .flex_none()
            .cursor_pointer()
            .child(style::status_heading(col.category, col.label.clone(), focused, theme))
            .child(
                div()
                    .flex_none()
                    .type_style(Type::XSmall)
                    .text_color(theme.muted)
                    .child(col.cards.len().to_string()),
            )
            // While a card is dragged, what a drop here does (in the header
            // row, so the cards don't shift when the drag starts).
            .children(
                refused
                    .clone()
                    .map(|msg| format!("Can't drop: {msg}"))
                    .or(drop_hint.map(str::to_string))
                    .map(|text| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_style(Type::XSmall)
                            .text_color(theme.muted)
                            .child(text)
                    }),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                let intents = this.state.toggle_column(ci);
                this.apply_intents(intents, window, cx);
                cx.notify();
            }));
        // An old history the tracker couldn't be read to replace (why is in the
        // log): said above the cards, where it shows without scrolling past
        // them.
        let stale = (col.category == shelbi_core::StatusCategory::Done)
            .then_some(self.state.model().done_stale.as_ref())
            .flatten()
            .map(|stale| {
                let note = shelbi_app::board::stale_history_note(stale, chrono::Utc::now()).join(" · ");
                history_row("history-stale", note, !stale.retrying, theme, cx)
            });
        // Only the cards in view are built (`board_list.rs`); the list asks
        // for each as it scrolls in.
        let list_state = self.lists()[&col.status_id].state.clone();
        let cards = gpui::list(
            list_state.clone(),
            cx.processor(move |this, ix: usize, _window, cx| this.render_column_item(ci, ix, cx)),
        )
        // The room under the last card once scrolled to the end.
        .pb_3();
        // The clip reaches GLOW_ROOM past the column on the sides and top, so
        // the focus glow shows while the cards keep the column's width (each
        // item pads itself back in).
        let body = board_scroll::column_list(cards, &list_state, &self.board_scroll)
            .mx(px(-GLOW_ROOM))
            .mt(px(-GLOW_ROOM));
        let theme = *theme;
        // No well: the cards sit on the canvas under the heading. A legal
        // drop target lights up under the pointer.
        div()
            .id(("column-drop", ci))
            .flex()
            .flex_col()
            .gap_2()
            .flex_none()
            .w(px(COLUMN_WIDTH))
            .h_full()
            .rounded_lg()
            .child(header)
            .children(stale)
            .child(body)
            .when(refused.is_some(), |d| d.opacity(0.35))
            .when(drop.is_some() && refused.is_none(), |d| {
                d.drag_over::<CardDrag>(move |s, _, _, _| drop_highlight(s, &theme))
            })
            // A refused target still takes the drop, so the state can say why
            // (it sends nothing).
            .when(drop.is_some(), |d| {
                d.on_drop(cx.listener(move |this, drag: &CardDrag, window, cx| {
                    let intents = this.state.drop_on_column(&drag.id, ci);
                    this.handle_drop(intents, window, cx);
                }))
            })
    }

    /// Item `ix` of column `ci`'s list: a card (a reorder target while its
    /// column's card is dragged), or a row under the cards. Each is padded
    /// as the column's flex gap and glow room placed it: the glow's room
    /// above the first, the 8px gap above the rest, the glow's room beside.
    fn render_column_item(&self, ci: usize, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx);
        let model = self.state.model();
        let Some(col) = model.columns.get(ci) else {
            return div().into_any_element();
        };
        let el = match col.cards.get(ix) {
            Some(card) => {
                // The pane's card keeps its ring while the pane is up (the
                // Task pane frames draw it on the open card).
                let selected = ci == self.state.selected_column && ix == self.state.selected_row;
                let card_el = self.render_card(card, ci, ix, selected, &theme, cx);
                // In the dragged card's own column each card is a reorder
                // target; the row it was dragged from says which edge marks
                // the landing spot.
                let reorder_from = match self.state.dragging() {
                    Some(id) if self.state.drop_target(id, ci) == DropTarget::Reorder => {
                        col.cards.iter().position(|c| c.id == id)
                    }
                    _ => None,
                };
                match reorder_from {
                    Some(from) => reorder_target(card_el, card, ci, ix, from, &theme, cx).into_any_element(),
                    None => card_el.into_any_element(),
                }
            }
            None => match column_rows(col, model).get(ix - col.cards.len()) {
                Some(Item::Empty) if model.loading => muted_row(&theme, "Loading board…").into_any_element(),
                // An empty column: what goes here and how to put it there.
                Some(Item::Empty) => div()
                    .debug_selector(|| "column-empty".into())
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(72.0))
                    .px_3()
                    .rounded(px(CARD_RADIUS))
                    .border_1()
                    .border_dashed()
                    .border_color(theme.divider_strong)
                    .type_style(Type::XSmall)
                    .text_center()
                    .text_color(theme.muted)
                    .child("No issues. Drag a card here.")
                    .into_any_element(),
                Some(Item::LoadingHistory) => muted_row(&theme, "Loading history…").into_any_element(),
                // The first read failed (its error is in the log): say so,
                // and offer to read again now. The refresh cadence re-reads
                // it anyway.
                Some(Item::HistoryFailed) => {
                    history_row("history-failed", HISTORY_FAILED.to_string(), true, &theme, cx).into_any_element()
                }
                Some(Item::LoadMore) => {
                    let hint = "m";
                    div()
                        .id("load-more")
                        .px_2()
                        .py_1()
                        .type_style(Type::XSmall)
                        .text_color(theme.link)
                        .hover(|s| s.text_color(theme.link_hover))
                        .cursor_pointer()
                        .child(if self.state.input().closed.fetching()
                            || self.state.model().search.as_ref().is_some_and(|s| s.searching)
                        {
                            "Loading…".to_string()
                        } else {
                            format!("Load more ({hint})")
                        })
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.load_more();
                            cx.notify();
                        }))
                        .into_any_element()
                }
                Some(Item::Card(_)) | None => div().into_any_element(),
            },
        };
        div()
            .px(px(GLOW_ROOM))
            .pt(px(if ix == 0 { GLOW_ROOM } else { 8.0 }))
            .child(el)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_card(
        &self,
        card: &IssueCard,
        ci: usize,
        ri: usize,
        selected: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let pending = self.state.pending(&card.id).cloned();
        let notice = self.state.notice(&card.id).map(str::to_string);
        let dragged = self.state.dragging() == Some(card.id.as_str());
        let id = card.id.clone();
        let menu_id = card.id.clone();
        let weak = cx.weak_entity();
        let drag = CardDrag {
            id: card.id.clone(),
        };
        let ghost_title = SharedString::from(card.title.clone());
        let selector = format!("card-{}", card.id);
        let title_color = if card.blocked {
            theme.muted
        } else {
            theme.text_loud
        };
        // Elapsed against the estimate, at this paint: the bar advances as
        // the view repaints (the tick repaints on each new minute while a
        // card has one, `estimate_minute`).
        let estimate = card.estimate.map(|e| e.progress(chrono::Utc::now()));
        div()
            .id(SharedString::from(format!("card-{}", card.id)))
            .debug_selector(move || selector.clone())
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.0))
            .p_3()
            .overflow_hidden()
            .rounded(px(CARD_RADIUS))
            .bg(theme.card)
            // The keyboard's card wears the focus ring and glow. The dragged
            // card's placeholder wears neither: a shadow is a filled box under
            // the card and would show through its dimmed fill.
            .shadow(if dragged {
                Vec::new()
            } else if selected && theme.translucent() {
                style::focus_shadow_inset(theme)
            } else if selected {
                style::focus_shadow(theme)
            } else {
                style::card_shadow(theme)
            })
            .when(pending.is_some(), |d| d.opacity(0.65))
            // The card being dragged stays as a placeholder under its ghost.
            .when(dragged, |d| d.opacity(0.3))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.state.select(ci, ri);
                this.state.open_detail(&id);
                cx.notify();
            }))
            // Its context menu, at the pointer: the More menu's rows for
            // this card (`task_detail::render_card_menu`).
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_card_menu(&menu_id, ev.position, window, cx);
                }),
            )
            // A card with a change in flight can't be dragged (one mutation
            // per issue at a time).
            .when(pending.is_none(), |d| {
                d.on_drag(drag, move |drag: &CardDrag, _offset, _window, cx: &mut App| {
                    let id = drag.id.clone();
                    let _ = weak.update(cx, |view, cx| {
                        if !view.state.begin_drag(&id) {
                            view.state.status = Some(format!("{id}: a change is already in progress"));
                        }
                        cx.notify();
                    });
                    let title = ghost_title.clone();
                    cx.new(|_| CardGhost {
                        title,
                        id: SharedString::from(drag.id.clone()),
                    })
                })
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .items_start()
                    // Figma's title box is 254px, 6px wider than the card's
                    // content: it runs into the right padding, so a title
                    // wraps where Figma wraps it.
                    .mr(px(-TITLE_OVERHANG))
                    .when(card.blocked, |d| {
                        d.child(
                            heroicon(icons::LOCK_CLOSED)
                                .mt(px(1.0))
                                .text_color(theme.muted),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .type_style(Type::BaseMedium)
                            .text_color(title_color)
                            .line_clamp(2)
                            .text_ellipsis()
                            .child(card.title.clone()),
                    ),
            )
            // The body's first paragraph, X-Small on Figma's 18pt leading.
            .when(!card.summary.is_empty(), |d| {
                d.child(
                    div()
                        .w(px(SUMMARY_WIDTH))
                        .overflow_hidden()
                        .type_style(Type::XSmall)
                        .line_height(px(18.0))
                        .text_color(theme.foreground)
                        .line_clamp(SUMMARY_LINES)
                        .text_ellipsis()
                        .child(card.summary.clone()),
                )
            })
            .child(card_meta(card, theme))
            .when_some(pending, |d, p| {
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .type_style(Type::XSmall)
                        .text_color(theme.muted)
                        .child(heroicon(icons::ARROW_PATH).text_color(theme.icon))
                        .child(p.label),
                )
            })
            .when_some(notice, |d, message| {
                let id = card.id.clone();
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap_1()
                        .type_style(Type::XSmall)
                        .text_color(theme.error)
                        .child(
                            heroicon(icons::EXCLAMATION_TRIANGLE)
                                .text_color(theme.error),
                        )
                        // Wraps (a gated merge's refusal can be long); the
                        // status line carries it too.
                        .child(div().flex_1().min_w_0().line_clamp(4).child(message))
                        .child(
                            div()
                                .id(SharedString::from(format!("dismiss-{}", card.id)))
                                .flex_none()
                                .cursor_pointer()
                                .child(heroicon(icons::X_MARK).text_color(theme.icon))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.state.dismiss_notice(&id);
                                    cx.notify();
                                })),
                        ),
                )
            })
            // Last, so it paints over the card's bottom padding: flush along
            // the bottom edge, clipped to the corners.
            .when_some(estimate, |d, progress| {
                let selector = format!("card-estimate-{}", card.id);
                d.child(
                    div()
                        .debug_selector(move || selector.clone())
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(px(CARD_RADIUS))
                        .child(estimate_bar::estimate_bar(progress, CARD_RADIUS, theme)),
                )
            })
    }

    /// The key-hint footer along the bottom of the board, the Figma Board
    /// keyboard shortcuts row, with the status line at its right.
    fn render_footer(&self, theme: &Theme) -> impl IntoElement {
        let km = self.keymaps();
        let h = |a| self.hint(km.kanban.first_chord_for(a));
        let hints = format!(
            "{}/{} column   {}/{} card   {} open   {}/{} move   {}/{} reorder   drag to move or reorder   s start   a assign   e edit   E editor   n new",
            h(KanbanAction::NavLeft),
            h(KanbanAction::NavRight),
            h(KanbanAction::NavUp),
            h(KanbanAction::NavDown),
            h(KanbanAction::OpenPopover),
            h(KanbanAction::MoveCardLeft),
            h(KanbanAction::MoveCardRight),
            h(KanbanAction::ReorderUp),
            h(KanbanAction::ReorderDown),
        );
        let status = self
            .state
            .status
            .clone()
            .or_else(|| self.state.model().error.clone());
        div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap_4()
            .h(px(FOOTER_H))
            .px_4()
            .border_t_1()
            .border_color(theme.divider)
            .type_style(Type::XSmall)
            .text_color(theme.muted)
            .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().child(hints))
            .when_some(status, |d, s| {
                d.child(div().flex_none().max_w(relative(0.5)).truncate().text_color(theme.foreground).child(s))
            })
    }

    fn render_dropdown(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (title, rows, cursor, workflow) = match &self.state.mode {
            Mode::WorkflowDropdown { cursor } => (
                "Workflow",
                self.state
                    .workflow_options()
                    .into_iter()
                    .map(|o| {
                        (
                            o.filter.unwrap_or_else(|| "All workflows".to_string()),
                            o.count,
                        )
                    })
                    .collect::<Vec<_>>(),
                *cursor,
                true,
            ),
            Mode::WorkspaceDropdown { cursor } => (
                "Workspace",
                self.state
                    .workspace_options()
                    .into_iter()
                    .map(|o| {
                        (
                            o.filter.map_or_else(|| "All workspaces".to_string(), |f| f.label()),
                            o.count,
                        )
                    })
                    .collect(),
                *cursor,
                false,
            ),
            _ => {
                self.dropdown_scroll.follow(None);
                return None;
            }
        };
        // The title is the panel's first child.
        self.dropdown_scroll.follow(Some(cursor + 1));
        let items: Vec<_> = rows
            .into_iter()
            .enumerate()
            .map(|(ix, (label, count))| {
                option_row(theme, ix == cursor, label, Some(count))
                    .id(("dropdown-option", ix))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if workflow {
                            this.state.choose_workflow_option(ix);
                        } else {
                            let intents = this.state.choose_workspace_option(ix);
                            this.apply_intents(intents, window, cx);
                        }
                        cx.notify();
                    }))
            })
            .collect();
        let anchor = if workflow {
            &self.workflow_anchor
        } else {
            &self.workspace_anchor
        };
        Some(
            // A dropdown dims nothing (a menu, not a dialog). It opens 6px
            // under the control that opened it, and a press outside it (its
            // chip included) closes it and does nothing else.
            style::below(
                anchor,
                gpui::point(px(16.0), px(48.0)),
                style::menu_entrance(
                    if workflow { "workflow-menu" } else { "workspace-menu" },
                    panel(theme)
                        .id("dropdown-panel")
                        .debug_selector(|| "dropdown-panel".into())
                        .min_w(px(240.0))
                        .max_w(px(360.0))
                        .overflow_y_scroll()
                        .track_scroll(self.dropdown_scroll.handle())
                        .occlude()
                        .child(panel_title(theme, title))
                        .children(items),
                ),
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    if matches!(this.state.mode, Mode::WorkflowDropdown { .. } | Mode::WorkspaceDropdown { .. }) {
                        this.state.close_overlay();
                        this.needs_focus = true;
                        cx.notify();
                    }
                }),
            ),
        )
    }

    fn render_assign(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let Mode::AssignPicker { id, cursor } = &self.state.mode else {
            return None;
        };
        let current = self.state.model().card(id).and_then(|c| c.assignee.clone());
        let items: Vec<_> = self
            .state
            .input()
            .workspaces
            .iter()
            .enumerate()
            .map(|(ix, ws)| {
                let mark = if current.as_deref() == Some(ws.as_str()) { " (assigned)" } else { "" };
                let id = id.clone();
                option_row(theme, ix == *cursor, format!("@{ws}{mark}"), None)
                    .id(("assign-option", ix))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        let intents = this.state.choose_assignee(&id, ix);
                        this.apply_intents(intents, window, cx);
                        cx.notify();
                    }))
            })
            .collect();
        Some(centered(
            backdrop(theme, cx),
            panel(theme)
                .w(px(320.0))
                .child(panel_title(theme, &format!("Assign {id} to")))
                .children(items),
        ))
    }
}

impl IssuesView {
    /// The delete confirm (More ▸ Delete issue…, ⌘⌫): the issue's title,
    /// what deleting does on this tracker, Cancel and the danger button.
    /// A click on the scrim, Cancel and Esc all leave the issue as it is.
    fn render_confirm_delete(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let confirm = self.state.delete_confirm()?;
        let cancel = style::button("delete-cancel", "Cancel", ButtonKind::Ghost, ButtonSize::Base, false, theme)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.state.cancel_delete();
                this.needs_focus = true;
                cx.notify();
            }));
        let delete = style::button("delete-confirm", confirm.confirm, ButtonKind::Danger, ButtonSize::Base, false, theme)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                let intents = this.state.confirm_delete();
                this.apply_intents(intents, window, cx);
                this.needs_focus = true;
                cx.notify();
            }));
        let dialog = style::dialog(
            div()
                .debug_selector(|| "delete-prompt".into())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .w(px(super::workflow_editor::PROMPT_W))
                .p(px(16.0)),
            theme,
        )
        .child(
            div()
                .debug_selector(|| "delete-prompt-title".into())
                .type_style(Type::BaseSemibold)
                .text_color(theme.text_loud)
                .child(confirm.title),
        )
        .child(super::workflow_editor::footnote(confirm.body, theme))
        .child(div().flex().flex_row().justify_end().gap(px(8.0)).pt(px(8.0)).child(cancel).child(delete));
        Some(centered(backdrop(theme, cx), dialog))
    }
}

impl Render for IssuesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_pane_editors(window, cx);
        if self.needs_focus && !self.editor_focused(cx) {
            self.needs_focus = false;
            window.focus(&self.focus, cx);
        }
        if self.state.dragging().is_some() && !cx.has_active_drag() {
            self.state.end_drag();
        }
        // The pane's session follows its task (opened, switched, closed, or
        // gone from the board) as the pane draws it.
        self.sync_session(false, cx);
        let theme = Theme::of(cx);
        let detail = self.render_detail(&theme, cx);
        if self.floating || self.closing_over() {
            // Over another screen: the pane and its assign picker, on a layer
            // filling the main area the window lays this over. The layer
            // itself takes no pointer or focus, so the screen around the
            // pane stays usable; the pane carries the view's keys.
            return div()
                .id("issues-over")
                .debug_selector(|| "issues-over".into())
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .type_style(Type::Base)
                .text_color(theme.foreground)
                .children(detail)
                .children(self.render_assign(&theme, cx))
                .children(self.render_confirm_delete(&theme, cx))
                .into_any_element();
        }
        let board = self.render_board(&theme, cx);
        // The board's layers, at the view's full width whether or not the
        // task pane is open: the pane floats over them (`task_detail`), so
        // the board shows in its margins and scrolls on under it.
        let content = div()
            .debug_selector(|| "board-content".into())
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .right_0()
            .flex()
            .flex_col()
            .child(self.render_header(&theme, window, cx))
            .child(board)
            .child(self.render_footer(&theme));
        div()
            .id("issues")
            .track_focus(&self.focus)
            .key_context("IssuesBoard")
            .on_key_down(cx.listener(Self::on_key))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .bg(theme.nested(theme.canvas))
            .type_style(Type::Base)
            .text_color(theme.foreground)
            .child(content)
            .children(detail)
            .children(self.render_dropdown(&theme, cx))
            .children(task_detail::render_card_menu(self, cx))
            .children(self.render_assign(&theme, cx))
            .children(self.render_confirm_delete(&theme, cx))
            .children(self.render_import_toast(&theme, cx))
            .into_any_element()
    }
}

impl IssuesView {
    /// The task pane, while it is up: the task, or its loading, missing or
    /// failed state in the same shell.
    fn render_detail(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Some(id) = self.state.detail_id().map(str::to_string) else {
            // A pane closed mid-drag (Esc) leaves no drag behind for the next.
            self.pane_frame.cancel_resize();
            // A closed pane sliding out.
            let c = self.pane_closing.get()?;
            return Some(task_detail::render(self, &c.id, c.snapshot.content(), task_detail::PaneMotion::Out, theme, cx));
        };
        // A pane opened while another slides out shows at once.
        self.pane_closing.clear();
        let model = self.detail_model();
        let content = match &model {
            Some(d) => task_detail::PaneContent::Task(d),
            None if self.state.model().loading => task_detail::PaneContent::Loading,
            None => match self.state.model().error.clone() {
                Some(e) => task_detail::PaneContent::Failed(e),
                None => task_detail::PaneContent::Missing,
            },
        };
        Some(task_detail::render(self, &id, content, task_detail::PaneMotion::In, theme, cx))
    }
}

impl PaneHost for IssuesView {
    fn pane_frame(&mut self) -> &mut PaneFrame {
        &mut self.pane_frame
    }

    /// The window keeps the width, like the sidebar's.
    fn pane_resized(&mut self, width: f32, cx: &mut Context<Self>) {
        cx.emit(IssuesEvent::PaneWidth(width));
    }
}

// ---- small pieces ------------------------------------------------------------

/// A closed task pane sliding back out ([`task_detail::PaneMotion::Out`]).
struct ClosingPane {
    id: String,
    /// It closed over another screen (Review, Workspace's More).
    over: bool,
    /// What it showed, read once as it closed.
    snapshot: task_detail::PaneSnapshot,
}

/// A fingerprint of a background read (its debug rendering hashed, off the
/// UI thread), to tell a refresh that read the same board again.
fn fingerprint(value: &impl std::fmt::Debug) -> u64 {
    use std::fmt::Write;
    use std::hash::Hasher;
    struct Feed(std::collections::hash_map::DefaultHasher);
    impl Write for Feed {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0.write(s.as_bytes());
            Ok(())
        }
    }
    let mut feed = Feed(Default::default());
    let _ = write!(feed, "{value:?}");
    feed.0.finish()
}

/// The read to fold of `arrived` (a read and its fingerprint): none when it
/// matches `last`, the last one folded, unless a change is `pending` (a read
/// is what settles it). Records the fingerprint of what it lets through.
fn to_fold<T>(arrived: Option<(T, u64)>, last: &mut Option<u64>, pending: bool) -> Option<T> {
    let (read, print) = arrived?;
    if *last == Some(print) && !pending {
        return None;
    }
    *last = Some(print);
    Some(read)
}

/// The rows column `col` shows under its cards.
fn column_rows(col: &IssueColumn, model: &shelbi_app::IssuesModel) -> Vec<Item> {
    board_list::trailing(
        col.cards.is_empty(),
        col.category == shelbi_core::StatusCategory::Done,
        board_list::History::of(model),
        model.has_more_done,
    )
}

/// Make `card` (row `ri` of column `ci`, the dragged card's own column) a
/// reorder target: hovering it marks the edge the dragged card lands on (above
/// when dragging up from row `from`, below when dragging down) and a drop
/// takes its place.
fn reorder_target(
    card: gpui::Stateful<gpui::Div>,
    target: &IssueCard,
    ci: usize,
    ri: usize,
    from: usize,
    theme: &Theme,
    cx: &mut Context<IssuesView>,
) -> gpui::Stateful<gpui::Div> {
    let theme = *theme;
    let target_id = target.id.clone();
    card.drag_over::<CardDrag>(move |s, _, _, _| {
        let s = s.border_color(theme.focus_ring);
        if ri < from {
            s.border_t_4()
        } else if ri > from {
            s.border_b_4()
        } else {
            s
        }
    })
    .on_drop(cx.listener(move |this, drag: &CardDrag, window, cx| {
        let intents = this.state.drop_on_card(&drag.id, ci, &target_id);
        this.handle_drop(intents, window, cx);
    }))
}

/// A card's meta lines: the workflow badge and the branch, then its
/// dependencies when it has any. The badge is on every card, as Figma draws
/// it, even on a one-workflow board (where the TUI leaves it off, see
/// `IssuesModel::show_workflow_badges`). The assignee isn't on the card, as
/// in Figma: the detail and the workspace filter carry it. On a shared remote
/// tracker a card that isn't the user's leads with whose it is (`@alice`,
/// `unassigned`), since Shelbi won't start it without an explicit take; one
/// that starting assigns to the user reads `claim on start`.
fn card_meta(card: &IssueCard, theme: &Theme) -> impl IntoElement {
    let owner = card
        .tracker_owner
        .as_ref()
        .filter(|o| !o.is_mine())
        .map(|o| o.label());
    let deps = (!card.depends_on.is_empty()).then(|| {
        let list = card
            .depends_on
            .iter()
            .map(|d| d.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let label = if card.blocked { "blocked by" } else { "depends on" };
        format!("{label} {list}")
    });
    div()
        .flex()
        .flex_col()
        .gap_1()
        .type_style(Type::XSmall)
        .text_color(theme.muted)
        .child(
            div()
                .flex()
                .flex_row()
                .gap_1()
                .items_center()
                .overflow_hidden()
                .when_some(owner, |d, o| d.child(div().flex_none().text_color(theme.text_loud).child(o)))
                .when_some(card.tracker_tag(), |d, (backend, id)| d.child(tracker_tag(backend, id, theme)))
                .child(workflow_badge(card.workflow_name.clone(), theme))
                .when_some(card.branch.clone(), |d, b| d.child(div().min_w_0().truncate().child(b))),
        )
        .when_some(deps, |d, deps| d.child(div().truncate().child(deps)))
}

/// A tracked card's mark (`Plans/tracker-per-workflow.md` [D16], U5): the
/// tracker's logo at 12pt and the issue's identifier (`ENG-482`, `#123`). A
/// local card has none.
fn tracker_tag(backend: shelbi_core::IssueTrackerBackend, id: String, theme: &Theme) -> gpui::Div {
    let logo = match backend {
        shelbi_core::IssueTrackerBackend::Github => Some(icons::GITHUB),
        shelbi_core::IssueTrackerBackend::Linear => Some(icons::LINEAR),
        shelbi_core::IssueTrackerBackend::Jira | shelbi_core::IssueTrackerBackend::FileSystem => None,
    };
    div()
        .debug_selector(move || format!("card-tracker-{}", backend.as_str()))
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(3.0))
        .when_some(logo, |d, logo| d.child(heroicon(logo).size(px(TRACKER_MARK)).text_color(theme.icon)))
        .child(div().text_color(theme.form_text).child(id))
}

/// The tracker logo on a card's meta line.
const TRACKER_MARK: f32 = 11.0;

/// Figma's Workflow badge: the workflow's name, X-Small, on
/// `theme.workflow_badge_bg` with 2px corners. It sits on a card, so on the
/// glass it is the badge's tint over the card's ([`Theme::fill_on`]).
fn workflow_badge(name: String, theme: &Theme) -> gpui::Div {
    div()
        .flex_none()
        .px_1()
        .rounded(px(2.0))
        .bg(theme.fill_on(theme.workflow_badge, theme.card))
        .text_color(theme.workflow_badge_text)
        .child(name)
}

/// A legal drop target under a dragged card: the overlay fill and the focus
/// ring's color drawn as a 1px ring just inside it (no border, so nothing
/// moves). The ring is an inset shadow, painted over the fill: a drop shadow
/// is a filled box under the element and would show through the
/// translucent overlay fill as a solid block of the ring's color.
fn drop_highlight(s: gpui::StyleRefinement, theme: &Theme) -> gpui::StyleRefinement {
    s.bg(theme.background).shadow(vec![gpui::BoxShadow {
        color: theme.focus_ring,
        offset: gpui::point(px(0.0), px(0.0)),
        blur_radius: px(0.0),
        spread_radius: px(1.0),
        inset: true,
    }])
}

/// The Done column's row when its first history read failed.
const HISTORY_FAILED: &str = "Couldn't load history";

fn muted_row(theme: &Theme, text: &'static str) -> gpui::Div {
    div().px_2().py_1().type_style(Type::XSmall).text_color(theme.muted).child(text)
}

/// What the Done column says of a history it couldn't read, with the Retry
/// that reads it again now (the refresh cadence re-reads it anyway) when
/// `retry` offers one.
fn history_row(
    selector: &'static str,
    text: String,
    retry: bool,
    theme: &Theme,
    cx: &mut Context<IssuesView>,
) -> gpui::Div {
    div()
        .debug_selector(move || selector.into())
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .type_style(Type::XSmall)
        .child(div().text_color(theme.muted).child(text))
        .when(retry, |row| {
            row.child(
                div()
                    .id("history-retry")
                    .debug_selector(|| "history-retry".into())
                    .text_color(theme.link)
                    .hover(|s| s.text_color(theme.link_hover))
                    .cursor_pointer()
                    .child("Retry")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.retry_history();
                        cx.notify();
                    })),
            )
        })
}

/// A menu or popover: Taskpage's raised surface with its ring and shadow.
pub(super) fn panel(theme: &Theme) -> gpui::Div {
    style::popover(div().flex().flex_col().py_2(), theme)
}

pub(super) fn panel_title(theme: &Theme, title: &str) -> impl IntoElement {
    style::heading(title.to_string(), theme).flex_none().px_3().pt_1().pb_2()
}

fn option_row(theme: &Theme, selected: bool, label: String, count: Option<usize>) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .flex_none()
        .justify_between()
        .mx_1()
        .px_2()
        .py_1()
        .rounded_lg()
        .cursor_pointer()
        .when(selected, |d| d.bg(theme.row_selected).text_color(theme.text_loud))
        .when(!selected, |d| d.hover(|s| s.bg(theme.background)))
        .child(label)
        .when_some(count, |d, n| d.child(div().text_color(theme.muted).child(n.to_string())))
}

/// A full-size layer over the board that swallows clicks and closes the
/// overlay when clicked outside its panel.
pub(super) fn backdrop(theme: &Theme, cx: &mut Context<IssuesView>) -> gpui::Stateful<gpui::Div> {
    let dim: Hsla = theme.scrim;
    div()
        .id("backdrop")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .flex_col()
        .rounded(px(crate::theme::card::RADIUS))
        .bg(dim)
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            if !this.editor_focused(cx) {
                this.state.close_overlay();
                this.needs_focus = true;
                cx.notify();
            }
        }))
}

/// Center `child` in `layer`; the child swallows clicks so they don't reach
/// the backdrop.
pub(super) fn centered(
    layer: gpui::Stateful<gpui::Div>,
    child: gpui::Div,
) -> gpui::Stateful<gpui::Div> {
    layer.items_center().justify_center().child(
        child
            .id("overlay-panel")
            .max_h(relative(0.9))
            .on_click(|_, _, cx: &mut App| cx.stop_propagation()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::column_swap::SLIDE;
    use shelbi_app::issue_edit::SaveStatus;

    #[test]
    fn a_read_like_the_last_is_not_folded_unless_a_change_is_in_flight() {
        let mut last = None;
        assert_eq!(to_fold(Some(("a", 1)), &mut last, false), Some("a"), "the first read");
        assert_eq!(last, Some(1));
        assert_eq!(to_fold(Some(("a", 1)), &mut last, false), None, "the same board again");
        assert_eq!(to_fold(Some(("a", 1)), &mut last, true), Some("a"), "it may settle a change");
        assert_eq!(to_fold(Some(("b", 2)), &mut last, false), Some("b"), "the board changed");
        assert_eq!(to_fold::<&str>(None, &mut last, true), None, "nothing arrived");
        assert_eq!(last, Some(2));
        // A persisted filter clears it: the next read is folded either way.
        let mut cleared = None;
        assert_eq!(to_fold(Some(("b", 2)), &mut cleared, false), Some("b"));
    }

    /// The board in a window of its own, with `tasks` loaded (its disk
    /// reads stopped, so nothing folds over them) and the toolbar drawn.
    fn open_board(cx: &mut gpui::TestAppContext, tasks: Vec<shelbi_state::IssueFile>) -> (Entity<IssuesView>, gpui::VisualTestContext) {
        open_board_sized(cx, tasks, None)
    }

    /// [`open_board`] in a window of `size` (the board fills it, as it does
    /// the main area).
    fn open_board_sized(
        cx: &mut gpui::TestAppContext,
        tasks: Vec<shelbi_state::IssueFile>,
        size: Option<gpui::Size<gpui::Pixels>>,
    ) -> (Entity<IssuesView>, gpui::VisualTestContext) {
        use crate::views::board_state::tests::read;
        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let options = gpui::WindowOptions {
            window_bounds: size.map(|size| gpui::WindowBounds::Windowed(gpui::Bounds::new(gpui::Point::default(), size))),
            ..Default::default()
        };
        let handle = cx.update(|cx| {
            cx.open_window(options, |_, cx| {
                cx.new(|cx| IssuesView::new(&shelbi_orchestrator::source::local_handle("dt-search-clear-test"), cx))
            })
            .unwrap()
        });
        let mut vcx = gpui::VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        view.update(&mut vcx, |v, cx| {
            v.stop_workers();
            v.state.apply_reads(Some(read(tasks)), Some(Err("history read failed".into())));
            cx.notify();
        });
        vcx.update(|window, cx| window.draw(cx).clear(cx));
        vcx.run_until_parked();
        (view, vcx)
    }

    fn drawn(cx: &mut gpui::VisualTestContext, selector: &'static str) -> bool {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.debug_bounds(selector).is_some()
    }

    fn click(cx: &mut gpui::VisualTestContext, selector: &'static str) {
        assert!(drawn(cx, selector), "{selector} is drawn");
        let at = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_click(at, gpui::Modifiers::none());
        cx.run_until_parked();
    }

    fn cards(view: &Entity<IssuesView>, cx: &mut gpui::VisualTestContext) -> usize {
        view.read_with(cx, |v, _| v.state.model().columns.iter().map(|c| c.cards.len()).sum())
    }

    fn search_focused(view: &Entity<IssuesView>, cx: &mut gpui::VisualTestContext) -> bool {
        let view = view.clone();
        cx.update(|window, cx| view.read(cx).search_focused(window, cx))
    }

    /// An old history the tracker couldn't be read to replace: the cards stay,
    /// under a note whose Retry reads the tracker again.
    #[gpui::test]
    fn an_old_history_keeps_its_cards_under_a_note_with_retry(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        let page = |stale: Option<shelbi_state::StaleHistory>| ClosedPage {
            issues: vec![issue("D-1", "done")],
            next_cursor: None,
            stale,
        };
        // Wide enough that the done column is on screen, and with a card of the
        // open read's own in it (an empty column folds away).
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo"), issue("B", "done")], Some(gpui::size(px(2000.0), px(900.0))));
        assert!(drawn(&mut cx, "history-failed"), "nothing saved, and the read failed");
        assert!(!drawn(&mut cx, "history-stale"));

        let old = page(Some(shelbi_state::StaleHistory {
            fetched_at: chrono::Utc::now() - chrono::Duration::minutes(27),
            error: "no `gh`".into(),
            retrying: false,
        }));
        view.update(&mut cx, |v, cx| {
            v.fold_reads(None, Some((Ok(old), 1)));
            cx.notify();
        });
        assert!(drawn(&mut cx, "history-stale"));
        assert!(!drawn(&mut cx, "history-failed"));
        assert!(view.read_with(&cx, |v, _| v.state.model().card("D-1").is_some()));

        click(&mut cx, "history-retry");
        view.read_with(&cx, |v, _| {
            assert!(v.history_retry.load(Ordering::Relaxed), "the next read is the Retry");
            assert!(v.state.model().done_stale.as_ref().is_some_and(|s| s.retrying), "it says so at once");
        });
        assert!(drawn(&mut cx, "history-stale") && !drawn(&mut cx, "history-retry"));

        view.update(&mut cx, |v, cx| {
            v.fold_reads(None, Some((Ok(page(None)), 2)));
            cx.notify();
        });
        assert!(!drawn(&mut cx, "history-stale"), "the refresh landed");
    }

    /// "Load more" through the view's own folds: its answer on the done
    /// channel, then a refresher read that differs from the last one (so it's
    /// folded), which is the read that used to rewind the cursor.
    #[gpui::test]
    fn loaded_history_survives_the_views_next_refresh(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        let page = |id: &str, title: &str, next: &str| ClosedPage {
            issues: vec![{
                let mut card = issue(id, "done");
                card.task.title = title.into();
                card
            }],
            next_cursor: Some(next.into()),
            stale: None,
        };
        let (view, mut cx) = open_board(cx, vec![issue("A", "todo")]);
        view.update(&mut cx, |v, cx| {
            v.fold_reads(None, Some((Ok(page("D-1", "first", "p2")), 1)));
            let request = v.state.begin_more().expect("a next page");
            assert_eq!(request.cursor, "p2");
            v.done_tx.send(Done::More(request, Ok(page("D-2", "second", "p3")))).unwrap();
            v.tick(cx);
            assert!(v.state.model().card("D-2").is_some());
            assert!(!v.state.input().closed.fetching());

            assert!(v.fold_reads(None, Some((Ok(page("D-1", "edited", "p2")), 2))));

            assert_eq!(v.state.model().card("D-1").unwrap().title, "edited");
            assert!(v.state.model().card("D-2").is_some(), "the loaded page stays");
            assert_eq!(v.state.begin_more().expect("a next page").cursor, "p3");
        });
    }

    #[gpui::test]
    fn the_clear_button_shows_with_a_query_and_clears_it(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        let mut tasks = vec![issue("A", "todo"), issue("B", "todo"), issue("C", "in-progress")];
        tasks[0].task.title = "Sidebar collapse".into();
        let (view, mut cx) = open_board(cx, tasks);
        assert!(!drawn(&mut cx, "board-search-clear"), "hidden while the box is empty");
        click(&mut cx, "board-search");
        assert!(search_focused(&view, &mut cx));
        assert!(!drawn(&mut cx, "board-search-clear"), "focus alone doesn't show it");

        cx.simulate_keystrokes("s i d e");
        assert_eq!(view.read_with(&cx, |v, _| v.state.search().to_string()), "side");
        assert_eq!(cards(&view, &mut cx), 1);
        assert!(drawn(&mut cx, "board-search-clear"), "shown with a query");
        // The text area ends before the button, inside the box.
        let field = cx.debug_bounds("board-search-field").unwrap();
        let clear = cx.debug_bounds("board-search-clear").unwrap();
        let bx = cx.debug_bounds("board-search").unwrap();
        assert!(field.right() <= clear.left(), "{field:?} runs under {clear:?}");
        assert!(clear.right() <= bx.right() && clear.top() >= bx.top() && clear.bottom() <= bx.bottom());

        click(&mut cx, "board-search-clear");
        assert_eq!(view.read_with(&cx, |v, _| v.state.search().to_string()), "");
        let value = view.read_with(&cx, |v, cx| v.search_input.as_ref().unwrap().read(cx).value().to_string());
        assert_eq!(value, "", "the field is emptied too");
        assert_eq!(cards(&view, &mut cx), 3, "every card is back");
        assert!(!drawn(&mut cx, "board-search-clear"), "hidden again");
        assert!(search_focused(&view, &mut cx), "the keyboard stays in the field");
        cx.simulate_keystrokes("b");
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |v, _| v.state.search().to_string()), "b", "ready for the next search");
    }

    #[gpui::test]
    fn a_filter_chip_shows_a_chevron_and_anchors_its_menu(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        let (view, mut cx) = open_board(cx, vec![issue("A", "todo")]);
        for (chip, label, right) in [
            ("workflow-chip", "workflow-chip-label", "workflow-chip-right"),
            ("workspace-chip", "workspace-chip-label", "workspace-chip-right"),
        ] {
            assert!(drawn(&mut cx, right), "{chip} has a chevron");
            let bx = cx.debug_bounds(chip).unwrap();
            let label = cx.debug_bounds(label).unwrap();
            let chevron = cx.debug_bounds(right).unwrap();
            assert!(label.right() <= chevron.left(), "{label:?} runs under {chevron:?}");
            assert!(chevron.left() < bx.right() && chevron.top() >= bx.top() && chevron.bottom() <= bx.bottom());
        }

        click(&mut cx, "workflow-chip");
        assert!(view.read_with(&cx, |v, _| matches!(v.state.mode, Mode::WorkflowDropdown { .. })));
        assert!(drawn(&mut cx, "dropdown-panel"));
        let chip = cx.debug_bounds("workflow-chip").unwrap();
        let panel = cx.debug_bounds("dropdown-panel").unwrap();
        assert!(panel.top() >= chip.bottom(), "the menu opens under {chip:?}: {panel:?}");
        assert_eq!(panel.left(), chip.left(), "the menu lines up with its chip");
    }

    #[gpui::test]
    fn a_filter_menu_closes_on_a_second_click_or_a_click_outside(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, wide_board(), Some(gpui::size(px(1160.0), px(1024.0))));
        let mode = |cx: &gpui::VisualTestContext| view.read_with(cx, |v, _| v.state.mode.clone());
        for chip in ["workflow-chip", "workspace-chip"] {
            let open = |m: &Mode| matches!(m, Mode::WorkflowDropdown { .. } | Mode::WorkspaceDropdown { .. });
            click(&mut cx, chip);
            assert!(open(&mode(&cx)) && drawn(&mut cx, "dropdown-panel"), "{chip} opens its menu");
            // Its chip again toggles it closed (not closed and reopened).
            click(&mut cx, chip);
            assert_eq!(mode(&cx), Mode::Board, "{chip} closes its menu");
            assert!(!drawn(&mut cx, "dropdown-panel"));
            // A click outside closes it and does nothing else: the card
            // under it doesn't open.
            click(&mut cx, chip);
            assert!(open(&mode(&cx)));
            let (panel, card) = (bounds(&mut cx, "dropdown-panel"), bounds(&mut cx, "card-T3"));
            assert!(!panel.intersects(&card), "card-T3 {card:?} is clear of the menu {panel:?}");
            click(&mut cx, "card-T3");
            assert_eq!(mode(&cx), Mode::Board, "a click on the board closes {chip}'s menu");
            assert_eq!(pane_id(&view, &cx), None, "and doesn't open the card");
            assert!(!drawn(&mut cx, "dropdown-panel"));
            // The other chip: closed first, so the click doesn't open it.
            click(&mut cx, chip);
            let other = if chip == "workflow-chip" { "workspace-chip" } else { "workflow-chip" };
            click(&mut cx, other);
            assert_eq!(mode(&cx), Mode::Board, "a click on {other} only closes {chip}'s menu");
            // Closed, the board takes clicks again.
            click(&mut cx, "card-T3");
            assert_eq!(pane_id(&view, &cx).as_deref(), Some("T3"));
            cx.simulate_keystrokes("escape");
            assert_eq!(pane_id(&view, &cx), None);
        }
    }


    // ---- the header's ⋮ menu (`tracker-connect`) ----------------------------

    /// Its own rows; the menu itself is the window's (`app_pane_menu_tests`).
    #[gpui::test]
    fn the_header_menu_connects_a_tracker_or_opens_settings(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        let (view, mut cx) = open_board(cx, vec![issue("T1", "todo")]);
        let events = record(&view, &mut cx);
        let settings = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = settings.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, ev: &IssuesEvent, _| {
                if let IssuesEvent::OpenSettings(page) = ev {
                    sink.borrow_mut().push(*page);
                }
            })
            .detach()
        });
        let items = |cx: &mut gpui::VisualTestContext| view.update(cx, |v, cx| v.menu_items(cx));
        let ids = |rows: &[MenuEntry]| rows.iter().map(|r| r.id().to_string()).collect::<Vec<_>>();
        let rows = items(&mut cx);
        assert_eq!(ids(&rows), ["board-menu-connect-tracker", "board-menu-settings"], "Connect comes first");
        cx.update(|window, cx| rows[0].choose(window, cx));
        assert_eq!(events.borrow().as_slice(), [CommandKind::ConnectTracker]);
        cx.update(|window, cx| rows[1].choose(window, cx));
        assert_eq!(settings.borrow().as_slice(), [shelbi_app::settings::SettingsPage::Issues]);

        // A connected board's menu has only Settings.
        view.update(&mut cx, |v, cx| {
            let mut r = crate::views::board_state::tests::read(vec![issue("T1", "todo")]);
            r.project.as_mut().unwrap().tracker = shelbi_core::IssueTrackerBackend::Github;
            v.state.apply_reads(Some(r), None);
            cx.notify();
        });
        assert_eq!(ids(&items(&mut cx)), ["board-menu-settings"]);
    }

    // ---- the task pane (`dt-floating-task-pane`) ---------------------------

    /// A card in each of the default workflow's columns, more than a 1160pt
    /// board shows at once, so it scrolls sideways.
    fn wide_board() -> Vec<shelbi_state::IssueFile> {
        use crate::views::board_state::tests::issue;
        ["backlog", "todo", "in-progress", "review", "done", "canceled"]
            .iter()
            .enumerate()
            .map(|(i, status)| issue(&format!("T{i}"), status))
            .collect()
    }

    fn bounds(cx: &mut gpui::VisualTestContext, selector: &'static str) -> gpui::Bounds<gpui::Pixels> {
        assert!(drawn(cx, selector), "{selector} is drawn");
        cx.debug_bounds(selector).unwrap()
    }

    fn pane_id(view: &Entity<IssuesView>, cx: &gpui::VisualTestContext) -> Option<String> {
        view.read_with(cx, |v, _| v.state.detail_id().map(str::to_string))
    }

    fn board_focused(view: &Entity<IssuesView>, cx: &mut gpui::VisualTestContext) -> bool {
        let view = view.clone();
        cx.update(|window, cx| view.read(cx).focus.is_focused(window))
    }

    /// Every `IssuesEvent` the view emits from here on.
    fn record(view: &Entity<IssuesView>, cx: &mut gpui::VisualTestContext) -> std::rc::Rc<std::cell::RefCell<Vec<CommandKind>>> {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(view, move |_, ev: &IssuesEvent, _| {
                if let IssuesEvent::Command(kind) = ev {
                    sink.borrow_mut().push(kind.clone());
                }
            })
            .detach()
        });
        events
    }

    #[gpui::test]
    fn the_pane_floats_at_its_insets_and_leaves_the_board_as_it_was(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        // The main area of the 1440 x 1024 frame, beside its 280pt sidebar.
        let (view, mut cx) = open_board_sized(cx, wide_board(), Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| {
            v.board_scroll.handle.set_offset(gpui::point(px(-120.0), px(0.0)));
            cx.notify();
        });
        let columns = bounds(&mut cx, "board-columns");
        let offset = view.read_with(&cx, |v, _| v.board_scroll.handle.offset());
        assert_eq!(offset.x, px(-120.0), "the board scrolls sideways");
        let selected = view.read_with(&cx, |v, _| (v.state.selected_column, v.state.selected_row));

        click(&mut cx, "card-T2");
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("T2"));
        let pane = bounds(&mut cx, "task-pane");
        // 640 x 1008, 8pt from the top, right and bottom: x 792 in the
        // frame's window, 512 in its main area.
        assert_eq!(pane, gpui::Bounds::new(gpui::point(px(512.0), px(8.0)), gpui::size(px(640.0), px(1008.0))));
        assert_eq!(bounds(&mut cx, "board-columns"), columns, "the board keeps its width and place");
        assert_eq!(view.read_with(&cx, |v, _| v.board_scroll.handle.offset()), offset, "no auto-scroll");
        assert!(!drawn(&mut cx, "backdrop"), "no scrim over the board");
        let now = view.read_with(&cx, |v, _| (v.state.selected_column, v.state.selected_row));
        assert_ne!(now, selected, "the clicked card is selected");

        // Closing it leaves the board where it was too.
        click(&mut cx, "pane-close");
        assert!(!drawn(&mut cx, "task-pane"));
        assert_eq!(bounds(&mut cx, "board-columns"), columns);
        assert_eq!(view.read_with(&cx, |v, _| v.board_scroll.handle.offset()), offset);
        assert_eq!(view.read_with(&cx, |v, _| (v.state.selected_column, v.state.selected_row)), now);
        assert!(board_focused(&view, &mut cx), "the keys are back on the board");
    }

    #[gpui::test]
    fn the_pane_floats_over_the_board_not_beside_it(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, wide_board(), Some(gpui::size(px(1160.0), px(1024.0))));
        // A translucent window, where the board used to stop at the pane's
        // left edge and leave the glass in its margins.
        cx.update(|_, cx| {
            let glass = cx.global::<Theme>().with_opacity(0.85);
            cx.set_global(glass);
        });
        let main = gpui::Bounds::new(gpui::point(px(0.0), px(0.0)), gpui::size(px(1160.0), px(1024.0)));
        let board = bounds(&mut cx, "board-content");
        assert_eq!(board, main, "the board fills the view with the pane closed");

        click(&mut cx, "card-T2");
        let pane = bounds(&mut cx, "task-pane");
        assert_eq!(bounds(&mut cx, "board-content"), board, "the board keeps its full width under the pane");
        // The pane lies on the board, 8pt in from its top, right and bottom,
        // so the board shows all around it but on the left.
        let edge = px(crate::views::floating_pane::EDGE);
        assert_eq!(pane.top() - board.top(), edge);
        assert_eq!(board.right() - pane.right(), edge);
        assert_eq!(board.bottom() - pane.bottom(), edge);
        assert!(pane.left() > board.left(), "{pane:?} over {board:?}");
        assert!(bounds(&mut cx, "board-columns").right() > pane.left(), "columns run on under the pane");

        // The board still scrolls sideways under it.
        let at = gpui::point(board.left() + px(40.0), board.center().y);
        cx.simulate_mouse_move(at, None, gpui::Modifiers::none());
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: at,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(-200.0), px(0.0))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let offset = view.read_with(&cx, |v, _| v.board_scroll.handle.offset());
        assert!(offset.x < px(0.0), "the board scrolled: {offset:?}");
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("T2"), "and the pane stays");
    }

    #[gpui::test]
    fn a_narrow_window_narrows_the_pane_inside_its_insets(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo")], Some(gpui::size(px(600.0), px(500.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let pane = bounds(&mut cx, "task-pane");
        assert_eq!(pane, gpui::Bounds::new(gpui::point(px(8.0), px(8.0)), gpui::size(px(584.0), px(484.0))));
        // The scroll inside it clips to it: nothing runs past its edges.
        let scroll = bounds(&mut cx, "pane-scroll");
        assert!(scroll.right() <= pane.right() && scroll.bottom() <= pane.bottom(), "{scroll:?} in {pane:?}");
        let title = bounds(&mut cx, "pane-title");
        assert!(title.right() <= pane.right(), "a long title wraps inside: {title:?}");
    }

    #[gpui::test]
    fn the_pane_slides_in_from_the_right(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        // Its left edge at the window's right edge: all of it is out of sight.
        let first = bounds(&mut cx, "task-pane");
        assert_eq!(first.left(), px(1160.0), "it starts past the window's edge: {first:?}");
        cx.executor().advance_clock(SLIDE / 2);
        let mid = bounds(&mut cx, "task-pane");
        assert!(mid.left() > px(512.0) && mid.left() < first.left(), "{mid:?} between {first:?} and its place");
        cx.executor().advance_clock(SLIDE / 2);
        let settled = bounds(&mut cx, "task-pane");
        assert_eq!(settled.left(), px(512.0), "and lands 8pt in from the right");
        assert_eq!(settled.top(), first.top(), "sliding, not dropping");
    }

    #[gpui::test]
    fn closing_slides_the_pane_back_out_then_drops_it(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        assert!(drawn(&mut cx, "task-pane"));
        cx.executor().advance_clock(SLIDE);
        let open = bounds(&mut cx, "task-pane");

        click(&mut cx, "pane-close");
        assert_eq!(pane_id(&view, &cx), None, "closed at once");
        assert!(board_focused(&view, &mut cx), "the keys are back on the board");
        // Still drawn, starting back out from where it stood.
        let leaving = bounds(&mut cx, "task-pane-closing");
        assert!(!drawn(&mut cx, "task-pane"));
        assert_eq!(leaving.left(), open.left(), "{leaving:?} from {open:?}");
        assert_eq!(leaving.top(), open.top(), "sliding, not dropping");
        // On its way.
        cx.executor().advance_clock(SLIDE / 2);
        let mid = bounds(&mut cx, "task-pane-closing");
        assert!(mid.left() > open.left() && mid.left() < px(1160.0), "{mid:?} from {open:?}");
        assert_eq!(mid.top(), open.top(), "sliding, not dropping");
        // The slide ends past the window's right edge, the way it came in:
        // a moment before it ends, it's all but there.
        let moment = Duration::from_micros(100);
        cx.executor().advance_clock(SLIDE / 2 - moment);
        let out = bounds(&mut cx, "task-pane-closing");
        assert!(out.left() > px(1156.0) && out.left() <= px(1160.0), "{out:?}");

        // Then it's gone: nothing of it is drawn, and it takes no clicks.
        cx.executor().advance_clock(moment);
        cx.run_until_parked();
        assert!(!drawn(&mut cx, "task-pane-closing"));
        assert!(!drawn(&mut cx, "pane-close"));
        assert!(view.read_with(&cx, |v, _| !v.pane_closing()));
    }

    #[gpui::test]
    fn the_pane_shows_the_pr_with_its_state_and_ci(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        use shelbi_core::{IssuePr, PrCi, PrState};
        let mut with_pr = issue("A", "todo");
        with_pr.task.pr = Some(IssuePr {
            state: Some(PrState::Open),
            ci: Some(PrCi::Passing),
            ..IssuePr::new(2137, Some("https://github.com/o/r/pull/2137".into()))
        });
        let mut bare = issue("B", "todo");
        bare.task.pr = Some(IssuePr::new(7, None));
        let (view, mut cx) = open_board_sized(
            cx,
            vec![with_pr, bare, issue("C", "todo")],
            Some(gpui::size(px(1160.0), px(1024.0))),
        );
        click(&mut cx, "card-A");
        assert!(drawn(&mut cx, "pr-link"));
        assert!(drawn(&mut cx, "pr-state"));
        assert!(drawn(&mut cx, "pr-ci"));
        // A click on the link keeps the pane: the browser takes over.
        click(&mut cx, "pr-link");
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("A"));

        // A bare number, nothing known about it: just the number.
        click(&mut cx, "card-B");
        assert!(drawn(&mut cx, "pr-link"));
        assert!(!drawn(&mut cx, "pr-state"));
        assert!(!drawn(&mut cx, "pr-ci"));

        // No PR, no row.
        click(&mut cx, "card-C");
        assert!(!drawn(&mut cx, "pr-link"));
    }

    #[gpui::test]
    fn every_close_slides_out_and_a_new_pane_shows_without_waiting(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        let (view, mut cx) =
            open_board_sized(cx, vec![issue("A", "todo"), issue("B", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        click(&mut cx, "card-A");
        assert!(drawn(&mut cx, "task-pane"));
        // Esc closes through the same slide as Close.
        cx.simulate_keystrokes("escape");
        assert_eq!(pane_id(&view, &cx), None);
        assert!(drawn(&mut cx, "task-pane-closing"), "Esc slides it out");
        // Another task mid-slide shows at once, and the closing pane goes.
        click(&mut cx, "card-B");
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("B"));
        assert!(drawn(&mut cx, "task-pane"));
        assert!(!drawn(&mut cx, "task-pane-closing"), "the old slide is dropped");
        // The old slide's end leaves the new pane alone.
        cx.executor().advance_clock(SLIDE);
        cx.run_until_parked();
        assert!(drawn(&mut cx, "task-pane"));
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("B"));

        // With Reduce Motion a closed pane goes at once, as it opens in place.
        cx.update(|_, cx| cx.set_reduce_motion(true));
        click(&mut cx, "pane-close");
        assert!(!drawn(&mut cx, "task-pane-closing"));
        assert!(!drawn(&mut cx, "task-pane"));
    }

    // ---- resizing the pane (`dt-task-pane-resize`) -------------------------

    /// Every width the view sent the window to save.
    fn saved_widths(view: &Entity<IssuesView>, cx: &mut gpui::VisualTestContext) -> std::rc::Rc<std::cell::RefCell<Vec<f32>>> {
        let widths = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = widths.clone();
        cx.update(|_, cx| {
            cx.subscribe(view, move |_, ev: &IssuesEvent, _| {
                if let IssuesEvent::PaneWidth(w) = ev {
                    sink.borrow_mut().push(*w);
                }
            })
            .detach()
        });
        widths
    }

    /// Press the pane's left edge, move by each of `dxs` from the press (to
    /// no further left than the window's edge), and let go at the last.
    fn drag_edge(cx: &mut gpui::VisualTestContext, dxs: &[f32]) {
        let edge = bounds(cx, "task-pane-resize").center();
        let at = |dx: f32| gpui::point((edge.x + px(dx)).max(px(0.0)), edge.y);
        cx.simulate_mouse_down(edge, gpui::MouseButton::Left, gpui::Modifiers::none());
        for &dx in dxs {
            cx.simulate_mouse_move(at(dx), Some(gpui::MouseButton::Left), gpui::Modifiers::none());
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        let last = at(*dxs.last().unwrap());
        cx.simulate_mouse_up(last, gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_panes_left_edge_is_its_resize_handle(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let pane = bounds(&mut cx, "task-pane");
        let edge = bounds(&mut cx, "task-pane-resize");
        // The sidebar edge's 5pt grab room, down the pane's whole left edge.
        assert_eq!(edge, gpui::Bounds::new(pane.origin, gpui::size(px(crate::app::RESIZE_GRAB), pane.size.height)));
    }

    #[gpui::test]
    fn dragging_the_edge_resizes_the_pane_live_within_its_limits(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        use crate::views::pane_width::{BOARD_KEEP, MIN_W};
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let saved = saved_widths(&view, &mut cx);
        let right = bounds(&mut cx, "task-pane").right();
        let title = bounds(&mut cx, "pane-title");

        // Left widens it, live: the pane follows each move, its right edge
        // fixed, and the text reflows to the new width.
        let edge = bounds(&mut cx, "task-pane-resize").center();
        let to = gpui::point(edge.x - px(160.0), edge.y);
        cx.simulate_mouse_down(edge, gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_move(to, Some(gpui::MouseButton::Left), gpui::Modifiers::none());
        let pane = bounds(&mut cx, "task-pane");
        assert_eq!((pane.size.width, pane.right()), (px(800.0), right), "mid-drag");
        assert!(bounds(&mut cx, "pane-title").size.width > title.size.width, "the title reflows wider");
        assert!(drawn(&mut cx, "task-pane-resize"));
        assert!(saved.borrow().is_empty(), "nothing is saved mid-drag");
        cx.simulate_mouse_up(to, gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(*saved.borrow(), vec![800.0], "the window saves the width it ended on");
        assert_eq!(view.read_with(&cx, |v, _| v.pane_width()), 800.0);

        // Right narrows it, as far as the minimum; the pointer past it, over
        // the pane, changes nothing more.
        drag_edge(&mut cx, &[300.0, 700.0]);
        assert_eq!(bounds(&mut cx, "task-pane").size.width, px(MIN_W));

        // Left, far over the board (out of the pane and its layer), as far
        // as leaves some of the board.
        drag_edge(&mut cx, &[-300.0, -2000.0]);
        let room = 1160.0 - 2.0 * crate::views::floating_pane::EDGE;
        assert_eq!(bounds(&mut cx, "task-pane").size.width, px(room - BOARD_KEEP));
        assert_eq!(*saved.borrow(), vec![800.0, MIN_W, room - BOARD_KEEP]);

        // A press and release in place saves nothing new: the edge never
        // jumps to the pointer.
        drag_edge(&mut cx, &[0.0]);
        assert_eq!(saved.borrow().len(), 3);
        // Closed mid-drag, the next pane takes no drag over from it.
        let edge = bounds(&mut cx, "task-pane-resize").center();
        cx.simulate_mouse_down(edge, gpui::MouseButton::Left, gpui::Modifiers::none());
        view.update(&mut cx, |v, cx| v.close_pane(cx));
        assert!(!drawn(&mut cx, "task-pane"));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let width = bounds(&mut cx, "task-pane").size.width;
        cx.simulate_mouse_move(gpui::point(px(100.0), edge.y), Some(gpui::MouseButton::Left), gpui::Modifiers::none());
        assert_eq!(bounds(&mut cx, "task-pane").size.width, width, "the pointer moves nothing");
        assert!(view.read_with(&cx, |v, _| !v.pane_frame.resizing()));
    }

    #[gpui::test]
    fn the_width_outlives_the_pane_and_a_narrow_window_only_borrows_it(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) =
            open_board_sized(cx, vec![issue("A", "todo"), issue("B", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| {
            v.set_pane_width(760.0, cx);
            v.open_task("A", cx);
        });
        assert_eq!(bounds(&mut cx, "task-pane").size.width, px(760.0), "the window's saved width");

        // Closed and opened again (on another task), it keeps the width.
        click(&mut cx, "pane-close");
        assert!(!drawn(&mut cx, "task-pane"));
        view.update(&mut cx, |v, cx| v.open_task("B", cx));
        assert_eq!(bounds(&mut cx, "task-pane").size.width, px(760.0));

        // A window too narrow for it fits the pane inside its insets...
        cx.simulate_resize(gpui::size(px(600.0), px(500.0)));
        let pane = bounds(&mut cx, "task-pane");
        assert_eq!(pane, gpui::Bounds::new(gpui::point(px(8.0), px(8.0)), gpui::size(px(584.0), px(484.0))));
        assert_eq!(view.read_with(&cx, |v, _| v.pane_width()), 760.0, "without forgetting the width");
        // ...and the width comes back when the window grows.
        cx.simulate_resize(gpui::size(px(1160.0), px(1024.0)));
        assert_eq!(bounds(&mut cx, "task-pane").size.width, px(760.0));
    }

    /// Whether the pane's properties stack under its title (and over the
    /// body), as at the default width.
    fn properties_stacked(cx: &mut gpui::VisualTestContext) -> bool {
        let (title, props, body) = (bounds(cx, "pane-title"), bounds(cx, "pane-properties"), bounds(cx, "pane-body"));
        let scroll = bounds(cx, "pane-scroll");
        !drawn(cx, "pane-side")
            && !drawn(cx, "pane-details")
            && props.top() >= title.bottom()
            && props.bottom() < body.top()
            && (props.left() - title.left()).abs() < px(0.5)
            && props.left() > scroll.left()
            && props.right() < scroll.right()
    }

    /// Whether the pane's properties are in the column beside its title and
    /// body: right of both, at the column's top (level with the title while
    /// the body's side is at its top), the column at its width flush with
    /// the pane's right edge.
    fn properties_beside(cx: &mut gpui::VisualTestContext) -> bool {
        use crate::views::floating_pane::INSET;
        use crate::views::pane_width::SIDE_W;
        let (title, props, body) = (bounds(cx, "pane-title"), bounds(cx, "pane-properties"), bounds(cx, "pane-body"));
        let (side, scroll, pane) = (bounds(cx, "pane-side"), bounds(cx, "pane-scroll"), bounds(cx, "task-pane"));
        side.size.width == px(SIDE_W)
            && side.right() == pane.right()
            && side.contains(&props.origin)
            && props.left() >= title.right()
            && props.left() >= body.right()
            && (props.top() - side.top() - px(INSET)).abs() < px(0.5)
            && side.top() == scroll.top()
            && scroll.right() == side.left()
            && body.top() > title.bottom()
    }

    #[gpui::test]
    fn the_default_width_keeps_the_properties_under_the_title(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        use crate::views::pane_width::{PaneLayout, DEFAULT_W};
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo")], Some(gpui::size(px(1440.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        assert_eq!(bounds(&mut cx, "task-pane").size.width, px(DEFAULT_W));
        assert_eq!(view.read_with(&cx, |v, _| v.pane_layout()), PaneLayout::Stacked);
        assert!(properties_stacked(&mut cx));
        // One scroll for all of it, the pane's full width under the Header.
        let (pane, scroll) = (bounds(&mut cx, "task-pane"), bounds(&mut cx, "pane-scroll"));
        assert_eq!((scroll.left(), scroll.right(), scroll.bottom()), (pane.left(), pane.right(), pane.bottom()));
    }

    #[gpui::test]
    fn a_wide_pane_puts_the_properties_beside_the_body_live(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        use crate::views::pane_width::SPLIT_W;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo")], Some(gpui::size(px(1440.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        assert!(properties_stacked(&mut cx));
        let title_top = bounds(&mut cx, "pane-title").top();

        // Dragged wider to the breakpoint: the switch is live, mid-drag.
        let edge = bounds(&mut cx, "task-pane-resize").center();
        let to = |w: f32| gpui::point(edge.x - px(w - 640.0), edge.y);
        cx.simulate_mouse_down(edge, gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_move(to(SPLIT_W - 1.0), Some(gpui::MouseButton::Left), gpui::Modifiers::none());
        assert_eq!(bounds(&mut cx, "task-pane").size.width, px(SPLIT_W - 1.0));
        assert!(properties_stacked(&mut cx), "a point short of it, still stacked");
        cx.simulate_mouse_move(to(SPLIT_W), Some(gpui::MouseButton::Left), gpui::Modifiers::none());
        assert_eq!(bounds(&mut cx, "task-pane").size.width, px(SPLIT_W));
        assert!(properties_beside(&mut cx), "at the breakpoint, beside");
        assert_eq!(bounds(&mut cx, "pane-title").top(), title_top, "the title stays where it was");
        assert!((bounds(&mut cx, "pane-properties").top() - title_top).abs() < px(0.5), "level with the title");
        cx.simulate_mouse_move(to(1000.0), Some(gpui::MouseButton::Left), gpui::Modifiers::none());
        assert!(properties_beside(&mut cx));
        // Back narrower, still in the same drag: stacked again.
        cx.simulate_mouse_move(to(800.0), Some(gpui::MouseButton::Left), gpui::Modifiers::none());
        assert!(properties_stacked(&mut cx));
        cx.simulate_mouse_move(to(1000.0), Some(gpui::MouseButton::Left), gpui::Modifiers::none());
        cx.simulate_mouse_up(to(1000.0), gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(properties_beside(&mut cx), "and it stays where the drag ended");

        // Every property the stacked layout shows, in the same order.
        for (upper, lower) in [("pane-status", "pane-workflow"), ("pane-workflow", "pane-priority")] {
            assert!(bounds(&mut cx, upper).bottom() <= bounds(&mut cx, lower).top(), "{upper} over {lower}");
        }
        assert!(bounds(&mut cx, "pane-priority").bottom() <= bounds(&mut cx, "pane-row-branch").top());
        let side = bounds(&mut cx, "pane-side");
        for value in ["pane-status", "pane-workflow", "pane-priority", "pane-row-branch"] {
            let b = bounds(&mut cx, value);
            assert!(side.contains(&b.origin) && b.right() <= side.right(), "{value} in the column: {b:?} in {side:?}");
        }
        // The dates stay under the body, as stacked.
        assert!(bounds(&mut cx, "pane-dates").top() >= bounds(&mut cx, "pane-body").bottom());
        assert!(bounds(&mut cx, "pane-scroll").contains(&bounds(&mut cx, "pane-dates").origin));

        // A window too narrow for the chosen width shrinks the pane, and
        // the shrunk pane stacks; the window grown back, it's beside again.
        cx.simulate_resize(gpui::size(px(800.0), px(1024.0)));
        assert!(bounds(&mut cx, "task-pane").size.width < px(SPLIT_W));
        assert!(properties_stacked(&mut cx));
        cx.simulate_resize(gpui::size(px(1440.0), px(1024.0)));
        assert!(properties_beside(&mut cx));
    }

    #[gpui::test]
    fn the_split_layout_keeps_the_pickers_and_the_keys(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        use crate::views::board_state::Property;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) =
            open_board_sized(cx, vec![issue("A", "todo"), issue("B", "todo")], Some(gpui::size(px(1440.0), px(1024.0))));
        let events = record(&view, &mut cx);
        view.update(&mut cx, |v, cx| {
            v.set_pane_width(960.0, cx);
            v.open_task("A", cx);
        });
        assert!(properties_beside(&mut cx));
        // Each picker opens under its value in the column.
        for (value, picker) in [("pane-status", "picker-status-0"), ("pane-workflow", "picker-workflow-0"), ("pane-priority", "picker-priority-0")] {
            click(&mut cx, value);
            assert!(drawn(&mut cx, picker), "{value} opens its picker");
            // Under it, from its left edge, or as near as the window's edge
            // lets a menu wider than the room right of it.
            let (at, menu) = (bounds(&mut cx, value), bounds(&mut cx, "property-picker"));
            let window = px(1440.0) - px(crate::views::floating_pane::EDGE);
            let from_left = (menu.left() - at.left()).abs() < px(1.0);
            let at_edge = menu.left() < at.left() && (menu.right() - window).abs() < px(1.0);
            assert!(menu.top() >= at.bottom() && (menu.top() - at.bottom()) < px(12.0), "{menu:?} under {value} {at:?}");
            assert!(from_left || at_edge, "{menu:?} under {value} {at:?}");
            click(&mut cx, value);
            assert!(!drawn(&mut cx, "property-picker"));
        }
        // A choice there is the same command.
        click(&mut cx, "pane-status");
        click(&mut cx, "picker-status-2");
        assert_eq!(*events.borrow(), vec![CommandKind::MoveIssue { id: "A".into(), to_status: "in-progress".into() }]);

        // Tab walks title → Status → Workflow → Priority → body, as stacked.
        cx.update(|window, _| window.activate_window());
        let (title, body) = editors(&view, &mut cx);
        cx.simulate_keystrokes("tab");
        assert!(title.read_with(&cx, |t, _| t.is_focused()));
        for property in [Property::Status, Property::Workflow, Property::Priority] {
            cx.simulate_keystrokes("tab");
            assert_eq!(view.read_with(&cx, |v, _| v.state.pane_focus()), Some(property));
        }
        cx.simulate_keystrokes("tab");
        assert!(body.read_with(&cx, |b, _| b.is_focused()));
        assert_eq!(view.read_with(&cx, |v, _| v.state.pane_focus()), None);
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(view.read_with(&cx, |v, _| v.state.pane_focus()), Some(Property::Priority));
    }

    /// Each shown property's row, label and value (`pane-row-<slug>`,
    /// `pane-label-<slug>`, `pane-value-<slug>`), top to bottom, from one
    /// draw.
    fn property_rows(
        cx: &mut gpui::VisualTestContext,
        slugs: &[&str],
    ) -> Vec<(String, [gpui::Bounds<gpui::Pixels>; 3])> {
        assert!(drawn(cx, "pane-properties"));
        slugs
            .iter()
            .map(|slug| {
                let mut at = |part: &str| {
                    let selector: &'static str = format!("pane-{part}-{slug}").leak();
                    cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn"))
                };
                (slug.to_string(), [at("row"), at("label"), at("value")])
            })
            .collect()
    }

    /// The frame's rows: each label in its 108pt column at the table's left,
    /// level with its value, which takes the rest of the width; 6pt between
    /// rows.
    fn assert_labels_beside(cx: &mut gpui::VisualTestContext, slugs: &[&str]) {
        use crate::views::floating_pane::LABEL_W;
        let props = bounds(cx, "pane-properties");
        let rows = property_rows(cx, slugs);
        for (slug, [row, label, value]) in &rows {
            assert!((label.left() - props.left()).abs() < px(0.5), "{slug}: the label at the left {label:?}");
            assert!((label.size.width - px(LABEL_W)).abs() < px(0.5), "{slug}: in its column {label:?}");
            assert!((label.center().y - value.center().y).abs() < px(1.0), "{slug}: level {label:?} {value:?}");
            assert_eq!(value.left(), label.right() + px(12.0), "{slug}: the value beside it");
            assert!((value.right() - props.right()).abs() < px(0.5), "{slug}: to the table's right {value:?}");
            assert!(row.size.height >= px(28.0) && row.size.height < px(29.0), "{slug}: one 28pt line {row:?}");
        }
        for pair in rows.windows(2) {
            let (upper, lower) = (&pair[0].1[0], &pair[1].1[0]);
            assert!((lower.top() - upper.bottom() - px(6.0)).abs() < px(0.5), "6pt apart: {pair:?}");
        }
    }

    /// The side column's rows: each label on its own line over its value,
    /// both the column's full content width, the label closer to its value
    /// than to the property over it.
    fn assert_labels_over(cx: &mut gpui::VisualTestContext, slugs: &[&str]) {
        use crate::views::floating_pane::{INSET, PROPERTY_OVER_GAP};
        use crate::views::pane_width::SIDE_W;
        let (props, side) = (bounds(cx, "pane-properties"), bounds(cx, "pane-side"));
        // The column's width, less its divider and insets.
        assert!((props.size.width - px(SIDE_W - 1.0 - 2.0 * INSET)).abs() < px(0.5), "{props:?} in {side:?}");
        let rows = property_rows(cx, slugs);
        for (slug, [_, label, value]) in &rows {
            assert!(label.bottom() <= value.top(), "{slug}: the label over its value {label:?} {value:?}");
            assert!((value.top() - label.bottom() - px(PROPERTY_OVER_GAP)).abs() < px(0.5), "{slug}: just over it");
            for b in [label, value] {
                assert!((b.left() - props.left()).abs() < px(0.5), "{slug}: {b:?} from the column's left");
                assert!((b.size.width - props.size.width).abs() < px(0.5), "{slug}: {b:?} the column's width");
            }
            assert!(value.size.height >= px(28.0), "{slug}: {value:?}");
        }
        for pair in rows.windows(2) {
            let (upper, lower) = (&pair[0].1[0], &pair[1].1[0]);
            let between = lower.top() - upper.bottom();
            assert!(between > px(PROPERTY_OVER_GAP) * 3.0, "properties further apart than a label and value: {pair:?}");
        }
    }

    #[gpui::test]
    fn the_side_column_puts_each_label_over_a_full_width_value(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        use shelbi_core::{IssuePr, PrCi, PrState};
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut a = issue("A", "todo");
        a.task.branch = Some("jlong/pane-responsive-props".into());
        a.task.depends_on = vec!["B".into()];
        a.task.pr = Some(IssuePr {
            state: Some(PrState::Merged),
            ci: Some(PrCi::Passing),
            ..IssuePr::new(2360, Some("https://github.com/o/r/pull/2360".into()))
        });
        let (view, mut cx) =
            open_board_sized(cx, vec![a, issue("B", "todo")], Some(gpui::size(px(1440.0), px(1024.0))));
        let slugs = ["status", "workflow", "priority", "branch", "deps", "pr"];
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        // At the default width, the frame's rows, as before.
        assert!(properties_stacked(&mut cx));
        assert_labels_beside(&mut cx, &slugs);
        // What the values need with the room the frame gives them.
        let natural = |cx: &mut gpui::VisualTestContext| {
            ["pane-branch", "pr-state", "pr-ci"].map(|s| bounds(cx, s).size.width)
        };
        let wanted = natural(&mut cx);

        // Wide: each label over its value, and nothing cut short.
        view.update(&mut cx, |v, cx| v.set_pane_width(1000.0, cx));
        assert!(properties_beside(&mut cx));
        assert_labels_over(&mut cx, &slugs);
        assert_eq!(natural(&mut cx), wanted, "the branch and the PR's state and CI keep their width");
        // The PR line wraps its CI under the number in the column's width.
        let (value, ci) = (bounds(&mut cx, "pane-value-pr"), bounds(&mut cx, "pr-ci"));
        assert!(value.contains(&ci.origin) && ci.right() <= value.right(), "{ci:?} in {value:?}");
        assert!(ci.bottom() <= value.bottom(), "{ci:?} in {value:?}");
        // The pickers' buttons still lead their values, under the labels.
        for slug in ["status", "workflow", "priority"] {
            let (rows, button) = (property_rows(&mut cx, &[slug]), bounds(&mut cx, format!("pane-{slug}").leak()));
            let [_, label, value] = rows[0].1;
            assert!(value.contains(&button.origin) && button.top() >= label.bottom(), "{slug}: {button:?}");
        }

        // And back to the frame's rows.
        view.update(&mut cx, |v, cx| v.set_pane_width(640.0, cx));
        assert!(properties_stacked(&mut cx));
        assert_labels_beside(&mut cx, &slugs);
    }

    #[gpui::test]
    fn a_reader_in_the_body_keeps_their_line_as_the_layout_switches(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut a = issue("A", "todo");
        a.body = (1..=200).map(|n| format!("Paragraph {n} of a long description.\n\n")).collect();
        let (view, mut cx) = open_board_sized(cx, vec![a], Some(gpui::size(px(1440.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let offset = |cx: &mut gpui::VisualTestContext| view.read_with(cx, |v, _| v.detail_scroll.offset().y);
        // Read 600pt down: the body's top is out of sight.
        view.update(&mut cx, |v, cx| {
            v.detail_scroll.set_offset(gpui::point(px(0.0), px(-600.0)));
            cx.notify();
        });
        let line = bounds(&mut cx, "pane-body").top();
        // Wide: the properties leave the stack over the body, and the scroll
        // follows the body up, so its line stays put.
        view.update(&mut cx, |v, cx| v.set_pane_width(1000.0, cx));
        assert!(properties_beside(&mut cx));
        assert!((bounds(&mut cx, "pane-body").top() - line).abs() < px(1.0), "the body's line stays put");
        assert!(offset(&mut cx) > px(-600.0), "by scrolling less far: {:?}", offset(&mut cx));
        // And back.
        view.update(&mut cx, |v, cx| v.set_pane_width(640.0, cx));
        assert!(properties_stacked(&mut cx));
        assert!((bounds(&mut cx, "pane-body").top() - line).abs() < px(1.0));
        assert!((offset(&mut cx) - px(-600.0)).abs() < px(1.0));

        // At the top, the switch leaves the scroll at the top.
        view.update(&mut cx, |v, cx| {
            v.detail_scroll.set_offset(gpui::point(px(0.0), px(0.0)));
            v.set_pane_width(1000.0, cx);
        });
        assert!(properties_beside(&mut cx));
        view.update(&mut cx, |v, cx| v.set_pane_width(640.0, cx));
        assert!(properties_stacked(&mut cx));
        assert_eq!(offset(&mut cx), px(0.0), "the properties are back in view");
    }

    #[gpui::test]
    fn the_pane_slides_in_from_past_its_chosen_width(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| {
            v.set_pane_width(900.0, cx);
            v.open_task("A", cx);
        });
        let first = bounds(&mut cx, "task-pane");
        assert!(first.left() > px(252.0), "it starts to the right of its place: {first:?}");
        cx.executor().advance_clock(SLIDE);
        let settled = bounds(&mut cx, "task-pane");
        assert_eq!((settled.left(), settled.size.width), (px(252.0), px(900.0)));
    }

    #[gpui::test]
    fn another_card_shows_in_the_one_pane(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, wide_board(), Some(gpui::size(px(1160.0), px(1024.0))));
        click(&mut cx, "card-T1");
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("T1"));
        // The board beside the pane takes clicks: another card switches it.
        click(&mut cx, "card-T0");
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("T0"));
        assert!(drawn(&mut cx, "task-pane"));
        let heading = view.read_with(&cx, |v, _| v.state.mode.clone());
        assert_eq!(heading, Mode::Detail { id: "T0".into(), editing: false }, "and the keys are in it");
        // Esc closes it.
        cx.simulate_keystrokes("escape");
        assert_eq!(pane_id(&view, &cx), None);
        assert!(!drawn(&mut cx, "task-pane"));
        assert!(board_focused(&view, &mut cx));
    }

    #[gpui::test]
    fn a_board_menu_opens_over_the_pane_and_closes_back_to_it(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, wide_board(), Some(gpui::size(px(1160.0), px(1024.0))));
        click(&mut cx, "card-T1");
        click(&mut cx, "workflow-chip");
        assert!(view.read_with(&cx, |v, _| matches!(v.state.mode, Mode::WorkflowDropdown { .. })));
        assert!(drawn(&mut cx, "task-pane"), "the pane stays up under the board's menu");
        // Esc belongs to the menu first, then to the pane.
        cx.simulate_keystrokes("escape");
        assert_eq!(view.read_with(&cx, |v, _| v.state.mode.clone()), Mode::Detail { id: "T1".into(), editing: false });
        assert!(drawn(&mut cx, "task-pane"));
    }

    #[gpui::test]
    fn more_lists_the_task_operations_and_runs_them(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        let events = record(&view, &mut cx);
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        assert!(!drawn(&mut cx, "pane-menu"));
        click(&mut cx, "pane-more");
        assert!(drawn(&mut cx, "pane-menu"));
        // ⋮ again closes it; once more opens it.
        click(&mut cx, "pane-more");
        assert!(!drawn(&mut cx, "pane-menu"), "a second click on ⋮ closes More");
        click(&mut cx, "pane-more");
        assert!(drawn(&mut cx, "pane-menu"));
        for row in ["pane-menu-move-left", "pane-menu-move-right", "pane-menu-start", "pane-menu-assign", "pane-menu-edit", "pane-menu-editor"] {
            assert!(drawn(&mut cx, row), "More lists {row}");
        }
        assert!(!drawn(&mut cx, "pane-menu-workspace"), "no workspace to open: unassigned");
        let pane = bounds(&mut cx, "task-pane");
        let menu = bounds(&mut cx, "pane-menu");
        assert!(menu.right() <= pane.right(), "the menu hangs inside the pane: {menu:?}");

        click(&mut cx, "pane-menu-start");
        assert_eq!(*events.borrow(), vec![CommandKind::StartIssue { id: "A".into() }]);
        assert!(!drawn(&mut cx, "pane-menu"), "a choice closes the menu");
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("A"), "the pane stays");

        // Esc on the open menu closes the menu, not the pane.
        click(&mut cx, "pane-more");
        cx.simulate_keystrokes("escape");
        assert!(!drawn(&mut cx, "pane-menu"));
        assert!(drawn(&mut cx, "task-pane"));
        // Its keys: down to Move right, Enter.
        click(&mut cx, "pane-more");
        cx.simulate_keystrokes("down enter");
        assert!(matches!(events.borrow().last(), Some(CommandKind::MoveIssue { .. })));
    }

    #[gpui::test]
    fn more_ends_with_delete_which_asks_before_it_is_sent(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut busy = issue("W", "in-progress");
        busy.task.assigned_to = Some("alpha".into());
        let (view, mut cx) =
            open_board_sized(cx, vec![issue("A", "todo"), busy], Some(gpui::size(px(1160.0), px(1024.0))));
        let events = record(&view, &mut cx);
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        click(&mut cx, "pane-more");
        assert!(drawn(&mut cx, "pane-menu-delete"));
        let rule = bounds(&mut cx, "pane-menu-rule");
        let delete = bounds(&mut cx, "pane-menu-delete");
        let editor = bounds(&mut cx, "pane-menu-editor");
        assert!(editor.bottom() <= rule.top() && rule.bottom() <= delete.top(), "last, under a rule");

        // Its click asks first; Cancel sends nothing and leaves the pane.
        click(&mut cx, "pane-menu-delete");
        assert!(drawn(&mut cx, "delete-prompt"));
        assert!(events.borrow().is_empty(), "nothing sent before the confirm");
        click(&mut cx, "delete-cancel");
        assert!(!drawn(&mut cx, "delete-prompt"));
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("A"));
        // Esc on the confirm does the same.
        cx.simulate_keystrokes(&crate::keys::test_keys::app_spec("cmd-backspace"));
        assert!(drawn(&mut cx, "delete-prompt"), "⌘⌫ asks too");
        cx.simulate_keystrokes("escape");
        assert!(!drawn(&mut cx, "delete-prompt"));
        assert!(events.borrow().is_empty());
        assert!(drawn(&mut cx, "task-pane"), "Esc closes the confirm, not the pane");
        // Delete sends the registry's delete.
        cx.simulate_keystrokes(&crate::keys::test_keys::app_spec("cmd-backspace"));
        click(&mut cx, "delete-confirm");
        assert_eq!(*events.borrow(), vec![CommandKind::DeleteIssue { id: "A".into() }]);
        assert!(!drawn(&mut cx, "delete-prompt"));

        // An active issue's row is dimmed and won't open the confirm.
        view.update(&mut cx, |v, cx| v.open_task("W", cx));
        click(&mut cx, "pane-more");
        click(&mut cx, "pane-menu-delete");
        assert!(!drawn(&mut cx, "delete-prompt"));
        assert_eq!(events.borrow().len(), 1);
    }

    /// A right-click (press and release) in the middle of `selector`: where.
    fn right_click(cx: &mut gpui::VisualTestContext, selector: &'static str) -> gpui::Point<gpui::Pixels> {
        let at = bounds(cx, selector).center();
        cx.simulate_mouse_down(at, MouseButton::Right, gpui::Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Right, gpui::Modifiers::none());
        cx.run_until_parked();
        at
    }

    /// The card menu's row selectors for `id`, in order, from the one
    /// action list the More menu draws.
    fn card_menu_rows(view: &Entity<IssuesView>, cx: &gpui::VisualTestContext, id: &str) -> Vec<&'static str> {
        view.read_with(cx, |v, _| v.state.actions(id))
            .into_iter()
            .map(|a| &*Box::leak(format!("card-menu-{}", a.slug()).into_boxed_str()))
            .collect()
    }

    #[gpui::test]
    fn right_clicking_a_card_opens_its_context_menu_at_the_pointer(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut assigned = issue("A", "todo");
        assigned.task.assigned_to = Some("alpha".into());
        let (view, mut cx) =
            open_board_sized(cx, vec![assigned, issue("B", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        let events = record(&view, &mut cx);
        assert!(!drawn(&mut cx, "card-menu"));

        let at = right_click(&mut cx, "card-B");
        assert!(drawn(&mut cx, "card-menu"));
        let menu = bounds(&mut cx, "card-menu");
        assert!((menu.left() - at.x).abs() < px(1.0), "at the pointer: {menu:?} {at:?}");
        assert!((menu.top() - (at.y + px(2.0))).abs() < px(1.0), "just under it: {menu:?} {at:?}");
        assert_eq!(
            view.read_with(&cx, |v, _| v.state.mode.clone()),
            Mode::CardMenu { id: "B".into(), cursor: None }
        );
        assert_eq!(view.read_with(&cx, |v, _| v.state.selected_card().map(|c| c.id.clone())).as_deref(), Some("B"));
        assert_eq!(pane_id(&view, &cx), None, "a right-click doesn't open the pane");
        assert!(view.read_with(&cx, |v, _| v.state.dragging().is_none()), "nor start a drag");
        assert!(events.borrow().is_empty());

        // Its rows are B's More menu's, in its order, Delete last under a rule.
        let rows = card_menu_rows(&view, &cx, "B");
        assert_eq!(rows.first(), Some(&"card-menu-move-left"));
        assert_eq!(rows.last(), Some(&"card-menu-delete"));
        assert!(!rows.contains(&"card-menu-workspace"), "B is unassigned (A isn't)");
        let mut top = px(f32::MIN);
        for row in &rows {
            let b = bounds(&mut cx, row);
            assert!(b.top() > top, "{row} in order");
            top = b.top();
        }
        let rule = bounds(&mut cx, "card-menu-rule");
        assert!(rule.bottom() <= bounds(&mut cx, "card-menu-delete").top());
        assert!(!drawn(&mut cx, "pane-menu"), "the pane's own menu stays shut");

        // Esc closes it, nothing else.
        cx.simulate_keystrokes("escape");
        assert!(!drawn(&mut cx, "card-menu"));
        assert_eq!(view.read_with(&cx, |v, _| v.state.mode.clone()), Mode::Board);

        // A press outside closes it and goes no further: the card under it
        // doesn't open.
        right_click(&mut cx, "card-B");
        assert!(drawn(&mut cx, "card-menu"));
        click(&mut cx, "card-A");
        assert!(!drawn(&mut cx, "card-menu"));
        assert_eq!(pane_id(&view, &cx), None, "the press didn't reach card A");
        assert_eq!(view.read_with(&cx, |v, _| v.state.mode.clone()), Mode::Board);
        assert!(events.borrow().is_empty());

        // A's menu lists A's rows (its workspace to open).
        right_click(&mut cx, "card-A");
        assert!(card_menu_rows(&view, &cx, "A").contains(&"card-menu-workspace"));
        assert!(drawn(&mut cx, "card-menu-workspace"));
    }

    #[gpui::test]
    fn a_card_menus_row_runs_on_its_card_while_the_pane_shows_another(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut busy = issue("W", "in-progress");
        busy.task.assigned_to = Some("alpha".into());
        let (view, mut cx) = open_board_sized(
            cx,
            vec![issue("A", "todo"), issue("B", "todo"), busy],
            Some(gpui::size(px(1160.0), px(1024.0))),
        );
        let events = record(&view, &mut cx);
        view.update(&mut cx, |v, cx| v.open_task("A", cx));

        right_click(&mut cx, "card-B");
        click(&mut cx, "card-menu-start");
        assert_eq!(*events.borrow(), vec![CommandKind::StartIssue { id: "B".into() }]);
        assert!(!drawn(&mut cx, "card-menu"), "a choice closes the menu");
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("A"), "the pane stays on A");

        // Its keys: down to Move right, Enter, for B.
        right_click(&mut cx, "card-B");
        cx.simulate_keystrokes("down enter");
        assert!(
            matches!(events.borrow().last(), Some(CommandKind::MoveIssue { id, .. }) if id == "B"),
            "{:?}",
            events.borrow()
        );

        // Delete asks first, for B, over the board.
        right_click(&mut cx, "card-B");
        click(&mut cx, "card-menu-delete");
        assert!(drawn(&mut cx, "delete-prompt"));
        click(&mut cx, "delete-confirm");
        assert_eq!(events.borrow().last(), Some(&CommandKind::DeleteIssue { id: "B".into() }));
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("A"));

        // A refused row is dimmed and can't be chosen.
        let n = events.borrow().len();
        right_click(&mut cx, "card-W");
        click(&mut cx, "card-menu-delete");
        assert!(!drawn(&mut cx, "delete-prompt"));
        assert_eq!(events.borrow().len(), n);
        cx.simulate_keystrokes("escape");
        assert!(!drawn(&mut cx, "card-menu"));
        assert_eq!(view.read_with(&cx, |v, _| v.state.mode.clone()), Mode::Detail { id: "A".into(), editing: false });
    }

    #[gpui::test]
    fn a_card_menu_takes_the_keys_from_a_pane_editor(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) =
            open_board_sized(cx, vec![issue("A", "todo"), issue("B", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        cx.simulate_keystrokes("e");
        assert_eq!(view.read_with(&cx, |v, _| v.state.mode.clone()), Mode::Detail { id: "A".into(), editing: true });
        right_click(&mut cx, "card-B");
        assert!(board_focused(&view, &mut cx), "the menu has the keys, not the editor");
        cx.simulate_keystrokes("down");
        assert_eq!(view.read_with(&cx, |v, _| v.state.mode.clone()), Mode::CardMenu { id: "B".into(), cursor: Some(0) });
        cx.simulate_keystrokes("escape");
        assert!(!drawn(&mut cx, "card-menu"));
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("A"));
    }

    #[gpui::test]
    fn a_property_value_opens_its_picker_under_it_and_a_choice_is_sent(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo"), issue("B", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        let events = record(&view, &mut cx);
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        for value in ["pane-status", "pane-workflow", "pane-priority"] {
            assert!(drawn(&mut cx, value), "{value} is a button");
        }
        assert!(!drawn(&mut cx, "property-picker"));
        // No edit mode: one click on the value opens its picker, under it.
        click(&mut cx, "pane-status");
        assert!(drawn(&mut cx, "property-picker"));
        let value = bounds(&mut cx, "pane-status");
        let menu = bounds(&mut cx, "property-picker");
        assert!(menu.top() >= value.bottom() && (menu.left() - value.left()).abs() < px(1.0), "{menu:?} under {value:?}");
        assert!(drawn(&mut cx, "picker-current-1"), "Todo is checked");
        // A press outside closes it, and the pane stays.
        let pane = bounds(&mut cx, "task-pane");
        cx.simulate_click(gpui::point(pane.left() + px(40.0), pane.bottom() - px(40.0)), gpui::Modifiers::none());
        assert!(!drawn(&mut cx, "property-picker"));
        assert!(drawn(&mut cx, "task-pane"));
        // A second click on its value closes it.
        click(&mut cx, "pane-status");
        assert!(drawn(&mut cx, "property-picker"));
        click(&mut cx, "pane-status");
        assert!(!drawn(&mut cx, "property-picker"));
        assert_eq!(view.read_with(&cx, |v, _| v.state.mode.clone()), Mode::Detail { id: "A".into(), editing: false });
        // A press on another card closes it and doesn't switch the pane.
        click(&mut cx, "pane-status");
        click(&mut cx, "card-B");
        assert!(!drawn(&mut cx, "property-picker"));
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("A"), "the click went no further");
        // A choice is the registry's command; the picker closes on the pane.
        click(&mut cx, "pane-status");
        click(&mut cx, "picker-status-2");
        assert_eq!(
            *events.borrow(),
            vec![CommandKind::MoveIssue { id: "A".into(), to_status: "in-progress".into() }]
        );
        assert!(!drawn(&mut cx, "property-picker"));
        assert_eq!(view.read_with(&cx, |v, _| v.state.mode.clone()), Mode::Detail { id: "A".into(), editing: false });
        // The keyboard: Tab past the title to Priority, Enter opens it, End,
        // Enter.
        cx.update(|window, _| window.activate_window());
        cx.simulate_keystrokes("tab tab tab tab enter");
        assert!(drawn(&mut cx, "picker-priority-1"));
        cx.simulate_keystrokes("end enter");
        assert_eq!(
            events.borrow().last(),
            Some(&CommandKind::PrioritizeIssue { id: "A".into(), position: 1 })
        );
        assert_eq!(view.read_with(&cx, |v, _| v.state.pane_focus()), Some(crate::views::board_state::Property::Priority));
    }

    #[gpui::test]
    fn the_pane_says_why_the_issue_is_on_the_board_and_why_opens_the_rules(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::{issue, read};
        use shelbi_core::matching::{BoardRule, Condition, FactRef, Field, FieldCondition, IssueFacts, Resolution, Value};
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut a = issue("A", "todo");
        a.home = shelbi_state::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Github,
            identifier: Some("#1".into()),
            url: None,
            rank: None,
        };
        let tasks = vec![a, issue("B", "todo")];
        let (view, mut cx) = open_board_sized(cx, tasks.clone(), Some(gpui::size(px(1160.0), px(1024.0))));
        let mut ruled = read(tasks);
        ruled.membership = Some(shelbi_state::board_rules::BoardMembership {
            settings: Default::default(),
            rules: vec![BoardRule::include("My work", Condition::field(FieldCondition::any_of(Field::Assignee, [Value::Me])))],
            resolution: Resolution { me: Some("ada".into()), ..Resolution::default() },
            facts: [("A".to_string(), IssueFacts { assignees: vec![FactRef::new("ada", "ada")], ..IssueFacts::default() })]
                .into_iter()
                .collect(),
            ..Default::default()
        });
        view.update(&mut cx, |v, cx| {
            v.state.apply_reads(Some(ruled), None);
            v.open_task("A", cx);
        });

        assert!(drawn(&mut cx, "pane-board-reason"));
        let line = view.update(&mut cx, |v, _| v.detail_model().and_then(|d| d.board_reason).unwrap().line);
        assert_eq!(line, "On the board through My work");
        assert!(!drawn(&mut cx, "pane-board-trace"), "the trace starts closed");
        click(&mut cx, "pane-board-why");
        assert!(drawn(&mut cx, "pane-board-trace"));
        click(&mut cx, "pane-board-why");
        assert!(!drawn(&mut cx, "pane-board-trace"));

        // A local issue says so, with nothing to open.
        click(&mut cx, "pane-board-why");
        view.update(&mut cx, |v, cx| v.open_task("B", cx));
        assert!(drawn(&mut cx, "pane-board-reason"));
        assert!(!drawn(&mut cx, "pane-board-why"));
        assert!(!view.read_with(&cx, |v, _| v.state.why_open()), "another task starts closed");
    }

    #[gpui::test]
    fn an_issue_with_an_estimate_shows_its_bar_and_its_estimate_row(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::{issue, read};
        cx.update(|cx| cx.set_reduce_motion(true));
        let tasks = vec![issue("A", "in-progress"), issue("B", "in-progress")];
        let (view, mut cx) = open_board_sized(cx, tasks.clone(), Some(gpui::size(px(1160.0), px(1024.0))));
        let started_at = chrono::Utc::now() - chrono::Duration::minutes(72);
        let mut with_estimate = read(tasks);
        with_estimate.estimates = Some(vec![shelbi_state::awareness::Estimate {
            task_id: "A".into(),
            estimate: Duration::from_secs(2 * 3600),
            started_at,
            next_alert_at: started_at + chrono::Duration::hours(2),
            workspace: None,
        }]);
        view.update(&mut cx, |v, cx| {
            v.state.apply_reads(Some(with_estimate), None);
            cx.notify();
        });

        // A's bar runs flush along its card's bottom edge, the full width;
        // B's card has none.
        let card = bounds(&mut cx, "card-A");
        let bar = bounds(&mut cx, "card-estimate-A");
        assert_eq!(bar.bottom(), card.bottom());
        assert_eq!((bar.left(), bar.right()), (card.left(), card.right()));
        assert_eq!(bar.size.height, px(CARD_RADIUS));
        assert!(!drawn(&mut cx, "card-estimate-B"));

        // The Estimate row shows in A's properties and not in B's.
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        assert!(drawn(&mut cx, "pane-estimate"));
        view.update(&mut cx, |v, cx| v.open_task("B", cx));
        assert!(drawn(&mut cx, "pane-properties"));
        assert!(!drawn(&mut cx, "pane-estimate"));

        // A new minute repaints the board while an issue has an estimate.
        view.update(&mut cx, |v, cx| {
            assert!(v.state.has_estimates());
            v.estimate_minute = 0;
            v.tick(cx);
            assert_eq!(v.estimate_minute, shelbi_app::estimate::minute_of(chrono::Utc::now()));
        });
    }

    #[gpui::test]
    fn an_issue_at_work_shows_the_session_its_agent_runs(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::{issue, read};
        use shelbi_app::agent_session::{AgentSessionInfo, Relaunch};
        cx.update(|cx| cx.set_reduce_motion(true));
        let tasks = vec![issue("A", "in-progress"), issue("B", "in-progress")];
        let (view, mut cx) = open_board_sized(cx, tasks.clone(), Some(gpui::size(px(1160.0), px(1024.0))));
        let mut with_session = read(tasks);
        with_session.sessions = Some(vec![AgentSessionInfo {
            task_id: "A".into(),
            workspace: "alpha".into(),
            runner: shelbi_core::RunnerKind::Claude,
            id: Some("7d2c6c1e-0f1a-4b2c-8d3e-4f5a6b7c8d9e".into()),
            relaunch: Relaunch::Resumes,
        }]);
        view.update(&mut cx, |v, cx| {
            v.state.apply_reads(Some(with_session), None);
            cx.notify();
        });

        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let name = bounds(&mut cx, "pane-session");
        let relaunch = bounds(&mut cx, "pane-session-relaunch");
        assert!(relaunch.top() >= name.bottom(), "{name:?} {relaunch:?}");
        let row = bounds(&mut cx, "pane-row-session");
        assert!(name.right() <= row.right() && relaunch.right() <= row.right(), "{row:?} {name:?} {relaunch:?}");
        view.update(&mut cx, |v, cx| v.open_task("B", cx));
        assert!(drawn(&mut cx, "pane-properties"));
        assert!(!drawn(&mut cx, "pane-session"));
    }

    #[gpui::test]
    fn a_task_the_board_lacks_shows_in_the_pane_shell(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("gone", cx));
        assert!(drawn(&mut cx, "task-pane"), "the floating shell, not a centered modal");
        assert!(drawn(&mut cx, "pane-state"));
        assert!(!drawn(&mut cx, "backdrop"));
        assert_eq!(bounds(&mut cx, "task-pane").left(), px(512.0));
        click(&mut cx, "pane-close");
        assert!(!drawn(&mut cx, "task-pane"));
    }

    /// The pane's title and body editors, once drawn. The window is made
    /// active: gpui reports focus moving only in the active window.
    fn editors(view: &Entity<IssuesView>, cx: &mut gpui::VisualTestContext) -> (Entity<DocEditor>, Entity<DocEditor>) {
        cx.update(|window, _| window.activate_window());
        assert!(drawn(cx, "pane-body-editor"));
        view.read_with(cx, |v, _| {
            let e = v.pane_editors.as_ref().expect("the pane's editors");
            (e.title.clone(), e.body.clone())
        })
    }

    fn sent(view: &Entity<IssuesView>, cx: &gpui::VisualTestContext) -> Vec<(String, Option<String>, Option<String>)> {
        view.read_with(cx, |v, _| v.sent_saves.iter().map(|j| (j.id.clone(), j.title.clone(), j.body.clone())).collect())
    }

    fn mode(view: &Entity<IssuesView>, cx: &gpui::VisualTestContext) -> Mode {
        view.read_with(cx, |v, _| v.state.mode.clone())
    }

    /// A long issue's body costs what shows of it and what's typed in it, as
    /// a long document does (`long-docs-slow`): the same editor, in the
    /// task's pane.
    #[gpui::test]
    fn a_long_body_costs_what_shows_and_what_changed(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        use crate::views::doc_editor::{sample, work};
        cx.update(|cx| cx.set_reduce_motion(true));
        let text = sample::document(2000);
        let mut long = issue("A", "todo");
        long.body = text.clone();
        let (view, mut cx) = open_board_sized(cx, vec![long], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let (_, body) = editors(&view, &mut cx);
        let at = text.find("## Section 25\n").unwrap();
        cx.update(|window, cx| body.update(cx, |b, cx| b.go_to(at, window, cx)));
        for _ in 0..3 {
            drawn(&mut cx, "pane-body-editor");
        }
        // A frame with nothing changed: the window's worth of rows, as they
        // were shaped.
        work::take();
        drawn(&mut cx, "pane-body-editor");
        body.update(&mut cx, |_, cx| cx.notify());
        work::take();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let still = work::take();
        assert_eq!((still.shaped, still.laid_out), (0, 0), "{still:?}");
        assert!(still.painted > 10 && still.painted < 100, "{still:?}");
        // A letter: the heading it went in, at each width gpui asks for.
        cx.simulate_input("x");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let typed = work::take();
        assert!((1..=8).contains(&typed.shaped), "{typed:?}");
        assert!(body.read_with(&cx, |b, _| b.text().contains("## xSection 25\n")));
    }

    #[gpui::test]
    fn the_body_is_typed_into_where_it_reads_and_keeps_the_keys(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) =
            open_board_sized(cx, vec![issue("A", "todo"), issue("B", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        let commands = record(&view, &mut cx);
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let (_, body) = editors(&view, &mut cx);
        // Reading it opens no draft and sends nothing.
        assert_eq!(view.read_with(&cx, |v, _| v.state.draft_text("A", Field::Body)), None);
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), "Body of A");

        // A click puts the caret in the text: no edit mode, nothing moves.
        let before = cx.debug_bounds("pane-body-editor").unwrap();
        let at = body.read_with(&cx, |b, _| b.point_of("Body of A".len())).unwrap();
        cx.simulate_click(at, gpui::Modifiers::none());
        assert!(drawn(&mut cx, "pane-body-editor"));
        assert_eq!(cx.debug_bounds("pane-body-editor").unwrap(), before, "focusing doesn't move the text");
        assert_eq!(mode(&view, &cx), Mode::Detail { id: "A".into(), editing: true });
        let selected = view.read_with(&cx, |v, _| (v.state.selected_column, v.state.selected_row));

        // The board's keys are text here.
        cx.simulate_input(" s a e h j k l");
        cx.simulate_keystrokes("left right up down shift-left");
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), "Body of A s a e h j k l");
        assert_eq!(view.read_with(&cx, |v, _| (v.state.selected_column, v.state.selected_row)), selected);
        assert!(commands.borrow().is_empty(), "no start, assign or move: {:?}", commands.borrow());
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("A"));
        assert_eq!(
            view.read_with(&cx, |v, _| v.state.draft_text("A", Field::Body)).as_deref(),
            Some("Body of A s a e h j k l"),
            "every change goes to the draft"
        );

        // Undo is the editor's.
        cx.simulate_keystrokes(&crate::keys::test_keys::text_spec("cmd-z"));
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), "Body of A");
        cx.simulate_keystrokes(&crate::keys::test_keys::text_spec("cmd-shift-z"));

        // Esc hands the keys back to the pane, saving: nothing is reverted.
        cx.simulate_keystrokes("escape");
        assert_eq!(mode(&view, &cx), Mode::Detail { id: "A".into(), editing: false });
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("A"), "the pane stays");
        assert_eq!(sent(&view, &cx), vec![("A".into(), None, Some("Body of A s a e h j k l".into()))]);
        assert!(drawn(&mut cx, "pane-save-status"), "the pane says the save is out");
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), "Body of A s a e h j k l");

        // `e` (Edit) puts the keys back in the body, the caret at the end.
        cx.simulate_keystrokes("e");
        assert!(body.read_with(&cx, |b, _| b.is_focused()));
        cx.simulate_input("!");
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), "Body of A s a e h j k l!");

        // Closing the pane saves what's typed (queued behind the save out).
        view.update(&mut cx, |v, cx| v.close_pane(cx));
        assert!(view.read_with(&cx, |v, _| v.pane_editors.is_none()));
        let draft = view.read_with(&cx, |v, _| v.state.draft_text("A", Field::Body));
        assert_eq!(draft.as_deref(), Some("Body of A s a e h j k l!"));
    }

    #[gpui::test]
    fn a_first_heading_repeating_the_title_isnt_shown_and_survives_an_edit(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut a = issue("A", "todo");
        a.task.title = "Mac polish: 'tap' wording".into();
        a.body = "# Mac polish: \u{201C}tap\u{201D} wording\n\nTwo small issues.".into();
        let mut b = issue("B", "todo");
        b.body = "# Overview\n\nRest".into();
        let (view, mut cx) = open_board_sized(cx, vec![a, b], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let (_, body) = editors(&view, &mut cx);
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), "Two small issues.");
        assert_eq!(view.read_with(&cx, |v, _| v.state.draft_text("A", Field::Body)), None, "reading changes nothing");

        // Typing keeps the heading in the body that's saved.
        let at = body.read_with(&cx, |b, _| b.point_of("Two small issues.".len())).unwrap();
        cx.simulate_click(at, gpui::Modifiers::none());
        cx.simulate_input("!");
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), "Two small issues.!");
        assert_eq!(
            view.read_with(&cx, |v, _| v.state.draft_text("A", Field::Body)).as_deref(),
            Some("# Mac polish: \u{201C}tap\u{201D} wording\n\nTwo small issues.!"),
        );
        cx.simulate_keystrokes("escape");
        assert_eq!(
            sent(&view, &cx),
            vec![("A".into(), None, Some("# Mac polish: \u{201C}tap\u{201D} wording\n\nTwo small issues.!".into()))]
        );
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), "Two small issues.!");

        // A heading that isn't the title shows.
        view.update(&mut cx, |v, cx| v.open_task("B", cx));
        let (_, body) = editors(&view, &mut cx);
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), "# Overview\n\nRest");
    }

    #[gpui::test]
    fn a_fenced_code_block_reads_highlighted_and_shows_its_fences_only_to_edit(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let src = "Intro.\n\n```yaml\nopencode-plugin:\n  runs-on: ubuntu-latest # ci\n```\n\nAfter.";
        let mut a = issue("A", "todo");
        a.body = src.into();
        let (view, mut cx) = open_board_sized(cx, vec![a], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let (_, body) = editors(&view, &mut cx);
        let shown = |cx: &mut gpui::VisualTestContext| {
            assert!(drawn(cx, "pane-body-editor"));
            body.read_with(cx, |b, _| b.shown_rows())
        };
        let code = ["Intro.", "opencode-plugin:", "  runs-on: ubuntu-latest # ci", "After."];
        let fenced = ["Intro.", "```yaml", "opencode-plugin:", "  runs-on: ubuntu-latest # ci", "```", "After."];

        // Read: no fences, and the line in more than one color (key,
        // value, comment).
        assert_eq!(shown(&mut cx), code);
        let read_height = body.read_with(&cx, |b, _| b.painted_height());
        let colors = body.read_with(&cx, |b, cx| b.row_colors("  runs-on: ubuntu-latest # ci", cx));
        assert!(colors.len() >= 2, "highlighted: {colors:?}");

        // A click on a code line puts the caret in the block: the fences show,
        // taking their room.
        let at = body.read_with(&cx, |b, _| b.point_of(src.find("runs-on").unwrap())).unwrap();
        cx.simulate_click(at, gpui::Modifiers::none());
        assert!(body.read_with(&cx, |b, _| b.is_focused()));
        assert_eq!(shown(&mut cx), fenced);
        assert!(body.read_with(&cx, |b, _| b.painted_height()) > read_height);

        // Up through the opening fence and out: hidden again.
        cx.simulate_keystrokes("up");
        assert_eq!(shown(&mut cx), fenced);
        cx.simulate_keystrokes("up");
        assert_eq!(shown(&mut cx), fenced, "on the opening fence");
        cx.simulate_keystrokes("up");
        assert!(body.read_with(&cx, |b, _| b.model.head()) <= "Intro.".len(), "on the line above");
        assert_eq!(shown(&mut cx), code);

        // Down from the line above lands on the first code line: in again.
        cx.simulate_keystrokes("down");
        assert_eq!(shown(&mut cx), fenced);
        let head = body.read_with(&cx, |b, _| b.model.head());
        assert!(head >= src.find("opencode").unwrap() && head <= src.find("  runs").unwrap(), "{head}");

        // The fence is edited like any text, and reading it back changes
        // nothing else.
        cx.simulate_keystrokes("up end");
        cx.simulate_input("x");
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), src.replace("```yaml", "```yamlx"));
        cx.simulate_keystrokes("backspace");
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), src);

        // Without the keys the fences never show.
        cx.simulate_keystrokes("escape");
        assert!(!body.read_with(&cx, |b, _| b.is_focused()));
        assert_eq!(shown(&mut cx), code);
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), src);
    }

    #[gpui::test]
    fn a_table_is_a_grid_to_read_and_to_edit(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let src = "Intro.\n\n| Element | Shelbi |\n| --- | :---: |\n| **Use case** | Shipping `code` with [agents](https://x.dev) |\n| Tool | Tabs<br>one each |\n\nAfter.";
        let mut a = issue("A", "todo");
        a.body = src.into();
        let (view, mut cx) = open_board_sized(cx, vec![a], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let (_, body) = editors(&view, &mut cx);
        let grid = |cx: &mut gpui::VisualTestContext| {
            assert!(drawn(cx, "pane-body-editor"));
            body.read_with(cx, |b, _| b.grid_cells())
        };
        let cells = vec![
            vec!["Element".to_string(), "Shelbi".into()],
            vec!["Use case".into(), "Shipping code with agents".into()],
            vec!["Tool".into(), "Tabs\none each".into()],
        ];
        let delimiter = "| --- | :---: |".to_string();

        // Read: a grid (its delimiter line left out), a `<br>` two lines in
        // its cell, a small table only as wide as its content.
        assert_eq!(grid(&mut cx), cells);
        assert!(!body.read_with(&cx, |b, _| b.shown_rows()).contains(&delimiter));
        let (tool, _) = body.read_with(&cx, |b, _| b.cell_box(4, 0)).expect("the Tool cell");
        let (_, br_lines) = body.read_with(&cx, |b, _| b.cell_box(4, 1)).unwrap();
        assert_eq!(br_lines, 2);
        let editor = body.read_with(&cx, |b, _| b.painted_bounds()).unwrap();
        let tables = body.read_with(&cx, |b, _| b.table_boxes());
        assert_eq!(tables.len(), 1);
        assert!(tables[0].0.size.width < editor.size.width, "{tables:?} in {editor:?}");
        // The columns line up: a cell's column is its header's.
        let (head, _) = body.read_with(&cx, |b, _| b.cell_box(1, 1)).unwrap();
        let (shelbi, _) = body.read_with(&cx, |b, _| b.cell_box(3, 1)).unwrap();
        assert_eq!(head.origin.x, shelbi.origin.x);
        assert_eq!(head.size.width, shelbi.size.width);

        // A click in a cell puts the caret in that cell's text, the table
        // still a grid, and typing changes that cell alone.
        cx.simulate_click(tool.center(), gpui::Modifiers::none());
        assert!(body.read_with(&cx, |b, _| b.is_focused()));
        let at = |cx: &gpui::VisualTestContext| body.read_with(cx, |b, _| b.model.cell().map(|c| (c.row, c.col)));
        let text = |cx: &gpui::VisualTestContext| body.read_with(cx, |b, _| b.text().to_string());
        assert_eq!(at(&cx), Some((4, 0)));
        assert_eq!(grid(&mut cx), cells);
        cx.simulate_keystrokes("end");
        cx.simulate_input("s|x");
        assert_eq!(text(&cx), src.replace("Tool", "Tools\\|x"));
        assert_eq!(grid(&mut cx)[2][0], "Tools|x");
        // Its undo and redo.
        let undo = crate::keys::test_keys::text_spec("cmd-z");
        let redo = crate::keys::test_keys::text_spec("shift-cmd-z");
        cx.simulate_keystrokes(&undo);
        while text(&cx) != src {
            cx.simulate_keystrokes(&undo);
        }
        assert_eq!(grid(&mut cx), cells);
        cx.simulate_keystrokes(&redo);
        assert_ne!(text(&cx), src);
        cx.simulate_keystrokes(&undo);
        assert_eq!(text(&cx), src);

        // Tab and Shift+Tab go from cell to cell, its text selected.
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(at(&cx), Some((3, 1)));
        cx.simulate_keystrokes("shift-tab shift-tab");
        assert_eq!(at(&cx), Some((1, 1)), "past the delimiter line");
        cx.simulate_input("Us");
        assert_eq!(grid(&mut cx)[0], ["Element", "Us"]);
        cx.simulate_keystrokes("tab");
        assert_eq!(at(&cx), Some((3, 0)));
        while text(&cx) != src {
            cx.simulate_keystrokes(&undo);
        }
        assert_eq!(grid(&mut cx), cells);

        // Up and Down go through a cell's own lines, then to the next row.
        let (tabs, _) = body.read_with(&cx, |b, _| b.cell_box(4, 1)).unwrap();
        cx.simulate_click(gpui::point(tabs.center().x, tabs.top() + px(12.0)), gpui::Modifiers::none());
        let first = body.read_with(&cx, |b, _| b.model.head());
        assert!(first <= src.find("<br>").unwrap(), "{first}");
        cx.simulate_keystrokes("down");
        assert_eq!(at(&cx), Some((4, 1)));
        assert!(body.read_with(&cx, |b, _| b.model.head()) >= src.find("one each").unwrap());
        cx.simulate_keystrokes("up up");
        assert_eq!(at(&cx), Some((3, 1)));
        cx.simulate_keystrokes("down down");
        assert_eq!(at(&cx), Some((4, 1)));

        // Down and out.
        cx.simulate_keystrokes("down down");
        assert!(body.read_with(&cx, |b, _| b.model.head()) >= src.find("After").unwrap());
        assert_eq!(grid(&mut cx), cells);
        // Without the keys it's always the grid, the source untouched.
        cx.simulate_keystrokes("up up");
        cx.simulate_keystrokes("escape");
        assert!(!body.read_with(&cx, |b, _| b.is_focused()));
        assert_eq!(grid(&mut cx), cells);
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), src);
        let draft = view.read_with(&cx, |v, _| v.state.draft_text("A", Field::Body));
        assert!(draft.as_deref().is_none_or(|d| d == src), "{draft:?}");
    }

    /// The bar under a table being edited: rows and columns in and out round
    /// the cell, what can't be done dim, and the table as Markdown.
    #[gpui::test]
    fn a_tables_bar_adds_and_removes_rows_and_columns(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let src = "Intro.\n\n| Name | Size |\n| :-- | --: |\n| **a** \\| b | 1 |\n| c | 2 |\n\nAfter.\n\n| Other |\n|-|";
        let mut a = issue("A", "todo");
        a.body = src.into();
        let (view, mut cx) = open_board_sized(cx, vec![a], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let (_, body) = editors(&view, &mut cx);
        let text = |cx: &gpui::VisualTestContext| body.read_with(cx, |b, _| b.text().to_string());
        let at = |cx: &gpui::VisualTestContext| body.read_with(cx, |b, _| b.model.cell().map(|c| (c.row, c.col)));
        let go = |cx: &mut gpui::VisualTestContext, row, col| {
            assert!(drawn(cx, "pane-body-editor"));
            let (cell, _) = body.read_with(cx, |b, _| b.cell_box(row, col)).unwrap();
            cx.simulate_click(cell.center(), gpui::Modifiers::none());
            // (The bar is placed by the frame before.)
            assert!(drawn(cx, "pane-body-editor"));
        };
        let undo = crate::keys::test_keys::text_spec("cmd-z");
        assert!(!drawn(&mut cx, "table-bar"), "none while it's only read");

        // Under the table, clear of the cell.
        go(&mut cx, 3, 0);
        assert!(drawn(&mut cx, "table-bar"));
        let bar = cx.debug_bounds("table-bar").unwrap();
        let table = body.read_with(&cx, |b, _| b.table_boxes())[0].0;
        assert!(bar.top() >= table.bottom(), "{bar:?} under {table:?}");

        for (button, want, cell) in [
            ("table-row-above", src.replace("| **a**", "|  |  |\n| **a**"), (3, 0)),
            ("table-row-below", src.replace("| 1 |\n", "| 1 |\n|  |  |\n"), (4, 0)),
            ("table-row-delete", src.replace("| **a** \\| b | 1 |\n", ""), (3, 0)),
            (
                "table-column-left",
                src.replace("| Name", "|  | Name").replace("| :--", "| --- | :--").replace("| **a**", "|  | **a**").replace("| c", "|  | c"),
                (3, 0),
            ),
            (
                "table-column-right",
                src.replace("| Size", "|  | Size").replace("| --:", "| --- | --:").replace("| 1", "|  | 1").replace("| 2", "|  | 2"),
                (3, 1),
            ),
            (
                "table-column-delete",
                src.replace("| Name ", "").replace("| :-- ", "").replace("| **a** \\| b ", "").replace("| c ", ""),
                (3, 0),
            ),
        ] {
            go(&mut cx, 3, 0);
            click(&mut cx, button);
            assert_eq!(text(&cx), want, "{button}");
            assert_eq!(at(&cx), Some(cell), "{button}");
            assert!(body.read_with(&cx, |b, _| b.is_focused()), "{button} leaves the keys in the table");
            cx.simulate_keystrokes(&undo);
            assert_eq!(text(&cx), src, "{button} is one undo step");
        }

        // The header stays, and so does the last column.
        go(&mut cx, 1, 1);
        for button in ["table-row-above", "table-row-delete"] {
            click(&mut cx, button);
            assert_eq!(text(&cx), src, "{button}");
        }
        go(&mut cx, 6, 0);
        click(&mut cx, "table-column-delete");
        assert_eq!(text(&cx), src);

        // As Markdown, and back.
        go(&mut cx, 4, 1);
        click(&mut cx, "table-markdown");
        let shown = |cx: &mut gpui::VisualTestContext| {
            assert!(drawn(cx, "pane-body-editor"));
            body.read_with(cx, |b, _| b.shown_rows())
        };
        assert!(shown(&mut cx).contains(&"| :-- | --: |".to_string()));
        assert!(!drawn(&mut cx, "table-row-above"));
        click(&mut cx, "table-grid");
        assert!(!shown(&mut cx).contains(&"| :-- | --: |".to_string()));
        assert_eq!(at(&cx), Some((4, 1)));
        // Without the keys: a grid, no bar.
        click(&mut cx, "table-markdown");
        cx.simulate_keystrokes("escape");
        assert!(!shown(&mut cx).contains(&"| :-- | --: |".to_string()));
        assert!(!drawn(&mut cx, "table-bar"));
        assert_eq!(text(&cx), src);
    }

    #[gpui::test]
    fn long_cells_wrap_in_their_column_and_a_wide_table_scrolls_in_its_box(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let long = "Shipping code changes, large and small, with multiple coding agents working concurrently on one board and one repository at a time";
        let wide_header = (0..14).map(|i| format!("Column{i}")).collect::<Vec<_>>().join(" | ");
        let wide_rule = vec!["---"; 14].join(" | ");
        let wide_row = (0..14).map(|i| format!("Supercalifragilistic{i}")).collect::<Vec<_>>().join(" | ");
        let src = format!("| Element | Shelbi |\n|---|---|\n| Use case | {long} |\n\n{wide_header}\n{wide_rule}\n{wide_row}\n\nAfter.");
        let mut a = issue("A", "todo");
        a.body = src.clone();
        let (view, mut cx) = open_board_sized(cx, vec![a], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let (_, body) = editors(&view, &mut cx);
        assert!(drawn(&mut cx, "pane-body-editor"));
        let editor = body.read_with(&cx, |b, _| b.painted_bounds()).unwrap();
        let tables = body.read_with(&cx, |b, _| b.table_boxes());
        assert_eq!(tables.len(), 2);

        // The long cell wraps inside its column: the table fills the editor,
        // no wider.
        let (cell, lines) = body.read_with(&cx, |b, _| b.cell_box(2, 1)).unwrap();
        assert!(lines >= 2, "{lines}");
        assert!(cell.right() <= editor.right() + px(1.0), "{cell:?} in {editor:?}");
        assert!(tables[0].1 <= editor.size.width + px(0.5), "{tables:?}");
        let (short, short_lines) = body.read_with(&cx, |b, _| b.cell_box(2, 0)).unwrap();
        assert_eq!(short_lines, 1);
        assert!(short.size.width < cell.size.width);

        // The wide one keeps its columns and scrolls in a box the editor's
        // width.
        let (wide, grid_w, scroll) = tables[1];
        assert!(grid_w > editor.size.width, "{grid_w:?}");
        assert_eq!(wide.size.width, editor.size.width);
        assert_eq!(scroll, px(0.0));
        let row = body.read_with(&cx, |b, _| b.model.doc().rows.iter().position(|r| r.display.starts_with("Super"))).unwrap();
        let (first, _) = body.read_with(&cx, |b, _| b.cell_box(row, 0)).unwrap();
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: wide.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(-120.0), px(0.0))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
        });
        assert!(drawn(&mut cx, "pane-body-editor"));
        let (_, _, scrolled) = body.read_with(&cx, |b, _| b.table_boxes())[1];
        assert_eq!(scrolled, px(120.0));
        let (moved, _) = body.read_with(&cx, |b, _| b.cell_box(row, 0)).unwrap();
        assert_eq!(moved.origin.x, first.origin.x - px(120.0));
        // An up-and-down scroll over it isn't the table's.
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: wide.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-40.0))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
        });
        assert!(drawn(&mut cx, "pane-body-editor"));
        assert_eq!(body.read_with(&cx, |b, _| b.table_boxes())[1].2, px(120.0));
        // It never scrolls past its end.
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: wide.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(-100_000.0), px(0.0))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
        });
        assert!(drawn(&mut cx, "pane-body-editor"));
        let (_, grid_w, end) = body.read_with(&cx, |b, _| b.table_boxes())[1];
        assert_eq!(end, grid_w - editor.size.width);
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), src);

        // A click in a scrolled cell lands in that cell's source.
        let (cell, _) = body.read_with(&cx, |b, _| b.cell_box(row, 13)).unwrap();
        cx.simulate_click(gpui::point(cell.left() + px(14.0), cell.center().y), gpui::Modifiers::none());
        let head = body.read_with(&cx, |b, _| b.model.head());
        let at = src.find("Supercalifragilistic13").unwrap();
        assert!((at..=at + "Supercalifragilistic13".len()).contains(&head), "{head}");

        // Tab brings the cell it goes to into the table's box, both ways.
        let shows = |cx: &mut gpui::VisualTestContext, col: usize| {
            for _ in 0..3 {
                assert!(drawn(cx, "pane-body-editor"));
            }
            let table = body.read_with(cx, |b, _| b.table_boxes())[1].0;
            let (cell, _) = body.read_with(cx, |b, _| b.cell_box(row, col)).unwrap();
            cell.left() >= table.left() - px(1.0) && cell.right() <= table.right() + px(1.0)
        };
        for col in (0..13).rev() {
            cx.simulate_keystrokes("shift-tab");
            assert!(shows(&mut cx, col), "column {col}");
        }
        for col in 1..14 {
            cx.simulate_keystrokes("tab");
            assert!(shows(&mut cx, col), "column {col}");
        }
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), src);
    }

    #[gpui::test]
    fn a_table_scales_with_the_body_size(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut a = issue("A", "todo");
        a.body = "| a | b |\n|---|---|\n| one | two |".into();
        let (view, mut cx) = open_board_sized(cx, vec![a], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let (_, body) = editors(&view, &mut cx);
        assert!(drawn(&mut cx, "pane-body-editor"));
        let (small, _) = body.read_with(&cx, |b, _| b.cell_box(2, 0)).unwrap();
        body.update(&mut cx, |b, cx| b.set_body_size(crate::theme::style::Type::Base.size() * 2.0, cx));
        assert!(drawn(&mut cx, "pane-body-editor"));
        let (big, _) = body.read_with(&cx, |b, _| b.cell_box(2, 0)).unwrap();
        assert!(big.size.height > small.size.height * 1.6, "{small:?} -> {big:?}");
        assert!(big.size.width > small.size.width, "{small:?} -> {big:?}");
    }

    #[gpui::test]
    fn a_checkbox_is_clicked_checked_without_editing(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut a = issue("A", "todo");
        a.body = "## Acceptance criteria\n\n- [ ] one\n- [x] two\n".into();
        let (view, mut cx) = open_board_sized(cx, vec![a], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let (_, body) = editors(&view, &mut cx);
        let at = body.read_with(&cx, |b, _| b.check_point(1)).expect("the first item's checkbox");
        cx.simulate_click(at, gpui::Modifiers::none());
        assert!(drawn(&mut cx, "pane-body-editor"));
        let expected = "## Acceptance criteria\n\n- [x] one\n- [x] two\n";
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), expected);
        assert_eq!(view.read_with(&cx, |v, _| v.state.draft_text("A", Field::Body)).as_deref(), Some(expected));
        assert!(!body.read_with(&cx, |b, _| b.is_focused()), "a checkbox click doesn't take the keys");
        let at = body.read_with(&cx, |b, _| b.check_point(2)).unwrap();
        cx.simulate_click(at, gpui::Modifiers::none());
        assert_eq!(
            body.read_with(&cx, |b, _| b.text().to_string()),
            "## Acceptance criteria\n\n- [x] one\n- [ ] two\n"
        );
    }

    #[gpui::test]
    fn the_title_is_edited_in_place_and_a_blank_one_is_held(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        view.update(&mut cx, |v, cx| v.open_task("A", cx));
        let (title, body) = editors(&view, &mut cx);
        let at = title.read_with(&cx, |t, _| t.point_of(0)).unwrap();
        cx.simulate_click(at, gpui::Modifiers::none());
        assert!(drawn(&mut cx, "pane-title-editor"));
        cx.simulate_keystrokes(&crate::keys::test_keys::text_spec("cmd-a backspace"));
        assert_eq!(title.read_with(&cx, |t, _| t.text().to_string()), "");
        // Enter moves on to the body; the blank title isn't sent, and says so.
        cx.simulate_keystrokes("enter");
        assert!(body.read_with(&cx, |b, _| b.is_focused()));
        assert!(sent(&view, &cx).iter().all(|(_, t, _)| t.is_none()), "{:?}", sent(&view, &cx));
        assert!(matches!(view.read_with(&cx, |v, _| v.state.save_status("A")), SaveStatus::Invalid { .. }));
        assert_eq!(view.read_with(&cx, |v, _| v.state.draft_text("A", Field::Title)).as_deref(), Some(""));
        // Shift+Tab goes back through Priority, Workflow and Status to the
        // title; a name makes it valid again.
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(view.read_with(&cx, |v, _| v.state.pane_focus()), Some(crate::views::board_state::Property::Priority));
        cx.simulate_keystrokes("shift-tab shift-tab shift-tab");
        assert!(title.read_with(&cx, |t, _| t.is_focused()));
        assert_eq!(view.read_with(&cx, |v, _| v.state.pane_focus()), None);
        // (The input method follows the keys at the next frame.)
        assert!(drawn(&mut cx, "pane-title-editor"));
        // A pasted line break comes in as a space.
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("Renamed\nin one".into())));
        cx.simulate_keystrokes(&crate::keys::test_keys::text_spec("cmd-v"));
        assert!(drawn(&mut cx, "pane-title-editor"));
        cx.simulate_input(" line");
        assert_eq!(title.read_with(&cx, |t, _| t.text().to_string()), "Renamed in one line");
        cx.simulate_keystrokes(&crate::keys::test_keys::text_spec("cmd-s"));
        assert_eq!(sent(&view, &cx).last().map(|(_, t, _)| t.clone()), Some(Some("Renamed in one line".into())));
    }

    #[gpui::test]
    fn the_edit_command_focuses_the_body(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, mut cx) = open_board_sized(cx, vec![issue("A", "todo")], Some(gpui::size(px(1160.0), px(1024.0))));
        cx.update(|window, _| window.activate_window());
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.run_issue_command(&CommandKind::EditIssue { id: "A".into() }, window, cx))
        });
        let (_, body) = editors(&view, &mut cx);
        assert_eq!(pane_id(&view, &cx).as_deref(), Some("A"));
        assert!(body.read_with(&cx, |b, _| b.is_focused()), "Edit puts the caret in the body");
        assert_eq!(body.read_with(&cx, |b, _| b.model.head()), "Body of A".len());
        // Focusing and leaving an unchanged task sends nothing.
        cx.simulate_keystrokes("escape");
        assert!(!body.read_with(&cx, |b, _| b.is_focused()));
        view.update(&mut cx, |v, cx| v.close_pane(cx));
        assert!(sent(&view, &cx).is_empty(), "{:?}", sent(&view, &cx));
    }

    #[gpui::test]
    fn a_long_body_line_wraps_and_up_moves_by_wrapped_row(cx: &mut gpui::TestAppContext) {
        use crate::views::board_state::tests::issue;
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut a = issue("A", "todo");
        a.body = "Lots of little discrepancies with the design. ".repeat(8).trim_end().to_string();
        let len = a.body.len();
        let (view, mut cx) = open_board_sized(cx, vec![a.clone()], Some(gpui::size(px(1160.0), px(1024.0))));
        cx.update(|window, _| window.activate_window());
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.run_issue_command(&CommandKind::EditIssue { id: "A".into() }, window, cx))
        });
        let (_, body) = editors(&view, &mut cx);
        assert!(drawn(&mut cx, "pane-body-editor"));
        let first = body.read_with(&cx, |b, _| b.point_of(0)).unwrap();
        let end = body.read_with(&cx, |b, _| b.point_of(len)).unwrap();
        assert!(end.y > first.y, "the one line wraps onto more rows");
        assert_eq!(body.read_with(&cx, |b, _| b.model.head()), len);
        cx.simulate_keystrokes("up");
        let head = body.read_with(&cx, |b, _| b.model.head());
        assert!(head > 0 && head < len, "up one wrapped row, not out of the line: {head}");
        let up = body.read_with(&cx, |b, _| b.point_of(head)).unwrap();
        assert!(up.y < end.y && up.y > first.y - px(1.0));
        assert_eq!(body.read_with(&cx, |b, _| b.text().to_string()), a.body, "wrapping adds no newline");
    }

    #[test]
    fn a_fingerprint_tells_reads_apart() {
        let read = |title: &str| vec![("id-1", title.to_string()), ("id-2", "Other".to_string())];
        assert_eq!(fingerprint(&read("Title")), fingerprint(&read("Title")));
        assert_ne!(fingerprint(&read("Title")), fingerprint(&read("Retitled")));
    }

    /// A relay whose control service never answers (`hang`), or refuses at once.
    struct ScriptedRelay {
        hang: bool,
    }

    impl shelbi_app::source::remote::RelayLink for ScriptedRelay {
        fn host(&self) -> &str {
            "devbox"
        }
        fn is_reachable(&self) -> bool {
            true
        }
        fn silent_for(&self) -> Option<std::time::Duration> {
            self.is_reachable().then_some(std::time::Duration::ZERO)
        }
        fn open_query(&self) -> Result<shelbi_client::QueryStream, shelbi_client::ClientError> {
            Err(shelbi_client::ClientError::UnexpectedEof)
        }
        fn open_service(
            &self,
            _service: shelbi_proto::RelayService,
        ) -> Result<shelbi_client::RelayStream, shelbi_client::ClientError> {
            if self.hang {
                loop {
                    std::thread::park();
                }
            }
            Err(shelbi_client::ClientError::UnexpectedEof)
        }
        fn list_sessions(&self) -> Result<Vec<shelbi_proto::RelaySession>, shelbi_client::ClientError> {
            Ok(Vec::new())
        }
        fn open_session(&self, _short_id: &str) -> Result<shelbi_client::RelayStream, shelbi_client::ClientError> {
            Err(shelbi_client::ClientError::UnexpectedEof)
        }
    }

    /// A board with a move of `A` sent (its lane taken), and a link to send it on.
    fn a_sent_move(hang: bool) -> (BoardState, MutationJob, ProjectLink) {
        let keymaps = shelbi_state::keymap::validate_keymaps_yaml("{}", None).0;
        let mut board = BoardState::with_edits("demo", keymaps, Default::default());
        board.apply_open(super::super::board_state::tests::read(vec![
            super::super::board_state::tests::issue("A", "todo"),
        ]));
        board.apply_closed(Err("history read failed".into()));
        let job = board
            .begin_mutation(&CommandKind::MoveIssue { id: "A".into(), to_status: "review".into() })
            .unwrap();
        let link = ProjectLink::remote(
            "demo",
            std::sync::Arc::new(ScriptedRelay { hang }),
            std::sync::Arc::new(shelbi_app::source::null::NullSessions),
        );
        (board, job, link)
    }

    #[test]
    fn the_worker_frees_the_lane_with_the_views_receiver_gone() {
        // A project switch dropped the view, and its receiver with it.
        let (board, job, link) = a_sent_move(false);
        let edits = board.edits();
        let (tx, rx) = mpsc::channel();
        drop(rx);
        drop(board);
        assert!(issue_edit::lock(&edits).busy("A"));
        run_mutation(&link, "demo", job, &edits, &tx, Duration::from_secs(30));
        assert!(!issue_edit::lock(&edits).busy("A"));
    }

    #[test]
    fn a_mutation_with_no_reply_fails_after_the_deadline_and_unlocks_the_lane() {
        let (mut board, job, link) = a_sent_move(true);
        let edits = board.edits();
        let (tx, rx) = mpsc::channel();
        run_mutation(&link, "demo", job, &edits, &tx, Duration::from_millis(50));
        assert!(!issue_edit::lock(&edits).busy("A"), "the lane is free");
        let Ok(Done::Mutation { id, result }) = rx.try_recv() else {
            panic!("the view is told");
        };
        assert!(matches!(result, Err(ExecError::NoAnswer)), "{result:?}");
        board.finish_mutation(&id, result);
        assert_eq!(board.notice("A"), Some("no answer from the daemon"));
        assert!(board.pending("A").is_none());
    }
}
