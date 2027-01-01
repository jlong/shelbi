//! The workflow editor (`dt-wf-editor-form`): one workflow, full window,
//! without the sidebar, as the Workflow Builder (2305:10965) and Workflow
//! Form (2252:29281) frames draw it. Settings ▸ Workflows opens it (a row's
//! click, its edit button, a workflow just created); the window hides the
//! settings sidebar while it shows.
//!
//! **The titlebar row** (the frames' Header): room for the traffic lights,
//! Back, the workflow's name with its Default badge, the Builder | Form
//! segmented control in the middle, then Discard changes (only with unsaved
//! edits), Save changes (disabled while there are none) and a ⋮ menu with
//! Edit YAML, Duplicate, Set as default and Delete.
//!
//! **The Form** (`Plans/desktop-settings-redesign.md`, "Workflow editor"):
//! the Settings scaffold inside, a centered column 960 wide (wider than a
//! page, for its tables) with no title (the titlebar holds the name), its
//! sections 40 apart. Details (Name, Description, Initial status, Produces as
//! an option list, a card of rows; on a project with a tracker, a Track in Linear switch whose
//! row a note follows while open issues on the workflow live in the other
//! place, with Move these N issues); Statuses, on the Settings table (a drag handle, the
//! status, its Owner and Agent as quiet Selects, its Workspace tags as a
//! quiet field, Remove on hover) with Manage statuses and Add status;
//! Transitions, on the table too (From and To as quiet Selects, the actions
//! as pills with a menu each and a + to add one, Details and Delete on
//! hover) with Add transition, and under the table any open Details and
//! Run script; Git (Base branch, Branch name, Merge strategy); Review (the
//! mode as an option list, and its recipe's fields when it runs the
//! branch); Automation (Required fields, Zen settings); and a Danger zone
//! whose Delete workflow asks first. Neither table sorts: their order is
//! the workflow's.
//! **The Builder** (`workflow_builder`, `dt-wf-editor-builder`) draws the
//! same draft as a graph; the editor opens on it.
//!
//! **Run script** is an action of the editor's over a transition's `run`,
//! `ready` and `ready_timeout` (not a git action, so not in its YAML
//! `actions`): its chip sits last in the row, since the commands run after
//! the git actions, and the + menu offers it while the transition has none.
//! Its editor opens under the row (Edit in the chip's menu, or picking it
//! from +): the commands one field each, dragged by their handles to
//! reorder, Add command, Ready check and Ready timeout, Done. Remove clears
//! all three keys. In the Form it opens under the Transitions table.
//!
//! Every field edits a draft ([`EditorState`]) through
//! `shelbi_state::workflow_config`; nothing is written until Save. Pickers
//! apply when picked, text fields as typed (Name at Save, since a rename
//! reads the board). A change the model refuses shows its message under the
//! field or row it concerns. Discard reverts; Back, Esc, Manage project
//! statuses, Duplicate and Edit YAML ask to save or discard unsaved edits
//! first.
//!
//! **Edit YAML** opens the workflow's file in the user's editor. When the
//! window comes back to the front, the file is read again into a clean
//! draft; a draft edited meanwhile is kept, and its save is refused should
//! it overwrite the hand edit (the model's check for files changed on disk).
//!
//! A transition's **Details** (its row's gear, on hover) open under the
//! table: the keys the row can't show (`target`, `url`).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    canvas, deferred, div, prelude::*, px, AnyElement, App, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, MouseDownEvent, Pixels, Point, Role, ScrollHandle, SharedString, Stateful, Subscription, Window,
};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use shelbi_app::settings::workflows::{Edit, WorkflowsState};
use shelbi_app::source::{ProjectHandle, ProjectSource};
use shelbi_core::{Owner, TransitionAction};
use shelbi_state::workflow_config::WorkflowConfig;

use super::settings_ui::table::{self, action_label as row_label, Body, Cell, Column, Empty, Row, RowAction, Table, TableEvent, TableState};
use super::settings_ui::{
    callout, card, confirm_dialog, control_w, footnote as ui_footnote, row_inline, row_stacked, scrim, section,
    CalloutTone, DialogFocus, Skeleton, CARD_RADIUS, CONFIRM_W, ERROR_ICON, ERROR_ICON_GAP, FOOTNOTE_GAP,
    LABEL_DESCRIPTION_GAP, PAGE_PAD_BOTTOM, PAGE_PAD_TOP, PAGE_PAD_X, ROW_CONTROL_GAP, ROW_PAD_X, ROW_PAD_Y,
    ROW_TEXT_MAX_W, SECTION_GAP, SECTION_HEAD_GAP, SECTION_TITLE_DESCRIPTION_GAP, STACK_GAP,
};
use super::sidebar;
use super::workflow_builder::ActionGhost;
use super::workflow_builder_state::BuilderState;
use super::workflow_editor_state::{
    action_label, open_issues, owner_label, run_delete, run_duplicate, run_move, run_save, strategy_label,
    produces_help, produces_label, track_help, track_label, zen_custom_help, Change, OpenIssue,
    DetailsForm, EditorState, Field, GitForm, Leave, Mode, ReviewForm, ReviewMode, SaveJob, SaveOutcome, ScriptForm,
    TextForm, ACTIONS, ADD_COMMAND, ALL_STATUSES_ADDED, DESCRIPTION_PLACEHOLDER, DETAILS_TARGET, DETAILS_URL,
    PARAMS_HELP, PRODUCES, REVIEW_FIELDS, RUN_HELP, RUN_PLACEHOLDER, RUN_SCRIPT, SCRIPT_READY, SCRIPT_TIMEOUT,
    SCRIPT_TIMEOUT_UNIT, STRATEGIES, TAGS_PLACEHOLDER, TRANSITIONS_HELP, ZEN_PROJECT_HELP,
};
use super::workflow_graph::Pt;
use super::workflows_state::category_label;
use crate::assets::{glyph, glyphs, heroicon, icons, Icon};
use crate::elements::controls;
use crate::elements::option_list::{option_list, OptionItem};
use crate::elements::placed::placed;
use crate::elements::select::{Leading, Select, SelectEvent, SelectGroup, SelectOption, SelectWidth};
use crate::elements::window_drag;
use crate::theme::card;
use crate::theme::motion::fill_layer;
use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, IconButtonSize, Type, Typography};
use crate::theme::Theme;

/// The Header's toolbar buttons (Back, ⋮).
const TOOLBAR_BUTTON: f32 = 32.0;
/// The Form's column: wider than a Settings page (800), for its tables.
const FORM_MAX_W: f32 = 960.0;
/// The tables' ids: their debug selectors are `workflow-status-row-<id>`,
/// `workflow-status-delete-<id>`, `workflow-transition-row-<n>`,
/// `workflow-transition-details-<n>`, ...
const STATUS_TABLE: &str = "workflow-status";
const TRANSITION_TABLE: &str = "workflow-transition";
/// The Workflow statuses table's fixed columns (Status takes the rest).
const OWNER_W: f32 = 140.0;
const AGENT_W: f32 = 180.0;
const TAGS_W: f32 = 200.0;
/// The Transitions table's From column (its Select, then the arrow 16
/// after it) and To column (its Select).
const FROM_SELECT_W: f32 = 152.0;
const ARROW_GAP: f32 = 16.0;
const FROM_W: f32 = FROM_SELECT_W + ARROW_GAP + 16.0;
const TO_W: f32 = 168.0;
/// How far a quiet control's value sits in from its edge (a Select's 12,
/// a field's 8 inside its 1pt edge): a table cell shifts the control out by
/// it, so the value lines up with the column's heading.
const SELECT_PAD: f32 = 12.0;
const FIELD_PAD: f32 = 9.0;
/// A Run script command's drag handle.
const ROW_BUTTON: f32 = 24.0;
/// The cards under the Transitions table (their selectors).
const DETAILS_CARD: &str = "workflow-details";
const SCRIPT_CARD: &str = "workflow-script";
/// The room kept under a card scrolled into view.
const REVEAL_MARGIN: f32 = 24.0;
/// The destructive action's words (the ⋮ item, the Danger zone, the
/// confirm).
const DELETE_WORKFLOW: &str = "Delete workflow";
/// A status's Remove, and why the last one can't go.
const REMOVE_STATUS: &str = "Remove from this workflow";
const ONLY_STATUS: &str = "A workflow needs at least one status";
/// Under the Workflow statuses table.
const STATUSES_FOOTNOTE: &str = "Owner applies when Zen is off. Tags limit which workspaces qualify.";
/// A menu's width, and its gap under its button.
pub(super) const MENU_W: f32 = 200.0;
pub(super) const MENU_GAP: f32 = 6.0;
/// The leave prompt's width.
pub(super) const PROMPT_W: f32 = 400.0;

/// What the editor tells the settings view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorEvent {
    /// Back to Settings ▸ Workflows.
    Close,
    /// Back to the Workflows page's Statuses.
    ManageStatuses,
}

/// The menu that's open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Menu {
    More,
    AddStatus,
    Owner(String),
    Agent(String),
    From(usize),
    To(usize),
    /// Transition `.0`'s action chip at `.1`.
    Action(usize, usize),
    /// Transition `.0`'s Run script chip.
    Script(usize),
    AddAction(usize),
    // The Builder's (`workflow_builder`).
    BuilderAddStatus,
    Zoom,
    /// The status inspector's Status picker.
    InspectStatus,
    DrawFrom,
    NewFrom,
    NewTo,
    /// New transition's action at this slot.
    NewAction(usize),
    NewAddAction,
    /// The transition inspector's action at `.1` of transition `.0`.
    BuilderAction(usize, usize),
}

