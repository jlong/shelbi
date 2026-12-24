//! The issues board's client state, with no gpui in it.
//!
//! [`BoardState`] is what the desktop board *is* between frames: the board
//! input folded from the refreshers, the filters, the selection, which overlay
//! is open, and the in-flight / refused mutations per card. Everything the
//! board decides comes from `shelbi_app` ([`IssuesModel::build`],
//! [`shelbi_app::board`]); this type only holds client state and maps keys to
//! [`Intent`]s. The gpui view ([`super::issues`]) renders it and carries out the
//! intents, so the keyboard-to-command mapping and the refusal path are tested
//! here without a window.
//!
//! Keys are the user's TUI keys: board keys dispatch through
//! `Keymaps::kanban`, the detail through `Keymaps::popover`, and the dropdowns
//! use the TUI's fixed keys (`crates/shelbi-tui/src/handlers/kanban.rs`). The
//! TUI has no start, assign, add or edit keys; the desktop adds `s`, `a`, `n`,
//! `e` (edit in place) and `E` (open in the editor) outside the keymap, the way
//! the TUI routes `f` / `w` / `m`, so the shipped `keys.yaml` is untouched.
//!
//! Drag and drop (`dt-board-dnd`) is additive: the view reports a drag's start
//! and its drop ([`BoardState::begin_drag`], [`BoardState::drop_on_column`],
//! [`BoardState::drop_on_card`]) and gets back the same registry commands the
//! keys produce. Whether a column takes a card is `shelbi_app::board`'s
//! [`board::drop_target`], so a refused target renders as not droppable before
//! the drop. While a move or reorder is in flight the board shows the card
//! where it is headed, dimmed with a pending row; a refusal drops that overlay,
//! so the card snaps back to where it really is, with the daemon's message.
//!
//! The board's reads lag its own changes (they come from the daemon's board
//! index), so an acked mutation keeps the `(status, revision)` the daemon
//! reported it produced ([`Pending::landed`]). A follow-up on the same card
//! sends that state rather than the read's pre-change one, which the daemon
//! would refuse as changed elsewhere (`dt-board-stale-after-own-mutation`).
//!
//! Editing a card's text is `shelbi_app::issue_edit`'s (`task-inline-edit-
//! state`): the project's shared [`issue_edit::IssueEdits`] holds the draft, saves it on
//! a pause in typing or a flush ([`Intent::Save`]), and serializes every
//! write of an issue. A move, reorder, start or assignment takes the issue's
//! lane there too; one asked for while a save is out (or with typing not yet
//! saved, which goes first) is held and sent once the lane frees, never
//! refused, so a property change and the draft never undo each other.

use std::collections::BTreeMap;
use std::time::Instant;

use shelbi_app::board::{
    self, BoardInput, BoardRead, ClosedPage, DropTarget, MoreRequest, WorkflowOption, WorkspaceFilter,
    WorkspaceOption, LOADING_MORE_STATUS,
};
use shelbi_app::board_search::{BoardSearch, SearchRequest, SearchWorker};
use shelbi_app::issue_delete::{self, DeleteEffect};
use shelbi_app::issue_home;
use shelbi_app::issue_edit::{self, Field, SaveJob, SaveStatus, SharedEdits, Snapshot};
use shelbi_app::task_properties::{
    self, PriorityChoice, QueuePosition, StatusChoice, WorkflowChoice,
};
use shelbi_app::{
    BoardFilters, CommandKind, Effect, ExecError, ExpectedState, IssueCard, IssuesModel, Mutation,
};
use shelbi_state::keymap::{
    Key, KanbanAction, KeyChord, Keymaps, Mods, PopoverAction,
};
use shelbi_core::StatusCategory;
use shelbi_state::KanbanColumnOverride;

/// Which overlay owns the keyboard. The task pane isn't modal: it stays up
/// under the board's own menus and pickers ([`BoardState::pane_id`]), and
/// the keys come back to it when they close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Board,
    /// The task pane for `id` has the keys. `editing` while one of its
    /// in-place editors (the title, the body) has them: the editor owns the
    /// keys then (see [`BoardState::handle_key`]).
    Detail { id: String, editing: bool },
    /// The pane's More menu, its keyboard row at `cursor` (`None` until an
    /// arrow key picks one: opening it highlights nothing)
    /// ([`BoardState::pane_actions`]).
    PaneMenu { cursor: Option<usize> },
    /// A card's context menu (a right-click on it), its keyboard row at
    /// `cursor`: the More menu's rows for card `id`
    /// ([`BoardState::actions`]), whichever task the pane shows.
    CardMenu { id: String, cursor: Option<usize> },
    /// The picker under one of the pane's property values, its keyboard row
    /// at `cursor` ([`BoardState::property_rows`]).
    PropertyPicker { property: Property, cursor: usize },
    WorkspaceDropdown { cursor: usize },
    WorkflowDropdown { cursor: usize },
    /// Pick the workspace to assign `id` to.
    AssignPicker { id: String, cursor: usize },
    /// Confirm deleting `id` (More ▸ Delete issue…, ⌘⌫): Enter deletes, Esc
    /// (or Cancel) goes back to the pane with nothing done.
    ConfirmDelete { id: String },
    /// The header's ⋮ menu, its keyboard row at `cursor` (`None` until an
    /// arrow key picks one) ([`BoardState::header_items`]).
    HeaderMenu { cursor: Option<usize> },
}

/// The keyboard's next row in a menu of `n` (`n > 0`) from `cursor`,
/// wrapping: with no row yet (a menu just opened, highlighting nothing),
/// the first going down and the last going up.
fn menu_step(cursor: Option<usize>, n: usize, down: bool) -> usize {
    match (cursor, down) {
        (None, true) => 0,
        (None, false) => n - 1,
        (Some(c), true) => (c + 1) % n,
        (Some(c), false) => (c + n - 1) % n,
    }
}

/// A row of the Issues header's ⋮ menu (Figma 2753:11687).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderItem {
    /// "Connect to issue tracker…": offered while the project is on the
    /// local board (a connected one shows only Settings, 2753:12123).
    ConnectTracker,
    /// Settings, on the Issues page (where the tracker settings are).
    Settings,
}

impl HeaderItem {
    pub fn label(self) -> &'static str {
        match self {
            HeaderItem::ConnectTracker => shelbi_app::tracker_connect::flow::MENU_TITLE,
            HeaderItem::Settings => "Settings",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            HeaderItem::ConnectTracker => "connect-tracker",
            HeaderItem::Settings => "settings",
        }
    }
}

/// Something the view must do. The board never performs IO itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    /// Run a registry command through `commands::dispatch_command`.
    Command(CommandKind),
    /// Re-read the board now.
    Refresh,
    /// Open this page in the browser.
    OpenUrl(String),
    /// Fetch the next page of done history.
    LoadMore,
    /// Persist the workspace filter (`state.json`).
    PersistWorkspaceFilter(Option<WorkspaceFilter>),
    /// Persist a column's collapse override (`state.json`).
    PersistColumnOverride {
        workflow: String,
        status_id: String,
        value: KanbanColumnOverride,
    },
    /// Scroll the open detail.
    ScrollDetail(Scroll),
    /// Put the keys in `id`'s body editor, the caret at the end (the Edit
    /// command: there is no edit mode to open).
    BeginEdit(String),
    /// Send a save of an issue's draft (`issue_edit`); the view hands the
    /// answer back to [`BoardState::finish_save`].
    Save(SaveJob),
    /// Open `id`'s body in the user's configured editor.
    OpenInEditor(String),
    /// Put the keyboard in the toolbar's search field (`/`).
    FocusSearch,
    /// The search was cleared from the board (Esc): empty the field to match.
    ClearSearchField,
    /// Put text on the clipboard (More > Copy branch).
    Copy(String),
    /// Open Settings on this page (the header's ⋮ ▸ Settings).
    OpenSettings(shelbi_app::settings::SettingsPage),
}

/// What the task pane's More menu offers: the task operations the old modal
/// put on its action row, each with the pane key that does the same. A
/// card's context menu offers the same list, from the same
/// [`BoardState::actions`], run by the same dispatcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneAction {
    MoveLeft,
    MoveRight,
    Start,
    Assign,
    EditDescription,
    OpenInEditor,
    OpenWorkspace,
    OpenPr,
    CopyBranch,
    /// Move the issue between the project's tracker and Shelbi's own board
    /// (Move to Linear / Make local, [`shelbi_app::issue_home`]): on a
    /// tracker project only, named for where it goes
    /// ([`BoardState::pane_action_label`]).
    MoveHome,
    /// Delete the issue, after a confirm: last, below a divider, in the
    /// danger color. What it says depends on the tracker
    /// ([`BoardState::pane_action_label`]).
    Delete,
}

impl PaneAction {
    pub fn label(self) -> &'static str {
        match self {
            PaneAction::MoveLeft => "Move left",
            PaneAction::MoveRight => "Move right",
            PaneAction::Start => "Start",
            PaneAction::Assign => "Assign…",
            PaneAction::EditDescription => "Edit description",
            PaneAction::OpenInEditor => "Open in editor",
            PaneAction::OpenWorkspace => "Open workspace",
            PaneAction::OpenPr => "Open pull request",
            PaneAction::CopyBranch => "Copy branch name",
            PaneAction::MoveHome => "Move to the tracker",
            PaneAction::Delete => "Delete issue…",
        }
    }

    /// A short name for the menu row's test selector (`pane-menu-<slug>`).
    pub fn slug(self) -> &'static str {
        match self {
            PaneAction::MoveLeft => "move-left",
            PaneAction::MoveRight => "move-right",
            PaneAction::Start => "start",
            PaneAction::Assign => "assign",
            PaneAction::EditDescription => "edit",
            PaneAction::OpenInEditor => "editor",
            PaneAction::OpenWorkspace => "workspace",
            PaneAction::OpenPr => "pr",
            PaneAction::CopyBranch => "copy-branch",
            PaneAction::MoveHome => "move-home",
            PaneAction::Delete => "delete",
        }
    }
}

/// A task pane property the user sets in place: its value is a button that
/// opens a picker of what it can be set to now
/// (`shelbi_app::task_properties`). No edit mode: a choice is sent at once,
/// through the same registry commands the board's keys and drags use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Property {
    Status,
    Workflow,
    Priority,
}

impl Property {
    /// In the pane's order, which Tab follows.
    pub const ALL: [Property; 3] = [Property::Status, Property::Workflow, Property::Priority];

    /// A short name for selectors (`pane-<slug>`, `picker-<slug>`).
    pub fn slug(self) -> &'static str {
        match self {
            Property::Status => "status",
            Property::Workflow => "workflow",
            Property::Priority => "priority",
        }
    }
}

/// One row of a property's picker, as the view draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertyRow {
    Status(StatusChoice),
    Workflow(WorkflowChoice),
    Priority(PriorityChoice),
}

impl PropertyRow {
    /// The issue's value now (the picker's check).
    pub fn current(&self) -> bool {
        match self {
            PropertyRow::Status(c) => c.current,
            PropertyRow::Workflow(c) => c.current,
            PropertyRow::Priority(c) => c.current,
        }
    }

    /// Why it can't be chosen, when it can't (drawn disabled, with the
    /// reason on hover).
    pub fn refusal(&self) -> Option<&str> {
        match self {
            PropertyRow::Status(c) => c.refusal.as_deref(),
            PropertyRow::Workflow(c) => c.refusal.as_deref(),
            PropertyRow::Priority(_) => None,
        }
    }
}

/// What the pane's property values show: the read, with this client's
/// in-flight change to the property put where it is headed, so a choice
/// shows at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneProperties {
    pub status_name: String,
    pub category: StatusCategory,
    pub workflow_name: String,
    /// `None` for a task whose queue can't be reordered (done), or one
    /// that isn't on the board.
    pub queue: Option<QueuePosition>,
    /// The property a change of this client's is still settling.
    pub pending: Option<Property>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scroll {
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
}

/// A mutation the board has sent and not yet seen settle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// What the card says while it waits (`Moving to REVIEW…`).
    pub label: String,
    /// The state the mutation was sent against: the card's read state, or the
    /// state this client's own previous change landed at.
    pub sent_from: ExpectedState,
    /// The card's read state when the first of this client's unsettled
    /// changes to it was sent. Reads that still show it (or anything between
    /// it and [`Pending::landed`]) predate this client's own changes.
    pub read_from: ExpectedState,
    /// The `(status, revision)` the daemon reported the mutation produced,
    /// once acked (`None` before the ack, or from a daemon that doesn't
    /// report it). A follow-up mutation expects this state, and a read at or
    /// past its revision settles the change.
    pub landed: Option<ExpectedState>,
    /// For a move, the target status: the board shows the move settled once a
    /// read has the card there.
    pub to_status: Option<String>,
    /// For a reorder, the slot the card is headed for in its stored column:
    /// settled once a read has it there.
    pub to_slot: Option<u32>,
    /// For a workflow change, the workflow it is headed for.
    pub to_workflow: Option<String>,
    /// The stored column this mutation renumbers (a move's or start's source,
    /// a reorder's column). Every card whose priority shifts gets a new
    /// revision, so the column's other cards wait for this one to land rather
    /// than send a state the daemon would refuse as changed elsewhere.
    /// A follow-up keeps its predecessor's columns until the reads catch up.
    pub renumbers: Vec<String>,
    /// The daemon acknowledged it; the card stays pending until a read shows
    /// the change (so a read already in flight can't flash the old state).
    pub acked: bool,
    /// A delete, and what it does to this card (decided when it was sent,
    /// since the card may be off the board by the time it lands): once acked
    /// the card leaves the board, until a read shows it gone (or, on a
    /// tracker that closes rather than deletes, revised).
    pub deleting: Option<DeleteEffect>,
    /// What the status line says once it lands: a Move to Linear / Make
    /// local's done line, or what a workflow change didn't move (D11).
    pub landed_note: Option<String>,
    /// The acked change this one follows, put back if this one fails, so the
    /// card keeps the state its landed change produced.
    prev: Option<Box<Pending>>,
}

/// The delete confirm's content ([`BoardState::delete_confirm`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteConfirm {
    pub id: String,
    /// The question, naming the issue (`Delete “…”?`).
    pub title: String,
    /// What happens on this tracker.
    pub body: &'static str,
    /// The danger button's label.
    pub confirm: &'static str,
}

/// A mutation ready to send, from [`BoardState::begin_mutation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationJob {
    pub id: String,
    pub kind: CommandKind,
    /// The state the user was looking at. `None` only for `AddIssue`.
    pub expected: Option<ExpectedState>,
    /// The issue's lane, held until the answer is recorded
    /// ([`BoardState::record_mutation`]).
    pub ticket: Option<issue_edit::WriteTicket>,
}

impl MutationJob {
    /// The daemon mutation this job sends: the registry's effect for the
    /// command (`CommandKind::effect_with_project`). `None` for a command
    /// that isn't one (an edit is a [`SaveJob`]).
    pub fn mutation(&self, project: &str) -> Option<Mutation> {
        match self.kind.effect_with_project(project) {
            Effect::Mutate(m @ (Mutation::MoveIssue { .. }
            | Mutation::StartIssue { .. }
            | Mutation::AssignIssue { .. }
            | Mutation::AddIssue { .. }
            | Mutation::PrioritizeIssue { .. }
            | Mutation::DeleteIssue { .. }
            | Mutation::MoveIssueHome { .. }
            | Mutation::EditIssue { workflow: Some(_), .. })) => Some(m),
            _ => None,
        }
    }
}

/// A letter key outside the keymap: the desktop-only board keys and the TUI's
/// fixed `f` / `w` / `m`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesktopKey {
    Plain(char),
    Shifted(char),
}

fn desktop_key(chord: KeyChord) -> Option<DesktopKey> {
    let Key::Char(c) = chord.code else {
        return None;
    };
    if chord.mods.is_empty() {
        // A terminal-style uppercase char with no shift bit is a shifted key.
        if c.is_ascii_uppercase() {
            return Some(DesktopKey::Shifted(c.to_ascii_lowercase()));
        }
        return Some(DesktopKey::Plain(c));
    }
    (chord.mods == Mods::SHIFT).then(|| DesktopKey::Shifted(c.to_ascii_lowercase()))
}

/// The pending-id key `AddIssue` uses (an add has no issue id yet).
pub const ADD_KEY: &str = "\u{0}add";

pub struct BoardState {
    pub project: String,
    keymaps: Keymaps,
    input: BoardInput,
    filters: BoardFilters,
    /// The text search: a GitHub search on a GitHub board, else a local
    /// filter (`shelbi_app::board_search`).
    search: BoardSearch,
    /// The card selected when the search started, put back when it's cleared
    /// (so the board is as the user left it).
    pre_search_selection: Option<String>,
    model: IssuesModel,
    pub selected_column: usize,
    pub selected_row: usize,
    pub mode: Mode,
    /// The task the floating pane shows, while it is up: it stays through
    /// the board's menus and pickers (the pane isn't modal), and only
    /// [`BoardState::close_pane`] (or opening another task) changes it.
    pane: Option<String>,
    /// The pane's task when it last closed, until the view takes it to
    /// slide the pane out ([`Self::take_closed`]).
    closed: Option<String>,
    /// The pane property the keyboard is on (Tab walks them), drawn with
    /// the focus ring; Enter opens its picker, and closing the picker comes
    /// back to it.
    pane_focus: Option<Property>,
    /// The pane's Board property shows its per-rule trace (Why), until the
    /// pane shows another task.
    why_open: bool,
    pending: BTreeMap<String, Pending>,
    /// A daemon refusal or failure, shown on the card until dismissed or the
    /// card's next action.
    notices: BTreeMap<String, String>,
    /// The project's drafts and per-issue write lanes, shared with its other
    /// windows and with the threads that send its saves.
    edits: SharedEdits,
    /// Mutations held for an issue's lane (a save is out, or goes first),
    /// in the order asked.
    held: BTreeMap<String, Vec<CommandKind>>,
    /// The mutations sent, for a test to answer ([`BoardState::answer`]).
    #[cfg(test)]
    sent: BTreeMap<String, MutationJob>,
    /// The card being dragged, while a drag is on.
    dragging: Option<String>,
    /// One line of feedback under the board.
    pub status: Option<String>,
    /// Bumped on every model rebuild, so the view can keep what it derives
    /// from the board (the detail's model) until the board changes.
    generation: u64,
}

impl BoardState {
    pub fn new(project: impl Into<String>, keymaps: Keymaps) -> Self {
        let project = project.into();
        // A test's board keeps its own drafts: tests run in parallel and
        // share project names.
        #[cfg(not(test))]
        let edits = issue_edit::shared(&project);
        #[cfg(test)]
        let edits = SharedEdits::default();
        Self::with_edits(project, keymaps, edits)
    }

    /// A board over `edits` (a test's own store, not the process's).
    pub fn with_edits(project: impl Into<String>, keymaps: Keymaps, edits: SharedEdits) -> Self {
        let input = BoardInput::default();
        let filters = BoardFilters::default();
        let model = IssuesModel::build(&input, &filters);
        BoardState {
            project: project.into(),
            keymaps,
            input,
            filters,
            search: BoardSearch::new(),
            pre_search_selection: None,
            model,
            selected_column: 0,
            selected_row: 0,
            mode: Mode::Board,
            pane: None,
            closed: None,
            pane_focus: None,
            why_open: false,
            pending: BTreeMap::new(),
            notices: BTreeMap::new(),
            edits,
            held: BTreeMap::new(),
            #[cfg(test)]
            sent: BTreeMap::new(),
            dragging: None,
            status: None,
            generation: 0,
        }
    }

    pub fn model(&self) -> &IssuesModel {
        &self.model
    }

    pub fn input(&self) -> &BoardInput {
        &self.input
    }

