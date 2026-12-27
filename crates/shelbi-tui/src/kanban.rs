//! Kanban Tasks view — rendered into the dashboard's right pane via the
//! same hidden-pane swap mechanism the other built-in views use. State is
//! read from / written to the task markdown files via `shelbi_state`; no
//! separate cache.
//!
//! In "All" mode the board renders the **canonical column set declared in
//! `workflows/statuses.yaml`**, in that file's declaration order. Empty
//! columns render with their headers so the layout stays stable as tasks
//! move through. Each task is bucketed by its resolved status id (see
//! [`resolve_task_status`]) regardless of which workflow it belongs to,
//! so a `review` column shows tasks from every workflow whose schema
//! includes a `review` status. With a workflow filter active the visible
//! column set narrows to the statuses that workflow declares (still in
//! `statuses.yaml` order — workflows cannot reorder).
//!
//! The pane is meant to outlive any one TUI process (the parent shell wraps
//! it in a `while true` loop) — so we deliberately don't bind a quit key.
//! Switching away is the palette's job.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::{
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, List, ListItem, ListState, Paragraph},
    Frame,
};
use shelbi_app::board::{
    self as board_rules, card_branch, column_label, columns_from as kanban_columns_from,
    BoardInput, BoardRules, MoreRequest, LOADING_MORE_STATUS,
};
use shelbi_app::board_search::{BoardSearch, SearchWorker};
use shelbi_app::agent_session::AgentSessionInfo;
use shelbi_app::estimate::IssueEstimate;
#[cfg(test)]
use shelbi_app::board::resolve_task_status;
use shelbi_core::{
    default_project_statuses, Column, IssuePr, PrCi, PrState,
    StatusCategory, Issue, Workflow,
};
use shelbi_state::keymap::{DisplayStyle, KanbanAction, Keymaps, PopoverAction};
use shelbi_orchestrator::transition::{
    move_issue_with, GitTransitionRunner, MoveError, MoveRequest, MoveWarning, TransitionRunner,
};
use shelbi_state::{KanbanColumnOverride, IssueFile, TrackerOwner};

use crate::theme::palette;
use crate::keymap::format_chord_or_unbound;

/// State for the Kanban TUI. Selection is `(column, row)` — `row` is the
/// index inside the currently focused column.
pub struct KanbanApp {
    pub project_name: String,
    /// What the board reads have told us (project config, workflows, statuses,
    /// the open board, the done history and its paging), folded by the same
    /// [`BoardInput`] the desktop uses. [`tasks`](Self::tasks) is the merged
    /// board on top of it, with in-flight moves overlaid.
    pub input: BoardInput,
    pub tasks: Vec<IssueFile>,
    pub selected_column: usize,
    pub selected_row: usize,
    pub last_refresh: Instant,
    pub status_line: String,
    /// When `Some`, a modal task detail popover is open for the given task id.
    /// Selection underneath stays put so closing the popover returns the
    /// cursor to the same card.
    pub popover: Option<TaskPopover>,
    /// The popover shows the per-rule trace under its board line (`w`).
    /// Closed again whenever a popover opens.
    pub popover_why: bool,
    /// A page the board asked to open (the popover's pull request). The host
    /// drains it ([`Self::take_open_url`]): the shell owns the opener.
    open_url: Option<String>,
    /// A registry command the board asked to run (the popover's Move to
    /// Linear / Make local). The host drains it ([`Self::take_command`]) and
    /// runs it through its command path.
    command: Option<shelbi_app::CommandKind>,
    /// Screen-space rects for each rendered card cell, written each frame
    /// by the renderer and read by the mouse-click handler to map a click
    /// back to a (column, row) pair.
    pub card_hits: Vec<CardHit>,
    /// When `Some`, the workspace filter dropdown is open; carries the
    /// in-flight cursor position so navigation can move through the
    /// options list. Selection only commits on Enter/Space.
    pub workspace_dropdown: Option<WorkspaceDropdown>,
    /// Screen-space rect of the filter chip in the title row, captured
    /// each frame by the renderer so a click on the chip can open the
    /// dropdown without keyboard.
    pub filter_chip_hit: Option<Rect>,
    /// Draw the title row's `+ New issue` (the single-process shell, which
    /// opens New task from it; the standalone board has no dialog).
    pub show_new_issue: bool,
    /// Where `+ New issue` was drawn last, for clicks.
    pub new_issue_hit: Option<Rect>,
    /// Hit-test entries for the open dropdown's option rows. Empty when
    /// the dropdown is closed.
    pub dropdown_hits: Vec<DropdownHit>,
    /// The active column list: one entry per status from
    /// `workflows/statuses.yaml`, in that file's declared order.
    /// Selection indices ([`KanbanApp::selected_column`]) refer to slots
    /// in this vec, and the renderer walks it left-to-right. When a
    /// workflow filter is active the list narrows to the statuses that
    /// workflow declares — still in `statuses.yaml` order. Rebuilt each
    /// refresh.
    pub all_columns: Vec<KanbanColumn>,
    /// Active workflow filter — `None` means "All workflows" (the
    /// all-view rendering). When `Some(name)`,
    /// [`KanbanApp::all_columns`] is narrowed to that single workflow's
    /// columns and tasks belonging to other workflows drop out of the
    /// board. **Per-session, not persisted** — a `shelbi reload` returns
    /// the user to "All". The filter is a momentary view choice, not a
    /// preference worth surviving across runs.
    pub workflow_filter: Option<String>,
    /// When `Some`, the workflow filter dropdown is open. Same
    /// modal-cursor shape as [`KanbanApp::workspace_dropdown`] — selection
    /// commits on Enter / click.
    pub workflow_dropdown: Option<WorkflowDropdown>,
    /// Screen-space rect of the workflow filter chip in the title row,
    /// captured each frame by the renderer so a click on the chip can
    /// open the dropdown without keyboard.
    pub workflow_chip_hit: Option<Rect>,
    /// Hit-test entries for the open workflow dropdown's option rows.
    /// Empty when the dropdown is closed.
    pub workflow_dropdown_hits: Vec<DropdownHit>,
    /// Leftmost visible column index. Stays at 0 unless the full
    /// `all_columns` list can't fit at minimum width — then the renderer
    /// scrolls horizontally to keep the selected column on screen.
    /// Tracked on the app (not the renderer) so frames stay stable as
    /// selection moves.
    pub column_scroll: usize,
    /// Last-rendered horizontal scroll window: the slice of
    /// `all_columns` that was actually drawn this frame, recorded so
    /// selection-driven scrolling can ask "is the selected column
    /// currently visible?" without redoing the layout pass.
    pub visible_columns: std::ops::Range<usize>,
    /// Merged keymaps, assigned by `run_tasks` at startup from the same
    /// load that surfaces `keys.yaml` diagnostics. The board + popover
    /// footers read this to render hints in the user's configured chords.
    /// Defaults to empty — isolated render tests that don't exercise the
    /// footers leave it so.
    pub keymaps: Keymaps,
    /// Cached host-platform chord-display convention.
    pub display_style: DisplayStyle,
    /// Screen-space rects for the header band of each visible column.
    /// Used by the mouse handler to toggle collapsed/expanded state on
    /// a click. Re-written each render call by [`render_columns`].
    pub header_hits: Vec<HeaderHit>,
    /// The "load more" fetch running on a background thread, with the receiver
    /// of its answer. [`poll_load_more`](Self::poll_load_more) folds it.
    more_fetch: Option<(MoreRequest, Receiver<Result<ClosedPageRead, String>>)>,
    /// Fetches the page after a cursor: the live read outside tests.
    more_fetcher: SharedMoreFetcher,
    /// Reads the done history from the tracker again, for the refresh key.
    history_retrier: Arc<dyn Fn(&str) + Send + Sync>,
    /// Coalesces the transient GitHub board-refresh failure so a persistent
    /// outage (the board read parks every tick) logs a bounded number of error
    /// entries instead of one per tick. See [`crate::error_report`].
    refresh_errors: crate::error_report::TransientErrorLog,
    /// Optimistic card moves whose filesystem/GitHub/git persistence is still
    /// running on a background thread, keyed by task id. Each entry carries the
    /// rollback position, the status id shown on screen, the in-flight write's
    /// receiver, and any further hops queued behind it. [`refresh`](Self::refresh)
    /// overlays `shown_status_id` onto the freshly-read board so a lagging poll
    /// never bounces the card, and [`poll_pending_moves`](Self::poll_pending_moves)
    /// (driven each event-loop tick) applies the background results — advancing
    /// to the next queued hop on success, rolling the card back on failure. See
    /// [`PendingMove`].
    pub(crate) pending_moves: HashMap<String, PendingMove>,
    /// Runs the git / GitHub side of a card move's workflow transition (the
    /// in-progress branch cut, a merge edge's gated merge and cleanup) on the
    /// background persistence thread. The live runner outside tests.
    transition_runner: SharedTransitionRunner,
    /// Optional override for how a card move is persisted. `None` (the
    /// standalone `__tasks` process) uses the direct in-process library path via
    /// [`transition_runner`](Self::transition_runner). The single-process TUI
    /// shell injects one that routes through the shelbi-app executor so moves are
    /// daemon-backed when `dev.daemon_mutations` is on, keeping the executor the
    /// single entry point for board moves.
    pub(crate) move_persister: Option<Arc<dyn MovePersister>>,
    /// The board's text search (`/`): a GitHub issue search on a GitHub
    /// board, a filter over the loaded cards otherwise. Shared with the
    /// desktop board ([`shelbi_app::board_search`]).
    pub(crate) search: BoardSearch,
    /// Runs the GitHub searches off the UI thread; started on the first one.
    search_worker: Option<SearchWorker>,
    /// The search query is being typed (`/` until Enter or Esc): printable
    /// keys edit it instead of driving the board.
    pub search_editing: bool,
    /// The card selected when the search started, put back when it's cleared.
    pre_search_selection: Option<String>,
}

/// A [`TransitionRunner`] the background persistence threads can share.
type SharedTransitionRunner = Arc<dyn TransitionRunner + Send + Sync>;

/// Fetches the done-history page after a cursor, for a project.
type SharedMoreFetcher = Arc<dyn Fn(&str, &str) -> Result<ClosedPageRead, String> + Send + Sync>;

/// How a card move is persisted off the UI thread. The default
/// ([`LibraryPersister`]) runs the shared in-process move function; a host (the
/// single-process shell) can inject one that routes through the daemon.
pub(crate) trait MovePersister: Send + Sync {
    /// Persist a move of `id` to `target`, returning the settled move or a
    /// ready-to-display error. Called on the background persistence thread.
    fn persist(&self, project: &str, id: &str, target: &Column) -> PersistResult;

    /// Reorder `id` to absolute `slot` in its column (`Shift+k`/`Shift+j`). The
    /// default writes the store directly (the standalone board); the shell's
    /// persister sends the registry's `PrioritizeIssue` through the daemon.
    fn persist_priority(&self, project: &str, id: &str, slot: u32) -> Result<(), String> {
        shelbi_state::issue_store_for(project)
            .and_then(|s| s.set_priority(id, shelbi_state::PrioMove::Set(slot)))
            .map_err(|e| e.to_string())
    }
}

/// The default persister: the shared in-process library move
/// ([`persist_move_step`]), parameterized by the app's [`TransitionRunner`].
pub(crate) struct LibraryPersister {
    runner: SharedTransitionRunner,
}

impl MovePersister for LibraryPersister {
    fn persist(&self, project: &str, id: &str, target: &Column) -> PersistResult {
        persist_move_step(project, id, target, self.runner.as_ref())
    }
}

/// The persister the single-process TUI shell injects: the shelbi-app executor is
/// the single entry point for a board move. With `dev.daemon_mutations` off it runs
/// the shared in-process move function directly (identical to [`LibraryPersister`]
/// with the live git runner); with it on it routes the move through the daemon's
/// control socket (`shelbi_app::execute_mutation`), where the daemon runs the same
/// gated merge and workflow actions. Either way the board's optimistic move and
/// rollback (owned by [`KanbanApp`]) are unchanged.
pub(crate) struct ExecutorMovePersister;

impl MovePersister for ExecutorMovePersister {
    fn persist(&self, project: &str, id: &str, target: &Column) -> PersistResult {
        let mutation = shelbi_app::Mutation::MoveIssue {
            project: project.to_string(),
            id: id.to_string(),
            to_status: target.as_str().to_string(),
        };
        // The daemon streams output lines (e.g. the gated merge's progress);
        // the board shows its own optimistic move, so we only need the final
        // outcome. A failure maps to a ready-to-display error.
        let mut sink = |_stream, _line: &str| {};
        shelbi_app::execute_mutation(&mutation, &mut sink)
            .map(|()| PersistedMove::default())
            .map_err(|e| format!("move failed: {e}"))
    }

    fn persist_priority(&self, project: &str, id: &str, slot: u32) -> Result<(), String> {
        let kind = shelbi_app::CommandKind::PrioritizeIssue {
            id: id.to_string(),
            position: slot,
        };
        let shelbi_app::Effect::Mutate(mutation) = kind.effect_with_project(project) else {
            return Err("reorder is not a daemon mutation".to_string());
        };
        shelbi_app::execute_mutation(&mutation, &mut |_stream, _line: &str| {})
            .map_err(|e| e.to_string())
    }
}

/// What a card move's background persistence reports back on success.
#[derive(Debug, Default)]
pub(crate) struct PersistedMove {
    /// The gated merge's result line, when the edge crossed declares `merge`.
    merged: Option<String>,
    /// The merge landed and the card moved, but a remaining edge action
    /// (`delete_branch`, a `run:` command) failed.
    cleanup_error: Option<String>,
}

/// The result of one background persistence step: the settled move, or a
/// ready-to-display error.
type PersistResult = std::result::Result<PersistedMove, String>;

/// One task's in-flight optimistic move. The card is already shown in
/// `shown_status_id`'s column; this tracks what still has to land on disk and
/// where to snap the card back if it doesn't.
///
/// Persistence is **serialized per task id**: a single write runs at a time and
/// further hops wait in `queue`, so rapid repeated moves of the same card
/// (`L L L`) land in press order and the final persisted status matches the
/// screen. Different cards keep independent entries and run concurrently.
pub(crate) struct PendingMove {
    /// The last position known persisted on disk — the rollback target. Starts
    /// at the card's real column when the chain began and advances as each hop
    /// lands, so a mid-chain failure snaps the card back to what actually made
    /// it to disk, not all the way to the chain's origin.
    confirmed: Column,
    /// The status id the card is optimistically shown in right now (the latest
    /// requested target). Overlaid on refreshed board data until the backing
    /// write is confirmed.
    shown_status_id: String,
    /// The target of the write currently running, paired with its result
    /// receiver. `None` once every queued hop has landed and the entry is only
    /// waiting for a refresh to confirm `shown_status_id` on disk.
    rx: Option<(Column, Receiver<PersistResult>)>,
    /// Further targets to persist, in press order, once the in-flight write
    /// finishes. Coalescing happens naturally: the screen already shows the
    /// latest hop, and each queued write runs in turn.
    queue: VecDeque<Column>,
}

/// One rendered column header's screen-space rectangle plus the index
/// of the column it covers. Captured each frame by the column renderer
/// so a click on either the horizontal banner of an expanded column
/// or the rotated label of a collapsed one routes to the same toggle.
#[derive(Clone, Copy, Debug)]
pub struct HeaderHit {
    pub area: Rect,
    pub col_idx: usize,
}

/// Resolved collapse state for one column on a given frame (Auto / explicit
/// collapsed / explicit expanded). Shared with the desktop board; see
/// [`shelbi_app::board::ColumnExpansion`].
pub use shelbi_app::board::ColumnExpansion;

/// Workspace filter applied to the visible cards, mirrored to
/// `state.json::workspace_filter`. Shared with the desktop board; see
/// [`shelbi_app::board::WorkspaceFilter`].
pub use shelbi_app::board::WorkspaceFilter;

/// One entry rendered in the open workspace dropdown (`filter: None` is the
/// "All workspaces" row) with its card count. Order matches the rendered
/// options list, so the dropdown cursor and this slice share an index.
pub type DropdownOption = shelbi_app::board::WorkspaceOption;

/// State carried while the workspace filter dropdown is open. Lives only
/// for the lifetime of the popover — selecting an option closes it and
/// drops this back to `None`.
#[derive(Debug, Clone)]
pub struct WorkspaceDropdown {
    /// Cursor row inside the options list; never out of range because
    /// [`KanbanApp::open_workspace_dropdown`] seeds it from the active
    /// filter and the nav methods clamp.
    pub cursor: usize,
}

/// State carried while the workflow filter dropdown is open. Mirrors
/// [`WorkspaceDropdown`] — just a cursor — but split into its own struct
/// so the two dropdowns can't be confused at the call site and so a
/// future workflow-only field (e.g. a filter substring) has somewhere
/// to live.
#[derive(Debug, Clone)]
pub struct WorkflowDropdown {
    /// Cursor row inside the workflow options list; seeded from the
    /// active filter by [`KanbanApp::open_workflow_dropdown`].
    pub cursor: usize,
}

/// One entry rendered in the workflow filter dropdown (`filter: None` is the
/// "All workflows" row) with its card count.
pub type WorkflowDropdownOption = shelbi_app::board::WorkflowOption;

/// One option row's hit-test rect. Captured each frame by the dropdown
/// renderer so a click can map a screen coordinate back to an option
/// index in the rendered options list.
#[derive(Clone, Copy, Debug)]
pub struct DropdownHit {
    pub area: Rect,
    pub option_idx: usize,
}

/// One rendered card's screen-space rectangle and its column/row index in
/// the kanban model. Recorded each frame so click handling and keyboard
/// selection share the same source of truth for which card sits where.
#[derive(Clone, Copy, Debug)]
pub struct CardHit {
    pub area: Rect,
    pub col_idx: usize,
    pub row_idx: usize,
}

/// One column in the kanban view — a status from `workflows/statuses.yaml`.
///
/// Columns are project-wide (not bound to any workflow): a single
/// `review` column shows tasks from every workflow whose schema includes
/// a `review` status. The status's [`StatusCategory`] is mirrored here so
/// the renderer can colour the header using the stock palette (Backlog
/// grey, Ready blue, Active yellow…). A card moves to this column by its
/// [`status_id`](KanbanColumn::status_id) — the destination status id is
/// the move target verbatim, so any column (including `canceled`) can hold
/// a card.
pub type KanbanColumn = shelbi_app::view::ColumnDef;

/// State for the open task detail popover. We key by task id (not column/row
/// indices) so a background refresh that reorders cards doesn't swap the
/// popover's contents under the user.
pub struct TaskPopover {
    pub task_id: String,
    pub scroll: u16,
    /// Where the pull-request row landed in the last draw, for clicks. `None`
    /// when the task has none to open.
    pub pr_row: Option<Rect>,
}

/// Everything one board refresh reads off disk / the daemon index. Produced by
/// [`KanbanApp::read_board_data`] (pure IO, safe on a background worker) and
/// folded into the app by [`KanbanApp::apply_board_data`] on the UI thread. The
/// read itself is shared with the desktop board
/// ([`shelbi_orchestrator::workspace::read_board_with_sessions`]).
pub(crate) type BoardData = shelbi_app::board::BoardRead;

/// The on-demand terminal `done`/`canceled` page a refresh read, from
/// [`KanbanApp::read_closed_page`] on its own refresher.
pub(crate) type ClosedPageRead = shelbi_app::board::ClosedPage;

use shelbi_app::board::BoardOutcome;

impl KanbanApp {
    pub fn new(project_name: impl Into<String>) -> Self {
        // Seed `all_columns` with the canonical six-status default so a
        // brand-new app pre-`refresh` already paints a board (and
        // exercises the same code path as a refresh that found exactly
        // the default `statuses.yaml` on disk). Tests that drive the app
        // directly without calling `refresh` also benefit — they don't
        // have to populate `all_columns` by hand to navigate.
        let project_statuses = default_project_statuses();
        let all_columns = kanban_columns_from(&project_statuses, None);
        Self {
            project_name: project_name.into(),
            input: BoardInput {
                loading: false,
                ..BoardInput::default()
            },
            tasks: Vec::new(),
            selected_column: 0,
            selected_row: 0,
            last_refresh: Instant::now() - Duration::from_secs(60),
            status_line: String::new(),
            popover: None,
            popover_why: false,
            open_url: None,
            command: None,
            card_hits: Vec::new(),
            workspace_dropdown: None,
            filter_chip_hit: None,
            show_new_issue: false,
            new_issue_hit: None,
            dropdown_hits: Vec::new(),
            all_columns,
            workflow_filter: None,
            workflow_dropdown: None,
            workflow_chip_hit: None,
            workflow_dropdown_hits: Vec::new(),
            column_scroll: 0,
            visible_columns: 0..0,
            keymaps: Keymaps::default(),
            display_style: DisplayStyle::detect(),
            header_hits: Vec::new(),
            more_fetch: None,
            more_fetcher: Arc::new(board_rules::load_more_closed),
            history_retrier: Arc::new(|project| {
                let _ = board_rules::retry_closed_page(project);
            }),
            refresh_errors: crate::error_report::TransientErrorLog::new("github"),
            pending_moves: HashMap::new(),
            transition_runner: Arc::new(GitTransitionRunner),
            move_persister: None,
            search: BoardSearch::new(),
            search_worker: None,
            search_editing: false,
            pre_search_selection: None,
        }
    }

    /// Set the status line to a one-shot user-facing error AND record it to the
    /// project's persistent error log (best-effort, tagged `kanban`), so it
    /// survives the next status-line overwrite / a restart and lights the
    /// sidebar's unread-errors button. The status line keeps showing the raw
    /// message exactly as before.
    fn fail_status(&mut self, message: String) {
        crate::error_report::log_error(&self.project_name, "kanban", &message);
        self.status_line = message;
    }

    /// Variant of [`fail_status`](Self::fail_status) for the transient GitHub
    /// board-refresh failure: the status line still shows the raw message every
    /// tick, but the persistent log is *coalesced* so a standing outage can't
    /// flood it (tagged `github`).
    fn fail_refresh(&mut self, message: String) {
        if let Some(line) = self.refresh_errors.fail(&message, chrono::Utc::now()) {
            crate::error_report::log_error(&self.project_name, "github", &line);
        }
        self.status_line = message;
    }

    /// Note a successful board refresh, logging a single "recovered" line if the
    /// refresh had been failing. A no-op on an already-healthy stream.
    fn clear_refresh_error(&mut self) {
        if let Some(line) = self.refresh_errors.recover() {
            crate::error_report::log_error(&self.project_name, "github", &line);
        }
    }

    /// The label shown in the board title: the project's `display_name` when
    /// set, otherwise the slug `project_name`. Mirrors
    /// [`shelbi_core::Project::display_label`].
    pub fn display_label(&self) -> &str {
        self.input.display_name.as_deref().unwrap_or(&self.project_name)
    }

    /// Borrow the keymaps the footers render hints from. Populated by
    /// `run_tasks`; empty by default.
    pub fn keymaps(&self) -> &Keymaps {
        &self.keymaps
    }

    /// Cached host-platform chord-display convention.
    pub fn display_style(&self) -> DisplayStyle {
        self.display_style
    }

    /// Hit-test a screen coordinate against the most recently rendered cards.
    /// Returns `(col_idx, row_idx)` for the card under the point, or `None`
    /// if the click missed every card (including clicks on column headers,
    /// the footer, or empty space below the last card).
    pub fn card_at(&self, x: u16, y: u16) -> Option<(usize, usize)> {
        if self.header_at(x, y).is_some() {
            return None;
        }

        self.card_hits.iter().find_map(|hit| {
            let r = hit.area;
            let in_x = x >= r.x && x < r.x.saturating_add(r.width);
            let in_y = y >= r.y && y < r.y.saturating_add(r.height);
            (in_x && in_y).then_some((hit.col_idx, hit.row_idx))
        })
    }

    /// Hit-test a screen coordinate against the most recently rendered
    /// column headers. Returns the column index whose header band
    /// (horizontal banner of an expanded column or the rotated label /
    /// count strip of a collapsed one) covers the point. Used by the
    /// mouse handler to route a header click to the collapse toggle.
    pub fn header_at(&self, x: u16, y: u16) -> Option<usize> {
        self.header_hits.iter().find_map(|hit| {
            let r = hit.area;
            let in_x = x >= r.x && x < r.x.saturating_add(r.width);
            let in_y = y >= r.y && y < r.y.saturating_add(r.height);
            (in_x && in_y).then_some(hit.col_idx)
        })
    }

    /// Persistence-key scope for a column override. Combines the column's
    /// owning view (the active workflow filter, or `default` when no filter
    /// is active) with the column's `status_id` so a `review` column in two
    /// different workflows tracks its expansion state independently.
    fn override_key_for(&self, col_idx: usize) -> Option<String> {
        let col = self.all_columns.get(col_idx)?;
        let workflow = self
            .workflow_filter
            .as_deref()
            .unwrap_or(&self.input.default_workflow_name);
        Some(shelbi_state::kanban_column_override_key(
            workflow,
            &col.status_id,
        ))
    }

    /// Resolved collapse state for column slot `col_idx`. Explicit
    /// overrides win; an absent override resolves to `Auto` (the
    /// renderer collapses on empty / expands otherwise).
    pub fn column_expansion(&self, col_idx: usize) -> ColumnExpansion {
        match self
            .override_key_for(col_idx)
            .and_then(|k| self.input.column_overrides.get(&k))
        {
            Some(KanbanColumnOverride::Collapsed) => ColumnExpansion::Collapsed,
            Some(KanbanColumnOverride::Expanded) => ColumnExpansion::Expanded,
            None => ColumnExpansion::Auto,
        }
    }

    /// Whether column slot `col_idx` should render in its collapsed
    /// (rotated-label) form on the current frame. Resolves the
    /// auto-default by consulting the column's task count.
    pub fn is_column_collapsed(&self, col_idx: usize) -> bool {
        let count = self.column_tasks(col_idx).len();
        self.column_expansion(col_idx).is_collapsed(count)
    }

    /// Flip column slot `col_idx` between collapsed and expanded. The
    /// override that lands on disk is the OPPOSITE of the column's
    /// currently-rendered state — so clicking an empty column (auto →
    /// collapsed) sets the explicit-expanded override, and clicking
    /// a non-empty column (auto → expanded) sets the explicit-collapsed
    /// override. Subsequent clicks alternate between the two explicit
    /// states; the column never silently slides back to `Auto`. Best-
    /// effort on the disk write — view state shouldn't block the UI on
    /// a transient FS error.
    pub fn toggle_column(&mut self, col_idx: usize) {
        let Some(key) = self.override_key_for(col_idx) else {
            return;
        };
        let new_state = if self.is_column_collapsed(col_idx) {
            KanbanColumnOverride::Expanded
        } else {
            KanbanColumnOverride::Collapsed
        };
        self.input.column_overrides.insert(key.clone(), new_state);
        let col = self.all_columns[col_idx].clone();
        let workflow = self
            .workflow_filter
            .clone()
            .unwrap_or_else(|| self.input.default_workflow_name.clone());
        if let Err(e) = shelbi_state::set_kanban_column_override(
            &self.project_name,
            &workflow,
            &col.status_id,
            Some(new_state),
        ) {
            self.fail_status(format!("column override persist failed: {e}"));
        }
    }

    /// Move selection to the given card and open its popover. Used by the
    /// click handler so it routes through the same path as ENTER/SPACE.
    pub fn open_popover_at(&mut self, col_idx: usize, row_idx: usize) {
        self.selected_column = col_idx;
        self.selected_row = row_idx;
        self.open_popover();
    }

    pub fn popover_is_open(&self) -> bool {
        self.popover.is_some()
    }

    /// Look up the task currently shown in the popover, if any. Returns
    /// `None` if the popover is closed OR if the task has since vanished
    /// from disk (e.g. deleted by another process between refreshes).
    pub fn popover_task(&self) -> Option<&IssueFile> {
        let id = &self.popover.as_ref()?.task_id;
        self.tasks.iter().find(|tf| &tf.task.id == id)
    }

    /// Open the popover for the currently selected card. No-op if the
    /// focused column is empty.
    pub fn open_popover(&mut self) {
        let Some(tf) = self.selected_task() else {
            return;
        };
        self.popover = Some(TaskPopover {
            task_id: tf.task.id.clone(),
            scroll: 0,
            pr_row: None,
        });
        self.popover_why = false;
    }

    pub fn close_popover(&mut self) {
        self.popover = None;
    }

    /// The popover's `w`: show or hide why the card is on the board, rule by
    /// rule (`Plans/tracker-matching-rules.md` §5). A card the board rules
    /// say nothing about says so on the status line.
    pub fn toggle_popover_why(&mut self) {
        let Some(id) = self.popover.as_ref().map(|p| p.task_id.clone()) else {
            return;
        };
        match self.input.board_reason(&id) {
            Some(reason) if !reason.rows.is_empty() => self.popover_why = !self.popover_why,
            Some(reason) => self.status_line = format!("{id}: {}", reason.line),
            None => self.status_line = format!("{id}: this board has no board rules to explain"),
        }
    }

    /// Ask to open the popover task's pull request in the browser.
    pub fn open_popover_pr(&mut self) {
        let Some(tf) = self.popover_task() else {
            return;
        };
        match shelbi_app::board::task_pr(&tf.task).and_then(|pr| pr.url) {
            Some(url) => self.open_url = Some(url),
            None => self.status_line = "this card has no pull request to open".to_string(),
        }
    }

    /// Whether (`column`, `row`) is on the popover's pull-request row.
    pub fn popover_pr_row_at(&self, column: u16, row: u16) -> bool {
        self.popover
            .as_ref()
            .and_then(|p| p.pr_row)
            .is_some_and(|r| r.contains(ratatui::layout::Position::new(column, row)))
    }

    /// The page the board asked to open since the last call.
    pub fn take_open_url(&mut self) -> Option<String> {
        self.open_url.take()
    }

    /// The popover's Move to Linear / Make local (`t`): move the open card
    /// between the tracker and Shelbi's board, keeping its id
    /// ([`shelbi_app::issue_home`]). Refused, on the status line, for a
    /// card a workspace is working on or a closed one, and on a project
    /// without a tracker.
    pub fn popover_move_home(&mut self) {
        let Some(id) = self.popover.as_ref().map(|p| p.task_id.clone()) else {
            return;
        };
        let Some(to) = shelbi_app::issue_home::target(&self.input, &id) else {
            self.status_line = "this project has no issue tracker to move it to".to_string();
            return;
        };
        if let Some(why) = shelbi_app::issue_home::move_refusal(&self.input, &id) {
            self.status_line = format!("{id}: {why}");
            return;
        }
        self.status_line = format!("{id}: {}", shelbi_app::issue_home::progress_label(to));
        self.command = Some(shelbi_app::CommandKind::MoveIssueHome { id, to });
    }

    /// The popover's move hint: "Move to Linear" / "Make local", when the
    /// open card can move at all.
    fn popover_move_label(&self, tf: &IssueFile) -> Option<String> {
        let to = shelbi_app::issue_home::target(&self.input, &tf.task.id)?;
        Some(shelbi_app::issue_home::label(to, self.input.tracker).to_string())
    }

    /// The command the board asked to run since the last call.
    pub fn take_command(&mut self) -> Option<shelbi_app::CommandKind> {
        self.command.take()
    }

    pub fn popover_scroll_up(&mut self) {
        if let Some(p) = self.popover.as_mut() {
            p.scroll = p.scroll.saturating_sub(1);
        }
    }

    pub fn popover_scroll_down(&mut self) {
        if let Some(p) = self.popover.as_mut() {
            p.scroll = p.scroll.saturating_add(1);
        }
    }

    pub fn popover_scroll_page_up(&mut self) {
        if let Some(p) = self.popover.as_mut() {
            p.scroll = p.scroll.saturating_sub(10);
        }
    }

    pub fn popover_scroll_page_down(&mut self) {
        if let Some(p) = self.popover.as_mut() {
            p.scroll = p.scroll.saturating_add(10);
        }
    }

    pub fn popover_scroll_home(&mut self) {
        if let Some(p) = self.popover.as_mut() {
            p.scroll = 0;
        }
    }

    /// Resolved `(workflow, status)` pair for column slot `idx`. Returns
    /// the last slot when `idx` overshoots — the same clamp-to-end the
    /// legacy `Column::ALL[idx.min(_)]` implementation had — so callers
    /// that pass a stale selection index still get a usable column.
    /// Never returns `None`: `all_columns` is seeded with the default
    /// workflow in [`Self::new`] and rebuilt to at least the canonical
    /// default on every refresh.
    pub fn column(&self, idx: usize) -> &KanbanColumn {
        let last = self.all_columns.len().saturating_sub(1);
        &self.all_columns[idx.min(last)]
    }

    pub fn column_tasks(&self, col_idx: usize) -> Vec<&IssueFile> {
        let ac = self.column(col_idx);
        let mut tasks: Vec<&IssueFile> = self
            .tasks
            .iter()
            .filter(|tf| self.task_matches_filter(tf))
            .filter(|tf| self.task_belongs_to(&tf.task, ac))
            .filter(|tf| self.task_matches_search(tf))
            .collect();
        // Done shows most-recently-completed first; other columns keep their
        // priority order (the natural order of `self.tasks`). Shared rule.
        board_rules::sort_column_cards(ac.category, &mut tasks);
        tasks
    }

    /// True when `task` lives in the column `ac` — i.e. its resolved
    /// status id (looked up against its owning workflow) equals
    /// `ac.status_id`. Tasks from different workflows can share a
    /// column when both workflows declare the same status id. Tasks
    /// whose declared workflow is missing from `self.input.workflows` fall
    /// back to the legacy [`Column`]-derived id so they still show up
    /// somewhere instead of vanishing.
    ///
    /// When [`Self::workflow_filter`] is set, tasks whose
    /// `workflow_or_default()` doesn't match are filtered out — even
    /// if their resolved status id matches a visible column. This is
    /// what makes the filter actually narrow the board (otherwise two
    /// workflows that both declare `review` would share that column).
    fn task_belongs_to(&self, task: &Issue, ac: &KanbanColumn) -> bool {
        if let Some(name) = &self.workflow_filter {
            if self.task_workflow_name(task) != name.as_str() {
                return false;
            }
        }
        self.resolved_status_id(task) == ac.status_id
    }

    fn task_workflow_name<'a>(&'a self, task: &'a Issue) -> &'a str {
        task.workflow
            .as_deref()
            .unwrap_or(&self.input.default_workflow_name)
    }