/// The open Details panel's fields.
struct Details {
    index: usize,
    target: Entity<InputState>,
    url: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

/// The open Run script editor's fields: a command each, in order, then
/// Ready check and Ready timeout.
pub(super) struct Script {
    pub(super) index: usize,
    commands: Vec<(Entity<InputState>, Subscription)>,
    ready: Entity<InputState>,
    timeout: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

/// A Run script command being dragged by its handle.
#[derive(Debug, Clone)]
pub struct CommandDrag {
    slot: usize,
    label: SharedString,
}

/// The Run the branch fields, in [`ReviewForm`]'s order.
struct ReviewInputs {
    serve: Entity<InputState>,
    setup: Entity<InputState>,
    ready: Entity<InputState>,
    url: Entity<InputState>,
    workdir: Entity<InputState>,
}

/// A Workflow statuses row's quiet Selects: its Owner and Agent.
struct StatusSelects {
    owner: Entity<Select>,
    agent: Entity<Select>,
    _subscriptions: [Subscription; 2],
}

/// A Transitions row's quiet Selects: its From and To.
struct TransitionSelects {
    from: Entity<Select>,
    to: Entity<Select>,
    _subscriptions: [Subscription; 2],
}

/// The workflow editor.
/// How the editor sends a move-home mutation ([`WorkflowEditor::mover`]).
pub type Mover = Arc<dyn Fn(&shelbi_app::Mutation) -> Result<(), String> + Send + Sync>;

/// The daemon behind `link`: each mutation sent and its answer awaited.
fn link_mover(link: shelbi_app::source::ProjectLink) -> Mover {
    Arc::new(move |m| link.mutate(m, None, &mut |_, _| {}).map(|_| ()).map_err(|e| e.to_string()))
}

pub struct WorkflowEditor {
    /// The window's project, read through its source.
    source: Arc<dyn ProjectSource>,
    /// The window's project, saved through it (wherever it lives).
    handle: ProjectHandle,
    /// Sends one issue's move to the project's daemon (Move these N
    /// issues): the handle's link, which routes a far project's to its hub.
    mover: Mover,
    /// `None` until the workflow config has loaded.
    pub(super) state: Option<EditorState>,
    load_error: Option<String>,
    name: Entity<InputState>,
    description: Entity<InputState>,
    base_branch: Entity<InputState>,
    branch: Entity<InputState>,
    params: Entity<InputState>,
    review: ReviewInputs,
    /// Each status's Workspace tags field, by id (the Form's row and the
    /// Builder's inspector share it).
    pub(super) tags: HashMap<String, (Entity<InputState>, Subscription)>,
    details: Option<Details>,
    pub(super) script: Option<Script>,
    /// The Form card just opened under the Transitions table (its
    /// selector), to scroll into view at its next paint ([`WorkflowEditor::reveal_probe`]).
    reveal: Option<&'static str>,
    /// The Form's Selects: Initial status, Merge strategy, each status's
    /// Owner and Agent (by id), each transition's From and To (by index).
    initial_select: Entity<Select>,
    strategy_select: Entity<Select>,
    status_selects: HashMap<String, StatusSelects>,
    transition_selects: Vec<TransitionSelects>,
    /// What the Selects last showed, so they're only set again when the
    /// draft changes under them.
    selects_shown: Option<String>,
    /// The Form's two tables.
    statuses_table: Entity<TableState>,
    transitions_table: Entity<TableState>,
    /// The option lists' keyboard focus (Review mode, Zen settings).
    produces_focus: FocusHandle,
    review_focus: FocusHandle,
    zen_focus: FocusHandle,
    /// The Track in Linear switch's row.
    track_focus: FocusHandle,
    /// The skeleton while the workflow loads.
    loading: Entity<Skeleton>,
    /// The Delete workflow confirm is up, and the button the keyboard is
    /// on.
    confirm_delete: bool,
    dialog_button: DialogFocus,
    dialog_focus: FocusHandle,
    pub(super) menu: Option<Menu>,
    /// Where the open menu's button last painted (its own click toggles it).
    menu_anchor: style::Anchor,
    scroll: ScrollHandle,
    /// The Builder's selection, drawing, focus and viewport.
    pub(super) builder: BuilderState,
    /// The Builder's inspector, and the Status panel's offset kept while a
    /// transition panel that goes back to it shows.
    pub(super) inspector_scroll: ScrollHandle,
    pub(super) back_scroll: Option<Point<Pixels>>,
    /// Where the Builder's canvas and its graph frame last painted.
    pub(super) canvas_anchor: style::Anchor,
    pub(super) frame_anchor: style::Anchor,
    pub(super) canvas_focus: FocusHandle,
    /// The Builder's action rows' drag handles, by slot (a list holds each
    /// action at most once).
    pub(super) action_focus: Vec<FocusHandle>,
    /// Where a press on the canvas's background went down (a click there
    /// deselects).
    pub(super) pressed_at: Option<Pt>,
    /// Read the file again when the window is next active (Edit YAML sent
    /// the user to their editor).
    reload_on_return: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<EditorEvent> for WorkflowEditor {}

impl WorkflowEditor {
    /// Edit workflow `name` of `project`, from `config` when the caller has
    /// it loaded (else it is read off the UI thread; a test's editor reads
    /// no disk).
    pub fn new(
        handle: &ProjectHandle,
        name: &str,
        config: Option<WorkflowConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = |cx: &mut Context<Self>| cx.new(|cx| InputState::new(window, cx));
        let (name_input, description, base_branch, branch, params) =
            (field(cx), field(cx), field(cx), field(cx), field(cx));
        let review = ReviewInputs {
            serve: field(cx),
            setup: field(cx),
            ready: field(cx),
            url: field(cx),
            workdir: field(cx),
        };
        let mut subscriptions = vec![cx.subscribe_in(&name_input, window, |this, input, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                let text = input.read(cx).value().to_string();
                if let Some(state) = this.state.as_mut() {
                    state.type_name(&text);
                }
                cx.notify();
            }
        })];
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && std::mem::take(&mut this.reload_on_return) {
                this.read_again(window, cx);
            }
        }));
        let texts = [&description, &base_branch, &branch, &params, &review.serve, &review.setup, &review.ready, &review.url, &review.workdir];
        for input in texts {
            subscriptions.push(cx.subscribe_in(input, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.typed(cx);
                }
            }));
        }
        let initial_select = cx.new(|cx| Select::new("workflow-initial-status-select", cx));
        let strategy_select = cx.new(|cx| {
            let mut s = Select::new("workflow-merge-strategy-select", cx);
            s.set_groups(vec![SelectGroup::new(STRATEGIES.iter().map(|&m| SelectOption::new(strategy_label(m))).collect())], cx);
            s
        });
        subscriptions.push(cx.subscribe_in(&initial_select, window, |this, _, event: &SelectEvent, window, cx| {
            let SelectEvent::Picked(ix) = *event else { return };
            let id = this.state.as_ref().and_then(|s| s.workflow().statuses.get(ix)).map(|s| s.id.clone());
            if let Some(id) = id {
                this.change(Change::InitialStatus(id), window, cx);
            }
        }));
        subscriptions.push(cx.subscribe_in(&strategy_select, window, |this, _, event: &SelectEvent, window, cx| {
            let SelectEvent::Picked(ix) = *event else { return };
            let Some(&merge_strategy) = STRATEGIES.get(ix) else { return };
            let form = GitForm {
                base_branch: this.base_branch.read(cx).value().to_string(),
                branch: this.branch.read(cx).value().to_string(),
                merge_strategy,
            };
            this.change(Change::Git(form), window, cx);
        }));
        let statuses_table = cx.new(|cx| TableState::new(STATUS_TABLE, cx));
        let transitions_table = cx.new(|cx| TableState::new(TRANSITION_TABLE, cx));
        subscriptions.push(cx.subscribe_in(&statuses_table, window, |this, _, event: &TableEvent, window, cx| {
            match event {
                TableEvent::Reordered { dragged, onto } => this.drop_status(dragged, onto, window, cx),
                TableEvent::Action { row, action: "delete" } | TableEvent::Delete(row)
                    if this.state.as_ref().is_some_and(|s| s.workflow().statuses.len() > 1) =>
                {
                    this.change(Change::RemoveStatus(row.to_string()), window, cx);
                }
                _ => {}
            }
        }));
        subscriptions.push(cx.subscribe_in(&transitions_table, window, |this, _, event: &TableEvent, window, cx| {
            let index = |row: &SharedString| row.parse::<usize>().ok();
            match event {
                TableEvent::Action { row, action: "details" } => {
                    if let Some(i) = index(row) {
                        this.toggle_details(i, window, cx);
                    }
                }
                TableEvent::Action { row, action: "delete" } | TableEvent::Delete(row) => {
                    if let Some(i) = index(row) {
                        this.change(Change::RemoveTransition(i), window, cx);
                    }
                }
                TableEvent::EmptyAction => this.change(Change::AddTransition, window, cx),
                _ => {}
            }
        }));
        let mut editor = WorkflowEditor {
            source: handle.source.clone(),
            handle: handle.clone(),
            mover: link_mover(handle.link.clone()),
            state: None,
            load_error: None,
            name: name_input,
            description,
            base_branch,
            branch,
            params,
            review,
            tags: HashMap::new(),
            details: None,
            script: None,
            reveal: None,
            initial_select,
            strategy_select,
            status_selects: HashMap::new(),
            transition_selects: Vec::new(),
            selects_shown: None,
            statuses_table,
            transitions_table,
            produces_focus: cx.focus_handle(),
            review_focus: cx.focus_handle(),
            zen_focus: cx.focus_handle(),
            track_focus: cx.focus_handle(),
            loading: cx.new(Skeleton::new),
            confirm_delete: false,
            dialog_button: DialogFocus::Confirm,
            dialog_focus: cx.focus_handle(),
            menu: None,
            menu_anchor: Default::default(),
            scroll: ScrollHandle::new(),
            builder: BuilderState::default(),
            inspector_scroll: ScrollHandle::new(),
            back_scroll: None,
            canvas_anchor: Default::default(),
            frame_anchor: Default::default(),
            canvas_focus: cx.focus_handle(),
            action_focus: (0..ACTIONS.len()).map(|_| cx.focus_handle()).collect(),
            pressed_at: None,
            reload_on_return: false,
            _subscriptions: subscriptions,
        };
        match config {
            Some(config) if config.workflow(name).is_some() => editor.show(EditorState::new(config, name), window, cx),
            Some(_) => editor.load_error = Some(format!("There is no workflow named {name}.")),
            None if cfg!(test) => editor.load_error = Some("The workflows haven’t loaded.".into()),
            None => editor.load(name.to_string(), window, cx),
        }
        // The project's own git values, the Git fields' placeholders (a
        // test's editor keeps the defaults, reading no disk).
        if !cfg!(test) {
            let source = handle.source.clone();
            let read = cx.background_executor().spawn(async move { source.project_git() });
            cx.spawn(async move |this, cx| {
                let git = read.await;
                this.update(cx, |this, cx| {
                    if let Some(state) = this.state.as_mut() {
                        state.set_project_git(git);
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
            editor.read_open_issues(cx);
        }
        editor
    }

    /// Read the board's open issues off the UI thread, for the Track note.
    fn read_open_issues(&mut self, cx: &mut Context<Self>) {
        let source = self.source.clone();
        let read = cx.background_executor().spawn(async move { open_issues(&source.open_board()) });
        cx.spawn(async move |this, cx| {
            let open = read.await;
            this.update(cx, |this, cx| {
                if let Some(state) = this.state.as_mut() {
                    state.set_open_issues(open);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The board's open issues as `issues`, for a test or an offscreen
    /// render (no board read).
    #[cfg(any(test, feature = "visual-check"))]
    pub fn set_open_issues(&mut self, issues: Vec<OpenIssue>, cx: &mut Context<Self>) {
        if let Some(state) = self.state.as_mut() {
            state.set_open_issues(Some(issues));
        }
        cx.notify();
    }

    /// Send Move these N issues' mutations through `mover` instead of the
    /// project's daemon.
    #[cfg(test)]
    pub fn set_mover(&mut self, mover: Mover) {
        self.mover = mover;
    }

    /// Move these N issues: the shared move off the UI thread, then the
    /// board read again so the note's count follows.
    fn move_issues(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.state.as_mut().and_then(EditorState::begin_move) else {
            return;
        };
        let source = self.source.clone();
        let mover = self.mover.clone();
        let work = cx.background_executor().spawn(async move {
            let outcome = run_move(&job, &*mover);
            let open = if cfg!(test) { None } else { open_issues(&source.open_board()) };
            (job.to, outcome, open)
        });
        cx.spawn(async move |this, cx| {
            let (to, outcome, open) = work.await;
            this.update(cx, |this, cx| {
                if let Some(state) = this.state.as_mut() {
                    state.moved(to, outcome);
                    if open.is_some() {
                        state.set_open_issues(open);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Read the workflow config off the UI thread and edit `name`.
    fn load(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.source.clone();
        let read = cx.background_executor().spawn(async move { source.workflow_config() });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            this.update_in(cx, |this, window, cx| {
                match config {
                    Ok(config) if config.workflow(&name).is_some() => this.show(EditorState::new(config, &name), window, cx),
                    Ok(_) => this.load_error = Some(format!("There is no workflow named {name}.")),
                    Err(e) => this.load_error = Some(format!("Couldn’t read the workflows: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Edit `state` from here on: every field shows it.
    fn show(&mut self, state: EditorState, window: &mut Window, cx: &mut Context<Self>) {
        let git = self.state.as_ref().map(|s| s.project_git().clone());
        let open = self.state.as_ref().and_then(|s| s.known_issues().map(<[OpenIssue]>::to_vec));
        self.state = Some(state);
        if let (Some(state), Some(git)) = (self.state.as_mut(), git) {
            state.set_project_git(git);
        }
        if let (Some(state), Some(open)) = (self.state.as_mut(), open) {
            if state.known_issues().is_none() {
                state.set_open_issues(Some(open));
            }
        }
        self.details = None;
        self.script = None;
        self.menu = None;
        self.tags.clear();
        self.builder = BuilderState::default();
        self.sync(true, window, cx);
    }

    /// Put the draft's values in the fields: all of them (`force`), or
    /// those not being typed in. Gives new statuses their tags field.
    fn sync(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        // The draft's text, through the shared form both clients fill their
        // fields from.
        let form = state.text_form(self.details.as_ref().map(|d| d.index), None);
        let review = form.review.clone();
        let mut values = vec![
            (self.name.clone(), state.typed_name().to_string()),
            (self.description.clone(), form.description),
            (self.base_branch.clone(), form.base_branch),
            (self.branch.clone(), form.branch),
            (self.params.clone(), form.params),
            (self.review.serve.clone(), review.serve),
            (self.review.setup.clone(), review.setup),
            (self.review.ready.clone(), review.ready),
            (self.review.url.clone(), review.url),
            (self.review.workdir.clone(), review.workdir),
        ];
        let ids: Vec<String> = form.tags.iter().map(|(id, _)| id.clone()).collect();
        self.tags.retain(|id, _| ids.contains(id));
        for (id, text) in form.tags {
            if let Some((input, _)) = self.tags.get(&id) {
                values.push((input.clone(), text));
                continue;
            }
            let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
            let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.typed(cx);
                }
            });
            self.tags.insert(id, (input, sub));
        }
        for (input, value) in values {
            let typing = input.read(cx).focus_handle(cx).is_focused(window);
            if (force || !typing) && input.read(cx).value() != value.as_str() {
                input.update(cx, |s, cx| s.set_value(value, window, cx));
            }
        }
        if let Some(details) = &self.details {
            let form = state.details_form(details.index);
            for (input, value) in [(details.target.clone(), form.target), (details.url.clone(), form.url)] {
                if input.read(cx).value() != value.as_str() {
                    input.update(cx, |s, cx| s.set_value(value, window, cx));
                }
            }
        }
        self.sync_script(window, cx);
    }

    /// The open Run script's fields take the draft's script when it differs
    /// from theirs (a blank command row isn't a difference); it closes when
    /// its transition is gone.
    fn sync_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(state), Some(script)) = (self.state.as_ref(), self.script.as_ref()) else {
            return;
        };
        let index = script.index;
        if index >= state.transitions().len() {
            self.script = None;
            return;
        }
        let draft = state.script_form(index);
        let mut fields = self.script_form(script, cx);
        fields.run.retain(|l| !l.trim().is_empty());
        fields.run.iter_mut().for_each(|l| *l = l.trim().to_string());
        if fields != draft {
            self.open_script(index, false, window, cx);
        }
    }

    /// What the text fields hold (the shared [`TextForm`]).
    fn text_form(&self, cx: &App) -> TextForm {
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let mut tags: Vec<(String, String)> = self.tags.iter().map(|(id, (input, _))| (id.clone(), value(input))).collect();
        tags.sort();
        TextForm {
            description: value(&self.description),
            base_branch: value(&self.base_branch),
            branch: value(&self.branch),
            params: value(&self.params),
            review: self.review_form(cx),
            tags,
            details: self.details.as_ref().map(|d| (d.index, self.details_form(d, cx))),
            script: self.script.as_ref().map(|s| (s.index, self.script_form(s, cx))),
        }
    }

    /// What the text fields hold, as changes (Save applies those that
    /// differ from the draft).
    fn texts(&self, cx: &App) -> Vec<Change> {
        match self.state.as_ref() {
            Some(state) => state.text_changes(&self.text_form(cx)),
            None => Vec::new(),
        }
    }

    fn review_form(&self, cx: &App) -> ReviewForm {
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        ReviewForm {
            serve: value(&self.review.serve),
            setup: value(&self.review.setup),
            ready: value(&self.review.ready),
            url: value(&self.review.url),
            workdir: value(&self.review.workdir),
        }
    }

    fn details_form(&self, details: &Details, cx: &App) -> DetailsForm {
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        DetailsForm { target: value(&details.target), url: value(&details.url) }
    }

    fn script_form(&self, script: &Script, cx: &App) -> ScriptForm {
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        ScriptForm {
            run: script.commands.iter().map(|(input, _)| value(input)).collect(),
            ready: value(&script.ready),
            ready_timeout: value(&script.timeout),
        }
    }

    /// A text field changed: make each text change that differs from the
    /// draft (none does when the view itself filled the field).
    fn typed(&mut self, cx: &mut Context<Self>) {
        let form = self.text_form(cx);
        if let Some(state) = self.state.as_mut() {
            state.type_texts(&form);
        }
        cx.notify();
    }

    /// Make `change` (a picker's, a button's).
    pub(super) fn change(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        // Removing a transition (or a status, with its transitions)
        // renumbers the rest: the open Details would be another's.
        if matches!(change, Change::RemoveTransition(_) | Change::RemoveStatus(_)) {
            self.details = None;
            self.script = None;
        }
        if matches!(change, Change::RemoveScript(i) if self.script.as_ref().is_some_and(|s| s.index == i)) {
            self.script = None;
        }
        let structural = matches!(change, Change::AddStatus(_) | Change::RemoveStatus(_));
        if let Some(state) = self.state.as_mut() {
            state.change(change);
        }
        if structural {
            self.sync(false, window, cx);
        }
        cx.notify();
    }

    fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.menu = if self.menu.as_ref() == Some(&menu) { None } else { Some(menu) };
        cx.notify();
    }

    /// Builder or Form: both show the one draft, so the Form's fields take
    /// whatever the Builder changed.
    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.state.as_mut() {
            state.mode = mode;
        }
        self.menu = None;
        self.reveal = None;
        self.sync(false, window, cx);
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Save, Discard, leaving

    /// Save changes.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let texts = self.texts(cx);
        let job = self.state.as_mut().and_then(|s| s.begin_save(texts));
        self.run_save(job, window, cx);
    }

    fn run_save(&mut self, job: Option<SaveJob>, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(job) = job else {
            cx.notify();
            return;
        };
        let store = self.handle.clone();
        let save = cx.background_executor().spawn(async move { run_save(job, &store) });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = save.await;
            this.update_in(cx, |this, window, cx| this.saved(outcome, window, cx)).ok();
        })
        .detach();
        cx.notify();
    }

    fn saved(&mut self, outcome: SaveOutcome, window: &mut Window, cx: &mut Context<Self>) {
        let ok = outcome.is_ok();
        let then = self.state.as_mut().and_then(|s| s.saved(outcome));
        if ok {
            self.sync(true, window, cx);
        }
        if let Some(then) = then {
            self.go(then, window, cx);
        }
        cx.notify();
    }

    /// Discard changes: the draft goes back to the files (read again when
    /// they changed under the last save).
    pub fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let reload = self.state.as_mut().is_some_and(EditorState::discard);
        self.sync(true, window, cx);
        if reload && !cfg!(test) {
            self.read_again(window, cx);
        }
        cx.notify();
    }

    /// Read the files again into the draft, unless it holds edits (or a
    /// save is running) by the time they're read. Closes when the workflow
    /// is gone from them.
    fn read_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.source.clone();
        let read = cx.background_executor().spawn(async move { source.workflow_config() });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            this.update_in(cx, |this, window, cx| {
                let Some(state) = this.state.as_mut() else {
                    return;
                };
                if state.is_dirty() || state.busy() {
                    return;
                }
                match config {
                    Ok(config) => {
                        if state.reloaded(config) {
                            this.sync(true, window, cx);
                        } else {
                            cx.emit(EditorEvent::Close);
                        }
                    }
                    Err(e) => this.load_error = Some(format!("Couldn’t read the workflows: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Open the workflow's file (as saved) in the user's editor; the draft
    /// is read again when the window comes back to the front.
    fn edit_yaml(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let path = state.file();
        self.reload_on_return = true;
        if self.handle.link.is_remote() {
            // The file is on the far machine: an editor session there.
            let path = path.to_string_lossy().into_owned();
            let label = super::far_editor::label_of(&path);
            let file = shelbi_app::far::FarFile::path(path);
            super::far_editor::open_from(&self.handle.link, file, label, cx, |this: &mut Self, e, cx| {
                if let Some(state) = this.state.as_mut() {
                    state.open_failed(e);
                    cx.notify();
                }
            });
            return;
        }
        let open = cx.background_executor().spawn(async move {
            let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            if !path.exists() {
                return Err(format!("Couldn’t find {file}."));
            }
            super::external_edit::open_file(&path).map_err(|e| format!("Couldn’t open {file}: {e}"))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = open.await;
            this.update(cx, |this, cx| {
                if let (Err(e), Some(state)) = (result, this.state.as_mut()) {
                    state.open_failed(e);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Back (or Esc): close, asking first about unsaved edits. Esc with the
    /// prompt up or a menu open closes that instead, and in the Builder
    /// steps back out of a drawing or a selection first.
    pub fn back(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
            return;
        }
        if let Some(state) = self.state.as_mut() {
            if state.prompt().is_some() {
                state.cancel_prompt();
                cx.notify();
                return;
            }
        }
        if self.state.as_ref().is_some_and(|s| s.mode == Mode::Builder) && self.step_back() {
            cx.notify();
            return;
        }
        self.leave(Leave::Back, None, cx);
    }

    /// Leave for `then`, or put the prompt up first.
    fn leave(&mut self, then: Leave, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.menu = None;
        let go = match self.state.as_mut() {
            Some(state) => state.leave(then),
            None => Some(then),
        };
        match (go, window) {
            (Some(then), Some(window)) => self.go(then, window, cx),
            (Some(Leave::Back), None) => cx.emit(EditorEvent::Close),
            (Some(Leave::ManageStatuses), None) => cx.emit(EditorEvent::ManageStatuses),
            (Some(Leave::Duplicate | Leave::EditYaml), None) | (None, _) => {}
        }
        cx.notify();
    }

    fn go(&mut self, then: Leave, window: &mut Window, cx: &mut Context<Self>) {
        match then {
            Leave::Back => cx.emit(EditorEvent::Close),
            Leave::ManageStatuses => cx.emit(EditorEvent::ManageStatuses),
            Leave::Duplicate => self.duplicate(window, cx),
            Leave::EditYaml => self.edit_yaml(window, cx),
        }
    }

    /// Copy the workflow as saved and edit the copy.
    fn duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.state.as_mut() else {
            return;
        };
        let (name, copy) = (state.name().to_string(), state.duplicate_name());
        let Some(base) = state.begin_job() else {
            return;
        };
        let job = cx.background_executor().spawn({
            let copy = copy.clone();
            let store = self.handle.clone();
            async move { run_duplicate(base, &name, &copy, &store) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let done = job.await;
            this.update_in(cx, |this, window, cx| {
                match done {
                    Ok(config) => this.show(EditorState::new(config, &copy), window, cx),
                    Err(e) => {
                        if let Some(state) = this.state.as_mut() {
                            state.job_failed(e);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Ask before deleting the workflow: the confirm dialog, its Delete
    /// workflow under the keyboard.
    fn ask_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if self.state.as_ref().is_none_or(|s| s.delete_blocked().is_some()) {
            cx.notify();
            return;
        }
        self.confirm_delete = true;
        self.dialog_button = DialogFocus::Confirm;
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    fn cancel_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.as_ref().is_some_and(EditorState::busy) {
            return;
        }
        self.confirm_delete = false;
        window.blur(cx);
        cx.notify();
    }

    /// The confirm's keys: Esc cancels, Return presses the button the
    /// keyboard is on, Tab and the arrows move between the two.
    fn dialog_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.cancel_delete(window, cx),
            "enter" => match self.dialog_button {
                DialogFocus::Confirm => self.delete(window, cx),
                DialogFocus::Cancel => self.cancel_delete(window, cx),
            },
            "tab" | "left" | "right" => {
                self.dialog_button = match self.dialog_button {
                    DialogFocus::Confirm => DialogFocus::Cancel,
                    DialogFocus::Cancel => DialogFocus::Confirm,
                };
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Delete the workflow (refused while open issues use it) and close; a
    /// failure closes the confirm and shows over the Form.
    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(state) = self.state.as_mut() else {
            return;
        };
        if state.delete_blocked().is_some() {
            self.confirm_delete = false;
            cx.notify();
            return;
        }
        let name = state.name().to_string();
        let Some(base) = state.begin_job() else {
            return;
        };
        let store = self.handle.clone();
        let job = cx.background_executor().spawn(async move { run_delete(base, &name, &store) });
        cx.spawn_in(window, async move |this, cx| {
            let done = job.await;
            this.update(cx, |this, cx| {
                this.confirm_delete = false;
                match done {
                    Ok(()) => cx.emit(EditorEvent::Close),
                    Err(e) => {
                        if let Some(state) = this.state.as_mut() {
                            state.job_failed(e);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Give the Form's Selects the draft's statuses, agents and picks: made
    /// for statuses and transitions new to it, dropped for those gone, and
    /// set only when what they show has changed.
    fn sync_selects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let statuses = state.workflow().statuses.clone();
        let transitions: Vec<(String, String)> = state.transitions().iter().map(|t| (t.from.clone(), t.to.clone())).collect();
        let agents = state.agents();
        let initial = state.initial_status().map(|s| s.id.clone());
        let strategy = state.git_form().merge_strategy;
        let initial_invalid = state.error_at(&Field::InitialStatus).is_some();
        let shown = format!("{statuses:?}|{transitions:?}|{agents:?}|{initial:?}|{strategy:?}|{initial_invalid}");
        if self.selects_shown.as_deref() == Some(shown.as_str()) {
            return;
        }
        self.selects_shown = Some(shown);

        // The statuses as options, each after its board glyph.
        let status_options: Vec<SelectOption> = statuses
            .iter()
            .map(|s| {
                let category = s.category;
                SelectOption::new(s.name.clone())
                    .leading(Leading::Custom(Rc::new(move |theme: &Theme| style::status_icon(category, theme).into_any_element())))
            })
            .collect();
        let position = |id: &str| statuses.iter().position(|s| s.id == id);
        let pick_status = |select: &Entity<Select>, id: &str, cx: &mut Context<Self>| {
            let at = position(id);
            let options = status_options.clone();
            let missing = at.is_none().then(|| SelectOption::new(id.to_string()));
            select.update(cx, |s, cx| {
                s.set_groups(vec![SelectGroup::new(options)], cx);
                s.set_selected(at, cx);
                s.set_value(missing, cx);
            });
        };

        pick_status(&self.initial_select.clone(), initial.as_deref().unwrap_or_default(), cx);
        self.initial_select.update(cx, |s, cx| s.set_invalid(initial_invalid, cx));
        let strategy_at = STRATEGIES.iter().position(|&m| m == strategy);
        self.strategy_select.update(cx, |s, cx| s.set_selected(strategy_at, cx));

        // Each status's Owner and Agent.
        self.status_selects.retain(|id, _| statuses.iter().any(|s| &s.id == id));
        let agent_options: Vec<SelectOption> =
            agents.iter().map(|a| SelectOption::new(a.clone())).chain([SelectOption::new(table::NONE)]).collect();
        for s in &statuses {
            if !self.status_selects.contains_key(&s.id) {
                let selects = self.status_selects_for(&s.id, window, cx);
                self.status_selects.insert(s.id.clone(), selects);
            }
            let selects = &self.status_selects[&s.id];
            let owner_at = [Owner::User, Owner::Agent].iter().position(|&o| o == s.owner);
            let agent_at = match &s.agent {
                Some(a) => agents.iter().position(|x| x == a),
                None => Some(agents.len()),
            };
            let missing = s.agent.clone().filter(|_| agent_at.is_none()).map(SelectOption::new);
            let options = agent_options.clone();
            selects.owner.update(cx, |sel, cx| sel.set_selected(owner_at, cx));
            selects.agent.update(cx, |sel, cx| {
                sel.set_groups(vec![SelectGroup::new(options)], cx);
                sel.set_selected(agent_at, cx);
                sel.set_value(missing, cx);
            });
        }

        // Each transition's From and To.
        self.transition_selects.truncate(transitions.len());
        while self.transition_selects.len() < transitions.len() {
            let selects = self.transition_selects_for(self.transition_selects.len(), window, cx);
            self.transition_selects.push(selects);
        }
        for (selects, (from, to)) in self.transition_selects.iter().zip(&transitions) {
            let (from_select, to_select) = (selects.from.clone(), selects.to.clone());
            pick_status(&from_select, from, cx);
            pick_status(&to_select, to, cx);
        }
    }

    /// A quiet Select in a table row (its fill and chevron show while the
    /// pointer is on row `row` of `table`), as wide as its cell.
    fn quiet_select(id: String, table: &str, row: &str, cx: &mut Context<Self>) -> Entity<Select> {
        let group: SharedString = format!("{table}-row-{row}").into();
        cx.new(|cx| {
            let mut s = Select::new(id, cx);
            s.set_quiet(Some(group), cx);
            s.set_width(SelectWidth::Full, cx);
            s.set_menu_width(MENU_W, cx);
            s
        })
    }

    /// Status `id`'s Owner and Agent, their picks made through the draft.
    fn status_selects_for(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> StatusSelects {
        let owner = Self::quiet_select(format!("workflow-owner-{id}"), STATUS_TABLE, id, cx);
        owner.update(cx, |s, cx| {
            s.set_groups(vec![SelectGroup::new([Owner::User, Owner::Agent].iter().map(|&o| SelectOption::new(owner_label(o))).collect())], cx)
        });
        let agent = Self::quiet_select(format!("workflow-agent-{id}"), STATUS_TABLE, id, cx);
        let row = id.to_string();
        let on_owner = cx.subscribe_in(&owner, window, move |this, _, event: &SelectEvent, window, cx| {
            let SelectEvent::Picked(ix) = *event else { return };
            if let Some(&owner) = [Owner::User, Owner::Agent].get(ix) {
                this.change(Change::Owner { id: row.clone(), owner }, window, cx);
            }
        });
        let row = id.to_string();
        let on_agent = cx.subscribe_in(&agent, window, move |this, _, event: &SelectEvent, window, cx| {
            let SelectEvent::Picked(ix) = *event else { return };
            let agents = this.state.as_ref().map(EditorState::agents).unwrap_or_default();
            let agent = agents.get(ix).cloned();
            if agent.is_some() || ix == agents.len() {
                this.change(Change::Agent { id: row.clone(), agent }, window, cx);
            }
        });
        StatusSelects { owner, agent, _subscriptions: [on_owner, on_agent] }
    }

    /// Transition `index`'s From and To, their picks made through the draft.
    fn transition_selects_for(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> TransitionSelects {
        let row = index.to_string();
        let from = Self::quiet_select(format!("workflow-transition-from-{index}"), TRANSITION_TABLE, &row, cx);
        let to = Self::quiet_select(format!("workflow-transition-to-{index}"), TRANSITION_TABLE, &row, cx);
        let status_at = |this: &Self, ix: usize| this.state.as_ref().and_then(|s| s.workflow().statuses.get(ix)).map(|s| s.id.clone());
        let on_from = cx.subscribe_in(&from, window, move |this, _, event: &SelectEvent, window, cx| {
            let SelectEvent::Picked(ix) = *event else { return };
            if let Some(status) = status_at(this, ix) {
                this.change(Change::From { index, status }, window, cx);
            }
        });
        let on_to = cx.subscribe_in(&to, window, move |this, _, event: &SelectEvent, window, cx| {
            let SelectEvent::Picked(ix) = *event else { return };
            if let Some(status) = status_at(this, ix) {
                this.change(Change::To { index, status }, window, cx);
            }
        });
        TransitionSelects { from, to, _subscriptions: [on_from, on_to] }
    }

    /// Open (or close) transition `index`'s Details.
    fn toggle_details(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if self.details.as_ref().is_some_and(|d| d.index == index) {
            self.details = None;
            cx.notify();
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let form = state.details_form(index);
        let target = self.typed_field(form.target, window, cx);
        let url = self.typed_field(form.url, window, cx);
        self.details = Some(Details {
            index,
            target: target.0,
            url: url.0,
            _subscriptions: vec![target.1, url.1],
        });
        self.reveal_in_form(DETAILS_CARD);
        cx.notify();
    }

    /// A field holding `value` whose edits go to the draft as typed.
    fn typed_field(&self, value: String, window: &mut Window, cx: &mut Context<Self>) -> (Entity<InputState>, Subscription) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
        let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.typed(cx);
            }
        });
        (input, sub)
    }

    /// Open transition `index`'s Run script editor, its fields filled from
    /// the draft; `blank` (the + menu's Run script) starts a transition
    /// without one on an empty command, focused.
    pub(super) fn open_script(&mut self, index: usize, blank: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let mut form = state.script_form(index);
        if blank && form.run.is_empty() {
            form.run = ScriptForm::blank().run;
        }
        let commands: Vec<_> = form.run.into_iter().map(|c| self.typed_field(c, window, cx)).collect();
        let ready = self.typed_field(form.ready, window, cx);
        let timeout = self.typed_field(form.ready_timeout, window, cx);
        if blank {
            if let Some((input, _)) = commands.last() {
                input.update(cx, |s, cx| s.focus(window, cx));
            }
        }
        self.script = Some(Script { index, commands, ready: ready.0, timeout: timeout.0, _subscriptions: vec![ready.1, timeout.1] });
        self.reveal_in_form(SCRIPT_CARD);
        cx.notify();
    }

    /// Over `card`: at the paint after it opened ([`Self::reveal`]),
    /// scroll the Form until its bottom (and [`REVEAL_MARGIN`]) shows,
    /// never so far that its top leaves the view.
    fn reveal_probe(&self, card: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let scroll = self.scroll.clone();
        canvas(
            move |bounds, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.reveal != Some(card) {
                        return;
                    }
                    this.reveal = None;
                    let viewport = scroll.bounds();
                    let below = (bounds.bottom() - viewport.bottom()).as_f32() + REVEAL_MARGIN;
                    let room = (bounds.top() - viewport.top()).as_f32();
                    let by = below.min(room);
                    if by > 0.0 {
                        let mut offset = scroll.offset();
                        offset.y = px((offset.y.as_f32() - by).max(-scroll.max_offset().y.as_f32()));
                        scroll.set_offset(offset);
                        cx.notify();
                    }
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// In the Form, scroll `card` (just opened under the Transitions
    /// table, maybe below the fold) into view at its next paint.
    fn reveal_in_form(&mut self, card: &'static str) {
        if self.state.as_ref().is_some_and(|s| s.mode == Mode::Form) {
            self.reveal = Some(card);
        }
    }

    /// Edit (or, open, Done) in Run script's chip menu.
    pub(super) fn toggle_script(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.script.as_ref().is_some_and(|s| s.index == index) {
            self.close_script(cx);
        } else {
            self.open_script(index, false, window, cx);
        }
    }

    pub(super) fn close_script(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        self.script = None;
        cx.notify();
    }

    /// Whether transition `index`'s row shows Run script: it has one, or
    /// its editor is open on one not typed yet.
    pub(super) fn shows_script(&self, index: usize) -> bool {
        self.script.as_ref().is_some_and(|s| s.index == index) || self.state.as_ref().is_some_and(|s| s.has_script(index))
    }

    /// Add command: an empty field after the others, focused.
    fn add_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = self.typed_field(String::new(), window, cx);
        field.0.update(cx, |s, cx| s.focus(window, cx));
        if let Some(script) = self.script.as_mut() {
            script.commands.push(field);
        }
        cx.notify();
    }

    fn remove_command(&mut self, slot: usize, cx: &mut Context<Self>) {
        if let Some(script) = self.script.as_mut().filter(|s| slot < s.commands.len()) {
            // Its subscription goes with it.
            drop(script.commands.remove(slot));
        }
        self.typed(cx);
    }

    /// Drop command `from` on command `to`'s row: it takes that row's place.
    fn move_command(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if let Some(script) = self.script.as_mut().filter(|s| from < s.commands.len() && to < s.commands.len() && from != to) {
            let c = script.commands.remove(from);
            script.commands.insert(to, c);
        }
        self.typed(cx);
    }

    /// Drop status `dragged` on status `onto`'s row: it takes that row's
    /// place.
    fn drop_status(&mut self, dragged: &str, onto: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.state.as_ref().and_then(|s| s.workflow().statuses.iter().position(|st| st.id == onto)) else {
            return;
        };
        if dragged != onto {
            self.change(Change::MoveStatus { id: dragged.to_string(), index }, window, cx);
        }
    }
}

// ---------------------------------------------------------------------------
// Test hooks

#[cfg(any(test, feature = "visual-check"))]
impl WorkflowEditor {
    /// Make `change` as its control would.
    pub fn make(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        self.change(change, window, cx);
    }

    /// Open transition `index`'s Details.
    #[cfg(feature = "visual-check")]
    pub fn offscreen_open_details(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_details(index, window, cx);
    }

    /// Open transition `index`'s Run script, as its pill's Edit does.
    #[cfg(feature = "visual-check")]
    pub fn offscreen_open_script(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.open_script(index, false, window, cx);
    }

    /// Ask to delete the workflow, as Delete workflow does.
    #[cfg(feature = "visual-check")]
    pub fn offscreen_ask_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_delete(window, cx);
    }

    /// Scroll the form `y` points down from its top.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn offscreen_scroll_to(&mut self, y: f32) {
        self.scroll.set_offset(gpui::point(px(0.0), px(-y)));
    }

    /// Scroll the form to its foot.
    #[cfg(feature = "visual-check")]
    pub fn offscreen_scroll_to_bottom(&mut self) {
        self.scroll.scroll_to_bottom();
    }

    /// Show Builder or Form, as the segmented control does.
    pub fn show_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        self.set_mode(mode, window, cx);
    }

    /// The Builder's state, to put it in a frame's state.
    #[cfg(feature = "visual-check")]
    pub fn builder_mut(&mut self) -> &mut BuilderState {
        &mut self.builder
    }

    /// New transition's Add transition.
    #[cfg(feature = "visual-check")]
    pub fn add_drawn_transition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_new_transition(window, cx);
    }

    /// Fit, as its button does.
    #[cfg(feature = "visual-check")]
    pub fn fit_canvas(&mut self, cx: &mut Context<Self>) {
        self.fit(cx);
    }

    /// A zoom picker level.
    #[cfg(feature = "visual-check")]
    pub fn zoom_canvas(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.zoom_to(zoom, cx);
    }

    /// Give the Builder's canvas keyboard focus.
    #[cfg(feature = "visual-check")]
    pub fn focus_canvas(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.canvas_focus, cx);
        cx.notify();
    }

    pub fn state(&self) -> Option<&EditorState> {
        self.state.as_ref()
    }

    /// Where the Builder's graph frame last painted, and the zoom.
    #[cfg(feature = "visual-check")]
    pub fn bench_frame(&self) -> (gpui::Point<gpui::Pixels>, f32) {
        let origin = self.frame_anchor.get().map(|b| b.origin).unwrap_or_default();
        (origin, self.builder.viewport.zoom)
    }
}

#[cfg(test)]
impl WorkflowEditor {

    /// Status `id`'s Workspace tags field.
    pub fn tags_field(&self, id: &str) -> Option<Entity<InputState>> {
        self.tags.get(id).map(|(input, _)| input.clone())
    }

    pub fn description_field(&self) -> Entity<InputState> {
        self.description.clone()
    }

    pub fn name_field(&self) -> Entity<InputState> {
        self.name.clone()
    }

    pub fn base_branch_field(&self) -> Entity<InputState> {
        self.base_branch.clone()
    }

    /// The open Run script's ready timeout field.
    pub fn script_timeout_field(&self) -> Option<Entity<InputState>> {
        self.script.as_ref().map(|s| s.timeout.clone())
    }

    /// The open Run script's command fields, in order.
    pub fn script_command_fields(&self) -> Vec<Entity<InputState>> {
        self.script.as_ref().map(|s| s.commands.iter().map(|(input, _)| input.clone()).collect()).unwrap_or_default()
    }

    pub fn drop_on(&mut self, dragged: &str, onto: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_status(dragged, onto, window, cx);
    }

    /// The Builder's graph of the draft, as the canvas draws it.
    #[cfg(test)]
    pub fn builder_graph(&self) -> Option<super::workflow_graph::Graph> {
        self.graph()
    }

    pub fn builder_selection(&self) -> Option<super::workflow_builder_state::Selection> {
        self.builder.selection.clone()
    }

    pub fn builder_focus(&self) -> Option<String> {
        self.builder.focus.clone()
    }

    /// The Builder inspector's scroll offset.
    pub fn inspector_offset(&self) -> gpui::Point<Pixels> {
        self.inspector_scroll.offset()
    }

}

// ---------------------------------------------------------------------------
// Rendering helpers

/// A small helper or footnote line: Small in `form_hint`.
pub(super) fn footnote(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div().type_style(Type::Small).text_color(theme.form_hint).child(text.into())
}

/// An error under the field or row it's about.
pub(super) fn error_line(selector: String, text: &str, theme: &Theme) -> Div {
    div()
        .debug_selector(move || selector.clone())
        .type_style(Type::XSmall)
        .text_color(theme.error)
        .child(text.to_string())
}

/// A header's button: the Button at Small, with an optional left icon.
pub(super) fn header_button(id: impl Into<SharedString>, icon: Option<Icon>, label: &'static str, theme: &Theme) -> Stateful<Div> {
    style::content_button(id, ButtonContent::label(label).left(icon), ButtonKind::Secondary, ButtonSize::Small, false, theme)
}

/// A toolbar button (Back, ⋮): 32pt, 8pt corners, the icon brightening
/// on hover.
pub(super) fn toolbar_button(id: &'static str, icon: Icon, theme: &Theme) -> Stateful<Div> {
    let radius = px(8.0);
    let loud = theme.text_loud;
    let d = div()
        .id(id)
        .debug_selector(move || id.into())
        .group(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(TOOLBAR_BUTTON))
        .rounded(radius)
        .cursor_pointer();
    fill_layer(d, id, radius, [theme.background.opacity(0.0), theme.background_hover, theme.background_active])
        .child(heroicon(icon).text_color(theme.icon).group_hover(id, move |s| s.text_color(loud)))
}

/// A popup menu's panel: it scrolls when [`placed`] caps it.
pub(super) fn popup(id: &'static str, width: f32, theme: &Theme) -> Stateful<Div> {
    style::popover(
        div()
            .id(id)
            .debug_selector(move || id.into())
            .flex()
            .flex_col()
            .p_1()
            .w(px(width))
            .overflow_y_scroll()
            .occlude(),
        theme,
    )
}

/// A menu's item.
pub(super) fn menu_item(id: impl Into<SharedString>, label: impl Into<SharedString>, selected: bool, theme: &Theme) -> Stateful<Div> {
    style::menu_row(id, selected, theme).child(label.into())
}

/// A menu's rule between groups.
pub(super) fn menu_rule(theme: &Theme) -> Div {
    div().flex_none().my_1().mx(px(-4.0)).h(px(1.0)).bg(theme.divider)
}

/// `button` with a menu's `items` floating under it while `open` (or over
/// it, capped and scrolling, where the window's short of room: [`placed`]):
/// the menu hangs left from the button's right edge when `right` (a button
/// at the window's right). `toggle` runs on the button's click, `close` on a press
/// outside the menu, its button included (so a second click closes it); that
/// press goes no further ([`Placed::on_dismiss`](crate::elements::placed::Placed::on_dismiss)).
#[allow(clippy::too_many_arguments)]
pub(super) fn dropdown<V: 'static>(
    open: bool,
    anchor: &style::Anchor,
    id: &'static str,
    button: Stateful<Div>,
    items: impl FnOnce(&mut Context<V>) -> Vec<AnyElement>,
    width: f32,
    right: bool,
    toggle: impl Fn(&mut V, &mut Context<V>) + 'static,
    close: impl Fn(&mut V, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> Div {
    dropdown_in(popup, open, anchor, id, button, items, width, right, toggle, close, cx)
}

/// [`dropdown`] whose items float in the Menu ([`style::menu_panel`],
/// Figma 2879:26546): an action menu's (the Issues header's ⋮, the task
/// pane's More), its rows [`style::menu_item`]s.
#[allow(clippy::too_many_arguments)]
pub(super) fn menu_dropdown<V: 'static>(
    open: bool,
    anchor: &style::Anchor,
    id: &'static str,
    button: Stateful<Div>,
    items: impl FnOnce(&mut Context<V>) -> Vec<AnyElement>,
    width: f32,
    right: bool,
    toggle: impl Fn(&mut V, &mut Context<V>) + 'static,
    close: impl Fn(&mut V, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> Div {
    dropdown_in(style::menu_panel, open, anchor, id, button, items, width, right, toggle, close, cx)
}

/// [`dropdown`] with its items in `panel`'s.
#[allow(clippy::too_many_arguments)]
fn dropdown_in<V: 'static>(
    panel: fn(&'static str, f32, &Theme) -> Stateful<Div>,
    open: bool,
    anchor: &style::Anchor,
    id: &'static str,
    button: Stateful<Div>,
    items: impl FnOnce(&mut Context<V>) -> Vec<AnyElement>,
    width: f32,
    right: bool,
    toggle: impl Fn(&mut V, &mut Context<V>) + 'static,
    close: impl Fn(&mut V, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> Div {
    let button = button
        .when(open, |d| d.child(style::anchor_probe(anchor)))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            toggle(this, cx)
        }));
    let theme = Theme::of(cx);
    let panel = open.then(|| {
        let items = items(cx);
        let menu = panel(id, width, &theme).children(items);
        let menu = placed(anchor, menu)
            .gap(MENU_GAP)
            .on_dismiss(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                close(this, cx);
                cx.notify();
            }));
        deferred(if right { menu.align_right() } else { menu }).with_priority(1)
    });
    div().relative().flex().flex_none().child(button).children(panel)
}

/// A single-line field: `input` in the Textbox, `placeholder` (Base,
/// `form_hint`) while it's empty, the edge in `error` when `invalid`.
pub(super) fn text_field(
    input: &Entity<InputState>,
    selector: impl Into<SharedString>,
    placeholder: Option<SharedString>,
    invalid: bool,
    window: &Window,
    cx: &App,
) -> Div {
    field(input, selector, placeholder, invalid, None, &Theme::of(cx), window, cx)
}

/// [`text_field`] in a dialog: drawn from the opaque theme, as the dialog
/// is ([`Theme::opaque`]), so its well isn't a tint of the glass.
pub(super) fn dialog_text_field(
    input: &Entity<InputState>,
    selector: impl Into<SharedString>,
    placeholder: Option<SharedString>,
    invalid: bool,
    window: &Window,
    cx: &App,
) -> Div {
    dialog_text_field_with(input, selector, placeholder, invalid, None, window, cx)
}

/// [`dialog_text_field`] with a Small button inside its right edge.
pub(super) fn dialog_text_field_with(
    input: &Entity<InputState>,
    selector: impl Into<SharedString>,
    placeholder: Option<SharedString>,
    invalid: bool,
    button: Option<AnyElement>,
    window: &Window,
    cx: &App,
) -> Div {
    field(input, selector, placeholder, invalid, button, &Theme::of(cx).opaque(), window, cx)
}

#[allow(clippy::too_many_arguments)]
fn field(
    input: &Entity<InputState>,
    selector: impl Into<SharedString>,
    placeholder: Option<SharedString>,
    invalid: bool,
    button: Option<AnyElement>,
    theme: &Theme,
    window: &Window,
    cx: &App,
) -> Div {
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    let empty = input.read(cx).value().is_empty();
    let content = div()
        .relative()
        .flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .items_center()
        .child(
            Input::new(input)
                .appearance(false)
                .h_full()
                .px_0()
                .type_style(Type::Base)
                .text_color(theme.form_text),
        )
        .when_some(placeholder.filter(|_| empty), |d, text| {
            d.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .type_style(Type::Base)
                    .text_color(theme.form_hint)
                    .child(text),
            )
        })
        // Past the text's inset, to 1pt from the edge.
        .children(button.map(|button| div().flex_none().ml(px(8.0)).mr(px(-7.0)).child(button)));
    let selector: SharedString = selector.into();
    let field = if invalid {
        controls::invalid_textbox(content, focused, theme)
    } else {
        controls::textbox(content, focused, theme)
    };
    field.debug_selector(move || selector.to_string()).w_full().min_w_0()
}

/// The titlebar's Discard changes: a quiet link with the discard glyph,
/// brightening on hover.
pub(super) fn discard_link(id: &'static str, theme: &Theme) -> Stateful<Div> {
    let hover = theme.text_loud;
    div()
        .id(id)
        .debug_selector(move || id.into())
        .group(id)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(4.0))
        .px(px(4.0))
        .h(px(18.0))
        .cursor_pointer()
        .type_style(Type::Small)
        .text_color(theme.form_hint)
        .hover(move |s| s.text_color(hover))
        .child(glyph(glyphs::DISCARD).text_color(theme.form_hint).group_hover(id, move |s| s.text_color(hover)))
        .child("Discard changes")
}

impl WorkflowEditor {
    /// `button` with `menu`'s items floating under it while it's open.
    pub(super) fn dropdown(
        &self,
        menu: Menu,
        id: &'static str,
        button: Stateful<Div>,
        items: impl FnOnce(&mut Context<Self>) -> Vec<AnyElement>,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.menu.as_ref() == Some(&menu);
        // Menus whose buttons sit at the window's right hang left.
        let right = matches!(menu, Menu::More | Menu::AddStatus | Menu::Zoom);
        dropdown(
            open,
            &self.menu_anchor,
            id,
            button,
            items,
            width,
            right,
            move |this: &mut Self, cx| this.toggle_menu(menu.clone(), cx),
            |this: &mut Self, _| this.menu = None,
            cx,
        )
    }

    /// A text field with the Settings field treatment, filling its row (the
    /// Builder's inspector).
    pub(super) fn text_field(
        &self,
        input: &Entity<InputState>,
        selector: impl Into<SharedString>,
        placeholder: Option<SharedString>,
        invalid: bool,
        window: &Window,
        cx: &App,
    ) -> Div {
        let placeholder = placeholder.unwrap_or_default();
        self.settings_field(input, selector, Some(placeholder.as_ref()), invalid, false, window, cx)
    }

    /// A Settings text field over `input`: the field treatment (the
    /// `toolbar` tint, a 1px `input_border` edge, the focus ring), its
    /// `placeholder` while empty, the `error` edge when `invalid`, and the
    /// terminal face when its value is code (`mono`: branches, commands).
    /// It fills its parent; a row sets its width.
    #[allow(clippy::too_many_arguments)]
    fn settings_field(
        &self,
        input: &Entity<InputState>,
        selector: impl Into<SharedString>,
        placeholder: Option<&str>,
        invalid: bool,
        mono: bool,
        window: &Window,
        cx: &App,
    ) -> Div {
        let theme = Theme::of(cx);
        let focused = input.read(cx).focus_handle(cx).is_focused(window);
        let content = placeholder_input(input, placeholder.unwrap_or_default(), mono, &theme, cx);
        let selector: SharedString = selector.into();
        let field = if invalid {
            controls::invalid_field(content, focused, &theme)
        } else {
            controls::field(content, focused, &theme)
        };
        field.debug_selector(move || selector.to_string()).w_full().min_w_0()
    }
}

impl Render for WorkflowEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        self.sync_selects(window, cx);
        let body = match self.state.as_ref() {
            None => self.render_loading(&theme).into_any_element(),
            Some(state) if state.mode == Mode::Builder => self.render_builder(&theme, window, cx).into_any_element(),
            Some(_) => self.render_form(&theme, window, cx).into_any_element(),
        };
        let prompt = self.state.as_ref().and_then(EditorState::prompt).map(|_| self.render_prompt(&theme, cx).into_any_element());
        let confirm = self.confirm_delete.then(|| self.render_confirm(&theme, cx).into_any_element());
        div()
            .id("workflow-editor")
            .debug_selector(|| "workflow-editor".into())
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .type_style(Type::Base)
            .text_color(theme.foreground)
            // Esc anywhere in the editor, a field's included, goes Back.
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.confirm_delete {
                    this.cancel_delete(window, cx);
                } else {
                    this.back(cx);
                }
                cx.stop_propagation();
            }))
            .child(self.render_titlebar(&theme, window, cx))
            .child(card::under_title_bar().child(body))
            // Under the dialogs, which cover the whole window.
            .child(card::corners(&theme))
            .children(prompt)
            .children(confirm)
    }
}

impl WorkflowEditor {
    /// The titlebar row: the traffic lights' room, Back, the name and its
    /// badge; Builder | Form; Discard, Save and ⋮.
    fn render_titlebar(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let lead = sidebar::beside_traffic_lights(window);
        let state = self.state.as_ref();
        let name = state.map(|s| s.name().to_string()).unwrap_or_default();
        let dirty = state.is_some_and(EditorState::is_dirty);
        let busy = state.is_some_and(EditorState::busy);
        let badge = state.filter(|s| s.is_default()).map(|_| {
            div()
                .debug_selector(|| "workflow-editor-default-badge".into())
                .flex_none()
                .px(px(4.0))
                .rounded(px(2.0))
                .bg(theme.workflow_badge)
                .type_style(Type::XSmall)
                .text_color(theme.workflow_badge_text)
                .child("Default")
        });
        let back = toolbar_button("workflow-editor-back", icons::ARROW_LEFT, theme)
            .tooltip(style::tooltip("Back to Workflows"))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.leave(Leave::Back, Some(window), cx)));
        let mode = state.map_or(Mode::Form, |s| s.mode);
        let segment = |label: &'static str, value: Mode, cx: &mut Context<Self>| {
            controls::segment(format!("workflow-editor-mode-{}", label.to_lowercase()), label, mode == value, true, theme)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.set_mode(value, window, cx)))
        };
        let discard = dirty.then(|| {
            discard_link("workflow-editor-discard", theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.discard(window, cx)))
        });
        let save = if dirty && !busy {
            style::button("workflow-editor-save", "Save changes", ButtonKind::Primary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.save(window, cx)))
        } else {
            style::disabled_button(
                "workflow-editor-save",
                if busy { "Saving…" } else { "Save changes" },
                ButtonKind::Primary,
                ButtonSize::Small,
                theme,
            )
        };
        let more = self.dropdown(
            Menu::More,
            "workflow-editor-menu",
            toolbar_button("workflow-editor-more", icons::ELLIPSIS_VERTICAL, theme),
            |cx| self.more_items(cx),
            MENU_W,
            cx,
        );
        div()
            .debug_selector(|| "workflow-editor-titlebar".into())
            .relative()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(8.0))
            .pl(px(lead))
            .pr(px(12.0 + sidebar::WINDOW_CONTROLS_W))
            .h(px(sidebar::TITLEBAR_H))
            .pt(px(sidebar::TITLEBAR_TOP))
            // The row's empty space moves the window (it owns its titlebar
            // drag): the traffic lights' room, out of the row's flow, and
            // the rest of each side past its buttons.
            .child(
                window_drag::region("workflow-editor-drag-lead")
                    .debug_selector(|| "workflow-editor-drag-lead".into())
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(lead))
                    .h_full(),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.0))
                    .child(back)
                    .child(
                        div()
                            .debug_selector(|| "workflow-editor-title".into())
                            .flex_none()
                            .type_style(Type::BaseSemibold)
                            .text_color(theme.text_loud)
                            .child(name),
                    )
                    .children(badge)
                    .child(
                        window_drag::region("workflow-editor-drag-left")
                            .debug_selector(|| "workflow-editor-drag-left".into())
                            .flex_1()
                            .h(px(sidebar::TITLEBAR_ROW_H)),
                    ),
            )
            .child(
                controls::segmented_track(theme)
                    .child(segment("Builder", Mode::Builder, cx))
                    .child(segment("Form", Mode::Form, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        window_drag::region("workflow-editor-drag-right")
                            .debug_selector(|| "workflow-editor-drag-right".into())
                            .flex_1()
                            .h(px(sidebar::TITLEBAR_ROW_H)),
                    )
                    .children(discard)
                    .child(save)
                    // The frame's Ellipsis Button: 30pt across, the 32pt
                    // button flush left in it.
                    .child(div().flex_none().w(px(30.0)).child(more)),
            )
    }

    /// The ⋮ menu: Edit YAML, Duplicate, Set as default, then Delete
    /// workflow under a rule (disabled, with the reason, for the default
    /// and the only workflow; confirmed in a dialog otherwise).
    fn more_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = Theme::of(cx);
        let Some(state) = self.state.as_ref() else {
            return Vec::new();
        };
        let inert = |row: Stateful<Div>, why: Option<String>| match why {
            Some(why) => row
                .opacity(0.4)
                .cursor_default()
                .tooltip(style::tooltip(why))
                .on_click(|_, _, cx: &mut App| cx.stop_propagation()),
            None => row,
        };
        let edit_yaml = menu_item("workflow-editor-edit-yaml", "Edit YAML", false, &theme).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.leave(Leave::EditYaml, Some(window), cx)
            },
        ));
        let duplicate = menu_item("workflow-editor-duplicate", "Duplicate", false, &theme).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.leave(Leave::Duplicate, Some(window), cx)
            },
        ));
        let default = if state.is_default() {
            inert(
                menu_item("workflow-editor-set-default", "Set as default", false, &theme),
                Some("Already the default".into()),
            )
        } else {
            menu_item("workflow-editor-set-default", "Set as default", false, &theme).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.change(Change::SetDefault, window, cx)
                },
            ))
        };
        let blocked = state.delete_blocked();
        let delete = menu_item("workflow-editor-delete", DELETE_WORKFLOW, false, &theme).text_color(theme.error);
        let delete = if blocked.is_some() {
            inert(delete, blocked)
        } else {
            delete.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.ask_delete(window, cx)
            }))
        };
        vec![
            edit_yaml.into_any_element(),
            duplicate.into_any_element(),
            default.into_any_element(),
            menu_rule(&theme).into_any_element(),
            delete.into_any_element(),
        ]
    }

    /// Before the workflow has loaded: the skeleton (after its delay), or
    /// why it couldn't be read.
    fn render_loading(&self, theme: &Theme) -> impl IntoElement {
        let content = match &self.load_error {
            Some(e) => callout("workflow-editor-load-error", CalloutTone::Error, e.clone(), theme).into_any_element(),
            None => card("workflow-editor-loading", theme).child(self.loading.clone()).into_any_element(),
        };
        form_column(div().id("workflow-form-loading"), None, vec![content])
    }

    /// The Form, scrolling under the titlebar: a centered 960 column of
    /// sections 40 apart (Details, Statuses, Transitions, Git, Review,
    /// Automation, Danger zone), any callout over them.
    fn render_form(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("the form draws a loaded workflow");
        let error = state
            .error_at(&Field::Save)
            .map(|e| callout("workflow-editor-error", CalloutTone::Error, e.to_string(), theme).into_any_element());
        let notice = state
            .notice()
            .map(|n| callout("workflow-editor-notice", CalloutTone::Warning, n.to_string(), theme).into_any_element());
        let sections: Vec<AnyElement> = error
            .into_iter()
            .chain(notice)
            .chain([
                self.render_details(theme, window, cx).into_any_element(),
                self.render_statuses(theme, window, cx).into_any_element(),
                self.render_transitions(theme, window, cx).into_any_element(),
                self.render_git(theme, window, cx).into_any_element(),
                self.render_review(theme, window, cx).into_any_element(),
                self.render_automation(theme, window, cx).into_any_element(),
                self.render_danger(theme, cx).into_any_element(),
            ])
            .collect();
        form_column(div().id("workflow-form").debug_selector(|| "workflow-form".into()), Some(&self.scroll), sections)
    }

    /// Details: Name, Description, Initial status and Produces.
    fn render_details(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("loaded");
        let name_error = state.error_at(&Field::Name);
        let name = self
            .settings_field(&self.name, "workflow-name-field", None, name_error.is_some(), false, window, cx)
            .w(px(control_w::TEXT));
        let description = self
            .settings_field(&self.description, "workflow-description-field", Some(DESCRIPTION_PLACEHOLDER), false, false, window, cx)
            .w(px(control_w::TEXT));
        section("settings-workflow-details", theme).title("Details").child(
            card("settings-workflow-details-card", theme)
                .child(row_inline("workflow-name", "Name", theme).control(name).error(name_error))
                .child(
                    row_inline("workflow-description", "Description", theme)
                        .control(description)
                        .error(state.error_at(&Field::Description)),
                )
                .child(
                    row_inline("workflow-initial-status", "Initial status", theme)
                        .control(self.initial_select.clone())
                        .error(state.error_at(&Field::InitialStatus)),
                )
                .child(self.render_produces(theme, cx))
                .children(self.render_track(theme, window, cx)),
        )
    }

    /// Produces: what the workflow's issues hand off, with a note while the
    /// file leaves it to the transitions. Picking the picked one counts then:
    /// it writes the key.
    fn render_produces(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("loaded");
        let this = cx.entity().downgrade();
        let options = option_list(
            "workflow-produces-options",
            PRODUCES.iter().map(|&p| OptionItem::new(produces_label(p)).description(produces_help(p))).collect(),
            PRODUCES.iter().position(|&p| p == state.produces()).unwrap_or(0),
            theme,
        )
        .focus(&self.produces_focus)
        .on_select(move |ix, window, cx| {
            let _ = this.update(cx, |this, cx| this.change(Change::Produces(PRODUCES[ix]), window, cx));
        });
        row_stacked("workflow-produces", "Produces", theme)
            .when_some(state.produces_note(), |row, note| row.description(note))
            .control(options)
            .error(state.error_at(&Field::Produces))
    }

    /// Track in Linear (a project with a tracker only): the switch's row,
    /// then, while open issues on the workflow live in the other place (or a
    /// move ran), the note with Move these N issues.
    fn render_track(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.state.as_ref()?;
        let tracker = state.tracker()?;
        let tracked = state.tracked();
        let id = "workflow-tracked";
        let label = track_label(tracker);
        let switch = controls::settings_switch(id, tracked, self.track_focus.is_focused(window), Some(id.into()), theme);
        let content = row_inline(format!("{id}-row"), label.clone(), theme)
            .description(track_help(tracker, tracked))
            .control(switch);
        let this = cx.entity().downgrade();
        let row = controls::toggle_row(id, &self.track_focus, false, content, move |window, cx| {
            let _ = this.update(cx, |this, cx| this.change(Change::Tracked(!tracked), window, cx));
        })
        .role(Role::Switch)
        .aria_label(SharedString::from(label))
        .aria_selected(tracked);

        let error = state.error_at(&Field::Tracked).map(str::to_string);
        let text = error.clone().or_else(|| state.track_note()).or_else(|| state.move_note().map(str::to_string));
        let button = state.move_label().map(|label| {
            let id = "workflow-move-issues";
            let kind = ButtonKind::Secondary;
            let button = if state.moving() {
                style::disabled_button(id, label, kind, ButtonSize::Small, theme)
            } else {
                style::button(id, label, kind, ButtonSize::Small, false, theme)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.move_issues(cx)))
            };
            button.flex_none()
        });
        let note = (text.is_some() || button.is_some()).then(|| {
            div()
                .debug_selector(|| "workflow-tracked-note".into())
                .flex()
                .flex_row()
                .items_center()
                .gap(px(ROW_CONTROL_GAP))
                .w_full()
                .px(px(ROW_PAD_X))
                .pb(px(ROW_PAD_Y))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .max_w(px(ROW_TEXT_MAX_W))
                        .type_style(Type::Small)
                        .text_color(if error.is_some() { theme.error } else { theme.muted })
                        .children(text),
                )
                .children(button.map(|b| b.ml_auto()))
        });
        Some(div().flex().flex_col().w_full().child(row).children(note).into_any_element())
    }

    /// The Statuses section: its head (the count, Manage statuses, Add
    /// status), the table, the footnote.
    fn render_statuses(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("loaded");
        let statuses = state.workflow().statuses.clone();
        let manage = header_button("workflow-manage-statuses", None, "Manage statuses", theme).on_click(
            cx.listener(|this, _: &ClickEvent, window, cx| this.leave(Leave::ManageStatuses, Some(window), cx)),
        );
        let addable = state.addable_statuses();
        let add = self.dropdown(
            Menu::AddStatus,
            "workflow-add-status-menu",
            header_button("workflow-add-status", Some(icons::PLUS), "Add status", theme),
            |cx| {
                let theme = Theme::of(cx);
                if addable.is_empty() {
                    // Nothing left to add: say so.
                    return vec![div()
                        .debug_selector(|| "workflow-add-status-none".into())
                        .px_2()
                        .py(px(6.0))
                        .type_style(Type::Small)
                        .text_color(theme.muted)
                        .child(ALL_STATUSES_ADDED)
                        .into_any_element()];
                }
                addable
                    .iter()
                    .map(|s| {
                        let id = s.id.clone();
                        style::menu_row(format!("workflow-add-status-{id}"), false, &theme)
                            .child(style::status_icon(s.category, &theme))
                            .child(s.name.clone())
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.change(Change::AddStatus(id.clone()), window, cx)
                            }))
                            .into_any_element()
                    })
                    .collect()
            },
            MENU_W + 40.0,
            cx,
        );
        let only = statuses.len() <= 1;
        let rows: Vec<Row> = statuses
            .iter()
            .map(|s| {
                let id = s.id.clone();
                let group: SharedString = format!("{STATUS_TABLE}-row-{id}").into();
                let selects = self.status_selects.get(&id);
                let control = |select: Option<&Entity<Select>>, text: String| match select {
                    Some(select) => Cell::Element { element: flush(select.clone(), SELECT_PAD).into_any_element(), text: text.into() },
                    None => Cell::text(text),
                };
                let tags = match self.tags.get(&id) {
                    Some((input, _)) => Cell::Element {
                        element: flush(
                            quiet_field(input, format!("workflow-tags-{id}"), TAGS_PLACEHOLDER, &group, theme, window, cx),
                            FIELD_PAD,
                        )
                        .into_any_element(),
                        text: s.tags.join(", ").into(),
                    },
                    None => Cell::Empty,
                };
                let cells = vec![
                    Cell::Element {
                        element: status_cell(s, state.error_at(&Field::Status(id.clone())), theme).into_any_element(),
                        text: s.name.clone().into(),
                    },
                    control(selects.map(|s| &s.owner), owner_label(s.owner).to_string()),
                    control(selects.map(|s| &s.agent), s.agent.clone().unwrap_or_else(|| table::NONE.into())),
                    tags,
                ];
                let tooltip = if only { ONLY_STATUS } else { REMOVE_STATUS };
                Row::new(id.clone(), cells)
                    .inert()
                    .deletes(!only)
                    .actions(vec![RowAction::new("delete", icons::TRASH_BUTTON, tooltip, row_label("Remove", &s.name))])
            })
            .collect();
        let columns = vec![
            Column::name("status", "Status"),
            Column::fixed("owner", "Owner", OWNER_W),
            Column::fixed("agent", "Agent", AGENT_W),
            Column::fixed("tags", "Workspace tags", TAGS_W),
        ];
        let table = Table::new(&self.statuses_table, columns).rows(rows).reorder(true).two_line();
        let content = state
            .error_at(&Field::Statuses)
            .map(|e| error_line_row("workflow-statuses-error", e, theme).into_any_element())
            .into_iter()
            .chain([div().debug_selector(|| "workflow-statuses-table".into()).w_full().child(table).into_any_element()])
            .collect();
        counted_section(
            "workflow-statuses",
            "Statuses",
            statuses.len(),
            None,
            vec![manage.into_any_element(), add.into_any_element()],
            content,
            Some(STATUSES_FOOTNOTE),
            theme,
        )
    }

    /// The Transitions section: its head, the table, and under it any
    /// row's error, Details and Run script.
    fn render_transitions(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("loaded");
        let count = state.transitions().len();
        let add = header_button("workflow-add-transition", Some(icons::PLUS), "Add transition", theme).on_click(
            cx.listener(|this, _: &ClickEvent, window, cx| this.change(Change::AddTransition, window, cx)),
        );
        let columns = vec![
            Column::fixed("from", "From", FROM_W),
            Column::fixed("to", "To", TO_W),
            Column::name("actions", "Actions"),
        ];
        let rows: Vec<Row> = (0..count).map(|i| self.transition_row(i, theme, cx)).collect();
        let table = Table::new(&self.transitions_table, columns);
        let table = if count == 0 {
            table.body(Body::Empty(Empty {
                icon: icons::ARROWS_RIGHT_LEFT,
                title: "No transitions".into(),
                hint: "Moves between statuses run no actions until you add one.".into(),
                action: Some((icons::PLUS, "Add transition".into())),
            }))
        } else {
            table.rows(rows)
        };
        let name = |id: &str| state.status(id).map(|s| s.name.clone()).unwrap_or_else(|| id.to_string());
        let errors: Vec<AnyElement> = state
            .transitions()
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                state.error_at(&Field::Transition(i)).map(|e| {
                    let text = format!("{} → {}: {e}", name(&t.from), name(&t.to));
                    error_line_row(&format!("workflow-transition-error-{i}"), &text, theme).into_any_element()
                })
            })
            .collect();
        let details = self.details.as_ref().map(|d| self.render_details_panel(d, theme, window, cx));
        let script = self.script.as_ref().map(|s| self.render_script(s, false, theme, window, cx));
        let content = state
            .error_at(&Field::Transitions)
            .map(|e| error_line_row("workflow-transitions-error", e, theme).into_any_element())
            .into_iter()
            .chain([div().debug_selector(|| "workflow-transitions".into()).w_full().child(table).into_any_element()])
            .chain(errors)
            .chain(details)
            .chain(script)
            .collect();
        counted_section(
            "workflow-transitions-section",
            "Transitions",
            count,
            Some(TRANSITIONS_HELP),
            vec![add.into_any_element()],
            content,
            None,
            theme,
        )
    }

    /// Transition `index`'s row: From → To, its actions as pills (each a
    /// menu) and the + to add one; Details and Delete on hover.
    fn transition_row(&self, index: usize, theme: &Theme, cx: &mut Context<Self>) -> Row {
        let state = self.state.as_ref().expect("loaded");
        let t = state.transitions()[index].clone();
        let name = |id: &str| state.status(id).map(|s| s.name.clone()).unwrap_or_else(|| id.to_string());
        let selects = self.transition_selects.get(index);
        let endpoint = |select: Option<&Entity<Select>>, text: String| match select {
            Some(select) => flush(select.clone(), SELECT_PAD).into_any_element(),
            None => div().child(text).into_any_element(),
        };
        let from = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(ARROW_GAP))
            .child(div().flex_none().w(px(FROM_SELECT_W)).child(endpoint(selects.map(|s| &s.from), name(&t.from))))
            .child(heroicon(icons::ARROW_RIGHT_BUTTON).size(px(16.0)).text_color(theme.icon));
        let to = div().w(px(TO_W)).child(endpoint(selects.map(|s| &s.to), name(&t.to)));
        let pills: Vec<AnyElement> = t
            .actions
            .iter()
            .enumerate()
            .map(|(slot, &action)| self.action_chip(index, slot, action, &t.actions, theme, cx).into_any_element())
            .collect();
        let script = self.shows_script(index).then(|| self.script_chip(index, theme, cx));
        let missing: Vec<TransitionAction> = ACTIONS.into_iter().filter(|a| !t.actions.contains(a)).collect();
        // Run script, while the transition has none, after the git actions.
        let add_script = !self.shows_script(index);
        let add_action = (!missing.is_empty() || add_script).then(|| {
            self.dropdown(
                Menu::AddAction(index),
                "workflow-add-action-menu",
                style::icon_button(format!("workflow-add-action-{index}"), icons::PLUS_BUTTON, IconButtonSize::Small, false, theme)
                    .tooltip(style::tooltip("Add an action")),
                move |cx| {
                    let theme = Theme::of(cx);
                    let mut items: Vec<AnyElement> = missing
                        .iter()
                        .map(|&action| {
                            menu_item(format!("workflow-add-action-{index}-{action}"), action_label(action), false, &theme)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.change(Change::AddAction { index, action }, window, cx)
                                }))
                                .into_any_element()
                        })
                        .collect();
                    if add_script {
                        items.push(
                            menu_item(format!("workflow-add-action-{index}-run-script"), RUN_SCRIPT, false, &theme)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_script(index, true, window, cx)))
                                .into_any_element(),
                        );
                    }
                    items
                },
                MENU_W,
                cx,
            )
        });
        let summary: Vec<&str> = t.actions.iter().map(|&a| action_label(a)).collect();
        let actions = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(table::PILLS_GAP))
            .min_w_0()
            .children(pills)
            .children(script)
            .children(add_action);
        let label = format!("{} to {}", name(&t.from), name(&t.to));
        let details_open = self.details.as_ref().is_some_and(|d| d.index == index);
        Row::new(index.to_string(), vec![
            Cell::Element { element: from.into_any_element(), text: name(&t.from).into() },
            Cell::Element { element: to.into_any_element(), text: name(&t.to).into() },
            Cell::Element { element: actions.into_any_element(), text: summary.join(", ").into() },
        ])
        .inert()
        .deletes(true)
        .actions(vec![
            RowAction::new("details", icons::COG_6_TOOTH, "Details", row_label("Details for", &label)).open(details_open),
            RowAction::new("delete", icons::TRASH_BUTTON, "Delete transition", row_label("Delete", &label)),
        ])
    }

    /// Run script's pill, after the actions: its menu edits or removes it.
    fn script_chip(&self, index: usize, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let open = self.script.as_ref().is_some_and(|s| s.index == index);
        self.dropdown(
            Menu::Script(index),
            "workflow-script-menu",
            action_pill(format!("workflow-script-{index}"), RUN_SCRIPT, open, theme),
            move |cx| {
                let theme = Theme::of(cx);
                vec![
                    menu_item(format!("workflow-script-{index}-edit"), if open { "Done" } else { "Edit" }, false, &theme)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.toggle_script(index, window, cx)))
                        .into_any_element(),
                    menu_rule(&theme).into_any_element(),
                    menu_item(format!("workflow-script-{index}-remove"), "Remove", false, &theme)
                        .text_color(theme.error)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.change(Change::RemoveScript(index), window, cx)))
                        .into_any_element(),
                ]
            },
            MENU_W,
            cx,
        )
    }

    /// An action's pill: its menu swaps it for another action, moves it, or
    /// removes it.
    fn action_chip(
        &self,
        index: usize,
        slot: usize,
        action: TransitionAction,
        actions: &[TransitionAction],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let others: Vec<TransitionAction> = ACTIONS.into_iter().filter(|a| *a == action || !actions.contains(a)).collect();
        let last = actions.len() - 1;
        let open = self.menu.as_ref() == Some(&Menu::Action(index, slot));
        self.dropdown(
            Menu::Action(index, slot),
            "workflow-action-menu",
            action_pill(format!("workflow-action-{index}-{slot}"), action_label(action), open, theme),
            move |cx| {
                let theme = Theme::of(cx);
                let mut items: Vec<AnyElement> = others
                    .iter()
                    .map(|&a| {
                        menu_item(format!("workflow-action-{index}-{slot}-{a}"), action_label(a), a == action, &theme)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.change(Change::SetAction { index, slot, action: a }, window, cx)
                            }))
                            .into_any_element()
                    })
                    .collect();
                items.push(menu_rule(&theme).into_any_element());
                if slot > 0 {
                    items.push(
                        menu_item(format!("workflow-action-{index}-{slot}-earlier"), "Run earlier", false, &theme)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.change(Change::MoveAction { index, slot, to: slot - 1 }, window, cx)
                            }))
                            .into_any_element(),
                    );
                }
                if slot < last {
                    items.push(
                        menu_item(format!("workflow-action-{index}-{slot}-later"), "Run later", false, &theme)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.change(Change::MoveAction { index, slot, to: slot + 1 }, window, cx)
                            }))
                            .into_any_element(),
                    );
                }
                items.push(
                    menu_item(format!("workflow-action-{index}-{slot}-remove"), "Remove", false, &theme)
                        .text_color(theme.error)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.change(Change::RemoveAction { index, slot }, window, cx)
                        }))
                        .into_any_element(),
                );
                items
            },
            MENU_W,
            cx,
        )
    }

    /// The transition a panel under the table is about: "In progress →
    /// Review".
    fn transition_label(&self, index: usize) -> String {
        let Some(state) = self.state.as_ref() else {
            return String::new();
        };
        let name = |id: &str| state.status(id).map(|s| s.name.clone()).unwrap_or_else(|| id.to_string());
        state.transitions().get(index).map(|t| format!("{} → {}", name(&t.from), name(&t.to))).unwrap_or_default()
    }

    /// A transition's Details, under the table: its target branch and URL.
    fn render_details_panel(&self, d: &Details, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let target = self
            .settings_field(&d.target, "workflow-details-target", Some(DETAILS_TARGET.1), false, true, window, cx)
            .w(px(control_w::TEXT));
        let url = self
            .settings_field(&d.url, "workflow-details-url", Some(DETAILS_URL.1), false, true, window, cx)
            .w(px(control_w::TEXT));
        let index = d.index;
        let done = style::button("workflow-details-done", "Done", ButtonKind::Secondary, ButtonSize::Small, false, theme)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.toggle_details(index, window, cx)));
        let card = card(DETAILS_CARD, theme)
            .child(panel_head("Details", self.transition_label(d.index), None, done, theme))
            .child(row_inline("workflow-details-target-row", DETAILS_TARGET.0, theme).control(target))
            .child(row_inline("workflow-details-url-row", DETAILS_URL.0, theme).control(url));
        div().relative().w_full().child(card).child(self.reveal_probe(DETAILS_CARD, cx)).into_any_element()
    }

    /// The open Run script's editor: under the Transitions table (a card of
    /// rows), or in the Builder's inspector (`narrow`, stacked). Its
    /// commands (a drag handle, the command, remove) and Add command, then
    /// Ready check and Ready timeout, and Done.
    pub(super) fn render_script(&self, script: &Script, narrow: bool, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let rows: Vec<AnyElement> = script
            .commands
            .iter()
            .enumerate()
            .map(|(slot, (input, _))| {
                let id = |part: &str| -> SharedString { format!("workflow-script-command-{slot}-{part}").into() };
                let label: SharedString = match input.read(cx).value().trim() {
                    "" => RUN_PLACEHOLDER.into(),
                    text => text.to_string().into(),
                };
                let handle_id = id("handle");
                let handle = div()
                    .id(handle_id.clone())
                    .debug_selector(move || handle_id.to_string())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(ROW_BUTTON))
                    .cursor_grab()
                    .child(heroicon(icons::BARS_2).size(px(16.0)).text_color(theme.icon))
                    .on_drag(CommandDrag { slot, label }, |drag: &CommandDrag, _, _, cx: &mut App| {
                        let label = drag.label.clone();
                        cx.new(|_| ActionGhost { label })
                    });
                let remove = style::icon_button(id("remove"), icons::X_MARK_BUTTON, IconButtonSize::Small, false, theme)
                    .tooltip(style::tooltip("Remove command"))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.remove_command(slot, cx)));
                let row_id = id("row");
                let hover = *theme;
                div()
                    .id(row_id.clone())
                    .debug_selector(move || row_id.to_string())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .w_full()
                    .rounded(px(6.0))
                    .drag_over::<CommandDrag>(move |st, _, _, _| st.bg(hover.background))
                    .on_drop(cx.listener(move |this, drag: &CommandDrag, _, cx| this.move_command(drag.slot, slot, cx)))
                    .child(handle)
                    .child(
                        div()
                            .flex_none()
                            .w(px(16.0))
                            .type_style(Type::Small)
                            .text_color(theme.muted)
                            .child(format!("{}", slot + 1)),
                    )
                    .child(self.settings_field(input, id("field"), Some(RUN_PLACEHOLDER), false, true, window, cx).flex_1().min_w_0())
                    .child(remove)
                    .into_any_element()
            })
            .collect();
        let add = header_button("workflow-script-add", Some(icons::PLUS), ADD_COMMAND, theme)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.add_command(window, cx)));
        let commands = div().flex().flex_col().gap(px(8.0)).w_full().children(rows).child(div().flex().flex_row().child(add));
        let (ready_label, ready_hint) = SCRIPT_READY;
        let (timeout_label, timeout_hint) = SCRIPT_TIMEOUT;
        let ready = self.settings_field(&script.ready, "workflow-script-ready", Some(ready_hint), false, true, window, cx);
        let timeout_focused = script.timeout.read(cx).focus_handle(cx).is_focused(window);
        let timeout = controls::number_field(
            placeholder_input(&script.timeout, timeout_hint, false, theme, cx),
            SCRIPT_TIMEOUT_UNIT,
            timeout_focused,
            false,
            theme,
        )
        .debug_selector(|| "workflow-script-timeout".into());
        let done = style::button("workflow-script-done", "Done", ButtonKind::Secondary, ButtonSize::Small, false, theme)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_script(cx)));
        if narrow {
            // The Builder's inspector: stacked, in a bordered box.
            return div()
                .debug_selector(|| "workflow-script".into())
                .flex()
                .flex_col()
                .gap(px(16.0))
                .p(px(12.0))
                .rounded(px(CARD_RADIUS))
                .border_1()
                .border_color(theme.divider)
                .child(stacked_text(RUN_SCRIPT, Some(RUN_HELP), theme))
                .child(commands)
                .child(div().flex().flex_col().gap(px(STACK_GAP)).child(stacked_text(ready_label, None, theme)).child(ready))
                .child(div().flex().flex_col().gap(px(STACK_GAP)).child(stacked_text(timeout_label, None, theme)).child(timeout))
                .child(div().flex().flex_row().justify_end().child(done))
                .into_any_element();
        }
        let card = card(SCRIPT_CARD, theme)
            .child(panel_head(RUN_SCRIPT, self.transition_label(script.index), Some(RUN_HELP), done, theme))
            .child(div().px(px(ROW_PAD_X)).py(px(ROW_PAD_Y)).child(commands))
            .child(row_inline("workflow-script-ready-row", ready_label, theme).control(ready.w(px(control_w::TEXT))))
            .child(row_inline("workflow-script-timeout-row", timeout_label, theme).control(timeout));
        div().relative().w_full().child(card).child(self.reveal_probe(SCRIPT_CARD, cx)).into_any_element()
    }

    /// Git: Base branch, Branch name, Merge strategy, over the project's
    /// values.
    fn render_git(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("loaded");
        let project = state.project_git().clone();
        let base = self
            .settings_field(&self.base_branch, "workflow-base-branch", Some(&*project.base_branch), false, true, window, cx)
            .w(px(control_w::TEXT));
        let branch = self
            .settings_field(&self.branch, "workflow-branch-name", Some(&*project.branch), false, true, window, cx)
            .w(px(control_w::TEXT));
        section("workflow-git", theme)
            .title("Git")
            .child(
                card("workflow-git-card", theme)
                    .child(row_inline("workflow-base-branch-row", "Base branch", theme).control(base))
                    .child(row_inline("workflow-branch-name-row", "Branch name", theme).control(branch))
                    .child(row_inline("workflow-merge-strategy", "Merge strategy", theme).control(self.strategy_select.clone())),
            )
            .children(state.error_at(&Field::Git).map(|e| error_line_row("workflow-git-error", e, theme)))
    }

    /// Review: the mode, and the recipe's fields when it runs the branch.
    fn render_review(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("loaded");
        let mode = state.review_mode();
        let modes = [ReviewMode::DiffOnly, ReviewMode::Serve];
        let this = cx.entity().downgrade();
        let options = option_list(
            "workflow-review-mode-options",
            modes.iter().map(|m| OptionItem::new(m.label()).description(m.help())).collect(),
            modes.iter().position(|m| *m == mode).unwrap_or(0),
            theme,
        )
        .focus(&self.review_focus)
        .on_select(move |ix, window, cx| {
            let _ = this.update(cx, |this, cx| this.change(Change::ReviewMode(modes[ix]), window, cx));
        });
        let mut rows = card("workflow-review-card", theme).child(row_stacked("workflow-review-mode", "Review mode", theme).control(options));
        if mode == ReviewMode::Serve {
            let fields = [
                (&self.review.serve, "workflow-review-serve", REVIEW_FIELDS[0]),
                (&self.review.url, "workflow-review-url", REVIEW_FIELDS[3]),
                (&self.review.setup, "workflow-review-setup", REVIEW_FIELDS[1]),
                (&self.review.ready, "workflow-review-ready", REVIEW_FIELDS[2]),
                (&self.review.workdir, "workflow-review-workdir", REVIEW_FIELDS[4]),
            ];
            for (input, selector, (label, placeholder)) in fields {
                let field = self.settings_field(input, selector, Some(placeholder), false, true, window, cx).w(px(control_w::TEXT));
                rows = rows.child(row_inline(format!("{selector}-row"), label, theme).control(field));
            }
        }
        section("workflow-review", theme)
            .title("Review")
            .child(div().debug_selector(|| "workflow-review-recipe".into()).w_full().child(rows))
            .children(state.error_at(&Field::Review).map(|e| error_line_row("workflow-review-error", e, theme)))
    }

    /// Automation: Required fields, then Zen settings (its options stack,
    /// so they go last in the card).
    fn render_automation(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("loaded");
        let params_error = state.error_at(&Field::RequiredParams);
        let params = self
            .settings_field(&self.params, "workflow-required-params-field", Some("None"), params_error.is_some(), true, window, cx)
            .w(px(control_w::TEXT));
        // Custom is offered only to a workflow that sets its own Zen
        // settings (in its YAML), as before.
        let custom = state.zen_override();
        let mut zen = vec![OptionItem::new("Use project settings").description(ZEN_PROJECT_HELP)];
        if let Some(what) = &custom {
            zen.push(OptionItem::new("Custom").description(zen_custom_help(what)));
        }
        let this = cx.entity().downgrade();
        let zen = option_list("workflow-zen-options", zen, usize::from(custom.is_some()), theme)
            .focus(&self.zen_focus)
            .on_select(move |ix, window, cx| {
                if ix == 0 {
                    let _ = this.update(cx, |this, cx| this.change(Change::InheritZen, window, cx));
                }
            });
        section("workflow-automation", theme).title("Automation").child(
            card("workflow-automation-card", theme)
                .child(
                    row_inline("workflow-required-params", "Required fields", theme)
                        .description(PARAMS_HELP)
                        .control(params)
                        .error(params_error),
                )
                .child(
                    row_stacked("workflow-zen", "Zen settings", theme)
                        .control(zen)
                        .error(state.error_at(&Field::Zen)),
                ),
        )
    }

    /// Danger zone: Delete workflow, confirmed in a dialog; held, with the
    /// reason, for the default and the only workflow.
    fn render_danger(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("loaded");
        let blocked = state.delete_blocked();
        let button = match &blocked {
            Some(why) => style::disabled_button("workflow-delete", DELETE_WORKFLOW, ButtonKind::Danger, ButtonSize::Base, theme)
                .tooltip(style::tooltip(why.clone())),
            None => style::button("workflow-delete", DELETE_WORKFLOW, ButtonKind::Danger, ButtonSize::Base, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.ask_delete(window, cx))),
        };
        let row = row_inline("workflow-delete-row", DELETE_WORKFLOW, theme).control(button);
        let row = match blocked {
            Some(why) => row.description(why),
            None => row,
        };
        section("workflow-danger", theme).title("Danger zone").child(card("workflow-danger-card", theme).child(row))
    }

    /// The leave prompt: save the unsaved edits, don't, or stay.
    fn render_prompt(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.state.as_ref().map(|s| s.name().to_string()).unwrap_or_default();
        let buttons = vec![
            style::button("workflow-leave-cancel", "Cancel", ButtonKind::Ghost, ButtonSize::Base, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(state) = this.state.as_mut() {
                        state.cancel_prompt();
                    }
                    cx.notify();
                }))
                .into_any_element(),
            style::button("workflow-leave-discard", "Don’t save", ButtonKind::Secondary, ButtonSize::Base, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    let then = this.state.as_mut().and_then(EditorState::discard_and_leave);
                    this.sync(true, window, cx);
                    if let Some(then) = then {
                        this.go(then, window, cx);
                    }
                    cx.notify();
                }))
                .into_any_element(),
            style::button("workflow-leave-save", "Save", ButtonKind::Primary, ButtonSize::Base, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    let texts = this.texts(cx);
                    let job = this.state.as_mut().and_then(|s| s.save_and_leave(texts));
                    this.run_save(job, window, cx);
                }))
                .into_any_element(),
        ];
        let theme = theme.opaque();
        let panel = style::dialog(
            div()
                .id("workflow-leave-prompt")
                .debug_selector(|| "workflow-leave-prompt".into())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .w(px(CONFIRM_W))
                .p(px(24.0))
                .occlude(),
            &theme,
        )
        .child(div().type_style(Type::BaseSemibold).text_color(theme.text_loud).child(format!("Save changes to {name}?")))
        .child(div().type_style(Type::Base).text_color(theme.foreground).child("Your edits haven’t been saved."))
        .child(div().flex().flex_row().justify_end().gap(px(8.0)).pt(px(16.0)).children(buttons));
        scrim("workflow-leave-scrim", &theme).child(panel)
    }

    /// The confirm before Delete workflow, with the shared model's words.
    fn render_confirm(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.state.as_ref().map(|s| s.name().to_string()).unwrap_or_default();
        let busy = self.state.as_ref().is_some_and(EditorState::busy);
        let dialog = confirm_dialog("workflow-delete-confirm", format!("Delete {name}?"), delete_body(&name), DELETE_WORKFLOW, theme)
            .focus(Some(self.dialog_button))
            .busy(busy.then_some("Deleting…"))
            .on_cancel(cx.listener(|this, _: &ClickEvent, window, cx| this.cancel_delete(window, cx)))
            .on_confirm(cx.listener(|this, _: &ClickEvent, window, cx| this.delete(window, cx)));
        scrim("workflow-delete-confirm-scrim", theme)
            .track_focus(&self.dialog_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.dialog_key(event, window, cx)))
            .child(dialog)
    }
}