    /// Which rebuild the model is from: it changes whenever the board's
    /// reads or overlays do.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn filters(&self) -> &BoardFilters {
        &self.filters
    }

    pub fn keymaps(&self) -> &Keymaps {
        &self.keymaps
    }

    pub fn pending(&self, id: &str) -> Option<&Pending> {
        self.pending.get(id)
    }

    pub fn notice(&self, id: &str) -> Option<&str> {
        self.notices.get(id).map(String::as_str)
    }

    /// Whether any issue on the board has an estimate: its card's bar and
    /// its Estimate row advance with the clock.
    pub fn has_estimates(&self) -> bool {
        !self.input.estimates.is_empty()
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn dismiss_notice(&mut self, id: &str) {
        self.notices.remove(id);
    }

    // ---- folding reads ----------------------------------------------------

    /// Fold an open-board read alone.
    #[cfg(test)]
    pub fn apply_open(&mut self, read: BoardRead) {
        self.apply_reads(Some(read), None);
    }

    #[cfg(test)]
    pub fn apply_closed(&mut self, page: Result<ClosedPage, String>) {
        self.apply_reads(None, Some(page));
    }

    /// Fold the reads of one refresh (either may be absent) with one rebuild
    /// of the model, not one per read. The persisted workspace filter is
    /// reloaded from the open read, so another client's (or the TUI's)
    /// filter change shows up.
    pub fn apply_reads(&mut self, open: Option<BoardRead>, closed: Option<Result<ClosedPage, String>>) {
        if open.is_none() && closed.is_none() {
            return;
        }
        if let Some(read) = open {
            self.input.apply_open(read);
            self.filters.workspace = self.input.workspace_filter.clone();
            self.search.set_remote(self.input.remote_search, Instant::now());
            self.input.set_search_hits(&self.search);
        }
        if let Some(page) = closed {
            self.input.apply_closed(page);
        }
        self.settle_pending();
        let mut edits = issue_edit::lock(&self.edits);
        if edits.watching() {
            edits.observe(&self.input.tasks());
        }
        drop(edits);
        self.rebuild();
    }

    /// Show the Done column's Retry as running until a read says how it went.
    pub fn mark_history_retrying(&mut self) {
        self.input.closed.mark_retrying();
        self.rebuild();
    }

    /// Start a "load more" fetch of the done history. `None` when there's
    /// nothing to fetch, or one is already running.
    pub fn begin_more(&mut self) -> Option<MoreRequest> {
        let request = self.input.closed.begin_more()?;
        self.status = Some(LOADING_MORE_STATUS.into());
        Some(request)
    }

    /// Fold the answer to [`begin_more`](Self::begin_more)'s fetch.
    pub fn apply_more(&mut self, request: &MoreRequest, page: Result<ClosedPage, String>) {
        let result = self.input.finish_more(request, page);
        if !self.input.closed.fetching() && self.status.as_deref() == Some(LOADING_MORE_STATUS) {
            self.status = None;
        }
        if let Err(e) = result {
            self.status = Some(e);
        }
        self.rebuild();
    }

    fn rebuild(&mut self) {
        // Keep the cursor on the same card across a rebuild when it still
        // exists (a read that reorders cards shouldn't move the selection).
        let selected = self.selected_card().map(|c| c.id.clone());
        self.generation += 1;
        self.model = IssuesModel::build_searched(&self.input, &self.filters, &self.search);
        self.overlay_pending();
        // A card menu whose card left the board (deleted, filtered out)
        // has nothing to act on.
        if let Mode::CardMenu { id, .. } = &self.mode {
            if self.model.card(id).is_none() {
                self.mode = self.rest();
            }
        }
        if let Some(id) = selected {
            if let Some((c, r)) = self.model.position(&id) {
                self.selected_column = c;
                self.selected_row = r;
            }
        }
        self.clamp_selection();
    }

    /// Show in-flight moves and reorders where they are headed: a moving card
    /// sits in its target column, a reordering card at its target slot. The
    /// overlay is rebuilt from `pending` on every rebuild, so dropping a
    /// pending entry (a refusal) puts the card back where the read has it.
    fn overlay_pending(&mut self) {
        // The merged board is a copy of every task: only made when there is
        // something to overlay.
        let tasks = if self.pending.is_empty() { Vec::new() } else { self.input.tasks() };
        for (id, p) in &self.pending {
            // An acked delete: the card is gone from the board.
            if p.deleting.is_some() && p.acked {
                if let Some((c, r)) = self.model.position(id) {
                    self.model.columns[c].cards.remove(r);
                }
                continue;
            }
            // A workflow change shows on the card's badge at once.
            if let Some(workflow) = &p.to_workflow {
                if let Some((c, r)) = self.model.position(id) {
                    self.model.columns[c].cards[r].workflow_name = workflow.clone();
                }
            }
            if let Some(to) = &p.to_status {
                let Some((from, row)) = self.model.position(id) else {
                    continue;
                };
                let Some(to_col) = self.model.columns.iter().position(|c| &c.status_id == to)
                else {
                    continue;
                };
                if from == to_col {
                    continue;
                }
                let mut card = self.model.columns[from].cards.remove(row);
                card.status_id = to.clone();
                let target = &mut self.model.columns[to_col];
                // Where the daemon puts it: the bottom of a priority column,
                // the top of a done column (newest first).
                if target.category == shelbi_core::StatusCategory::Done {
                    target.cards.insert(0, card);
                } else {
                    target.cards.push(card);
                }
            } else if let Some(slot) = p.to_slot {
                let Some((col, _)) = self.model.position(id) else {
                    continue;
                };
                let order = reordered_column(&tasks, id, slot);
                self.model.columns[col]
                    .cards
                    .sort_by_key(|c| order.iter().position(|o| *o == c.id).unwrap_or(usize::MAX));
            }
        }
        let wf_filter = self.filters.workflow.clone();
        for col in &mut self.model.columns {
            col.collapsed = self
                .input
                .expansion(wf_filter.as_deref(), &col.status_id)
                .is_collapsed(col.cards.len());
        }
    }

    /// Drop acked mutations a read now confirms: one whose landed state the
    /// daemon reported once the card's read revision reaches it; otherwise a
    /// move once the card sits in its target status, a reorder once it sits at
    /// its slot (or its revision moved on), anything else once the card's
    /// revision moved on. A card gone from the read (e.g. filtered out) drops
    /// it too.
    fn settle_pending(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let tasks = self.input.tasks();
        self.pending.retain(|id, p| {
            if !p.acked {
                return true;
            }
            if id == ADD_KEY {
                return false;
            }
            let Some(tf) = tasks.iter().find(|tf| &tf.task.id == id) else {
                return false;
            };
            let read_rev = tf.task.updated_at.to_rfc3339();
            if let Some(landed) = &p.landed {
                return !revision_at_or_after(&read_rev, &landed.updated_at);
            }
            let revised = read_rev != p.read_from.updated_at;
            match (&p.to_status, p.to_slot) {
                (Some(to), _) => tf.task.column.as_str() != to,
                (None, Some(slot)) => !revised && board::current_slot(&tasks, id) != Some(slot),
                (None, None) => !revised,
            }
        });
    }

    // ---- selection --------------------------------------------------------

    fn column_len(&self, col: usize) -> usize {
        self.model.columns.get(col).map_or(0, |c| c.cards.len())
    }

    pub fn clamp_selection(&mut self) {
        let last = self.model.columns.len().saturating_sub(1);
        if self.selected_column > last {
            self.selected_column = last;
        }
        let n = self.column_len(self.selected_column);
        if n == 0 {
            self.selected_row = 0;
        } else if self.selected_row >= n {
            self.selected_row = n - 1;
        }
    }

    pub fn selected_card(&self) -> Option<&IssueCard> {
        self.model
            .columns
            .get(self.selected_column)?
            .cards
            .get(self.selected_row)
    }

    pub fn select(&mut self, col: usize, row: usize) {
        self.selected_column = col;
        self.selected_row = row;
        self.clamp_selection();
    }

    fn nav_left(&mut self) {
        let n = self.model.columns.len().max(1);
        self.selected_column = if self.selected_column == 0 {
            n - 1
        } else {
            self.selected_column - 1
        };
        self.clamp_selection();
    }

    fn nav_right(&mut self) {
        let n = self.model.columns.len().max(1);
        self.selected_column = (self.selected_column + 1) % n;
        self.clamp_selection();
    }

    fn nav_up(&mut self) {
        let n = self.column_len(self.selected_column);
        if n > 0 {
            self.selected_row = if self.selected_row == 0 {
                n - 1
            } else {
                self.selected_row - 1
            };
        }
    }

    fn nav_down(&mut self) {
        let n = self.column_len(self.selected_column);
        if n > 0 {
            self.selected_row = (self.selected_row + 1) % n;
        }
    }

    /// The task pane's card, while the pane is up (whatever has the keys).
    pub fn detail_id(&self) -> Option<&str> {
        self.pane.as_deref()
    }

    /// Show `id` in the task pane, giving it the keys: the one pane, so a
    /// pane already up switches to `id`. The card is selected where the
    /// board shows it; the board doesn't scroll or resize for it.
    pub fn open_detail(&mut self, id: &str) {
        if let Some((c, r)) = self.model.position(id) {
            self.select(c, r);
        }
        if self.pane.as_deref() != Some(id) {
            self.pane_focus = None;
            self.why_open = false;
        }
        self.pane = Some(id.to_string());
        self.closed = None;
        self.mode = Mode::Detail {
            id: id.to_string(),
            editing: false,
        };
    }

    /// Close whatever is on top: a menu, picker or prompt goes back to the
    /// pane under it (or the board); the pane itself closes last.
    pub fn close_overlay(&mut self) {
        match self.mode {
            Mode::Board | Mode::Detail { .. } => self.close_pane(),
            _ => self.mode = self.rest(),
        }
    }

    /// Close the task pane (and anything over it): the board has the keys,
    /// its selection, filters and scroll as they were.
    pub fn close_pane(&mut self) {
        if let Some(id) = self.pane.take() {
            self.closed = Some(id);
        }
        self.pane_focus = None;
        self.mode = Mode::Board;
    }

    /// Whether the pane's Board property shows its per-rule trace.
    pub fn why_open(&self) -> bool {
        self.why_open
    }

    /// Show or hide the pane's per-rule trace (the Board property's Why).
    pub fn toggle_why(&mut self) {
        self.why_open = !self.why_open;
    }

    /// The task whose pane closed since the last call, by any path (Close,
    /// Esc, a click on the board, the task going away): the view slides that
    /// pane out.
    pub fn take_closed(&mut self) -> Option<String> {
        self.closed.take()
    }

    /// The mode a menu, picker or prompt closes back to: the pane while it is
    /// up, else the board.
    fn rest(&self) -> Mode {
        match &self.pane {
            Some(id) => Mode::Detail {
                id: id.clone(),
                editing: false,
            },
            None => Mode::Board,
        }
    }

    // ---- the header's ⋮ menu ---------------------------------------------

    /// What the header's ⋮ menu lists: Connect to issue tracker… while the
    /// project is on the local board, then Settings.
    pub fn header_items(&self) -> Vec<HeaderItem> {
        let local = self.input.tracker == shelbi_core::IssueTrackerBackend::FileSystem;
        let mut items = Vec::new();
        if local {
            items.push(HeaderItem::ConnectTracker);
        }
        items.push(HeaderItem::Settings);
        items
    }

    /// The ⋮ button: open the menu, or close it.
    pub fn toggle_header_menu(&mut self) {
        self.mode = match self.mode {
            Mode::HeaderMenu { .. } => self.rest(),
            _ => Mode::HeaderMenu { cursor: None },
        };
    }

    /// Run the ⋮ menu's row `ix` (a click, or Enter on it), closing it.
    pub fn choose_header_item(&mut self, ix: usize) -> Vec<Intent> {
        self.mode = self.rest();
        match self.header_items().get(ix) {
            Some(HeaderItem::ConnectTracker) => vec![Intent::Command(CommandKind::ConnectTracker)],
            Some(HeaderItem::Settings) => {
                vec![Intent::OpenSettings(shelbi_app::settings::SettingsPage::Issues)]
            }
            None => Vec::new(),
        }
    }

    fn header_menu_key(&mut self, cursor: Option<usize>, chord: KeyChord) -> Vec<Intent> {
        let n = self.header_items().len();
        match chord.code {
            Key::Esc => self.mode = self.rest(),
            Key::Up | Key::Char('k') => self.mode = Mode::HeaderMenu { cursor: Some(menu_step(cursor, n, false)) },
            Key::Down | Key::Char('j') => self.mode = Mode::HeaderMenu { cursor: Some(menu_step(cursor, n, true)) },
            Key::Enter | Key::Char(' ') => {
                if let Some(cursor) = cursor {
                    return self.choose_header_item(cursor);
                }
            }
            _ => {}
        }
        Vec::new()
    }

    // ---- the pane's More menu --------------------------------------------

    /// What the pane's More menu lists for its task ([`Self::actions`]).
    pub fn pane_actions(&self) -> Vec<PaneAction> {
        self.pane.as_deref().map(|id| self.actions(id)).unwrap_or_default()
    }

    /// What the More menu (and the card's context menu) lists for task
    /// `id`, in order: the moves, Start (not for someone else's issue on a
    /// remote tracker), Assign, the description's editors, the workspace
    /// once one is assigned, the PR and branch once there are, and Delete.
    /// Nothing for a task that isn't on the board.
    pub fn actions(&self, id: &str) -> Vec<PaneAction> {
        let Some(card) = self.model.card(id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        // A step the workflow has (the pane's move clamps at the ends).
        if self.move_target(id, false, false).is_ok() {
            out.push(PaneAction::MoveLeft);
        }
        if self.move_target(id, true, false).is_ok() {
            out.push(PaneAction::MoveRight);
        }
        if card.start_refusal().is_none() {
            out.push(PaneAction::Start);
        }
        if !self.input.workspaces.is_empty() {
            out.push(PaneAction::Assign);
        }
        out.extend([PaneAction::EditDescription, PaneAction::OpenInEditor]);
        if card.assignee.is_some() {
            out.push(PaneAction::OpenWorkspace);
        }
        if self.pr_url(id).is_some() {
            out.push(PaneAction::OpenPr);
        }
        if card.branch.is_some() {
            out.push(PaneAction::CopyBranch);
        }
        if issue_home::target(&self.input, id).is_some() {
            out.push(PaneAction::MoveHome);
        }
        out.push(PaneAction::Delete);
        out
    }

    /// What deleting issue `id` does: removes a local issue, and on a
    /// tracker issue whatever its tracker does instead.
    pub fn delete_effect(&self, id: &str) -> DeleteEffect {
        issue_delete::effect(&self.input, id)
    }

    /// An action menu's row text for `action` on issue `id`: Delete's says
    /// what it really does to that issue (Close issue… on a GitHub issue,
    /// Delete issue… on one kept local).
    pub fn pane_action_label(&self, id: &str, action: PaneAction) -> &'static str {
        match action {
            PaneAction::Delete => self.delete_effect(id).menu_label(),
            PaneAction::MoveHome => match issue_home::target(&self.input, id) {
                Some(to) => issue_home::label(to, self.input.tracker),
                None => PaneAction::MoveHome.label(),
            },
            other => other.label(),
        }
    }

    /// Why the pane's `action` can't run now ([`Self::action_refusal`]).
    #[cfg(test)]
    pub fn pane_action_refusal(&self, action: PaneAction) -> Option<String> {
        self.action_refusal(self.pane.as_deref()?, action)
    }

    /// Why `action` can't run on task `id` now, when it can't (its row is
    /// drawn dimmed with this on hover): Delete on an issue a workspace is
    /// working on, or with a change of this client's still unanswered.
    pub fn action_refusal(&self, id: &str, action: PaneAction) -> Option<String> {
        match action {
            PaneAction::Delete => issue_delete::delete_refusal(&self.input, id).or_else(|| {
                self.change_in_progress(id).then(|| "A change to this issue is still in progress.".to_string())
            }),
            PaneAction::MoveHome => issue_home::move_refusal(&self.input, id).or_else(|| {
                self.change_in_progress(id).then(|| "A change to this issue is still in progress.".to_string())
            }),
            _ => None,
        }
    }

    /// Ask to delete `id` (More ▸ Delete issue…, ⌘⌫ on the pane): the
    /// confirm opens, or a refused delete says why and nothing opens.
    fn begin_delete(&mut self, id: &str) -> Vec<Intent> {
        if self.model.card(id).is_none() {
            self.status = Some(format!("{id} is no longer on the board"));
            return Vec::new();
        }
        if let Some(why) = self.action_refusal(id, PaneAction::Delete) {
            self.status = Some(why);
            return Vec::new();
        }
        self.mode = Mode::ConfirmDelete { id: id.to_string() };
        Vec::new()
    }

    /// Move to Linear / Make local: sent at once (it keeps the issue's id,
    /// branch and comments, and moving back is the same row), or a refused
    /// move says why.
    fn move_home(&mut self, id: &str) -> Vec<Intent> {
        let Some(to) = issue_home::target(&self.input, id) else {
            self.status = Some(format!("{id} is no longer on the board"));
            return Vec::new();
        };
        if let Some(why) = self.action_refusal(id, PaneAction::MoveHome) {
            self.status = Some(why);
            return Vec::new();
        }
        vec![Intent::Command(CommandKind::MoveIssueHome { id: id.to_string(), to })]
    }

    /// The delete confirm, while it is up: what it names and says.
    pub fn delete_confirm(&self) -> Option<DeleteConfirm> {
        let Mode::ConfirmDelete { id } = &self.mode else {
            return None;
        };
        let effect = self.delete_effect(id);
        let title = self.model.card(id).map_or_else(|| id.clone(), |c| c.title.clone());
        Some(DeleteConfirm {
            id: id.clone(),
            title: effect.confirm_title(&title),
            body: effect.confirm_body(),
            confirm: effect.confirm_label(),
        })
    }

    /// The confirm's Delete (or Enter): back on the pane, the delete sent.
    /// The pane closes once the daemon has done it ([`Self::finish_mutation`]).
    pub fn confirm_delete(&mut self) -> Vec<Intent> {
        let Mode::ConfirmDelete { id } = self.mode.clone() else {
            return Vec::new();
        };
        self.mode = self.rest();
        // The issue may have gone active while the confirm was up.
        if let Some(why) = self.action_refusal(&id, PaneAction::Delete) {
            self.status = Some(why);
            return Vec::new();
        }
        vec![Intent::Command(CommandKind::DeleteIssue { id })]
    }

    /// The confirm's Cancel (or Esc): back on the pane, nothing done.
    pub fn cancel_delete(&mut self) {
        if matches!(self.mode, Mode::ConfirmDelete { .. }) {
            self.mode = self.rest();
        }
    }

    fn confirm_delete_key(&mut self, chord: KeyChord) -> Vec<Intent> {
        match chord.code {
            Key::Esc => self.cancel_delete(),
            Key::Enter if chord.mods.is_empty() => return self.confirm_delete(),
            // Modal: nothing else reaches the board or the pane.
            _ => {}
        }
        Vec::new()
    }

    /// Where issue `id`'s pull request opens, when it has one to open.
    fn pr_url(&self, id: &str) -> Option<String> {
        let tasks = self.input.tasks();
        let tf = tasks.iter().find(|tf| tf.task.id == id)?;
        shelbi_app::board::task_pr(&tf.task)?.url
    }

    /// Open issue `id`'s pull request (`p`, More). A card with none says so.
    fn open_pr(&mut self, id: &str) -> Vec<Intent> {
        match self.pr_url(id) {
            Some(url) => vec![Intent::OpenUrl(url)],
            None => {
                self.status = Some(format!("{id} has no pull request to open"));
                Vec::new()
            }
        }
    }

    /// Open the More menu, or close it when it is open (its button's click).
    pub fn toggle_pane_menu(&mut self) {
        if self.pane.is_none() {
            return;
        }
        self.mode = match self.mode {
            Mode::PaneMenu { .. } => self.rest(),
            _ => Mode::PaneMenu { cursor: None },
        };
    }

    /// Run the More menu's action `ix` (a click, or Enter on its row), back
    /// on the pane.
    pub fn choose_pane_action(&mut self, ix: usize) -> Vec<Intent> {
        self.choose_action(self.pane.clone(), ix)
    }

    /// Open card `id`'s context menu (a right-click on it): the More
    /// menu's rows for that card, the board's cursor moved onto it. The pane
    /// stays as it is (on another card, or closed). False, and nothing
    /// opens, for a card that isn't on the board, during a drag, or while a
    /// menu, picker or prompt has the keys.
    pub fn open_card_menu(&mut self, id: &str) -> bool {
        if self.dragging.is_some() || !matches!(self.mode, Mode::Board | Mode::Detail { .. }) {
            return false;
        }
        let Some((c, r)) = self.model.position(id) else {
            return false;
        };
        self.select(c, r);
        self.mode = Mode::CardMenu { id: id.to_string(), cursor: None };
        true
    }

    /// Run the card menu's action `ix` (a click, or Enter on its row) on
    /// its card, back on the pane (or the board).
    pub fn choose_card_action(&mut self, ix: usize) -> Vec<Intent> {
        let id = match &self.mode {
            Mode::CardMenu { id, .. } => Some(id.clone()),
            _ => None,
        };
        self.choose_action(id, ix)
    }

    /// Run row `ix` of task `id`'s action list (the More menu's or a card
    /// menu's: one list, one dispatcher), the menu closed.
    fn choose_action(&mut self, id: Option<String>, ix: usize) -> Vec<Intent> {
        self.mode = self.rest();
        let Some(id) = id else {
            return Vec::new();
        };
        let Some(action) = self.actions(&id).get(ix).copied() else {
            return Vec::new();
        };
        self.run_action(id, action)
    }

    /// What `action` does to task `id`, from either menu.
    fn run_action(&mut self, id: String, action: PaneAction) -> Vec<Intent> {
        match action {
            PaneAction::MoveLeft => self.move_command(&id, false, false),
            PaneAction::MoveRight => self.move_command(&id, true, false),
            PaneAction::Start => self.start(&id),
            PaneAction::Assign => self.begin_assign(&id),
            PaneAction::EditDescription => self.begin_edit(&id),
            PaneAction::OpenInEditor => vec![Intent::OpenInEditor(id)],
            PaneAction::OpenWorkspace => {
                let ws = self.model.card(&id).and_then(|c| c.assignee.clone());
                self.open_workspace(ws)
            }
            PaneAction::OpenPr => self.open_pr(&id),
            PaneAction::Delete => self.begin_delete(&id),
            PaneAction::MoveHome => self.move_home(&id),
            PaneAction::CopyBranch => match self.model.card(&id).and_then(|c| c.branch.clone()) {
                Some(branch) => {
                    self.status = Some(format!("copied {branch}"));
                    vec![Intent::Copy(branch)]
                }
                None => Vec::new(),
            },
        }
    }

    // ---- the pane's properties -------------------------------------------

    /// The pane property the keyboard is on.
    pub fn pane_focus(&self) -> Option<Property> {
        self.pane_focus
    }

    /// Take the keyboard off the properties (it went to the pane's session).
    pub fn clear_pane_focus(&mut self) {
        self.pane_focus = None;
    }

    /// Put the keyboard on `property` (Tab coming in from the title or the
    /// body editor), or off the values.
    pub fn set_pane_focus(&mut self, property: Option<Property>) {
        self.pane_focus = property;
    }

    /// The pane's property values for `id`, with this client's in-flight
    /// change shown where it is headed.
    pub fn pane_properties(&self, id: &str) -> Option<PaneProperties> {
        let tasks = self.input.tasks();
        let tf = tasks.iter().find(|tf| tf.task.id == id)?;
        let rules = self.input.rules();
        let pending = self.pending.get(id);
        let pending_status = pending.and_then(|p| p.to_status.clone());
        let status_id = pending_status.clone().unwrap_or_else(|| rules.resolved_status_id(&tf.task));
        let status = self.input.project_statuses.statuses.iter().find(|st| st.id == status_id);
        let status_name = status.map_or_else(|| tf.task.column.default_status_name().to_string(), |st| st.name.clone());
        let category = status.map_or_else(|| tf.task.column.category(), |st| st.category);
        let pending_workflow = pending.and_then(|p| p.to_workflow.clone());
        let workflow_name = pending_workflow
            .clone()
            .unwrap_or_else(|| rules.workflow_name(&tf.task).to_string());
        let pending_slot = pending.and_then(|p| p.to_slot);
        let queue = if category == StatusCategory::Done {
            None
        } else if pending_status.as_deref().is_some_and(|s| s != tf.task.column.as_str()) {
            // A move lands at the bottom of its new queue.
            let len = tasks.iter().filter(|o| o.task.column.as_str() == status_id).count() as u32 + 1;
            Some(QueuePosition { position: len, len })
        } else {
            task_properties::queue_position(&tasks, id).map(|q| match pending_slot {
                Some(slot) => QueuePosition {
                    position: (slot + 1).min(q.len),
                    ..q
                },
                None => q,
            })
        };
        let pending = pending.and_then(|p| {
            if p.to_status.is_some() {
                Some(Property::Status)
            } else if p.to_workflow.is_some() {
                Some(Property::Workflow)
            } else if p.to_slot.is_some() {
                Some(Property::Priority)
            } else {
                None
            }
        });
        Some(PaneProperties {
            status_name,
            category,
            workflow_name,
            queue,
            pending,
        })
    }

    /// Why the pane's `property` can't be changed now, when it can't (its
    /// value is drawn disabled): a done task's queue, a task with a change
    /// still unanswered.
    pub fn property_refusal(&self, property: Property) -> Option<String> {
        let id = self.pane.as_deref()?;
        if self.pending.get(id).is_some_and(|p| !p.acked || p.landed.is_none()) {
            return Some("a change is already in progress".to_string());
        }
        match property {
            Property::Priority => task_properties::priority_refusal(&self.input, id),
            Property::Status | Property::Workflow => None,
        }
    }

    /// What `property`'s picker lists for the pane's task.
    pub fn property_rows(&self, property: Property) -> Vec<PropertyRow> {
        let Some(id) = self.pane.as_deref() else {
            return Vec::new();
        };
        match property {
            Property::Status => task_properties::status_choices(&self.input, id)
                .into_iter()
                .map(PropertyRow::Status)
                .collect(),
            Property::Workflow => task_properties::workflow_choices(&self.input, id)
                .into_iter()
                .map(PropertyRow::Workflow)
                .collect(),
            Property::Priority => task_properties::priority_choices(&self.input.tasks(), id)
                .into_iter()
                .map(PropertyRow::Priority)
                .collect(),
        }
    }

    /// Open `property`'s picker on the issue's current value, or close it
    /// when it is open (its value's click). A property that can't change
    /// says why instead.
    pub fn toggle_property(&mut self, property: Property) {
        if self.pane.is_none() {
            return;
        }
        if matches!(self.mode, Mode::PropertyPicker { property: open, .. } if open == property) {
            self.mode = self.rest();
            return;
        }
        if let Some(why) = self.property_refusal(property) {
            self.status = Some(why);
            return;
        }
        let rows = self.property_rows(property);
        let cursor = rows.iter().position(PropertyRow::current).unwrap_or(0);
        self.mode = Mode::PropertyPicker { property, cursor };
    }

    /// Choose `property`'s row `ix` (a click, or Enter on it), back on the
    /// pane: the command that sets it, or nothing for the current value. A
    /// refused row says why on the task and changes nothing.
    pub fn choose_property(&mut self, property: Property, ix: usize) -> Vec<Intent> {
        self.mode = self.rest();
        let (Some(id), Some(row)) = (self.pane.clone(), self.property_rows(property).into_iter().nth(ix)) else {
            return Vec::new();
        };
        let command = match &row {
            PropertyRow::Status(c) => task_properties::status_command(&self.input, &id, &c.status_id),
            PropertyRow::Workflow(c) => task_properties::workflow_command(&self.input, &id, &c.name),
            PropertyRow::Priority(c) => task_properties::priority_command(&self.input, &id, c.position),
        };
        match command {
            Ok(Some(kind)) => vec![Intent::Command(kind)],
            Ok(None) => Vec::new(),
            Err(why) => {
                self.status = Some(why.clone());
                self.notices.insert(id, why);
                Vec::new()
            }
        }
    }

    /// Tab / Shift+Tab on the pane: the next / previous property, then off
    /// them (so Tab cycles back to the first).
    fn step_property_focus(&mut self, forward: bool) {
        let all = Property::ALL;
        let at = self.pane_focus.and_then(|p| all.iter().position(|&q| q == p));
        self.pane_focus = match (at, forward) {
            (None, true) => Some(all[0]),
            (None, false) => Some(all[all.len() - 1]),
            (Some(i), true) => all.get(i + 1).copied(),
            (Some(0), false) => None,
            (Some(i), false) => Some(all[i - 1]),
        };
    }

    fn property_key(&mut self, property: Property, cursor: usize, chord: KeyChord) -> Vec<Intent> {
        let rows = self.property_rows(property);
        let n = rows.len();
        let open = |ix: usize| rows.get(ix).is_some_and(|r| r.refusal().is_none());
        // The next choosable row from `cursor` in `step` (wrapping); the
        // cursor itself when none is.
        let next = |step: isize| {
            (1..=n)
                .map(|k| (cursor as isize + step * k as isize).rem_euclid(n as isize) as usize)
                .find(|&ix| open(ix))
                .unwrap_or(cursor)
        };
        let at = |cursor| Mode::PropertyPicker { property, cursor };
        match chord.code {
            Key::Esc | Key::Char('q') => self.mode = self.rest(),
            Key::Up | Key::Char('k') if n > 0 => self.mode = at(next(-1)),
            Key::Down | Key::Char('j') if n > 0 => self.mode = at(next(1)),
            Key::Home if n > 0 => self.mode = at((0..n).find(|&ix| open(ix)).unwrap_or(cursor)),
            Key::End if n > 0 => self.mode = at((0..n).rev().find(|&ix| open(ix)).unwrap_or(cursor)),
            Key::Enter | Key::Char(' ') if open(cursor) => return self.choose_property(property, cursor),
            _ => {}
        }
        Vec::new()
    }

    /// The keys of an action menu: the pane's More (`card` `None`) or card
    /// `card`'s context menu, the same keys on the same list.
    fn action_menu_key(&mut self, card: Option<String>, cursor: Option<usize>, chord: KeyChord) -> Vec<Intent> {
        let n = match &card {
            Some(id) => self.actions(id).len(),
            None => self.pane_actions().len(),
        };
        let at = |cursor| match &card {
            Some(id) => Mode::CardMenu { id: id.clone(), cursor: Some(cursor) },
            None => Mode::PaneMenu { cursor: Some(cursor) },
        };
        match chord.code {
            Key::Esc | Key::Char('q') => self.mode = self.rest(),
            Key::Up | Key::Char('k') if n > 0 => self.mode = at(menu_step(cursor, n, false)),
            Key::Down | Key::Char('j') if n > 0 => self.mode = at(menu_step(cursor, n, true)),
            Key::Enter | Key::Char(' ') => {
                let Some(cursor) = cursor else {
                    return Vec::new();
                };
                return match card {
                    Some(id) => self.choose_action(Some(id), cursor),
                    None => self.choose_pane_action(cursor),
                };
            }
            _ => {}
        }
        Vec::new()
    }

    // ---- moves ------------------------------------------------------------

    /// The status `id` moves to one legal step left/right in its workflow
    /// (`wrap` on the board, clamped in the detail), or why it can't.
    fn move_target(&self, id: &str, forward: bool, wrap: bool) -> Result<String, String> {
        let tasks = self.input.tasks();
        let tf = tasks
            .iter()
            .find(|tf| tf.task.id == id)
            .ok_or_else(|| format!("{id} is no longer on the board"))?;
        let rules = self.input.rules();
        let wf = rules
            .workflow_for(&tf.task)
            .ok_or_else(|| format!("{id}: its workflow isn't loaded"))?;
        let columns = self.input.columns(self.filters.workflow.as_deref());
        let current = rules.resolved_status_id(&tf.task);
        board::adjacent_column(&columns, &current, wf, forward, wrap)
            .map(|i| columns[i].status_id.clone())
            .ok_or_else(|| {
                let dir = if forward { "right" } else { "left" };
                format!("{id}: no column to the {dir} in its workflow")
            })
    }

    fn move_command(&mut self, id: &str, forward: bool, wrap: bool) -> Vec<Intent> {
        match self.move_target(id, forward, wrap) {
            Ok(to_status) => vec![Intent::Command(CommandKind::MoveIssue {
                id: id.to_string(),
                to_status,
            })],
            Err(msg) => {
                self.status = Some(msg);
                Vec::new()
            }
        }
    }

    // ---- filters ----------------------------------------------------------

    pub fn workspace_options(&self) -> Vec<WorkspaceOption> {
        board::workspace_options(&self.input.tasks(), &self.input.workspaces)
    }

    pub fn workflow_options(&self) -> Vec<WorkflowOption> {
        board::workflow_options(&self.input.tasks(), self.input.rules())
    }

    pub fn open_workspace_dropdown(&mut self) {
        let cursor = self
            .workspace_options()
            .iter()
            .position(|o| o.filter == self.filters.workspace)
            .unwrap_or(0);
        self.mode = Mode::WorkspaceDropdown { cursor };
    }

    pub fn open_workflow_dropdown(&mut self) {
        let cursor = self
            .workflow_options()
            .iter()
            .position(|o| o.filter == self.filters.workflow)
            .unwrap_or(0);
        self.mode = Mode::WorkflowDropdown { cursor };
    }

    pub fn set_workspace_filter(&mut self, filter: Option<WorkspaceFilter>) -> Vec<Intent> {
        self.filters.workspace = filter.clone();
        self.input.workspace_filter = filter.clone();
        self.status = Some(match &filter {
            None => "filter: all workspaces".to_string(),
            Some(f) => format!("filter: {}", f.label()),
        });
        self.rebuild();
        vec![Intent::PersistWorkspaceFilter(filter)]
    }

    /// The board's text search, as typed.
    pub fn search(&self) -> &str {
        &self.filters.search
    }

    /// Narrow the cards to those matching `query` (the toolbar's search
    /// field, as the user types). Quiet: no status note per keystroke.
    /// When the selected card drops out, the keyboard moves to the first
    /// card left, so `j`/`k` walk the matches.
    pub fn set_search(&mut self, query: &str) {
        self.set_search_at(query, Instant::now());
    }

    /// [`BoardState::set_search`] at `now` (the search's debounce clock).
    pub fn set_search_at(&mut self, query: &str, now: Instant) {
        if self.filters.search != query {
            let was_active = self.search.is_active();
            if !was_active {
                self.pre_search_selection = self.selected_card().map(|c| c.id.clone());
            }
            self.filters.search = query.to_string();
            self.search.set_query(query, now);
            if was_active && !self.search.is_active() {
                self.input.set_search_hits(&self.search);
                self.rebuild();
                if let Some((c, r)) = self
                    .pre_search_selection
                    .take()
                    .and_then(|id| self.model.position(&id))
                {
                    self.select(c, r);
                }
                return;
            }
            self.search_changed();
        }
    }

    /// Rebuild after the search's results changed, keeping the keyboard on a
    /// card: when the selected one dropped out, the first card left, so
    /// `j`/`k` walk the matches.
    fn search_changed(&mut self) {
        self.input.set_search_hits(&self.search);
        self.rebuild();
        if self.selected_card().is_none() {
            if let Some(ci) = self.model.columns.iter().position(|c| !c.cards.is_empty()) {
                self.select(ci, 0);
            }
        }
    }

    /// Send the search that's due through `worker` and fold in its answers
    /// (the view's tick). True when the board changed.
    pub fn pump_search(&mut self, worker: &SearchWorker, now: Instant) -> bool {
        let changed = self.search.pump(worker, now);
        if changed {
            self.search_changed();
        }
        changed
    }

    /// Whether the search has a request due (so the view needs its worker).
    pub fn search_due(&self) -> bool {
        self.search.is_due()
    }

    /// Whether "load more" pages the search's results rather than history.
    pub fn search_showing_results(&self) -> bool {
        self.search.showing_results()
    }

    /// The next page of the search's results, to send.
    pub fn search_load_more(&mut self) -> Option<SearchRequest> {
        let req = self.search.load_more();
        if req.is_some() {
            self.rebuild();
        }
        req
    }

    pub fn set_workflow_filter(&mut self, filter: Option<String>) {
        self.status = Some(match &filter {
            None => "workflow: all".to_string(),
            Some(w) => format!("workflow: {w}"),
        });
        self.filters.workflow = filter;
        self.rebuild();
    }

    /// Flip a column between collapsed and expanded (a header click).
    pub fn toggle_column(&mut self, col: usize) -> Vec<Intent> {
        let Some(column) = self.model.columns.get(col) else {
            return Vec::new();
        };
        let status_id = column.status_id.clone();
        let count = column.cards.len();
        let wf_filter = self.filters.workflow.clone();
        let value = self
            .input
            .expansion(wf_filter.as_deref(), &status_id)
            .toggled(count);
        let workflow =
            board::override_workflow(wf_filter.as_deref(), &self.input.default_workflow_name)
                .to_string();
        self.input.column_overrides.insert(
            shelbi_state::kanban_column_override_key(&workflow, &status_id),
            value,
        );
        self.rebuild();
        vec![Intent::PersistColumnOverride {
            workflow,
            status_id,
            value,
        }]
    }

    /// Rename column `col` until the next rebuild: `--visual-figma`'s
    /// collapsed column under a long status name.
    #[cfg(feature = "visual-check")]
    pub fn relabel_column(&mut self, col: usize, label: &str) {
        if let Some(column) = self.model.columns.get_mut(col) {
            column.label = label.into();
        }
    }

    // ---- keys -------------------------------------------------------------

    /// Map a key to intents. Returns `None` when the board doesn't handle the
    /// key (the window may), `Some(intents)` when it consumed it. The in-place
    /// editor and the add prompt own their keys, so in those modes only Escape
    /// reaches here (to cancel).
    pub fn handle_key(&mut self, chord: KeyChord) -> Option<Vec<Intent>> {
        match self.mode.clone() {
            Mode::Board => self.board_key(chord),
            Mode::Detail { id, editing } => {
                if editing {
                    if chord.code == Key::Esc {
                        // Leaving the editor saves what's typed; nothing is
                        // reverted.
                        return Some(self.editor_blurred(&id));
                    }
                    return None;
                }
                Some(self.detail_key(&id, chord))
            }
            Mode::PaneMenu { cursor } => Some(self.action_menu_key(None, cursor, chord)),
            Mode::CardMenu { id, cursor } => Some(self.action_menu_key(Some(id), cursor, chord)),
            Mode::PropertyPicker { property, cursor } => Some(self.property_key(property, cursor, chord)),
            Mode::WorkspaceDropdown { cursor } => Some(self.workspace_dropdown_key(cursor, chord)),
            Mode::WorkflowDropdown { cursor } => Some(self.workflow_dropdown_key(cursor, chord)),
            Mode::AssignPicker { id, cursor } => Some(self.assign_key(&id, cursor, chord)),
            Mode::ConfirmDelete { .. } => Some(self.confirm_delete_key(chord)),
            Mode::HeaderMenu { cursor } => Some(self.header_menu_key(cursor, chord)),
        }
    }

    fn board_key(&mut self, chord: KeyChord) -> Option<Vec<Intent>> {
        // Esc on the board clears an active search (the field's own Esc does
        // the same while it has the keyboard).
        if chord.code == Key::Esc && chord.mods.is_empty() && !self.filters.search.is_empty() {
            self.set_search("");
            return Some(vec![Intent::ClearSearchField]);
        }
        if let Some(action) = self.keymaps.kanban.dispatch(chord) {
            let selected = self.selected_card().map(|c| (c.id.clone(), c.assignee.clone()));
            return Some(match action {
                KanbanAction::NavLeft => {
                    self.nav_left();
                    Vec::new()
                }
                KanbanAction::NavRight => {
                    self.nav_right();
                    Vec::new()
                }
                KanbanAction::NavUp => {
                    self.nav_up();
                    Vec::new()
                }
                KanbanAction::NavDown => {
                    self.nav_down();
                    Vec::new()
                }
                KanbanAction::MoveCardLeft | KanbanAction::MoveCardRight => match selected {
                    Some((id, _)) => {
                        let forward = action == KanbanAction::MoveCardRight;
                        self.move_command(&id, forward, true)
                    }
                    None => Vec::new(),
                },
                KanbanAction::ReorderUp | KanbanAction::ReorderDown => {
                    match selected {
                        Some((id, _)) => self.reorder_key(&id, action == KanbanAction::ReorderDown),
                        None => Vec::new(),
                    }
                }
                KanbanAction::OpenPopover => {
                    if let Some((id, _)) = selected {
                        self.open_detail(&id);
                    }
                    Vec::new()
                }
                KanbanAction::Refresh => vec![Intent::Refresh],
                KanbanAction::CycleWorkflowFilter => {
                    let next = board::next_workflow_filter(
                        &self.input.workflows,
                        self.filters.workflow.as_deref(),
                    );
                    if !self.input.workflows.is_empty() {
                        self.set_workflow_filter(next);
                    }
                    Vec::new()
                }
                KanbanAction::OpenWorkspace => self.open_workspace(selected.and_then(|s| s.1)),
            });
        }
        let selected = self.selected_card().map(|c| c.id.clone());
        Some(match desktop_key(chord)? {
            DesktopKey::Plain('f') => {
                self.open_workspace_dropdown();
                Vec::new()
            }
            DesktopKey::Plain('w') => {
                self.open_workflow_dropdown();
                Vec::new()
            }
            DesktopKey::Plain('/') | DesktopKey::Shifted('/') => vec![Intent::FocusSearch],
            DesktopKey::Plain('m') => self.load_more(),
            DesktopKey::Plain('s') => selected.map_or_else(Vec::new, |id| self.start(&id)),
            DesktopKey::Plain('a') => selected.map_or_else(Vec::new, |id| self.begin_assign(&id)),
            DesktopKey::Plain('n') => self.begin_add(),
            DesktopKey::Plain('e') => selected.map_or_else(Vec::new, |id| self.begin_edit(&id)),
            DesktopKey::Shifted('e') => {
                selected.map_or_else(Vec::new, |id| vec![Intent::OpenInEditor(id)])
            }
            _ => return None,
        })
    }

    fn detail_key(&mut self, id: &str, chord: KeyChord) -> Vec<Intent> {
        // The properties' own keys, before the user's popover keys: Tab walks
        // them, Enter / Space opens the one the keyboard is on.
        match chord.code {
            Key::Tab | Key::BackTab => {
                let back = chord.code == Key::BackTab || chord.mods.contains(Mods::SHIFT);
                self.step_property_focus(!back);
                return Vec::new();
            }
            Key::Enter | Key::Char(' ') if chord.mods.is_empty() => {
                if let Some(property) = self.pane_focus {
                    self.toggle_property(property);
                    return Vec::new();
                }
            }
            _ => {}
        }
        // ⌘⌫ (Ctrl+Shift+Backspace on Linux): More ▸ Delete issue…'s key (the
        // desktop's, outside the keymap).
        if chord.code == Key::Backspace && chord.mods == crate::keys::app_mods() {
            return self.begin_delete(id);
        }
        if let Some(action) = self.keymaps.popover.dispatch(chord) {
            return match action {
                PopoverAction::Close => {
                    self.close_pane();
                    Vec::new()
                }
                PopoverAction::ScrollUp => vec![Intent::ScrollDetail(Scroll::Up)],
                PopoverAction::ScrollDown => vec![Intent::ScrollDetail(Scroll::Down)],
                PopoverAction::PageUp => vec![Intent::ScrollDetail(Scroll::PageUp)],
                PopoverAction::PageDown => vec![Intent::ScrollDetail(Scroll::PageDown)],
                PopoverAction::ScrollHome => vec![Intent::ScrollDetail(Scroll::Top)],
                PopoverAction::MoveLeft => self.move_command(id, false, false),
                PopoverAction::MoveRight => self.move_command(id, true, false),
                PopoverAction::OpenWorkspace => {
                    let ws = self.model.card(id).and_then(|c| c.assignee.clone());
                    let out = self.open_workspace(ws);
                    if !out.is_empty() {
                        self.close_pane();
                    }
                    out
                }
                PopoverAction::OpenPr => self.open_pr(id),
            };
        }
        match desktop_key(chord) {
            Some(DesktopKey::Plain('s')) => self.start(id),
            Some(DesktopKey::Plain('a')) => self.begin_assign(id),
            Some(DesktopKey::Plain('e')) => self.begin_edit(id),
            Some(DesktopKey::Shifted('e')) => vec![Intent::OpenInEditor(id.to_string())],
            _ => Vec::new(),
        }
    }

    fn workspace_dropdown_key(&mut self, cursor: usize, chord: KeyChord) -> Vec<Intent> {
        let n = self.workspace_options().len();
        match chord.code {
            Key::Esc | Key::Char('q') | Key::Char('f') => self.mode = self.rest(),
            Key::Up | Key::Char('k') if n > 0 => {
                self.mode = Mode::WorkspaceDropdown {
                    cursor: if cursor == 0 { n - 1 } else { cursor - 1 },
                }
            }
            Key::Down | Key::Char('j') if n > 0 => {
                self.mode = Mode::WorkspaceDropdown {
                    cursor: (cursor + 1) % n,
                }
            }
            Key::Enter | Key::Char(' ') => return self.choose_workspace_option(cursor),
            Key::Char('c') => {
                self.mode = self.rest();
                return self.set_workspace_filter(None);
            }
            _ => {}
        }
        Vec::new()
    }

    /// Commit workspace option `ix` (a click or Enter) and close the dropdown.
    pub fn choose_workspace_option(&mut self, ix: usize) -> Vec<Intent> {
        self.mode = self.rest();
        match self.workspace_options().get(ix) {
            Some(opt) => self.set_workspace_filter(opt.filter.clone()),
            None => Vec::new(),
        }
    }

    fn workflow_dropdown_key(&mut self, cursor: usize, chord: KeyChord) -> Vec<Intent> {
        let n = self.workflow_options().len();
        match chord.code {
            Key::Esc | Key::Char('q') | Key::Char('w') => self.mode = self.rest(),
            Key::Up | Key::Char('k') if n > 0 => {
                self.mode = Mode::WorkflowDropdown {
                    cursor: if cursor == 0 { n - 1 } else { cursor - 1 },
                }
            }
            Key::Down | Key::Char('j') if n > 0 => {
                self.mode = Mode::WorkflowDropdown {
                    cursor: (cursor + 1) % n,
                }
            }
            Key::Enter | Key::Char(' ') => self.choose_workflow_option(cursor),
            Key::Char('c') => {
                self.mode = self.rest();
                self.set_workflow_filter(None);
            }
            _ => {}
        }
        Vec::new()
    }

    /// Commit workflow option `ix` and close the dropdown.
    pub fn choose_workflow_option(&mut self, ix: usize) {
        self.mode = self.rest();
        if let Some(opt) = self.workflow_options().get(ix) {
            self.set_workflow_filter(opt.filter.clone());
        }
    }

    fn assign_key(&mut self, id: &str, cursor: usize, chord: KeyChord) -> Vec<Intent> {
        let n = self.input.workspaces.len();
        match chord.code {
            Key::Esc | Key::Char('q') => self.mode = self.rest(),
            Key::Up | Key::Char('k') if n > 0 => {
                self.mode = Mode::AssignPicker {
                    id: id.to_string(),
                    cursor: if cursor == 0 { n - 1 } else { cursor - 1 },
                }
            }
            Key::Down | Key::Char('j') if n > 0 => {
                self.mode = Mode::AssignPicker {
                    id: id.to_string(),
                    cursor: (cursor + 1) % n,
                }
            }
            Key::Enter | Key::Char(' ') => return self.choose_assignee(id, cursor),
            _ => {}
        }
        Vec::new()
    }

    /// Assign `id` to declared workspace `ix` (Enter or a click in the picker).
    pub fn choose_assignee(&mut self, id: &str, ix: usize) -> Vec<Intent> {
        self.mode = self.rest();
        match self.input.workspaces.get(ix) {
            Some(ws) => vec![Intent::Command(CommandKind::AssignIssue {
                id: id.to_string(),
                workspace: ws.clone(),
            })],
            None => Vec::new(),
        }
    }

    // ---- actions ----------------------------------------------------------

    pub fn open_workspace(&mut self, assignee: Option<String>) -> Vec<Intent> {
        match assignee {
            Some(workspace) => vec![Intent::Command(CommandKind::FocusWorkspace { workspace })],
            None => {
                self.status = Some("no workspace assigned to this card".into());
                Vec::new()
            }
        }
    }

    pub fn start(&mut self, id: &str) -> Vec<Intent> {
        // Someone else's (or an unassigned) issue on a shared remote tracker
        // isn't offered: say why and how to claim it instead of dispatching a
        // start the daemon would refuse.
        if let Some(why) = self.model.card(id).and_then(IssueCard::start_refusal) {
            self.status = Some(why);
            return Vec::new();
        }
        vec![Intent::Command(CommandKind::StartIssue { id: id.to_string() })]
    }

    pub fn begin_assign(&mut self, id: &str) -> Vec<Intent> {
        if self.input.workspaces.is_empty() {
            self.status = Some("this project declares no workspaces".into());
            return Vec::new();
        }
        let current = self.model.card(id).and_then(|c| c.assignee.clone());
        let cursor = current
            .and_then(|ws| self.input.workspaces.iter().position(|w| *w == ws))
            .unwrap_or(0);
        self.mode = Mode::AssignPicker {
            id: id.to_string(),
            cursor,
        };
        Vec::new()
    }

    /// New issue (`n`, the toolbar's): the window's New task dialog, over
    /// the board.
    pub fn begin_add(&mut self) -> Vec<Intent> {
        vec![Intent::Command(CommandKind::NewIssue)]
    }

    /// The workflows New task offers and the project's default among them,
    /// from the board's read.
    pub fn new_task_workflows(&self) -> (Vec<shelbi_core::Workflow>, String) {
        (self.input.workflows.clone(), self.input.default_workflow_name.clone())
    }

    /// The board rules a new tracker issue meets, as the last board read
    /// gave them ([`shelbi_app::board::BoardProject::new_issue`]).
    pub fn new_task_rules(&self) -> Option<shelbi_core::matching::NewIssueOptions> {
        self.input.new_issue.clone()
    }

    /// Edit `id`'s body (`e`, More > Edit description, the palette's Edit):
    /// the pane shows it and its body editor takes the keys. There is no
    /// Save: the draft saves itself (`issue_edit`), and the editor shows the
    /// draft, so text left unsaved earlier comes back.
    pub fn begin_edit(&mut self, id: &str) -> Vec<Intent> {
        let Some(snap) = self.snapshot(id) else {
            return Vec::new();
        };
        issue_edit::lock(&self.edits).open(&snap);
        self.open_detail(id);
        self.mode = Mode::Detail {
            id: id.to_string(),
            editing: true,
        };
        vec![Intent::BeginEdit(id.to_string())]
    }

    /// `id` as the board read it, for the draft store.
    fn snapshot(&self, id: &str) -> Option<Snapshot> {
        self.input
            .tasks()
            .iter()
            .find(|tf| tf.task.id == id)
            .map(Snapshot::of)
    }

    /// The user typed: `field` of `id`'s draft is now `text`. It saves after
    /// a pause ([`BoardState::poll_saves`]). A field edited without its
    /// editor having had the keys (a checkbox clicked) starts the draft.
    pub fn edit_text(&mut self, id: &str, field: Field, text: &str, now: std::time::Instant) {
        let snap = self.snapshot(id);
        let mut edits = issue_edit::lock(&self.edits);
        if edits.text(id, field).is_none() {
            if let Some(snap) = &snap {
                edits.open(snap);
            }
        }
        edits.edit(id, field, text, now);
    }

    /// One of `id`'s editors took the keys: its draft opens (or picks up
    /// the one left unsaved), and the board's keys stay out of the way.
    pub fn editor_focused(&mut self, id: &str) {
        if let Some(snap) = self.snapshot(id) {
            issue_edit::lock(&self.edits).open(&snap);
        }
        if let Mode::Detail { id: open, .. } = &self.mode {
            if open == id {
                self.mode = Mode::Detail {
                    id: id.to_string(),
                    editing: true,
                };
            }
        }
    }

    /// The keys left `id`'s editor: what's typed saves now, and the pane
    /// has the keys again. The draft stays open while the task does.
    pub fn editor_blurred(&mut self, id: &str) -> Vec<Intent> {
        if let Mode::Detail { id: open, editing: true } = &self.mode {
            if open == id {
                self.mode = Mode::Detail {
                    id: id.to_string(),
                    editing: false,
                };
            }
        }
        self.flush_edit(id)
    }

    /// The text the editor shows for `id`'s `field`, while it has a draft.
    pub fn draft_text(&self, id: &str, field: Field) -> Option<String> {
        issue_edit::lock(&self.edits).text(id, field).map(str::to_string)
    }

    /// Where `id`'s edits stand, for the detail's quiet feedback.
    pub fn save_status(&self, id: &str) -> SaveStatus {
        issue_edit::lock(&self.edits).status(id)
    }

    /// Save `id`'s draft now (Cmd+S, the editor losing focus). The editor
    /// stays open.
    pub fn flush_edit(&mut self, id: &str) -> Vec<Intent> {
        let job = issue_edit::lock(&self.edits).flush(id);
        job.map(Intent::Save).into_iter().collect()
    }

    /// Leave `id`'s editors (closing the task, opening another): what's
    /// typed is saved, and a draft that can't be is kept for next time.
    pub fn end_edit(&mut self, id: &str) -> Vec<Intent> {
        if let Mode::Detail { id: open, editing: true } = &self.mode {
            if open == id {
                self.mode = Mode::Detail {
                    id: id.to_string(),
                    editing: false,
                };
            }
        }
        let job = issue_edit::lock(&self.edits).close(id);
        job.map(Intent::Save).into_iter().collect()
    }

    /// Send a failed save of `id` again.
    pub fn retry_save(&mut self, id: &str) -> Vec<Intent> {
        let job = issue_edit::lock(&self.edits).retry(id);
        job.map(Intent::Save).into_iter().collect()
    }

    /// Settle a conflict in `id`'s draft.
    pub fn resolve_conflict(&mut self, id: &str, resolution: issue_edit::Resolution) {
        let mut edits = issue_edit::lock(&self.edits);
        if let Some(conflict) = edits.conflict(id) {
            edits.resolve(id, conflict.field, resolution);
        }
    }

    /// The saves due now, across the project's drafts, and the changes held
    /// for a lane that has come free. A lane can free up with no word to this
    /// view: the write may belong to the view it replaced, or another window.
    pub fn poll_saves(&mut self, now: std::time::Instant) -> Vec<Intent> {
        let saves = issue_edit::lock(&self.edits).poll(now);
        let mut out: Vec<Intent> = saves.into_iter().map(Intent::Save).collect();
        let ids: Vec<String> = self.held.keys().cloned().collect();
        for id in ids {
            // Not while this view's own write is unanswered: its answer is on
            // the way, and a change sent before then is refused, not held.
            if !self.change_in_progress(&id) {
                out.extend(self.release_held(&id));
            }
        }
        out
    }

    /// Flush every draft with unsaved work (the view is going away: a
    /// project switch). Saves that fail keep their drafts in the project's
    /// store, which outlives the view.
    pub fn flush_all_edits(&mut self) -> Vec<Intent> {
        let mut edits = issue_edit::lock(&self.edits);
        let ids: Vec<String> = edits.unsaved().into_iter().map(|(id, _)| id).collect();
        ids.iter().filter_map(|id| edits.flush(id)).map(Intent::Save).collect()
    }

    /// The text changes the editor must apply (a read changed the stored
    /// text under the draft).
    pub fn take_text_updates(&mut self) -> Vec<issue_edit::Update> {
        issue_edit::lock(&self.edits).take_updates()
    }

    /// A save's answer, recorded off the UI thread (the store is shared), so
    /// it lands even when the view that sent it is gone.
    pub fn record_save(
        edits: &SharedEdits,
        job: &SaveJob,
        result: Result<Option<ExpectedState>, ExecError>,
    ) {
        issue_edit::lock(edits).finish(job, result, std::time::Instant::now());
    }

    /// The store a save's answer goes to ([`BoardState::record_save`]).
    pub fn edits(&self) -> SharedEdits {
        self.edits.clone()
    }

    /// A save of `id` finished: re-read, and send what waited for it.
    pub fn finish_save(&mut self, id: &str) -> Vec<Intent> {
        let mut out = vec![Intent::Refresh];
        out.extend(self.release_held(id));
        out
    }

    /// A save from the external editor: the body as the user wrote it there,
    /// saved at once (and shown in the in-place editor if it's open on it).
    pub fn save_external_edit(&mut self, id: &str, body: String) -> Vec<Intent> {
        let snap = self.snapshot(id);
        let mut edits = issue_edit::lock(&self.edits);
        let opened_here = !edits.has_draft(id);
        if opened_here {
            let Some(snap) = snap else {
                drop(edits);
                self.status = Some(format!("{id} is no longer on the board"));
                return Vec::new();
            };
            edits.open(&snap);
        }
        edits.edit_from_elsewhere(id, Field::Body, &body, std::time::Instant::now());
        let job = if opened_here { edits.close(id) } else { edits.flush(id) };
        job.map(Intent::Save).into_iter().collect()
    }

    /// The mutations held for `id`'s lane, once it is free.
    fn release_held(&mut self, id: &str) -> Vec<Intent> {
        if issue_edit::lock(&self.edits).busy(id) {
            return Vec::new();
        }
        self.held
            .remove(id)
            .unwrap_or_default()
            .into_iter()
            .map(Intent::Command)
            .collect()
    }

    fn load_more(&mut self) -> Vec<Intent> {
        if self.model.has_more_done {
            vec![Intent::LoadMore]
        } else {
            Vec::new()
        }
    }

    #[cfg(test)]
    pub fn closed_cursor(&self) -> Option<&str> {
        self.input.closed.next_cursor()
    }

    // ---- mutations --------------------------------------------------------

    /// Turn an issue command into a job to send, capturing the state the user
    /// is looking at and marking the card pending. One mutation per issue at a
    /// time: a second one while the first is in flight is refused here. One
    /// asked for while the issue's draft is saving, or has typing not yet
    /// saved (which is sent first), is held and comes back as an
    /// [`Intent::Command`] once the save lands.
    ///
    /// `EditIssue` (the palette's, `e`) opens the in-place editor.
    pub fn begin_mutation(&mut self, kind: &CommandKind) -> Result<MutationJob, Vec<Intent>> {
        let (id, label, to_status, to_slot) = match kind {
            CommandKind::MoveIssue { id, to_status } => {
                let column = self.model.columns.iter().find(|c| &c.status_id == to_status);
                let label = column.map_or(to_status.clone(), |c| c.label.clone());
                let merge = column.is_some_and(|c| {
                    self.drop_target_status(id, &c.status_id, c.category)
                        == DropTarget::Move { merge: true }
                });
                let label = if merge {
                    format!("Moving to {label} (gated merge)…")
                } else {
                    format!("Moving to {label}…")
                };
                (id.clone(), label, Some(to_status.clone()), None)
            }
            CommandKind::StartIssue { id } => (id.clone(), "Starting…".to_string(), None, None),
            CommandKind::AssignIssue { id, workspace } => {
                (id.clone(), format!("Assigning to @{workspace}…"), None, None)
            }
            CommandKind::EditIssue { id } => return Err(self.begin_edit(id)),
            CommandKind::PrioritizeIssue { id, position } => {
                (id.clone(), "Reordering…".to_string(), None, Some(*position))
            }
            CommandKind::SetIssueWorkflow { id, workflow } => {
                (id.clone(), format!("Moving to the {workflow} workflow…"), None, None)
            }
            CommandKind::DeleteIssue { id } => {
                (id.clone(), self.delete_effect(id).progress_label().to_string(), None, None)
            }
            CommandKind::MoveIssueHome { id, to } => (id.clone(), issue_home::progress_label(*to).to_string(), None, None),
            CommandKind::AddIssue { title, .. } => {
                if self.pending.contains_key(ADD_KEY) {
                    self.status = Some("an issue is already being added".into());
                    return Err(Vec::new());
                }
                self.pending.insert(
                    ADD_KEY.to_string(),
                    Pending {
                        label: "Adding…".into(),
                        sent_from: ExpectedState {
                            status: String::new(),
                            updated_at: String::new(),
                        },
                        read_from: ExpectedState {
                            status: String::new(),
                            updated_at: String::new(),
                        },
                        landed: None,
                        to_status: None,
                        to_slot: None,
                        to_workflow: None,
                        renumbers: Vec::new(),
                        acked: false,
                        deleting: None,
                        landed_note: None,
                        prev: None,
                    },
                );
                self.status = Some(format!("adding “{title}”…"));
                return Ok(self.sending(MutationJob {
                    id: ADD_KEY.to_string(),
                    kind: kind.clone(),
                    expected: None,
                    ticket: None,
                }));
            }
            _ => return Err(Vec::new()),
        };
        // A change the daemon hasn't answered yet blocks a second one; an
        // acked one whose landed state we know is followed on from that state.
        if self.change_in_progress(&id) {
            self.status = Some(format!("{id}: a change is already in progress"));
            return Err(Vec::new());
        }
        // The draft's lane: typing not yet saved goes first, and a save
        // that's out finishes first; this change waits its turn.
        let (flushed, busy) = {
            let mut edits = issue_edit::lock(&self.edits);
            let flushed = edits.flush(&id);
            let busy = edits.busy(&id);
            (flushed, busy)
        };
        if busy {
            self.held.entry(id.clone()).or_default().push(kind.clone());
            self.status = Some(format!("{id}: waiting for the save in progress"));
            return Err(flushed.map(Intent::Save).into_iter().collect());
        }
        let seen = self.model.card(&id).map(IssueCard::expected);
        let expected = seen.map(|seen| {
            let own = self.own_expected(&id, seen);
            issue_edit::lock(&self.edits).expected(&id, own)
        });
        let Some(sent_from) = expected.clone() else {
            self.status = Some(format!("{id} is no longer on the board"));
            return Err(vec![Intent::Refresh]);
        };
        // The card's priority may have shifted under a sibling's in-flight
        // change; wait for it to land so the state sent is the real one.
        if let Some(column) = self.renumbering(&id, &sent_from.status) {
            self.status = Some(format!(
                "{id}: waiting for the last change in {column} to land; try again in a moment"
            ));
            return Err(Vec::new());
        }
        let mut renumbers = match kind {
            CommandKind::MoveIssue { .. }
            | CommandKind::StartIssue { .. }
            | CommandKind::PrioritizeIssue { .. }
            | CommandKind::DeleteIssue { .. } => vec![sent_from.status.clone()],
            _ => Vec::new(),
        };
        // A follow-up on this client's own landed change: until the reads
        // catch up, the card still shows where that change put it, its
        // columns still wait, and a failure puts it back.
        let to_workflow = match kind {
            CommandKind::SetIssueWorkflow { workflow, .. } => Some(workflow.clone()),
            _ => None,
        };
        let prev = self.pending.remove(&id).map(Box::new);
        let to_workflow = to_workflow.or_else(|| prev.as_ref().and_then(|p| p.to_workflow.clone()));
        let (read_from, to_status, to_slot) = match &prev {
            Some(p) => {
                for column in &p.renumbers {
                    if !renumbers.contains(column) {
                        renumbers.push(column.clone());
                    }
                }
                let to_slot = if to_status.is_none() { to_slot.or(p.to_slot) } else { None };
                (p.read_from.clone(), to_status.or_else(|| p.to_status.clone()), to_slot)
            }
            None => (sent_from.clone(), to_status, to_slot),
        };
        self.notices.remove(&id);
        let ticket = issue_edit::lock(&self.edits).begin_write(&id, &sent_from);
        self.pending.insert(
            id.clone(),
            Pending {
                label,
                sent_from,
                read_from,
                landed: None,
                to_status,
                to_slot,
                to_workflow,
                renumbers,
                acked: false,
                deleting: match kind {
                    CommandKind::DeleteIssue { id } => Some(self.delete_effect(id)),
                    _ => None,
                },
                landed_note: match kind {
                    CommandKind::MoveIssueHome { id, to } => Some(issue_home::done_line(id, *to, self.input.tracker)),
                    CommandKind::SetIssueWorkflow { id, workflow } => issue_home::workflow_note(&self.input, id, workflow),
                    _ => None,
                },
                prev,
            },
        );
        self.rebuild();
        Ok(self.sending(MutationJob {
            id,
            kind: kind.clone(),
            expected,
            ticket,
        }))
    }

    /// A mutation about to go out. A test keeps it, to answer it later
    /// ([`BoardState::answer`]).
    fn sending(&mut self, job: MutationJob) -> MutationJob {
        #[cfg(test)]
        self.sent.insert(job.id.clone(), job.clone());
        job
    }

    /// Answer a mutation sent earlier, as its worker does: record it, then
    /// tell the view.
    #[cfg(test)]
    fn answer(&mut self, id: &str, result: Result<Option<ExpectedState>, ExecError>) -> Vec<Intent> {
        let job = self.sent.remove(id).expect("a mutation of this issue was sent");
        Self::record_mutation(&self.edits, &job, &result);
        self.finish_mutation(id, result)
    }

    /// Whether `id` has a change this view must hear about before it can send
    /// another.
    fn change_in_progress(&self, id: &str) -> bool {
        self.pending.get(id).is_some_and(|p| !p.acked || p.landed.is_none())
    }

    /// A mutation's answer, recorded off the UI thread like a save's
    /// ([`BoardState::record_save`]): it frees the issue's lane in the shared
    /// store even when the view that sent it is gone.
    pub fn record_mutation(
        edits: &SharedEdits,
        job: &MutationJob,
        result: &Result<Option<ExpectedState>, ExecError>,
    ) {
        if let Some(ticket) = &job.ticket {
            let landed = result.as_ref().ok().cloned().flatten();
            issue_edit::lock(edits).end_write(ticket, landed);
        }
    }

    /// The daemon answered `id`'s mutation, and the worker has recorded it
    /// ([`BoardState::record_mutation`]). An ack leaves the card pending
    /// until a read shows the change, holding the state the daemon says the
    /// change landed at, so the card's next mutation can be sent against it
    /// at once (the card shows in the landed status meanwhile). A refusal
    /// (another client changed it first) or failure clears the pending state
    /// (back to the acked change it followed, if any), pins the daemon's
    /// message on the card, and re-reads so the board shows the real state.
    pub fn finish_mutation(
        &mut self,
        id: &str,
        result: Result<Option<ExpectedState>, ExecError>,
    ) -> Vec<Intent> {
        let released = self.release_held(id);
        let deleting = self.pending.get(id).and_then(|p| p.deleting);
        let landed_note = self.pending.get(id).and_then(|p| p.landed_note.clone());
        match result {
            Ok(_) if deleting.is_some() => {
                // Done: the card leaves the board (the read catches up
                // later), and the pane on it closes, the board's selection
                // on its neighbour.
                if let Some(p) = self.pending.get_mut(id) {
                    p.acked = true;
                    p.prev = None;
                    p.landed = None;
                    p.to_status = None;
                    p.to_slot = None;
                    p.to_workflow = None;
                }
                if self.pane.as_deref() == Some(id) {
                    self.close_pane();
                }
                let effect = deleting.unwrap_or_else(|| self.delete_effect(id));
                self.status = Some(effect.done_line(id));
                self.rebuild();
            }
            Ok(landed) => {
                if let Some(p) = self.pending.get_mut(id) {
                    p.acked = true;
                    p.prev = None;
                    if let Some(landed) = landed.filter(|_| id != ADD_KEY) {
                        // A reorder stays where its slot overlay put it.
                        if p.to_slot.is_none() {
                            p.to_status = Some(landed.status.clone());
                        }
                        p.landed = Some(landed);
                        self.rebuild();
                    }
                }
                if id == ADD_KEY {
                    self.status = Some("issue added".into());
                }
                if let Some(note) = landed_note {
                    self.status = Some(note);
                }
            }
            Err(e) => {
                if let Some(prev) = self.pending.remove(id).and_then(|p| p.prev) {
                    self.pending.insert(id.to_string(), *prev);
                }
                let message = match &e {
                    ExecError::Conflict(detail) => {
                        format!("Not applied: it changed elsewhere ({detail})")
                    }
                    ExecError::NotFound(_) => "Not applied: the issue no longer exists".to_string(),
                    ExecError::Backend(msg) | ExecError::ShuttingDown(msg) => msg.clone(),
                    ExecError::NoAnswer => e.to_string(),
                };
                if id == ADD_KEY {
                    self.status = Some(format!("add failed: {message}"));
                } else if let Some(effect) = deleting {
                    self.status = Some(format!("{id}: {}: {message}", effect.failed_line()));
                    self.notices.insert(id.to_string(), message);
                } else {
                    self.status = Some(format!("{id}: {message}"));
                    self.notices.insert(id.to_string(), message);
                }
                // Drop the overlay: the card snaps back to where it is.
                self.rebuild();
            }
        }
        let mut out = vec![Intent::Refresh];
        out.extend(released);
        out
    }

    /// The state a mutation of `id` should expect, given the state the user
    /// acted on (`seen`). When `seen` predates this client's own acked change
    /// to the card (it lies between the read that change was sent from and
    /// the state it landed at), the daemon already holds the landed state, so
    /// that is what to send. Anything else, such as an editor opened on a
    /// state from before another client's change, is sent as seen, and a
    /// change made elsewhere is still refused.
    fn own_expected(&self, id: &str, seen: ExpectedState) -> ExpectedState {
        match self.pending.get(id) {
            Some(Pending {
                acked: true,
                landed: Some(landed),
                read_from,
                ..
            }) if revision_at_or_after(&seen.updated_at, &read_from.updated_at)
                && revision_at_or_after(&landed.updated_at, &seen.updated_at) =>
            {
                landed.clone()
            }
            _ => seen,
        }
    }

    /// The label of the stored column `status` when another card's in-flight
    /// change is renumbering it.
    fn renumbering(&self, id: &str, status: &str) -> Option<String> {
        self.pending
            .iter()
            .any(|(other, p)| other != id && p.renumbers.iter().any(|c| c == status))
            .then(|| {
                self.model
                    .columns
                    .iter()
                    .find(|c| c.status_id == status)
                    .map_or_else(|| status.to_string(), |c| c.label.clone())
            })
    }

    // ---- reorder ----------------------------------------------------------

    /// `Shift+k` / `Shift+j`: trade places with the visible neighbour, through
    /// the registry's `PrioritizeIssue` (the TUI's reorder keys, same slot).
    fn reorder_key(&mut self, id: &str, down: bool) -> Vec<Intent> {
        let Some((col, row)) = self.model.position(id) else {
            return Vec::new();
        };
        let cards = &self.model.columns[col].cards;
        let neighbour = if down {
            cards.get(row + 1)
        } else {
            row.checked_sub(1).and_then(|r| cards.get(r))
        };
        let Some(target) = neighbour.map(|c| c.id.clone()) else {
            return Vec::new();
        };
        match self.drop_target(id, col) {
            DropTarget::Refused(msg) => {
                self.status = Some(format!("{id}: can't reorder here: {msg}"));
                Vec::new()
            }
            _ => self.reorder_to(id, Some(&target)),
        }
    }

    /// A `PrioritizeIssue` landing `id` where `target` sits (the bottom for
    /// `None`), or nothing when that is where it already is.
    fn reorder_to(&mut self, id: &str, target: Option<&str>) -> Vec<Intent> {
        let tasks = self.input.tasks();
        let Some(position) = board::reorder_slot(&tasks, id, target) else {
            self.status = Some(format!("{id}: can't reorder against that card"));
            return Vec::new();
        };
        if board::current_slot(&tasks, id) == Some(position) {
            return Vec::new();
        }
        vec![Intent::Command(CommandKind::PrioritizeIssue {
            id: id.to_string(),
            position,
        })]
    }

    // ---- drag and drop ----------------------------------------------------

    /// A drag of `id` started. Returns false (and the view starts no drag) for
    /// a card with a change in flight.
    pub fn begin_drag(&mut self, id: &str) -> bool {
        if self.pending.contains_key(id) {
            return false;
        }
        if let Some((c, r)) = self.model.position(id) {
            self.select(c, r);
        }
        self.dragging = Some(id.to_string());
        true
    }

    pub fn dragging(&self) -> Option<&str> {
        self.dragging.as_deref()
    }

    /// The drag ended without a drop on the board.
    pub fn end_drag(&mut self) {
        self.dragging = None;
    }

    /// What dropping `id` on column `col` does ([`board::drop_target`]).
    pub fn drop_target(&self, id: &str, col: usize) -> DropTarget {
        match self.model.columns.get(col) {
            Some(c) => self.drop_target_status(id, &c.status_id, c.category),
            None => DropTarget::Refused("no such column".to_string()),
        }
    }

    fn drop_target_status(
        &self,
        id: &str,
        status_id: &str,
        category: shelbi_core::StatusCategory,
    ) -> DropTarget {
        if self.pending.contains_key(id) {
            return DropTarget::Refused("a change is already in progress".to_string());
        }
        let tasks = self.input.tasks();
        match tasks.iter().find(|tf| tf.task.id == id) {
            Some(tf) => board::drop_target(self.input.rules(), &tf.task, status_id, category),
            None => DropTarget::Refused("it is no longer on the board".to_string()),
        }
    }

    /// `id` was dropped on column `col`'s body (not on a card): a move, or in
    /// its own column a reorder to the bottom.
    pub fn drop_on_column(&mut self, id: &str, col: usize) -> Vec<Intent> {
        self.dragging = None;
        self.status = None;
        match self.drop_target(id, col) {
            DropTarget::Move { .. } => vec![Intent::Command(CommandKind::MoveIssue {
                id: id.to_string(),
                to_status: self.model.columns[col].status_id.clone(),
            })],
            DropTarget::Reorder => self.reorder_to(id, None),
            DropTarget::Refused(msg) => {
                let label = self
                    .model
                    .columns
                    .get(col)
                    .map_or_else(String::new, |c| c.label.clone());
                self.status = Some(format!("{id} can't move to {label}: {msg}"));
                Vec::new()
            }
        }
    }

    /// `id` was dropped on the card `target` in column `col`: in its own
    /// column it takes `target`'s place; elsewhere it is a column drop.
    pub fn drop_on_card(&mut self, id: &str, col: usize, target: &str) -> Vec<Intent> {
        if self.drop_target(id, col) != DropTarget::Reorder {
            return self.drop_on_column(id, col);
        }
        self.dragging = None;
        self.status = None;
        self.reorder_to(id, Some(target))
    }
}