    /// The shared workflow-aware lookups over this board's workflows.
    fn rules(&self) -> BoardRules<'_> {
        BoardRules {
            workflows: &self.input.workflows,
            default_workflow_name: &self.input.default_workflow_name,
        }
    }

    /// Resolve a task to its status id. Prefers the task's own workflow,
    /// then the default workflow, then the legacy column-derived id as
    /// a last-resort fallback ([`BoardRules::resolved_status_id`]).
    fn resolved_status_id(&self, task: &Issue) -> String {
        self.rules().resolved_status_id(task)
    }

    /// True when `tf` passes the active workspace filter. With no filter
    /// active everything passes; otherwise the task's `assigned_to`
    /// must match the filter's predicate.
    fn task_matches_filter(&self, tf: &IssueFile) -> bool {
        match &self.input.workspace_filter {
            None => true,
            Some(f) => f.matches(tf.task.assigned_to.as_deref()),
        }
    }

    /// True when `tf` shows under the text search (every card with no query):
    /// GitHub's matches once they land, else the query over the card's title,
    /// id and branch ([`BoardSearch::shows`]).
    fn task_matches_search(&self, tf: &IssueFile) -> bool {
        if !self.search.is_active() {
            return true;
        }
        let branch = card_branch(&tf.task, &self.input.workflows, self.task_workflow_name(&tf.task));
        self.search.shows(&tf.task.title, &tf.task.id, branch.as_deref())
    }

    /// Snapshot of every task's column, for the blocked derivation. Built
    /// each render call from the in-memory tasks slice — cheap and avoids
    /// a stale cache.
    fn task_columns(&self) -> HashMap<String, Column> {
        self.tasks
            .iter()
            .map(|tf| (tf.task.id.clone(), tf.task.column.clone()))
            .collect()
    }

    pub fn selected_task(&self) -> Option<&IssueFile> {
        let col_tasks = self.column_tasks(self.selected_column);
        col_tasks.get(self.selected_row).copied()
    }

    pub fn refresh(&mut self) {
        let data = Self::read_board_data(&self.project_name);
        self.apply_board_data(data);
        self.retry_history();
    }

    /// Read the done history from the tracker again now, when the last try
    /// failed: the refresh key is the done column's Retry. It runs off the UI
    /// thread, and the closed refresher's next read shows how it went.
    fn retry_history(&mut self) {
        let closed = &mut self.input.closed;
        if closed.stale().is_none() && closed.failure().is_none() {
            return;
        }
        closed.mark_retrying();
        let (retry, project) = (self.history_retrier.clone(), self.project_name.clone());
        std::thread::spawn(move || retry(&project));
    }

    /// Read everything one board refresh needs — off the UI thread when the caller
    /// is the single-process shell. Pure IO: it reads the project, the project
    /// state snapshot, the workflows, `statuses.yaml`, and the board (plus the
    /// on-demand terminal history page). The fold happens in
    /// [`apply_board_data`](Self::apply_board_data).
    ///
    /// The **open** columns come from the daemon-owned `board-index.json`
    /// (`Plans/github-issue-caching-and-rate-limits.md` §5) via `read_board_report`
    /// — never a per-pane backend sweep, so a `__tasks` pane issues no `gh api`
    /// list of its own. On a cold process with no index published yet the read
    /// returns `Cold` without blocking.
    pub(crate) fn read_board_data(project_name: &str) -> BoardData {
        shelbi_orchestrator::workspace::read_board_with_sessions(project_name)
    }

    /// Read the first page of terminal `done`/`canceled` history for `project` —
    /// the on-demand closed column (`gh-cache-p2-done-column-on-demand`). Split
    /// off the core board read ([`read_board_data`](Self::read_board_data)) onto
    /// its own refresher: it is the one read that can hit the backend (a live
    /// fetch when no `done-history.json` is saved on this computer yet),
    /// so keeping it off the core snapshot means the open board, sidebar and
    /// machines paint from their fast local caches without waiting on it. Served
    /// from the done-history cache otherwise, so this adds no backend request
    /// volume beyond what that cache already does. `Err` when the store can't be
    /// built or the read fails: before any page landed the done column says so,
    /// after one it keeps the last-known lanes.
    pub(crate) fn read_closed_page(project: &str) -> Result<ClosedPageRead, String> {
        shelbi_app::board::read_closed_page(project)
    }

    /// Fold a freshly-read [`BoardData`] into the app — the in-memory half of a
    /// refresh. Cheap and never blocks, so the shell can call it on its UI thread
    /// after reading the data on a worker. Reproduces exactly what the old inline
    /// `refresh` did (status/error lines, the cold loading overlay, the terminal
    /// history merge, selection clamp, and the optimistic-move reconcile).
    pub(crate) fn apply_board_data(&mut self, data: BoardData) {
        // The fold is shared. What it reports, and how, is the TUI's: a failed
        // config load logs, and a failing board read logs coalesced.
        let workflows_error = data.workflows.as_ref().err().cloned();
        let statuses_error = data.project_statuses.as_ref().err().cloned();
        let board = match &data.board {
            BoardOutcome::Failed(msg) => Err(msg.clone()),
            BoardOutcome::Cold { .. } => Ok(false),
            BoardOutcome::Warm { .. } => Ok(true),
        };
        self.input.apply_open(data);
        self.search.set_remote(self.input.remote_search, Instant::now());
        if let Some(msg) = workflows_error {
            self.fail_status(msg);
        }
        if let Some(msg) = statuses_error {
            self.fail_status(msg);
        }
        self.all_columns = self.compute_all_columns();

        match board {
            Err(msg) => self.fail_refresh(msg),
            Ok(warm) => {
                // A board read that returned (cold, warm or stale) is a healthy
                // refresh: log a single "recovered" line if it had been parked.
                self.clear_refresh_error();
                self.last_refresh = Instant::now();
                if warm {
                    self.rebuild_tasks();
                    self.clamp_selection();
                }
            }
        }

        // Re-apply any in-flight optimistic moves onto the just-read board so a
        // poll that landed before a background write finished never bounces a card
        // back to its old column (and drop entries the board now agrees with).
        self.reconcile_pending_moves();
    }

    /// Fold a closed-page read (its own refresher, [`read_closed_page`](Self::read_closed_page))
    /// into the terminal `done`/`canceled` lanes without touching the open board.
    /// A failure (the store couldn't be built or the fetch failed) before any
    /// page landed shows in the done column until a read succeeds; after one,
    /// it keeps the last-known lanes rather than blanking the column on a blip.
    /// Fills in progressively after the open board, so a stale-cache GraphQL fetch
    /// never delays the board's first paint.
    pub(crate) fn apply_closed_page(&mut self, closed: Result<ClosedPageRead, String>) {
        self.input.apply_closed(closed);
        self.rebuild_tasks();
        self.clamp_selection();
        // A late closed-page fill can land a card an in-flight move targets, so
        // re-assert the optimistic overlay (same as the core board apply).
        self.reconcile_pending_moves();
    }

    /// Recompute [`tasks`](Self::tasks) from the independently-read open board and
    /// terminal history. The board index is the **open** board — it deliberately
    /// omits the terminal history so a render never pays a `state=all` sweep — so
    /// the first done-history page and any user-paged extras are merged on top.
    /// Deduped by id (open wins) so the local `file_system` backend, whose open
    /// board already returns the full board, is unaffected.
    ///
    /// An active search's hits the board hasn't loaded (GitHub matches beyond
    /// the loaded done page, say) are merged last, the board's copy winning.
    fn rebuild_tasks(&mut self) {
        self.input.set_search_hits(&self.search);
        self.tasks = self.input.tasks();
    }

    /// Whether the done column offers "load more": more terminal history (the
    /// on-demand closed page reported a next cursor), or, while a GitHub
    /// search's results show, another page of them. Drives both the rendered
    /// "load more" row and whether [`load_more_done`](Self::load_more_done)
    /// does anything.
    pub fn has_more_done(&self) -> bool {
        if self.search.showing_results() {
            return self.search.status().is_some_and(|s| s.has_more);
        }
        self.input.closed.has_more()
    }

    /// Whether the done column's "load more" is fetching: the history's next
    /// page, or the next page of a GitHub search's results.
    pub fn loading_more_done(&self) -> bool {
        if self.search.showing_results() {
            return self.search.status().is_some_and(|s| s.searching);
        }
        self.input.closed.fetching()
    }

    // ---- text search ------------------------------------------------------

    /// Start typing a search query (`/`).
    pub fn begin_search(&mut self) {
        self.search_editing = true;
    }

    /// Stop typing the query, keeping it (Enter): the keys drive the board
    /// again, over the cards the search left.
    pub fn end_search_editing(&mut self) {
        self.search_editing = false;
    }

    /// Set the search query. The board shows the matches as the query
    /// changes (a GitHub search goes out after a pause in typing; see
    /// [`poll_search`](Self::poll_search)). Starting a search remembers the
    /// selected card and clearing it puts that back; while it's active a
    /// selection that drops out lands on the first match.
    pub fn set_search(&mut self, query: &str) {
        let was_active = self.search.is_active();
        if !was_active {
            self.pre_search_selection = self.selected_task().map(|tf| tf.task.id.clone());
        }
        if !self.search.set_query(query, Instant::now()) {
            return;
        }
        self.rebuild_tasks();
        if was_active && !self.search.is_active() {
            if let Some(id) = self.pre_search_selection.take() {
                self.select_task(&id);
            }
            self.clamp_selection();
            return;
        }
        self.select_first_match();
    }

    /// Clear the search and stop typing it (Esc).
    pub fn clear_search(&mut self) {
        self.search_editing = false;
        self.set_search("");
    }

    /// Put the selection on card `id` when it's on the board.
    fn select_task(&mut self, id: &str) {
        for col in 0..self.all_columns.len() {
            if let Some(row) = self.column_tasks(col).iter().position(|tf| tf.task.id == id) {
                self.selected_column = col;
                self.selected_row = row;
                return;
            }
        }
    }

    /// Keep the selection on a card: when the selected one dropped out of
    /// the search, the first card left.
    fn select_first_match(&mut self) {
        self.clamp_selection();
        if self.selected_task().is_none() {
            if let Some(col) = (0..self.all_columns.len()).find(|&c| !self.column_tasks(c).is_empty()) {
                self.selected_column = col;
                self.selected_row = 0;
            }
        }
    }

    /// Send the GitHub search that's due and fold in the answers: the event
    /// loop's per-tick call. True when the board changed (redraw). Never
    /// blocks; a local board never starts the worker.
    pub fn poll_search(&mut self) -> bool {
        if self.search.is_due() && self.search_worker.is_none() {
            self.search_worker = Some(SearchWorker::tracker(self.project_name.clone()));
        }
        let Some(worker) = &self.search_worker else {
            return false;
        };
        if !self.search.pump(worker, Instant::now()) {
            return false;
        }
        self.rebuild_tasks();
        self.select_first_match();
        true
    }

    /// Fetch the next page of terminal `done`/`canceled` history — the "load
    /// more" action (§4). A live, uncached fetch (the cached page is only ever
    /// the first 50), so it is explicit and user-driven, and runs on a background
    /// thread: [`poll_load_more`](Self::poll_load_more) folds the answer. A no-op
    /// when no more history is available or a fetch is already running.
    pub fn load_more_done(&mut self) {
        // While a GitHub search's results show, "load more" pages them.
        if self.search.showing_results() {
            if let Some(req) = self.search.load_more() {
                let project = self.project_name.clone();
                self.search_worker
                    .get_or_insert_with(|| SearchWorker::tracker(project))
                    .send(req);
            }
            return;
        }
        let Some(request) = self.input.closed.begin_more() else {
            return;
        };
        self.status_line = LOADING_MORE_STATUS.to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        let fetch = self.more_fetcher.clone();
        let project = self.project_name.clone();
        let cursor = request.cursor.clone();
        std::thread::spawn(move || {
            let _ = tx.send(fetch(&project, &cursor));
        });
        self.more_fetch = Some((request, rx));
    }

    /// Fold the running "load more" fetch's answer, if it's in; true when the
    /// board needs a repaint. Never blocks: called from the event loop's tick.
    pub fn poll_load_more(&mut self) -> bool {
        let Some((_, rx)) = &self.more_fetch else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("load more failed: the fetch stopped".to_string()),
        };
        let Some((request, _)) = self.more_fetch.take() else {
            return false;
        };
        if self.status_line == LOADING_MORE_STATUS {
            self.status_line.clear();
        }
        if let Err(e) = self.input.finish_more(&request, result) {
            self.fail_status(e);
        }
        self.rebuild_tasks();
        self.clamp_selection();
        self.reconcile_pending_moves();
        true
    }

    /// Options shown in the workspace dropdown — `All`, then each workspace
    /// in YAML order, then `Unassigned` if any task lacks an
    /// `assigned_to`. Counts are computed against the unfiltered task
    /// list so a workspace with zero matching cards still appears
    /// (otherwise the user couldn't pick it to clear a previously-set
    /// filter on another workspace).
    pub fn dropdown_options(&self) -> Vec<DropdownOption> {
        board_rules::workspace_options(&self.tasks, &self.input.workspaces)
    }

    /// Index of the option that matches the active filter, used to seed
    /// the dropdown cursor when it opens. Falls back to the "All" row
    /// (idx 0) if the active filter no longer appears in the options —
    /// e.g. a workspace was removed from project.yaml while a filter on it
    /// was still persisted.
    fn current_filter_idx(&self, opts: &[DropdownOption]) -> usize {
        opts.iter()
            .position(|o| o.filter == self.input.workspace_filter)
            .unwrap_or(0)
    }

    pub fn workspace_dropdown_is_open(&self) -> bool {
        self.workspace_dropdown.is_some()
    }

    pub fn open_workspace_dropdown(&mut self) {
        let opts = self.dropdown_options();
        let cursor = self.current_filter_idx(&opts);
        self.workspace_dropdown = Some(WorkspaceDropdown { cursor });
    }

    pub fn close_workspace_dropdown(&mut self) {
        self.workspace_dropdown = None;
    }

    pub fn toggle_workspace_dropdown(&mut self) {
        if self.workspace_dropdown_is_open() {
            self.close_workspace_dropdown();
        } else {
            self.open_workspace_dropdown();
        }
    }

    pub fn dropdown_nav_up(&mut self) {
        let n = self.dropdown_options().len();
        if n == 0 {
            return;
        }
        if let Some(d) = self.workspace_dropdown.as_mut() {
            d.cursor = if d.cursor == 0 { n - 1 } else { d.cursor - 1 };
        }
    }

    pub fn dropdown_nav_down(&mut self) {
        let n = self.dropdown_options().len();
        if n == 0 {
            return;
        }
        if let Some(d) = self.workspace_dropdown.as_mut() {
            d.cursor = (d.cursor + 1) % n;
        }
    }

    /// Commit the cursor's option as the active filter and close the
    /// dropdown. Persists to `state.json` so the chip survives a
    /// respawn.
    pub fn dropdown_select(&mut self) {
        let opts = self.dropdown_options();
        let Some(d) = self.workspace_dropdown.as_ref() else {
            return;
        };
        let Some(opt) = opts.get(d.cursor) else {
            self.close_workspace_dropdown();
            return;
        };
        self.apply_filter(opt.filter.clone());
        self.close_workspace_dropdown();
    }

    /// Persist `filter` as the new active workspace filter and update the
    /// in-memory state. Best-effort on the disk write — view state
    /// shouldn't block the UI on a transient FS error.
    fn apply_filter(&mut self, filter: Option<WorkspaceFilter>) {
        self.input.workspace_filter = filter.clone();
        let disk = filter.as_ref().map(|f| f.to_disk());
        if let Err(e) = shelbi_state::set_workspace_filter(&self.project_name, disk.as_deref()) {
            self.fail_status(format!("filter persist failed: {e}"));
        }
        // The selection may now point past the end of a column that
        // just shrank; clamp before the next render reads it.
        self.clamp_selection();
        self.status_line = match &self.input.workspace_filter {
            None => "filter: all workspaces".to_string(),
            Some(f) => format!("filter: {}", f.label()),
        };
    }

    /// One-shot reset bound to the dropdown's `c` key — clears the
    /// filter without needing to navigate to the "All" row.
    pub fn dropdown_clear(&mut self) {
        self.apply_filter(None);
        self.close_workspace_dropdown();
    }

    // ----- workflow filter --------------------------------------------------

    /// Build [`Self::all_columns`] from `statuses.yaml`, honouring the
    /// active workflow filter. With no filter set this is every status
    /// declared in `statuses.yaml`, in declared order. With a filter set,
    /// only the statuses that workflow declares participate — still
    /// rendered in `statuses.yaml` order (workflows cannot reorder).
    /// If the filter targets a workflow that no longer exists in
    /// `self.input.workflows`, the columns fall back to the full list so the
    /// board doesn't go blank and the user can still see the chip to
    /// clear it.
    fn compute_all_columns(&self) -> Vec<KanbanColumn> {
        let workflow = match &self.workflow_filter {
            Some(name) => self.input.workflows.iter().find(|w| &w.name == name),
            None => None,
        };
        kanban_columns_from(&self.input.project_statuses, workflow)
    }

    /// Options for the workflow dropdown: `All` (count = all tasks),
    /// then each loaded workflow with its task count. A workflow with
    /// zero matching tasks still appears so the user can pick it (the
    /// scaffolding behaviour the workspace dropdown uses for the same
    /// reason).
    pub fn workflow_dropdown_options(&self) -> Vec<WorkflowDropdownOption> {
        board_rules::workflow_options(&self.tasks, self.rules())
    }

    fn current_workflow_filter_idx(&self, opts: &[WorkflowDropdownOption]) -> usize {
        opts.iter()
            .position(|o| o.filter == self.workflow_filter)
            .unwrap_or(0)
    }

    pub fn workflow_dropdown_is_open(&self) -> bool {
        self.workflow_dropdown.is_some()
    }

    pub fn open_workflow_dropdown(&mut self) {
        let opts = self.workflow_dropdown_options();
        let cursor = self.current_workflow_filter_idx(&opts);
        self.workflow_dropdown = Some(WorkflowDropdown { cursor });
    }

    pub fn close_workflow_dropdown(&mut self) {
        self.workflow_dropdown = None;
    }

    pub fn toggle_workflow_dropdown(&mut self) {
        if self.workflow_dropdown_is_open() {
            self.close_workflow_dropdown();
        } else {
            self.open_workflow_dropdown();
        }
    }

    pub fn workflow_dropdown_nav_up(&mut self) {
        let n = self.workflow_dropdown_options().len();
        if n == 0 {
            return;
        }
        if let Some(d) = self.workflow_dropdown.as_mut() {
            d.cursor = if d.cursor == 0 { n - 1 } else { d.cursor - 1 };
        }
    }

    pub fn workflow_dropdown_nav_down(&mut self) {
        let n = self.workflow_dropdown_options().len();
        if n == 0 {
            return;
        }
        if let Some(d) = self.workflow_dropdown.as_mut() {
            d.cursor = (d.cursor + 1) % n;
        }
    }

    pub fn workflow_dropdown_select(&mut self) {
        let opts = self.workflow_dropdown_options();
        let Some(d) = self.workflow_dropdown.as_ref() else {
            return;
        };
        let Some(opt) = opts.get(d.cursor) else {
            self.close_workflow_dropdown();
            return;
        };
        self.apply_workflow_filter(opt.filter.clone());
        self.close_workflow_dropdown();
    }

    pub fn workflow_dropdown_clear(&mut self) {
        self.apply_workflow_filter(None);
        self.close_workflow_dropdown();
    }

    /// Cycle the workflow filter through `None → workflows[0] →
    /// workflows[1] → ... → None`. Bound to
    /// [`KanbanAction::CycleWorkflowFilter`] (default chord `tab`) so a
    /// keyboard user can narrow the board without opening the dropdown.
    /// A single-workflow project cycles between `None` and that one
    /// workflow — degenerate but harmless.
    pub fn cycle_workflow_filter(&mut self) {
        if self.input.workflows.is_empty() {
            return;
        }
        let next =
            board_rules::next_workflow_filter(&self.input.workflows, self.workflow_filter.as_deref());
        self.apply_workflow_filter(next);
    }

    /// Set `filter` as the active workflow filter, rebuild
    /// `all_columns`, and clamp selection so it lands on an existing
    /// column after the layout shrinks. Filter state is in-memory only
    /// — it deliberately doesn't survive a `shelbi reload` (mirrors how
    /// the column-scroll position is per-session). Mirrors
    /// [`apply_filter`] for the workspace filter otherwise.
    fn apply_workflow_filter(&mut self, filter: Option<String>) {
        self.workflow_filter = filter;
        self.all_columns = self.compute_all_columns();
        // Selection may sit past the new column count — clamp before
        // the next render reads it. Selection-driven scroll updates
        // happen on the next render pass.
        let last = self.all_columns.len().saturating_sub(1);
        if self.selected_column > last {
            self.selected_column = last;
        }
        self.column_scroll = 0;
        self.clamp_selection();
        self.status_line = match &self.workflow_filter {
            None => "workflow: all".to_string(),
            Some(w) => format!("workflow: {w}"),
        };
    }

    pub fn workflow_dropdown_option_at(&self, x: u16, y: u16) -> Option<usize> {
        self.workflow_dropdown_hits.iter().find_map(|hit| {
            let r = hit.area;
            let in_x = x >= r.x && x < r.x.saturating_add(r.width);
            let in_y = y >= r.y && y < r.y.saturating_add(r.height);
            (in_x && in_y).then_some(hit.option_idx)
        })
    }

    pub fn workflow_chip_at(&self, x: u16, y: u16) -> bool {
        match self.workflow_chip_hit {
            Some(r) => {
                let in_x = x >= r.x && x < r.x.saturating_add(r.width);
                let in_y = y >= r.y && y < r.y.saturating_add(r.height);
                in_x && in_y
            }
            None => false,
        }
    }

    /// Adjust [`Self::column_scroll`] so the selected column will be
    /// inside the next render's visible window. Called by `render_full`
    /// before the layout pass with the actual area width.
    ///
    /// Two passes — first widen leftward (scroll left if the selection
    /// fell off the left edge), then widen rightward (scroll right if
    /// the selection won't fit in the current window). Together they
    /// keep `column_scroll <= selected_column < scroll + visible_len`.
    pub fn ensure_selected_visible(&mut self, area_w: u16) {
        if self.all_columns.is_empty() {
            self.column_scroll = 0;
            return;
        }
        let sel = self.selected_column.min(self.all_columns.len() - 1);
        if self.column_scroll > sel {
            self.column_scroll = sel;
        }
        // Walk right: keep incrementing column_scroll until the
        // selected column fits inside the window the layout pass will
        // build. `compute_column_widths` is the source of truth for
        // which columns fit, so we drive the loop with it.
        let collapsed: Vec<bool> = (0..self.all_columns.len())
            .map(|i| self.is_column_collapsed(i))
            .collect();
        loop {
            let widths =
                compute_column_widths(&self.all_columns, &collapsed, self.column_scroll, area_w);
            let last_visible = widths.last().map(|(i, _)| *i);
            match last_visible {
                Some(idx) if sel <= idx => break,
                Some(_) => {
                    self.column_scroll = self.column_scroll.saturating_add(1);
                    if self.column_scroll >= self.all_columns.len() {
                        self.column_scroll = self.all_columns.len() - 1;
                        break;
                    }
                }
                None => break,
            }
        }
    }

    /// Map a screen coordinate to an option index in the open
    /// dropdown, or `None` if the click missed every row. Used by the
    /// mouse handler to route a left-click to the same path as the
    /// keyboard `Enter`.
    pub fn dropdown_option_at(&self, x: u16, y: u16) -> Option<usize> {
        self.dropdown_hits.iter().find_map(|hit| {
            let r = hit.area;
            let in_x = x >= r.x && x < r.x.saturating_add(r.width);
            let in_y = y >= r.y && y < r.y.saturating_add(r.height);
            (in_x && in_y).then_some(hit.option_idx)
        })
    }

    /// True when the screen coordinate falls inside the most-recently
    /// rendered filter chip. The chip lives in the title row; a click
    /// on it opens / closes the dropdown.
    pub fn filter_chip_at(&self, x: u16, y: u16) -> bool {
        match self.filter_chip_hit {
            Some(r) => {
                let in_x = x >= r.x && x < r.x.saturating_add(r.width);
                let in_y = y >= r.y && y < r.y.saturating_add(r.height);
                in_x && in_y
            }
            None => false,
        }
    }

    /// True when the screen coordinate falls on the title row's
    /// `+ New issue`.
    pub fn new_issue_at(&self, x: u16, y: u16) -> bool {
        self.new_issue_hit.is_some_and(|r| x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height))
    }

    pub fn maybe_refresh(&mut self) {
        if self.last_refresh.elapsed() >= Duration::from_millis(750) {
            self.refresh();
        }
    }

    /// Make sure `selected_row` is in range for the current column. Pulls
    /// the cursor up to the last row if the column shrunk; leaves it at 0
    /// if the column is empty.
    pub fn clamp_selection(&mut self) {
        let n = self.column_tasks(self.selected_column).len();
        if n == 0 {
            self.selected_row = 0;
        } else if self.selected_row >= n {
            self.selected_row = n - 1;
        }
    }

    pub fn nav_left(&mut self) {
        let n = self.all_columns.len().max(1);
        if self.selected_column == 0 {
            self.selected_column = n - 1;
        } else {
            self.selected_column -= 1;
        }
        self.clamp_selection();
    }

    pub fn nav_right(&mut self) {
        let n = self.all_columns.len().max(1);
        self.selected_column = (self.selected_column + 1) % n;
        self.clamp_selection();
    }

    pub fn nav_up(&mut self) {
        let n = self.column_tasks(self.selected_column).len();
        if n == 0 {
            return;
        }
        self.selected_row = if self.selected_row == 0 {
            n - 1
        } else {
            self.selected_row - 1
        };
    }

    pub fn nav_down(&mut self) {
        let n = self.column_tasks(self.selected_column).len();
        if n == 0 {
            return;
        }
        self.selected_row = (self.selected_row + 1) % n;
    }

    /// Shove the selected card one column to the left, into the
    /// previous status its **owning workflow** declares. Cards skip
    /// columns the task's workflow doesn't include, wrapping at the
    /// workflow's first eligible status. Returns silently if the
    /// task's workflow declares only one status (nowhere to move).
    pub fn move_card_left(&mut self) {
        let Some(id) = self.selected_task().map(|tf| tf.task.id.clone()) else {
            return;
        };
        let Some(new_col_idx) = self.adjacent_column_for_task(&id, false, true) else {
            return;
        };
        self.move_card(&id, new_col_idx);
    }

    pub fn move_card_right(&mut self) {
        let Some(id) = self.selected_task().map(|tf| tf.task.id.clone()) else {
            return;
        };
        let Some(new_col_idx) = self.adjacent_column_for_task(&id, true, true) else {
            return;
        };
        self.move_card(&id, new_col_idx);
    }

    /// Switch the tmux client to the chat of the workspace a card is
    /// assigned to. `assigned_to` is the card's `assigned_to` field — the
    /// bare workspace name (no `@`); callers pass `selected_task()`'s value
    /// on the board and `popover_task()`'s when a card is open, so the jump
    /// works whether or not the card detail is showing.
    ///
    /// Reuses [`shelbi_orchestrator::focus_workspace`] — the same
    /// focus-or-create path the sidebar's Enter-on-workspace and the
    /// command palette use — so it transparently handles idle, remote, and
    /// not-yet-opened workspace windows rather than issuing a raw
    /// `select-window` that would fail for those.
    ///
    /// Returns `true` only when it actually switched, so a caller like the
    /// popover handler can close the modal on a successful jump. A card with
    /// no workspace leaves the board where it is and surfaces that in the
    /// status line (the `o` hint is also hidden for such a card), satisfying
    /// the "clearly indicate there is no workspace" contract.
    pub fn open_assigned_workspace(&mut self, assigned_to: Option<String>) -> bool {
        let Some(ws) = assigned_to else {
            self.status_line = "no workspace assigned to this card".to_string();
            return false;
        };
        match shelbi_orchestrator::focus_workspace(&self.project_name, &ws) {
            Ok(()) => {
                self.status_line = format!("▶ @{ws}");
                true
            }
            Err(e) => {
                self.fail_status(format!("open @{ws} failed: {e}"));
                false
            }
        }
    }

    /// Move the popover's task one workflow-eligible column left/right.
    /// Same `move_card` path the board's `move_card_*` uses (workflow
    /// validation, branch-cut lifecycle, event line) but **clamped** at
    /// the workflow's first/last eligible column instead of wrapping —
    /// wrapping inside the modal would teleport the card from `done`
    /// back to `backlog` with no board visible to make that legible.
    /// A clamped no-op surfaces on the status line under the popover.
    pub fn popover_move_left(&mut self) {
        self.popover_move(false);
    }

    pub fn popover_move_right(&mut self) {
        self.popover_move(true);
    }

    fn popover_move(&mut self, forward: bool) {
        let Some(id) = self.popover.as_ref().map(|p| p.task_id.clone()) else {
            return;
        };
        let Some(new_col_idx) = self.adjacent_column_for_task(&id, forward, false) else {
            let dir = if forward { "right" } else { "left" };
            self.status_line = format!("{id}: no column to the {dir} in its workflow");
            return;
        };
        self.move_card(&id, new_col_idx);
    }

    /// Find the next/prev column slot that belongs to a status the
    /// task's owning workflow declares. With `wrap`, wraps within the
    /// workflow's eligible set; otherwise clamps at the ends. Returns
    /// `None` when the task isn't currently in `self.tasks` or its
    /// workflow isn't loaded — see [`Self::adjacent_column_in_workflow`]
    /// for the underlying rule.
    fn adjacent_column_for_task(&self, task_id: &str, forward: bool, wrap: bool) -> Option<usize> {
        let task = &self.tasks.iter().find(|tf| tf.task.id == task_id)?.task;
        let wf = self
            .input
            .workflows
            .iter()
            .find(|w| w.name == self.task_workflow_name(task))?;
        let current_id = self.resolved_status_id(task);
        self.adjacent_column_in_workflow(&current_id, wf, forward, wrap)
    }

    /// Index of the next/prev column the workflow can land on, relative
    /// to `current_status_id`. Skips columns whose status the workflow
    /// doesn't declare; with `wrap` it wraps within the workflow's
    /// eligible set in `statuses.yaml` order, otherwise it clamps (the
    /// popover's behavior). Returns `None` when:
    ///
    /// - the workflow declares fewer than two statuses that appear in
    ///   the current column set (nowhere to move),
    /// - `current_status_id` isn't in the current column set (an off-
    ///   list state — refuse to invent a move), or
    /// - `wrap` is off and the task already sits at the workflow's
    ///   first/last eligible column in the requested direction.
    fn adjacent_column_in_workflow(
        &self,
        current_status_id: &str,
        workflow: &Workflow,
        forward: bool,
        wrap: bool,
    ) -> Option<usize> {
        board_rules::adjacent_column(&self.all_columns, current_status_id, workflow, forward, wrap)
    }

    /// Move card `id` to column `new_col_idx` **optimistically**: the card
    /// jumps on screen (and the selection follows) this frame, before any
    /// filesystem / GitHub / git work runs. The daemon check and the move
    /// itself — the same `transition::move_issue` `shelbi issue move` runs:
    /// in-progress branch-cut, a merge edge's gated merge, the `move_status`
    /// write, `append_task_event`, post-merge cleanup — then run on a
    /// background thread, see [`persist_move_step`], and their outcome is
    /// applied by [`poll_pending_moves`](Self::poll_pending_moves): a success
    /// advances to the next queued hop (or settles the entry), a failure snaps
    /// the card back and surfaces the error on the status line.
    ///
    /// Only the on-screen position is optimistic; a stale daemon, failed
    /// branch cut or failed merge still leaves the task file untouched.
    ///
    /// Both move entry points funnel here — the board keys
    /// ([`move_card_left`](Self::move_card_left) /
    /// [`move_card_right`](Self::move_card_right)) and the popover
    /// ([`popover_move`](Self::popover_move)).
    fn move_card(&mut self, id: &str, new_col_idx: usize) {
        // A task's position IS its status id, so the destination column's
        // status id is the move target verbatim — no lossy category round
        // trip. This is what lets a card land in `canceled` / any custom
        // column, not just one of the five stock buckets.
        let target_col = self.column(new_col_idx).clone();
        let target = Column::from_status_id(&target_col.status_id);

        // By-id lookup (not a selected-column scan): the popover's move path
        // keys off the popover task, which a background refresh may have
        // drifted away from the board selection.
        let Some(idx) = self.tasks.iter().position(|tf| tf.task.id == id) else {
            return;
        };
        // Capture the pre-move column BEFORE the optimistic overwrite — it is the
        // card's real disk position and so the rollback target for a fresh chain.
        let pre_move = self.tasks[idx].task.column.clone();
        if pre_move == target {
            return; // already here — nothing to move
        }

        // Optimistic: move the card in memory and follow it now, before any
        // persistence. `refresh`'s pending overlay keeps it here until the
        // write lands, so a lagging poll can't snap it back.
        self.tasks[idx].task.column = target.clone();
        self.status_line = format!("{id} → {}", target_col.status_name);
        self.follow_card(id);

        match self.pending_moves.get_mut(id) {
            Some(pm) => {
                // This card already has a pending chain: queue this hop so writes
                // land in press order and the final persisted status matches the
                // screen (serialize-per-task). The screen already shows this hop;
                // the background chain catches up. If the chain had gone idle
                // (its last write landed and it was only awaiting a refresh to
                // confirm), kick the new hop off right away — `poll_pending_moves`
                // only advances a chain that has a write in flight.
                pm.shown_status_id = target.as_str().to_string();
                pm.queue.push_back(target);
                self.start_next_hop_if_idle(id);
            }
            None => {
                // First hop of a fresh chain: `pre_move` is the real disk
                // position, so it is the rollback target. Spawn the write.
                let rx = spawn_persist_move(
                    &self.project_name,
                    id,
                    target.clone(),
                    self.move_persister(),
                );
                self.pending_moves.insert(
                    id.to_string(),
                    PendingMove {
                        confirmed: pre_move,
                        shown_status_id: target.as_str().to_string(),
                        rx: Some((target, rx)),
                        queue: VecDeque::new(),
                    },
                );
            }
        }
    }

    /// Seat the board selection on whichever column the card currently occupies.
    /// Used after an optimistic move and after a rollback so the cursor tracks
    /// the card as it jumps. A card filtered out of the current view leaves the
    /// selection untouched.
    fn follow_card(&mut self, id: &str) {
        for col_idx in 0..self.all_columns.len() {
            if let Some(row) = self
                .column_tasks(col_idx)
                .iter()
                .position(|tf| tf.task.id == id)
            {
                self.selected_column = col_idx;
                self.selected_row = row;
                return;
            }
        }
    }

    /// If `id`'s chain has no write in flight but has a hop waiting, spawn it.
    /// The single source of forward progress for a chain: both a fresh enqueue
    /// onto an idle chain and the completion of one hop funnel through here, so a
    /// card never has two concurrent writes and a settled-then-moved card can't
    /// strand its next hop.
    fn start_next_hop_if_idle(&mut self, id: &str) {
        let target = {
            let Some(pm) = self.pending_moves.get_mut(id) else {
                return;
            };
            if pm.rx.is_some() {
                return; // a write is already running — wait for it
            }
            pm.queue.pop_front()
        };
        if let Some(target) = target {
            let rx = spawn_persist_move(&self.project_name, id, target.clone(), self.move_persister());
            if let Some(pm) = self.pending_moves.get_mut(id) {
                pm.rx = Some((target, rx));
            }
        }
    }

    /// The persister a card move uses: the injected override (the shell's
    /// executor-routing one) if set, otherwise the default direct library path
    /// over this app's [`transition_runner`](Self::transition_runner).
    fn move_persister(&self) -> Arc<dyn MovePersister> {
        match &self.move_persister {
            Some(p) => p.clone(),
            None => Arc::new(LibraryPersister {
                runner: self.transition_runner.clone(),
            }),
        }
    }

    /// Drain background move results, one step per in-flight card. Called every
    /// event-loop tick (alongside [`maybe_refresh`](Self::maybe_refresh)).
    ///
    /// On a hop's success the next queued hop is spawned, or — if the queue is
    /// empty — the entry is left *settled*, overlaying its target on refreshes
    /// until a poll's raw board agrees (so a lagging index can't bounce the
    /// card). On failure the card snaps back to the last position that actually
    /// reached disk, the queue is dropped, and the error shows on the status
    /// line. Nothing was persisted for the failed hop — a failed gated merge
    /// merged nothing and wrote nothing. A hop that crossed a merge edge
    /// reports the merge's result on the status line when it lands.
    pub fn poll_pending_moves(&mut self) {
        let ids: Vec<String> = self.pending_moves.keys().cloned().collect();
        for id in ids {
            let result = match self.pending_moves.get(&id).and_then(|pm| pm.rx.as_ref()) {
                Some((_, rx)) => match rx.try_recv() {
                    Ok(res) => res,
                    Err(TryRecvError::Empty) => continue,
                    Err(TryRecvError::Disconnected) => {
                        // Worker dropped its sender without a result (a panic):
                        // treat as a failure rather than spinning forever.
                        Err("move failed: persistence worker exited unexpectedly".to_string())
                    }
                },
                // No in-flight write — a settled entry awaiting refresh
                // confirmation (resolved in `reconcile_pending_moves`).
                None => continue,
            };
            match result {
                Ok(done) => {
                    // The in-flight hop landed. Advance the rollback target to it,
                    // clear the in-flight slot, then start the next queued hop (or
                    // leave the entry settled for `reconcile_pending_moves` to
                    // hold until the raw board catches up).
                    let mut landed = None;
                    if let Some(pm) = self.pending_moves.get_mut(&id) {
                        if let Some((target, _)) = pm.rx.take() {
                            pm.confirmed = target.clone();
                            landed = Some(target);
                        }
                    }
                    // A merge edge ran its gated merge before the card moved:
                    // say what it merged. A cleanup action that failed after
                    // the merge (`delete_branch`, …) is a real error even though
                    // the move stands, so it goes to the error log too.
                    if let Some(detail) = &done.merged {
                        let name = landed
                            .as_ref()
                            .and_then(|c| {
                                self.all_columns
                                    .iter()
                                    .find(|col| col.status_id == c.as_str())
                                    .map(|col| col.status_name.clone())
                            })
                            .or_else(|| landed.as_ref().map(|c| c.as_str().to_string()))
                            .unwrap_or_default();
                        self.status_line = format!("{id} → {name} · merged {detail}");
                    }
                    if let Some(e) = done.cleanup_error {
                        self.fail_status(e);
                    }
                    self.start_next_hop_if_idle(&id);
                }
                Err(e) => {
                    // Roll the card back to the last confirmed on-disk position,
                    // drop any queued hops, and surface the error.
                    if let Some(pm) = self.pending_moves.remove(&id) {
                        if let Some(tf) = self.tasks.iter_mut().find(|tf| tf.task.id == id) {
                            tf.task.column = pm.confirmed;
                        }
                        // Route the background persistence failure through the
                        // shared error helper (tagged `kanban`) so it lands in
                        // the persistent error log and lights the sidebar's
                        // unread-errors button, not just the transient status
                        // line. The message already carries the historical
                        // `move blocked:` / `branch cut failed:` / `move failed:`
                        // (or `merge failed:`) prefix from `persist_move_step`.
                        self.fail_status(e);
                        self.follow_card(&id);
                    }
                }
            }
        }
    }

    /// Reconcile pending optimistic moves against a freshly-read board (called
    /// at the tail of [`refresh`](Self::refresh)). A *settled* entry whose target
    /// the raw board now shows is dropped; every other entry has its
    /// `shown_status_id` overlaid onto `self.tasks` so a poll that landed before
    /// the write completed doesn't snap the card back to its old column.
    fn reconcile_pending_moves(&mut self) {
        if self.pending_moves.is_empty() {
            return;
        }
        // A settled entry (no in-flight write, nothing queued) resolves once the
        // raw board agrees with the shown target — or if the card has dropped out
        // of the current view entirely (filtered / gone), where there is nothing
        // left to hold.
        let resolved: Vec<String> = self
            .pending_moves
            .iter()
            .filter(|(_, pm)| pm.rx.is_none() && pm.queue.is_empty())
            .filter(|(id, pm)| match self.tasks.iter().find(|tf| tf.task.id == **id) {
                Some(tf) => self.resolved_status_id(&tf.task) == pm.shown_status_id,
                None => true,
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in resolved {
            self.pending_moves.remove(&id);
        }
        // Overlay the rest: keep each card where the screen already shows it.
        for (id, pm) in &self.pending_moves {
            if let Some(tf) = self.tasks.iter_mut().find(|tf| tf.task.id == *id) {
                tf.task.column = Column::from_status_id(&pm.shown_status_id);
            }
        }
    }

    /// Whether any optimistic card move is still being tracked — in flight,
    /// queued, or settled-awaiting-confirmation. The single-process shell keeps
    /// redrawing while this is true so a move's settle / rollback is shown without
    /// polling a per-view loop.
    pub(crate) fn has_pending_moves(&self) -> bool {
        !self.pending_moves.is_empty()
    }

    /// True while any optimistic move is still persisting (a write is in flight
    /// or a hop is queued behind one). A *settled* entry awaiting refresh
    /// confirmation does not count. Test seam — the real loop never polls this.
    #[cfg(test)]
    pub(crate) fn has_in_flight_moves(&self) -> bool {
        self.pending_moves
            .values()
            .any(|pm| pm.rx.is_some() || !pm.queue.is_empty())
    }

    /// Block until every pending move's background persistence has finished
    /// (each entry is either settled or rolled back). Test-only: the live loop
    /// drives [`poll_pending_moves`](Self::poll_pending_moves) a tick at a time
    /// instead of blocking. Panics if the writes don't settle within 10s.
    #[cfg(test)]
    pub(crate) fn block_on_pending_moves(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.poll_pending_moves();
            if !self.has_in_flight_moves() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "pending moves did not settle within 10s"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Bump selection up one slot inside its column (lower priority number).
    pub fn reorder_up(&mut self) {
        if self.selected_row == 0 {
            return;
        }
        self.reorder(self.selected_row - 1);
    }

    pub fn reorder_down(&mut self) {
        let n = self.column_tasks(self.selected_column).len();
        if self.selected_row + 1 >= n {
            return;
        }
        self.reorder(self.selected_row + 1);
    }

    fn reorder(&mut self, new_pos: usize) {
        let Some(id) = self.selected_task().map(|tf| tf.task.id.clone()) else {
            return;
        };
        // A card with an in-flight move is mid-persist; a priority write now
        // would race that chain's `move_status`. Hold the reorder until the move
        // settles — the lock is per-card, covering every mutation path, not just
        // a repeat of the same key.
        if self.pending_moves.contains_key(&id) {
            self.status_line = format!("{id}: move in progress — reorder held");
            return;
        }
        if let Err(e) = shelbi_state::ensure_daemon_matches_for_mutation() {
            self.fail_status(format!("reorder blocked: {e}"));
            return;
        }
        // Trade places with the visible neighbour. The slot indexes the whole
        // stored column (shared with the desktop's drag), since a filter can
        // hide cards between the two.
        let target = self
            .column_tasks(self.selected_column)
            .get(new_pos)
            .map(|tf| tf.task.id.clone());
        let slot = board_rules::reorder_slot(&self.tasks, &id, target.as_deref())
            .unwrap_or(new_pos as u32);
        if let Err(e) = self
            .move_persister()
            .persist_priority(&self.project_name, &id, slot)
        {
            self.fail_status(format!("reorder failed: {e}"));
            return;
        }
        self.refresh();
        self.selected_row = new_pos;
    }
}

// ---------------------------------------------------------------------------
// Rendering

pub fn render_full(f: &mut Frame, app: &mut KanbanApp, area: Rect) {
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // title
            Constraint::Min(1),    // columns
            Constraint::Length(2), // footer
        ])
        .split(area);

    let mut hits: Vec<CardHit> = Vec::new();
    render_title(f, app, outer[0]);
    // Selection-driven horizontal scroll: nudge the scroll offset so
    // the selected column lands inside the visible window before the
    // column-layout pass reads it. Done here (not in `nav_left/right`)
    // so the layout has the final area width to work with.
    app.ensure_selected_visible(outer[1].width);
    render_columns(f, app, &mut hits, outer[1]);
    // Cold process, board not loaded yet: overlay a centered "Loading board…"
    // banner over the (empty) column chrome so it reads as fetching, not as a
    // real empty board. Suppressed the instant any tasks are present.
    if app.input.loading && app.tasks.is_empty() {
        render_loading_overlay(f, outer[1]);
    }
    render_footer(f, app, outer[2]);
    app.card_hits = hits;

    // Dropdown sits above the columns but below the popover so a card
    // detail dialog can still open over the dropdown without rendering
    // chrome bleeding through.
    if app.workspace_dropdown_is_open() {
        render_workspace_dropdown(f, app, area);
    } else {
        // Stale hits from a previous open would route clicks to a row
        // that's no longer on screen — clear them every frame we render
        // without the dropdown.
        app.dropdown_hits.clear();
    }
    if app.workflow_dropdown_is_open() {
        render_workflow_dropdown(f, app, area);
    } else {
        app.workflow_dropdown_hits.clear();
    }

    if app.popover_is_open() {
        render_popover(f, app, area);
    }
}