/// What deleting workflow `name` does: the shared model's confirmation
/// ([`WorkflowsState::confirmation`]) after its question, which the
/// dialog's title asks.
fn delete_body(name: &str) -> String {
    let text = WorkflowsState::new("")
        .confirmation(&Edit::DeleteWorkflow { name: name.to_string() })
        .unwrap_or_default();
    match text.split_once("? ") {
        Some((_, body)) => body.to_string(),
        None => text,
    }
}

/// The Form's scrolling body: `sections` in a column at most
/// [`FORM_MAX_W`] wide, centered, at least [`PAGE_PAD_X`] from either side
/// (40 above, 80 below), [`SECTION_GAP`] apart.
fn form_column(body: Stateful<Div>, scroll: Option<&ScrollHandle>, sections: Vec<AnyElement>) -> Stateful<Div> {
    let body = body.flex_1().min_h_0().overflow_y_scroll();
    let body = match scroll {
        Some(scroll) => body.track_scroll(scroll),
        None => body,
    };
    body.child(
        div()
            .flex()
            .flex_col()
            .items_center()
            .w_full()
            .px(px(PAGE_PAD_X))
            .pt(px(PAGE_PAD_TOP))
            .pb(px(PAGE_PAD_BOTTOM))
            .child(
                div()
                    .debug_selector(|| "workflow-form-column".into())
                    .flex()
                    .flex_col()
                    .gap(px(SECTION_GAP))
                    .w_full()
                    .max_w(px(FORM_MAX_W))
                    .children(sections),
            ),
    )
}

