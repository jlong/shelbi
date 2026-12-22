//! The workflow editor's state, toolkit-free (`dt-wf-editor-form`; moved
//! here from the desktop app by `tui-workflow-editor-form` so the TUI's
//! editor runs the same draft): one workflow's draft over
//! `shelbi_state::workflow_config`, the changes the Form and the Builder
//! (`dt-wf-editor-builder`) make to it, and Save, Discard and the leave
//! prompt. Both views, in both clients, edit this one draft, so an edit in
//! either shows in the other.
//!
//! The editor holds two models: the one loaded (the files as on disk) and
//! the draft. Every edit is a [`Change`] applied to the draft through the
//! model's API, so it is validated as it is made: a change the model refuses
//! leaves the draft as it was and shows the model's message at the field or
//! row it concerns ([`Field`]). Nothing is written until Save. Save first
//! applies what the text fields hold (a field whose text the model refused
//! holds it back, its error showing), then the typed name (a rename reads
//! the board, so it waits for Save and runs with the write, off the UI
//! thread), then writes the draft; Discard puts the loaded model back. Back
//! (or Esc), Manage project statuses, Duplicate and Edit YAML ask to save
//! or discard unsaved edits first ([`Leave`]).
//!
//! The config the form maps onto (the frame's fields where they differ):
//!
//! - **Branch name** is `git.branch`, the full branch-name template
//!   (`{{github_user}}/{{id}}`). A workflow that names its branches by
//!   `git.branch_prefix` shows `<prefix>/{{id}}`, which keeps the prefix when
//!   saved unchanged; any other text becomes a `git.branch`. Empty fields
//!   and the project's merge strategy mean no `git:` block: the workflow
//!   inherits the project's, whose values the fields show as placeholders.
//! - **Review mode** is `review:`: Diff only is no block (a diff-only
//!   review), Run the branch is a `review:` recipe (`serve`, `setup`,
//!   `ready`, `url`, `workdir`). `serve` is required, so Save refuses Run the
//!   branch without it.
//! - **Zen settings** is `zen:`: Use project settings is no block. A
//!   workflow with one shows Custom, which the form doesn't edit (its
//!   checks, CI timeout and danger paths stay in the YAML); choosing Use
//!   project settings removes it.
//! - **Required task fields** is `required_params:`, and a transition's
//!   **Details** are its `target` and `url`.
//! - **Run script** is a transition's `run`, `ready` and `ready_timeout`:
//!   not a `TransitionAction` but an action of the editor's, drawn last in
//!   the Actions row (`run` runs after the git actions). The row shows it
//!   while the transition sets any of the three ([`EditorState::has_script`]),
//!   the add menu offers it otherwise; Remove clears all three.
//! - **Produces** is `produces:`, what the workflow's issues hand off. A
//!   file without the key shows what its transitions say, with a note when
//!   that is a result ([`EditorState::produces_note`]): choosing Result then
//!   writes it down. Changes is the default, so choosing it writes a key
//!   only where the file would read as a result without one. Result on a
//!   workflow with an edge that needs a branch is refused, naming the edge.
//! - **Track in Linear** (or GitHub) is `tracked:` (`Plans/tracker-per-workflow.md`
//!   [D3]): on is the default and no key, off writes `tracked: false`. It
//!   shows only on a project with a tracker. It decides where *new* issues on
//!   the workflow go; flipping it moves nothing ([D10]). Under it, a note
//!   counts the workflow's open issues that live in the other place, with
//!   **Move these N issues** ([`EditorState::begin_move`], U2).

use std::path::PathBuf;
use std::time::Duration;

use shelbi_core::{
    GitConfig, IssueTrackerBackend, MergeStrategy, Owner, Produces, ProjectStatus, ReviewServe, StatusCategory, Transition,
    TransitionAction, Workflow, WorkflowStatus,
};
use shelbi_state::workflow_config::{ConfigError, Saved, WorkflowConfig};
use shelbi_state::IssueHome;

use super::store::{save_workflows, ConfigStore};
use super::workflows::{sentence, tracker_title};
use super::LeaveGuard;

/// The editor's copy, shared by both clients.
pub const DESCRIPTION_PLACEHOLDER: &str = "What this workflow is for";
pub const ALL_STATUSES_ADDED: &str = "Every project status is already here.";
pub const TAGS_PLACEHOLDER: &str = "Any";
pub const TRANSITIONS_HELP: &str = "Actions run in order when a task moves between these statuses.";
/// Run script: its name in the Actions row and the add menu, its help, a
/// command's placeholder, and its Ready fields' labels and placeholders.
pub const RUN_SCRIPT: &str = "Run script";
pub const RUN_HELP: &str = "Commands run in order in the task’s worktree, after the other actions. \
     The task must have a workspace, or the move fails.";
pub const RUN_PLACEHOLDER: &str = "A shell command";
pub const ADD_COMMAND: &str = "Add command";
pub const SCRIPT_READY: (&str, &str) = ("Ready check", "Polled until it exits 0");
pub const SCRIPT_TIMEOUT: (&str, &str) = ("Ready timeout", "90");
/// Ready timeout's unit, inside its field.
pub const SCRIPT_TIMEOUT_UNIT: &str = "sec";
pub const GIT_HELP: &str = "Use these settings when creating and merging branches for this workflow.";
pub const PARAMS_HELP: &str = "Tasks need these before they can use this workflow.";
pub const ZEN_PROJECT_HELP: &str = "Inherit checks, CI timeout, and protected paths from this project.";

/// The Zen settings picker's help for a workflow with its own `zen:`
/// ([`EditorState::zen_override`] names what it sets).
pub fn zen_custom_help(what: &str) -> String {
    format!("This workflow sets its own {what} in its YAML file.")
}

/// The Track switch's label: `Track in Linear`, named for the tracker.
pub fn track_label(tracker: &str) -> String {
    format!("Track in {tracker}")
}

/// What the Track switch's setting means, on and off.
pub fn track_help(tracker: &str, tracked: bool) -> String {
    if tracked {
        format!("New issues on this workflow are created in {tracker}.")
    } else {
        let others = match tracker {
            "GitHub" => "GitHub repository".to_string(),
            "Jira" => "Jira project".to_string(),
            other => format!("{other} team"),
        };
        format!("New issues on this workflow stay on Shelbi’s board. Nobody else on the {others} sees them.")
    }
}

/// The note under the Track switch: how many open issues on the workflow
/// live in the other place than the setting says (`tracked`: they're local;
/// not: they're in the tracker).
pub fn mismatch_note(tracker: &str, tracked: bool, count: usize) -> String {
    let (issues, are) = if count == 1 { ("issue", "is") } else { ("issues", "are") };
    let place = if tracked { "local".to_string() } else { format!("in {tracker}") };
    format!("{count} open {issues} on this workflow {are} {place}.")
}