/// A centered "Loading board…" banner painted over the column area on a cold
/// process before the first board read lands. One line, vertically centered,
/// dim italic so it reads as transient status rather than a card.
fn render_loading_overlay(f: &mut Frame, area: Rect) {
    if area.height == 0 {
        return;
    }
    let line = Rect {
        x: area.x,
        y: area.y + area.height / 2,
        width: area.width,
        height: 1,
    };
    let para = Paragraph::new(Line::from(Span::styled(
        "Loading board…",
        Style::default()
            .fg(palette().ansi_dark_gray)
            .add_modifier(Modifier::ITALIC),
    )))
    .alignment(Alignment::Center);
    f.render_widget(para, line);
}

fn render_title(f: &mut Frame, app: &mut KanbanApp, area: Rect) {
    // Title row: project meta on the left, filter chips pinned to the
    // right. Two chips when there are multiple workflows loaded (so a
    // workflow filter is meaningful); otherwise just the workspace chip.
    // Chip widths are precomputed so the left split knows exactly how
    // many columns the chips will consume — chips never wrap.
    let total = app.tasks.len();
    let workspace_text = filter_chip_text(app);
    let workflow_text = workflow_chip_text(app);
    let show_workflow_chip = app.input.workflows.len() > 1;
    let workspace_w = workspace_text.chars().count() as u16;
    let workflow_w = workflow_text.chars().count() as u16;
    // The desktop's New issue, at the far right.
    let new_w = if app.show_new_issue { NEW_ISSUE.chars().count() as u16 + 1 } else { 0 };
    let total_chip_w = if show_workflow_chip {
        workspace_w + workflow_w
    } else {
        workspace_w
    } + new_w;

    let (left_area, workflow_area, workspace_area, new_area) = if area.width > total_chip_w {
        let mut constraints = Vec::with_capacity(4);
        constraints.push(Constraint::Min(0));
        if show_workflow_chip {
            constraints.push(Constraint::Length(workflow_w));
        }
        constraints.push(Constraint::Length(workspace_w));
        if new_w > 0 {
            constraints.push(Constraint::Length(new_w));
        }
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(constraints)
            .split(area);
        let new_area = (new_w > 0).then(|| chunks[chunks.len() - 1]);
        if show_workflow_chip {
            (chunks[0], Some(chunks[1]), Some(chunks[2]), new_area)
        } else {
            (chunks[0], None, Some(chunks[1]), new_area)
        }
    } else {
        // Title bar is too narrow for the chips — drop them and give
        // all the space to the left. Dropdowns remain reachable by
        // hotkey; the chips are just a hint.
        (area, None, None, None)
    };

    match new_area {
        Some(r) => {
            let hit = Rect { x: r.x + 1, width: r.width - 1, ..r };
            let style = Style::default().fg(palette().white).bg(palette().button);
            f.render_widget(Paragraph::new(Line::from(Span::styled(NEW_ISSUE, style))), hit);
            app.new_issue_hit = Some(hit);
        }
        None => app.new_issue_hit = None,
    }

    let mut left_spans = vec![
        Span::styled("Issues · ", Style::default().fg(palette().ansi_dark_gray)),
        Span::styled(
            app.display_label().to_string(),
            Style::default()
                .fg(palette().ansi_cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("   {total} total"),
            Style::default().fg(palette().ansi_dark_gray),
        ),
    ];
    // Board freshness banner (Phase 3 §6), the board's status line (the
    // sidebar footer no longer carries it): a warm board reads muted, as the
    // desktop's Issues header draws it; a stale index or a cache fallback
    // reads yellow so a lagging daemon or an exhausted quota is visible at a
    // glance rather than hidden behind an unchanging board.
    if let Some(banner) = &app.input.banner {
        let stale = banner.contains("stale") || banner.contains("no daemon");
        let color = if stale { palette().ansi_yellow } else { palette().muted };
        left_spans.push(Span::styled(format!("   {banner}"), Style::default().fg(color)));
    }
    // The external tracker the board comes from (`Connected · acme/app`),
    // as the desktop's Issues header shows it before New issue.
    if let Some(source) = &app.input.connection {
        left_spans.push(Span::styled(
            format!("   {}", shelbi_app::tracker_connect::import_copy::connected(source)),
            Style::default().fg(palette().muted),
        ));
    }
    left_spans.extend(search_spans(app));
    f.render_widget(Paragraph::new(Line::from(left_spans)), left_area);

    if let Some(area) = workflow_area {
        let style = if app.workflow_filter.is_some() {
            Style::default()
                .fg(palette().ansi_cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(palette().ansi_dark_gray)
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(workflow_text, style))),
            area,
        );
        app.workflow_chip_hit = Some(area);
    } else {
        app.workflow_chip_hit = None;
    }

    if let Some(area) = workspace_area {
        let style = if app.input.workspace_filter.is_some() {
            Style::default()
                .fg(palette().ansi_cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(palette().ansi_dark_gray)
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(workspace_text, style))),
            area,
        );
        app.filter_chip_hit = Some(area);
    } else {
        app.filter_chip_hit = None;
    }
}

/// The title row's New issue: opens New task (the board's `n`).
const NEW_ISSUE: &str = " + New issue ";

/// The title row's search: `/query` (with a cursor while it's typed), a
/// quiet `…` while a GitHub search is on its way, and the match count or the
/// "showing local results" notice ([`shelbi_app::board_search::SearchStatus`]).
/// Empty with no search.
fn search_spans(app: &KanbanApp) -> Vec<Span<'static>> {
    if !app.search_editing && !app.search.is_active() {
        return Vec::new();
    }
    let mut spans = vec![Span::styled(
        format!("   /{}", app.search.query()),
        Style::default()
            .fg(palette().ansi_cyan)
            .add_modifier(Modifier::BOLD),
    )];
    if app.search_editing {
        spans.push(Span::styled("▏", Style::default().fg(palette().ansi_cyan)));
    }
    if let Some(status) = app.search.status() {
        if status.searching {
            spans.push(Span::styled(" …", Style::default().fg(palette().muted)));
        }
        if let Some(label) = status.label() {
            spans.push(Span::styled(
                format!("  {label}"),
                Style::default().fg(palette().muted),
            ));
        }
    }
    spans
}

/// Single-line label shown in the right edge of the title bar. Leading
/// space keeps the chip from sitting flush against the rightmost
/// column. ▾ glyph hints that it's a dropdown affordance.
fn filter_chip_text(app: &KanbanApp) -> String {
    let label = match &app.input.workspace_filter {
        None => "All".to_string(),
        Some(f) => f.label(),
    };
    format!(" Workspace: {label} ▾")
}

/// Workflow filter chip text — sits left of the workspace chip when more
/// than one workflow is loaded. Identical shape to [`filter_chip_text`]
/// so the two chips line up visually.
fn workflow_chip_text(app: &KanbanApp) -> String {
    let label = match &app.workflow_filter {
        None => "All".to_string(),
        Some(name) => name.clone(),
    };
    format!(" Workflow: {label} ▾")
}

fn render_columns(f: &mut Frame, app: &mut KanbanApp, hits: &mut Vec<CardHit>, area: Rect) {
    // Layout pass: decide which columns are visible and how wide each
    // gets. Two refinements over the previous equal-fraction layout:
    //
    //   1. **Collapse empty** — a column with zero matching cards
    //      shrinks to a fixed minimum width so cards-bearing columns
    //      get the screen real estate. Without this a board with many
    //      empty lanes (a `statuses.yaml` with eight statuses but only
    //      two in active use) would slice the screen into lanes the
    //      eye has to scan past.
    //
    //   2. **Horizontal scroll** — when the minimum total width
    //      overflows the available area, render only a window starting
    //      at `column_scroll` and walk forward until the next column
    //      no longer fits. Selection-driven scroll (run before this
    //      pass) keeps the selected column inside that window.
    if app.all_columns.is_empty() {
        // Nothing to render — typically a stale workflow_filter that
        // doesn't match any loaded workflow. The compute_all_columns
        // fallback should keep us out of this branch in practice.
        // Clear stale header hits so clicks can't route into the
        // previous frame's now-vanished columns.
        app.header_hits.clear();
        return;
    }
    let counts: Vec<usize> = (0..app.all_columns.len())
        .map(|i| app.column_tasks(i).len())
        .collect();
    let collapsed_states: Vec<bool> = (0..app.all_columns.len())
        .map(|i| app.is_column_collapsed(i))
        .collect();
    let widths = compute_column_widths(
        &app.all_columns,
        &collapsed_states,
        app.column_scroll,
        area.width,
    );
    let visible_start = app.column_scroll;
    let visible_end = visible_start + widths.len();

    let columns = app.task_columns();
    // Per-card workflow label: only meaningful when the board can
    // actually mix workflows in a single column — i.e. multiple
    // workflows are loaded AND no filter narrows the view to one.
    let show_card_workflow_label = board_rules::show_card_workflow_label(
        app.input.workflows.len(),
        app.workflow_filter.is_some(),
    );
    let mut header_hits: Vec<HeaderHit> = Vec::with_capacity(widths.len());
    let mut x = area.x;
    for (i, w) in widths.iter().copied() {
        let slot = Rect {
            x,
            y: area.y,
            width: w,
            height: area.height,
        };
        let is_collapsed = collapsed_states.get(i).copied().unwrap_or(false);
        let count = counts.get(i).copied().unwrap_or(0);
        if is_collapsed {
            render_collapsed_column(f, app, i, slot, count, &mut header_hits);
        } else {
            render_column(
                f,
                app,
                i,
                slot,
                &columns,
                hits,
                show_card_workflow_label,
                &mut header_hits,
            );
        }
        x = x.saturating_add(w);
    }
    app.header_hits = header_hits;

    // Tiny horizontal-scroll indicators painted in the topmost row of
    // the columns area when the board can't fit everything at minimum
    // width. Anchored to the visible window's edges, not the area, so
    // the user can tell which side they can scroll toward.
    if visible_start > 0 {
        let glyph = Span::styled(
            "◂",
            Style::default()
                .fg(palette().ansi_cyan)
                .add_modifier(Modifier::BOLD),
        );
        let pos = Rect {
            x: area.x,
            y: area.y,
            width: 1,
            height: 1,
        };
        f.render_widget(Paragraph::new(Line::from(glyph)), pos);
    }
    if visible_end < app.all_columns.len() {
        let glyph = Span::styled(
            "▸",
            Style::default()
                .fg(palette().ansi_cyan)
                .add_modifier(Modifier::BOLD),
        );
        let pos = Rect {
            x: area.x.saturating_add(area.width).saturating_sub(1),
            y: area.y,
            width: 1,
            height: 1,
        };
        f.render_widget(Paragraph::new(Line::from(glyph)), pos);
    }

    app.visible_columns = visible_start..visible_end;
}

/// Minimum width for an expanded column — enough to fit the canonical
/// `IN PROGRESS (NN)` header without clipping plus the 2-char right
/// gutter cards rely on.
const EXPANDED_MIN_W: u16 = 14;
/// Minimum (and only) width for a collapsed column — one cell for the
/// rotated label glyph plus one cell of breathing room either side.
const COLLAPSED_MIN_W: u16 = 3;
/// Back-compat alias retained so existing tests reference the old name
/// for the non-collapsed minimum. Same value as [`EXPANDED_MIN_W`].
#[cfg(test)]
const NONEMPTY_MIN_W: u16 = EXPANDED_MIN_W;

/// Lay out `[scroll, scroll + k)` of `columns` into `area_w` columns of
/// terminal cells. Returns `(col_idx, width)` pairs in render order.
///
/// Two-pass algorithm:
///
/// 1. **Fit pass** — walk forward from `scroll`, assigning each column
///    its minimum width (collapsed → [`COLLAPSED_MIN_W`], expanded →
///    [`EXPANDED_MIN_W`]). Stop as soon as adding the next column
///    would push past `area_w`.
///
/// 2. **Expand pass** — divide whatever slack remains among the
///    expanded visible columns. Collapsed columns stay at the minimum
///    so they don't reclaim space the user said is "uninteresting".
///
/// At least one column always renders, even if it doesn't reach its
/// minimum — better to clip than to paint nothing at all.
///
/// `collapsed` is a parallel slice to `columns`/`counts`: index `i`
/// holds the resolved collapsed-or-not state for that column (see
/// [`ColumnExpansion::is_collapsed`]).
fn compute_column_widths(
    columns: &[KanbanColumn],
    collapsed: &[bool],
    scroll: usize,
    area_w: u16,
) -> Vec<(usize, u16)> {
    let mut out: Vec<(usize, u16)> = Vec::new();
    if columns.is_empty() || area_w == 0 {
        return out;
    }
    let start = scroll.min(columns.len().saturating_sub(1));
    let mut used: u16 = 0;
    for i in start..columns.len() {
        let min_w = if collapsed.get(i).copied().unwrap_or(false) {
            COLLAPSED_MIN_W
        } else {
            EXPANDED_MIN_W
        };
        let next_used = used.saturating_add(min_w);
        if next_used > area_w {
            if out.is_empty() {
                // Render at least one column even if it overflows —
                // empty board with `area_w < COLLAPSED_MIN_W` only
                // happens in tiny test terminals.
                out.push((i, area_w));
                used = area_w;
            }
            break;
        }
        out.push((i, min_w));
        used = next_used;
    }
    // Expand pass: hand slack to expanded columns.
    let slack = area_w.saturating_sub(used);
    let expanded_positions: Vec<usize> = out
        .iter()
        .enumerate()
        .filter(|(_, (idx, _))| !collapsed.get(*idx).copied().unwrap_or(false))
        .map(|(pos, _)| pos)
        .collect();
    let grow_targets = if expanded_positions.is_empty() {
        // Nothing is expanded in the visible window — share the slack
        // across every visible column so we don't leave a gap on the
        // right.
        (0..out.len()).collect::<Vec<_>>()
    } else {
        expanded_positions
    };
    if !grow_targets.is_empty() && slack > 0 {
        let n = grow_targets.len() as u16;
        let bonus = slack / n;
        let remainder = (slack % n) as usize;
        for (n_idx, &pos) in grow_targets.iter().enumerate() {
            out[pos].1 = out[pos]
                .1
                .saturating_add(bonus + if n_idx < remainder { 1 } else { 0 });
        }
    }
    out
}

/// Render a column in its collapsed (rotated-label) form. The label
/// fills one cell per character, with a blank row preserved for each
/// space in the status name; `(<count>)` sits below the label after a
/// one-row gap. The label starts on the top row of `area` so a
/// collapsed column's first glyph lines up with the header row of its
/// expanded neighbours.
///
/// The full `area` (header band + the cells below it) is registered as
/// the column's header hit-rect so clicking anywhere on the strip
/// toggles back to the expanded view — there's nothing else to click
/// in a collapsed column.
fn render_collapsed_column(
    f: &mut Frame,
    app: &KanbanApp,
    col_idx: usize,
    area: Rect,
    count: usize,
    header_hits: &mut Vec<HeaderHit>,
) {
    let column = app.column(col_idx).clone();
    let focused = col_idx == app.selected_column;
    let header_color = category_color(column.category);
    let label_style = if focused {
        Style::default()
            .fg(header_color)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        Style::default()
            .fg(header_color)
            .add_modifier(Modifier::BOLD)
    };

    // Whole column area routes clicks to the toggle — there's nothing
    // else to interact with in this strip.
    header_hits.push(HeaderHit { area, col_idx });

    if area.height == 0 || area.width == 0 {
        return;
    }

    let label = column_label(&column.status_name);
    let label_chars: Vec<char> = label.chars().collect();
    let count_text = format!("({count})");
    let count_w = count_text.chars().count() as u16;

    let label_rows = label_chars.len() as u16;
    // Anchor the label to the top row of the column so the first
    // glyph lines up with the header row of expanded columns. Rows
    // that fall past `area.height` get clipped by the per-cell guard
    // below.
    let top = area.y;
    // Horizontal center inside the column slot.
    let glyph_x = area.x.saturating_add(area.width / 2);

    for (i, ch) in label_chars.iter().enumerate() {
        let row = top.saturating_add(i as u16);
        if row >= area.y.saturating_add(area.height) {
            break;
        }
        if *ch == ' ' {
            // Spaces in the status name render as blank rows so the
            // word break is visible.
            continue;
        }
        let cell = Rect {
            x: glyph_x,
            y: row,
            width: 1,
            height: 1,
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(ch.to_string(), label_style))),
            cell,
        );
    }

    // Count line sits one blank row below the last label character.
    let count_y = top.saturating_add(label_rows).saturating_add(1);
    let count_bottom = area.y.saturating_add(area.height);
    if count_y < count_bottom {
        // Center the `(N)` horizontally inside the column slot. When
        // the slot is narrower than the count text, anchor left so the
        // leading paren is the first thing the user sees.
        let count_x = if area.width > count_w {
            area.x.saturating_add((area.width - count_w) / 2)
        } else {
            area.x
        };
        let count_rect = Rect {
            x: count_x,
            y: count_y,
            width: area.width.saturating_sub(count_x - area.x).min(count_w),
            height: 1,
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                count_text,
                Style::default().fg(palette().ansi_dark_gray),
            ))),
            count_rect,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn render_column(
    f: &mut Frame,
    app: &KanbanApp,
    col_idx: usize,
    area: Rect,
    columns: &HashMap<String, Column>,
    hits: &mut Vec<CardHit>,
    show_card_workflow_label: bool,
    header_hits: &mut Vec<HeaderHit>,
) {
    let column = app.column(col_idx).clone();
    let tasks = app.column_tasks(col_idx);
    let focused = col_idx == app.selected_column;

    let header_color = category_color(column.category);
    let header_style = if focused {
        Style::default()
            .fg(header_color)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        Style::default().fg(header_color)
    };
    let header_text = column_label(&column.status_name);
    let title_line = Line::from(vec![
        Span::styled(header_text, header_style),
        Span::styled(
            format!(" ({})", tasks.len()),
            Style::default().fg(palette().ansi_dark_gray),
        ),
    ]);

    // Columns are project-wide post-`statuses.yaml` — no per-column
    // workflow subscript any more. A single header row is all we need;
    // per-card workflow names still surface via [`card_meta_line`].
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(0)])
        .split(area);
    let header_area = chunks[0];
    let mut list_area = chunks[1];
    f.render_widget(Paragraph::new(title_line), header_area);
    header_hits.push(HeaderHit {
        area: header_area,
        col_idx,
    });

    // Reserve a 2-char right gutter so adjacent cells don't visually
    // collide; List doesn't clip Line spans on its own.
    let max_text = area.width.saturating_sub(2) as usize;
    // An old history the tracker couldn't be read to replace: said above the
    // cards, where it shows without scrolling past them.
    if column.category == StatusCategory::Done {
        let note = stale_history_lines(app, max_text);
        let rows = (note.len() as u16).min(list_area.height);
        if rows > 0 {
            let style = Style::default()
                .fg(palette().ansi_dark_gray)
                .add_modifier(Modifier::ITALIC);
            let lines: Vec<Line> = note.into_iter().map(|l| Line::from(Span::styled(l, style))).collect();
            let [note_area, rest] =
                Layout::vertical([Constraint::Length(rows), Constraint::Min(0)]).areas(list_area);
            f.render_widget(Paragraph::new(lines), note_area);
            list_area = rest;
        }
    }
    // A full blank row separates consecutive cards so each reads as a
    // distinct block. Rendered as its own (unstyled) list item between
    // cards — never leading the first card or trailing the last — so the
    // selection highlight lands on the card and not the gap. The
    // hit-test loop below accounts for the same spacer when walking `y`.
    let last_row = tasks.len().saturating_sub(1);
    let mut items: Vec<ListItem> = Vec::with_capacity(tasks.len() * 2);
    // Per-card rendered height (2 rows for a single-line title, 3 when the
    // title wraps). Recorded alongside the items so the hit-test loop below
    // can walk a running `y` offset instead of assuming a uniform card.
    let mut card_heights: Vec<u16> = Vec::with_capacity(tasks.len());
    for (row, tf) in tasks.iter().enumerate() {
        let blocked = tf.task.is_blocked(columns);
        // 2-char prefix when blocked so the badge can't visually melt into
        // the title text on narrow columns. Lock glyph stays in the same
        // slot whether or not other rows show one. Kept on line 1 only.
        let badge_prefix = if blocked { "🔒 " } else { "" };
        let (line1, line2) =
            wrap_title_two_lines(&format!("{badge_prefix}{}", tf.task.title), max_text);
        let title_style = if blocked {
            Style::default()
                .fg(palette().ansi_dark_gray)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().add_modifier(Modifier::BOLD)
        };
        let mut lines = vec![Line::from(Span::styled(line1, title_style))];
        if let Some(line2) = line2 {
            lines.push(Line::from(Span::styled(line2, title_style)));
        }
        // Meta line: workflow badge (bg-filled) + `⎇ branch`. Always emitted
        // — even when blank — so every card carries a title+meta pair and the
        // height stays 2 (single-line title) or 3 (wrapped title) rows.
        lines.push(card_meta_line(
            &tf.task,
            app.input.tracker_owner(tf).as_ref(),
            &tf.home,
            &app.input.workflows,
            app.task_workflow_name(&tf.task),
            show_card_workflow_label,
            max_text,
        ));
        // An issue with an estimate ends on a bar of elapsed / estimate, its
        // last row; a card without one keeps its shape.
        if let Some(est) = app.input.estimate(&tf.task.id) {
            lines.push(estimate_bar_line(&est.progress(chrono::Utc::now()), max_text));
        }

        card_heights.push(lines.len() as u16);

        let mut item = ListItem::new(lines);
        if focused && row == app.selected_row {
            item = item.style(
                Style::default()
                    .bg(palette().selection)
                    .fg(palette().ansi_white)
                    .add_modifier(Modifier::BOLD),
            );
        }
        items.push(item);
        // One blank spacer between cards — never after the last.
        if row != last_row {
            items.push(ListItem::new(Line::from("")));
        }
    }
    // Until its first history page lands the done column says it's filling,
    // or, when the read failed, that it couldn't load (the closed refresher
    // keeps re-reading on the refresh cadence), never a bare "(empty)".
    let history = (column.category == StatusCategory::Done)
        .then(|| done_history_row(app))
        .flatten();
    if items.is_empty() && history.is_none() {
        items.push(ListItem::new(Line::from(Span::styled(
            "(empty)",
            Style::default().fg(palette().ansi_dark_gray),
        ))));
    }
    if let Some((text, color)) = history {
        items.push(ListItem::new(Line::from(Span::styled(
            text,
            Style::default().fg(color).add_modifier(Modifier::ITALIC),
        ))));
    }
    // The done column is history loaded on demand (§4): when the closed page
    // reports more, offer a "load more" row under the cards. Purely a visual
    // affordance — it sits outside `column_tasks`, so it never participates in
    // card selection; the bound action (`m`) fetches the next page.
    if column.category == StatusCategory::Done && app.has_more_done() {
        items.push(ListItem::new(Line::from(Span::styled(
            if app.loading_more_done() { "loading…" } else { "↓ load more (m)" },
            Style::default()
                .fg(palette().ansi_dark_gray)
                .add_modifier(Modifier::ITALIC),
        ))));
    }

    let mut state = ListState::default();
    if focused && !tasks.is_empty() {
        // Each card is preceded by a one-row spacer item (except the
        // first), so the selected card sits at list index `row * 2`.
        state.select(Some(app.selected_row * 2));
    }
    let list = List::new(items);
    f.render_stateful_widget(list, list_area, &mut state);

    // Cards are now variable height: 2 rows for a single-line title, 3 when
    // the title wraps to two lines (see `card_heights`, filled as the items
    // were built). Walk a running `y` offset so each card's `CardHit` rect
    // matches its actual rendered footprint. Clip the last visible card if
    // it overflows the list area so clicks far below it don't count. Scroll
    // offsets aren't tracked here — a long column that scrolls past its
    // visible area will mis-attribute clicks for any row off-screen;
    // tolerable until columns regularly exceed visible height.
    let list_bottom = list_area.y.saturating_add(list_area.height);
    let mut card_top = list_area.y;
    let last_row = card_heights.len().saturating_sub(1);
    for (row, &rows) in card_heights.iter().enumerate() {
        if card_top >= list_bottom {
            break;
        }
        let card_height = (list_bottom - card_top).min(rows);
        hits.push(CardHit {
            area: Rect {
                x: list_area.x,
                y: card_top,
                width: list_area.width,
                height: card_height,
            },
            col_idx,
            row_idx: row,
        });
        card_top = card_top.saturating_add(rows);
        // Skip the blank spacer row rendered between cards (not after the
        // last one). No CardHit is recorded for it, so a click in the gap
        // misses every card — matching the un-highlighted empty row.
        if row != last_row {
            card_top = card_top.saturating_add(1);
        }
    }
}

/// The lines the done column shows above its cards when its history is old and
/// couldn't be refreshed: `History from 27m ago · couldn't refresh · r retry`
/// (the refresh key), broken between its parts to fit `width`. Empty otherwise,
/// and while a search's results stand in for the history.
fn stale_history_lines(app: &KanbanApp, width: usize) -> Vec<String> {
    let Some(stale) = app.input.closed.stale().filter(|_| !app.search.showing_results()) else {
        return Vec::new();
    };
    let mut parts = board_rules::stale_history_note(stale, chrono::Utc::now()).to_vec();
    if !stale.retrying {
        if let Some(chord) = app.keymaps().kanban.first_chord_for(KanbanAction::Refresh) {
            parts.push(format!("{} retry", format_chord_or_unbound(Some(chord), app.display_style())));
        }
    }
    let mut lines: Vec<String> = Vec::new();
    for part in parts {
        match lines.last_mut() {
            Some(line) if line.chars().count() + 3 + part.chars().count() <= width => {
                line.push_str(" · ");
                line.push_str(&part);
            }
            _ => lines.push(part),
        }
    }
    lines
}

/// The row the done column shows under its cards while it has no history:
/// "loading history…" while the first page is on its way, or "couldn't load
/// history" when the read failed. `None` once a page landed, and while a
/// search's results stand in for the history.
fn done_history_row(app: &KanbanApp) -> Option<(&'static str, Color)> {
    if app.search.showing_results() {
        return None;
    }
    if app.input.closed.failure().is_some() {
        Some((DONE_HISTORY_FAILED, palette().ansi_yellow))
    } else if app.input.closed.filling() {
        Some(("loading history…", palette().ansi_dark_gray))
    } else {
        None
    }
}

/// The done column's row when its first history read failed.
const DONE_HISTORY_FAILED: &str = "couldn't load history · retrying";

fn render_footer(f: &mut Frame, app: &KanbanApp, area: Rect) {
    // Nav / move / reorder / open / refresh / workflow glyphs come from
    // the merged keymaps, rendered in the host platform's convention.
    // `filter` (workspace dropdown) is still ad-hoc on `f`, so it stays
    // literal. Multi-bound actions show their first chord.
    let km = app.keymaps();
    let style = app.display_style();
    let fc = |c| format_chord_or_unbound(c, style);
    let mut text = format!(
        "  {}/{} col   {}/{} row   {} open   {}/{} move col   {}/{} reorder   {} workflow   f filter   / search   {} refresh",
        fc(km.kanban.first_chord_for(KanbanAction::NavLeft)),
        fc(km.kanban.first_chord_for(KanbanAction::NavRight)),
        fc(km.kanban.first_chord_for(KanbanAction::NavDown)),
        fc(km.kanban.first_chord_for(KanbanAction::NavUp)),
        fc(km.kanban.first_chord_for(KanbanAction::OpenPopover)),
        fc(km.kanban.first_chord_for(KanbanAction::MoveCardLeft)),
        fc(km.kanban.first_chord_for(KanbanAction::MoveCardRight)),
        fc(km.kanban.first_chord_for(KanbanAction::ReorderUp)),
        fc(km.kanban.first_chord_for(KanbanAction::ReorderDown)),
        fc(km.kanban.first_chord_for(KanbanAction::CycleWorkflowFilter)),
        fc(km.kanban.first_chord_for(KanbanAction::Refresh)),
    );
    if app.show_new_issue {
        text.push_str("   n new");
    }
    // Only advertise the workspace jump when the selected card actually has
    // one — its absence from the footer is the board-side "no workspace to
    // open" signal, mirroring the status-line message pressing `o` yields.
    if app
        .selected_task()
        .is_some_and(|tf| tf.task.assigned_to.is_some())
    {
        text.push_str(&format!(
            "   {} workspace",
            fc(km.kanban.first_chord_for(KanbanAction::OpenWorkspace)),
        ));
    }
    let keys = Line::from(Span::styled(text, Style::default().fg(palette().ansi_dark_gray)));
    let status = if app.status_line.is_empty() {
        Line::raw("")
    } else {
        Line::from(Span::styled(
            format!("  {}", app.status_line),
            Style::default().fg(palette().ansi_yellow),
        ))
    };
    f.render_widget(Paragraph::new(vec![keys, status]), area);
}