/// A section whose title carries a count ("Statuses 6"): the title, the
/// count in `muted`, the description under them and the `actions` at the
/// right; then `content`, and the footnote 8 under it. The same spacing as
/// [`section`] (whose title is text only).
#[allow(clippy::too_many_arguments)]
fn counted_section(
    id: &'static str,
    title: &'static str,
    count: usize,
    description: Option<&'static str>,
    actions: Vec<AnyElement>,
    content: Vec<AnyElement>,
    footnote: Option<&'static str>,
    theme: &Theme,
) -> Div {
    let text = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(px(SECTION_TITLE_DESCRIPTION_GAP))
        .child(
            div()
                .debug_selector(move || format!("{id}-title"))
                .flex()
                .flex_row()
                .items_baseline()
                .gap(px(8.0))
                .child(div().type_style(Type::BaseSemibold).text_color(theme.text_loud).child(title))
                .child(div().type_style(Type::Small).text_color(theme.muted).child(count.to_string())),
        )
        .children(description.map(|d| {
            div()
                .debug_selector(move || format!("{id}-description"))
                .type_style(Type::Small)
                .text_color(theme.muted)
                .child(d)
        }));
    let head = div()
        .flex()
        .flex_row()
        .items_start()
        .justify_between()
        .gap(px(16.0))
        .child(text)
        .child(div().flex().flex_row().flex_none().items_center().gap(px(8.0)).children(actions));
    div()
        .debug_selector(move || id.to_string())
        .flex()
        .flex_col()
        .gap(px(SECTION_HEAD_GAP))
        .child(head)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(FOOTNOTE_GAP))
                .children(content)
                .children(footnote.map(|f| ui_footnote(f, theme))),
        )
}