/// The note's button.
pub fn move_button(count: usize) -> String {
    if count == 1 {
        "Move this issue".to_string()
    } else {
        format!("Move these {count} issues")
    }
}

/// The note's button while the move runs.
pub const MOVING: &str = "Moving…";

/// A Details field's label and placeholder, in the panel's order.
pub const DETAILS_TARGET: (&str, &str) = ("Target branch", "The workflow’s base branch");
pub const DETAILS_URL: (&str, &str) = ("URL", "http://localhost:$PORT");

/// The Run the branch fields' labels and placeholders, in [`ReviewForm`]'s
/// order.
pub const REVIEW_FIELDS: [(&str, &str); 5] = [
    ("Serve command", "npm run dev -- -p $SLOT"),
    ("Setup", "npm install"),
    ("Ready check", "curl -sf http://localhost:$SLOT"),
    ("URL", "http://localhost:$SLOT"),
    ("Working directory", "The worktree’s root"),
];

/// The transition actions, in the order the action picker lists them.
pub const ACTIONS: [TransitionAction; 6] = [
    TransitionAction::PushBranch,
    TransitionAction::OpenPr,
    TransitionAction::Merge,
    TransitionAction::ClosePr,
    TransitionAction::DeleteBranch,
    TransitionAction::Restack,
];

/// An action's name, as its chip shows it.
pub fn action_label(action: TransitionAction) -> &'static str {
    match action {
        TransitionAction::PushBranch => "Push branch",
        TransitionAction::OpenPr => "Open PR",
        TransitionAction::Merge => "Merge",
        TransitionAction::ClosePr => "Close PR",
        TransitionAction::DeleteBranch => "Delete branch",
        TransitionAction::Restack => "Restack",
    }
}

/// The merge strategies `git.merge_strategy` accepts.
pub const STRATEGIES: [MergeStrategy; 3] = [MergeStrategy::Squash, MergeStrategy::Merge, MergeStrategy::Rebase];

pub fn strategy_label(strategy: MergeStrategy) -> &'static str {
    match strategy {
        MergeStrategy::Squash => "Squash",
        MergeStrategy::Merge => "Merge",
        MergeStrategy::Rebase => "Rebase",
    }
}

/// What a workflow's issues can hand off, as the Produces field offers them.
pub const PRODUCES: [Produces; 2] = [Produces::Changes, Produces::Result];
/// The note under Produces for a file that doesn't say, when its transitions
/// read as a result.
pub const PRODUCES_INFERRED: &str =
    "The workflow file doesn’t say. No transition uses a branch, so it reads as Result. Choose one to save it.";

pub fn produces_label(produces: Produces) -> &'static str {
    match produces {
        Produces::Changes => "Changes",
        Produces::Result => "Result",
    }
}

pub fn produces_help(produces: Produces) -> &'static str {
    match produces {
        Produces::Changes => "Issues change the project’s files.",
        Produces::Result => "Issues hand off a written result. No branch, commit, PR, or merge.",
    }
}

pub fn owner_label(owner: Owner) -> &'static str {
    match owner {
        Owner::User => "User",
        Owner::Agent => "Agent",
    }
}

/// The view the editor shows over the draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Builder,
    Form,
}

/// How the Review agent shows the branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewMode {
    /// No `review:` recipe: the diff only.
    DiffOnly,
    /// A `review:` recipe boots the branch.
    Serve,
}

impl ReviewMode {
    pub fn label(self) -> &'static str {
        match self {
            ReviewMode::DiffOnly => "Diff only",
            ReviewMode::Serve => "Run the branch",
        }
    }

    pub fn help(self) -> &'static str {
        match self {
            ReviewMode::DiffOnly => "Show code changes without starting a development server.",
            ReviewMode::Serve => "Start the branch with these commands so the change can be tried. $SLOT is the review port.",
        }
    }
}

/// Where an error shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field {
    Name,
    Description,
    InitialStatus,
    Produces,
    /// A status's row.
    Status(String),
    /// The Statuses header (Add status).
    Statuses,
    /// Transition `n`'s row.
    Transition(usize),
    /// The Transitions header (Add transition).
    Transitions,
    Git,
    Review,
    Zen,
    RequiredParams,
    /// The Track switch and its note (a move that failed).
    Tracked,
    /// The titlebar: a save, a duplicate or a delete that failed.
    Save,
}

/// The Run the branch fields, as typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewForm {
    pub serve: String,
    pub setup: String,
    pub ready: String,
    pub url: String,
    pub workdir: String,
}

impl ReviewForm {
    pub fn of(review: Option<&ReviewServe>) -> ReviewForm {
        let Some(r) = review else {
            return ReviewForm::default();
        };
        ReviewForm {
            serve: r.serve.clone(),
            setup: r.setup.clone().unwrap_or_default(),
            ready: r.ready.clone().unwrap_or_default(),
            url: r.url.clone().unwrap_or_default(),
            workdir: r.workdir.clone().unwrap_or_default(),
        }
    }

    /// Field `i` in [`REVIEW_FIELDS`]' order.
    pub fn field(&self, i: usize) -> &str {
        match i {
            0 => &self.serve,
            1 => &self.setup,
            2 => &self.ready,
            3 => &self.url,
            _ => &self.workdir,
        }
    }

    pub fn field_mut(&mut self, i: usize) -> &mut String {
        match i {
            0 => &mut self.serve,
            1 => &mut self.setup,
            2 => &mut self.ready,
            3 => &mut self.url,
            _ => &mut self.workdir,
        }
    }

    /// The recipe, or `None` without a serve command.
    fn recipe(&self) -> Option<ReviewServe> {
        let serve = non_empty(&self.serve)?;
        Some(ReviewServe {
            workdir: non_empty(&self.workdir),
            setup: non_empty(&self.setup),
            serve,
            ready: non_empty(&self.ready),
            url: non_empty(&self.url),
        })
    }
}

/// A transition's Details, as typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DetailsForm {
    pub target: String,
    pub url: String,
}

impl DetailsForm {
    pub fn of(t: &Transition) -> DetailsForm {
        DetailsForm {
            target: t.target.clone().unwrap_or_default(),
            url: t.url.clone().unwrap_or_default(),
        }
    }

    /// `t` with these details.
    fn apply(&self, t: &Transition) -> Transition {
        Transition {
            target: non_empty(&self.target),
            url: non_empty(&self.url),
            ..t.clone()
        }
    }
}

/// A transition's Run script, as typed: its `run` commands, one per row in
/// order (a blank row is dropped), and its `ready_timeout` in seconds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptForm {
    pub run: Vec<String>,
    pub ready: String,
    pub ready_timeout: String,
}

impl ScriptForm {
    pub fn of(t: &Transition) -> ScriptForm {
        ScriptForm {
            run: t.run.clone(),
            ready: t.ready.clone().unwrap_or_default(),
            ready_timeout: t.ready_timeout.map(|d| d.as_secs().to_string()).unwrap_or_default(),
        }
    }