/// Render the workspace filter dropdown as a small popover anchored under
/// the filter chip. The popover paints over the column headers + cards
/// (`Clear` strips whatever was underneath), but does NOT suppress the
/// title-row chip itself — keeping the chip visible while the dropdown
/// is open is the visual link between the two.
fn render_workspace_dropdown(f: &mut Frame, app: &mut KanbanApp, area: Rect) {
    let opts = app.dropdown_options();
    if opts.is_empty() {
        // Defensive: an empty options list means there's nothing to
        // pick. Close it so a stale dropdown doesn't linger.
        app.close_workspace_dropdown();
        return;
    }
    let cursor = app
        .workspace_dropdown
        .as_ref()
        .map(|d| d.cursor)
        .unwrap_or(0);

    // Width = widest "Workspace name (count)" row + 6 chars of chrome
    // (border, padding, arrow). Cap so the popover never spans more
    // than ~⅓ of the screen — narrow lists shouldn't sprawl. The lower
    // bound is sized to fit the " Filter by workspace " title.
    let max_label_w = opts
        .iter()
        .map(|o| dropdown_row_text(o).chars().count())
        .max()
        .unwrap_or(10);
    let desired_w = (max_label_w + 6).max(24) as u16;
    let popover_w = desired_w.min(area.width).min(area.width / 3 + 8);
    // Anchor right edge to the chip's right edge so the dropdown
    // visually drops out of the chip. Fall back to right-aligned in
    // the full area if the chip rect isn't recorded (narrow term).
    let popover_x = match app.filter_chip_hit {
        Some(chip) => {
            let right = chip.x.saturating_add(chip.width);
            right.saturating_sub(popover_w).max(area.x)
        }
        None => area.x.saturating_add(area.width).saturating_sub(popover_w),
    };
    // 2 lines of chrome (top + bottom borders), 1 footer hint, then
    // one line per option. Cap at the available terminal height so the
    // popover can't render off-screen.
    let popover_h = (opts.len() as u16 + 3).min(area.height.saturating_sub(1));
    // Place directly under the title row (area.y + 1) so the chip
    // remains visible above it.
    let popover_y = area
        .y
        .saturating_add(1)
        .min(area.y + area.height.saturating_sub(popover_h));

    let popover_area = Rect {
        x: popover_x,
        y: popover_y,
        width: popover_w,
        height: popover_h,
    };

    f.render_widget(Clear, popover_area);
    let inner = crate::overlay::dialog_frame(f.buffer_mut(), popover_area, None, Some("Filter by workspace"));

    // Split inner: option list on top, single-line hint footer on bottom.
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let list_area = chunks[0];
    let hint_area = chunks[1];

    let mut hits: Vec<DropdownHit> = Vec::with_capacity(opts.len());
    let mut items: Vec<ListItem> = Vec::with_capacity(opts.len());
    for (idx, opt) in opts.iter().enumerate() {
        let active = app.input.workspace_filter == opt.filter;
        let label = dropdown_row_text(opt);
        // Active filter gets a leading bullet so the user can tell at
        // a glance which row is currently applied. The selected row
        // (cursor) gets the shared selection-gray bg via List
        // highlight_style below.
        let prefix = if active { "● " } else { "  " };
        let label_style = if active {
            Style::default()
                .fg(palette().ansi_cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let line = Line::from(vec![
            Span::styled(prefix, Style::default().fg(palette().ansi_cyan)),
            Span::styled(label, label_style),
        ]);
        items.push(ListItem::new(line));
        // Hit-test rect is one terminal row tall, full inner width.
        // List indents items by 0; the cursor highlight bg is applied
        // by the List widget so we don't need to model it here.
        let row_y = list_area.y.saturating_add(idx as u16);
        if row_y < list_area.y.saturating_add(list_area.height) {
            hits.push(DropdownHit {
                area: Rect {
                    x: list_area.x,
                    y: row_y,
                    width: list_area.width,
                    height: 1,
                },
                option_idx: idx,
            });
        }
    }

    let mut state = ListState::default();
    state.select(Some(cursor.min(opts.len().saturating_sub(1))));
    let list = List::new(items).highlight_style(
        Style::default()
            .bg(palette().selection)
            .fg(palette().ansi_white)
            .add_modifier(Modifier::BOLD),
    );
    f.render_stateful_widget(list, list_area, &mut state);

    let hint = Line::from(Span::styled(
        " ↑↓ nav · ↵ select · c clear · esc close",
        Style::default().fg(palette().ansi_dark_gray),
    ));
    f.render_widget(Paragraph::new(hint), hint_area);

    app.dropdown_hits = hits;
}

/// Single-row text for an option: `<label> (<count>)`. Used both for
/// layout (computing popover width) and for rendering, so the two stay
/// byte-identical.
fn dropdown_row_text(opt: &DropdownOption) -> String {
    let label = match &opt.filter {
        None => "All".to_string(),
        Some(f) => f.label(),
    };
    format!("{} ({})", label, opt.count)
}

/// Workflow filter dropdown — same anchor logic as the workspace one but
/// keyed off [`KanbanApp::workflow_chip_hit`] so it drops below the
/// workflow chip. Kept as a separate function from the workspace dropdown
/// so each can evolve (footer hints, future per-dropdown affordances)
/// independently.
fn render_workflow_dropdown(f: &mut Frame, app: &mut KanbanApp, area: Rect) {
    let opts = app.workflow_dropdown_options();
    if opts.is_empty() {
        app.close_workflow_dropdown();
        return;
    }
    let cursor = app
        .workflow_dropdown
        .as_ref()
        .map(|d| d.cursor)
        .unwrap_or(0);

    let max_label_w = opts
        .iter()
        .map(|o| workflow_dropdown_row_text(o).chars().count())
        .max()
        .unwrap_or(10);
    let desired_w = (max_label_w + 6).max(22) as u16;
    let popover_w = desired_w.min(area.width).min(area.width / 3 + 8);
    let popover_x = match app.workflow_chip_hit {
        Some(chip) => {
            let right = chip.x.saturating_add(chip.width);
            right.saturating_sub(popover_w).max(area.x)
        }
        None => area.x.saturating_add(area.width).saturating_sub(popover_w),
    };
    let popover_h = (opts.len() as u16 + 3).min(area.height.saturating_sub(1));
    let popover_y = area
        .y
        .saturating_add(1)
        .min(area.y + area.height.saturating_sub(popover_h));

    let popover_area = Rect {
        x: popover_x,
        y: popover_y,
        width: popover_w,
        height: popover_h,
    };

    f.render_widget(Clear, popover_area);
    let inner = crate::overlay::dialog_frame(f.buffer_mut(), popover_area, None, Some("Filter by workflow"));

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let list_area = chunks[0];
    let hint_area = chunks[1];

    let mut hits: Vec<DropdownHit> = Vec::with_capacity(opts.len());
    let mut items: Vec<ListItem> = Vec::with_capacity(opts.len());
    for (idx, opt) in opts.iter().enumerate() {
        let active = app.workflow_filter == opt.filter;
        let label = workflow_dropdown_row_text(opt);
        let prefix = if active { "● " } else { "  " };
        let label_style = if active {
            Style::default()
                .fg(palette().ansi_cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let line = Line::from(vec![
            Span::styled(prefix, Style::default().fg(palette().ansi_cyan)),
            Span::styled(label, label_style),
        ]);
        items.push(ListItem::new(line));
        let row_y = list_area.y.saturating_add(idx as u16);
        if row_y < list_area.y.saturating_add(list_area.height) {
            hits.push(DropdownHit {
                area: Rect {
                    x: list_area.x,
                    y: row_y,
                    width: list_area.width,
                    height: 1,
                },
                option_idx: idx,
            });
        }
    }

    let mut state = ListState::default();
    state.select(Some(cursor.min(opts.len().saturating_sub(1))));
    let list = List::new(items).highlight_style(
        Style::default()
            .bg(palette().selection)
            .fg(palette().ansi_white)
            .add_modifier(Modifier::BOLD),
    );
    f.render_stateful_widget(list, list_area, &mut state);

    let hint = Line::from(Span::styled(
        " ↑↓ nav · ↵ select · c clear · esc close",
        Style::default().fg(palette().ansi_dark_gray),
    ));
    f.render_widget(Paragraph::new(hint), hint_area);

    app.workflow_dropdown_hits = hits;
}

/// Sibling of [`dropdown_row_text`] for workflow options. Keeping it
/// separate avoids overloading the workspace-side row formatter with a
/// trait/enum that adds nothing to the only two callers.
fn workflow_dropdown_row_text(opt: &WorkflowDropdownOption) -> String {
    let label = match &opt.filter {
        None => "All".to_string(),
        Some(name) => name.clone(),
    };
    format!("{} ({})", label, opt.count)
}

/// Header text for a workflow column. The canonical 5-status names get
/// the familiar uppercase labels (`BACKLOG`, `IN PROGRESS`, …); custom
/// status names fall through to a generic uppercase rendering so a
/// `Design` status renders as `DESIGN` without the renderer needing a
/// per-workflow lookup table.
/// A category's symbol: the workflow builder's canvas and panel, and the
/// palette's issue rows.
pub(crate) fn category_glyph(category: StatusCategory) -> &'static str {
    match category {
        StatusCategory::Backlog => "◌",
        StatusCategory::Ready => "○",
        StatusCategory::Active => "◐",
        StatusCategory::Handoff => "◑",
        StatusCategory::Done => "●",
        StatusCategory::Archived => "⊘",
    }
}

/// Header colour for a column. Driven by [`StatusCategory`] so a
/// renamed Review-step column (e.g. a workflow's `QA` status with
/// `category: handoff`) still gets the same magenta the canonical
/// Review column has — generic code keys off category, not name.
pub(crate) fn category_color(category: StatusCategory) -> Color {
    match category {
        StatusCategory::Backlog => palette().ansi_gray,
        StatusCategory::Ready => palette().ansi_blue,
        StatusCategory::Active => palette().ansi_yellow,
        StatusCategory::Handoff => palette().ansi_magenta,
        StatusCategory::Done => palette().ansi_green,
        // Closed-without-shipping (Cancelled / Won't Fix / Duplicate).
        // Darker than Backlog so the eye reads it as terminal-inactive,
        // not waiting-for-triage.
        StatusCategory::Archived => palette().ansi_dark_gray,
    }
}

/// Per-Column header colour, retained for spots (the popover header,
/// the dep-list badges) that still take a `Column` directly. Routes
/// through [`category_color`] so the canonical 5-status palette stays
/// the single source of truth.
fn column_color(c: &Column) -> Color {
    category_color(c.category())
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Wrap `title` to at most two lines within `max` columns, using char
/// count as the width proxy (matching [`truncate`] and the rest of the
/// card layout, which don't account for wide glyphs). Line 1 fills the
/// width, breaking on the last space that fits so a word isn't split when
/// avoidable; a first token longer than the width hard-wraps at `max`.
/// Line 2 holds the remainder, truncated with `…` when it overflows.
///
/// Returns `(line1, None)` when the title fits on one line, so the caller
/// can render a 2-row card; `(line1, Some(line2))` when it wraps (3-row
/// card).
fn wrap_title_two_lines(title: &str, max: usize) -> (String, Option<String>) {
    if max == 0 {
        return (String::new(), None);
    }
    let chars: Vec<char> = title.chars().collect();
    if chars.len() <= max {
        return (title.to_string(), None);
    }
    // Prefer the last space at or before `max` so line 1 ends on a word
    // boundary; ignore a space at index 0 (would leave line 1 empty) and
    // hard-wrap at `max` when the first token alone overflows the width.
    let break_idx = (1..=max).rev().find(|&i| chars[i] == ' ');
    let (line1_end, remainder_start) = match break_idx {
        Some(i) => (i, i + 1), // drop the breaking space
        None => (max, max),    // hard wrap mid-token
    };
    let line1: String = chars[..line1_end].iter().collect();
    let remainder: String = chars[remainder_start..].iter().collect();
    (line1, Some(truncate(&remainder, max)))
}

/// The fill of a card's estimate bar ([`estimate_bar_line`]).
const ESTIMATE_FILL: &str = "▬";
/// The bar's track, past the fill.
const ESTIMATE_TRACK: &str = "─";

/// A card's last row when its issue has an estimate: `width` cells of
/// elapsed / estimate ([`estimate_bar_spans`]).
fn estimate_bar_line(progress: &shelbi_app::estimate::EstimateProgress, width: usize) -> Line<'static> {
    Line::from(estimate_bar_spans(progress, width))
}

/// An estimate bar `width` cells wide: the fill over a dim track, all of it
/// in the warning color once overdue ([`shelbi_app::estimate`]). The board
/// cards end on it and the Jobs table draws it for a running job.
pub(crate) fn estimate_bar_spans(progress: &shelbi_app::estimate::EstimateProgress, width: usize) -> Vec<Span<'static>> {
    let filled = progress.filled_cells(width).min(width);
    let fill = if progress.overdue() {
        palette().ansi_yellow
    } else {
        palette().ansi_cyan
    };
    vec![
        Span::styled(ESTIMATE_FILL.repeat(filled), Style::default().fg(fill)),
        Span::styled(
            ESTIMATE_TRACK.repeat(width - filled),
            Style::default().fg(palette().ansi_dark_gray),
        ),
    ]
}

/// Build the card's meta line: the task's workflow name rendered as a
/// small background-filled badge, followed on the same line by the branch
/// prefixed with `⎇ ` (dim, truncated to the remaining width).
///
/// `show_workflow_name` mirrors the column-header `show_workflow_label`:
/// true when the visible board mixes more than one workflow, so naming
/// each card's workflow disambiguates which lane it belongs to. When
/// false, the badge is suppressed (the column header already implies it)
/// and the meta line is just `⎇ branch`. When there's neither a badge nor
/// a branch to show, returns `Line::raw("")` — the row is still emitted so
/// the card keeps its title+meta shape, it just renders blank.
fn card_meta_line(
    task: &Issue,
    owner: Option<&TrackerOwner>,
    home: &shelbi_state::IssueHome,
    workflows: &[Workflow],
    workflow_name: &str,
    show_workflow_name: bool,
    max_text: usize,
) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;

    // On a shared remote tracker, a card that isn't the user's leads with
    // whose it is (`@alice`, `unassigned`), first so truncation never hides
    // it: Shelbi won't start it without an explicit `issue start --take`. One
    // that starting assigns to them reads `claim on start`.
    if let Some(owner) = owner.filter(|o| !o.is_mine()) {
        let mark = truncate(&owner.label(), max_text);
        used += mark.chars().count();
        spans.push(Span::styled(mark, Style::default().fg(palette().ansi_yellow)));
    }

    // A tracked card shows the tracker's mark and its identifier (`◆
    // ENG-482`, `● #123`) before the workflow; a local one shows nothing
    // (`Plans/tracker-per-workflow.md` [D16], U5).
    if let Some((backend, id)) = shelbi_app::view::tracker_tag(home) {
        let sep = usize::from(!spans.is_empty());
        let remaining = max_text.saturating_sub(used + sep);
        if remaining > 0 {
            if sep == 1 {
                spans.push(Span::raw(" "));
            }
            let tag = truncate(&format!("{} {id}", tracker_glyph(backend)), remaining);
            used += sep + tag.chars().count();
            let mut chars = tag.chars();
            let glyph: String = chars.next().into_iter().collect();
            spans.push(Span::styled(glyph, Style::default().fg(tracker_color(backend))));
            spans.push(Span::styled(chars.collect::<String>(), Style::default().fg(palette().foreground)));
        }
    }

    if show_workflow_name {
        if !spans.is_empty() {
            used += 1;
            spans.push(Span::raw(" "));
        }
        // One space of padding either side so the background reads as a
        // chip rather than butting straight against the glyphs.
        let badge = truncate(&format!(" {workflow_name} "), max_text.saturating_sub(used));
        used += badge.chars().count();
        spans.push(Span::styled(
            badge,
            Style::default()
                .bg(palette().workflow_badge_bg)
                .fg(palette().workflow_badge_fg),
        ));
    }

    if let Some(branch) = card_branch(task, workflows, workflow_name) {
        // A single space separates the badge from the branch; skip it when
        // the badge is hidden so the branch sits flush with the gutter.
        let sep = if spans.is_empty() { 0 } else { 1 };
        let remaining = max_text.saturating_sub(used + sep);
        if remaining > 0 {
            if sep == 1 {
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(
                truncate(&format!("⎇ {branch}"), remaining),
                Style::default().fg(palette().ansi_dark_gray),
            ));
        }
    }

    if spans.is_empty() {
        return Line::raw("");
    }
    Line::from(spans)
}

/// A tracker's mark on a card's meta line.
fn tracker_glyph(backend: shelbi_core::IssueTrackerBackend) -> char {
    match backend {
        shelbi_core::IssueTrackerBackend::Linear => '◆',
        shelbi_core::IssueTrackerBackend::Github => '●',
        shelbi_core::IssueTrackerBackend::Jira | shelbi_core::IssueTrackerBackend::FileSystem => '◇',
    }
}

/// The mark's color: Linear's violet, GitHub's plain foreground.
fn tracker_color(backend: shelbi_core::IssueTrackerBackend) -> ratatui::style::Color {
    match backend {
        shelbi_core::IssueTrackerBackend::Linear => palette().ansi_magenta,
        _ => palette().foreground,
    }
}

// ---------------------------------------------------------------------------
// Move persistence

/// Spawn one card-move persistence step on a background thread and hand back the
/// receiver its result will arrive on. The UI thread never blocks on the daemon
/// probe, the branch cut, a gated merge, or the `move_status` write;
/// [`poll_pending_moves`] drains the receiver each tick.
///
/// [`poll_pending_moves`]: KanbanApp::poll_pending_moves
fn spawn_persist_move(
    project_name: &str,
    id: &str,
    target: Column,
    persister: Arc<dyn MovePersister>,
) -> Receiver<PersistResult> {
    let (tx, rx) = std::sync::mpsc::channel();
    let project = project_name.to_string();
    let id = id.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(persister.persist(&project, &id, &target));
    });
    rx
}

/// Persist a single card move to `target`, off the UI thread: the daemon check,
/// then [`move_issue_with`] — the same library function behind
/// `shelbi issue move`, so every action the workflow declares on the edge runs
/// from the board exactly as it does from the CLI (in-progress branch cut, a
/// merge edge's gated merge BEFORE the status write, `move_status`,
/// `append_task_event`, post-merge cleanup).
///
/// Any failure returns a ready-to-display message (keeping the historical
/// `move blocked:` / `branch cut failed:` / `move failed:` prefixes, plus
/// `merge failed:` for a merge edge) and leaves the card where it was: a failed
/// gated merge merges nothing and writes nothing.
fn persist_move_step(
    project_name: &str,
    id: &str,
    target: &Column,
    runner: &dyn TransitionRunner,
) -> PersistResult {
    // Gate before the in-progress lifecycle can create a git branch. A stale
    // daemon must leave both disk and the repository untouched.
    if let Err(e) = shelbi_state::ensure_daemon_matches_for_mutation() {
        return Err(format!("move blocked: {e}"));
    }
    let store =
        shelbi_state::issue_store_for(project_name).map_err(|e| format!("move failed: {e}"))?;
    let mut cleanup_error = None;
    let outcome = move_issue_with(
        store.as_ref(),
        runner,
        &MoveRequest {
            project: project_name,
            id,
            to: target.as_str(),
            reason: "user:tui",
            workspace_fallback: "board",
            skip_transition_actions: false,
        },
        &mut |w| match w {
            // The CLI prints this to stderr; here the board already renders
            // the card under the fallback workflow, so it only goes to the log.
            MoveWarning::WorkflowFallback { .. } => {
                tracing::warn!(task = %id, "{w}");
            }
            MoveWarning::PostMergeCleanup { .. }
            | MoveWarning::EdgeCommand { .. }
            | MoveWarning::EdgeCleanup { .. }
            | MoveWarning::ZenDemotion { .. } => {
                cleanup_error = Some(w.to_string());
            }
        },
    )
    .map_err(|e| match e {
        MoveError::BranchCut(e) => format!("branch cut failed: {e}"),
        MoveError::LoadProject(e) => format!("load project failed: {e}"),
        MoveError::Merge { from, error, .. } => {
            format!("merge failed: {id} stays in {from}: {error}")
        }
        MoveError::Push { from, error, .. } => {
            format!("push failed: {id} stays in {from}: {error}")
        }
        MoveError::Run { from, error, .. } => {
            format!("run failed: {id} stays in {from}: {error}")
        }
        e @ (MoveError::Move(_) | MoveError::EventAppend { .. }) => format!("move failed: {e}"),
    })?;
    Ok(PersistedMove {
        // A skipped merge (No Git) has nothing to say it merged.
        merged: outcome.merge.filter(|gm| gm.merged()).map(|gm| gm.detail),
        cleanup_error,
    })
}

// ---------------------------------------------------------------------------
// Issue detail popover

/// The 80%×80% centered box the task-detail popover fills within `area`.
/// Exposed so the review interface's description popover (which reuses
/// [`render_task_popover_into`]) sizes its overlay identically to the board's.
pub(crate) fn popover_rect(area: Rect) -> Rect {
    centered_rect(80, 80, area)
}

fn render_popover(f: &mut Frame, app: &mut KanbanApp, area: Rect) {
    let popover_area = popover_rect(area);

    // Clear underneath so the kanban columns don't bleed through.
    f.render_widget(Clear, popover_area);

    // Gather the popover's inputs from the app, then hand them to the shared
    // renderer. Cloning the open task (a small struct) and the columns map
    // sidesteps the borrow conflict between reading the task and mutably
    // clamping the popover's scroll; both are what the per-frame draw already
    // did (`tf.body.clone()` + `task_columns()`).
    let tf = app
        .popover
        .as_ref()
        .and_then(|p| app.tasks.iter().find(|t| t.task.id == p.task_id))
        .cloned();
    let columns = app.task_columns();
    let style = app.display_style();
    let owner = tf.as_ref().and_then(|tf| app.input.tracker_owner(tf));
    let estimate = tf.as_ref().and_then(|tf| app.input.estimate(&tf.task.id));
    let session = tf.as_ref().and_then(|tf| app.input.agent_session(&tf.task.id)).cloned();
    let move_label = tf.as_ref().and_then(|tf| app.popover_move_label(tf));
    let reason = tf.as_ref().and_then(|tf| app.input.board_reason(&tf.task.id));
    let why_open = app.popover_why;
    let Some(pop) = app.popover.as_mut() else {
        return;
    };
    pop.pr_row = render_task_popover_into(
        f,
        popover_area,
        tf.as_ref(),
        owner.as_ref(),
        estimate.as_ref(),
        session.as_ref(),
        reason.as_ref().map(|r| PopoverReason { reason: r, open: why_open }),
        &columns,
        &mut pop.scroll,
        &app.keymaps,
        style,
        move_label.as_deref(),
    );
}

/// Render the task-detail popover body into an already-centered, already-cleared
/// `popover_area` (the caller owns the [`Clear`] so this can be reused by an
/// overlay framework that clears its own rect). Shared by the kanban board's
/// [`render_popover`] and the review interface's description popover so both
/// show the same bordered box (the dialogs' shared frame), metadata header, markdown body, and footer.
/// `tf` is the task to show (`None` renders the "issue no longer exists" stub);
/// `owner` is its tracker ownership (`None` off a remote tracker, or where the
/// caller has no gate); `estimate` its estimate while it has one (`None` where
/// the caller has no board); `session` what its agent runs, likewise; `columns`
/// resolves dependency labels; `scroll` is clamped against the wrapped body
/// height in place. Returns where the pull-request row landed, when there
/// is one to open, for the caller's click map. `move_label` is the card's
/// Move to Linear / Make local (`t`), where the caller offers it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_task_popover_into(
    f: &mut Frame,
    popover_area: Rect,
    tf: Option<&IssueFile>,
    owner: Option<&TrackerOwner>,
    estimate: Option<&IssueEstimate>,
    session: Option<&AgentSessionInfo>,
    reason: Option<PopoverReason<'_>>,
    columns: &HashMap<String, Column>,
    scroll: &mut u16,
    keymaps: &Keymaps,
    style: DisplayStyle,
    move_label: Option<&str>,
) -> Option<Rect> {
    let (header_lines, body_text, title) = match tf {
        Some(tf) => (
            popover_header(tf, owner, estimate, session, reason, columns),
            // The title is in the frame: a first heading repeating it is left out.
            shelbi_app::board::body_without_title(&tf.task.title, &tf.body).to_string(),
            tf.task.title.clone(),
        ),
        None => (
            Vec::new(),
            "(issue no longer exists — press esc to close)".to_string(),
            "Missing issue".to_string(),
        ),
    };

    let title_text = truncate(&title, popover_area.width.saturating_sub(4) as usize);
    let inner = crate::overlay::dialog_frame(f.buffer_mut(), popover_area, None, Some(&title_text));

    // Layout inside the border: header (fixed height) → separator → body
    // (scrollable) → footer (hint line).
    let header_height = header_lines.len() as u16;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height),
            Constraint::Length(1), // separator
            Constraint::Min(1),    // body
            Constraint::Length(1), // hint
        ])
        .split(inner);

    // The PR row's place, before the header lines are consumed by the widget.
    let pr = tf.and_then(|tf| shelbi_app::board::task_pr(&tf.task));
    let pr_row = pr
        .as_ref()
        .filter(|pr| pr.url.is_some())
        .and_then(|_| header_lines.iter().position(|line| {
            line.spans.first().is_some_and(|s| s.content == meta_label(PR_LABEL).content)
        }))
        .and_then(|i| u16::try_from(i).ok())
        .filter(|i| *i < chunks[0].height)
        .map(|i| Rect {
            x: chunks[0].x,
            y: chunks[0].y + i,
            width: chunks[0].width,
            height: 1,
        });
    if !header_lines.is_empty() {
        f.render_widget(Paragraph::new(header_lines), chunks[0]);
    }
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(chunks[1].width as usize),
            Style::default().fg(palette().ansi_dark_gray),
        ))),
        chunks[1],
    );

    // Pre-wrap so inline-code highlights stay within the popover's inner
    // width — see `markdown::render_note`.
    let lines = crate::markdown::render_note(&body_text, chunks[2].width as usize);
    // Clamp scroll at the bottom against this frame's wrapped-line count,
    // same render-time clamp the activity feed uses — the scroll methods
    // only saturate at the top and can't know the wrapped height.
    let total_lines = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let max_scroll = total_lines.saturating_sub(chunks[2].height);
    if *scroll > max_scroll {
        *scroll = max_scroll;
    }
    let body = Paragraph::new(lines).scroll((*scroll, 0));
    f.render_widget(body, chunks[2]);

    // First-chord-only: the popover's `close` and `scroll` actions each
    // carry several bindings (esc/enter/space/q, j/k/↑/↓), but the hint
    // shows just the first — the full list lives in `config list-actions`.
    let km = keymaps;
    let fc = |c| format_chord_or_unbound(c, style);
    let mut hint_text = format!(
        "  {}  close      {}/{}  scroll      {}  top      {}/{}  move col",
        fc(km.popover.first_chord_for(PopoverAction::Close)),
        fc(km.popover.first_chord_for(PopoverAction::ScrollDown)),
        fc(km.popover.first_chord_for(PopoverAction::ScrollUp)),
        fc(km.popover.first_chord_for(PopoverAction::ScrollHome)),
        fc(km.popover.first_chord_for(PopoverAction::MoveLeft)),
        fc(km.popover.first_chord_for(PopoverAction::MoveRight)),
    );
    // The open card already shows its `workspace @name` line in the header
    // when assigned; offer the jump only then, so a card with no workspace
    // simply lacks the affordance rather than pressing `o` to no visible
    // effect (the popover covers the status line).
    if tf.is_some_and(|tf| tf.task.assigned_to.is_some()) {
        hint_text.push_str(&format!(
            "      {}  workspace",
            fc(km.popover.first_chord_for(PopoverAction::OpenWorkspace)),
        ));
    }
    if pr_row.is_some() {
        hint_text.push_str(&format!(
            "      {}  open PR",
            fc(km.popover.first_chord_for(PopoverAction::OpenPr)),
        ));
    }
    // Routed outside keys.yaml (like the board's `m` and `/`): a fixed key.
    if let Some(label) = move_label {
        hint_text.push_str(&format!("      t  {}", label.to_lowercase()));
    }
    // `w`, a fixed key like `t`: the per-rule trace under the board line.
    if let Some(r) = reason.filter(|r| !r.reason.rows.is_empty()) {
        hint_text.push_str(if r.open { "      w  hide why" } else { "      w  why" });
    }
    let hint = Line::from(Span::styled(
        hint_text,
        Style::default().fg(palette().ansi_dark_gray),
    ));
    f.render_widget(Paragraph::new(hint), chunks[3]);
    pr_row
}

/// Why the popover's card is on the board, and whether its per-rule trace
/// is showing (`w`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct PopoverReason<'a> {
    pub reason: &'a shelbi_app::view::BoardReason,
    pub open: bool,
}

/// The popover's board line (`board: On the board through My work`), held in
/// yellow, and when `open` each rule's conditions under it, aligned as
/// `shelbi issue why` prints them.
fn board_reason_lines(r: PopoverReason<'_>) -> Vec<Line<'static>> {
    let reason = r.reason;
    let style = if reason.held { Style::default().fg(palette().ansi_yellow) } else { Style::default() };
    let mut lines = vec![Line::from(vec![meta_label("board"), Span::styled(reason.line.clone(), style)])];
    if r.open {
        let dim = Style::default().fg(palette().ansi_dark_gray);
        for row in shelbi_core::matching::render_rows(&reason.rows).lines() {
            lines.push(Line::from(Span::raw(row.to_string())));
        }
        if let Some(attrs) = &reason.attrs {
            lines.push(Line::from(Span::styled(format!("  {attrs}"), dim)));
        }
    }
    lines
}

pub(crate) fn popover_header(
    tf: &IssueFile,
    owner: Option<&TrackerOwner>,
    estimate: Option<&IssueEstimate>,
    session: Option<&AgentSessionInfo>,
    reason: Option<PopoverReason<'_>>,
    columns: &HashMap<String, Column>,
) -> Vec<Line<'static>> {
    let task = &tf.task;
    let mut lines: Vec<Line<'static>> = Vec::new();

    lines.push(meta_row("id", &task.id));
    // Why it's on the board, under its identity (`Plans/tracker-matching-rules.md` §5).
    if let Some(r) = reason {
        lines.extend(board_reason_lines(r));
    }
    let col_label = column_label(task.column.default_status_name());
    let col_span = Span::styled(col_label, Style::default().fg(column_color(&task.column)));
    let mut col_line = vec![meta_label("column"), col_span];
    col_line.push(Span::raw("   "));
    col_line.push(meta_label("priority"));
    col_line.push(Span::raw(format!("{}", task.priority)));
    if let Some(w) = &task.assigned_to {
        col_line.push(Span::raw("   "));
        col_line.push(meta_label("workspace"));
        col_line.push(Span::styled(
            format!("@{w}"),
            Style::default().fg(palette().ansi_magenta),
        ));
    }
    lines.push(Line::from(col_line));

    // Tracker ownership, on a remote tracker only. An issue that isn't the
    // user's says so and names the explicit claim.
    if let Some(owner) = owner {
        let mut spans = vec![meta_label("owner")];
        if owner.is_mine() {
            spans.push(Span::raw("me"));
        } else {
            spans.push(Span::styled(owner.label(), Style::default().fg(palette().ansi_yellow)));
        }
        if let Some(note) = shelbi_app::view::owner_note(&task.id, owner) {
            spans.push(Span::styled(format!("   {note}"), Style::default().fg(palette().ansi_dark_gray)));
        }
        lines.push(Line::from(spans));
    }

    if let Some(branch) = &task.branch {
        lines.push(meta_row("branch", branch));
    }

    // The estimate, while the issue has one: `2h · 1h 12m elapsed (60%)`,
    // in the warning color once overdue.
    if let Some(est) = estimate {
        let progress = est.progress(chrono::Utc::now());
        let style = if progress.overdue() {
            Style::default().fg(palette().ansi_yellow)
        } else {
            Style::default()
        };
        lines.push(Line::from(vec![meta_label("estimate"), Span::styled(progress.label(), style)]));
    }

    // What its agent runs, while a slot holds the issue.
    if let Some(session) = session {
        lines.push(meta_row("session", &session.name()));
        lines.push(Line::from(vec![
            Span::raw(" ".repeat("session: ".len())),
            Span::styled(session.relaunch.label(), Style::default().fg(palette().ansi_dark_gray)),
        ]));
    }

    if let Some(pr) = shelbi_app::board::task_pr(task) {
        let mut spans = vec![
            meta_label(PR_LABEL),
            Span::styled(pr_number_text(&pr), Style::default().fg(palette().cyan)),
        ];
        spans.extend(pr_status_spans(&pr));
        lines.push(Line::from(spans));
    }

    if !task.depends_on.is_empty() {
        let blocked = task.is_blocked(columns);
        let label = if blocked { "blocked by" } else { "depends on" };
        let mut spans: Vec<Span<'static>> = vec![meta_label(label)];
        for (i, dep) in task.depends_on.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw(", "));
            }
            let dep_col = columns.get(dep);
            let label_text = match dep_col {
                Some(c) => format!("{dep} [{}]", c.as_str()),
                None => format!("{dep} [missing]"),
            };
            let color = match dep_col {
                Some(c) => column_color(c),
                None => palette().ansi_red,
            };
            spans.push(Span::styled(label_text, Style::default().fg(color)));
        }
        lines.push(Line::from(spans));
    } else {
        // Only mention readiness when a user might wonder — i.e. never for
        // tasks with no deps. Skipping this keeps the header compact.
    }

    let created = task.created_at.format("%Y-%m-%d %H:%M UTC").to_string();
    let updated = task.updated_at.format("%Y-%m-%d %H:%M UTC").to_string();
    lines.push(Line::from(vec![
        meta_label("created"),
        Span::raw(created),
        Span::raw("   "),
        meta_label("updated"),
        Span::raw(updated),
    ]));

    lines
}

/// The task sheet's label for the pull-request row.
const PR_LABEL: &str = "pr";

/// `#2137 ↗`, the arrow only when there is somewhere to go.
pub(crate) fn pr_number_text(pr: &IssuePr) -> String {
    if pr.url.is_some() {
        format!("{} ↗", pr.number_label())
    } else {
        pr.number_label()
    }
}

/// What's known of a pull request after its number: `  open  ● checks
/// passing`. The same words as the desktop ([`IssuePr::status_label`]), with
/// the CI result colored and its dot.
pub(crate) fn pr_status_spans(pr: &IssuePr) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    if let Some(state) = pr.state {
        let color = match state {
            PrState::Open => palette().ansi_green,
            PrState::Merged => palette().ansi_magenta,
            PrState::Closed => palette().ansi_red,
        };
        spans.push(Span::styled(format!("  {}", state.label()), Style::default().fg(color)));
    }
    if let Some(ci) = pr.ci {
        spans.push(Span::styled(format!("  ● {}", ci.label()), Style::default().fg(pr_ci_color(ci))));
    }
    spans
}

/// A PR's CI as a color: pending yellow, passing green, failing red.
pub(crate) fn pr_ci_color(ci: PrCi) -> Color {
    match ci {
        PrCi::Pending => palette().ansi_yellow,
        PrCi::Passing => palette().ansi_green,
        PrCi::Failing => palette().ansi_red,
    }
}

fn meta_label(label: &str) -> Span<'static> {
    Span::styled(format!("{label}: "), Style::default().fg(palette().ansi_dark_gray))
}

fn meta_row(label: &str, value: &str) -> Line<'static> {
    Line::from(vec![meta_label(label), Span::raw(value.to_string())])
}