/// `control` in a table cell, shifted left by `pad` so its value (not its
/// quiet frame) lines up with the heading over it.
fn flush(control: impl IntoElement, pad: f32) -> Div {
    div().relative().left(px(-pad)).w_full().child(control)
}

/// An error about a section rather than one row (Git, Review, a
/// transition): `Small`, `error`, after the 16pt warning icon, as a row's
/// error line draws.
fn error_line_row(selector: &str, text: &str, theme: &Theme) -> Div {
    let selector = selector.to_string();
    div()
        .debug_selector(move || selector.clone())
        .flex()
        .flex_row()
        .items_start()
        .gap(px(ERROR_ICON_GAP))
        .type_style(Type::Small)
        .text_color(theme.error)
        .child(heroicon(icons::EXCLAMATION_TRIANGLE).flex_none().size(px(ERROR_ICON)).text_color(theme.error))
        .child(div().flex_1().min_w_0().child(text.to_string()))
}

/// A label over its description, as a stacked row draws them (the Builder's
/// inspector, and Run script there).
pub(super) fn stacked_text(label: &'static str, help: Option<&'static str>, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(LABEL_DESCRIPTION_GAP))
        .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(label))
        .children(help.map(|h| div().type_style(Type::Small).text_color(theme.muted).child(h)))
}