    /// What Run script opens on when the add menu picks it: one empty
    /// command to type.
    pub fn blank() -> ScriptForm {
        ScriptForm { run: vec![String::new()], ..ScriptForm::default() }
    }

    /// `t` with this script.
    fn apply(&self, t: &Transition) -> Result<Transition, String> {
        let ready_timeout = match self.ready_timeout.trim() {
            "" => None,
            secs => Some(Duration::from_secs(
                secs.parse::<u64>()
                    .map_err(|_| "The ready timeout is a whole number of seconds.".to_string())?,
            )),
        };
        Ok(Transition {
            run: self.run.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).map(str::to_string).collect(),
            ready: non_empty(&self.ready),
            ready_timeout,
            ..t.clone()
        })
    }
}

/// What every text field of the editor holds, as typed: a client keeps its
/// fields' text (which may be text the model refused, its error showing),
/// fills them from [`EditorState::text_form`] when it shows the draft, and
/// hands them back through [`EditorState::type_texts`] as they're typed and
/// [`EditorState::text_changes`] at Save. The Name field isn't here: it is
/// applied at Save ([`EditorState::type_name`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextForm {
    pub description: String,
    pub base_branch: String,
    pub branch: String,
    /// Required task fields (comma or space separated).
    pub params: String,
    pub review: ReviewForm,
    /// Each status's Workspace tags field, by id, in the workflow's order.
    pub tags: Vec<(String, String)>,
    /// The open Details panel: its transition and its fields.
    pub details: Option<(usize, DetailsForm)>,
    /// The open Run script editor: its transition and its fields.
    pub script: Option<(usize, ScriptForm)>,
}

/// The Git fields, as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitForm {
    pub base_branch: String,
    pub branch: String,
    pub merge_strategy: MergeStrategy,
}

/// The project's `git:` values a workflow without its own inherits: the
/// Git fields' placeholders.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ProjectGit {
    pub base_branch: String,
    pub branch: String,
    pub merge_strategy: MergeStrategy,
}

impl Default for ProjectGit {
    /// A project with no `git:` block: `main`, the GitHub login, squash.
    fn default() -> Self {
        ProjectGit {
            base_branch: "main".into(),
            branch: "{{github_user}}/{{id}}".into(),
            merge_strategy: MergeStrategy::Squash,
        }
    }
}

impl ProjectGit {
    /// `project`'s, read from its YAML (the defaults when it can't be).
    /// Does file IO.
    pub fn load(project: &str) -> ProjectGit {
        let Ok(p) = shelbi_state::load_project(project) else {
            return ProjectGit::default();
        };
        ProjectGit {
            base_branch: p.base_branch().to_string(),
            branch: p
                .git
                .branch
                .clone()
                .or_else(|| p.git.branch_prefix.as_deref().map(prefix_template))
                .unwrap_or_else(|| ProjectGit::default().branch),
            merge_strategy: p.merge_strategy(),
        }
    }
}

/// The branch template a `branch_prefix` names branches by.
fn prefix_template(prefix: &str) -> String {
    format!("{prefix}/{{{{id}}}}")
}

/// One edit the Form makes to the draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Description(String),
    InitialStatus(String),
    /// What the workflow's issues hand off (`produces:`).
    Produces(Produces),
    /// Add catalog status `id` at the end.
    AddStatus(String),
    RemoveStatus(String),
    /// Move status `id` to `index`.
    MoveStatus { id: String, index: usize },
    Owner { id: String, owner: Owner },
    Agent { id: String, agent: Option<String> },
    /// The Workspace tags field's text (comma or space separated).
    Tags { id: String, text: String },
    /// Add a transition between the first two statuses that have none.
    AddTransition,
    /// Add this transition (the Builder's New transition).
    InsertTransition(Transition),
    RemoveTransition(usize),
    From { index: usize, status: String },
    To { index: usize, status: String },
    AddAction { index: usize, action: TransitionAction },
    /// Replace transition `index`'s action at `slot`.
    SetAction { index: usize, slot: usize, action: TransitionAction },
    RemoveAction { index: usize, slot: usize },
    /// Move transition `index`'s action at `slot` to `to`.
    MoveAction { index: usize, slot: usize, to: usize },
    Details { index: usize, form: DetailsForm },
    /// Transition `index`'s Run script (`run`, `ready`, `ready_timeout`).
    Script { index: usize, form: ScriptForm },
    /// Remove transition `index`'s Run script: all three keys.
    RemoveScript(usize),
    Git(GitForm),
    ReviewMode(ReviewMode),
    Review(ReviewForm),
    /// The Required task fields text (comma or space separated).
    RequiredParams(String),
    /// Drop the workflow's `zen:` override.
    InheritZen,
    /// The Track switch: whether new issues go to the tracker (`tracked:`).
    Tracked(bool),
    SetDefault,
}

impl Change {
    /// Where its error shows.
    pub fn field(&self) -> Field {
        match self {
            Change::Description(_) => Field::Description,
            Change::InitialStatus(_) => Field::InitialStatus,
            Change::Produces(_) => Field::Produces,
            Change::AddStatus(_) | Change::SetDefault => Field::Statuses,
            Change::RemoveStatus(id)
            | Change::MoveStatus { id, .. }
            | Change::Owner { id, .. }
            | Change::Agent { id, .. }
            | Change::Tags { id, .. } => Field::Status(id.clone()),
            Change::AddTransition | Change::InsertTransition(_) => Field::Transitions,
            Change::RemoveTransition(index)
            | Change::From { index, .. }
            | Change::To { index, .. }
            | Change::AddAction { index, .. }
            | Change::SetAction { index, .. }
            | Change::RemoveAction { index, .. }
            | Change::MoveAction { index, .. }
            | Change::Details { index, .. }
            | Change::Script { index, .. }
            | Change::RemoveScript(index) => Field::Transition(*index),
            Change::Git(_) => Field::Git,
            Change::ReviewMode(_) | Change::Review(_) => Field::Review,
            Change::RequiredParams(_) => Field::RequiredParams,
            Change::InheritZen => Field::Zen,
            Change::Tracked(_) => Field::Tracked,
        }
    }
}

/// What to do once unsaved edits are saved or discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    /// Back to Settings ▸ Workflows.
    Back,
    /// Back to the Workflows page's Statuses.
    ManageStatuses,
    /// Duplicate the workflow (as saved) and edit the copy.
    Duplicate,
    /// Open the workflow's file in the user's editor.
    EditYaml,
}

/// A save to run off the UI thread ([`run_save`]).
#[derive(Debug)]
pub struct SaveJob {
    config: WorkflowConfig,
    name: String,
    rename: Option<String>,
}

impl SaveJob {
    /// The project the save writes.
    pub fn project(&self) -> &str {
        self.config.project()
    }
}