/// Return a `Rect` centered in `area` whose width and height are the given
/// percentages of the outer rect. Used as the bounds for the modal popover.
fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::{default_workflow, DEFAULT_WORKFLOW_NAME};
    use shelbi_state::OwnershipGate;

    struct IsolatedKanbanEnv {
        home: std::path::PathBuf,
        socket: std::path::PathBuf,
        previous_home: Option<std::ffi::OsString>,
        previous_socket: Option<std::ffi::OsString>,
    }

    impl IsolatedKanbanEnv {
        fn new(label: &str) -> Self {
            let unique = format!(
                "{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            );
            let home = std::env::temp_dir().join(format!("shelbi-kanban-{label}-{unique}"));
            // Keep this short: Unix-domain socket paths are capped at roughly
            // 100 bytes on macOS.
            let socket = std::env::temp_dir().join(format!("shb-kb-{unique}.sock"));
            let previous_home = std::env::var_os("SHELBI_HOME");
            let previous_socket = std::env::var_os("SHELBI_HUB_SOCK");

            std::fs::create_dir_all(&home).unwrap();
            let _ = std::fs::remove_file(&socket);
            std::env::set_var("SHELBI_HOME", &home);
            // The socket does not exist while fixtures are written, so the
            // mutation guard correctly treats the daemon as not running.
            std::env::set_var("SHELBI_HUB_SOCK", &socket);

            Self {
                home,
                socket,
                previous_home,
                previous_socket,
            }
        }
    }

    impl Drop for IsolatedKanbanEnv {
        fn drop(&mut self) {
            match &self.previous_home {
                Some(value) => std::env::set_var("SHELBI_HOME", value),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            match &self.previous_socket {
                Some(value) => std::env::set_var("SHELBI_HUB_SOCK", value),
                None => std::env::remove_var("SHELBI_HUB_SOCK"),
            }
            let _ = std::fs::remove_file(&self.socket);
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    fn serve_mismatched_daemon_once(socket: &std::path::Path) -> shelbi_state::test_support::ProbeDaemon {
        let listener = shelbi_core::platform::ipc::UnixListener::bind(socket).unwrap();
        let hello = shelbi_state::DaemonHello::new("0.1.0");
        shelbi_state::test_support::ProbeDaemon::serve(listener, vec![Some(hello)])
    }

    fn hit(area: Rect, col_idx: usize, row_idx: usize) -> CardHit {
        CardHit {
            area,
            col_idx,
            row_idx,
        }
    }

    fn task_file(id: &str, column: Column, priority: u32, updated: &str) -> IssueFile {
        task_file_for(id, column, priority, updated, None)
    }

    fn task_file_for(
        id: &str,
        column: Column,
        priority: u32,
        updated: &str,
        assigned_to: Option<&str>,
    ) -> IssueFile {
        let updated_at = chrono::DateTime::parse_from_rfc3339(updated)
            .unwrap()
            .with_timezone(&chrono::Utc);
        IssueFile {
            task: shelbi_core::Issue {
                id: id.to_string(),
                title: id.to_string(),
                column,
                priority,
                assigned_to: assigned_to.map(|s| s.to_string()),
                workflow: None,
                branch: None,
                pr: None,
                depends_on: Vec::new(),
                prefers_machine: None,
                zen: None,
                launch: None,
                created_at: updated_at,
                updated_at,
                params: std::collections::BTreeMap::new(),
            },
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    const DONE_IDX: usize = 4;
    const BACKLOG_IDX: usize = 0;

    #[test]
    fn the_done_column_says_when_its_history_is_loading_or_failed() {
        let mut app = KanbanApp::new("demo");
        let text = |app: &KanbanApp| done_history_row(app).map(|(t, _)| t);
        assert_eq!(text(&app), Some("loading history…"), "nothing read yet");
        app.apply_closed_page(Err("history read failed: no token".into()));
        assert_eq!(text(&app), Some(DONE_HISTORY_FAILED), "a failed read isn't loading forever");
        app.apply_closed_page(Ok(closed(vec![done_card("d1")], None)));
        assert_eq!(text(&app), None, "a page landed: the cards show");
        app.apply_closed_page(Err("history read failed: timed out".into()));
        assert_eq!(text(&app), None, "a later failure keeps the last-known lanes");
    }

    fn old_history(issues: Vec<IssueFile>) -> ClosedPageRead {
        ClosedPageRead {
            stale: Some(shelbi_state::StaleHistory {
                fetched_at: chrono::Utc::now() - chrono::Duration::minutes(27),
                error: "no `gh`".into(),
                retrying: false,
            }),
            ..closed(issues, None)
        }
    }

    #[test]
    fn an_old_history_shows_its_cards_under_a_note() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = KanbanApp::new("demo");
        app.apply_board_data(warm_board(Vec::new()));
        app.keymaps = shelbi_state::keymap::load_keymaps(None).0;
        app.apply_closed_page(Ok(old_history(vec![done_card("shipped")])));
        let draw = |app: &mut KanbanApp, width| {
            let mut term = Terminal::new(TestBackend::new(width, 20)).unwrap();
            term.draw(|f| render_full(f, app, f.area())).unwrap();
            let buf = term.backend().buffer().clone();
            (0..buf.area.height)
                .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
                .collect::<Vec<_>>()
        };
        let wide = draw(&mut app, 300);
        let note = wide.iter().position(|l| l.contains("History from 27m ago · couldn't refresh · ")).expect("the note");
        assert!(wide[note].contains("couldn't refresh · r retry"), "{}", wide[note]);
        assert!(wide[note + 1].contains("shipped"), "the card is right under it");
        assert_eq!(app.card_hits[0].area.y as usize, note + 1, "and clicks land on it");
        assert_eq!(
            stale_history_lines(&app, 24),
            ["History from 27m ago", "couldn't refresh", "r retry"],
            "a narrow column gets it whole"
        );
        assert_eq!(stale_history_lines(&app, 28), ["History from 27m ago", "couldn't refresh · r retry"]);
        assert_eq!(done_history_row(&app), None, "not the row for no history");

        app.apply_closed_page(Ok(closed(vec![done_card("shipped")], None)));
        assert!(!draw(&mut app, 300).iter().any(|l| l.contains("History from")), "the refresh landed");
    }

    #[test]
    fn the_refresh_key_retries_a_history_that_failed() {
        let mut app = KanbanApp::new("demo");
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        app.history_retrier = Arc::new(move |project| tx.lock().unwrap().send(project.to_string()).unwrap());
        let retried = || rx.recv_timeout(std::time::Duration::from_secs(10)).expect("a retry");

        app.apply_closed_page(Err("history read failed: no token".into()));
        app.retry_history();
        assert_eq!(retried(), "demo");
        app.apply_closed_page(Ok(old_history(vec![done_card("d1")])));
        app.retry_history();
        assert_eq!(retried(), "demo");
        let note = stale_history_lines(&app, 300);
        assert_eq!(note, ["History from 27m ago · refreshing…"], "it says so at once");

        app.apply_closed_page(Ok(closed(vec![done_card("d1")], None)));
        app.retry_history();
        assert!(rx.try_recv().is_err(), "a history that's fine is left to its own refresh");
    }

    #[test]
    fn has_more_done_tracks_the_closed_page_cursor() {
        // The "load more" affordance in the done column is offered exactly when
        // the on-demand closed page reported a next cursor.
        let mut app = KanbanApp::new("demo");
        assert!(!app.has_more_done(), "no cursor ⇒ no load-more row");
        app.apply_closed_page(Ok(closed(Vec::new(), Some("PAGE2"))));
        assert!(app.has_more_done(), "a cursor ⇒ a load-more row");
    }

    fn warm_board(base_tasks: Vec<IssueFile>) -> BoardData {
        BoardData {
            project: None,
            state_snapshot: None,
            workflows: Ok(vec![default_workflow()]),
            project_statuses: Ok(default_project_statuses()),
            board: BoardOutcome::Warm {
                banner: None,
                base_tasks,
            },
            estimates: None,
            sessions: None,
            membership: None,
        }
    }

    fn closed(issues: Vec<IssueFile>, next: Option<&str>) -> ClosedPageRead {
        ClosedPageRead {
            issues,
            next_cursor: next.map(str::to_string),
            stale: None,
        }
    }

    fn ids_in(app: &KanbanApp, col: usize) -> Vec<String> {
        app.column_tasks(col)
            .iter()
            .map(|tf| tf.task.id.clone())
            .collect()
    }

    /// On a GitHub board the search's matches replace the loaded cards, a
    /// match beyond the loaded done page included; "load more" pages them;
    /// clearing puts the board back with its history cursor and selection.
    #[test]
    fn a_github_search_shows_matches_beyond_the_loaded_board() {
        use shelbi_app::board_search::{SearchPage, SearchResponse, DEBOUNCE};
        let mut app = KanbanApp::new("demo");
        let mut data = warm_board(vec![
            task_file("a", Column::from_status_id("todo"), 0, "2026-06-20T10:00:00Z"),
            task_file("b", Column::from_status_id("todo"), 1, "2026-06-20T10:00:00Z"),
        ]);
        data.project = Some(shelbi_app::board::BoardProject {
            default_workflow_name: DEFAULT_WORKFLOW_NAME.into(),
            display_name: None,
            workspaces: Vec::new(),
            ownership: OwnershipGate::Unrestricted,
            start_rules: Default::default(),
            remote_search: true,
            tracker: Default::default(),
            connection: None,
            new_issue: None,
        });
        app.apply_board_data(data);
        app.apply_closed_page(Ok(closed(
            vec![task_file("d1", Column::done(), 0, "2026-06-20T10:00:00Z")],
            Some("PAGE2"),
        )));
        let todo = app.all_columns.iter().position(|c| c.status_id == "todo").unwrap();
        let done = app.all_columns.iter().position(|c| c.status_id == "done").unwrap();
        app.selected_column = todo;
        app.selected_row = 1;

        app.set_search("zz");
        assert!(app.search.status().unwrap().searching);
        let t0 = Instant::now();
        let req = app.search.poll(t0 + DEBOUNCE).expect("due after the pause");
        app.search.apply(
            SearchResponse {
                request: req,
                result: Ok(SearchPage {
                    issues: vec![
                        task_file("b", Column::from_status_id("todo"), 1, "2026-06-20T10:00:00Z"),
                        task_file("old", Column::done(), 0, "2026-01-01T10:00:00Z"),
                    ],
                    total: 40,
                }),
            },
            t0 + DEBOUNCE,
        );
        app.rebuild_tasks();
        assert_eq!(ids_in(&app, todo), ["b"]);
        assert_eq!(ids_in(&app, done), ["old"], "a match beyond the loaded page");
        assert!(app.has_more_done(), "load more pages the results");

        app.clear_search();
        assert_eq!(ids_in(&app, todo), ["a", "b"]);
        assert_eq!(ids_in(&app, done), ["d1"]);
        assert_eq!(app.input.closed.next_cursor(), Some("PAGE2"));
        assert_eq!(app.selected_task().map(|tf| tf.task.id.as_str()), Some("b"));
    }

    /// Give `app` a fetcher answering from `pages` (cursor → page), recording
    /// the cursors it was asked for.
    fn fetch_from(
        app: &mut KanbanApp,
        pages: Vec<(&'static str, Vec<IssueFile>, Option<&'static str>)>,
    ) -> Arc<std::sync::Mutex<Vec<String>>> {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = asked.clone();
        app.more_fetcher = Arc::new(move |_project, cursor| {
            log.lock().unwrap().push(cursor.to_string());
            pages
                .iter()
                .find(|(at, _, _)| *at == cursor)
                .map(|(_, issues, next)| closed(issues.clone(), *next))
                .ok_or_else(|| format!("load more failed: no page at {cursor}"))
        });
        asked
    }

    /// Run the event loop's poll until the running fetch's answer lands.
    fn settle_load_more(app: &mut KanbanApp) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !app.poll_load_more() {
            assert!(Instant::now() < deadline, "the fetch never answered");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn done_card(id: &str) -> IssueFile {
        task_file(id, Column::done(), 0, "2026-06-20T10:00:00Z")
    }

    /// Issue the `m` key through the real key handler.
    fn press_m(app: &mut KanbanApp) {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        crate::handlers::kanban::handle_kanban_key(
            app,
            KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE),
            &Keymaps::default(),
        );
    }

    #[test]
    fn repeated_m_presses_page_through_the_history_with_refreshes_running() {
        let mut app = KanbanApp::new("demo");
        let first_page = || Ok(closed(vec![done_card("d1")], Some("PAGE2")));
        app.apply_closed_page(first_page());
        let asked = fetch_from(
            &mut app,
            vec![
                ("PAGE2", vec![done_card("d2")], Some("PAGE3")),
                ("PAGE3", vec![done_card("d3")], Some("PAGE4")),
                ("PAGE4", vec![done_card("d4")], None),
            ],
        );

        for _ in 0..3 {
            press_m(&mut app);
            // The refresher keeps landing page 1, while the fetch runs and after.
            app.apply_closed_page(first_page());
            settle_load_more(&mut app);
            app.apply_closed_page(first_page());
            app.apply_board_data(warm_board(Vec::new()));
        }

        assert_eq!(*asked.lock().unwrap(), ["PAGE2", "PAGE3", "PAGE4"]);
        let mut ids = ids_in(&app, DONE_IDX);
        ids.sort();
        assert_eq!(ids, ["d1", "d2", "d3", "d4"]);
        assert!(!app.has_more_done(), "the end of the history stays the end");
    }

    #[test]
    fn load_more_runs_off_the_ui_thread() {
        let mut app = KanbanApp::new("demo");
        app.apply_closed_page(Ok(closed(vec![done_card("d1")], Some("PAGE2"))));
        // The fetch can't answer until this thread lets it: run inline, the
        // press would wait out the timeout and answer with a failure.
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        app.more_fetcher = Arc::new(move |_project, _cursor| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            gate.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .map_err(|e| format!("load more failed: {e}"))?;
            Ok(closed(vec![done_card("d2")], None))
        });

        press_m(&mut app);
        assert!(app.loading_more_done(), "the row says it's fetching");
        assert_eq!(app.status_line, LOADING_MORE_STATUS);
        assert!(!app.poll_load_more(), "no answer yet, and the poll doesn't wait");
        press_m(&mut app);

        release.send(()).unwrap();
        settle_load_more(&mut app);
        assert!(!app.loading_more_done());
        assert_eq!(app.status_line, "", "the fetch's status clears when it lands");
        assert_eq!(ids_in(&app, DONE_IDX).len(), 2);
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a second press while fetching doesn't start another",
        );
    }

    #[test]
    fn a_new_first_page_resets_the_loaded_pages() {
        let mut app = KanbanApp::new("demo");
        app.apply_closed_page(Ok(closed(vec![done_card("d1")], Some("PAGE2"))));
        fetch_from(&mut app, vec![("PAGE2", vec![done_card("d2")], Some("PAGE3"))]);
        press_m(&mut app);
        settle_load_more(&mut app);
        assert_eq!(ids_in(&app, DONE_IDX).len(), 2);

        app.apply_closed_page(Ok(closed(vec![done_card("new")], Some("NEW2"))));

        assert_eq!(ids_in(&app, DONE_IDX), ["new"]);
        assert_eq!(app.input.closed.next_cursor(), Some("NEW2"));
    }

    #[test]
    fn a_failed_page_reports_and_the_next_press_tries_it_again() {
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _env = IsolatedKanbanEnv::new("load-more-failure");
        let mut app = KanbanApp::new("demo");
        app.apply_closed_page(Ok(closed(vec![done_card("d1")], Some("PAGE2"))));
        let asked = fetch_from(&mut app, Vec::new());

        press_m(&mut app);
        settle_load_more(&mut app);
        assert_eq!(app.status_line, "load more failed: no page at PAGE2");
        assert!(app.has_more_done());

        press_m(&mut app);
        settle_load_more(&mut app);
        assert_eq!(*asked.lock().unwrap(), ["PAGE2", "PAGE2"]);
    }

    #[test]
    fn closed_page_fills_the_done_column_on_its_own() {
        // The terminal history now lands on its own refresher: applying a closed
        // page with no prior board read still populates the done column.
        let mut app = KanbanApp::new("demo");
        app.apply_closed_page(Ok(closed(
            vec![task_file("d1", Column::done(), 0, "2026-06-20T10:00:00Z")],
            Some("CUR"),
        )));
        assert_eq!(ids_in(&app, DONE_IDX), vec!["d1"]);
        assert!(app.has_more_done(), "the page's cursor is recorded");
    }

    #[test]
    fn an_open_board_refresh_does_not_wipe_the_done_column() {
        // The regression this split guards: the core snapshot no longer reads the
        // closed page, so a periodic open-board refresh must keep the separately
        // applied terminal history rather than blanking it.
        let mut app = KanbanApp::new("demo");
        app.apply_closed_page(Ok(closed(
            vec![task_file("d1", Column::done(), 0, "2026-06-20T10:00:00Z")],
            None,
        )));
        // A later open-board read (no closed data in it).
        app.apply_board_data(warm_board(vec![task_file(
            "b1",
            Column::backlog(),
            0,
            "2026-06-21T10:00:00Z",
        )]));
        assert_eq!(ids_in(&app, BACKLOG_IDX), vec!["b1"], "open board applied");
        assert_eq!(ids_in(&app, DONE_IDX), vec!["d1"], "done column retained");
    }

    #[test]
    fn a_closed_page_refresh_does_not_wipe_the_open_board() {
        // The mirror of the above: a closed-page fill that lands after the open
        // board must keep the open columns.
        let mut app = KanbanApp::new("demo");
        app.apply_board_data(warm_board(vec![task_file(
            "b1",
            Column::backlog(),
            0,
            "2026-06-21T10:00:00Z",
        )]));
        app.apply_closed_page(Ok(closed(
            vec![task_file("d1", Column::done(), 0, "2026-06-20T10:00:00Z")],
            None,
        )));
        assert_eq!(ids_in(&app, BACKLOG_IDX), vec!["b1"], "open board retained");
        assert_eq!(ids_in(&app, DONE_IDX), vec!["d1"], "done column applied");
    }

    #[test]
    fn a_failed_closed_read_keeps_the_last_known_done_column() {
        // `None` is a transient closed-read failure (store build / fetch). It must
        // keep the last-known terminal lanes rather than blank the done column.
        let mut app = KanbanApp::new("demo");
        app.apply_closed_page(Ok(closed(
            vec![task_file("d1", Column::done(), 0, "2026-06-20T10:00:00Z")],
            None,
        )));
        app.apply_closed_page(Err("history read failed".into()));
        assert_eq!(ids_in(&app, DONE_IDX), vec!["d1"], "done column retained");
    }

    #[test]
    fn open_assigned_workspace_without_a_workspace_reports_and_does_not_switch() {
        // A card with no `assigned_to` has nothing to jump to: the method
        // must return false (so the popover caller won't close the modal) and
        // surface a clear status-line message rather than silently no-op or
        // shell out to `shelbi open`. This is the only branch safe to unit
        // test — the success path spawns the real `shelbi` binary.
        let mut app = KanbanApp::new("demo");
        app.status_line.clear();
        let switched = app.open_assigned_workspace(None);
        assert!(!switched, "no workspace ⇒ no switch");
        assert_eq!(app.status_line, "no workspace assigned to this card");
    }

    #[test]
    fn selected_task_without_a_workspace_feeds_open_assigned_workspace_none() {
        // End-to-end of the board wiring minus the shell-out: a selected card
        // with no assignment yields `None`, which the no-workspace branch
        // handles. Guards the `selected_task().and_then(assigned_to)` plumbing
        // the handler uses.
        let mut app = KanbanApp::new("demo");
        app.tasks = vec![task_file("a", Column::backlog(), 0, "2026-06-20T10:00:00Z")];
        app.selected_column = BACKLOG_IDX;
        app.selected_row = 0;
        let ws = app.selected_task().and_then(|tf| tf.task.assigned_to.clone());
        assert_eq!(ws, None);
        assert!(!app.open_assigned_workspace(ws));
        assert_eq!(app.status_line, "no workspace assigned to this card");
    }

    #[test]
    fn selected_task_with_a_workspace_exposes_its_name() {
        // The board handler pulls `assigned_to` off the selected card before
        // calling `open_assigned_workspace`; confirm that read resolves to the
        // bare workspace name (the `@` is display-only). We stop short of the
        // switch itself, which spawns `shelbi open`.
        let mut app = KanbanApp::new("demo");
        app.tasks = vec![task_file_for(
            "a",
            Column::backlog(),
            0,
            "2026-06-20T10:00:00Z",
            Some("bravo"),
        )];
        app.selected_column = BACKLOG_IDX;
        app.selected_row = 0;
        let ws = app.selected_task().and_then(|tf| tf.task.assigned_to.clone());
        assert_eq!(ws.as_deref(), Some("bravo"));
    }

    #[test]
    fn load_more_done_is_a_noop_without_a_cursor() {
        // With no next page there is nothing to fetch, so `load_more_done` must
        // not touch the board or (in this backendless test) try a live read.
        let mut app = KanbanApp::new("demo");
        app.tasks = vec![task_file("d", Column::done(), 0, "2026-06-20T10:00:00Z")];
        app.load_more_done();
        assert_eq!(app.tasks.len(), 1, "no cursor ⇒ board unchanged");
        assert!(app.input.closed.more().is_empty());
        assert!(!app.loading_more_done(), "and nothing starts fetching");
    }

    #[test]
    fn done_column_orders_newest_completed_first() {
        let mut app = KanbanApp::new("demo");
        // Insert in priority order; updated_at is intentionally out of order.
        app.tasks = vec![
            task_file("old", Column::done(), 0, "2026-06-20T10:00:00Z"),
            task_file("newest", Column::done(), 1, "2026-06-22T10:00:00Z"),
            task_file("middle", Column::done(), 2, "2026-06-21T10:00:00Z"),
        ];
        let ids: Vec<&str> = app
            .column_tasks(DONE_IDX)
            .iter()
            .map(|tf| tf.task.id.as_str())
            .collect();
        assert_eq!(ids, vec!["newest", "middle", "old"]);
    }

    #[test]
    fn non_done_columns_keep_priority_order() {
        let mut app = KanbanApp::new("demo");
        app.tasks = vec![
            task_file("a", Column::backlog(), 0, "2026-06-20T10:00:00Z"),
            task_file("b", Column::backlog(), 1, "2026-06-22T10:00:00Z"),
            task_file("c", Column::backlog(), 2, "2026-06-21T10:00:00Z"),
        ];
        let ids: Vec<&str> = app
            .column_tasks(BACKLOG_IDX)
            .iter()
            .map(|tf| tf.task.id.as_str())
            .collect();
        assert_eq!(ids, vec!["a", "b", "c"]);
    }

    #[test]
    fn done_sort_is_stable_for_equal_timestamps() {
        let mut app = KanbanApp::new("demo");
        // Equal updated_at → stable sort preserves the priority order, so a
        // re-poll of the same state never reshuffles (no flicker).
        app.tasks = vec![
            task_file("first", Column::done(), 0, "2026-06-20T10:00:00Z"),
            task_file("second", Column::done(), 1, "2026-06-20T10:00:00Z"),
            task_file("third", Column::done(), 2, "2026-06-20T10:00:00Z"),
        ];
        let ids: Vec<&str> = app
            .column_tasks(DONE_IDX)
            .iter()
            .map(|tf| tf.task.id.as_str())
            .collect();
        assert_eq!(ids, vec!["first", "second", "third"]);
    }

    #[test]
    fn card_at_returns_first_matching_hit() {
        let mut app = KanbanApp::new("demo");
        app.card_hits = vec![
            hit(
                Rect {
                    x: 0,
                    y: 2,
                    width: 20,
                    height: 3,
                },
                0,
                0,
            ),
            hit(
                Rect {
                    x: 0,
                    y: 5,
                    width: 20,
                    height: 3,
                },
                0,
                1,
            ),
            hit(
                Rect {
                    x: 20,
                    y: 2,
                    width: 20,
                    height: 3,
                },
                1,
                0,
            ),
        ];
        assert_eq!(app.card_at(5, 2), Some((0, 0)));
        assert_eq!(app.card_at(5, 4), Some((0, 0))); // last row of card
        assert_eq!(app.card_at(5, 5), Some((0, 1))); // first row of next card
        assert_eq!(app.card_at(25, 3), Some((1, 0))); // adjacent column
    }

    #[test]
    fn card_at_misses_outside_any_rect() {
        let mut app = KanbanApp::new("demo");
        app.card_hits = vec![hit(
            Rect {
                x: 0,
                y: 2,
                width: 20,
                height: 3,
            },
            0,
            0,
        )];
        // Above the card.
        assert_eq!(app.card_at(5, 1), None);
        // Below the card.
        assert_eq!(app.card_at(5, 5), None);
        // Right of the card.
        assert_eq!(app.card_at(20, 3), None);
        // Empty hit list.
        app.card_hits.clear();
        assert_eq!(app.card_at(5, 3), None);
    }

    fn estimate_from(task_id: &str, mins: u64, ago_mins: i64) -> shelbi_state::awareness::Estimate {
        let started_at = chrono::Utc::now() - chrono::Duration::minutes(ago_mins);
        shelbi_state::awareness::Estimate {
            task_id: task_id.into(),
            estimate: std::time::Duration::from_secs(mins * 60),
            started_at,
            next_alert_at: started_at + chrono::Duration::minutes(mins as i64),
            workspace: None,
        }
    }

    #[test]
    fn the_estimate_bar_fills_by_elapsed_share_over_a_dim_track() {
        let on_time = shelbi_app::estimate::EstimateProgress {
            estimate: std::time::Duration::from_secs(7200),
            elapsed: std::time::Duration::from_secs(72 * 60),
        };
        let line = estimate_bar_line(&on_time, 10);
        assert_eq!(line_text(&line), "▬▬▬▬▬▬────");
        assert_eq!(line.spans[0].style.fg, Some(palette().ansi_cyan));
        assert_eq!(line.spans[1].style.fg, Some(palette().ansi_dark_gray));

        let overdue = shelbi_app::estimate::EstimateProgress {
            estimate: std::time::Duration::from_secs(7200),
            elapsed: std::time::Duration::from_secs(150 * 60),
        };
        let line = estimate_bar_line(&overdue, 10);
        assert_eq!(line_text(&line), "▬".repeat(10));
        assert_eq!(line.spans[0].style.fg, Some(palette().ansi_yellow));
    }

    #[test]
    fn a_card_with_an_estimate_ends_on_its_bar_and_one_without_keeps_its_shape() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = KanbanApp::new("demo");
        let mut a = task_file("t-1", Column::from_status_id("in-progress"), 0, "2026-06-20T10:00:00Z");
        a.task.title = "Timed".into();
        let mut b = task_file("t-2", Column::from_status_id("in-progress"), 1, "2026-06-20T10:00:00Z");
        b.task.title = "Untimed".into();
        let mut data = warm_board(vec![a, b]);
        data.estimates = Some(vec![estimate_from("t-1", 120, 72)]);
        app.apply_board_data(data);

        let mut term = Terminal::new(TestBackend::new(160, 20)).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();
        let buf = term.backend().buffer().clone();
        let joined: String = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("▬▬▬"), "no bar in:\n{joined}");
        let hits: Vec<(usize, u16)> = app.card_hits.iter().map(|h| (h.row_idx, h.area.height)).collect();
        // Title + meta + bar; title + meta.
        assert_eq!(hits, [(0, 3), (1, 2)], "card footprints in:\n{joined}");
        // The bar is the timed card's last row.
        let bar_row = app.card_hits[0].area.y + 2;
        let row: String = (0..buf.area.width).map(|x| buf[(x, bar_row)].symbol().to_string()).collect();
        assert!(row.contains("▬") && row.contains("─"), "bar row: {row}");
    }

    #[test]
    fn the_task_sheet_shows_the_estimate_while_the_issue_has_one() {
        let tf = task_file("a", Column::from_status_id("in-progress"), 0, "2026-06-20T10:00:00Z");
        let est = shelbi_app::estimate::IssueEstimate::from(&estimate_from("a", 120, 72));
        let header = popover_header(&tf, None, Some(&est), None, None, &HashMap::new());
        let row = header.iter().map(line_text).find(|l| l.starts_with("estimate: ")).expect("estimate row");
        assert!(row.starts_with("estimate: 2h · 1h 1"), "{row}");
        assert!(row.ends_with("%)"), "{row}");

        let late = shelbi_app::estimate::IssueEstimate::from(&estimate_from("a", 120, 150));
        let header = popover_header(&tf, None, Some(&late), None, None, &HashMap::new());
        let line = header.iter().find(|l| line_text(l).starts_with("estimate: ")).unwrap();
        assert!(line_text(line).ends_with("elapsed (overdue)"), "{}", line_text(line));
        assert_eq!(line.spans[1].style.fg, Some(palette().ansi_yellow));

        let header = popover_header(&tf, None, None, None, None, &HashMap::new());
        assert!(!header.iter().any(|l| line_text(l).starts_with("estimate: ")));
    }

    #[test]
    fn the_task_sheet_shows_the_session_its_agent_runs() {
        use shelbi_app::agent_session::Relaunch;
        let mut app = KanbanApp::new("demo");
        let mut data = warm_board(vec![
            task_file("a", Column::from_status_id("in-progress"), 0, "2026-06-20T10:00:00Z"),
            task_file("b", Column::from_status_id("in-progress"), 1, "2026-06-20T10:00:00Z"),
        ]);
        data.sessions = Some(vec![AgentSessionInfo {
            task_id: "a".into(),
            workspace: "alpha".into(),
            runner: shelbi_core::RunnerKind::Claude,
            id: Some("7d2c6c1e-0f1a-4b2c-8d3e-4f5a6b7c8d9e".into()),
            relaunch: Relaunch::Resumes,
        }]);
        app.apply_board_data(data);

        // Whole on an 80-column terminal.
        let mut shown = |id: &str| {
            app.popover = Some(TaskPopover { task_id: id.into(), scroll: 0, pr_row: None });
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 40)).unwrap();
            terminal.draw(|f| render_popover(f, &mut app, f.area())).unwrap();
            let buf = terminal.backend().buffer().clone();
            (0..buf.area.height)
                .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let a = shown("a");
        assert!(a.contains("session: Claude Code 7d2c6c1e-0f1a-4b2c-8d3e-4f5a6b7c8d9e"), "{a}");
        assert!(a.contains("resumes on relaunch"), "{a}");
        let b = shown("b");
        assert!(!b.contains("session: "), "{b}");
    }

    #[test]
    fn the_task_sheet_says_why_the_card_is_on_the_board_and_w_shows_the_rules() {
        use shelbi_core::matching::{HeldBy, IssueWhy, WhyOutcome};
        let tf = task_file("a", Column::from_status_id("in-progress"), 0, "2026-06-20T10:00:00Z");
        let rules = vec![shelbi_core::matching::BoardRule::include(
            "My work",
            shelbi_core::matching::Condition::field(shelbi_core::matching::FieldCondition::any_of(
                shelbi_core::matching::Field::Assignee,
                [shelbi_core::matching::Value::Me],
            )),
        )];
        let res = shelbi_core::matching::Resolution { me: Some("ada".into()), ..Default::default() };
        let facts = shelbi_core::matching::IssueFacts {
            assignees: vec![shelbi_core::matching::FactRef::new("bob", "bob")],
            ..Default::default()
        };
        let trace = shelbi_core::matching::explain(&rules, &facts, &res);
        let why = IssueWhy::evaluated("a", trace, Some(HeldBy::Workspace("alpha".into())));
        assert!(matches!(why.outcome, WhyOutcome::Held { .. }));
        let reason = shelbi_app::view::BoardReason::from_why(&why);

        let closed = popover_header(&tf, None, None, None, Some(PopoverReason { reason: &reason, open: false }), &HashMap::new());
        let texts: Vec<String> = closed.iter().map(line_text).collect();
        assert_eq!(texts[1], "board: Held: no longer matches, kept while alpha is working on it");
        assert_eq!(closed[1].spans[1].style.fg, Some(palette().ansi_yellow), "held reads as a warning");
        assert!(!texts.iter().any(|t| t.contains("assignee is me")));

        let open = popover_header(&tf, None, None, None, Some(PopoverReason { reason: &reason, open: true }), &HashMap::new());
        let texts: Vec<String> = open.iter().map(line_text).collect();
        assert!(
            texts.iter().any(|t| t.contains("✗ My work") && t.contains("assignee is me") && t.ends_with("✗ (bob)")),
            "{texts:#?}"
        );
    }

    fn sheet_text(tf: &IssueFile) -> (String, Option<Rect>) {
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
        let mut row = None;
        let mut scroll = 0;
        let keymaps = Keymaps::default();
        terminal
            .draw(|f| {
                row = render_task_popover_into(
                    f,
                    f.area(),
                    Some(tf),
                    None,
                    None,
                    None,
                    None,
                    &HashMap::new(),
                    &mut scroll,
                    &keymaps,
                    DisplayStyle::Mac,
                    None,
                );
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let text = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        (text, row)
    }

    #[test]
    fn the_task_sheet_leaves_out_a_heading_that_repeats_the_title() {
        let mut tf = task_file("a", Column::todo(), 0, "2026-06-20T10:00:00Z");
        tf.task.title = "Mac polish: 'tap' wording".into();
        tf.body = "# Mac polish: \u{201C}tap\u{201D} wording\n\nTwo small Mac issues.\n".into();
        let (text, _) = sheet_text(&tf);
        assert_eq!(text.matches("tap").count(), 1, "the title shows once: {text}");
        assert!(text.contains("Two small Mac issues."), "{text}");

        // A heading that isn't the title still shows.
        tf.body = "# Overview\n\nTwo small Mac issues.\n".into();
        let (text, _) = sheet_text(&tf);
        assert!(text.contains("Overview"), "{text}");
    }

    #[test]
    fn the_task_sheet_shows_the_pr_with_its_state_and_ci() {
        let mut tf = task_file("a", Column::review(), 0, "2026-06-20T10:00:00Z");
        tf.task.pr = Some(IssuePr {
            state: Some(PrState::Open),
            ci: Some(PrCi::Passing),
            ..IssuePr::new(2137, Some("https://github.com/o/r/pull/2137".into()))
        });
        let (text, row) = sheet_text(&tf);
        assert!(text.contains("pr: #2137 ↗  open  ● checks passing"), "{text}");
        assert!(text.contains("open PR"), "the footer offers it: {text}");
        // The click map lands on the row the text is on.
        let row = row.expect("a PR with a link has a row");
        let line = text.lines().nth(row.y as usize).unwrap();
        assert!(line.contains("#2137"), "{line}");
    }

    #[test]
    fn the_task_sheet_shows_a_merged_pr_and_one_with_nothing_known() {
        let mut tf = task_file("a", Column::done(), 0, "2026-06-20T10:00:00Z");
        tf.task.pr = Some(IssuePr {
            state: Some(PrState::Merged),
            ..IssuePr::new(7, Some("https://h/pull/7".into()))
        });
        assert!(sheet_text(&tf).0.contains("pr: #7 ↗  merged"));

        // A bare number shows, with no arrow, no row to click and no hint.
        tf.task.pr = Some(IssuePr::new(7, None));
        let (text, row) = sheet_text(&tf);
        assert!(text.contains("pr: #7"), "{text}");
        assert!(!text.contains("↗") && !text.contains("open PR"), "{text}");
        assert_eq!(row, None);

        tf.task.pr = None;
        let (text, row) = sheet_text(&tf);
        assert!(!text.contains("pr: "), "{text}");
        assert_eq!(row, None);
    }

    #[test]
    fn open_popover_at_moves_selection_and_opens() {
        let mut app = KanbanApp::new("demo");
        // No tasks → open_popover is a no-op even when called via the click
        // path, so the popover stays closed. Selection still moves.
        app.open_popover_at(2, 4);
        assert_eq!(app.selected_column, 2);
        assert_eq!(app.selected_row, 4);
        assert!(!app.popover_is_open());
    }

    /// Register a `github`-backed project under the isolated home so the board
    /// read resolves a remote backend the daemon owns (read from the index).
    fn register_github_project(home: &std::path::Path, name: &str) {
        let projects = home.join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(
            projects.join(format!("{name}.yaml")),
            format!(
                "name: {name}\nrepo: /tmp/{name}\ndefault_branch: main\n\
orchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n    flags: []\n\
machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/{name}\nworkspaces: []\n\
issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn refresh_renders_open_columns_from_the_daemon_index_not_the_backend() {
        // The Issues board's open columns come from the daemon-owned
        // `board-index.json` (§5), never a per-pane `gh` sweep. A `github`
        // project with a seeded index and no `gh` reachable still renders — the
        // sentinel id exists on no backend, so its presence proves the file was
        // the source. (The done column stays on its own lazy path.)
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let env = IsolatedKanbanEnv::new("index-open");
        register_github_project(&env.home, "demo");
        let mut idx = shelbi_state::BoardIndex::fresh(vec![task_file(
            "sentinel-open",
            Column::in_progress(),
            0,
            "2026-07-13T12:00:00Z",
        )]);
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        shelbi_state::write_board_index("demo", &idx).unwrap();
        // The done/canceled lanes stay on their own lazy store path; keep it
        // offline with an empty `gh` so the test never touches the network.
        shelbi_state::set_test_gh_runner(|_| Ok(String::new()));

        let mut app = KanbanApp::new("demo");
        app.refresh();
        assert!(
            !app.input.loading,
            "a published index is real data, not a loading state"
        );
        assert!(
            app.tasks.iter().any(|tf| tf.task.id == "sentinel-open"),
            "the open card came from the index; tasks={:?}",
            app.tasks.iter().map(|tf| &tf.task.id).collect::<Vec<_>>()
        );

        shelbi_state::clear_test_gh_runner();
    }

    /// A one-shot kanban error lands in the project's persistent error log with
    /// the `kanban` source (and still shows on the status line), so the sidebar's
    /// unread-errors button — which reconciles from disk — lights no matter which
    /// view raised it.
    #[test]
    fn kanban_error_is_written_to_the_persistent_error_log() {
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _env = IsolatedKanbanEnv::new("kanban-error-log");

        let mut app = KanbanApp::new("demo");
        app.fail_status("move failed: boom".to_string());

        // Status-line feedback is unchanged...
        assert_eq!(app.status_line, "move failed: boom");
        // ...and the error is now durable in the log, tagged `kanban`.
        let entries = shelbi_state::read_errors("demo").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].message, "move failed: boom");
        assert_eq!(entries[0].source.as_deref(), Some("kanban"));
    }

    /// A GitHub refresh that keeps failing every tick must not write one log
    /// entry per tick (which would push useful history out of the 500-entry cap):
    /// the first failure logs, identical repeats coalesce, and a single
    /// "recovered" line lands when the board comes back.
    #[test]
    fn repeated_refresh_failures_coalesce_and_recovery_logs_once() {
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _env = IsolatedKanbanEnv::new("kanban-refresh-coalesce");

        let mut app = KanbanApp::new("demo");
        // The board refresh fails on three consecutive ticks with the same text.
        for _ in 0..3 {
            app.fail_refresh("refresh failed: GitHub API unreachable".to_string());
        }
        // Every tick still updates the status line verbatim.
        assert_eq!(app.status_line, "refresh failed: GitHub API unreachable");
        // But only the first failure was logged (the others coalesced, well
        // within the quiet interval).
        let entries = shelbi_state::read_errors("demo").unwrap();
        assert_eq!(
            entries.len(),
            1,
            "a standing outage logs one entry, not one per tick; got {entries:?}"
        );
        assert_eq!(entries[0].source.as_deref(), Some("github"));

        // When the refresh succeeds again, exactly one "recovered" line lands.
        app.clear_refresh_error();
        let entries = shelbi_state::read_errors("demo").unwrap();
        assert_eq!(entries.len(), 2, "recovery adds one line; got {entries:?}");
        assert!(
            entries[1].message.contains("recovered"),
            "got: {}",
            entries[1].message
        );
        // A second clear on a now-healthy stream logs nothing.
        app.clear_refresh_error();
        assert_eq!(shelbi_state::read_errors("demo").unwrap().len(), 2);
    }

    #[test]
    fn move_card_is_blocked_by_mismatched_daemon_without_mutating_task() {
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let env = IsolatedKanbanEnv::new("mismatch-move");
        crate::test_support::provision_hub_repo_for_project(&env.home, "demo");

        let task = task_file("fix-login", Column::todo(), 0, "2026-07-13T12:00:00Z");
        shelbi_state::save_task("demo", &task.task, &task.body).unwrap();

        let mut app = KanbanApp::new("demo");
        app.refresh();
        app.selected_column = 1;
        app.selected_row = 0;

        let server = serve_mismatched_daemon_once(&env.socket);
        app.move_card_right();
        // The move is optimistic: the card jumps on screen immediately, before
        // the background daemon check runs.
        assert_eq!(
            app.tasks.iter().find(|tf| tf.task.id == "fix-login").unwrap().task.column,
            Column::in_progress(),
            "card moves on screen before any persistence"
        );
        // Drain the background write — the daemon mismatch fails it, which snaps
        // the card back and surfaces the error.
        app.block_on_pending_moves();
        server.finish();

        assert_eq!(
            app.tasks.iter().find(|tf| tf.task.id == "fix-login").unwrap().task.column,
            Column::todo(),
            "a stale daemon rolls the card back to its original column"
        );
        let persisted = shelbi_state::load_task("demo", "fix-login").unwrap();
        assert_eq!(persisted.task.column, Column::todo());
        assert_eq!(persisted.task.priority, 0);
        assert_eq!(persisted.task.branch, None);
        assert!(
            app.status_line.contains("shelbi daemon restart"),
            "status: {}",
            app.status_line
        );
        assert!(
            app.status_line.contains("0.1.0"),
            "status: {}",
            app.status_line
        );
        assert!(!shelbi_state::events_log_path().unwrap().exists());
        // A background persistence failure is routed through the shared error
        // helper, so besides the transient status line it lands in the
        // project's persistent error log tagged `kanban` (and lights the
        // sidebar's unread-errors button, which reconciles from disk).
        let errors = shelbi_state::read_errors("demo").unwrap();
        assert_eq!(errors.len(), 1, "one rollback error is logged; got {errors:?}");
        assert_eq!(errors[0].source.as_deref(), Some("kanban"));
        assert!(
            errors[0].message.starts_with("move blocked:")
                && errors[0].message.contains("shelbi daemon restart"),
            "error: {}",
            errors[0].message
        );
    }

    /// Records reorders instead of persisting them; moves are not expected.
    #[derive(Default)]
    struct RecordingPrioPersister(std::sync::Mutex<Vec<(String, u32)>>);

    impl MovePersister for RecordingPrioPersister {
        fn persist(&self, _project: &str, _id: &str, _target: &Column) -> PersistResult {
            Err("unexpected move".into())
        }

        fn persist_priority(&self, _project: &str, id: &str, slot: u32) -> Result<(), String> {
            self.0.lock().unwrap().push((id.to_string(), slot));
            Ok(())
        }
    }

    #[test]
    fn reorder_goes_through_the_persister_with_the_whole_column_slot() {
        // With a workspace filter hiding `b`, `a`'s visible neighbour `d` sits at
        // slot 2 of the stored column, not row 1: Shift+j must land `a` past
        // `d`, which the visible row index alone would not.
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let env = IsolatedKanbanEnv::new("prio-slot");
        crate::test_support::provision_hub_repo_for_project(&env.home, "demo");
        for (id, prio, ws) in [("a", 0, "alpha"), ("b", 1, "bravo"), ("d", 2, "alpha")] {
            let tf = task_file_for(id, Column::todo(), prio, "2026-06-20T10:00:00Z", Some(ws));
            shelbi_state::save_task("demo", &tf.task, &tf.body).unwrap();
        }
        let recorder = Arc::new(RecordingPrioPersister::default());
        let mut app = KanbanApp::new("demo");
        app.move_persister = Some(recorder.clone());
        app.refresh();
        app.input.workspace_filter = Some(WorkspaceFilter::Workspace("alpha".into()));
        app.selected_column = 1;
        app.selected_row = 0;

        app.reorder_down();
        assert_eq!(*recorder.0.lock().unwrap(), [("a".to_string(), 2)]);
    }

    #[test]
    fn reorder_is_blocked_by_mismatched_daemon_without_mutating_priorities() {
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let env = IsolatedKanbanEnv::new("mismatch-reorder");
        crate::test_support::provision_hub_repo_for_project(&env.home, "demo");

        let first = task_file("first", Column::todo(), 0, "2026-07-13T12:00:00Z");
        let second = task_file("second", Column::todo(), 1, "2026-07-13T12:00:01Z");
        shelbi_state::save_task("demo", &first.task, &first.body).unwrap();
        shelbi_state::save_task("demo", &second.task, &second.body).unwrap();

        let mut app = KanbanApp::new("demo");
        app.refresh();
        app.selected_column = 1;
        app.selected_row = 0;

        let server = serve_mismatched_daemon_once(&env.socket);
        app.reorder_down();
        server.finish();

        let first = shelbi_state::load_task("demo", "first").unwrap();
        let second = shelbi_state::load_task("demo", "second").unwrap();
        assert_eq!(first.task.priority, 0);
        assert_eq!(second.task.priority, 1);
        assert_eq!(app.selected_row, 0);
        assert!(
            app.status_line.contains("shelbi daemon restart"),
            "status: {}",
            app.status_line
        );
        assert!(
            app.status_line.contains("0.1.0"),
            "status: {}",
            app.status_line
        );
    }

    /// Driving `move_card` should both persist the column change and append
    /// a `task=...` line to `~/.shelbi/events.log` so the orchestrator's
    /// live event tail picks up board nudges from the TUI.
    #[test]
    fn move_card_appends_user_tui_event() {
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-tui-move-card-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        // `move_card` now runs the lifecycle branch-cut hook
        // (`shelbi_orchestrator::lifecycle::ensure_branch_for_in_progress`)
        // whenever a card lands in `in_progress`. That hook needs both a
        // loadable project YAML and a real git repo at the hub workdir,
        // so we provision them here before the move fires.
        crate::test_support::provision_hub_repo_for_project(&home, "demo");

        use chrono::Utc;
        let now = Utc::now();
        let task = shelbi_core::Issue {
            id: "fix-login".into(),
            title: "fix login".into(),
            column: Column::todo(),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: std::collections::BTreeMap::new(),
        };
        shelbi_state::save_task("demo", &task, "").unwrap();

        let mut app = KanbanApp::new("demo");
        app.refresh();
        // Place the cursor on `fix-login` in the todo column (index 1).
        app.selected_column = 1;
        app.selected_row = 0;
        app.move_card_right();
        // Persistence runs on a background thread now; wait for it to land before
        // asserting on the event log it writes.
        app.block_on_pending_moves();

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 1, "log: {log:?}");
        // Workflow-aware shape (`Plans/workflows.md` §10): the line carries
        // `workflow=`, `reason=`, and trailing `from_category=` /
        // `to_category=` annotations.
        assert!(lines[0].contains(" task=fix-login "), "line: {}", lines[0]);
        assert!(
            lines[0].contains(" workflow=default "),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[0].contains(" todo -> in_progress "),
            "line: {}",
            lines[0]
        );
        assert!(lines[0].contains(" reason=user:tui "), "line: {}", lines[0]);
        assert!(
            lines[0].ends_with(" to_category=active"),
            "line: {}",
            lines[0]
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Dragging a card from `todo` back to `backlog` on the board tells Zen to
    /// leave it alone, and moving it back out lifts that.
    #[test]
    fn board_demotion_latches_zen_until_the_card_is_moved_back() {
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-tui-zen-demote-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        crate::test_support::provision_hub_repo_for_project(&home, "demo");

        let now = chrono::Utc::now();
        let task = shelbi_core::Issue {
            id: "fix-login".into(),
            title: "fix login".into(),
            column: Column::todo(),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: std::collections::BTreeMap::new(),
        };
        shelbi_state::save_task("demo", &task, "").unwrap();

        let mut app = KanbanApp::new("demo");
        app.refresh();
        app.selected_column = 1;
        app.selected_row = 0;
        app.move_card_left();
        app.block_on_pending_moves();
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(
            log.contains(" workflow=default todo -> backlog reason=user:tui "),
            "log: {log}"
        );
        assert!(shelbi_state::zen_demoted_task_ids("demo").unwrap().contains("fix-login"));

        app.move_card_right();
        app.block_on_pending_moves();
        assert!(shelbi_state::zen_demoted_task_ids("demo").unwrap().is_empty());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The popover's move shortcut drives the same `move_card` path the
    /// board uses: the task file's column persists, the `task=` event
    /// line lands in `~/.shelbi/events.log`, and the popover stays open
    /// on the moved task while the board selection follows it.
    #[test]
    fn popover_move_right_persists_emits_event_and_keeps_popover_open() {
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-tui-popover-move-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        // Moving into `in_progress` fires the branch-cut lifecycle hook,
        // which needs a loadable project and a git repo at the hub workdir.
        crate::test_support::provision_hub_repo_for_project(&home, "demo");

        use chrono::Utc;
        let now = Utc::now();
        let task = shelbi_core::Issue {
            id: "fix-login".into(),
            title: "fix login".into(),
            column: Column::todo(),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: std::collections::BTreeMap::new(),
        };
        shelbi_state::save_task("demo", &task, "").unwrap();

        let mut app = KanbanApp::new("demo");
        app.refresh();
        app.selected_column = 1; // todo
        app.selected_row = 0;
        app.open_popover();
        assert!(app.popover_is_open());

        app.popover_move_right();
        // Persistence is backgrounded; drain it before asserting on the event log.
        app.block_on_pending_moves();

        // Same status-move path as the board: event line emitted…
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 1, "log: {log:?}");
        assert!(lines[0].contains(" task=fix-login "), "line: {}", lines[0]);
        assert!(
            lines[0].contains(" todo -> in_progress "),
            "line: {}",
            lines[0]
        );
        assert!(lines[0].contains(" reason=user:tui "), "line: {}", lines[0]);

        // …popover follows the task into its new column…
        let p = app.popover.as_ref().expect("popover stays open");
        assert_eq!(p.task_id, "fix-login");
        assert_eq!(
            app.popover_task().unwrap().task.column,
            Column::in_progress(),
            "popover shows the task in its new column"
        );
        // …and the board selection underneath follows too.
        assert_eq!(app.selected_column, 2);
        assert_eq!(app.selected_row, 0);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// At the workflow's first eligible column the popover move clamps:
    /// no move, no event, popover open, and the status line explains why
    /// (the board's `move_card_*` wraps instead — the modal must not
    /// teleport the card across the board while it's hidden).
    #[test]
    fn popover_move_left_clamps_at_first_column_with_feedback() {
        let mut app = KanbanApp::new("demo");
        app.tasks = vec![{
            let now = chrono::Utc::now();
            IssueFile {
                task: shelbi_core::Issue {
                    id: "task-1".into(),
                    title: "task-1".into(),
                    column: Column::backlog(),
                    priority: 0,
                    assigned_to: None,
                    workflow: None,
                    branch: None,
                    pr: None,
                    depends_on: Vec::new(),
                    prefers_machine: None,
                    zen: None,
                    launch: None,
                    created_at: now,
                    updated_at: now,
                    params: std::collections::BTreeMap::new(),
                },
                body: String::new(),
                tracker_assignees: Vec::new(),
                home: shelbi_state::IssueHome::Local,
            }
        }];
        app.popover = Some(TaskPopover {
            task_id: "task-1".into(),
            scroll: 0,
            pr_row: None,
        });

        app.popover_move_left();

        assert_eq!(
            app.tasks[0].task.column,
            Column::backlog(),
            "clamped move must not change the column"
        );
        assert!(app.popover_is_open(), "popover survives a clamped no-op");
        assert!(
            app.status_line.contains("no column to the left"),
            "status line: {:?}",
            app.status_line
        );
    }

    /// A board move is optimistic: the card lands in the new column (and the
    /// selection follows) on the very next frame, while the daemon check /
    /// `move_status` write / event append run on a background thread. Draining
    /// the write then leaves the task persisted and the overlay resolved.
    #[test]
    fn move_card_is_optimistic_then_persists_in_the_background() {
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let env = IsolatedKanbanEnv::new("optimistic-move");
        crate::test_support::provision_hub_repo_for_project(&env.home, "demo");

        // backlog -> todo so the hop never touches the in-progress branch cut:
        // this test is about the optimistic/persist/settle mechanics.
        let task = task_file("fix-login", Column::backlog(), 0, "2026-07-13T12:00:00Z");
        shelbi_state::save_task("demo", &task.task, &task.body).unwrap();

        let mut app = KanbanApp::new("demo");
        app.refresh();
        app.selected_column = BACKLOG_IDX;
        app.selected_row = 0;

        app.move_card_right();
        // Optimistic: the in-memory card and the selection have already moved,
        // before any persistence has run.
        assert_eq!(
            app.tasks.iter().find(|tf| tf.task.id == "fix-login").unwrap().task.column,
            Column::todo(),
        );
        assert_eq!(app.selected_column, 1, "selection follows the card");
        assert!(app.has_in_flight_moves(), "the write is running off-thread");
        // Disk has not necessarily caught up yet; drain the background write.
        app.block_on_pending_moves();

        let persisted = shelbi_state::load_task("demo", "fix-login").unwrap();
        assert_eq!(persisted.task.column, Column::todo(), "move persisted");

        // A refresh now reads the settled value from disk and drops the overlay.
        app.refresh();
        assert!(app.pending_moves.is_empty(), "settled overlay resolved");
        assert_eq!(
            app.tasks.iter().find(|tf| tf.task.id == "fix-login").unwrap().task.column,
            Column::todo(),
        );
    }

    /// Stands in for git / `gh` on the board's background move thread: records
    /// each transition call (and the card's on-disk status when the gated merge
    /// ran) instead of merging anything.
    #[derive(Default)]
    struct RecordingRunner {
        calls: std::sync::Mutex<Vec<String>>,
        fail_merge: bool,
    }

    impl RecordingRunner {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl TransitionRunner for RecordingRunner {
        fn cut_branch(&self, _project: &shelbi_core::Project, task_id: &str) -> shelbi_core::Result<()> {
            self.calls.lock().unwrap().push(format!("cut_branch {task_id}"));
            Ok(())
        }

        fn gated_merge(
            &self,
            edge: &shelbi_orchestrator::transition::TransitionEdge<'_>,
            workspace_label: &str,
        ) -> shelbi_core::Result<Option<shelbi_orchestrator::transition::GatedMerge>> {
            let id = &edge.issue.task.id;
            let on_disk = shelbi_state::load_task(edge.project_name, id)?.task.column;
            self.calls.lock().unwrap().push(format!(
                "gated_merge {id} {} -> {} workspace={workspace_label} on_disk={}",
                edge.from,
                edge.to,
                on_disk.as_str()
            ));
            if self.fail_merge {
                return Err(shelbi_core::Error::Other("PR #42 is not mergeable".into()));
            }
            Ok(Some(shelbi_orchestrator::transition::GatedMerge {
                detail: "pr:42:abc123".into(),
                ran: vec![shelbi_core::TransitionAction::Merge],
            }))
        }

        fn remaining_actions(
            &self,
            edge: &shelbi_orchestrator::transition::TransitionEdge<'_>,
            skip: &[shelbi_core::TransitionAction],
        ) -> shelbi_core::Result<Vec<shelbi_orchestrator::transition::ActionOutcome>> {
            let run: Vec<String> = edge
                .workflow
                .actions_for_transition(edge.from, edge.to)
                .iter()
                .filter(|a| !skip.contains(a))
                .map(|a| a.to_string())
                .collect();
            self.calls.lock().unwrap().push(format!(
                "remaining_actions {} {} -> {} run=[{}]",
                edge.issue.task.id,
                edge.from,
                edge.to,
                run.join(", ")
            ));
            Ok(Vec::new())
        }

        fn edge_commands(&self, edge: &shelbi_orchestrator::transition::TransitionEdge<'_>) -> shelbi_core::Result<()> {
            self.calls.lock().unwrap().push(format!(
                "edge_commands {} {} -> {}",
                edge.issue.task.id, edge.from, edge.to
            ));
            Ok(())
        }

        fn terminal_actions(
            &self,
            edge: &shelbi_orchestrator::transition::TransitionEdge<'_>,
        ) -> shelbi_core::Result<Vec<shelbi_orchestrator::transition::ActionOutcome>> {
            self.calls.lock().unwrap().push(format!(
                "terminal_actions {} {} -> {}",
                edge.issue.task.id, edge.from, edge.to
            ));
            Ok(Vec::new())
        }

        fn publish_branch(&self, edge: &shelbi_orchestrator::transition::TransitionEdge<'_>) -> shelbi_core::Result<()> {
            self.calls.lock().unwrap().push(format!("publish_branch {}", edge.issue.task.id));
            Ok(())
        }

        fn detach_worktree_on_handoff(&self, _project_name: &str, task: &shelbi_core::Issue) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("detach_worktree_on_handoff {}", task.id));
        }
    }

    /// A board holding one `review` card whose workflow's `review -> done` edge
    /// declares `[merge, delete_branch]`, with the card selected and `runner`
    /// installed in place of the live git runner.
    fn board_with_card_on_a_merge_edge(
        env: &IsolatedKanbanEnv,
        runner: Arc<RecordingRunner>,
    ) -> KanbanApp {
        crate::test_support::provision_hub_repo_for_project(&env.home, "demo");
        let wf_dir = shelbi_state::workflows_dir("demo").unwrap();
        std::fs::create_dir_all(&wf_dir).unwrap();
        std::fs::write(
            wf_dir.join("mergewf.yaml"),
            r#"name: mergewf
statuses:
  - { id: backlog,     owner: user                       }
  - { id: todo,        owner: agent, agent: orchestrator  }
  - { id: in-progress, owner: agent, agent: developer     }
  - { id: review,      owner: user                        }
  - { id: done,        owner: user                        }
transitions:
  - { from: review, to: done, actions: [merge, delete_branch] }
"#,
        )
        .unwrap();
        let mut task = task_file("fix-login", Column::review(), 0, "2026-07-13T12:00:00Z");
        task.task.workflow = Some("mergewf".into());
        shelbi_state::save_task("demo", &task.task, &task.body).unwrap();

        let mut app = KanbanApp::new("demo");
        app.transition_runner = runner;
        app.refresh();
        app.follow_card("fix-login");
        assert_eq!(
            app.selected_task().map(|tf| tf.task.id.as_str()),
            Some("fix-login"),
            "the review card is selected"
        );
        app
    }

    /// Dragging a card across a merge edge runs the workflow's gated merge and
    /// its cleanup — the same `transition::move_issue` `shelbi issue move`
    /// runs — rather than only re-coloring the card. The merge runs while the
    /// card is still `review` on disk; the status is written only after it.
    #[test]
    fn move_card_across_a_merge_edge_runs_the_gated_merge_and_cleanup() {
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let env = IsolatedKanbanEnv::new("merge-edge");
        let runner = Arc::new(RecordingRunner::default());
        let mut app = board_with_card_on_a_merge_edge(&env, runner.clone());

        app.move_card_right();
        // Optimistic as ever: the card is in `done` on screen while the merge
        // runs off the UI thread.
        assert_eq!(
            app.tasks.iter().find(|tf| tf.task.id == "fix-login").unwrap().task.column,
            Column::done(),
        );
        app.block_on_pending_moves();

        assert_eq!(
            runner.calls(),
            vec![
                "gated_merge fix-login review -> done workspace=board on_disk=review",
                "remaining_actions fix-login review -> done run=[delete_branch]",
            ],
        );
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login").unwrap().task.column,
            Column::done(),
            "the move persisted after the merge"
        );
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 1, "log: {log:?}");
        assert!(lines[0].contains(" review -> done "), "line: {}", lines[0]);
        assert!(lines[0].contains(" reason=user:tui "), "line: {}", lines[0]);
        // The merge's result is reported on the status line.
        assert_eq!(app.status_line, "fix-login → Done · merged pr:42:abc123");
        assert!(shelbi_state::read_errors("demo").unwrap().is_empty());
    }

    /// A failed gated merge rolls the optimistic card back to its original
    /// column, writes nothing, and reports through the persistent error log.
    #[test]
    fn failed_gated_merge_rolls_the_card_back_and_logs_the_error() {
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let env = IsolatedKanbanEnv::new("merge-edge-fails");
        let runner = Arc::new(RecordingRunner {
            fail_merge: true,
            ..Default::default()
        });
        let mut app = board_with_card_on_a_merge_edge(&env, runner.clone());

        app.move_card_right();
        app.block_on_pending_moves();

        // Only the gate ran: no cleanup, so no branch was deleted.
        assert_eq!(
            runner.calls(),
            vec!["gated_merge fix-login review -> done workspace=board on_disk=review"],
        );
        assert_eq!(
            app.tasks.iter().find(|tf| tf.task.id == "fix-login").unwrap().task.column,
            Column::review(),
            "the card snaps back to review on screen"
        );
        assert_eq!(
            app.selected_task().map(|tf| tf.task.id.as_str()),
            Some("fix-login"),
            "selection follows the card back"
        );
        assert_eq!(
            shelbi_state::load_task("demo", "fix-login").unwrap().task.column,
            Column::review(),
            "nothing was written"
        );
        assert!(
            !shelbi_state::events_log_path().unwrap().exists(),
            "no move event for a move that didn't happen"
        );
        let errors = shelbi_state::read_errors("demo").unwrap();
        assert_eq!(errors.len(), 1, "errors: {errors:?}");
        assert_eq!(errors[0].source.as_deref(), Some("kanban"));
        assert_eq!(
            errors[0].message,
            "merge failed: fix-login stays in review: PR #42 is not mergeable"
        );
        assert_eq!(app.status_line, errors[0].message);
    }

    /// A refresh that lands while a move's write is still in flight must not
    /// snap the card back to its old column: the pending overlay holds it in the
    /// optimistic column until the write is confirmed.
    #[test]
    fn refresh_during_in_flight_move_does_not_bounce_the_card() {
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let env = IsolatedKanbanEnv::new("refresh-midwrite");
        crate::test_support::provision_hub_repo_for_project(&env.home, "demo");

        // Disk still says todo — the background write hasn't landed.
        let task = task_file("fix-login", Column::todo(), 0, "2026-07-13T12:00:00Z");
        shelbi_state::save_task("demo", &task.task, &task.body).unwrap();

        let mut app = KanbanApp::new("demo");
        app.refresh();

        // Model an in-flight move to in-progress. A live (never-fired) channel so
        // reconcile sees `rx.is_some()` — i.e. not yet settled. `_tx` is held so
        // the receiver isn't disconnected.
        let (_tx, rx) = std::sync::mpsc::channel::<PersistResult>();
        app.pending_moves.insert(
            "fix-login".to_string(),
            PendingMove {
                confirmed: Column::todo(),
                shown_status_id: "in-progress".to_string(),
                rx: Some((Column::in_progress(), rx)),
                queue: VecDeque::new(),
            },
        );

        // A poll re-read of the board (still todo on disk) must leave the card
        // where the screen shows it.
        app.refresh();

        let in_progress_idx = 2;
        assert!(
            app.column_tasks(in_progress_idx)
                .iter()
                .any(|tf| tf.task.id == "fix-login"),
            "overlay keeps the card in its optimistic column across a refresh"
        );
        assert!(
            !app.column_tasks(1).iter().any(|tf| tf.task.id == "fix-login"),
            "the card must not reappear in its old column"
        );
    }

    /// A settled move (write done) keeps overlaying its target while a lagging
    /// board index still reports the old column, then resolves once the index
    /// catches up — the no-bounce guarantee against index lag.
    #[test]
    fn settled_move_overlays_until_the_board_agrees_then_resolves() {
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let env = IsolatedKanbanEnv::new("settled-overlay");
        crate::test_support::provision_hub_repo_for_project(&env.home, "demo");

        // Lagging board: disk still shows todo even though the move "landed".
        let task = task_file("fix-login", Column::todo(), 0, "2026-07-13T12:00:00Z");
        shelbi_state::save_task("demo", &task.task, &task.body).unwrap();

        let mut app = KanbanApp::new("demo");
        app.refresh();
        app.pending_moves.insert(
            "fix-login".to_string(),
            PendingMove {
                confirmed: Column::todo(),
                shown_status_id: "in-progress".to_string(),
                rx: None,
                queue: VecDeque::new(),
            },
        );

        app.refresh();
        assert!(
            app.pending_moves.contains_key("fix-login"),
            "a settled entry is held while the board still disagrees"
        );
        assert!(
            app.column_tasks(2).iter().any(|tf| tf.task.id == "fix-login"),
            "overlay keeps the card in its target column"
        );

        // The board catches up: disk now agrees with the shown target.
        let moved = task_file("fix-login", Column::in_progress(), 0, "2026-07-13T12:05:00Z");
        shelbi_state::save_task("demo", &moved.task, &moved.body).unwrap();
        app.refresh();
        assert!(
            app.pending_moves.is_empty(),
            "the entry resolves once the board agrees"
        );
        assert!(app.column_tasks(2).iter().any(|tf| tf.task.id == "fix-login"));
    }

    /// Rapid repeated moves of the same card (`L L L` — here three rights) are
    /// serialized per task id: the card ends in the final column on screen and,
    /// after the chain drains, on disk too.
    #[test]
    fn rapid_repeated_moves_coalesce_to_the_final_column() {
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let env = IsolatedKanbanEnv::new("rapid-moves");
        crate::test_support::provision_hub_repo_for_project(&env.home, "demo");

        let task = task_file("fix-login", Column::backlog(), 0, "2026-07-13T12:00:00Z");
        shelbi_state::save_task("demo", &task.task, &task.body).unwrap();

        let mut app = KanbanApp::new("demo");
        app.refresh();
        app.selected_column = BACKLOG_IDX;
        app.selected_row = 0;

        // backlog -> todo -> in-progress -> review, three presses in a row with
        // no poll in between, so the hops queue behind the first write.
        app.move_card_right();
        app.move_card_right();
        app.move_card_right();

        assert_eq!(
            app.tasks.iter().find(|tf| tf.task.id == "fix-login").unwrap().task.column,
            Column::review(),
            "the screen shows the final column immediately"
        );
        assert_eq!(app.selected_column, 3, "selection follows to review");

        app.block_on_pending_moves();

        let persisted = shelbi_state::load_task("demo", "fix-login").unwrap();
        assert_eq!(
            persisted.task.column,
            Column::review(),
            "the final persisted status matches the screen"
        );
        // The in-progress hop cut the task branch on the way through.
        assert!(
            persisted.task.branch.is_some(),
            "crossing in-progress still cut the branch"
        );
    }

    /// Moving a card again while its previous move is only *settled* (the write
    /// landed but a confirming refresh hasn't run) must still persist the new
    /// hop — a settled chain that is re-enqueued has to be kicked back into
    /// motion, not stranded.
    #[test]
    fn moving_a_settled_card_again_persists_the_new_hop() {
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let env = IsolatedKanbanEnv::new("settled-remove");
        crate::test_support::provision_hub_repo_for_project(&env.home, "demo");

        let task = task_file("fix-login", Column::backlog(), 0, "2026-07-13T12:00:00Z");
        shelbi_state::save_task("demo", &task.task, &task.body).unwrap();

        let mut app = KanbanApp::new("demo");
        app.refresh();
        app.selected_column = BACKLOG_IDX;
        app.selected_row = 0;

        // First hop backlog -> todo, drained to a settled state (no refresh yet,
        // so the entry is still held awaiting board confirmation).
        app.move_card_right();
        app.block_on_pending_moves();
        assert!(
            app.pending_moves.contains_key("fix-login"),
            "entry is settled, still awaiting a confirming refresh"
        );

        // Now move it again todo -> in-progress before any refresh resolves the
        // settled entry. The new hop must actually persist.
        app.move_card_right();
        assert!(app.has_in_flight_moves(), "the re-enqueued hop was kicked off");
        app.block_on_pending_moves();

        let persisted = shelbi_state::load_task("demo", "fix-login").unwrap();
        assert_eq!(persisted.task.column, Column::in_progress());
    }

    // ---- workspace filter ---------------------------------------------------

    /// `column_tasks` applies both the column filter and the active
    /// workspace filter — a workspace filter shrinks every column at once,
    /// not just the focused one.
    #[test]
    fn column_tasks_applies_workspace_filter() {
        let mut app = KanbanApp::new("demo");
        app.tasks = vec![
            task_file_for(
                "a",
                Column::todo(),
                0,
                "2026-06-20T10:00:00Z",
                Some("alpha"),
            ),
            task_file_for(
                "b",
                Column::todo(),
                1,
                "2026-06-20T10:00:00Z",
                Some("bravo"),
            ),
            task_file_for(
                "c",
                Column::in_progress(),
                0,
                "2026-06-20T10:00:00Z",
                Some("alpha"),
            ),
            task_file_for("d", Column::todo(), 2, "2026-06-20T10:00:00Z", None),
        ];
        // No filter — all tasks pass through their column filter.
        assert_eq!(app.column_tasks(1).len(), 3);
        assert_eq!(app.column_tasks(2).len(), 1);

        app.input.workspace_filter = Some(WorkspaceFilter::Workspace("alpha".into()));
        let todo: Vec<&str> = app
            .column_tasks(1)
            .iter()
            .map(|t| t.task.id.as_str())
            .collect();
        assert_eq!(todo, vec!["a"]);
        let wip: Vec<&str> = app
            .column_tasks(2)
            .iter()
            .map(|t| t.task.id.as_str())
            .collect();
        assert_eq!(wip, vec!["c"]);

        app.input.workspace_filter = Some(WorkspaceFilter::Unassigned);
        let todo: Vec<&str> = app
            .column_tasks(1)
            .iter()
            .map(|t| t.task.id.as_str())
            .collect();
        assert_eq!(
            todo,
            vec!["d"],
            "Unassigned filter keeps only `assigned_to: None`"
        );
    }

    /// `dropdown_options` builds `All` + each workspace + (optional)
    /// `Unassigned`, in that order. Counts reflect the unfiltered task
    /// list so workspaces with zero matching cards still appear (the user
    /// has to be able to pick them to clear an unrelated filter).
    #[test]
    fn dropdown_options_lists_all_then_workspaces_then_unassigned() {
        let mut app = KanbanApp::new("demo");
        app.input.workspaces = vec!["alpha".into(), "bravo".into(), "charlie".into()];
        app.tasks = vec![
            task_file_for(
                "a",
                Column::todo(),
                0,
                "2026-06-20T10:00:00Z",
                Some("alpha"),
            ),
            task_file_for(
                "b",
                Column::todo(),
                1,
                "2026-06-20T10:00:00Z",
                Some("alpha"),
            ),
            task_file_for(
                "c",
                Column::todo(),
                2,
                "2026-06-20T10:00:00Z",
                Some("bravo"),
            ),
            task_file_for("d", Column::todo(), 3, "2026-06-20T10:00:00Z", None),
        ];
        let opts = app.dropdown_options();
        // All / alpha(2) / bravo(1) / charlie(0) / Unassigned(1)
        assert_eq!(opts.len(), 5);
        assert!(opts[0].filter.is_none());
        assert_eq!(opts[0].count, 4);
        assert_eq!(
            opts[1].filter,
            Some(WorkspaceFilter::Workspace("alpha".into()))
        );
        assert_eq!(opts[1].count, 2);
        assert_eq!(
            opts[3].filter,
            Some(WorkspaceFilter::Workspace("charlie".into()))
        );
        assert_eq!(opts[3].count, 0, "zero-count workspaces still appear");
        assert_eq!(opts[4].filter, Some(WorkspaceFilter::Unassigned));
        assert_eq!(opts[4].count, 1);
    }

    /// No tasks lack `assigned_to` → the Unassigned row is suppressed
    /// so the dropdown isn't padded with a useless option.
    #[test]
    fn dropdown_options_omits_unassigned_when_zero() {
        let mut app = KanbanApp::new("demo");
        app.input.workspaces = vec!["alpha".into()];
        app.tasks = vec![task_file_for(
            "a",
            Column::todo(),
            0,
            "2026-06-20T10:00:00Z",
            Some("alpha"),
        )];
        let opts = app.dropdown_options();
        assert!(
            !opts
                .iter()
                .any(|o| o.filter == Some(WorkspaceFilter::Unassigned)),
            "no unassigned tasks → no Unassigned row, got {:?}",
            opts.iter().map(|o| &o.filter).collect::<Vec<_>>()
        );
    }

    /// Opening the dropdown seeds the cursor on the row matching the
    /// active filter — opening then immediately hitting Enter must be
    /// a no-op (idempotent). Up / Down wrap at either end.
    #[test]
    fn dropdown_open_seeds_cursor_on_active_filter_and_nav_wraps() {
        let mut app = KanbanApp::new("demo");
        app.input.workspaces = vec!["alpha".into(), "bravo".into()];
        app.tasks = vec![
            task_file_for(
                "a",
                Column::todo(),
                0,
                "2026-06-20T10:00:00Z",
                Some("alpha"),
            ),
            task_file_for(
                "b",
                Column::todo(),
                1,
                "2026-06-20T10:00:00Z",
                Some("bravo"),
            ),
        ];
        app.input.workspace_filter = Some(WorkspaceFilter::Workspace("bravo".into()));
        app.open_workspace_dropdown();
        // Options are [All, alpha, bravo] → bravo is index 2.
        assert_eq!(app.workspace_dropdown.as_ref().unwrap().cursor, 2);

        app.dropdown_nav_down();
        assert_eq!(
            app.workspace_dropdown.as_ref().unwrap().cursor,
            0,
            "wraps to top"
        );
        app.dropdown_nav_up();
        assert_eq!(
            app.workspace_dropdown.as_ref().unwrap().cursor,
            2,
            "wraps to bottom"
        );
    }

    /// An active filter that no longer matches any option (e.g. a
    /// workspace was removed from project.yaml) seeds the cursor on `All`
    /// rather than panicking on an out-of-range index. The active
    /// filter itself isn't auto-cleared — only the cursor lands at 0.
    #[test]
    fn dropdown_open_falls_back_to_all_when_filter_missing_from_options() {
        let mut app = KanbanApp::new("demo");
        app.input.workspaces = vec!["alpha".into()];
        app.input.workspace_filter = Some(WorkspaceFilter::Workspace("removed".into()));
        app.open_workspace_dropdown();
        assert_eq!(app.workspace_dropdown.as_ref().unwrap().cursor, 0);
    }

    /// `apply_filter` (via `dropdown_select`) updates the in-memory
    /// state, persists to `state.json`, and a fresh app picks it up on
    /// refresh. The disk format stores the sentinel for Unassigned so
    /// the schema stays a plain `Option<String>`.
    #[test]
    fn apply_filter_persists_to_state_json_and_refresh_restores() {
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-tui-workspace-filter-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        // Project needs to exist so refresh() can populate workspaces.
        let project = shelbi_core::Project { session: Default::default(),
            name: "demo".into(),
            label: None,
            display_name: None,
            repo: "git@example:demo.git".into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            git: shelbi_core::GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
            machines: vec![shelbi_core::Machine {
                name: "hub".into(),
                kind: shelbi_core::MachineKind::Local,
                work_dir: "/tmp/demo".into(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: shelbi_core::OrchestratorSpec::new("claude"),
            agent_runners: {
                let mut m = std::collections::BTreeMap::new();
                m.insert(
                    "claude".into(),
                    shelbi_core::AgentRunnerSpec {
                        command: "claude".into(),
                        flags: vec![],
                        prompt_injection: None,
                        dialog_signatures: vec![],
                        integration: None,
                    },
                );
                m
            },
            editor: None,
            github_url: None,
            workspaces: vec![
                shelbi_core::WorkspaceSpec {
                    name: "alpha".into(),
                    machine: "hub".into(),
                    tags: Vec::new(),
                    slot: None,
                },
                shelbi_core::WorkspaceSpec {
                    name: "bravo".into(),
                    machine: "hub".into(),
                    tags: Vec::new(),
                    slot: None,
                },
            ],
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: shelbi_core::ZenConfig::default(),
            heartbeat: shelbi_core::HeartbeatConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
        };
        shelbi_state::save_project(&project).unwrap();

        let mut app = KanbanApp::new("demo");
        app.refresh();
        assert!(
            app.input.workspace_filter.is_none(),
            "fresh state.json → no filter"
        );
        assert_eq!(
            app.input.workspaces,
            vec!["alpha".to_string(), "bravo".to_string()]
        );

        // Open, navigate to the bravo row (All=0, alpha=1, bravo=2),
        // commit. The dropdown closes itself.
        app.open_workspace_dropdown();
        app.dropdown_nav_down();
        app.dropdown_nav_down();
        app.dropdown_select();
        assert!(!app.workspace_dropdown_is_open());
        assert_eq!(
            app.input.workspace_filter,
            Some(WorkspaceFilter::Workspace("bravo".into()))
        );

        // A fresh app rehydrates the same filter from disk.
        let mut app2 = KanbanApp::new("demo");
        app2.refresh();
        assert_eq!(
            app2.input.workspace_filter,
            Some(WorkspaceFilter::Workspace("bravo".into()))
        );

        // Unassigned round-trips through the sentinel.
        app2.open_workspace_dropdown();
        // Options: All / alpha / bravo / Unassigned? — we need an
        // unassigned task to surface it. Seed one and refresh.
        let now = chrono::Utc::now();
        shelbi_state::save_task(
            "demo",
            &shelbi_core::Issue {
                id: "orphan".into(),
                title: "orphan".into(),
                column: Column::backlog(),
                priority: 0,
                assigned_to: None,
                workflow: None,
                branch: None,
                pr: None,
                depends_on: Vec::new(),
                params: Default::default(),
                prefers_machine: None,
                zen: None,
                launch: None,
                created_at: now,
                updated_at: now,
            },
            "",
        )
        .unwrap();
        app2.refresh();
        app2.open_workspace_dropdown();
        let opts = app2.dropdown_options();
        let unassigned_idx = opts
            .iter()
            .position(|o| o.filter == Some(WorkspaceFilter::Unassigned))
            .expect("Unassigned row should now appear");
        if let Some(d) = app2.workspace_dropdown.as_mut() {
            d.cursor = unassigned_idx;
        }
        app2.dropdown_select();
        assert_eq!(app2.input.workspace_filter, Some(WorkspaceFilter::Unassigned));
        let on_disk = shelbi_state::read_state("demo").unwrap();
        assert_eq!(
            on_disk.workspace_filter.as_deref(),
            Some(WorkspaceFilter::UNASSIGNED_SENTINEL),
            "Unassigned must serialize to its sentinel string"
        );

        // `dropdown_clear` resets to None and writes that through to
        // disk so a subsequent refresh sees the cleared filter.
        app2.open_workspace_dropdown();
        app2.dropdown_clear();
        assert_eq!(app2.input.workspace_filter, None);
        let on_disk = shelbi_state::read_state("demo").unwrap();
        assert!(on_disk.workspace_filter.is_none());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Selecting the `All` row clears the filter even when it was
    /// previously set to a specific workspace — the dropdown commit path
    /// has to accept `None` as a valid choice.
    #[test]
    fn dropdown_select_all_clears_filter() {
        // `dropdown_select` persists through `set_workspace_filter`, a
        // real disk write keyed off whatever `SHELBI_HOME` is set at that
        // instant. Unlocked, this test raced the persistence tests and
        // cleared the filter they had just written into *their* temp home
        // (both use project "demo"), so hold `ENV_LOCK` and write into a
        // throwaway home of our own.
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-tui-dropdown-clear-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let mut app = KanbanApp::new("demo");
        app.input.workspaces = vec!["alpha".into()];
        app.input.workspace_filter = Some(WorkspaceFilter::Workspace("alpha".into()));
        app.open_workspace_dropdown();
        // Cursor seeds on alpha (idx 1). Walk back to All.
        app.dropdown_nav_up();
        assert_eq!(app.workspace_dropdown.as_ref().unwrap().cursor, 0);
        app.dropdown_select();
        assert!(app.input.workspace_filter.is_none());
        assert!(!app.workspace_dropdown_is_open());

        std::env::remove_var("SHELBI_HOME");
    }

    /// Toggling the dropdown closes it when open, opens when closed —
    /// matches the chord-style "press the same key to dismiss" UX.
    #[test]
    fn toggle_workspace_dropdown_is_self_inverse() {
        let mut app = KanbanApp::new("demo");
        assert!(!app.workspace_dropdown_is_open());
        app.toggle_workspace_dropdown();
        assert!(app.workspace_dropdown_is_open());
        app.toggle_workspace_dropdown();
        assert!(!app.workspace_dropdown_is_open());
    }

    /// Rendering the kanban with the dropdown open must show the
    /// chip in the title row, paint every workspace option (plus All), and
    /// populate `dropdown_hits` so click routing has rects to test
    /// against.
    #[test]
    fn rendering_dropdown_paints_options_and_chip() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = KanbanApp::new("demo");
        app.input.workspaces = vec!["alpha".into(), "bravo".into()];
        app.tasks = vec![
            task_file_for(
                "a",
                Column::todo(),
                0,
                "2026-06-20T10:00:00Z",
                Some("alpha"),
            ),
            task_file_for(
                "b",
                Column::todo(),
                1,
                "2026-06-20T10:00:00Z",
                Some("bravo"),
            ),
        ];
        app.open_workspace_dropdown();

        // Wide enough to hold the chip on the right and the dropdown.
        let backend = TestBackend::new(80, 20);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();

        let buf = term.backend().buffer().clone();
        let rendered: Vec<String> = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect();
        let joined = rendered.join("\n");

        assert!(
            joined.contains("Workspace: All ▾"),
            "chip missing in:\n{joined}"
        );
        assert!(
            joined.contains("Filter by workspace"),
            "dropdown title missing"
        );
        assert!(joined.contains("All (2)"), "All row missing in:\n{joined}");
        assert!(
            joined.contains("alpha (1)"),
            "alpha row missing in:\n{joined}"
        );
        assert!(
            joined.contains("bravo (1)"),
            "bravo row missing in:\n{joined}"
        );

        assert!(app.filter_chip_hit.is_some(), "chip rect not recorded");
        assert_eq!(
            app.dropdown_hits.len(),
            3,
            "expected 3 dropdown hits (All + 2 workspaces), got {}",
            app.dropdown_hits.len()
        );
    }

    /// Scrolling past the end of the popover body (wheel or keyboard —
    /// both only saturate at the top) must clamp at the bottom on the
    /// next render, leaving the body's last line visible instead of a
    /// blank pane. Same render-time clamp the activity feed uses.
    #[test]
    fn popover_render_clamps_scroll_at_bottom() {
        use ratatui::{backend::TestBackend, Terminal};
        let body: String = (1..=60)
            .map(|i| format!("body line {i}\n"))
            .collect();
        let mut tf = task_file("task-1", Column::todo(), 0, "2026-06-20T10:00:00Z");
        tf.body = body;
        let mut app = KanbanApp::new("demo");
        app.tasks = vec![tf];
        app.popover = Some(TaskPopover {
            task_id: "task-1".into(),
            scroll: u16::MAX,
            pr_row: None,
        });

        let backend = TestBackend::new(80, 24);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();

        let clamped = app.popover.as_ref().unwrap().scroll;
        assert!(
            clamped < u16::MAX,
            "render must clamp an overshot scroll offset"
        );

        let buf = term.backend().buffer().clone();
        let joined: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("body line 60"),
            "at max scroll the last body line is visible, got:\n{joined}"
        );

        // A second render must not move the offset — the clamp is a
        // fixed point, not a per-frame decrement.
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();
        assert_eq!(app.popover.as_ref().unwrap().scroll, clamped);
    }

    /// The board's freshness is the Issues title row's (the sidebar footer no
    /// longer shows it): muted while warm, yellow when the index is stale or
    /// served from cache with no daemon, nothing for a local board.
    #[test]
    fn title_row_shows_the_board_status_muted_or_yellow() {
        use ratatui::{backend::TestBackend, Terminal};
        for (banner, color) in [
            ("board 12s", palette().muted),
            ("board 4m stale · quota resets 16:03", palette().ansi_yellow),
            ("board 4m cached · no daemon", palette().ansi_yellow),
        ] {
            let mut app = KanbanApp::new("demo");
            app.input.banner = Some(banner.into());
            let mut term = Terminal::new(TestBackend::new(120, 10)).unwrap();
            term.draw(|f| render_full(f, &mut app, f.area())).unwrap();
            let buf = term.backend().buffer().clone();
            let title: String = (0..buf.area.width).map(|x| buf[(x, 0)].symbol().to_string()).collect();
            let x = title.find(banner).unwrap_or_else(|| panic!("{banner:?} on the title row: {title:?}"));
            let x = title[..x].chars().count() as u16;
            assert!(title[..title.find(banner).unwrap()].contains("total"), "after the count: {title:?}");
            for dx in 0..banner.chars().count() as u16 {
                assert_eq!(buf[(x + dx, 0)].fg, color, "{banner:?} col {dx}");
            }
        }
        let mut app = KanbanApp::new("demo");
        app.input.banner = None;
        let mut term = Terminal::new(TestBackend::new(120, 10)).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();
        let buf = term.backend().buffer().clone();
        let title: String = (0..buf.area.width).map(|x| buf[(x, 0)].symbol().to_string()).collect();
        assert!(!title.contains("board"), "a local board shows no status: {title:?}");
    }

    /// The title row carries the search: `/query` with a cursor while it's
    /// typed, and the "showing local results" notice when GitHub's search
    /// is unavailable.
    #[test]
    fn the_title_row_shows_the_search() {
        use ratatui::{backend::TestBackend, Terminal};
        use shelbi_app::board_search::{SearchFailure, SearchResponse, DEBOUNCE};
        let title = |app: &mut KanbanApp| -> String {
            let mut term = Terminal::new(TestBackend::new(120, 10)).unwrap();
            term.draw(|f| render_full(f, app, f.area())).unwrap();
            let buf = term.backend().buffer().clone();
            (0..buf.area.width).map(|x| buf[(x, 0)].symbol().to_string()).collect()
        };
        let mut app = KanbanApp::new("demo");
        assert!(!title(&mut app).contains('/'));
        app.begin_search();
        app.set_search("pal");
        assert!(title(&mut app).contains("/pal▏"), "{}", title(&mut app));

        let t0 = Instant::now();
        app.search.set_remote(true, t0);
        app.set_search("palette");
        app.end_search_editing();
        assert!(title(&mut app).contains("/palette …"), "searching: {}", title(&mut app));
        let later = Instant::now() + DEBOUNCE;
        let req = app.search.poll(later).unwrap();
        app.search.apply(
            SearchResponse {
                request: req,
                result: Err(SearchFailure::RateLimited),
            },
            later,
        );
        let t = title(&mut app);
        assert!(t.contains("/palette  showing local results"), "{t}");
    }

    /// A body shorter than the popover viewport clamps to zero — no
    /// scrolling into blank space below a short note.
    #[test]
    fn popover_render_clamps_short_body_to_zero() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut tf = task_file("task-1", Column::todo(), 0, "2026-06-20T10:00:00Z");
        tf.body = "just one line".to_string();
        let mut app = KanbanApp::new("demo");
        app.tasks = vec![tf];
        app.popover = Some(TaskPopover {
            task_id: "task-1".into(),
            scroll: 7,
            pr_row: None,
        });

        let backend = TestBackend::new(80, 24);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();

        assert_eq!(app.popover.as_ref().unwrap().scroll, 0);
    }

    /// The board footer sources every nav/move/reorder/open/refresh/
    /// workflow glyph from the merged keymaps and renders it in the
    /// host platform's convention. Pinning the Linux spelling guards
    /// the action→slot mapping (a swapped `MoveCardLeft`/`Right` would
    /// surface here) and confirms `filter` stays literal (the
    /// workspace-filter dropdown is still ad-hoc).
    #[test]
    fn board_footer_renders_chords_from_keymaps() {
        use ratatui::{backend::TestBackend, Terminal};
        use shelbi_state::keymap::KeyChord;

        let mut app = KanbanApp::new("demo");
        app.display_style = DisplayStyle::Linux;
        for (action, chord) in [
            (KanbanAction::NavLeft, "h"),
            (KanbanAction::NavRight, "l"),
            (KanbanAction::NavDown, "j"),
            (KanbanAction::NavUp, "k"),
            (KanbanAction::OpenPopover, "enter"),
            (KanbanAction::MoveCardLeft, "H"),
            (KanbanAction::MoveCardRight, "L"),
            (KanbanAction::ReorderUp, "K"),
            (KanbanAction::ReorderDown, "J"),
            (KanbanAction::Refresh, "r"),
            (KanbanAction::CycleWorkflowFilter, "tab"),
        ] {
            app.keymaps
                .kanban
                .by_action
                .insert(action, vec![KeyChord::parse(chord).unwrap()]);
        }

        let backend = TestBackend::new(160, 14);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();
        let buf = term.backend().buffer().clone();
        let joined: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            joined.contains(
                "h/l col   j/k row   Enter open   Shift+h/Shift+l move col   \
                 Shift+k/Shift+j reorder   Tab workflow   f filter   / search   r refresh"
            ),
            "footer mismatch in:\n{joined}"
        );
    }

    /// A cold board (loading, no tasks) paints its column chrome plus a
    /// centered "Loading board…" overlay — not bare empty columns that would
    /// read as a real empty board.
    #[test]
    fn cold_board_renders_loading_overlay() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = KanbanApp::new("demo");
        app.input.loading = true;
        assert!(app.tasks.is_empty());

        let backend = TestBackend::new(80, 20);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();
        let buf = term.backend().buffer().clone();
        let joined: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("Loading board…"),
            "cold board must show the loading overlay, got:\n{joined}"
        );
    }

    /// Once tasks are present the overlay is gone even if the flag lingered a
    /// frame — a loaded board (empty or not) never reads as "loading".
    #[test]
    fn loading_overlay_suppressed_once_tasks_present() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = KanbanApp::new("demo");
        app.input.loading = true; // stale flag
        app.tasks = vec![task_file("task-1", Column::todo(), 0, "2026-06-20T10:00:00Z")];

        let backend = TestBackend::new(80, 20);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();
        let buf = term.backend().buffer().clone();
        let joined: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !joined.contains("Loading board…"),
            "a board with tasks must not show the loading overlay, got:\n{joined}"
        );
    }

    /// `dropdown_option_at` and `filter_chip_at` are pure hit-tests
    /// against the most recently rendered geometry — no rendering
    /// required for the assertion.
    #[test]
    fn hit_tests_route_to_recorded_rects() {
        let mut app = KanbanApp::new("demo");
        app.filter_chip_hit = Some(Rect {
            x: 50,
            y: 0,
            width: 18,
            height: 1,
        });
        app.dropdown_hits = vec![
            DropdownHit {
                area: Rect {
                    x: 50,
                    y: 1,
                    width: 18,
                    height: 1,
                },
                option_idx: 0,
            },
            DropdownHit {
                area: Rect {
                    x: 50,
                    y: 2,
                    width: 18,
                    height: 1,
                },
                option_idx: 1,
            },
        ];
        assert!(app.filter_chip_at(55, 0));
        assert!(!app.filter_chip_at(40, 0));
        assert!(!app.filter_chip_at(55, 1), "chip lives on y=0 only");
        assert_eq!(app.dropdown_option_at(55, 1), Some(0));
        assert_eq!(app.dropdown_option_at(55, 2), Some(1));
        assert_eq!(
            app.dropdown_option_at(10, 1),
            None,
            "miss outside chip x range"
        );
    }

    // ---- All-mode column rendering ---------------------------------------

    /// Build a workflow inline. Keeping a builder here (rather than
    /// loading YAML from disk) lets every All-mode test stay
    /// hermetic — no `SHELBI_HOME` juggling.
    fn workflow(name: &str, statuses: &[(&str, StatusCategory)]) -> Workflow {
        Workflow {
            name: name.into(),
            description: None,
            produces: None,
            requires: Vec::new(),
            statuses: statuses
                .iter()
                .map(|(n, c)| shelbi_core::WorkflowStatus {
                    // Tests pass a single label; collapse it onto both
                    // id and name. Real workflows split these (kebab id
                    // vs. display name), but the All-mode rendering
                    // tests don't care about the split.
                    id: (*n).into(),
                    name: (*n).into(),
                    category: *c,
                    owner: shelbi_core::Owner::Agent,
                    agent: Some("orchestrator".into()),
                    tags: Vec::new(),
                })
                .collect(),
            initial_status: None,
            transitions: None,
            required_params: Vec::new(),
            git: None,
            zen: None,
            review: None,
            default_estimate: None,
            tracked: true,
        }
    }

    /// Same as `task_file_for` but lets the test pin the task's
    /// workflow frontmatter field — All-mode bucket lookups key off
    /// `task.workflow_or_default()`, so the workflow has to be
    /// settable per task.
    fn task_in_workflow(
        id: &str,
        column: Column,
        workflow: Option<&str>,
        updated: &str,
    ) -> IssueFile {
        let updated_at = chrono::DateTime::parse_from_rfc3339(updated)
            .unwrap()
            .with_timezone(&chrono::Utc);
        IssueFile {
            task: shelbi_core::Issue {
                id: id.to_string(),
                title: id.to_string(),
                column,
                priority: 0,
                assigned_to: None,
                workflow: workflow.map(|s| s.to_string()),
                branch: None,
                pr: None,
                depends_on: Vec::new(),
                prefers_machine: None,
                zen: None,
                launch: None,
                created_at: updated_at,
                updated_at,
                params: std::collections::BTreeMap::new(),
            },
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    /// Build a workflow that declares a subset of the project-wide
    /// canonical status ids. Each id must exist in
    /// [`default_project_statuses`]; the helper copies the canonical
    /// name/category for each. Used to keep these all-view tests
    /// hermetic — no on-disk `statuses.yaml` required.
    fn workflow_using(name: &str, status_ids: &[&str]) -> Workflow {
        let ps = default_project_statuses();
        Workflow {
            name: name.into(),
            description: None,
            produces: None,
            requires: Vec::new(),
            statuses: status_ids
                .iter()
                .map(|id| {
                    let canonical = ps
                        .get(id)
                        .expect("test status id must exist in default catalogue");
                    shelbi_core::WorkflowStatus {
                        id: canonical.id.clone(),
                        name: canonical.name.clone(),
                        category: canonical.category,
                        owner: shelbi_core::Owner::Agent,
                        agent: Some("orchestrator".into()),
                        tags: Vec::new(),
                    }
                })
                .collect(),
            initial_status: None,
            transitions: None,
            required_params: Vec::new(),
            git: None,
            zen: None,
            review: None,
            default_estimate: None,
            tracked: true,
        }
    }

    /// With the canonical `statuses.yaml` loaded, `all_columns` is
    /// exactly the six declared statuses in declared order — the five
    /// legacy lanes plus the `Canceled` terminal lane. Holds regardless
    /// of which workflows are loaded, since columns come from the
    /// project-wide catalogue.
    #[test]
    fn all_columns_match_statuses_yml_declaration_order() {
        let cols = kanban_columns_from(&default_project_statuses(), None);
        let names: Vec<&str> = cols.iter().map(|c| c.status_name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Backlog",
                "Todo",
                "In Progress",
                "Review",
                "Done",
                "Canceled"
            ]
        );
    }

    /// A task whose Column has a status-name match in its workflow
    /// resolves directly. A task whose Column has no name match falls
    /// back to the first status in the workflow with the same
    /// category (the events log's bridge rule) — so a task with
    /// `column: InProgress` and `workflow: design-review` lands in
    /// design-review's `Design` column, not its `Backlog`.
    #[test]
    fn resolve_task_status_name_match_then_category_fallback() {
        let design = workflow(
            "design-review",
            &[
                ("Backlog", StatusCategory::Backlog),
                ("Design", StatusCategory::Active),
                ("QA", StatusCategory::Handoff),
                ("Done", StatusCategory::Done),
            ],
        );
        let t_backlog = task_in_workflow(
            "a",
            Column::backlog(),
            Some("design-review"),
            "2026-06-20T10:00:00Z",
        )
        .task;
        let t_wip = task_in_workflow(
            "b",
            Column::in_progress(),
            Some("design-review"),
            "2026-06-20T10:00:00Z",
        )
        .task;
        let t_review = task_in_workflow(
            "c",
            Column::review(),
            Some("design-review"),
            "2026-06-20T10:00:00Z",
        )
        .task;
        // Name match.
        assert_eq!(resolve_task_status(&t_backlog, &design), "Backlog");
        // Category fallback — `InProgress` is not declared by name.
        assert_eq!(resolve_task_status(&t_wip, &design), "Design");
        // Category fallback — `Review` is not declared by name.
        assert_eq!(resolve_task_status(&t_review, &design), "QA");
    }

    /// All-view tasks slot into the column matching their resolved
    /// status id, regardless of workflow. Two workflows that both
    /// declare `in-progress` share that column — the all-view's whole
    /// point. Tasks whose declared workflow isn't loaded fall back to
    /// the default workflow's resolution rules so they still appear.
    #[test]
    fn column_tasks_buckets_tasks_from_all_workflows_by_status_id() {
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![
            default_workflow(),
            workflow_using("design-review", &["backlog", "in-progress", "done"]),
        ];
        app.input.project_statuses = default_project_statuses();
        app.all_columns = app.compute_all_columns();
        app.tasks = vec![
            // Default-workflow tasks.
            task_in_workflow("a", Column::todo(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow(
                "b",
                Column::review(),
                Some("default"),
                "2026-06-20T10:00:00Z",
            ),
            // design-review tasks land in shared columns.
            task_in_workflow(
                "c",
                Column::in_progress(),
                Some("design-review"),
                "2026-06-20T10:00:00Z",
            ),
            task_in_workflow(
                "d",
                Column::done(),
                Some("design-review"),
                "2026-06-20T10:00:00Z",
            ),
            // A default-workflow task in InProgress shares the column
            // with the design-review InProgress task.
            task_in_workflow("e", Column::in_progress(), None, "2026-06-20T10:00:00Z"),
            // Issue pointing at a workflow that doesn't exist falls
            // back to default — Todo lands in the project-wide Todo column.
            task_in_workflow(
                "orphan",
                Column::todo(),
                Some("ghost"),
                "2026-06-20T10:00:00Z",
            ),
        ];

        // statuses.yaml order: backlog todo in-progress review done canceled
        let ids = |idx: usize| -> Vec<&str> {
            app.column_tasks(idx)
                .iter()
                .map(|t| t.task.id.as_str())
                .collect()
        };
        assert_eq!(ids(0), Vec::<&str>::new(), "backlog empty");
        assert_eq!(ids(1), vec!["a", "orphan"], "todo");
        assert_eq!(
            ids(2),
            vec!["c", "e"],
            "in-progress shares cards across workflows"
        );
        assert_eq!(ids(3), vec!["b"], "review");
        assert_eq!(ids(4), vec!["d"], "done");
        assert_eq!(
            ids(5),
            Vec::<&str>::new(),
            "canceled stays visible but empty"
        );
    }

    /// Every status declared in `statuses.yaml` gets a column even if
    /// no current task occupies it. The acceptance criterion behind
    /// "the layout doesn't shift when the last task leaves a column."
    #[test]
    fn unused_statuses_render_as_empty_columns() {
        let mut app = KanbanApp::new("demo");
        app.input.project_statuses = default_project_statuses();
        app.all_columns = app.compute_all_columns();
        app.tasks = vec![task_in_workflow(
            "only",
            Column::todo(),
            None,
            "2026-06-20T10:00:00Z",
        )];
        // Six columns from statuses.yaml — five are empty.
        assert_eq!(app.all_columns.len(), 6);
        let counts: Vec<usize> = (0..app.all_columns.len())
            .map(|i| app.column_tasks(i).len())
            .collect();
        assert_eq!(counts, vec![0, 1, 0, 0, 0, 0]);
    }

    /// `move_card_*` stays inside the task's owning workflow — a card
    /// in workflow `design-review` (which declares only backlog,
    /// in-progress, done) skips the columns its workflow doesn't have.
    /// `nav_right`, in contrast, walks every visible column.
    #[test]
    fn nav_right_walks_every_column_but_move_card_skips_workflow_gaps() {
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![
            default_workflow(),
            workflow_using("design-review", &["backlog", "in-progress", "done"]),
        ];
        app.input.project_statuses = default_project_statuses();
        app.all_columns = app.compute_all_columns();

        // nav_right walks all six columns and wraps at the end.
        app.selected_column = 5; // canceled
        app.nav_right();
        assert_eq!(
            app.selected_column, 0,
            "wraps from canceled back to backlog"
        );
        for expected in 1..=5 {
            app.nav_right();
            assert_eq!(app.selected_column, expected);
        }

        // Move-card respects the task's workflow. design-review declares
        // only backlog (0), in-progress (2), done (4) — so a card sitting
        // in `backlog` moves right to `in-progress` (skipping `todo`).
        let design_review = app
            .input
            .workflows
            .iter()
            .find(|w| w.name == "design-review")
            .unwrap();
        assert_eq!(
            app.adjacent_column_in_workflow("backlog", design_review, true, true),
            Some(2),
            "design-review skips todo on right"
        );
        assert_eq!(
            app.adjacent_column_in_workflow("done", design_review, true, true),
            Some(0),
            "wraps back to the workflow's first declared status"
        );
        assert_eq!(
            app.adjacent_column_in_workflow("backlog", design_review, false, true),
            Some(4),
            "wrap left from first → workflow's last status"
        );

        // The default workflow's adjacency walks every column (no gaps).
        let default = app.input.workflows.iter().find(|w| w.name == "default").unwrap();
        assert_eq!(
            app.adjacent_column_in_workflow("backlog", default, true, true),
            Some(1),
            "default → next column without skipping"
        );

        // Clamped adjacency (the popover's mode): interior moves match
        // the wrapping ones, but the workflow's first/last eligible
        // column has no adjacent in that direction.
        assert_eq!(
            app.adjacent_column_in_workflow("backlog", design_review, true, false),
            Some(2),
            "clamped interior move matches the wrapping one"
        );
        assert_eq!(
            app.adjacent_column_in_workflow("done", design_review, true, false),
            None,
            "clamped at the workflow's last eligible column"
        );
        assert_eq!(
            app.adjacent_column_in_workflow("backlog", design_review, false, false),
            None,
            "clamped at the workflow's first eligible column"
        );
    }

    /// A workflow with a single status has nowhere to move-card to,
    /// so the move-card helpers return `None` and the caller noops.
    #[test]
    fn adjacent_column_returns_none_for_singleton_workflow() {
        let solo = workflow_using("solo", &["in-progress"]);
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![solo.clone()];
        app.input.project_statuses = default_project_statuses();
        app.all_columns = app.compute_all_columns();
        assert_eq!(
            app.adjacent_column_in_workflow("in-progress", &solo, true, true),
            None
        );
        assert_eq!(
            app.adjacent_column_in_workflow("in-progress", &solo, false, true),
            None
        );
    }

    /// Two workflows render side-by-side over the shared, project-wide
    /// column set from `statuses.yaml`. Headers show the canonical
    /// status names; per-card workflow names surface so the user can
    /// tell which workflow each card belongs to. Columns themselves no
    /// longer carry a workflow subscript — they're project-wide.
    #[test]
    fn rendering_two_workflows_uses_shared_column_set_with_card_labels() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![
            default_workflow(),
            workflow_using("design-review", &["backlog", "in-progress", "done"]),
        ];
        app.input.project_statuses = default_project_statuses();
        app.all_columns = app.compute_all_columns();
        // Seed every non-Canceled column with at least one task so the
        // collapse-empty logic doesn't truncate their headers below the
        // length the assertions look for.
        app.tasks = vec![
            task_in_workflow("d-backlog", Column::backlog(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow("d-todo", Column::todo(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow("d-wip", Column::in_progress(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow("d-review", Column::review(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow("d-done", Column::done(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow(
                "dr-wip",
                Column::in_progress(),
                Some("design-review"),
                "2026-06-20T10:00:00Z",
            ),
            task_in_workflow(
                "dr-done",
                Column::done(),
                Some("design-review"),
                "2026-06-20T10:00:00Z",
            ),
        ];

        let backend = TestBackend::new(160, 18);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();

        let buf = term.backend().buffer().clone();
        let rendered: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect::<Vec<_>>()
            .join("\n");

        // Canonical headers paint from statuses.yaml. Canceled is empty
        // (no task) so it collapses to EMPTY_MIN_W — don't assert on it.
        assert!(rendered.contains("BACKLOG"), "BACKLOG missing:\n{rendered}");
        assert!(rendered.contains("TO DO"), "TO DO missing:\n{rendered}");
        assert!(rendered.contains("IN PROGRESS"), "IN PROGRESS missing");
        assert!(rendered.contains("REVIEW"), "REVIEW header missing");
        assert!(rendered.contains("DONE"), "DONE header missing");
        // Per-card workflow names appear on each card so the user can
        // tell which workflow a shared-column card came from.
        assert!(
            rendered.contains("default"),
            "default workflow card label missing:\n{rendered}"
        );
        assert!(
            rendered.contains("design-review") || rendered.contains("design-revi"),
            "design-review card label missing:\n{rendered}"
        );
    }

    /// The board (headers, cards, a selected card with its workflow badge,
    /// the filter chips), the open workflow dropdown, and the task popover
    /// are readable on a light terminal.
    #[test]
    fn renders_readable_in_light() {
        use ratatui::{backend::TestBackend, Terminal};
        use shelbi_app::theme::Appearance;
        let mut app = KanbanApp::new("demo");
        app.input.workspaces = vec!["alpha".into(), "bravo".into()];
        app.input.workflows = vec![
            default_workflow(),
            workflow_using("design-review", &["backlog", "in-progress", "done"]),
        ];
        app.input.project_statuses = default_project_statuses();
        app.all_columns = app.compute_all_columns();
        app.tasks = vec![
            task_in_workflow("d-backlog", Column::backlog(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow("d-todo", Column::todo(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow("d-wip", Column::in_progress(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow("d-review", Column::review(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow("d-done", Column::done(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow("dr-wip", Column::in_progress(), Some("design-review"), "2026-06-20T10:00:00Z"),
        ];
        app.selected_column = 2;
        app.selected_row = 0;
        app.status_line = "moved d-wip to In Progress".into();
        crate::theme::with_appearance(Appearance::Light, || {
            let draw = |app: &mut KanbanApp, name: &str| {
                let mut term = Terminal::new(TestBackend::new(160, 24)).unwrap();
                term.draw(|f| render_full(f, app, f.area())).unwrap();
                crate::theme::assert_light_readable(name, term.backend().buffer());
            };
            draw(&mut app, "kanban-board");
            app.open_workflow_dropdown();
            draw(&mut app, "kanban-workflow-dropdown");
            app.workflow_dropdown = None;
            app.open_popover();
            draw(&mut app, "kanban-popover");
        });
    }

    /// A full blank row separates consecutive cards in a column: the
    /// second card's hit rect starts one row below the first card's
    /// bottom (not flush against it), there's no leading gap above the
    /// first card, and a click landing on the gap row misses every card.
    #[test]
    fn cards_render_with_one_blank_row_between_them() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![default_workflow()];
        app.input.project_statuses = default_project_statuses();
        app.all_columns = app.compute_all_columns();
        // Two cards in the same (backlog) column — the gap only appears
        // between cards, so we need at least two.
        app.tasks = vec![
            task_in_workflow("t-one", Column::backlog(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow("t-two", Column::backlog(), None, "2026-06-20T10:00:00Z"),
        ];
        app.selected_column = 0;

        let backend = TestBackend::new(160, 20);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();

        let mut col0: Vec<&CardHit> = app
            .card_hits
            .iter()
            .filter(|h| h.col_idx == 0)
            .collect();
        col0.sort_by_key(|h| h.row_idx);
        assert_eq!(col0.len(), 2, "both backlog cards recorded a hit rect");
        let (first, second) = (col0[0], col0[1]);

        // One full blank row between the cards: the second card starts a
        // single row below the first card's bottom edge.
        assert_eq!(
            second.area.y,
            first.area.y + first.area.height + 1,
            "expected exactly one blank row between cards"
        );

        // The gap row belongs to no card.
        let gap_y = first.area.y + first.area.height;
        let x = first.area.x + 1;
        assert_eq!(
            app.card_at(x, gap_y),
            None,
            "click on the inter-card gap misses every card"
        );
        // Cards on either side of the gap still map to the right rows.
        assert_eq!(app.card_at(x, first.area.y), Some((0, 0)));
        assert_eq!(app.card_at(x, second.area.y), Some((0, 1)));
    }

    // ---- workflow filter -------------------------------------------------

    /// With `workflow_filter` set, `compute_all_columns` narrows the
    /// column set to just the statuses that workflow declares — still
    /// in `statuses.yaml` declared order (workflows cannot reorder).
    /// Clearing the filter restores the full project-wide column set.
    #[test]
    fn workflow_filter_narrows_columns_to_workflow_statuses() {
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![
            default_workflow(),
            workflow_using("design-review", &["backlog", "in-progress", "done"]),
        ];
        app.input.project_statuses = default_project_statuses();
        app.all_columns = app.compute_all_columns();
        assert_eq!(app.all_columns.len(), 6, "all six project statuses");

        app.workflow_filter = Some("design-review".into());
        app.all_columns = app.compute_all_columns();
        let ids: Vec<&str> = app
            .all_columns
            .iter()
            .map(|c| c.status_id.as_str())
            .collect();
        assert_eq!(
            ids,
            vec!["backlog", "in-progress", "done"],
            "narrowed to the workflow's statuses, in statuses.yaml order"
        );

        app.workflow_filter = None;
        app.all_columns = app.compute_all_columns();
        assert_eq!(app.all_columns.len(), 6, "clear restores full set");
    }

    /// A stale workflow filter (workflow no longer loaded) falls back
    /// to the full statuses.yaml column set so the board still paints.
    /// The filter itself isn't auto-cleared — the user can see the
    /// chip and dismiss it.
    #[test]
    fn workflow_filter_for_missing_workflow_falls_back_to_full_set() {
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![default_workflow()];
        app.input.project_statuses = default_project_statuses();
        app.workflow_filter = Some("removed".into());
        app.all_columns = app.compute_all_columns();
        assert_eq!(app.all_columns.len(), 6);
        assert_eq!(app.workflow_filter, Some("removed".into()));
    }

    /// `workflow_dropdown_options` lists All + every loaded workflow.
    /// Counts use the unfiltered tasks list (zero-count workflows
    /// still appear so the user can pick them).
    #[test]
    fn workflow_dropdown_options_lists_all_then_each_workflow() {
        let design = workflow("design-review", &[("Backlog", StatusCategory::Backlog)]);
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![default_workflow(), design];
        app.tasks = vec![
            task_in_workflow("a", Column::todo(), None, "2026-06-20T10:00:00Z"),
            task_in_workflow(
                "b",
                Column::backlog(),
                Some("design-review"),
                "2026-06-20T10:00:00Z",
            ),
        ];
        let opts = app.workflow_dropdown_options();
        assert_eq!(opts.len(), 3);
        assert!(opts[0].filter.is_none());
        assert_eq!(opts[0].count, 2);
        assert_eq!(opts[1].filter.as_deref(), Some("default"));
        assert_eq!(opts[1].count, 1);
        assert_eq!(opts[2].filter.as_deref(), Some("design-review"));
        assert_eq!(opts[2].count, 1);
    }

    /// Toggling the workflow dropdown is self-inverse, the same way
    /// the workspace dropdown is — the same key opens and closes it.
    #[test]
    fn toggle_workflow_dropdown_is_self_inverse() {
        let mut app = KanbanApp::new("demo");
        assert!(!app.workflow_dropdown_is_open());
        app.toggle_workflow_dropdown();
        assert!(app.workflow_dropdown_is_open());
        app.toggle_workflow_dropdown();
        assert!(!app.workflow_dropdown_is_open());
    }

    /// Default filter state on a fresh app is `None` — the "All
    /// workflows" view. Acceptance criterion: cycling starts from the
    /// unfiltered state.
    #[test]
    fn workflow_filter_defaults_to_all() {
        let app = KanbanApp::new("demo");
        assert!(app.workflow_filter.is_none(), "fresh app starts at All");
    }

    /// `cycle_workflow_filter` walks `None → workflows[0] →
    /// workflows[1] → ... → None`, in the order workflows are loaded.
    /// Wrapping past the last workflow returns to `None` so the user
    /// always reaches the unfiltered view exactly once per cycle.
    #[test]
    fn cycle_workflow_filter_walks_all_then_each_workflow_then_wraps() {
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![
            default_workflow(),
            workflow_using("design-review", &["backlog", "in-progress", "done"]),
        ];
        app.input.project_statuses = default_project_statuses();
        app.all_columns = app.compute_all_columns();
        assert!(app.workflow_filter.is_none(), "starts at All");

        app.cycle_workflow_filter();
        assert_eq!(app.workflow_filter.as_deref(), Some("default"));

        app.cycle_workflow_filter();
        assert_eq!(app.workflow_filter.as_deref(), Some("design-review"));

        app.cycle_workflow_filter();
        assert!(app.workflow_filter.is_none(), "wraps to All");

        // And cycles again from All — proves the wrap is stable.
        app.cycle_workflow_filter();
        assert_eq!(app.workflow_filter.as_deref(), Some("default"));
    }

    /// `cycle_workflow_filter` from a filter that targets a workflow
    /// no longer loaded jumps back to `None` rather than getting
    /// stuck — the user can always cycle out of a stale chip.
    #[test]
    fn cycle_workflow_filter_from_stale_filter_returns_to_all() {
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![default_workflow()];
        app.workflow_filter = Some("removed".into());
        app.cycle_workflow_filter();
        assert!(app.workflow_filter.is_none());
    }

    /// `cycle_workflow_filter` with no workflows loaded (the loader
    /// surfaced an error and `self.input.workflows` is empty) is a no-op so
    /// the keybinding can't panic.
    #[test]
    fn cycle_workflow_filter_no_workflows_loaded_is_noop() {
        let mut app = KanbanApp::new("demo");
        app.input.workflows = Vec::new();
        app.workflow_filter = None;
        app.cycle_workflow_filter();
        assert!(app.workflow_filter.is_none());
    }

    /// With a workflow filter active, `column_tasks` hides cards whose
    /// `workflow:` frontmatter doesn't match — even when their resolved
    /// status id matches a visible column. Two workflows that both
    /// declare `backlog` would otherwise share that column; the filter
    /// is what narrows the board to one workflow's cards.
    #[test]
    fn column_tasks_hides_other_workflow_cards_when_filter_set() {
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![
            default_workflow(),
            // design-review shares `backlog` with the default workflow.
            workflow_using("design-review", &["backlog", "in-progress", "done"]),
        ];
        app.input.project_statuses = default_project_statuses();
        app.workflow_filter = Some("design-review".into());
        app.all_columns = app.compute_all_columns();
        app.tasks = vec![
            // Default-workflow card in Backlog — design-review also has
            // a `backlog` column, so without the workflow check this
            // card would leak in.
            task_in_workflow(
                "default-card",
                Column::backlog(),
                None,
                "2026-06-20T10:00:00Z",
            ),
            // design-review card in Backlog — should be the only card
            // visible in the backlog column.
            task_in_workflow(
                "dr-card",
                Column::backlog(),
                Some("design-review"),
                "2026-06-20T10:00:00Z",
            ),
        ];

        let backlog_idx = app
            .all_columns
            .iter()
            .position(|c| c.status_id == "backlog")
            .expect("design-review declares backlog");
        let ids: Vec<&str> = app
            .column_tasks(backlog_idx)
            .iter()
            .map(|tf| tf.task.id.as_str())
            .collect();
        assert_eq!(
            ids,
            vec!["dr-card"],
            "default-workflow card must be hidden by the design-review filter"
        );
    }

    /// Empty columns still render under a single-workflow filter — the
    /// Phase 2 stable-layout decision. If design-review declares
    /// `backlog, in-progress, done` and only `in-progress` has cards,
    /// the other two columns still appear as empty headers.
    #[test]
    fn empty_columns_render_under_workflow_filter() {
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![
            default_workflow(),
            workflow_using("design-review", &["backlog", "in-progress", "done"]),
        ];
        app.input.project_statuses = default_project_statuses();
        app.workflow_filter = Some("design-review".into());
        app.all_columns = app.compute_all_columns();
        app.tasks = vec![task_in_workflow(
            "dr",
            Column::in_progress(),
            Some("design-review"),
            "2026-06-20T10:00:00Z",
        )];

        let ids: Vec<&str> = app
            .all_columns
            .iter()
            .map(|c| c.status_id.as_str())
            .collect();
        assert_eq!(
            ids,
            vec!["backlog", "in-progress", "done"],
            "all three of the filtered workflow's statuses paint"
        );
        let counts: Vec<usize> = (0..app.all_columns.len())
            .map(|i| app.column_tasks(i).len())
            .collect();
        assert_eq!(
            counts,
            vec![0, 1, 0],
            "empty columns persist alongside the populated one"
        );
    }

    /// Filter state is in-memory only — `apply_workflow_filter` must
    /// not touch `state.json`. Acceptance criterion: filter resets on
    /// `shelbi reload` (the orchestrator-side relaunch path), so it
    /// can't be written to the cross-session state file.
    #[test]
    fn apply_workflow_filter_does_not_write_state_json() {
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let tmp = std::env::temp_dir().join(format!(
            "shelbi-kanban-workflow-filter-noop-persist-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        std::env::set_var("SHELBI_HOME", &tmp);
        // Project dir must exist for `read_state` not to error, but
        // the state.json itself shouldn't be created by setting the
        // filter — that's the contract under test.
        let proj_dir = tmp.join("projects").join("demo");
        std::fs::create_dir_all(&proj_dir).unwrap();

        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![
            default_workflow(),
            workflow_using("design-review", &["backlog", "in-progress", "done"]),
        ];
        app.input.project_statuses = default_project_statuses();
        app.cycle_workflow_filter();
        assert_eq!(app.workflow_filter.as_deref(), Some("default"));

        let state_file = proj_dir.join("state.json");
        assert!(
            !state_file.exists(),
            "workflow filter must NOT be persisted; state.json should not be created"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    // ---- collapse-empty + horizontal scroll ------------------------------

    /// `compute_column_widths` collapses empty columns to a fixed
    /// minimum and gives the slack to the non-empty ones. With a
    /// single non-empty column out of six, it should grow well past
    /// the others.
    #[test]
    fn compute_column_widths_collapses_empty_and_grows_non_empty() {
        let cols = kanban_columns_from(&default_project_statuses(), None);
        // 5 collapsed columns, 1 expanded.
        let collapsed = vec![true, true, false, true, true, true];
        let widths = compute_column_widths(&cols, &collapsed, 0, 100);
        assert_eq!(widths.len(), 6);
        for (i, w) in &widths {
            if collapsed[*i] {
                assert_eq!(
                    *w, COLLAPSED_MIN_W,
                    "collapsed column {i} should stay at min"
                );
            } else {
                assert!(
                    *w > NONEMPTY_MIN_W,
                    "expanded column {i} should grow beyond min, got {w}"
                );
            }
        }
        // Total width matches the area exactly — no gap on the right.
        let total: u16 = widths.iter().map(|(_, w)| *w).sum();
        assert_eq!(total, 100);
    }

    /// When the minimum widths overflow the available area,
    /// `compute_column_widths` drops trailing columns from the visible
    /// window so the remaining ones fit. `scroll` then walks the
    /// window forward. Synthesizes a 10-status `statuses.yaml` so the
    /// minimum total (10 × 14 = 140) overflows the 80-cell area.
    #[test]
    fn compute_column_widths_drops_overflow_and_scrolls() {
        let ps = shelbi_core::ProjectStatuses {
            managed_by: None,
            statuses: (0..10)
                .map(|i| shelbi_core::ProjectStatus {
                    id: format!("s{i}"),
                    name: format!("Status{i}"),
                    category: StatusCategory::Active,
                    external_id: None,
                })
                .collect(),
        };
        let cols = kanban_columns_from(&ps, None);
        let collapsed = vec![false; cols.len()];

        let widths = compute_column_widths(&cols, &collapsed, 0, 80);
        assert!(widths.len() < cols.len(), "should drop trailing cols");
        assert_eq!(widths[0].0, 0, "starts at scroll=0");

        // Scrolling reveals later columns at the cost of earlier ones.
        let widths = compute_column_widths(&cols, &collapsed, 4, 80);
        assert_eq!(widths[0].0, 4, "starts at scroll=4");
        assert!(
            widths.iter().map(|(_, w)| *w).sum::<u16>() <= 80,
            "respects area width"
        );
    }

    /// Full render with a workflow filter applied: only the statuses
    /// the filtered workflow declares paint (in `statuses.yaml` order),
    /// and the workflow chip shows the active filter. The workspace
    /// chip stays in place beside it.
    #[test]
    fn rendering_workflow_filter_narrows_visible_columns() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = KanbanApp::new("demo");
        app.input.workflows = vec![
            default_workflow(),
            workflow_using("design-review", &["backlog", "in-progress", "done"]),
        ];
        app.input.project_statuses = default_project_statuses();
        app.workflow_filter = Some("design-review".into());
        app.all_columns = app.compute_all_columns();
        app.tasks = vec![
            // A default-workflow card in Todo — filtered out because
            // design-review doesn't declare `todo`.
            task_in_workflow("d1", Column::todo(), None, "2026-06-20T10:00:00Z"),
            // A design-review card in InProgress — should paint.
            task_in_workflow(
                "dr1",
                Column::in_progress(),
                Some("design-review"),
                "2026-06-20T10:00:00Z",
            ),
        ];

        let backend = TestBackend::new(120, 14);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();

        let buf = term.backend().buffer().clone();
        let rendered: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect::<Vec<_>>()
            .join("\n");

        // Filter chip shows the active filter; only design-review's
        // statuses render. The unselected `TO DO` and `REVIEW` columns
        // must not appear — that's the proof the filter narrowed.
        assert!(
            rendered.contains("Workflow: design-review ▾"),
            "workflow chip missing or wrong:\n{rendered}"
        );
        assert!(
            rendered.contains("IN PROGRESS"),
            "IN PROGRESS column missing"
        );
        // TO DO is a project-wide column with the legacy uppercase label —
        // never paints under the design-review filter (design-review
        // doesn't declare `todo`).
        assert!(
            !rendered.contains("TO DO"),
            "TO DO leaked into filtered view:\n{rendered}"
        );
        assert!(
            !rendered.contains("REVIEW"),
            "REVIEW leaked into filtered view:\n{rendered}"
        );
        // dr1 should render in design-review's `in-progress` column.
        assert!(rendered.contains("dr1"), "filtered card missing");
    }

    /// `ensure_selected_visible` advances `column_scroll` when the
    /// selection falls past the visible window, and pulls it back to
    /// the selection when scrolled too far right. Uses a synthesized
    /// 10-status catalogue and forces every column into the explicit
    /// `Expanded` override so the minimum width (14 × 10 = 140)
    /// overflows the 60-cell area we measure against — without the
    /// overrides each empty column would auto-collapse to its
    /// 3-cell strip and the whole row would fit.
    #[test]
    fn ensure_selected_visible_keeps_selection_in_view() {
        let ps = shelbi_core::ProjectStatuses {
            managed_by: None,
            statuses: (0..10)
                .map(|i| shelbi_core::ProjectStatus {
                    id: format!("s{i}"),
                    name: format!("Status{i}"),
                    category: StatusCategory::Active,
                    external_id: None,
                })
                .collect(),
        };
        let mut app = KanbanApp::new("demo");
        app.input.project_statuses = ps;
        app.all_columns = kanban_columns_from(&app.input.project_statuses, None);
        // Force every synthesized column into the explicit-expanded
        // state. Using `kanban_column_override_key` keeps this in
        // lock-step with the production override path.
        app.input.column_overrides = (0..app.all_columns.len())
            .map(|i| {
                (
                    shelbi_state::kanban_column_override_key("default", &format!("s{i}")),
                    KanbanColumnOverride::Expanded,
                )
            })
            .collect();

        // Select a column that won't fit at scroll=0 in 60 cells.
        app.selected_column = 7;
        app.column_scroll = 0;
        app.ensure_selected_visible(60);
        assert!(app.column_scroll > 0, "should scroll right");

        // Scroll back: selection at 1 with scroll at 5 → scroll snaps
        // back to 1.
        app.selected_column = 1;
        app.column_scroll = 5;
        app.ensure_selected_visible(60);
        assert!(app.column_scroll <= 1, "should snap back left");
    }

    // ---- Per-card workflow indicator -------------------------------------

    /// Read a line's plain text — used to assert indicator content
    /// independently of the styling spans.
    fn line_text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn task_with_params(
        id: &str,
        workflow: Option<&str>,
        params: &[(&str, &str)],
    ) -> shelbi_core::Issue {
        shelbi_core::Issue {
            id: id.into(),
            title: id.into(),
            column: Column::todo(),
            priority: 0,
            assigned_to: None,
            workflow: workflow.map(|s| s.to_string()),
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            params: params
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).into()))
                .collect(),
        }
    }

    fn workflow_with_git(name: &str, base_branch: Option<&str>) -> Workflow {
        Workflow {
            name: name.into(),
            description: None,
            produces: None,
            requires: Vec::new(),
            statuses: vec![shelbi_core::WorkflowStatus {
                id: "todo".into(),
                name: "Todo".into(),
                category: StatusCategory::Ready,
                owner: shelbi_core::Owner::Agent,
                agent: Some("orchestrator".into()),
                tags: Vec::new(),
            }],
            initial_status: None,
            transitions: None,
            // Keep the helper valid for templated bases: declare whatever
            // `{{var}}`s the base branch references as required fields.
            required_params: base_branch
                .map(shelbi_core::extract_placeholders)
                .unwrap_or_default(),
            git: base_branch.map(|b| shelbi_core::GitConfig {
                base_branch: Some(b.into()),
                merge_strategy: shelbi_core::MergeStrategy::Squash,
                ..Default::default()
            }),
            zen: None,
            review: None,
            default_estimate: None,
            tracked: true,
        }
    }

    /// Single-workflow project, default workflow, no branch → the meta
    /// line stays blank (badge hidden because the header already implies
    /// the sole workflow, no branch to surface). Avoids forcing a
    /// redundant "default" badge onto every card in projects that haven't
    /// adopted workflows.
    #[test]
    fn card_meta_line_blank_for_default_only() {
        let task = task_with_params("t", None, &[]);
        let workflows = vec![default_workflow()];
        let line = card_meta_line(&task, None, &shelbi_state::IssueHome::Local, &workflows, "default", false, 40);
        assert_eq!(line_text(&line), "");
    }

    /// Multi-workflow board, default-workflow task → the workflow badge
    /// surfaces (space-padded) so the user can distinguish "default"
    /// cards from cards belonging to other workflows on the same screen.
    /// On a shared remote tracker a card that isn't the user's leads its meta
    /// line with whose it is; the user's own card shows no mark.
    #[test]
    fn card_meta_line_marks_cards_that_are_not_the_users() {
        let task = task_with_params("t", None, &[]);
        let workflows = vec![default_workflow()];
        let theirs = TrackerOwner::Other(vec!["alice".into()]);
        let line = card_meta_line(&task, Some(&theirs), &shelbi_state::IssueHome::Local, &workflows, "default", false, 40);
        assert_eq!(line_text(&line), "@alice");
        let line =
            card_meta_line(&task, Some(&TrackerOwner::Unassigned), &shelbi_state::IssueHome::Local, &workflows, "default", false, 40);
        assert_eq!(line_text(&line), "unassigned");
        let line =
            card_meta_line(&task, Some(&TrackerOwner::ClaimOnStart), &shelbi_state::IssueHome::Local, &workflows, "default", false, 40);
        assert_eq!(line_text(&line), "claim on start");
        let line = card_meta_line(&task, Some(&TrackerOwner::Me), &shelbi_state::IssueHome::Local, &workflows, "default", false, 40);
        assert_eq!(line_text(&line), "");
    }

    /// A tracked card shows the tracker's mark and identifier before the
    /// workflow; a local card is drawn as it always was (U5).
    #[test]
    fn card_meta_line_marks_tracked_cards_only() {
        let task = task_with_params("t", None, &[]);
        let workflows = vec![default_workflow()];
        let linear = shelbi_state::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Linear,
            identifier: Some("ENG-482".into()),
            url: None,
            rank: None,
        };
        let line = card_meta_line(&task, None, &linear, &workflows, "default", true, 40);
        assert_eq!(line_text(&line), "◆ ENG-482  default ");
        let theirs = TrackerOwner::Other(vec!["sam".into()]);
        let line = card_meta_line(&task, Some(&theirs), &linear, &workflows, "default", false, 40);
        assert_eq!(line_text(&line), "@sam ◆ ENG-482");
        let github = shelbi_state::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Github,
            identifier: Some("#123".into()),
            url: None,
            rank: None,
        };
        let line = card_meta_line(&task, None, &github, &workflows, "default", false, 40);
        assert_eq!(line_text(&line), "● #123");
        let line = card_meta_line(&task, None, &shelbi_state::IssueHome::Local, &workflows, "default", true, 40);
        assert_eq!(line_text(&line), " default ");
    }

    #[test]
    fn card_meta_line_shows_default_badge_when_multiple_workflows() {
        let task = task_with_params("t", None, &[]);
        let workflows = vec![default_workflow(), workflow_with_git("feature-task", None)];
        let line = card_meta_line(&task, None, &shelbi_state::IssueHome::Local, &workflows, "default", true, 40);
        assert_eq!(line_text(&line), " default ");
    }

    /// Custom workflow with no `git:` block and no task branch → just the
    /// badge. Nothing to resolve.
    #[test]
    fn card_meta_line_shows_workflow_badge_without_git_block() {
        let task = task_with_params("t", Some("design-review"), &[]);
        let workflows = vec![default_workflow(), workflow_with_git("design-review", None)];
        let line = card_meta_line(&task, None, &shelbi_state::IssueHome::Local, &workflows, "design-review", true, 40);
        assert_eq!(line_text(&line), " design-review ");
    }

    /// Resolved placeholder: `base_branch: feature/{{feature}}` + the
    /// task carrying `feature: auth-rewrite` renders as the badge plus
    /// `⎇ feature/auth-rewrite`. Headline case — workflow badge +
    /// resolved branch on one line.
    #[test]
    fn card_meta_line_appends_resolved_branch() {
        let task = task_with_params("t", Some("feature-task"), &[("feature", "auth-rewrite")]);
        let workflows = vec![workflow_with_git(
            "feature-task",
            Some("feature/{{feature}}"),
        )];
        let line = card_meta_line(&task, None, &shelbi_state::IssueHome::Local, &workflows, "feature-task", true, 60);
        // Two spaces between badge and branch: the badge's own trailing
        // padding (bg-filled) plus a plain separator space.
        assert_eq!(line_text(&line), " feature-task  ⎇ feature/auth-rewrite");
    }

    /// When the column header already implies the workflow (single
    /// workflow visible, so `show_workflow_name=false`), the meta line
    /// drops the badge but keeps `⎇ branch` — the only per-task signal
    /// worth carrying.
    #[test]
    fn card_meta_line_omits_badge_but_keeps_branch_when_filtered() {
        let task = task_with_params("t", Some("feature-task"), &[("feature", "dashboard-v2")]);
        let workflows = vec![workflow_with_git(
            "feature-task",
            Some("feature/{{feature}}"),
        )];
        let line = card_meta_line(&task, None, &shelbi_state::IssueHome::Local, &workflows, "feature-task", false, 60);
        assert_eq!(line_text(&line), "⎇ feature/dashboard-v2");
    }

    /// The task's own `branch` (once the orchestrator has cut it) wins
    /// over the workflow's base-branch template — it's the working branch
    /// the card is actually operating on.
    #[test]
    fn card_meta_line_prefers_task_branch_over_template() {
        let mut task = task_with_params("t", Some("feature-task"), &[("feature", "auth")]);
        task.branch = Some("shelbi/t".into());
        let workflows = vec![workflow_with_git(
            "feature-task",
            Some("feature/{{feature}}"),
        )];
        let line = card_meta_line(&task, None, &shelbi_state::IssueHome::Local, &workflows, "feature-task", false, 60);
        assert_eq!(line_text(&line), "⎇ shelbi/t");
    }

    /// A `base_branch` without any placeholder (e.g. `main`) carries no
    /// per-task info and the task has no branch of its own, so the branch
    /// is suppressed. Falls through to the badge (when shown) or blank.
    #[test]
    fn card_meta_line_skips_non_templated_branch() {
        let task = task_with_params("t", Some("feature-release"), &[]);
        let workflows = vec![workflow_with_git("feature-release", Some("main"))];
        // Show badge path: drop the branch, keep the badge.
        let with_name = card_meta_line(&task, None, &shelbi_state::IssueHome::Local, &workflows, "feature-release", true, 60);
        assert_eq!(line_text(&with_name), " feature-release ");
        // No badge path: nothing left worth showing → blank.
        let without_name = card_meta_line(&task, None, &shelbi_state::IssueHome::Local, &workflows, "feature-release", false, 60);
        assert_eq!(line_text(&without_name), "");
    }

    /// Missing param keeps the placeholder unresolved. Rather than
    /// surface a half-substituted `feature/{{feature}}` (which would
    /// mislead at a glance), the meta line drops the branch and shows
    /// just the badge (or blank when the column header already names the
    /// workflow). The popover stays responsible for surfacing the
    /// actionable error.
    #[test]
    fn card_meta_line_hides_branch_when_param_missing() {
        let task = task_with_params("t", Some("feature-task"), &[]);
        let workflows = vec![workflow_with_git(
            "feature-task",
            Some("feature/{{feature}}"),
        )];
        let with_name = card_meta_line(&task, None, &shelbi_state::IssueHome::Local, &workflows, "feature-task", true, 60);
        assert_eq!(line_text(&with_name), " feature-task ");
        let without_name = card_meta_line(&task, None, &shelbi_state::IssueHome::Local, &workflows, "feature-task", false, 60);
        assert_eq!(line_text(&without_name), "");
    }

    /// `max_text` clips the meta line with an ellipsis, matching how the
    /// title is truncated so narrow columns don't push spans past the
    /// card's right gutter. The badge keeps its full width; the branch
    /// takes whatever remains.
    #[test]
    fn card_meta_line_truncates_to_max_text() {
        let task = task_with_params(
            "t",
            Some("feature-task"),
            &[(
                "feature",
                "very-long-feature-name-that-exceeds-the-cell-width",
            )],
        );
        let workflows = vec![workflow_with_git(
            "feature-task",
            Some("feature/{{feature}}"),
        )];
        let line = card_meta_line(&task, None, &shelbi_state::IssueHome::Local, &workflows, "feature-task", true, 20);
        let text = line_text(&line);
        assert!(text.chars().count() <= 20, "overflows width: {text:?}");
        assert!(text.ends_with('…'), "should end with ellipsis: {text:?}");
        assert!(
            text.starts_with(" feature-task "),
            "kept the leading workflow badge: {text:?}"
        );
    }

    /// `wrap_title_two_lines` keeps a short title on one line (2-row
    /// card), word-wraps a long title at the last space that fits, and
    /// truncates an over-long second line with `…`. A first token wider
    /// than the column hard-wraps mid-word.
    #[test]
    fn wrap_title_two_lines_behaviour() {
        // Fits → single line.
        assert_eq!(
            wrap_title_two_lines("short title", 20),
            ("short title".to_string(), None)
        );
        // Word-wrap at the last fitting space.
        assert_eq!(
            wrap_title_two_lines("one two three four five", 12),
            ("one two".to_string(), Some("three four …".to_string()))
        );
        // First token longer than the width → hard wrap.
        assert_eq!(
            wrap_title_two_lines("supercalifragilistic done", 10),
            ("supercalif".to_string(), Some("ragilisti…".to_string()))
        );
    }

    // ---- column collapse / expand ----------------------------------------

    /// `ColumnExpansion::Auto` defers to task count: empty collapses,
    /// non-empty expands. Explicit states win regardless.
    #[test]
    fn column_expansion_auto_resolves_against_count() {
        assert!(ColumnExpansion::Auto.is_collapsed(0));
        assert!(!ColumnExpansion::Auto.is_collapsed(1));
        assert!(ColumnExpansion::Collapsed.is_collapsed(0));
        assert!(ColumnExpansion::Collapsed.is_collapsed(99));
        assert!(!ColumnExpansion::Expanded.is_collapsed(0));
        assert!(!ColumnExpansion::Expanded.is_collapsed(99));
    }

    /// A fresh KanbanApp has no overrides → every column resolves to
    /// `Auto`. Empty columns are collapsed-by-rendering; non-empty
    /// expand.
    #[test]
    fn fresh_app_columns_are_auto_and_collapse_on_empty() {
        let mut app = KanbanApp::new("demo");
        // Backlog (idx 0) is empty; Todo (idx 1) has one card.
        app.tasks = vec![task_file("a", Column::todo(), 0, "2026-06-20T10:00:00Z")];
        assert_eq!(app.column_expansion(0), ColumnExpansion::Auto);
        assert!(app.is_column_collapsed(0), "empty Backlog auto-collapses");
        assert!(!app.is_column_collapsed(1), "non-empty Todo auto-expands");
    }

    /// Clicking an empty (auto-collapsed) column promotes it to
    /// `Explicit Expanded`; clicking again promotes it to `Explicit
    /// Collapsed`. The state never silently slides back to `Auto` —
    /// each click alternates between the two explicit states.
    #[test]
    fn toggle_column_alternates_explicit_states() {
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-tui-toggle-column-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let mut app = KanbanApp::new("demo");
        // Backlog (idx 0) starts empty → Auto → collapsed.
        assert!(app.is_column_collapsed(0));
        // Click → explicit expanded.
        app.toggle_column(0);
        assert_eq!(app.column_expansion(0), ColumnExpansion::Expanded);
        assert!(!app.is_column_collapsed(0));
        // Click again → explicit collapsed.
        app.toggle_column(0);
        assert_eq!(app.column_expansion(0), ColumnExpansion::Collapsed);
        assert!(app.is_column_collapsed(0));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// An explicit-collapsed override on a non-empty column survives
    /// a fresh KanbanApp (i.e. a shelbi restart): writing the override
    /// through `toggle_column` then rebuilding the app and calling
    /// `refresh` rehydrates the same state.
    #[test]
    fn explicit_overrides_persist_across_app_restart() {
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-tui-column-override-persist-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        // First app: collapse a non-empty column explicitly.
        let mut app = KanbanApp::new("demo");
        app.tasks = vec![task_file("a", Column::todo(), 0, "2026-06-20T10:00:00Z")];
        assert!(
            !app.is_column_collapsed(1),
            "non-empty Todo expands by default"
        );
        app.toggle_column(1);
        assert_eq!(app.column_expansion(1), ColumnExpansion::Collapsed);

        // Second app: refresh hydrates the override from disk.
        let mut app2 = KanbanApp::new("demo");
        app2.refresh();
        assert_eq!(
            app2.column_expansion(1),
            ColumnExpansion::Collapsed,
            "explicit collapse must survive a fresh app",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// All-view column overrides are scoped to the project's configured
    /// default workflow, not the literal legacy `default` workflow. When
    /// those keys diverge, a refresh must reload the just-written override
    /// instead of falling back to Auto.
    #[test]
    fn all_view_toggle_uses_project_default_workflow_key() {
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-tui-default-workflow-column-override-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let project = shelbi_core::Project { session: Default::default(),
            name: "demo".into(),
            label: None,
            display_name: None,
            repo: "git@example:demo.git".into(),
            default_branch: "main".into(),
            default_workflow: Some("app".into()),
            config_mode: None,
            git: shelbi_core::GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
            machines: vec![shelbi_core::Machine {
                name: "hub".into(),
                kind: shelbi_core::MachineKind::Local,
                work_dir: "/tmp/demo".into(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: shelbi_core::OrchestratorSpec::new("claude"),
            agent_runners: {
                let mut m = std::collections::BTreeMap::new();
                m.insert(
                    "claude".into(),
                    shelbi_core::AgentRunnerSpec {
                        command: "claude".into(),
                        flags: vec![],
                        prompt_injection: None,
                        dialog_signatures: vec![],
                        integration: None,
                    },
                );
                m
            },
            editor: None,
            github_url: None,
            workspaces: Vec::new(),
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: shelbi_core::ZenConfig::default(),
            heartbeat: shelbi_core::HeartbeatConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
        };
        shelbi_state::save_project(&project).unwrap();
        shelbi_state::scaffold_project_statuses("demo").unwrap();
        let workflows_dir = shelbi_state::project_dir("demo").unwrap().join("workflows");
        std::fs::create_dir_all(&workflows_dir).unwrap();
        let app_workflow = shelbi_core::scaffold::default_workflow_yaml()
            .unwrap()
            .replacen("name: default", "name: app", 1);
        std::fs::write(workflows_dir.join("app.yaml"), app_workflow).unwrap();
        let loaded = shelbi_state::load_project("demo").unwrap();
        assert_eq!(loaded.default_workflow_name(), "app");

        let mut app = KanbanApp::new("demo");
        app.refresh();
        assert_eq!(app.input.default_workflow_name, "app");
        assert!(app.workflow_filter.is_none(), "precondition: All view");
        assert!(app.is_column_collapsed(0), "empty Backlog auto-collapses");

        app.toggle_column(0);
        assert_eq!(app.column_expansion(0), ColumnExpansion::Expanded);

        app.refresh();
        assert_eq!(app.input.default_workflow_name, "app");
        assert_eq!(
            app.column_expansion(0),
            ColumnExpansion::Expanded,
            "All-view override should reload from app:<status>, not default:<status>",
        );
        assert!(!app.is_column_collapsed(0));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// When a task lands in an explicitly-collapsed column the override
    /// stays — only the `(N)` count surfaces the change. The
    /// acceptance criterion: a non-empty + explicitly-collapsed column
    /// must not auto-expand just because a card showed up.
    #[test]
    fn explicit_collapse_persists_when_tasks_arrive() {
        let _g = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-tui-explicit-collapse-arrival-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let mut app = KanbanApp::new("demo");
        // Empty board → Backlog auto-collapses. Promote to explicit
        // collapsed (one toggle goes auto→expanded, second goes to
        // explicit collapsed).
        app.toggle_column(0);
        app.toggle_column(0);
        assert_eq!(app.column_expansion(0), ColumnExpansion::Collapsed);

        // Issue lands in the column — override stands, count updates.
        app.tasks = vec![task_file("a", Column::backlog(), 0, "2026-06-20T10:00:00Z")];
        assert!(
            app.is_column_collapsed(0),
            "explicit-collapsed must persist after a task arrives",
        );
        assert_eq!(app.column_tasks(0).len(), 1, "count surfaces the new task");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Full-frame render confirms a collapsed column paints its label
    /// one character per row, preserves the space in `IN PROGRESS` as
    /// a blank row, and writes the `(N)` count below the strip. The
    /// label's first glyph must land on the column's top row so it
    /// lines up with the header row of expanded neighbours.
    #[test]
    fn rendering_empty_column_uses_rotated_label_with_count() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = KanbanApp::new("demo");
        // Seed a single Backlog card so the Backlog column expands —
        // we want a NON-Backlog empty column to verify the strip.
        app.tasks = vec![task_file(
            "seed",
            Column::backlog(),
            0,
            "2026-06-20T10:00:00Z",
        )];

        let backend = TestBackend::new(120, 20);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();

        let buf = term.backend().buffer().clone();
        // Find the column slot for "in-progress" — it's empty so
        // auto-collapses. Walk down the centre of its slot and confirm
        // the letters of "IN PROGRESS" paint top-down (with a blank
        // row for the space).
        let in_progress_idx = app
            .all_columns
            .iter()
            .position(|c| c.status_id == "in-progress")
            .expect("default catalogue declares in-progress");
        let header_hit = app
            .header_hits
            .iter()
            .find(|h| h.col_idx == in_progress_idx)
            .expect("collapsed in-progress column registered a header hit");
        let col_area = header_hit.area;
        let glyph_x = col_area.x + col_area.width / 2;

        let glyphs: Vec<String> = (col_area.y..col_area.y + col_area.height)
            .map(|y| buf[(glyph_x, y)].symbol().to_string())
            .collect();
        let joined: String = glyphs.join("");
        // Label is anchored to the top — the first row must hold the
        // leading glyph of the label, not a blank.
        assert_eq!(
            glyphs[0], "I",
            "collapsed label must start on the column's top row, got {glyphs:?}"
        );
        // The count `(N)` paints horizontally, so only the leading
        // `(` falls on the centre column. Expect the rotated label
        // followed by the count line's leading paren.
        let trimmed = joined.trim_end_matches(|c: char| c.is_whitespace());
        assert!(
            trimmed.starts_with("IN PROGRESS"),
            "expected leading rotated label, got centre column: {trimmed:?}"
        );
    }

    /// Collapsed and expanded columns must share the same header row:
    /// the rotated label's first glyph and the expanded column's
    /// header text both paint at `area.y` of the columns band, so the
    /// board reads as a single aligned row of headers.
    #[test]
    fn collapsed_and_expanded_columns_share_header_row() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = KanbanApp::new("demo");
        // One Backlog task → Backlog expands. Every other status is
        // empty → auto-collapses to a strip.
        app.tasks = vec![task_file(
            "seed",
            Column::backlog(),
            0,
            "2026-06-20T10:00:00Z",
        )];

        let backend = TestBackend::new(120, 20);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| render_full(f, &mut app, f.area())).unwrap();

        // Every header hit's first row should agree — collapsed strips
        // and expanded banners both anchor at the top of their slot.
        let header_top_rows: Vec<u16> = app.header_hits.iter().map(|h| h.area.y).collect();
        assert!(
            header_top_rows.windows(2).all(|w| w[0] == w[1]),
            "header hit rects sit on different top rows: {header_top_rows:?}"
        );
        let header_y = header_top_rows[0];

        let buf = term.backend().buffer().clone();
        // Backlog column (expanded) — its first non-blank glyph on the
        // header row should be the `B` in `BACKLOG`.
        let backlog_idx = app
            .all_columns
            .iter()
            .position(|c| c.status_id == "backlog")
            .expect("default catalogue declares backlog");
        let backlog_hit = app
            .header_hits
            .iter()
            .find(|h| h.col_idx == backlog_idx)
            .expect("backlog header registered a hit");
        let backlog_row: String = (backlog_hit.area.x..backlog_hit.area.x + backlog_hit.area.width)
            .map(|x| buf[(x, header_y)].symbol().to_string())
            .collect();
        assert!(
            backlog_row.trim_start().starts_with("BACKLOG"),
            "expanded header row should hold 'BACKLOG': {backlog_row:?}"
        );

        // A collapsed column — pick `in-progress`, whose rotated label
        // starts with `I`. The first row of its strip must hold that
        // glyph (no leading blank from centering).
        let collapsed_idx = app
            .all_columns
            .iter()
            .position(|c| c.status_id == "in-progress")
            .expect("default catalogue declares in-progress");
        let collapsed_hit = app
            .header_hits
            .iter()
            .find(|h| h.col_idx == collapsed_idx)
            .expect("in-progress header registered a hit");
        let glyph_x = collapsed_hit.area.x + collapsed_hit.area.width / 2;
        assert_eq!(
            buf[(glyph_x, header_y)].symbol(),
            "I",
            "collapsed label's first glyph must sit on the shared header row",
        );
    }

    /// `header_at` resolves a click within a recorded header rect to
    /// the right column index, and misses outside it.
    #[test]
    fn header_at_resolves_clicks_to_column() {
        let mut app = KanbanApp::new("demo");
        app.header_hits = vec![
            HeaderHit {
                area: Rect {
                    x: 0,
                    y: 1,
                    width: 20,
                    height: 1,
                },
                col_idx: 0,
            },
            HeaderHit {
                area: Rect {
                    x: 20,
                    y: 1,
                    width: 20,
                    height: 1,
                },
                col_idx: 1,
            },
            // A collapsed column registers its whole vertical strip.
            HeaderHit {
                area: Rect {
                    x: 40,
                    y: 1,
                    width: 3,
                    height: 12,
                },
                col_idx: 2,
            },
        ];
        assert_eq!(app.header_at(5, 1), Some(0));
        assert_eq!(app.header_at(25, 1), Some(1));
        assert_eq!(app.header_at(41, 8), Some(2));
        assert_eq!(app.header_at(41, 14), None, "below the strip");
        assert_eq!(app.header_at(50, 1), None, "right of every header");
    }

    /// Card hit-testing treats column headers as reserved space even
    /// when a stale or overlapping card rectangle also covers the same
    /// cell. The mouse handler checks headers first, and this keeps the
    /// lower-level card path from re-handling that same click.
    #[test]
    fn card_at_ignores_points_inside_header_hits() {
        let mut app = KanbanApp::new("demo");
        app.header_hits = vec![HeaderHit {
            area: Rect {
                x: 0,
                y: 1,
                width: 20,
                height: 1,
            },
            col_idx: 0,
        }];
        app.card_hits = vec![CardHit {
            area: Rect {
                x: 0,
                y: 1,
                width: 20,
                height: 3,
            },
            col_idx: 0,
            row_idx: 0,
        }];

        assert_eq!(app.card_at(5, 1), None, "header wins overlap");
        assert_eq!(app.card_at(5, 2), Some((0, 0)), "card body still hits");
    }

    /// Per-task overlay reads from the **owning workflow**, not
    /// `statuses.yaml`. Two workflows declare the same status id; each
    /// resolves its task's branch template against the owning
    /// workflow's `git:` block, so two cards in the same column can
    /// render two different resolved branches. The acceptance criterion
    /// behind "Per-task overlays read from the owning workflow."
    #[test]
    fn card_meta_line_reads_owning_workflow_not_statuses_yml() {
        let frontend = workflow_with_git("frontend", Some("feature/fe-{{feature}}"));
        let backend = workflow_with_git("backend", Some("feature/be-{{feature}}"));
        let workflows = vec![frontend, backend];

        let fe_task = task_with_params("a", Some("frontend"), &[("feature", "login")]);
        let be_task = task_with_params("b", Some("backend"), &[("feature", "login")]);

        // Both tasks live in the same project-wide `Todo` status, but
        // each resolves against its OWN workflow's `git:` template.
        let fe_line = card_meta_line(&fe_task, None, &shelbi_state::IssueHome::Local, &workflows, "frontend", true, 60);
        let be_line = card_meta_line(&be_task, None, &shelbi_state::IssueHome::Local, &workflows, "backend", true, 60);
        assert_eq!(line_text(&fe_line), " frontend  ⎇ feature/fe-login");
        assert_eq!(line_text(&be_line), " backend  ⎇ feature/be-login");
    }
}