/// The head row of a panel under the Transitions table: its title and the
/// transition it's about, an optional description, and its action (Done).
fn panel_head(title: &'static str, about: String, description: Option<&'static str>, action: impl IntoElement, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(ROW_CONTROL_GAP))
        .px(px(ROW_PAD_X))
        .py(px(ROW_PAD_Y))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(LABEL_DESCRIPTION_GAP))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_baseline()
                        .gap(px(8.0))
                        .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(title))
                        .child(div().truncate().type_style(Type::Small).text_color(theme.muted).child(about)),
                )
                .children(description.map(|d| div().max_w(px(ROW_TEXT_MAX_W)).type_style(Type::Small).text_color(theme.muted).child(d))),
        )
        .child(div().flex_none().child(action))
}

/// A transition's action as a pill (20 tall, `XSmallMedium`, the neutral
/// chip) that opens its menu; held while `open`.
fn action_pill(id: impl Into<SharedString>, label: &'static str, open: bool, theme: &Theme) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.clone();
    let d = div()
        .id(id.clone())
        .debug_selector(move || selector.to_string())
        .flex()
        .flex_none()
        .items_center()
        .h(px(table::PILL_H))
        .px(px(table::PILL_PAD_X))
        .rounded(px(table::PILL_RADIUS))
        .whitespace_nowrap()
        .cursor_pointer()
        .type_style(Type::XSmallMedium)
        .text_color(theme.form_text)
        .child(label);
    let rest = if open { theme.background_active } else { theme.background };
    fill_layer(d, id, px(table::PILL_RADIUS), [rest, theme.background_hover, theme.background_active])
}