/// `id`'s stored column, in priority order, with `id` moved to `slot`: the
/// order a reorder lands (the store's `set_task_priority`).
/// Is revision `a` (an RFC3339 `updated_at`) the same as or later than `b`?
/// Unparseable revisions compare only as equal.
fn revision_at_or_after(a: &str, b: &str) -> bool {
    match (
        chrono::DateTime::parse_from_rfc3339(a),
        chrono::DateTime::parse_from_rfc3339(b),
    ) {
        (Ok(a), Ok(b)) => a >= b,
        _ => a == b,
    }
}

fn reordered_column(tasks: &[shelbi_state::IssueFile], id: &str, slot: u32) -> Vec<String> {
    let Some(card) = tasks.iter().find(|tf| tf.task.id == id) else {
        return Vec::new();
    };
    let mut column: Vec<&shelbi_state::IssueFile> = tasks
        .iter()
        .filter(|tf| tf.task.column == card.task.column)
        .collect();
    column.sort_by(|a, b| {
        a.task
            .priority
            .cmp(&b.task.priority)
            .then_with(|| a.task.id.cmp(&b.task.id))
    });
    let mut ids: Vec<String> = column.into_iter().map(|tf| tf.task.id.clone()).collect();
    if let Some(from) = ids.iter().position(|o| o == id) {
        let moved = ids.remove(from);
        let at = (slot as usize).min(ids.len());
        ids.insert(at, moved);
    }
    ids
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use shelbi_app::board::{BoardOutcome, BoardProject};
    use shelbi_core::{Column, Issue};
    use shelbi_state::IssueFile;

    pub(crate) fn issue(id: &str, status: &str) -> IssueFile {
        let at = chrono::DateTime::parse_from_rfc3339("2026-10-01T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        IssueFile {
            task: Issue {
                id: id.into(),
                title: format!("Issue {id}"),
                column: Column::from_status_id(status),
                priority: 0,
                assigned_to: None,
                workflow: None,
                branch: None,
                pr: None,
                depends_on: Vec::new(),
                prefers_machine: None,
                zen: None,
                launch: None,
                created_at: at,
                updated_at: at,
                params: Default::default(),
            },
            body: format!("Body of {id}"),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    pub(crate) fn read(tasks: Vec<IssueFile>) -> BoardRead {
        BoardRead {
            project: Some(BoardProject {
                default_workflow_name: "default".into(),
                display_name: Some("Demo".into()),
                workspaces: vec!["alpha".into(), "bravo".into()],
                ownership: shelbi_state::OwnershipGate::Unrestricted,
                start_rules: Default::default(),
                remote_search: false,
                tracker: Default::default(),
                connection: None,
                new_issue: None,
            }),
            state_snapshot: None,
            workflows: Ok(vec![shelbi_core::default_workflow()]),
            project_statuses: Ok(shelbi_core::default_project_statuses()),
            board: BoardOutcome::Warm {
                banner: None,
                base_tasks: tasks,
            },
            estimates: None,
            sessions: None,
            membership: None,
        }
    }

    /// The shipped keymaps (no `keys.yaml`), so the test sees the TUI defaults.
    fn default_keymaps() -> Keymaps {
        // A buffered, empty `keys.yaml`: the defaults, without reading the
        // machine's live configuration.
        let (km, diags) = shelbi_state::keymap::validate_keymaps_yaml("{}", None);
        assert!(diags.is_empty(), "{diags:?}");
        km
    }

    /// A board with its own draft store (the process's is shared across
    /// tests running at once).
    fn fresh_board() -> BoardState {
        BoardState::with_edits("demo", default_keymaps(), Default::default())
    }

    fn board(tasks: Vec<IssueFile>) -> BoardState {
        let mut b = fresh_board();
        b.apply_open(read(tasks));
        b.apply_closed(Err("history read failed".into()));
        b
    }

    fn key(s: &str) -> KeyChord {
        KeyChord::parse(s).unwrap()
    }

    fn press(b: &mut BoardState, s: &str) -> Vec<Intent> {
        b.handle_key(key(s)).unwrap_or_default()
    }

    #[test]
    fn one_refresh_folds_both_reads_with_one_rebuild() {
        let mut b = board(vec![issue("A", "todo")]);
        let before = b.generation();
        let done = ClosedPage {
            issues: vec![issue("D", "done")],
            next_cursor: None,
            stale: None,
        };
        b.apply_reads(Some(read(vec![issue("A", "todo"), issue("B", "todo")])), Some(Ok(done)));
        assert_eq!(b.generation(), before + 1, "one rebuild");
        assert!(b.model().card("B").is_some() && b.model().card("D").is_some());
        b.apply_reads(None, None);
        assert_eq!(b.generation(), before + 1, "nothing read, nothing rebuilt");
    }

    #[test]
    fn search_narrows_the_cards_and_combines_with_the_filters() {
        let mut tasks = vec![issue("A", "todo"), issue("B", "todo"), issue("C", "in-progress")];
        tasks[0].task.title = "Restyle the command palette".into();
        tasks[1].task.assigned_to = Some("alpha".into());
        tasks[1].task.branch = Some("jlong/palette-keys".into());
        tasks[2].task.title = "Palette search".into();
        tasks[2].task.assigned_to = Some("alpha".into());
        let mut b = board(tasks);
        let visible = |b: &BoardState| -> Vec<String> {
            b.model().columns.iter().flat_map(|c| c.cards.iter().map(|k| k.id.clone())).collect()
        };
        b.set_search("palette");
        assert_eq!(visible(&b), ["A", "B", "C"], "title or branch, any case");
        assert!(b.status.is_none(), "typing leaves no status note");
        b.set_search("command");
        assert_eq!(visible(&b), ["A"]);
        // The selection follows the board: a card outside the search can't
        // stay selected, so it lands on the first match.
        assert_eq!(b.selected_card().map(|c| c.id.as_str()), Some("A"));
        b.set_search("palette");
        let _ = b.set_workspace_filter(Some(WorkspaceFilter::Workspace("alpha".into())));
        assert_eq!(visible(&b), ["B", "C"], "search and workspace filter combine");
        let _ = b.set_workspace_filter(None);
        b.set_workflow_filter(Some("default".into()));
        assert_eq!(visible(&b), ["A", "B", "C"], "and the workflow filter");
    }

    /// A fake GitHub search: every query finds `found`, 31 in all (two pages).
    struct FakeSearch {
        found: Vec<IssueFile>,
    }

    impl shelbi_app::board_search::SearchClient for FakeSearch {
        fn search(
            &self,
            _project: &str,
            _query: &str,
            page: u32,
        ) -> Result<shelbi_app::board_search::SearchPage, shelbi_app::board_search::SearchFailure> {
            let issues = if page == 1 { self.found.clone() } else { vec![issue("D-2", "done")] };
            Ok(shelbi_app::board_search::SearchPage { issues, total: 31 })
        }
    }

    /// Wait for the worker's answer and fold it in.
    fn settle(b: &mut BoardState, worker: &SearchWorker, at: Instant) {
        let resp = worker
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the search answers");
        b.search.apply(resp, at);
        b.search_changed();
    }

    #[test]
    fn a_github_board_searches_github_and_load_more_pages_the_results() {
        use shelbi_app::board_search::DEBOUNCE;
        let mut b = fresh_board();
        let mut r = read(vec![issue("A", "todo"), issue("B", "todo")]);
        r.project.as_mut().unwrap().remote_search = true;
        b.apply_open(r);
        b.apply_closed(Ok(ClosedPage {
            issues: vec![issue("D-1", "done")],
            next_cursor: Some("c1".into()),
            stale: None,
        }));
        b.select(1, 1);
        let before = b.selected_card().map(|c| c.id.clone());
        let worker = SearchWorker::spawn(
            "demo",
            std::sync::Arc::new(FakeSearch {
                found: vec![issue("B", "todo"), issue("OLD", "done")],
            }),
        );
        let t0 = Instant::now();
        b.set_search_at("issue", t0);
        assert!(b.model().search.as_ref().unwrap().searching);
        assert!(!b.pump_search(&worker, t0), "nothing goes out before the pause");
        assert!(b.pump_search(&worker, t0 + DEBOUNCE));
        settle(&mut b, &worker, t0 + DEBOUNCE);
        let ids: Vec<String> = b
            .model()
            .columns
            .iter()
            .flat_map(|c| c.cards.iter().map(|k| k.id.clone()))
            .collect();
        assert_eq!(ids, ["B", "OLD"], "GitHub's matches, beyond the loaded done page");
        assert_eq!(
            b.model().search.as_ref().unwrap().label().as_deref(),
            Some("2 of 31 matches")
        );
        assert_eq!(press(&mut b, "m"), [Intent::LoadMore]);
        assert!(b.search_showing_results(), "so load more pages the results");
        let more = b.search_load_more().expect("page two");
        assert_eq!(more.page, 2);
        worker.send(more);
        settle(&mut b, &worker, t0 + DEBOUNCE);
        assert!(b.model().card("D-2").is_some());

        // Clearing puts the board back: its cards, history cursor, selection.
        b.set_search("");
        assert!(b.model().search.is_none());
        assert!(b.model().card("OLD").is_none());
        assert_eq!(b.closed_cursor(), Some("c1"));
        assert_eq!(b.selected_card().map(|c| c.id.clone()), before);
    }

    #[test]
    fn slash_focuses_the_search_and_esc_clears_it() {
        let mut b = board(vec![issue("A", "todo"), issue("B", "todo")]);
        assert_eq!(press(&mut b, "/"), [Intent::FocusSearch]);
        // Esc with no search leaves the key to the window.
        assert_eq!(b.handle_key(key("esc")), None);
        b.set_search("issue a");
        assert_eq!(b.model().columns.iter().map(|c| c.cards.len()).sum::<usize>(), 1);
        assert_eq!(press(&mut b, "esc"), [Intent::ClearSearchField]);
        assert_eq!(b.search(), "");
        assert_eq!(b.model().columns.iter().map(|c| c.cards.len()).sum::<usize>(), 2);
    }

    #[test]
    fn start_is_withheld_from_a_teammates_card_on_a_remote_tracker() {
        // A shared remote tracker: `A` is the user's, `B` a teammate's. `s`
        // starts `A`, but on `B` it shows the `--take` hint instead.
        let (mut a, mut theirs) = (on_github(issue("A", "todo")), on_github(issue("B", "todo")));
        a.tracker_assignees = vec!["octocat".into()];
        theirs.tracker_assignees = vec!["alice".into()];
        let mut r = read(vec![a, theirs]);
        if let Some(p) = r.project.as_mut() {
            p.ownership = shelbi_state::OwnershipGate::RequireAssignee("octocat".into());
        }
        let mut b = fresh_board();
        b.apply_open(r);
        b.apply_closed(Err("history read failed".into()));

        assert_eq!(b.start("A"), vec![Intent::Command(CommandKind::StartIssue { id: "A".into() })]);
        assert!(b.start("B").is_empty(), "a teammate's card is not started");
        let why = b.status.clone().unwrap_or_default();
        assert!(why.contains("assigned to @alice"), "{why}");
        assert!(why.contains("--take"), "{why}");
    }

    #[test]
    fn hjkl_and_arrows_navigate_like_the_tui() {
        let mut b = board(vec![issue("A", "todo"), issue("B", "todo"), issue("C", "in-progress")]);
        // Column 0 (backlog) is empty; `l` steps right into todo.
        press(&mut b, "l");
        assert_eq!((b.selected_column, b.selected_row), (1, 0));
        press(&mut b, "j");
        assert_eq!(b.selected_card().unwrap().id, "B");
        press(&mut b, "down");
        assert_eq!(b.selected_card().unwrap().id, "A", "j wraps within the column");
        press(&mut b, "right");
        assert_eq!(b.selected_card().unwrap().id, "C");
        press(&mut b, "h");
        assert_eq!(b.selected_column, 1);
        press(&mut b, "h");
        press(&mut b, "h");
        assert_eq!(b.selected_column, b.model().columns.len() - 1, "h wraps to the last column");
    }

    #[test]
    fn move_start_and_assign_keys_emit_registry_commands() {
        let mut b = board(vec![issue("A", "todo")]);
        b.select(1, 0);
        assert_eq!(
            press(&mut b, "L"),
            vec![Intent::Command(CommandKind::MoveIssue {
                id: "A".into(),
                to_status: "in-progress".into()
            })]
        );
        assert_eq!(
            press(&mut b, "H"),
            vec![Intent::Command(CommandKind::MoveIssue {
                id: "A".into(),
                to_status: "backlog".into()
            })]
        );
        assert_eq!(
            press(&mut b, "s"),
            vec![Intent::Command(CommandKind::StartIssue { id: "A".into() })]
        );
        // `a` opens the picker; j + enter picks the second workspace.
        assert!(press(&mut b, "a").is_empty());
        assert!(matches!(b.mode, Mode::AssignPicker { .. }));
        press(&mut b, "j");
        assert_eq!(
            press(&mut b, "enter"),
            vec![Intent::Command(CommandKind::AssignIssue {
                id: "A".into(),
                workspace: "bravo".into()
            })]
        );
        assert_eq!(b.mode, Mode::Board);
    }

    #[test]
    fn board_move_wraps_and_detail_move_clamps() {
        let mut b = board(vec![issue("A", "canceled")]);
        let (c, r) = b.model().position("A").unwrap();
        b.select(c, r);
        // The default workflow's last status is canceled: L wraps to backlog.
        assert_eq!(
            press(&mut b, "L"),
            vec![Intent::Command(CommandKind::MoveIssue {
                id: "A".into(),
                to_status: "backlog".into()
            })]
        );
        press(&mut b, "enter");
        assert_eq!(b.detail_id(), Some("A"));
        assert!(press(&mut b, "L").is_empty(), "the detail never wraps");
        assert!(b.status.as_deref().unwrap().contains("no column to the right"));
        press(&mut b, "esc");
        assert_eq!(b.mode, Mode::Board);
    }

    #[test]
    fn the_pane_stays_up_under_the_boards_menus_and_pickers() {
        let mut b = board(vec![issue("A", "todo"), issue("B", "todo")]);
        b.open_detail("A");
        // The assign picker over it closes back to it, picked or not.
        press(&mut b, "a");
        assert!(matches!(b.mode, Mode::AssignPicker { .. }));
        assert_eq!(b.detail_id(), Some("A"), "the pane is still up under the picker");
        press(&mut b, "esc");
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false });
        press(&mut b, "a");
        let out = press(&mut b, "enter");
        assert!(matches!(out.as_slice(), [Intent::Command(CommandKind::AssignIssue { .. })]));
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false }, "assigning keeps the pane");
        // A filter menu too.
        b.open_workflow_dropdown();
        assert_eq!(b.detail_id(), Some("A"));
        b.close_overlay();
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false }, "the menu goes first");
        b.close_overlay();
        assert_eq!((b.mode.clone(), b.detail_id()), (Mode::Board, None), "then the pane");
        // Opening another card while one is up switches the one pane.
        b.open_detail("A");
        b.open_detail("B");
        assert_eq!(b.detail_id(), Some("B"));
        press(&mut b, "esc");
        assert_eq!((b.mode.clone(), b.detail_id()), (Mode::Board, None));
    }

    #[test]
    fn p_and_more_open_the_tasks_pr_and_a_card_with_none_says_so() {
        let url = "https://github.com/o/r/pull/2137";
        let mut with_pr = issue("A", "review");
        with_pr.task.pr = Some(shelbi_core::IssuePr::new(2137, Some(url.into())));
        let mut b = board(vec![with_pr, issue("B", "review")]);

        b.open_detail("A");
        assert!(b.pane_actions().contains(&PaneAction::OpenPr));
        let out = press(&mut b, "p");
        assert!(matches!(out.as_slice(), [Intent::OpenUrl(u)] if u == url), "{out:?}");
        assert_eq!(b.detail_id(), Some("A"), "the pane stays");

        b.open_detail("B");
        assert!(!b.pane_actions().contains(&PaneAction::OpenPr), "nothing to open, not offered");
        assert!(press(&mut b, "p").is_empty());
        assert_eq!(b.status.as_deref(), Some("B has no pull request to open"));
    }

    #[test]
    fn more_lists_what_the_task_allows_and_runs_it_on_the_pane() {
        let mut assigned = issue("A", "todo");
        assigned.task.assigned_to = Some("alpha".into());
        let mut b = board(vec![assigned, issue("B", "todo")]);
        assert!(b.pane_actions().is_empty(), "no pane, no menu");
        b.toggle_pane_menu();
        assert_eq!(b.mode, Mode::Board, "More needs a pane");

        b.open_detail("B");
        use PaneAction::*;
        assert_eq!(
            b.pane_actions(),
            vec![MoveLeft, MoveRight, Start, Assign, EditDescription, OpenInEditor, Delete],
            "no workspace to open while unassigned; Delete always last"
        );
        b.open_detail("A");
        let actions = b.pane_actions();
        assert_eq!(actions[actions.len() - 2..], [OpenWorkspace, Delete]);

        b.toggle_pane_menu();
        assert_eq!(b.mode, Mode::PaneMenu { cursor: None }, "opening it highlights nothing");
        assert!(press(&mut b, "enter").is_empty(), "Enter with nothing highlighted runs nothing");
        assert_eq!(b.mode, Mode::PaneMenu { cursor: None });
        press(&mut b, "k");
        assert_eq!(b.mode, Mode::PaneMenu { cursor: Some(7) }, "up from nothing is the last row");
        press(&mut b, "j");
        assert_eq!(b.mode, Mode::PaneMenu { cursor: Some(0) }, "down wraps to the first");
        press(&mut b, "esc");
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false }, "Esc closes the menu, not the pane");

        b.toggle_pane_menu();
        press(&mut b, "j");
        press(&mut b, "j");
        press(&mut b, "j");
        assert_eq!(press(&mut b, "enter"), vec![Intent::Command(CommandKind::StartIssue { id: "A".into() })]);
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false });
        b.toggle_pane_menu();
        b.toggle_pane_menu();
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false }, "its button closes it again");

        // Edit description opens the in-place editor on the pane's task.
        b.toggle_pane_menu();
        assert_eq!(b.choose_pane_action(4), vec![Intent::BeginEdit("A".into())]);
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: true });
    }

    #[test]
    fn a_card_menu_lists_the_more_menus_rows_for_its_card() {
        let mut assigned = issue("A", "todo");
        assigned.task.assigned_to = Some("alpha".into());
        let mut b = board(vec![assigned, issue("B", "todo")]);
        // With the pane closed: the right-clicked card's rows, the cursor on it.
        assert!(b.open_card_menu("B"));
        assert_eq!(b.mode, Mode::CardMenu { id: "B".into(), cursor: None }, "a right-click highlights no row");
        assert_eq!(b.selected_card().map(|c| c.id.as_str()), Some("B"), "the board's cursor moves onto it");
        assert_eq!(b.detail_id(), None, "no pane opens");
        b.open_detail("B");
        let b_rows = b.pane_actions();
        assert_eq!(b.actions("B"), b_rows, "the same list as B's More menu");
        b.open_detail("A");
        assert_ne!(b.actions("B"), b.pane_actions(), "A has a workspace to open");
        // With the pane on another card: still B's rows, the pane left as it is.
        assert!(b.open_card_menu("B"));
        assert_eq!(b.actions("B"), b_rows);
        assert_eq!(b.detail_id(), Some("A"));
        // Its keys are the More menu's.
        press(&mut b, "k");
        assert_eq!(b.mode, Mode::CardMenu { id: "B".into(), cursor: Some(b_rows.len() - 1) }, "up: the last row");
        press(&mut b, "j");
        press(&mut b, "j");
        assert_eq!(b.mode, Mode::CardMenu { id: "B".into(), cursor: Some(1) }, "down wraps");
        press(&mut b, "esc");
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false }, "Esc goes back to the pane");
        // Not over a picker or prompt, and not for a card that isn't there.
        b.begin_assign("A");
        assert!(!b.open_card_menu("B"));
        b.close_overlay();
        assert!(!b.open_card_menu("Z"));
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false });
        b.close_pane();
        assert!(b.open_card_menu("B"));
        b.close_overlay();
        assert_eq!(b.mode, Mode::Board, "with no pane, closing goes back to the board");
    }

    #[test]
    fn a_card_menus_action_runs_on_its_card_not_the_panes() {
        let mut b = board(vec![issue("A", "todo"), issue("B", "todo")]);
        b.open_detail("A");
        let ix = |b: &BoardState, a: PaneAction| b.actions("B").iter().position(|x| *x == a).unwrap();

        b.open_card_menu("B");
        let start = ix(&b, PaneAction::Start);
        assert_eq!(b.choose_card_action(start), vec![Intent::Command(CommandKind::StartIssue { id: "B".into() })]);
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false }, "back on A's pane");

        // Enter on a row does the same.
        b.open_card_menu("B");
        for _ in 0..ix(&b, PaneAction::MoveRight) {
            press(&mut b, "j");
        }
        assert!(matches!(
            press(&mut b, "enter").as_slice(),
            [Intent::Command(CommandKind::MoveIssue { id, .. })] if id == "B"
        ));

        // The ones that open UI open it for B: the assign picker, the confirm
        // (over the board, the pane on A under it), the editor (on B's pane).
        b.open_card_menu("B");
        b.choose_card_action(ix(&b, PaneAction::Assign));
        assert!(matches!(&b.mode, Mode::AssignPicker { id, .. } if id == "B"));
        assert_eq!(press(&mut b, "enter"), vec![Intent::Command(CommandKind::AssignIssue {
            id: "B".into(),
            workspace: "alpha".into()
        })]);
        b.open_card_menu("B");
        b.choose_card_action(ix(&b, PaneAction::Delete));
        assert_eq!(b.mode, Mode::ConfirmDelete { id: "B".into() });
        assert_eq!(b.detail_id(), Some("A"));
        assert_eq!(b.confirm_delete(), vec![Intent::Command(CommandKind::DeleteIssue { id: "B".into() })]);
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false });
        b.open_card_menu("B");
        assert_eq!(b.choose_card_action(ix(&b, PaneAction::EditDescription)), vec![Intent::BeginEdit("B".into())]);
        assert_eq!(b.mode, Mode::Detail { id: "B".into(), editing: true }, "B's pane, its editor");
    }

    #[test]
    fn a_card_menus_refused_delete_is_its_cards() {
        let mut busy = issue("W", "in-progress");
        busy.task.assigned_to = Some("alpha".into());
        let mut b = board(vec![busy, issue("A", "todo")]);
        // The pane on A, whose Delete is fine; W's is refused, from its menu.
        b.open_detail("A");
        assert_eq!(b.action_refusal("A", PaneAction::Delete), None);
        let why = b.action_refusal("W", PaneAction::Delete).expect("W is being worked on");
        b.open_card_menu("W");
        let ix = b.actions("W").iter().position(|a| *a == PaneAction::Delete).unwrap();
        assert!(b.choose_card_action(ix).is_empty());
        assert_eq!(b.delete_confirm(), None, "no confirm");
        assert_eq!(b.status.as_deref(), Some(why.as_str()));
    }

    #[test]
    fn a_card_menu_closes_when_its_card_leaves_the_board() {
        let mut b = board(vec![issue("A", "todo"), issue("B", "todo")]);
        b.open_card_menu("B");
        b.apply_open(read(vec![issue("A", "todo")]));
        assert_eq!(b.mode, Mode::Board);
    }

    #[test]
    fn o_without_a_workspace_reports_and_with_one_focuses_it() {
        let mut assigned = issue("A", "todo");
        assigned.task.assigned_to = Some("alpha".into());
        let mut b = board(vec![assigned, issue("B", "todo")]);
        b.select(1, 0);
        assert_eq!(
            press(&mut b, "o"),
            vec![Intent::Command(CommandKind::FocusWorkspace {
                workspace: "alpha".into()
            })]
        );
        b.select(1, 1);
        assert!(press(&mut b, "o").is_empty());
        assert_eq!(b.status.as_deref(), Some("no workspace assigned to this card"));
    }

    #[test]
    fn filters_follow_the_tui_keys() {
        let mut assigned = issue("A", "todo");
        assigned.task.assigned_to = Some("alpha".into());
        let mut b = board(vec![assigned, issue("B", "todo")]);
        press(&mut b, "f");
        assert!(matches!(b.mode, Mode::WorkspaceDropdown { cursor: 0 }));
        press(&mut b, "j");
        let out = press(&mut b, "enter");
        assert_eq!(
            out,
            vec![Intent::PersistWorkspaceFilter(Some(WorkspaceFilter::Workspace(
                "alpha".into()
            )))]
        );
        assert_eq!(b.model().columns[1].cards.len(), 1);
        // `tab` cycles the workflow filter (one workflow: All -> default -> All).
        press(&mut b, "tab");
        assert_eq!(b.filters().workflow.as_deref(), Some("default"));
        press(&mut b, "tab");
        assert_eq!(b.filters().workflow, None);
    }

    #[test]
    fn a_refused_move_pins_the_daemons_message_and_rereads() {
        let mut b = board(vec![issue("A", "todo")]);
        b.select(1, 0);
        let Intent::Command(kind) = press(&mut b, "L").remove(0) else {
            panic!("a command");
        };
        let job = b.begin_mutation(&kind).expect("a job");
        // The job carries the state the user saw, not one re-read at send time.
        assert_eq!(job.expected.as_ref().unwrap().status, "todo");
        assert!(b.pending("A").is_some());
        // A second mutation of the same issue waits for the first.
        assert!(b.begin_mutation(&kind).is_err());

        // Meanwhile another client moved it to review; the daemon refuses.
        let out = b.answer(
            "A",
            Err(ExecError::Conflict(
                "you saw `todo` rev 1, it is now `review` rev 2".into(),
            )),
        );
        assert_eq!(out, vec![Intent::Refresh], "a refusal re-reads the board");
        assert!(b.pending("A").is_none());
        assert!(b.notice("A").unwrap().contains("it is now `review`"));
        // The re-read lands; the card shows where it really is, with the notice.
        let mut moved = issue("A", "review");
        moved.task.updated_at += chrono::Duration::seconds(5);
        b.apply_open(read(vec![moved]));
        let (c, _) = b.model().position("A").unwrap();
        assert_eq!(b.model().columns[c].status_id, "review");
        assert!(b.notice("A").is_some());
        // The card's next action clears it.
        let job = b
            .begin_mutation(&CommandKind::StartIssue { id: "A".into() })
            .unwrap();
        assert_eq!(job.expected.unwrap().status, "review");
        assert!(b.notice("A").is_none());
    }

    #[test]
    fn an_acked_move_stays_pending_until_a_read_shows_it() {
        let mut b = board(vec![issue("A", "todo")]);
        let kind = CommandKind::MoveIssue {
            id: "A".into(),
            to_status: "in-progress".into(),
        };
        b.begin_mutation(&kind).unwrap();
        b.answer("A", Ok(None));
        assert!(b.pending("A").unwrap().acked);
        // A read from before the daemon applied it: still pending.
        b.apply_open(read(vec![issue("A", "todo")]));
        assert!(b.pending("A").is_some());
        b.apply_open(read(vec![issue("A", "in-progress")]));
        assert!(b.pending("A").is_none());
    }

    /// A revision `secs` seconds after [`issue`]'s, as a card reports it.
    fn rev(secs: i64) -> String {
        (issue("A", "todo").task.updated_at + chrono::Duration::seconds(secs)).to_rfc3339()
    }

    fn at(status: &str, secs: i64) -> ExpectedState {
        ExpectedState {
            status: status.into(),
            updated_at: rev(secs),
        }
    }

    /// `issue(id, status)` as a read `secs` seconds after [`issue`]'s.
    fn issue_at(id: &str, status: &str, secs: i64) -> IssueFile {
        let mut tf = issue(id, status);
        tf.task.updated_at += chrono::Duration::seconds(secs);
        tf
    }

    #[test]
    fn an_own_mutation_updates_the_cards_expected_revision() {
        let mut b = board(vec![issue("A", "todo")]);
        let start = CommandKind::StartIssue { id: "A".into() };
        let job = b
            .begin_mutation(&CommandKind::AssignIssue {
                id: "A".into(),
                workspace: "alpha".into(),
            })
            .unwrap();
        assert_eq!(job.expected, Some(at("todo", 0)));
        // Until the daemon answers, a second change still waits.
        assert!(b.begin_mutation(&start).is_err());

        // The assign lands at a new revision; no read has seen it yet.
        b.answer("A", Ok(Some(at("todo", 5))));
        // Start goes at once, against the state the assign produced rather
        // than the read's (which the daemon would refuse as changed elsewhere).
        let job = b.begin_mutation(&start).unwrap();
        assert_eq!(job.expected, Some(at("todo", 5)));
        // A read from before the assign landed settles nothing.
        b.apply_open(read(vec![issue("A", "todo")]));
        assert!(b.pending("A").is_some());

        // Start lands too; the card shows in its landed status before a read.
        b.answer("A", Ok(Some(at("in-progress", 6))));
        assert_eq!(b.model().card("A").unwrap().status_id, "in-progress");
        // A read that shows only the assign still predates the start: the
        // card keeps the start's state for its next change.
        b.apply_open(read(vec![issue_at("A", "todo", 5)]));
        assert!(b.pending("A").is_some());
        assert_eq!(b.model().card("A").unwrap().status_id, "in-progress");
        let seen = b.model().card("A").unwrap().expected();
        assert_eq!(b.own_expected("A", seen), at("in-progress", 6));

        // The read catches up: settled, and the card is the read's again.
        b.apply_open(read(vec![issue_at("A", "in-progress", 6)]));
        assert!(b.pending("A").is_none());
        assert_eq!(b.model().card("A").unwrap().expected(), at("in-progress", 6));
    }

    #[test]
    fn a_follow_up_keeps_its_predecessors_column_waiting() {
        let mut b = board(vec![issue("A", "todo"), issue("B", "todo")]);
        b.begin_mutation(&CommandKind::StartIssue { id: "A".into() })
            .unwrap();
        b.answer("A", Ok(Some(at("in-progress", 5))));
        // A's follow-up rides on the landed start...
        let job = b
            .begin_mutation(&CommandKind::AssignIssue {
                id: "A".into(),
                workspace: "alpha".into(),
            })
            .unwrap();
        assert_eq!(job.expected, Some(at("in-progress", 5)));
        // ...and B, renumbered by the start, still waits for a read.
        assert!(b
            .begin_mutation(&CommandKind::StartIssue { id: "B".into() })
            .is_err());
        assert!(b.status.as_deref().unwrap().contains("waiting for the last change"));
        b.answer("A", Ok(Some(at("in-progress", 6))));
        b.apply_open(read(vec![issue_at("A", "in-progress", 6), issue_at("B", "todo", 5)]));
        assert!(b.pending("A").is_none());
        let job = b
            .begin_mutation(&CommandKind::StartIssue { id: "B".into() })
            .unwrap();
        assert_eq!(job.expected.unwrap().updated_at, rev(5));
    }

    #[test]
    fn a_change_made_elsewhere_after_an_own_change_is_still_refused() {
        let mut b = board(vec![issue("A", "todo")]);
        // The editor opens on the card as read.
        b.begin_edit("A");
        let assign = CommandKind::AssignIssue {
            id: "A".into(),
            workspace: "alpha".into(),
        };
        b.begin_mutation(&assign).unwrap();
        b.answer("A", Ok(Some(at("todo", 5))));

        // Another client moved it after the assign: the daemon refuses the
        // start sent against the assign's landed state.
        let job = b
            .begin_mutation(&CommandKind::StartIssue { id: "A".into() })
            .unwrap();
        assert_eq!(job.expected, Some(at("todo", 5)));
        let out = b.answer(
            "A",
            Err(ExecError::Conflict(format!(
                "you saw `todo` rev {}, it is now `review` rev {}",
                rev(5),
                rev(7)
            ))),
        );
        assert_eq!(out, vec![Intent::Refresh]);
        assert!(b.notice("A").unwrap().starts_with("Not applied: it changed elsewhere"));
        // The card keeps the assign it did land.
        let p = b.pending("A").unwrap();
        assert!(p.acked);
        assert_eq!(p.landed, Some(at("todo", 5)));

        // The re-read shows the other client's change: it settles the assign,
        // and the card's next change is sent against what the read shows.
        b.apply_open(read(vec![issue_at("A", "review", 7)]));
        assert!(b.pending("A").is_none());
        let job = b
            .begin_mutation(&CommandKind::StartIssue { id: "A".into() })
            .unwrap();
        assert_eq!(job.expected, Some(at("review", 7)));
        b.answer("A", Ok(Some(at("in-progress", 8))));

        // The editor opened before the other client's change, but its draft
        // follows the reads (and is guarded by the text it replaces), so its
        // save is based on that change plus the start this client landed.
        let t0 = std::time::Instant::now();
        b.edit_text("A", Field::Body, "new body", t0);
        let save = saves_after_pause(&mut b, t0).pop().unwrap();
        assert_eq!(save.expected, Some(at("in-progress", 8)));
        assert_eq!(save.expect_body.as_deref(), Some("Body of A"));
    }

    /// The saves due a second after `t0`, past the typing pause.
    fn saves_after_pause(b: &mut BoardState, t0: std::time::Instant) -> Vec<SaveJob> {
        b.poll_saves(t0 + std::time::Duration::from_secs(1))
            .into_iter()
            .map(|i| match i {
                Intent::Save(job) => job,
                other => panic!("not a save: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn editing_saves_on_its_own_and_never_leaves_the_editor() {
        let mut b = board(vec![issue("A", "todo")]);
        b.select(1, 0);
        assert_eq!(press(&mut b, "e"), vec![Intent::BeginEdit("A".into())]);
        let editing = Mode::Detail { id: "A".into(), editing: true };
        assert_eq!(b.mode, editing);
        assert_eq!(b.draft_text("A", Field::Body).as_deref(), Some("Body of A"));
        // While editing, plain keys belong to the editor.
        assert!(b.handle_key(key("j")).is_none());
        let t0 = std::time::Instant::now();
        b.edit_text("A", Field::Body, "new body", t0);
        assert_eq!(b.save_status("A"), SaveStatus::Unsaved);
        let job = saves_after_pause(&mut b, t0).pop().expect("saved after the pause");
        assert_eq!(job.body.as_deref(), Some("new body"));
        assert_eq!(job.expect_body.as_deref(), Some("Body of A"));
        assert_eq!(job.expected.clone().unwrap(), at("todo", 0));
        assert_eq!(b.mode, editing, "a save doesn't leave the editor");
        BoardState::record_save(&b.edits(), &job, Ok(Some(at("todo", 3))));
        assert_eq!(b.finish_save("A"), vec![Intent::Refresh]);
        assert_eq!(b.save_status("A"), SaveStatus::Saved);
        // Cmd+S with nothing new sends nothing and stays.
        assert!(b.flush_edit("A").is_empty());
        assert_eq!(b.mode, editing);
        // Escape closes the editor, saving (not reverting) what's typed.
        b.edit_text("A", Field::Body, "newer body", t0);
        let out = b.handle_key(key("esc")).unwrap();
        assert!(matches!(&out[..], [Intent::Save(job)] if job.body.as_deref() == Some("newer body")));
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false });
        // The palette's Edit opens the editor.
        assert_eq!(
            b.begin_mutation(&CommandKind::EditIssue { id: "A".into() }),
            Err(vec![Intent::BeginEdit("A".into())])
        );
    }

    #[test]
    fn a_move_asked_for_while_a_save_is_out_waits_and_expects_where_it_landed() {
        let mut b = board(vec![issue("A", "todo")]);
        b.begin_edit("A");
        let t0 = std::time::Instant::now();
        b.edit_text("A", Field::Body, "mine", t0);
        let save = saves_after_pause(&mut b, t0).pop().unwrap();
        let mv = CommandKind::MoveIssue { id: "A".into(), to_status: "review".into() };
        assert_eq!(b.begin_mutation(&mv), Err(Vec::new()), "held, not refused");
        assert_eq!(b.status.as_deref(), Some("A: waiting for the save in progress"));
        assert!(b.pending("A").is_none());
        BoardState::record_save(&b.edits(), &save, Ok(Some(at("todo", 5))));
        assert_eq!(b.finish_save("A"), vec![Intent::Refresh, Intent::Command(mv.clone())]);
        // The read still shows rev 0: the move expects the save's revision.
        let job = b.begin_mutation(&mv).unwrap();
        assert_eq!(job.expected, Some(at("todo", 5)));
        assert_eq!(b.draft_text("A", Field::Body).as_deref(), Some("mine"));
    }

    #[test]
    fn a_move_with_typing_not_yet_saved_sends_the_typing_first() {
        let mut b = board(vec![issue("A", "todo")]);
        b.begin_edit("A");
        b.edit_text("A", Field::Body, "mine", std::time::Instant::now());
        let mv = CommandKind::MoveIssue { id: "A".into(), to_status: "review".into() };
        let out = b.begin_mutation(&mv).unwrap_err();
        let [Intent::Save(save)] = &out[..] else {
            panic!("the typing is saved first: {out:?}");
        };
        assert_eq!(save.body.as_deref(), Some("mine"));
        BoardState::record_save(&b.edits(), save, Ok(Some(at("todo", 2))));
        assert_eq!(b.finish_save("A"), vec![Intent::Refresh, Intent::Command(mv)]);
    }

    #[test]
    fn a_save_after_a_move_expects_the_moves_landed_state_and_keeps_the_draft() {
        let mut b = board(vec![issue("A", "todo")]);
        b.begin_edit("A");
        let mv = CommandKind::MoveIssue { id: "A".into(), to_status: "review".into() };
        b.begin_mutation(&mv).unwrap();
        let t0 = std::time::Instant::now();
        b.edit_text("A", Field::Body, "typed during the move", t0);
        assert!(saves_after_pause(&mut b, t0).is_empty(), "the save waits for the move");
        assert_eq!(b.answer("A", Ok(Some(at("review", 4)))), vec![Intent::Refresh]);
        // The board's read lags: it still has the card in todo at rev 0.
        b.apply_open(read(vec![issue("A", "todo")]));
        let save = saves_after_pause(&mut b, t0).pop().unwrap();
        assert_eq!(save.expected, Some(at("review", 4)));
        assert_eq!(save.body.as_deref(), Some("typed during the move"));
    }

    #[test]
    fn an_agents_change_elsewhere_merges_into_the_open_draft() {
        let mut a = issue("A", "todo");
        a.body = "Body of A\n\nmore\n".into();
        let mut b = board(vec![a]);
        b.begin_edit("A");
        let t0 = std::time::Instant::now();
        b.edit_text("A", Field::Body, "Body of A, edited\n\nmore\n", t0);
        let mut theirs = issue_at("A", "todo", 9);
        theirs.body = "Body of A\n\nmore\n\n## Agent notes\nfound it\n".into();
        b.apply_open(read(vec![theirs.clone()]));
        let merged = "Body of A, edited\n\nmore\n\n## Agent notes\nfound it\n";
        let updates = b.take_text_updates();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].text, merged);
        let save = saves_after_pause(&mut b, t0).pop().unwrap();
        assert_eq!(save.expected, Some(at("todo", 9)));
        assert_eq!(save.body.as_deref(), Some(merged));
        assert_eq!(save.expect_body.as_deref(), Some(theirs.body.as_str()));
        // The same line changed elsewhere too: both kept, nothing saved.
        BoardState::record_save(&b.edits(), &save, Ok(Some(at("todo", 10))));
        b.edit_text("A", Field::Body, "Mine\n\nmore\n\n## Agent notes\nfound it\n", t0);
        let mut again = issue_at("A", "todo", 11);
        again.body = "Theirs\n\nmore\n\n## Agent notes\nfound it\n".into();
        b.apply_open(read(vec![again]));
        assert_eq!(b.save_status("A"), SaveStatus::Conflict(Field::Body));
        assert!(saves_after_pause(&mut b, t0).is_empty());
        b.resolve_conflict("A", issue_edit::Resolution::KeepMine);
        let save = saves_after_pause(&mut b, t0).pop().unwrap();
        assert_eq!(save.body.as_deref(), Some("Mine\n\nmore\n\n## Agent notes\nfound it\n"));
    }


    #[test]
    fn an_external_editor_save_goes_through_the_draft_store() {
        let mut b = board(vec![issue("A", "todo")]);
        let out = b.save_external_edit("A", "from vim".into());
        let [Intent::Save(job)] = &out[..] else {
            panic!("saved at once: {out:?}");
        };
        assert_eq!(job.body.as_deref(), Some("from vim"));
        BoardState::record_save(&b.edits(), job, Ok(Some(at("todo", 1))));
        assert_eq!(b.draft_text("A", Field::Body), None, "nothing kept once it's stored");
        // With the in-place editor open, it shows the new text.
        b.begin_edit("A");
        b.save_external_edit("A", "from vim again".into());
        assert_eq!(b.take_text_updates().pop().unwrap().text, "from vim again");
    }

    #[test]
    fn a_failed_save_keeps_the_draft_past_closing_the_editor() {
        let mut b = board(vec![issue("A", "todo")]);
        b.begin_edit("A");
        b.edit_text("A", Field::Body, "precious", std::time::Instant::now());
        let out = b.end_edit("A");
        let [Intent::Save(job)] = &out[..] else {
            panic!("closing flushes: {out:?}");
        };
        BoardState::record_save(&b.edits(), job, Err(ExecError::Backend("offline".into())));
        b.close_overlay();
        assert_eq!(b.save_status("A"), SaveStatus::Failed("offline".into()));
        assert_eq!(b.draft_text("A", Field::Body).as_deref(), Some("precious"));
        b.begin_edit("A");
        assert_eq!(b.draft_text("A", Field::Body).as_deref(), Some("precious"));
        assert!(matches!(&b.retry_save("A")[..], [Intent::Save(_)]));
    }

    #[test]
    fn n_opens_new_task_an_add_has_no_prior_state_and_e_shift_opens_the_editor() {
        let mut b = board(vec![issue("A", "todo")]);
        assert_eq!(press(&mut b, "n"), vec![Intent::Command(CommandKind::NewIssue)], "`n` opens New task");
        assert_eq!(b.mode, Mode::Board, "the board keeps its keys under the dialog");
        let job = b
            .begin_mutation(&CommandKind::AddIssue {
                title: "Write docs".into(),
                body: None,
                workflow: None,
                status: None,
                top: false,
                rule_ask: Default::default(),
            })
            .unwrap();
        assert_eq!(job.expected, None, "an add has no prior state");
        b.select(1, 0);
        assert_eq!(press(&mut b, "E"), vec![Intent::OpenInEditor("A".into())]);
    }

    #[test]
    fn jobs_become_the_registrys_daemon_mutations() {
        let mut b = board(vec![issue("A", "todo")]);
        b.begin_mutation(&CommandKind::StartIssue { id: "A".into() }).unwrap();
        b.answer("A", Err(ExecError::Backend("boom".into())));
        assert_eq!(b.notice("A"), Some("boom"));
        let job = b
            .begin_mutation(&CommandKind::MoveIssue {
                id: "A".into(),
                to_status: "review".into(),
            })
            .unwrap();
        assert_eq!(
            job.mutation("demo"),
            Some(Mutation::MoveIssue {
                project: "demo".into(),
                id: "A".into(),
                to_status: "review".into(),
            })
        );
        assert_eq!(b.notice("A"), None, "a new action clears the old notice");
        let not_issue = MutationJob {
            id: "x".into(),
            kind: CommandKind::ToggleZen,
            expected: None,
            ticket: None,
        };
        assert_eq!(not_issue.mutation("demo"), None);
    }

    #[test]
    fn the_done_column_fills_after_the_open_board() {
        let mut b = fresh_board();
        b.apply_open(read(vec![issue("A", "todo")]));
        assert!(b.model().done_loading);
        assert_eq!(b.model().columns[1].cards.len(), 1);
        b.apply_closed(Ok(ClosedPage {
            issues: vec![issue("D", "done")],
            next_cursor: Some("p2".into()),
            stale: None,
        }));
        assert!(!b.model().done_loading);
        assert_eq!(press(&mut b, "m"), vec![Intent::LoadMore]);
    }

    // ---- done-history paging ----------------------------------------------

    fn closed_page(ids: &[&str], next: Option<&str>) -> ClosedPage {
        ClosedPage {
            issues: ids.iter().map(|id| issue(id, "done")).collect(),
            next_cursor: next.map(str::to_string),
            stale: None,
        }
    }

    /// Run "load more" as the view does, answered with `page`; the cursor asked for.
    fn load_more(b: &mut BoardState, page: ClosedPage) -> String {
        let request = b.begin_more().expect("a next page");
        b.apply_more(&request, Ok(page));
        request.cursor
    }

    #[test]
    fn loaded_pages_survive_a_refresh_that_keeps_page_one() {
        let mut b = fresh_board();
        b.apply_open(read(vec![issue("A", "todo")]));
        b.apply_closed(Ok(closed_page(&["D-1"], Some("p2"))));
        assert_eq!(load_more(&mut b, closed_page(&["D-2"], Some("p3"))), "p2");

        // The refresher's read differs (its fingerprint does, so it's folded),
        // but page 1 holds the same card.
        let mut edited = closed_page(&["D-1"], Some("p2"));
        edited.issues[0].task.title = "edited".into();
        b.apply_closed(Ok(edited));

        assert!(b.model().card("D-2").is_some(), "the loaded page stays");
        assert_eq!(b.model().card("D-1").unwrap().title, "edited");
        assert_eq!(b.closed_cursor(), Some("p3"));
        assert_eq!(load_more(&mut b, closed_page(&["D-3"], None)), "p3", "page 2 isn't fetched again");
        assert!(!b.model().has_more_done);
    }

    #[test]
    fn a_refresh_that_changes_page_one_resets_the_loaded_pages() {
        let mut b = fresh_board();
        b.apply_open(read(vec![issue("A", "todo")]));
        b.apply_closed(Ok(closed_page(&["D-1"], Some("p2"))));
        load_more(&mut b, closed_page(&["D-2"], Some("p3")));

        b.apply_closed(Ok(closed_page(&["NEW"], Some("p2-new"))));

        assert!(b.model().card("D-2").is_none());
        assert_eq!(b.closed_cursor(), Some("p2-new"));
    }

    #[test]
    fn a_fetch_a_new_page_one_abandoned_doesnt_land() {
        let mut b = fresh_board();
        b.apply_open(read(vec![issue("A", "todo")]));
        b.apply_closed(Ok(closed_page(&["D-1"], Some("p2"))));
        let stale = b.begin_more().expect("a next page");
        assert_eq!(b.status.as_deref(), Some(LOADING_MORE_STATUS));

        b.apply_closed(Ok(closed_page(&["NEW"], Some("p2-new"))));
        b.apply_more(&stale, Ok(closed_page(&["OLD"], Some("p3-old"))));

        assert!(b.model().card("OLD").is_none());
        assert_eq!(b.closed_cursor(), Some("p2-new"));
        assert_eq!(b.status, None, "and the fetch's status clears with it");
    }

    #[test]
    fn load_more_shows_its_status_until_it_lands_and_a_failure_retries_the_page() {
        let mut b = fresh_board();
        b.apply_open(read(vec![issue("A", "todo")]));
        b.apply_closed(Ok(closed_page(&["D-1"], Some("p2"))));

        let request = b.begin_more().expect("a next page");
        assert!(b.begin_more().is_none(), "one fetch at a time");
        b.apply_more(&request, Err("load more failed: boom".into()));
        assert_eq!(b.status.as_deref(), Some("load more failed: boom"));

        assert_eq!(load_more(&mut b, closed_page(&["D-2"], None)), "p2");
        assert_eq!(b.status, None);
    }

    // ---- drag and drop (dt-board-dnd) -------------------------------------

    /// A read under the shipped `task` + `subtask` workflows, `task` the
    /// project default.
    fn shipped_read(tasks: Vec<IssueFile>) -> BoardRead {
        let mut r = read(tasks);
        r.project.as_mut().unwrap().default_workflow_name = shelbi_core::TASK_WORKFLOW_NAME.into();
        r.workflows = Ok(vec![shelbi_core::task_workflow(), shelbi_core::subtask_workflow()]);
        r
    }

    fn shipped_board(tasks: Vec<IssueFile>) -> BoardState {
        let mut b = fresh_board();
        b.apply_open(shipped_read(tasks));
        b.apply_closed(Err("history read failed".into()));
        b
    }

    fn col_of(b: &BoardState, status: &str) -> usize {
        b.model()
            .columns
            .iter()
            .position(|c| c.status_id == status)
            .unwrap()
    }

    /// The pane on `id` with its More menu's Delete chosen: the confirm.
    fn ask_delete(b: &mut BoardState, id: &str) -> Vec<Intent> {
        b.open_detail(id);
        b.toggle_pane_menu();
        let ix = b.pane_actions().iter().position(|a| *a == PaneAction::Delete).unwrap();
        b.choose_pane_action(ix)
    }

    #[test]
    fn delete_asks_first_and_cancel_or_esc_leaves_the_issue() {
        let mut b = board(vec![issue("A", "todo"), issue("B", "todo")]);
        b.open_detail("A");
        assert_eq!(b.pane_action_label("A", PaneAction::Delete), "Delete issue…");
        assert_eq!(b.pane_action_refusal(PaneAction::Delete), None);
        assert!(ask_delete(&mut b, "A").is_empty(), "nothing is sent yet");
        assert_eq!(b.mode, Mode::ConfirmDelete { id: "A".into() });
        let confirm = b.delete_confirm().unwrap();
        assert_eq!(confirm.title, "Delete “Issue A”?", "it names the issue's title");
        assert!(confirm.body.contains("can’t be undone"));
        assert_eq!(confirm.confirm, "Delete");

        // Esc: back on the pane, nothing sent.
        assert!(press(&mut b, "esc").is_empty());
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false });
        // Cancel (the button) and the scrim's click do the same.
        ask_delete(&mut b, "A");
        b.cancel_delete();
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false });
        ask_delete(&mut b, "A");
        b.close_overlay();
        assert_eq!(b.detail_id(), Some("A"), "the scrim closes the confirm, not the pane");
        assert_eq!(ids_in(&b, "todo"), ["A", "B"]);

        // ⌘⌫ on the pane asks too; other keys go nowhere while it's up.
        press(&mut b, &crate::keys::app_chord("super-backspace").canonical());
        assert_eq!(b.mode, Mode::ConfirmDelete { id: "A".into() });
        assert!(press(&mut b, "j").is_empty());
        assert_eq!(b.mode, Mode::ConfirmDelete { id: "A".into() });
        assert_eq!(press(&mut b, "enter"), vec![Intent::Command(CommandKind::DeleteIssue { id: "A".into() })]);
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false });
    }

    #[test]
    fn a_confirmed_delete_closes_the_pane_and_drops_the_card() {
        let mut b = board(vec![issue("A", "todo"), issue("B", "todo"), issue("C", "todo")]);
        ask_delete(&mut b, "B");
        let out = b.confirm_delete();
        let kind = CommandKind::DeleteIssue { id: "B".into() };
        assert_eq!(out, vec![Intent::Command(kind.clone())]);
        let job = b.begin_mutation(&kind).unwrap();
        assert_eq!(job.mutation("demo"), Some(Mutation::DeleteIssue { project: "demo".into(), id: "B".into() }));
        assert_eq!(b.pending("B").map(|p| p.label.as_str()), Some("Deleting…"));
        assert_eq!(ids_in(&b, "todo"), ["A", "B", "C"], "still there until the daemon answers");

        b.answer("B", Ok(None));
        assert_eq!(b.detail_id(), None, "the pane closes");
        assert_eq!(b.take_closed().as_deref(), Some("B"));
        assert_eq!(b.mode, Mode::Board, "the keys are the board's");
        assert_eq!(ids_in(&b, "todo"), ["A", "C"], "the card is gone at once");
        assert_eq!(b.selected_card().map(|c| c.id.as_str()), Some("C"), "on its neighbour");
        assert_eq!(b.status.as_deref(), Some("B deleted"));

        // A read from before the delete doesn't bring it back; one without
        // it settles.
        b.apply_open(read(vec![issue("A", "todo"), issue("B", "todo"), issue("C", "todo")]));
        assert_eq!(ids_in(&b, "todo"), ["A", "C"]);
        b.apply_open(read(vec![issue("A", "todo"), issue("C", "todo")]));
        assert!(b.pending("B").is_none());
        assert_eq!(ids_in(&b, "todo"), ["A", "C"]);
    }

    #[test]
    fn a_failed_delete_says_why_and_leaves_the_issue() {
        let mut b = board(vec![issue("A", "todo"), issue("B", "todo")]);
        ask_delete(&mut b, "A");
        let kind = b.confirm_delete().into_iter().find_map(|i| match i {
            Intent::Command(k) => Some(k),
            _ => None,
        });
        b.begin_mutation(&kind.unwrap()).unwrap();
        b.answer("A", Err(ExecError::Backend("gh: HTTP 403 Must have admin rights".into())));
        assert_eq!(b.detail_id(), Some("A"), "the pane stays");
        assert_eq!(ids_in(&b, "todo"), ["A", "B"]);
        assert!(b.pending("A").is_none());
        assert_eq!(b.notice("A"), Some("gh: HTTP 403 Must have admin rights"));
        assert_eq!(b.status.as_deref(), Some("A: delete failed: gh: HTTP 403 Must have admin rights"));
    }

    #[test]
    fn an_active_issue_cant_be_deleted_and_says_why() {
        let mut busy = issue("W", "in-progress");
        busy.task.assigned_to = Some("alpha".into());
        let mut b = board(vec![busy, issue("A", "todo")]);
        b.open_detail("W");
        assert!(b.pane_actions().contains(&PaneAction::Delete), "listed, dimmed");
        let why = b.pane_action_refusal(PaneAction::Delete).expect("refused while a workspace works on it");
        assert!(why.contains("Stop it or move the issue out of"), "{why}");
        // Neither the menu nor ⌘⌫ opens the confirm; the reason shows.
        assert!(ask_delete(&mut b, "W").is_empty());
        assert_eq!(b.mode, Mode::Detail { id: "W".into(), editing: false });
        assert_eq!(b.status.as_deref(), Some(why.as_str()));
        press(&mut b, &crate::keys::app_chord("super-backspace").canonical());
        assert_eq!(b.delete_confirm(), None);

        // An issue that went active while the confirm was up isn't sent.
        ask_delete(&mut b, "A");
        let mut moved = issue("A", "in-progress");
        moved.task.updated_at = chrono::Utc::now();
        let mut w = issue("W", "in-progress");
        w.task.assigned_to = Some("alpha".into());
        b.apply_open(read(vec![w, moved]));
        assert!(b.confirm_delete().is_empty());
        assert!(b.pending("A").is_none());
    }

    #[test]
    fn the_header_menu_offers_connect_only_on_the_local_board() {
        let mut b = board(vec![issue("A", "todo")]);
        assert_eq!(b.header_items(), [HeaderItem::ConnectTracker, HeaderItem::Settings]);
        b.toggle_header_menu();
        assert_eq!(b.mode, Mode::HeaderMenu { cursor: None }, "opening it highlights nothing");
        assert!(press(&mut b, "enter").is_empty(), "nor does Enter run anything then");
        assert!(press(&mut b, "down").is_empty());
        assert_eq!(b.mode, Mode::HeaderMenu { cursor: Some(0) }, "down: the first row");
        assert!(press(&mut b, "down").is_empty());
        assert_eq!(b.mode, Mode::HeaderMenu { cursor: Some(1) });
        assert_eq!(
            press(&mut b, "enter"),
            vec![Intent::OpenSettings(shelbi_app::settings::SettingsPage::Issues)],
            "Settings opens on Issues, the tracker's page"
        );
        assert_eq!(b.mode, Mode::Board);
        b.toggle_header_menu();
        assert_eq!(b.choose_header_item(0), vec![Intent::Command(CommandKind::ConnectTracker)]);
        b.toggle_header_menu();
        assert!(press(&mut b, "esc").is_empty());
        assert_eq!(b.mode, Mode::Board);

        // Connected: only Settings.
        let mut r = read(vec![issue("A", "todo")]);
        r.project.as_mut().unwrap().tracker = shelbi_core::IssueTrackerBackend::Linear;
        b.apply_open(r);
        assert_eq!(b.header_items(), [HeaderItem::Settings]);
        b.toggle_header_menu();
        press(&mut b, "down");
        assert_eq!(
            press(&mut b, "enter"),
            vec![Intent::OpenSettings(shelbi_app::settings::SettingsPage::Issues)]
        );
    }

    /// `issue(id, status)` living in GitHub.
    fn on_github(mut tf: IssueFile) -> IssueFile {
        tf.home = shelbi_state::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Github,
            identifier: None,
            url: None,
            rank: None,
        };
        tf
    }

    #[test]
    fn the_card_menu_and_pane_move_an_issue_between_github_and_the_local_board() {
        use shelbi_app::issue_home::IssueHomeTarget;
        let mut b = fresh_board();
        let mut busy = issue("W", "in-progress");
        busy.task.assigned_to = Some("alpha".into());
        let mut r = read(vec![on_github(issue("A", "todo")), issue("B", "todo"), busy]);
        r.project.as_mut().unwrap().tracker = shelbi_core::IssueTrackerBackend::Github;
        b.apply_open(r);
        b.apply_closed(Err("history read failed".into()));

        // Named for where each goes, just above Delete.
        let actions = b.actions("A");
        assert_eq!(actions[actions.len() - 2..], [PaneAction::MoveHome, PaneAction::Delete]);
        assert_eq!(b.pane_action_label("A", PaneAction::MoveHome), "Make local");
        assert_eq!(b.pane_action_label("B", PaneAction::MoveHome), "Move to GitHub");

        // The pane's More menu sends `issue untrack`'s move at once.
        b.open_detail("A");
        let ix = b.pane_actions().iter().position(|a| *a == PaneAction::MoveHome).unwrap();
        let kind = CommandKind::MoveIssueHome { id: "A".into(), to: IssueHomeTarget::Local };
        assert_eq!(b.choose_pane_action(ix), vec![Intent::Command(kind.clone())]);
        assert_eq!(b.begin_mutation(&kind).map(|_| ()), Ok(()));
        assert_eq!(b.pending("A").map(|p| p.label.as_str()), Some("Making local…"));
        b.answer("A", Ok(None));
        assert_eq!(b.status.as_deref(), Some("A made local"));

        // The card menu offers the same row; one a workspace works on is
        // listed dimmed, and says why.
        let why = b.action_refusal("W", PaneAction::MoveHome).expect("W is being worked on");
        assert_eq!(why, "A workspace is working on this issue. Stop alpha first.");
        b.mode = Mode::CardMenu { id: "W".into(), cursor: None };
        let ix = b.actions("W").iter().position(|a| *a == PaneAction::MoveHome).unwrap();
        assert!(b.choose_card_action(ix).is_empty());
        assert_eq!(b.status.as_deref(), Some(why.as_str()));

        // No tracker, no row.
        let mut fs = fresh_board();
        fs.apply_open(read(vec![issue("B", "todo")]));
        assert!(!fs.actions("B").contains(&PaneAction::MoveHome));
    }

    #[test]
    fn a_github_board_closes_rather_than_deletes_and_says_so() {
        let mut b = fresh_board();
        let mut r = read(vec![on_github(issue("A", "todo")), issue("B", "todo")]);
        r.project.as_mut().unwrap().tracker = shelbi_core::IssueTrackerBackend::Github;
        b.apply_open(r);
        b.apply_closed(Err("history read failed".into()));
        b.open_detail("A");
        assert_eq!(b.pane_action_label("A", PaneAction::Delete), "Close issue…");
        // B is kept local: deleting it removes it, as on a filesystem board.
        assert_eq!(b.pane_action_label("B", PaneAction::Delete), "Delete issue…");
        ask_delete(&mut b, "A");
        let confirm = b.delete_confirm().unwrap();
        assert_eq!(confirm.title, "Close “Issue A”?");
        assert!(confirm.body.contains("closes the issue as not planned on GitHub"));
        assert_eq!(confirm.confirm, "Close issue");
        let kind = CommandKind::DeleteIssue { id: "A".into() };
        assert_eq!(b.confirm_delete(), vec![Intent::Command(kind.clone())], "the same delete `issue rm` sends");
        assert_eq!(b.begin_mutation(&kind).map(|_| ()), Ok(()));
        assert_eq!(b.pending("A").map(|p| p.label.as_str()), Some("Closing…"));
        b.answer("A", Ok(None));
        assert_eq!(b.status.as_deref(), Some("A closed as not planned"));
        assert_eq!(ids_in(&b, "todo"), ["B"]);
        // The read showing it closed (revised) settles it where GitHub has it.
        let mut closed = on_github(issue("A", "done"));
        closed.task.updated_at = chrono::Utc::now();
        let mut r = read(vec![issue("B", "todo"), closed]);
        r.project.as_mut().unwrap().tracker = shelbi_core::IssueTrackerBackend::Github;
        b.apply_open(r);
        assert!(b.pending("A").is_none());
    }

    #[test]
    fn a_local_issue_on_a_tracker_board_is_deleted_and_says_so() {
        let mut b = fresh_board();
        let mut r = read(vec![on_github(issue("A", "todo")), issue("B", "todo")]);
        r.project.as_mut().unwrap().tracker = shelbi_core::IssueTrackerBackend::Github;
        b.apply_open(r);
        b.apply_closed(Err("history read failed".into()));
        ask_delete(&mut b, "B");
        let confirm = b.delete_confirm().unwrap();
        assert_eq!(confirm.title, "Delete “Issue B”?");
        assert_eq!(confirm.confirm, "Delete");
        let kind = CommandKind::DeleteIssue { id: "B".into() };
        assert_eq!(b.confirm_delete(), vec![Intent::Command(kind.clone())]);
        assert_eq!(b.begin_mutation(&kind).map(|_| ()), Ok(()));
        assert_eq!(b.pending("B").map(|p| p.label.as_str()), Some("Deleting…"));
        // The read drops it before the answer lands: the words stay a delete's.
        let mut r = read(vec![on_github(issue("A", "todo"))]);
        r.project.as_mut().unwrap().tracker = shelbi_core::IssueTrackerBackend::Github;
        b.apply_open(r);
        b.answer("B", Ok(None));
        assert_eq!(b.status.as_deref(), Some("B deleted"));
    }

    fn ids_in(b: &BoardState, status: &str) -> Vec<String> {
        b.model().columns[col_of(b, status)]
            .cards
            .iter()
            .map(|c| c.id.clone())
            .collect()
    }

    fn prio(id: &str, status: &str, priority: u32) -> IssueFile {
        let mut tf = issue(id, status);
        tf.task.priority = priority;
        tf
    }

    #[test]
    fn drop_legality_follows_the_cards_workflow() {
        let mut sub = issue("S", "in-progress");
        sub.task.workflow = Some(shelbi_core::SUBTASK_WORKFLOW_NAME.into());
        let mut b = shipped_board(vec![issue("T", "in-progress"), sub, issue("R", "review")]);
        let review = col_of(&b, "review");
        let done = col_of(&b, "done");
        let in_progress = col_of(&b, "in-progress");
        assert_eq!(b.drop_target("T", review), DropTarget::Move { merge: false });
        assert_eq!(b.drop_target("T", in_progress), DropTarget::Reorder);
        assert_eq!(b.drop_target("R", done), DropTarget::Move { merge: true });
        // A subtask has no review status: the REVIEW column refuses it before
        // the drop, and merges straight into done.
        assert!(matches!(b.drop_target("S", review), DropTarget::Refused(_)));
        assert_eq!(b.drop_target("S", done), DropTarget::Move { merge: true });

        // A drop on the refused column sends nothing and says why.
        assert!(b.begin_drag("S"));
        assert_eq!(b.dragging(), Some("S"));
        assert!(b.drop_on_column("S", review).is_empty());
        assert_eq!(b.dragging(), None);
        let status = b.status.clone().unwrap();
        assert!(status.contains("can't move to REVIEW") && status.contains("`subtask`"), "{status}");
        assert_eq!(ids_in(&b, "in-progress"), ["T", "S"], "nothing moved");
    }

    #[test]
    fn a_dropped_card_shows_pending_in_its_target_then_settles_when_accepted() {
        let mut b = shipped_board(vec![issue("R", "review")]);
        let done = col_of(&b, "done");
        assert!(b.begin_drag("R"));
        let intents = b.drop_on_column("R", done);
        assert_eq!(
            intents,
            vec![Intent::Command(CommandKind::MoveIssue {
                id: "R".into(),
                to_status: "done".into()
            })],
            "a drop is the registry's MoveIssue: the daemon runs the transition's merge"
        );
        let Intent::Command(kind) = &intents[0] else { unreachable!() };
        let job = b.begin_mutation(kind).unwrap();
        assert_eq!(job.expected.as_ref().unwrap().status, "review");
        // Pending: the card sits in its target, labelled with the gated merge.
        assert_eq!(ids_in(&b, "done"), ["R"]);
        assert!(ids_in(&b, "review").is_empty());
        assert!(b.pending("R").unwrap().label.contains("gated merge"));
        assert!(!b.begin_drag("R"), "a pending card can't be dragged again");

        // Accepted: stays pending (and in place) until a read shows it.
        b.answer("R", Ok(None));
        b.apply_open(shipped_read(vec![issue("R", "review")]));
        assert_eq!(ids_in(&b, "done"), ["R"]);
        assert!(b.pending("R").is_some());
        b.apply_open(shipped_read(vec![issue("R", "done")]));
        assert!(b.pending("R").is_none());
        assert_eq!(ids_in(&b, "done"), ["R"]);
    }

    #[test]
    fn a_refused_drop_snaps_back_with_the_daemons_message() {
        let mut b = shipped_board(vec![issue("R", "review")]);
        let done = col_of(&b, "done");
        b.begin_drag("R");
        let Intent::Command(kind) = b.drop_on_column("R", done).remove(0) else {
            panic!("a command");
        };
        b.begin_mutation(&kind).unwrap();
        assert_eq!(ids_in(&b, "done"), ["R"]);
        // The gated merge failed on the daemon.
        b.answer(
            "R",
            Err(ExecError::Backend("merge failed: conflicts in src/lib.rs".into())),
        );
        assert_eq!(ids_in(&b, "review"), ["R"], "snapped back");
        assert!(ids_in(&b, "done").is_empty());
        assert!(b.pending("R").is_none());
        assert_eq!(b.notice("R"), Some("merge failed: conflicts in src/lib.rs"));
    }

    #[test]
    fn dropping_on_a_card_in_its_own_column_reorders_through_the_registry() {
        let mut b = shipped_board(vec![
            prio("A", "todo", 0),
            prio("B", "todo", 1),
            prio("C", "todo", 2),
        ]);
        let todo = col_of(&b, "todo");
        b.begin_drag("C");
        let intents = b.drop_on_card("C", todo, "A");
        assert_eq!(
            intents,
            vec![Intent::Command(CommandKind::PrioritizeIssue {
                id: "C".into(),
                position: 0
            })]
        );
        let job = b.begin_mutation(&CommandKind::PrioritizeIssue {
            id: "C".into(),
            position: 0,
        })
        .unwrap();
        assert_eq!(
            job.mutation("demo"),
            Some(Mutation::PrioritizeIssue {
                project: "demo".into(),
                id: "C".into(),
                position: 0
            })
        );
        assert_eq!(ids_in(&b, "todo"), ["C", "A", "B"], "shown at its slot while pending");
        assert_eq!(b.pending("C").unwrap().label, "Reordering…");
        // The column's other cards wait: their revisions are about to change.
        assert!(b.begin_mutation(&CommandKind::StartIssue { id: "A".into() }).is_err());
        let status = b.status.clone().unwrap();
        assert!(status.contains("waiting for the last change in TO DO"), "{status}");

        b.answer("C", Ok(None));
        let mut after = vec![prio("C", "todo", 0), prio("A", "todo", 1), prio("B", "todo", 2)];
        for tf in &mut after {
            tf.task.updated_at += chrono::Duration::seconds(1);
        }
        b.apply_open(shipped_read(after));
        assert!(b.pending("C").is_none(), "settled");
        assert_eq!(ids_in(&b, "todo"), ["C", "A", "B"]);
        assert!(b.begin_mutation(&CommandKind::StartIssue { id: "A".into() }).is_ok());
    }

    #[test]
    fn reorder_drops_that_change_nothing_send_nothing() {
        let mut b = shipped_board(vec![prio("A", "todo", 0), prio("B", "todo", 1)]);
        let todo = col_of(&b, "todo");
        b.begin_drag("A");
        assert!(b.drop_on_card("A", todo, "A").is_empty(), "dropped on itself");
        b.begin_drag("B");
        assert!(b.drop_on_column("B", todo).is_empty(), "already at the bottom");
        b.begin_drag("A");
        assert_eq!(
            b.drop_on_column("A", todo),
            vec![Intent::Command(CommandKind::PrioritizeIssue {
                id: "A".into(),
                position: 1
            })],
            "the column body is the bottom"
        );
        // A drop on a card in another column is a move to that column.
        let mut b = shipped_board(vec![prio("A", "todo", 0), prio("X", "in-progress", 0)]);
        let in_progress = col_of(&b, "in-progress");
        b.begin_drag("A");
        assert_eq!(
            b.drop_on_card("A", in_progress, "X"),
            vec![Intent::Command(CommandKind::MoveIssue {
                id: "A".into(),
                to_status: "in-progress".into()
            })]
        );
    }

    #[test]
    fn a_refused_reorder_snaps_back() {
        let mut b = shipped_board(vec![prio("A", "todo", 0), prio("B", "todo", 1)]);
        let kind = CommandKind::PrioritizeIssue {
            id: "B".into(),
            position: 0,
        };
        b.begin_mutation(&kind).unwrap();
        assert_eq!(ids_in(&b, "todo"), ["B", "A"]);
        b.answer(
            "B",
            Err(ExecError::Conflict("you saw `todo` rev 1, it is now `review` rev 2".into())),
        );
        assert_eq!(ids_in(&b, "todo"), ["A", "B"]);
        assert!(b.notice("B").unwrap().starts_with("Not applied: it changed elsewhere"));
    }

    #[test]
    fn shift_j_and_k_reorder_with_the_whole_column_slot() {
        let mut assigned = prio("A", "todo", 0);
        assigned.task.assigned_to = Some("alpha".into());
        let mut hidden = prio("B", "todo", 1);
        hidden.task.assigned_to = Some("bravo".into());
        let mut last = prio("C", "todo", 2);
        last.task.assigned_to = Some("alpha".into());
        let mut b = shipped_board(vec![assigned, hidden, last]);
        b.set_workspace_filter(Some(WorkspaceFilter::Workspace("alpha".into())));
        let todo = col_of(&b, "todo");
        b.select(todo, 0);
        assert_eq!(
            press(&mut b, "J"),
            vec![Intent::Command(CommandKind::PrioritizeIssue {
                id: "A".into(),
                position: 2
            })],
            "past the visible neighbour C, at slot 2 (B is filtered out)"
        );
        b.select(todo, 1);
        assert_eq!(
            press(&mut b, "K"),
            vec![Intent::Command(CommandKind::PrioritizeIssue {
                id: "C".into(),
                position: 0
            })]
        );
        assert!(press(&mut b, "J").is_empty(), "no card below C");
    }

    #[test]
    fn a_move_into_an_empty_collapsed_column_expands_it_while_pending() {
        let mut b = shipped_board(vec![issue("A", "todo")]);
        let review = col_of(&b, "review");
        assert!(b.model().columns[review].collapsed, "empty columns collapse");
        b.begin_mutation(&CommandKind::MoveIssue {
            id: "A".into(),
            to_status: "review".into(),
        })
        .unwrap();
        assert!(!b.model().columns[review].collapsed);
        assert!(b.model().columns[col_of(&b, "todo")].collapsed);
    }

    // ---- the pane's properties (dt-task-inline-properties) ----------------

    /// The shipped workflow plus a `subtask` one with no Review or Backlog.
    fn two_workflow_board(tasks: Vec<IssueFile>) -> BoardState {
        let mut subtask = shelbi_core::default_workflow();
        subtask.name = "subtask".into();
        subtask.statuses.retain(|s| s.id != "review" && s.id != "backlog");
        let mut r = read(tasks);
        r.workflows = Ok(vec![shelbi_core::default_workflow(), subtask]);
        let mut b = fresh_board();
        b.apply_open(r);
        b.apply_closed(Err("history read failed".into()));
        b
    }

    fn picker(b: &BoardState) -> Option<(Property, usize)> {
        match b.mode {
            Mode::PropertyPicker { property, cursor } => Some((property, cursor)),
            _ => None,
        }
    }

    #[test]
    fn a_status_click_opens_its_picker_on_the_current_status_and_moves_through_the_registry() {
        let mut b = board(vec![issue("A", "todo")]);
        b.toggle_property(Property::Status);
        assert_eq!(b.mode, Mode::Board, "no pane, no picker");
        b.open_detail("A");
        b.toggle_property(Property::Status);
        let rows = b.property_rows(Property::Status);
        let todo = rows.iter().position(PropertyRow::current).unwrap();
        assert_eq!(picker(&b), Some((Property::Status, todo)), "opens on the issue's status");
        press(&mut b, "j");
        let (_, cursor) = picker(&b).unwrap();
        let PropertyRow::Status(next) = &rows[cursor] else { panic!() };
        assert_eq!(
            press(&mut b, "enter"),
            vec![Intent::Command(CommandKind::MoveIssue { id: "A".into(), to_status: next.status_id.clone() })]
        );
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false }, "back on the pane");
        // Its value's click closes it again; Esc closes it, not the pane.
        b.toggle_property(Property::Status);
        b.toggle_property(Property::Status);
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false });
        b.toggle_property(Property::Status);
        press(&mut b, "esc");
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false });
        assert_eq!(b.detail_id(), Some("A"));
        // The current status changes nothing.
        b.toggle_property(Property::Status);
        assert!(press(&mut b, "enter").is_empty());
    }

    #[test]
    fn the_keyboard_skips_statuses_the_workflow_refuses() {
        let mut t = issue("A", "todo");
        t.task.workflow = Some("gone".into());
        let mut b = board(vec![t]);
        b.open_detail("A");
        b.toggle_property(Property::Status);
        let (_, at) = picker(&b).unwrap();
        // Every other status is refused (its workflow isn't loaded): the
        // cursor stays, and Enter on a refused row can't be reached.
        press(&mut b, "j");
        press(&mut b, "k");
        assert_eq!(picker(&b), Some((Property::Status, at)));
        assert_eq!(at, 1, "Todo, after Backlog");
        assert!(b.choose_property(Property::Status, 0).is_empty());
        assert!(b.notice("A").unwrap().contains("isn't loaded"), "a refused choice says why on the task");
    }

    #[test]
    fn tab_walks_the_properties_and_enter_opens_the_one_it_is_on() {
        let mut b = board(vec![issue("A", "todo")]);
        b.open_detail("A");
        assert_eq!(b.pane_focus(), None);
        press(&mut b, "tab");
        assert_eq!(b.pane_focus(), Some(Property::Status));
        press(&mut b, "tab");
        assert_eq!(b.pane_focus(), Some(Property::Workflow));
        press(&mut b, "shift-tab");
        press(&mut b, "shift-tab");
        assert_eq!(b.pane_focus(), None, "off the properties");
        press(&mut b, "shift-tab");
        assert_eq!(b.pane_focus(), Some(Property::Priority), "and round from the end");
        press(&mut b, "enter");
        assert_eq!(picker(&b).map(|p| p.0), Some(Property::Priority));
        press(&mut b, "esc");
        assert_eq!(b.pane_focus(), Some(Property::Priority), "the keys come back to the value");
        assert_eq!(b.mode, Mode::Detail { id: "A".into(), editing: false });
        // Another task, or closing, starts the keyboard over.
        b.open_detail("A");
        assert_eq!(b.pane_focus(), Some(Property::Priority));
        b.close_pane();
        assert_eq!(b.pane_focus(), None);
    }

    #[test]
    fn priority_is_the_place_in_queue_and_reorders_at_its_slot() {
        let mut b = board(vec![prio("A", "todo", 0), prio("B", "todo", 1), prio("C", "todo", 2), prio("D", "done", 0)]);
        b.open_detail("C");
        let shown = b.pane_properties("C").unwrap();
        assert_eq!(shown.queue, Some(QueuePosition { position: 3, len: 3 }));
        b.toggle_property(Property::Priority);
        assert_eq!(picker(&b), Some((Property::Priority, 2)));
        press(&mut b, "home");
        let out = press(&mut b, "enter");
        let kind = CommandKind::PrioritizeIssue { id: "C".into(), position: 0 };
        assert_eq!(out, vec![Intent::Command(kind.clone())], "place 1 is slot 0");
        b.begin_mutation(&kind).unwrap();
        // Shown at once where it is headed, while it settles.
        let shown = b.pane_properties("C").unwrap();
        assert_eq!(shown.queue, Some(QueuePosition { position: 1, len: 3 }));
        assert_eq!(shown.pending, Some(Property::Priority));
        assert_eq!(ids_in(&b, "todo"), ["C", "A", "B"], "and on the board");
        // A done task has no queue to reorder.
        b.open_detail("D");
        assert_eq!(b.pane_properties("D").unwrap().queue, None);
        assert!(b.property_refusal(Property::Priority).is_some());
        b.toggle_property(Property::Priority);
        assert_eq!(picker(&b), None);
    }

    #[test]
    fn a_workflow_change_is_the_validated_edit_and_shows_at_once() {
        let mut b = two_workflow_board(vec![issue("A", "todo"), issue("R", "review")]);
        b.open_detail("A");
        b.toggle_property(Property::Workflow);
        let rows = b.property_rows(Property::Workflow);
        assert_eq!(rows.len(), 2);
        assert!(matches!(&rows[0], PropertyRow::Workflow(c) if c.default && c.current));
        let out = b.choose_property(Property::Workflow, 1);
        let kind = CommandKind::SetIssueWorkflow { id: "A".into(), workflow: "subtask".into() };
        assert_eq!(out, vec![Intent::Command(kind.clone())]);
        let job = b.begin_mutation(&kind).unwrap();
        assert!(matches!(
            job.mutation("demo"),
            Some(Mutation::EditIssue { workflow: Some(w), title: None, body: None, .. }) if w == "subtask"
        ));
        assert_eq!(job.expected.as_ref().map(|e| e.status.as_str()), Some("todo"));
        let shown = b.pane_properties("A").unwrap();
        assert_eq!((shown.workflow_name.as_str(), shown.pending), ("subtask", Some(Property::Workflow)));
        assert_eq!(b.model().card("A").unwrap().workflow_name, "subtask", "the card's badge too");
        // A second change while that one is unanswered is held off.
        assert!(b.property_refusal(Property::Status).is_some());
        // A refusal puts it back, with the daemon's reason on the task.
        b.answer("A", Err(ExecError::Backend("workflow `subtask` does not exist".into())));
        assert_eq!(b.pane_properties("A").unwrap().workflow_name, "default");
        assert!(b.notice("A").unwrap().contains("does not exist"));

        // An issue in Review can't take a workflow without Review.
        b.open_detail("R");
        let rows = b.property_rows(Property::Workflow);
        assert!(rows[1].refusal().unwrap().contains("no Review status"));
        b.toggle_property(Property::Workflow);
        press(&mut b, "j");
        assert_eq!(picker(&b), Some((Property::Workflow, 0)), "the keyboard skips it");
        assert!(b.choose_property(Property::Workflow, 1).is_empty());
        assert!(b.notice("R").unwrap().contains("no Review status"));
    }

    #[test]
    fn a_property_change_while_the_body_saves_waits_and_keeps_the_draft() {
        let mut b = two_workflow_board(vec![issue("A", "todo")]);
        b.begin_edit("A");
        let t0 = std::time::Instant::now();
        b.edit_text("A", Field::Body, "mine", t0);
        let save = saves_after_pause(&mut b, t0).pop().unwrap();
        let kind = CommandKind::SetIssueWorkflow { id: "A".into(), workflow: "subtask".into() };
        assert_eq!(b.begin_mutation(&kind), Err(Vec::new()), "held, not refused");
        BoardState::record_save(&b.edits(), &save, Ok(Some(at("todo", 5))));
        assert_eq!(b.finish_save("A"), vec![Intent::Refresh, Intent::Command(kind.clone())]);
        let job = b.begin_mutation(&kind).unwrap();
        assert_eq!(job.expected, Some(at("todo", 5)), "sent against the save's revision");
        assert_eq!(b.draft_text("A", Field::Body).as_deref(), Some("mine"));
    }

    #[test]
    fn more_copies_the_branch_when_there_is_one() {
        let mut t = issue("A", "in-progress");
        t.task.branch = Some("jlong/a".into());
        let mut b = board(vec![t]);
        b.open_detail("A");
        let actions = b.pane_actions();
        let ix = actions.iter().position(|a| *a == PaneAction::CopyBranch).unwrap();
        assert_eq!(b.choose_pane_action(ix), vec![Intent::Copy("jlong/a".into())]);
    }

    /// The window comes back to a project whose last view is gone: a new
    /// board over the project's one draft store, with the same read.
    fn board_again(b: &BoardState, tasks: Vec<IssueFile>) -> BoardState {
        let mut again = BoardState::with_edits("demo", default_keymaps(), b.edits());
        again.apply_open(read(tasks));
        again.apply_closed(Err("history read failed".into()));
        again
    }

    #[test]
    fn a_move_answered_after_its_view_is_gone_leaves_the_issue_editable_and_saving() {
        let mut gone = board(vec![issue("A", "todo")]);
        let mv = CommandKind::MoveIssue { id: "A".into(), to_status: "review".into() };
        let job = gone.begin_mutation(&mv).unwrap();

        // Back on the project with the move still out: everything waits for it.
        let mut b = board_again(&gone, vec![issue("A", "todo")]);
        b.begin_edit("A");
        let t0 = std::time::Instant::now();
        b.edit_text("A", Field::Body, "typed on return", t0);
        assert!(saves_after_pause(&mut b, t0).is_empty(), "the save waits for the move");
        let assign = CommandKind::AssignIssue { id: "A".into(), workspace: "alpha".into() };
        let held = b.begin_mutation(&assign).unwrap_err();
        assert_eq!(b.status.as_deref(), Some("A: waiting for the save in progress"));

        // The worker records the answer; the view that sent it never hears.
        BoardState::record_mutation(&b.edits(), &job, &Ok(Some(at("review", 4))));
        assert!(held.is_empty());
        let out = b.poll_saves(t0 + std::time::Duration::from_secs(1));
        let [Intent::Save(save)] = &out[..] else {
            panic!("the typing saves first: {out:?}");
        };
        assert_eq!(save.body.as_deref(), Some("typed on return"));
        assert_eq!(save.expected, Some(at("review", 4)), "it follows the move that landed");
        BoardState::record_save(&b.edits(), save, Ok(Some(at("review", 5))));

        // With the lane free, the change held for it comes back on the next tick.
        assert_eq!(
            b.poll_saves(t0 + std::time::Duration::from_secs(2)),
            vec![Intent::Command(assign.clone())]
        );
        let job = b.begin_mutation(&assign).expect("nothing holds it now");
        assert_eq!(job.expected, Some(at("review", 5)));
        assert_eq!(b.save_status("A"), SaveStatus::Saved);
    }

    #[test]
    fn a_held_change_waits_for_this_views_own_answer_not_just_the_lane() {
        let mut b = board(vec![issue("A", "todo")]);
        let edits = b.edits();
        b.begin_edit("A");
        b.edit_text("A", Field::Body, "mine", std::time::Instant::now());
        let mv = CommandKind::MoveIssue { id: "A".into(), to_status: "review".into() };
        let out = b.begin_mutation(&mv).unwrap_err();
        let [Intent::Save(save)] = &out[..] else {
            panic!("the typing goes first: {out:?}");
        };
        // The save lands, and an assign gets in ahead of the held move.
        BoardState::record_save(&edits, save, Ok(Some(at("todo", 2))));
        let assign = CommandKind::AssignIssue { id: "A".into(), workspace: "alpha".into() };
        let job = b.begin_mutation(&assign).unwrap();
        // The assign's worker has recorded its answer; the view hasn't drained
        // it. Sending the move now would be refused as "in progress" and lost.
        BoardState::record_mutation(&edits, &job, &Ok(Some(at("todo", 3))));
        assert_eq!(b.poll_saves(std::time::Instant::now()), Vec::new());
        assert_eq!(
            b.finish_mutation("A", Ok(Some(at("todo", 3)))),
            vec![Intent::Refresh, Intent::Command(mv)]
        );
    }

    #[test]
    fn a_move_with_no_answer_puts_the_card_back_and_says_so() {
        let mut b = board(vec![issue("A", "todo")]);
        let mv = CommandKind::MoveIssue { id: "A".into(), to_status: "review".into() };
        b.begin_mutation(&mv).unwrap();
        assert!(issue_edit::lock(&b.edits()).busy("A"));
        assert_eq!(b.answer("A", Err(ExecError::NoAnswer)), vec![Intent::Refresh]);
        assert!(!issue_edit::lock(&b.edits()).busy("A"));
        assert!(b.pending("A").is_none());
        assert_eq!(b.notice("A"), Some("no answer from the daemon"));
        // The card takes its next command.
        assert!(b.begin_mutation(&mv).is_ok());
    }
}