/// What a save did: the model as saved and the workflow's name, or the error
/// and where it shows.
pub type SaveOutcome = Result<(Saved, String), (Field, String)>;

/// Rename (when the name changed) and save through `store`, off the UI
/// thread.
pub fn run_save(job: SaveJob, store: &dyn ConfigStore) -> SaveOutcome {
    let mut config = job.config;
    let mut name = job.name;
    if let Some(new) = job.rename {
        config = config.rename_workflow(&name, &new).map_err(|e| (Field::Name, message(&e)))?;
        name = new;
    }
    let saved = save_workflows(store, &config).map_err(|e| (Field::Save, message(&e)))?;
    Ok((saved, name))
}

/// Copy workflow `name` (as saved) as `copy` and save it through `store`,
/// off the UI thread.
pub fn run_duplicate(base: WorkflowConfig, name: &str, copy: &str, store: &dyn ConfigStore) -> Result<WorkflowConfig, String> {
    base.duplicate_workflow(name, copy)
        .and_then(|c| save_workflows(store, &c))
        .map(|s| s.config)
        .map_err(|e| message(&e))
}

/// Delete workflow `name` and save through `store`, off the UI thread (it
/// reads the board).
pub fn run_delete(base: WorkflowConfig, name: &str, store: &dyn ConfigStore) -> Result<(), String> {
    base.delete_workflow(name)
        .and_then(|c| save_workflows(store, &c))
        .map(|_| ())
        .map_err(|e| message(&e))
}

/// One open issue as the Track note counts it: its id, its workflow (its own,
/// else the project's default), its status and where it lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenIssue {
    pub id: String,
    pub workflow: String,
    pub status: String,
    pub home: IssueHome,
}

/// The open issues on `read`'s board, for the Track note; `None` while the
/// board isn't loaded (cold, or the read failed): the note doesn't show
/// rather than count nothing.
pub fn open_issues(read: &crate::board::BoardRead) -> Option<Vec<OpenIssue>> {
    let crate::board::BoardOutcome::Warm { base_tasks, .. } = &read.board else {
        return None;
    };
    let default = read
        .project
        .as_ref()
        .map_or(shelbi_core::DEFAULT_WORKFLOW_NAME, |p| p.default_workflow_name.as_str());
    Some(
        base_tasks
            .iter()
            .map(|tf| OpenIssue {
                id: tf.task.id.clone(),
                workflow: tf.task.workflow.clone().unwrap_or_else(|| default.to_string()),
                status: tf.task.column.as_str().to_string(),
                home: tf.home.clone(),
            })
            .collect(),
    )
}

/// Where Move these N issues sends them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveTo {
    /// Onto Shelbi's own board (the switch is off).
    Local,
    /// Into the tracker (the switch is on).
    Tracker,
}

/// A bulk move to run off the UI thread ([`run_move`]): the workflow's
/// open issues that live in the other place than its setting says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveJob {
    pub project: String,
    pub workflow: String,
    pub to: MoveTo,
    pub ids: Vec<String>,
}

/// What a bulk move did: the ids it moved, and those it skipped with why
/// (an active issue: a worker is on it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MovedIssues {
    pub moved: Vec<String>,
    pub skipped: Vec<(String, String)>,
}

/// A bulk move's result, or why it failed.
pub type MoveOutcome = Result<MovedIssues, String>;

impl MoveTo {
    /// The daemon's name for it.
    pub fn target(self) -> crate::issue_home::IssueHomeTarget {
        match self {
            MoveTo::Local => crate::issue_home::IssueHomeTarget::Local,
            MoveTo::Tracker => crate::issue_home::IssueHomeTarget::Tracker,
        }
    }
}

/// Run a bulk move, off the UI thread: the core of `shelbi workflow
/// move-issues` (`Plans/tracker-per-workflow.md` U2). Each issue moves on
/// its own through `send` (the project's daemon, which routes a far
/// project's to its hub): `shelbi issue track` / `untrack`'s move-home
/// mutation. One that's refused (a workspace is working on it) or fails is
/// reported as skipped with why, and the rest still move.
pub fn run_move(job: &MoveJob, send: &dyn Fn(&crate::Mutation) -> Result<(), String>) -> MoveOutcome {
    let mut report = MovedIssues::default();
    for id in &job.ids {
        let mutation = crate::Mutation::MoveIssueHome {
            project: job.project.clone(),
            id: id.clone(),
            to: job.to.target(),
        };
        match send(&mutation) {
            Ok(()) => report.moved.push(id.clone()),
            Err(why) => report.skipped.push((id.clone(), skip_reason(id, &why))),
        }
    }
    Ok(report)
}

/// A refusal's reason without the issue it names, which the note already
/// does: "`eng-2` can't move while a workspace is working on it. Stop
/// alpha first." reads "Stop alpha first".
fn skip_reason(id: &str, why: &str) -> String {
    let lead = format!("`{id}` can't move while a workspace is working on it.");
    match why.find(&lead) {
        Some(at) => why[at + lead.len()..].trim().to_string(),
        None => why.trim().to_string(),
    }
}

/// The note a finished move leaves under the switch.
pub fn moved_note(tracker: &str, to: MoveTo, report: &MovedIssues) -> String {
    let n = report.moved.len();
    let place = match to {
        MoveTo::Local => "Shelbi’s board".to_string(),
        MoveTo::Tracker => tracker.to_string(),
    };
    let mut note = match n {
        0 => "Moved no issues.".to_string(),
        1 => format!("Moved 1 issue to {place}."),
        n => format!("Moved {n} issues to {place}."),
    };
    for (id, why) in &report.skipped {
        let why = sentence(why.trim().trim_end_matches('.'));
        note.push_str(&format!(" Skipped {id}: {why}."));
    }
    note
}

fn message(e: &ConfigError) -> String {
    match e {
        ConfigError::Conflict(_) | ConfigError::ChangedOn { .. } => {
            format!("{} Discard to reload them.", sentence(&e.to_string()))
        }
        e => sentence(&e.to_string()),
    }
}

/// The editor's state.
#[derive(Debug)]
pub struct EditorState {
    /// The workflow's name in the loaded model (its file stem).
    name: String,
    /// What the Name field holds; applied at Save.
    typed_name: String,
    /// The files as loaded, and the draft over them.
    base: WorkflowConfig,
    draft: WorkflowConfig,
    /// Whether a save would write anything (kept, as working it out
    /// patches the files' text).
    draft_dirty: bool,
    pub mode: Mode,
    review_mode: ReviewMode,
    /// The Run the branch fields as last typed (kept across Diff only).
    review_form: ReviewForm,
    project_git: ProjectGit,
    errors: Vec<(Field, String)>,
    /// Comments the last save dropped.
    notice: Option<String>,
    /// The leave prompt while it asks, and where to go once the save it
    /// started lands (`shelbi_app::settings::LeaveGuard`, shared with the TUI).
    guard: LeaveGuard<Leave>,
    /// A save, a duplicate or a delete is running.
    busy: bool,
    /// The files changed on disk under the last save: Discard reloads.
    stale: bool,
    /// The board's open issues, once read ([`EditorState::set_open_issues`]):
    /// the Track note counts those on this workflow.
    open: Option<Vec<OpenIssue>>,
    /// A bulk move is running.
    moving: bool,
    /// What the last bulk move did.
    move_note: Option<String>,
}