/// A Workflow statuses row's Status: the board glyph, the name over its
/// category (or the row's error, in `error`).
fn status_cell(s: &shelbi_core::WorkflowStatus, error: Option<&str>, theme: &Theme) -> Div {
    let id = s.id.clone();
    let second = match error {
        Some(e) => div()
            .debug_selector(move || format!("workflow-status-error-{id}"))
            .truncate()
            .type_style(Type::Small)
            .text_color(theme.error)
            .child(e.to_string()),
        None => div().truncate().type_style(Type::Small).text_color(theme.muted).child(category_label(s.category)),
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .min_w_0()
        .child(div().flex_none().child(style::status_icon(s.category, theme)))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(div().truncate().type_style(Type::BaseMedium).text_color(theme.text_loud).child(s.name.clone()))
                .child(second),
        )
}

/// `input` with no appearance of its own, `placeholder` (`form_hint`) over
/// it while it's empty: what a field frame holds.
fn placeholder_input(input: &Entity<InputState>, placeholder: &str, mono: bool, theme: &Theme, cx: &App) -> Div {
    let empty = input.read(cx).value().is_empty();
    let text = Input::new(input).appearance(false).h_full().px_0().type_style(Type::Base).text_color(theme.form_text);
    let text = if mono { controls::mono(text) } else { text };
    let hint = div()
        .absolute()
        .left_0()
        .top_0()
        .h_full()
        .flex()
        .items_center()
        .type_style(Type::Base)
        .text_color(theme.form_hint)
        .child(placeholder.to_string());
    let hint = if mono { controls::mono(hint) } else { hint };
    div()
        .relative()
        .flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .items_center()
        .child(text)
        .when(empty && !placeholder.is_empty(), |d| d.child(hint))
}

/// A text field in a table cell, the quiet variant: no fill and no edge at
/// rest, the field's fill and edge while the pointer is on its row
/// (`group`), and the whole field, its ring included, while focused.
fn quiet_field(
    input: &Entity<InputState>,
    selector: String,
    placeholder: &str,
    group: &SharedString,
    theme: &Theme,
    window: &Window,
    cx: &App,
) -> Div {
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    let content = placeholder_input(input, placeholder, false, theme, cx);
    let field = if focused {
        controls::field(content, true, theme)
    } else {
        let (fill, edge) = (theme.toolbar, theme.input_border);
        controls::field(content, false, theme)
            .bg(gpui::transparent_black())
            .border_color(gpui::transparent_black())
            .group_hover(group.clone(), move |s| s.bg(fill).border_color(edge))
    };
    field.debug_selector(move || selector.clone()).w_full().min_w_0()
}