impl EditorState {
    /// Edit workflow `name` of `config` (which has it).
    pub fn new(config: WorkflowConfig, name: &str) -> EditorState {
        let review = config.workflow(name).and_then(|w| w.review.clone());
        EditorState {
            name: name.to_string(),
            typed_name: name.to_string(),
            base: config.clone(),
            draft: config,
            draft_dirty: false,
            mode: Mode::Builder,
            review_mode: if review.is_some() { ReviewMode::Serve } else { ReviewMode::DiffOnly },
            review_form: ReviewForm::of(review.as_ref()),
            project_git: ProjectGit::default(),
            errors: Vec::new(),
            notice: None,
            guard: LeaveGuard::default(),
            busy: false,
            stale: false,
            open: None,
            moving: false,
            move_note: None,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The workflow's file, as saved.
    pub fn file(&self) -> PathBuf {
        self.base.workflow_path(&self.name)
    }

    /// The draft of the workflow.
    pub fn workflow(&self) -> &Workflow {
        self.draft.workflow(&self.name).expect("the edited workflow is in its model")
    }

    /// The draft's status catalog (`statuses.yaml`), in its order.
    pub fn catalog(&self) -> &[ProjectStatus] {
        self.draft.statuses()
    }

    pub fn set_project_git(&mut self, git: ProjectGit) {
        self.project_git = git;
    }

    pub fn project_git(&self) -> &ProjectGit {
        &self.project_git
    }

    pub fn is_default(&self) -> bool {
        self.draft.default_workflow() == self.name
    }

    /// Whether there is anything to save.
    pub fn is_dirty(&self) -> bool {
        self.draft_dirty || self.typed_name.trim() != self.name || self.review_pending()
    }

    /// Run the branch is chosen without a recipe in the draft yet.
    fn review_pending(&self) -> bool {
        self.review_mode == ReviewMode::Serve && self.workflow().review.is_none()
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    /// The last save was refused because the files changed on disk since
    /// they were loaded: Save stays refused until Discard reads them again
    /// ([`EditorState::discard`] then [`EditorState::reloaded`]). Nothing
    /// overwrites the hand edit.
    pub fn conflict(&self) -> bool {
        self.stale
    }

    pub fn error_at(&self, field: &Field) -> Option<&str> {
        self.errors.iter().find(|(f, _)| f == field).map(|(_, e)| e.as_str())
    }

    /// Whether any field shows an error.
    pub fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }

    fn set_error(&mut self, field: Field, message: String) {
        self.errors.retain(|(f, _)| *f != field);
        self.errors.push((field, message));
    }

    fn clear_error(&mut self, field: &Field) {
        self.errors.retain(|(f, _)| f != field);
    }

    /// Drop the error showing at `field` (the Builder's New transition,
    /// cancelled).
    pub fn clear_error_at(&mut self, field: &Field) {
        self.clear_error(field);
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn typed_name(&self) -> &str {
        &self.typed_name
    }

    /// The Name field changed.
    pub fn type_name(&mut self, text: &str) {
        self.typed_name = text.to_string();
        self.clear_error(&Field::Name);
    }

    // -----------------------------------------------------------------------
    // Reading the draft

    /// The agents the Agent picker offers: the project's, or (a project
    /// with no `agents/` directory, where any name goes) those its
    /// workflows name.
    pub fn agents(&self) -> Vec<String> {
        if let Some(known) = self.draft.agents() {
            return known.to_vec();
        }
        let mut names: Vec<String> = self
            .draft
            .workflows()
            .flat_map(|w| w.statuses.iter().filter_map(|s| s.agent.clone()))
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// The catalog statuses the workflow doesn't have (Add status).
    pub fn addable_statuses(&self) -> Vec<ProjectStatus> {
        let w = self.workflow();
        self.draft.statuses().iter().filter(|s| w.status(&s.id).is_none()).cloned().collect()
    }

    /// The status new tasks land in.
    pub fn initial_status(&self) -> Option<&WorkflowStatus> {
        let w = self.workflow();
        w.resolved_initial_status().and_then(|id| w.status(id))
    }

    /// What the workflow's issues hand off: the draft's `produces:`, else
    /// what its transitions say.
    pub fn produces(&self) -> Produces {
        self.workflow().produced()
    }

    /// The note under Produces: the draft has no `produces:` and reads as a
    /// result from its transitions alone, where one more action would change
    /// what the workflow is.
    pub fn produces_note(&self) -> Option<&'static str> {
        let w = self.workflow();
        (w.produces.is_none() && w.inferred_produces() == Produces::Result).then_some(PRODUCES_INFERRED)
    }

    /// The `produces:` key choosing `produces` writes. Changes is the
    /// default, so it needs one only where the workflow would read as a result
    /// without it, or where the file already has it.
    fn produces_key(&self, produces: Produces) -> Option<Produces> {
        let saved = self.base.workflow(&self.name).and_then(|w| w.produces);
        let default = produces == Produces::Changes
            && self.workflow().inferred_produces() == Produces::Changes
            && saved != Some(Produces::Changes);
        (!default).then_some(produces)
    }

    pub fn status(&self, id: &str) -> Option<&WorkflowStatus> {
        self.workflow().status(id)
    }

    pub fn transitions(&self) -> &[Transition] {
        self.workflow().transitions.as_deref().unwrap_or(&[])
    }

    /// Status `id`'s Workspace tags field text.
    pub fn tags_text(&self, id: &str) -> String {
        self.status(id).map(|s| s.tags.join(", ")).unwrap_or_default()
    }

    pub fn params_text(&self) -> String {
        self.workflow().required_params.join(", ")
    }

    pub fn git_form(&self) -> GitForm {
        let git = self.workflow().git.as_ref();
        GitForm {
            base_branch: git.and_then(|g| g.base_branch.clone()).unwrap_or_default(),
            branch: git
                .and_then(|g| g.branch.clone().or_else(|| g.branch_prefix.as_deref().map(prefix_template)))
                .unwrap_or_default(),
            merge_strategy: git.map_or(self.project_git.merge_strategy, |g| g.merge_strategy),
        }
    }

    pub fn review_mode(&self) -> ReviewMode {
        self.review_mode
    }

    pub fn review_form(&self) -> &ReviewForm {
        &self.review_form
    }

    pub fn details_form(&self, index: usize) -> DetailsForm {
        self.transitions().get(index).map(DetailsForm::of).unwrap_or_default()
    }

    /// Whether transition `index` sets anything Details shows.
    pub fn has_details(&self, index: usize) -> bool {
        self.transitions().get(index).is_some_and(|t| DetailsForm::of(t) != DetailsForm::default())
    }

    pub fn script_form(&self, index: usize) -> ScriptForm {
        self.transitions().get(index).map(ScriptForm::of).unwrap_or_default()
    }

    /// Whether transition `index` has a Run script: its Actions row shows
    /// one (last), and the add menu doesn't offer another.
    pub fn has_script(&self, index: usize) -> bool {
        self.transitions().get(index).is_some_and(|t| ScriptForm::of(t) != ScriptForm::default())
    }

    /// The Zen settings picker's choice: `None` inherits the project's,
    /// else what the workflow's `zen:` overrides.
    pub fn zen_override(&self) -> Option<String> {
        let zen = self.workflow().zen.as_ref().filter(|z| !z.is_empty())?;
        let mut parts = Vec::new();
        if zen.checks.is_some() {
            parts.push("checks");
        }
        if zen.ci_timeout.is_some() {
            parts.push("CI timeout");
        }
        if zen.danger_paths.is_some() {
            parts.push("protected paths");
        }
        Some(parts.join(", "))
    }

    /// Why the workflow can't be deleted, known without reading the board.
    pub fn delete_blocked(&self) -> Option<String> {
        if self.base.default_workflow() == self.name {
            Some("The default workflow can’t be deleted. Make another the default first.".into())
        } else if self.base.workflows().count() <= 1 {
            Some("The only workflow can’t be deleted.".into())
        } else {
            None
        }
    }

    /// The name a duplicate gets: `<name>-copy`, then `-copy-2`, … .
    pub fn duplicate_name(&self) -> String {
        let base = format!("{}-copy", self.name);
        let taken = |name: &str| self.base.workflow(name).is_some();
        let mut name = base.clone();
        let mut n = 2;
        while taken(&name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        name
    }

    // -----------------------------------------------------------------------
    // Track in the tracker

    /// The connected tracker's name (`Linear`, `GitHub`), or `None` on a
    /// project with only Shelbi's board: the Track switch doesn't show.
    pub fn tracker(&self) -> Option<&'static str> {
        tracker_title(self.draft.issue_tracker().backend)
    }

    /// The connected tracker's backend, when there is one.
    pub fn tracker_backend(&self) -> Option<IssueTrackerBackend> {
        let backend = self.draft.issue_tracker().backend;
        tracker_title(backend).map(|_| backend)
    }

    /// The draft's `tracked:` setting.
    pub fn tracked(&self) -> bool {
        self.workflow().tracked
    }

    /// The board's open issues, read off the UI thread ([`open_issues`]);
    /// `None` hides the note.
    pub fn set_open_issues(&mut self, open: Option<Vec<OpenIssue>>) {
        self.open = open;
    }

    /// The board's open issues as last read (`None` before the first read).
    pub fn known_issues(&self) -> Option<&[OpenIssue]> {
        self.open.as_deref()
    }

    /// The workflow's open issues that live in the other place than the
    /// draft's setting says: local ones while it's on, tracker ones while it's
    /// off. Empty without a tracker or before the board is read.
    pub fn mismatched(&self) -> Vec<&OpenIssue> {
        let (Some(_), Some(open)) = (self.tracker(), self.open.as_ref()) else {
            return Vec::new();
        };
        let tracked = self.tracked();
        let closed = |status: &str| {
            self.draft
                .status(status)
                .is_some_and(|s| matches!(s.category, StatusCategory::Done | StatusCategory::Archived))
        };
        open.iter()
            .filter(|i| i.workflow == self.name && i.home.is_local() == tracked && !closed(&i.status))
            .collect()
    }

    /// The note under the switch, while any of the workflow's open issues
    /// live in the other place ([`mismatch_note`]).
    pub fn track_note(&self) -> Option<String> {
        let tracker = self.tracker()?;
        let n = self.mismatched().len();
        (n > 0).then(|| mismatch_note(tracker, self.tracked(), n))
    }

    /// The note's button: Move these N issues, or Moving… while one runs.
    /// `None` when the note doesn't show.
    pub fn move_label(&self) -> Option<String> {
        if self.moving {
            return Some(MOVING.to_string());
        }
        self.track_note()?;
        Some(move_button(self.mismatched().len()))
    }

    pub fn moving(&self) -> bool {
        self.moving
    }

    /// What the last bulk move did, until the next one starts.
    pub fn move_note(&self) -> Option<&str> {
        self.move_note.as_deref()
    }

    /// Start Move these N issues: the mismatched issues, to where the draft's
    /// setting says. `None` while one runs or when there's nothing to move.
    /// It never runs without this explicit action: flipping the switch alone
    /// moves nothing (`Plans/tracker-per-workflow.md` [D10]).
    pub fn begin_move(&mut self) -> Option<MoveJob> {
        if self.moving {
            return None;
        }
        let ids: Vec<String> = self.mismatched().iter().map(|i| i.id.clone()).collect();
        if ids.is_empty() {
            return None;
        }
        self.clear_error(&Field::Tracked);
        self.move_note = None;
        self.moving = true;
        Some(MoveJob {
            project: self.base.project().to_string(),
            workflow: self.name.clone(),
            to: if self.tracked() { MoveTo::Tracker } else { MoveTo::Local },
            ids,
        })
    }

    /// A bulk move landed: its note, or its error at the switch. The client
    /// reads the board again ([`EditorState::set_open_issues`]) so the count
    /// follows.
    pub fn moved(&mut self, to: MoveTo, outcome: MoveOutcome) {
        self.moving = false;
        match outcome {
            Ok(report) => {
                let tracker = self.tracker().unwrap_or("the tracker");
                self.move_note = Some(moved_note(tracker, to, &report));
            }
            Err(e) => self.set_error(Field::Tracked, sentence(&e)),
        }
    }

    // -----------------------------------------------------------------------
    // Editing

    /// Make `change` to the draft. A refusal leaves the draft as it was
    /// and shows at the change's field. Returns whether it was made.
    pub fn change(&mut self, change: Change) -> bool {
        let field = change.field();
        self.clear_error(&field);
        self.notice = None;
        match &change {
            Change::ReviewMode(mode) => self.review_mode = *mode,
            Change::Review(form) => self.review_form = form.clone(),
            _ => {}
        }
        match self.apply(&change) {
            Ok(next) => {
                self.draft = next;
                self.draft_dirty = self.draft.is_dirty();
                true
            }
            Err(e) => {
                self.set_error(field, e);
                false
            }
        }
    }

    fn apply(&self, change: &Change) -> Result<WorkflowConfig, String> {
        let (c, w) = (&self.draft, self.name.as_str());
        let made = match change {
            Change::Description(text) => c.set_description(w, Some(text)),
            Change::InitialStatus(id) => c.set_initial_status(w, Some(id)),
            Change::Produces(produces) => c.set_produces(w, self.produces_key(*produces)),
            Change::AddStatus(id) => c.add_workflow_status(w, id, None),
            Change::RemoveStatus(id) => c.remove_workflow_status(w, id),
            Change::MoveStatus { id, index } => c.move_workflow_status(w, id, *index),
            Change::Owner { id, owner } => c.set_status_owner(w, id, *owner),
            Change::Agent { id, agent } => c.set_status_agent(w, id, agent.as_deref()),
            Change::Tags { id, text } => c.set_status_tags(w, id, &split_list(text)),
            Change::AddTransition => {
                let t = self.next_transition().ok_or("Every pair of statuses already has a transition.")?;
                c.add_transition(w, t)
            }
            Change::InsertTransition(t) => c.add_transition(w, t.clone()),
            Change::RemoveTransition(index) => c.delete_transition(w, *index),
            Change::From { index, status } => return self.edit_transition(*index, |t| t.from = status.clone()),
            Change::To { index, status } => return self.edit_transition(*index, |t| t.to = status.clone()),
            Change::AddAction { index, action } => return self.edit_transition(*index, |t| t.actions.push(*action)),
            Change::SetAction { index, slot, action } => {
                return self.edit_transition(*index, |t| {
                    if let Some(a) = t.actions.get_mut(*slot) {
                        *a = *action;
                    }
                })
            }
            Change::RemoveAction { index, slot } => {
                return self.edit_transition(*index, |t| {
                    if *slot < t.actions.len() {
                        t.actions.remove(*slot);
                    }
                })
            }
            Change::MoveAction { index, slot, to } => {
                return self.edit_transition(*index, |t| {
                    if *slot < t.actions.len() && *to < t.actions.len() {
                        let a = t.actions.remove(*slot);
                        t.actions.insert(*to, a);
                    }
                })
            }
            Change::Details { index, form } => {
                let t = self.transitions().get(*index).ok_or("No such transition.")?;
                c.update_transition(w, *index, form.apply(t))
            }
            Change::Script { index, form } => {
                let t = self.transitions().get(*index).ok_or("No such transition.")?;
                let t = form.apply(t)?;
                c.update_transition(w, *index, t)
            }
            Change::RemoveScript(index) => {
                return self.edit_transition(*index, |t| {
                    t.run.clear();
                    t.ready = None;
                    t.ready_timeout = None;
                })
            }
            Change::Git(form) => c.set_git(w, self.git_from(form)),
            Change::ReviewMode(_) | Change::Review(_) => {
                let recipe = match self.review_mode {
                    ReviewMode::DiffOnly => None,
                    ReviewMode::Serve => self.review_form.recipe(),
                };
                c.set_review(w, recipe)
            }
            Change::RequiredParams(text) => c.set_required_params(w, split_list(text)),
            Change::InheritZen => c.update_workflow(w, |wf| wf.zen = None),
            Change::Tracked(tracked) => c.set_tracked(w, *tracked),
            Change::SetDefault => c.set_default_workflow(w),
        };
        made.map_err(|e| message(&e))
    }

    /// The draft with transition `index` edited.
    fn edit_transition(&self, index: usize, edit: impl FnOnce(&mut Transition)) -> Result<WorkflowConfig, String> {
        let mut t = self.transitions().get(index).ok_or("No such transition.")?.clone();
        edit(&mut t);
        self.draft.update_transition(&self.name, index, t).map_err(|e| message(&e))
    }

    /// A transition for Add transition: the first pair of neighboring
    /// statuses without one, else the first pair of any.
    fn next_transition(&self) -> Option<Transition> {
        let w = self.workflow();
        let ids: Vec<&str> = w.statuses.iter().map(|s| s.id.as_str()).collect();
        let taken = |from: &str, to: &str| self.transitions().iter().any(|t| t.from == from && t.to == to);
        let neighbors = ids.windows(2).map(|p| (p[0], p[1]));
        let any = ids.iter().flat_map(|&a| ids.iter().filter(move |&&b| b != a).map(move |&b| (a, b)));
        let (from, to) = neighbors.chain(any).find(|(a, b)| !taken(a, b))?;
        Some(Transition {
            from: from.to_string(),
            to: to.to_string(),
            actions: Vec::new(),
            target: None,
            run: Vec::new(),
            ready: None,
            ready_timeout: None,
            url: None,
        })
    }

    /// The `git:` block the Git fields make: none when they're empty and
    /// the strategy is the project's.
    fn git_from(&self, form: &GitForm) -> Option<GitConfig> {
        let prefix = self.workflow().git.as_ref().and_then(|g| g.branch_prefix.clone());
        let (branch, branch_prefix) = match non_empty(&form.branch) {
            None => (None, None),
            Some(t) => match prefix {
                Some(p) if t == prefix_template(&p) => (None, Some(p)),
                _ => (Some(t), None),
            },
        };
        let git = GitConfig {
            base_branch: non_empty(&form.base_branch),
            branch,
            branch_prefix,
            merge_strategy: form.merge_strategy,
            // A workflow can't say where the repository lives; the project does.
            host: None,
        };
        let inherits = git.base_branch.is_none()
            && git.branch.is_none()
            && git.branch_prefix.is_none()
            && git.merge_strategy == self.project_git.merge_strategy;
        (!inherits).then_some(git)
    }

    // -----------------------------------------------------------------------
    // Save, Discard, leaving

    /// Start a save: apply `texts` (what the text fields hold, each made
    /// only if it differs from the draft), then hand back the save to run.
    /// `None` when there's nothing to save, one is running, or a field's
    /// text was refused (its error shows).
    pub fn begin_save(&mut self, texts: Vec<Change>) -> Option<SaveJob> {
        if self.busy {
            return None;
        }
        self.clear_error(&Field::Save);
        let mut refused = false;
        for change in texts {
            if self.differs(&change) && !self.change(change) {
                refused = true;
            }
        }
        if self.review_pending() {
            self.set_error(
                Field::Review,
                "Enter the command that starts the server, or choose Diff only.".into(),
            );
            refused = true;
        }
        let typed = self.typed_name.trim().to_string();
        if refused || !self.is_dirty() {
            self.guard.forget_save();
            return None;
        }
        self.busy = true;
        Some(SaveJob {
            config: self.draft.clone(),
            name: self.name.clone(),
            rename: (typed != self.name).then_some(typed),
        })
    }

    /// The text fields' values from the draft, with transition `details`'s
    /// Details and transition `script`'s Run script open: what a client puts
    /// in its fields when it shows the draft (and again after a save, a
    /// discard or a reload).
    pub fn text_form(&self, details: Option<usize>, script: Option<usize>) -> TextForm {
        let w = self.workflow();
        let git = self.git_form();
        TextForm {
            description: w.description.clone().unwrap_or_default(),
            base_branch: git.base_branch,
            branch: git.branch,
            params: self.params_text(),
            review: self.review_form.clone(),
            tags: w.statuses.iter().map(|s| (s.id.clone(), self.tags_text(&s.id))).collect(),
            details: details.filter(|i| *i < self.transitions().len()).map(|i| (i, self.details_form(i))),
            script: script.filter(|i| *i < self.transitions().len()).map(|i| (i, self.script_form(i))),
        }
    }

    /// `form`'s fields as changes, for Save ([`EditorState::begin_save`]
    /// makes those that differ from the draft). A status `form` has no
    /// tags for (removed meanwhile) is skipped.
    pub fn text_changes(&self, form: &TextForm) -> Vec<Change> {
        let mut out = vec![
            Change::Description(form.description.clone()),
            Change::Git(GitForm {
                base_branch: form.base_branch.clone(),
                branch: form.branch.clone(),
                merge_strategy: self.git_form().merge_strategy,
            }),
            Change::RequiredParams(form.params.clone()),
            Change::Review(form.review.clone()),
        ];
        for (id, text) in &form.tags {
            if self.status(id).is_some() {
                out.push(Change::Tags { id: id.clone(), text: text.clone() });
            }
        }
        if let Some((index, details)) = &form.details {
            out.push(Change::Details { index: *index, form: details.clone() });
        }
        if let Some((index, script)) = &form.script {
            out.push(Change::Script { index: *index, form: script.clone() });
        }
        out
    }

    /// A text field changed: make each of `form`'s changes that differs
    /// from the draft (none does when the client itself filled the field).
    /// A refused one shows its error at its field; the client keeps the
    /// text as typed. One field can depend on another (a `{{placeholder}}`
    /// in the base branch needs it among the required task fields), so a
    /// refused field is tried again once another went in.
    pub fn type_texts(&mut self, form: &TextForm) {
        let mut pending: Vec<Change> = self.text_changes(form).into_iter().filter(|c| self.differs(c)).collect();
        while !pending.is_empty() {
            let before = pending.len();
            pending.retain(|c| !self.change(c.clone()));
            if pending.len() == before {
                break;
            }
        }
    }

    /// Whether a text field's change would change the draft.
    pub fn differs(&self, change: &Change) -> bool {
        let w = self.workflow();
        match change {
            Change::Description(text) => w.description.as_deref().unwrap_or("") != text.trim(),
            Change::Tags { id, text } => self.status(id).is_some_and(|s| s.tags != split_list(text)),
            Change::Details { index, form } => self.transitions().get(*index).is_some_and(|t| form.apply(t) != *t),
            // A refused script differs: making it shows why.
            Change::Script { index, form } => self.transitions().get(*index).is_some_and(|t| form.apply(t).as_ref() != Ok(t)),
            Change::Git(form) => self.git_form() != *form,
            Change::Review(form) => self.review_form != *form,
            Change::RequiredParams(text) => w.required_params != split_list(text),
            _ => true,
        }
    }

    /// A save landed: take its model (the draft and the loaded model are
    /// now the files), or show its error. Hands back what to do next, if
    /// the leave prompt's Save started it.
    pub fn saved(&mut self, outcome: SaveOutcome) -> Option<Leave> {
        self.busy = false;
        match outcome {
            Ok((saved, name)) => {
                let dropped: Vec<String> = saved
                    .dropped_comments
                    .iter()
                    .flat_map(|(path, lines)| {
                        let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                        lines.iter().map(move |l| format!("{file}: {}", l.trim()))
                    })
                    .collect();
                let then = self.guard.saved(true);
                self.reset(saved.config, &name);
                if !dropped.is_empty() {
                    self.notice = Some(format!("The save dropped these comments: {}", dropped.join("; ")));
                }
                then
            }
            Err((field, e)) => {
                self.stale = e.starts_with("Changed on ");
                self.set_error(field, e);
                self.guard.forget_save();
                None
            }
        }
    }

    /// Edit `name` of `config` from here on, as loaded.
    fn reset(&mut self, config: WorkflowConfig, name: &str) {
        let mode = self.mode;
        let git = std::mem::take(&mut self.project_git);
        let open = self.open.take();
        let (moving, move_note) = (self.moving, self.move_note.take());
        *self = EditorState::new(config, name);
        self.mode = mode;
        self.project_git = git;
        self.open = open;
        self.moving = moving;
        self.move_note = move_note;
    }

    /// Put the loaded model back. Returns whether the files must be read
    /// again (they changed under the last save): [`EditorState::reloaded`].
    pub fn discard(&mut self) -> bool {
        let stale = self.stale;
        let base = self.base.clone();
        let name = self.name.clone();
        self.reset(base, &name);
        stale
    }

    /// The files, read again after a discard. `false` when the workflow is
    /// gone from them.
    pub fn reloaded(&mut self, config: WorkflowConfig) -> bool {
        if config.workflow(&self.name).is_none() {
            return false;
        }
        let name = self.name.clone();
        self.reset(config, &name);
        true
    }

    /// Ask to leave for `then`: `Some(then)` to go now, or `None` while the
    /// prompt asks to save or discard the unsaved edits first.
    pub fn leave(&mut self, then: Leave) -> Option<Leave> {
        let dirty = self.is_dirty();
        self.guard.leave(then, dirty)
    }

    pub fn prompt(&self) -> Option<Leave> {
        self.guard.prompt().copied()
    }

    pub fn cancel_prompt(&mut self) {
        self.guard.cancel();
    }

    /// The prompt's Discard: drop the edits and go.
    pub fn discard_and_leave(&mut self) -> Option<Leave> {
        let then = self.guard.discard();
        self.discard();
        then
    }

    /// The prompt's Save: save, then go once it lands ([`EditorState::saved`]).
    pub fn save_and_leave(&mut self, texts: Vec<Change>) -> Option<SaveJob> {
        self.guard.save();
        self.begin_save(texts)
    }

    /// Start a duplicate or a delete (on the model as saved). `None` while
    /// one is running.
    pub fn begin_job(&mut self) -> Option<WorkflowConfig> {
        if self.busy {
            return None;
        }
        self.clear_error(&Field::Save);
        self.busy = true;
        Some(self.base.clone())
    }

    /// A duplicate or a delete failed.
    pub fn job_failed(&mut self, e: String) {
        self.busy = false;
        self.set_error(Field::Save, e);
    }

    /// Edit YAML couldn't open the file.
    pub fn open_failed(&mut self, e: String) {
        self.set_error(Field::Save, e);
    }
}

/// `text`'s items: split on commas and white space.
pub fn split_list(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn non_empty(text: &str) -> Option<String> {
    let t = text.trim();
    (!t.is_empty()).then(|| t.to_string())
}
