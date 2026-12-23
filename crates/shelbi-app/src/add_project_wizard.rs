//! The Add Project wizard's state machine (`dt-add-project-wizard`).
//!
//! The desktop app adds a project through a small wizard over the steps
//! every front end shares ([`crate::new_project::Step`]): screen 01 picks
//! the project's folder (the name is the folder's), asking in a plain folder
//! whether to initialize Git or use it without ([`GitSetup`]; without Git
//! there's no Issues screen), and offering to pick up a committed config
//! (which creates the project from there); the Agent defaults screen ([`Screen::Defaults`])
//! picks the runner and model the project's agents use by default (the
//! shared [`HarnessPicker`], the detected install preselected); the Issues
//! screen ([`Screen::Issues`]) picks where the board lives with the screens
//! of Connect to an issue tracker ([`TrackerFlow::for_new_project`]: the
//! chooser with a File system row, Add API key or Sign in to GitHub, Choose
//! your project with its preflight, and the agent rules), whose reads the
//! host runs from [`Wizard::flow_due`]; and screen 02
//! picks where its settings live ([`ConfigMode`], the folder's
//! recommendation preselected and explained). Create Project then hands the
//! host one [`CreateRequest`] for
//! `shelbi_orchestrator::project_create::create_project`, the engine `shelbi
//! init` and the TUI's form use, and screen 03 ([`Screen::Creating`]) shows
//! the engine's progress as a checklist of [`Stage`]s, from the stage events
//! the host forwards ([`Wizard::stage_started`], [`Wizard::stage_finished`],
//! [`Wizard::stage_failed`]). A failure keeps the checked rows and offers
//! Try Again, which asks for the same project as an [`Attempt::Retry`]. Once
//! it's created the wizard moves on to screen 04 ([`Screen::Created`]) with
//! the new project's identity and the workflows it was created with
//! ([`Wizard::created_workflows`]), and waits there for Okay before the host opens
//! it. Opening is a step of its own ([`Wizard::opening`]): a failure there
//! ([`Wizard::open_failed`]) keeps screen 04 and its Okay retries the open,
//! never the creation.
//!
//! The wizard never touches the filesystem. What the chosen folder is (a
//! repo, a worktree, missing, already a project) takes disk and git, so the
//! wizard only says which text a check is due for ([`Wizard::check_due`]);
//! the host runs it off the UI thread and hands the answer back with
//! [`Wizard::finish_check`], which drops an answer for text that has since
//! changed. Continue waits for an answer for the current text. Continue with
//! Git to be initialized reads the files its first commit would hold the same
//! way ([`Wizard::first_commit_due`], [`Wizard::first_commit_answer`]), and
//! stays on screen 01 while there's something to agree to
//! ([`crate::first_commit`]).
//!
//! Keys arrive as [`KeyChord`]s; the path and name fields' own editing
//! (caret, selection, paste) is the toolkit's text input, which reports the
//! new text with [`Wizard::set_path`] / [`Wizard::set_name`].

use std::path::{Path, PathBuf};

use shelbi_core::{ConfigMode, RunnerKind, StatusCategory, Workflow};
use shelbi_state::keymap::{Key, KeyChord, Mods};
use shelbi_state::orchestrator_setup::RunnerSetupError;

pub use crate::harness_picker::HarnessPicker;
pub use crate::new_project::{folder_name, Facts, FolderCheck, GitSetup, PickUp, Problem, Repo, Tone, Tracker};
use crate::first_commit::{CommitGate, FileCount, FirstCommit};
use crate::github_setup::GithubAnswer;
use crate::linear_setup::LinearAnswer;
use crate::new_project::NewProject;
use crate::tracker_connect::flow::{CardState, FlowRequest, Step as FlowStep, TrackerFlow, NEW_PROJECT_RULES};

/// The title and the line under it, per screen.
pub const FOLDER_TITLE: &str = "Add project";
pub const FOLDER_INTRO: &str =
    "Select the folder that contains the project you want to work on with Shelbi.";
/// The Agent defaults screen (Figma "02 · Agent defaults" 2720:33054).
pub const DEFAULTS_TITLE: &str = "Agent defaults";
pub const DEFAULTS_INTRO: &str = "Choose the provider and model that agents should use by default.";
pub const HARNESS_LABEL: &str = "Default Harness";
pub const MODEL_LABEL: &str = "Default model";
/// The helper under both pickers (the frame's, also the orchestrator
/// onboarding's).
pub const FIELD_HELP: &str = crate::onboarding::FIELD_HELP;
pub const SETTINGS_TITLE: &str = "Where should settings live?";
pub const SETTINGS_INTRO: &str =
    "Choose how Shelbi stores settings, agent instructions, and workflows for this project.";
pub const CREATING_TITLE: &str = "Setting your project up for Shelbi";
pub const CREATED_TITLE: &str = "You’re all set!";
/// Screen 04's line for a new project, and for a picked-up one, which has one
/// workflow fewer ([`Wizard::created_workflows`]).
pub const CREATED_INTRO: &str =
    "Three workflows have been added to your project. Workflows control how work gets done with Shelbi.";
pub const PICKED_UP_INTRO: &str =
    "Two workflows have been added to your project. Workflows control how work gets done with Shelbi.";
/// Screen 03's button after a failure.
pub const RETRY_LABEL: &str = "Try Again";
/// Screen 04's button.
pub const OKAY_LABEL: &str = "Okay";
/// Screen 04's footer note.
pub const WORKFLOWS_NOTE: &str = "You can change workflows at any time in Workspace Settings.";

/// Screen 04's line under each shipped workflow's name.
pub const TASK_SUMMARY: &str =
    "Work on a feature or fix, review the result, then merge it into your project.";
pub const SUBTASK_SUMMARY: &str =
    "Break a task into smaller pieces. Completed work merges into its parent task.";
pub const RESEARCH_SUMMARY: &str =
    "Answer a question or write a plan. You review a written result, with nothing to merge.";
/// The same three for a project without Git, where nothing merges: an issue's
/// changes are in the folder as soon as they're made.
pub const TASK_IN_FOLDER_SUMMARY: &str =
    "Work on a feature or fix, then review changes already made in your folder.";
pub const SUBTASK_IN_FOLDER_SUMMARY: &str =
    "Break a task into smaller pieces. Completed work is already in your folder.";
pub const RESEARCH_IN_FOLDER_SUMMARY: &str =
    "Answer a question or write a plan. You review a written result.";

/// Screen 01's box before a folder is chosen.
pub const CHOOSE_PROMPT: &str = "Choose your local project folder.";

/// The two settings cards: title and description.
pub const IN_REPO_TITLE: &str = "In the project";
pub const IN_REPO_BODY: &str =
    "Keep settings with your code and share them with your team through Git.";
pub const GLOBAL_TITLE: &str = "Outside the project";
pub const GLOBAL_BODY: &str = if cfg!(target_os = "macos") {
    "Keep settings personal to you on this Mac, separate from your repository."
} else {
    "Keep settings personal to you on this computer, separate from your repository."
};
/// The same two for a project without Git.
pub const IN_FOLDER_BODY: &str = "Keep settings in this folder, next to your files.";
pub const OUTSIDE_FOLDER_BODY: &str = if cfg!(target_os = "macos") {
    "Keep settings personal to you on this Mac, separate from your files."
} else {
    "Keep settings personal to you on this computer, separate from your files."
};

/// The description on `mode`'s card, for a project set up with `git`.
pub fn mode_body(mode: ConfigMode, git: GitSetup) -> &'static str {
    match (mode, git) {
        (ConfigMode::InRepo, GitSetup::Without) => IN_FOLDER_BODY,
        (ConfigMode::Global, GitSetup::Without) => OUTSIDE_FOLDER_BODY,
        (ConfigMode::InRepo, GitSetup::Existing | GitSetup::Initialize) => IN_REPO_BODY,
        (ConfigMode::Global, GitSetup::Existing | GitSetup::Initialize) => GLOBAL_BODY,
    }
}

/// Where the wizard was opened from, which decides screen 01's Back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// No project exists yet: the app opened on the wizard. Nothing comes
    /// before screen 01, so its Back is disabled (closing the window quits).
    FirstLaunch,
    /// Opened from a project window: screen 01's Back closes the wizard,
    /// leaving that window as it was.
    Workspace,
}

/// The wizard's screens (the Figma frames 01, Agent defaults, 02 and 03,
/// then the created project).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Folder,
    /// The agents' default runner and model.
    Defaults,
    /// Where the board lives.
    Issues,
    Settings,
    /// 03: the creation's checklist.
    Creating,
    /// 04: the project exists, with the workflows it was created with; Okay
    /// opens it ([`Action::Open`]).
    Created,
}

impl Screen {
    /// The shared step this screen is (the creation has no footer step).
    pub fn step(self) -> crate::new_project::Step {
        use crate::new_project::Step;
        match self {
            Screen::Folder => Step::Folder,
            Screen::Defaults => Step::Agents,
            Screen::Issues => Step::Issues,
            Screen::Settings | Screen::Creating | Screen::Created => Step::Settings,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Screen::Folder => FOLDER_TITLE,
            Screen::Defaults => DEFAULTS_TITLE,
            Screen::Issues => crate::new_project::ISSUES_TITLE,
            Screen::Settings => SETTINGS_TITLE,
            Screen::Creating => CREATING_TITLE,
            Screen::Created => CREATED_TITLE,
        }
    }
}

/// Screen 03's rows: the creation engine's stages
/// (`project_create::ScaffoldStage`), in the order they run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stage {
    /// The registration, config and workspace settings.
    Config,
    /// The default agents.
    Agents,
    /// The Task and Subtask workflows and statuses, and the rest of the
    /// scaffold.
    Workflows,
}

impl Stage {
    pub const ALL: [Stage; 3] = [Stage::Config, Stage::Agents, Stage::Workflows];

    /// The row's label.
    pub fn label(self) -> &'static str {
        match self {
            Stage::Config => "Writing Shelbi config",
            Stage::Agents => "Creating agents",
            Stage::Workflows => "Adding workflows",
        }
    }
}

/// How a checklist row shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowState {
    /// Not started: a muted circle and label.
    Pending,
    /// Running (one at most): the spinner and an emphasized label.
    Active,
    /// Succeeded: a green check.
    Done,
    /// Where the creation stopped.
    Failed,
}

/// The created project, as the creation engine reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    /// Its id (the settings folder's name).
    pub slug: String,
    /// The name it was created with.
    pub name: String,
    /// What the engine warned about while creating it (the commit guard's
    /// disclosure, a hook left alone), in order.
    pub warnings: Vec<String>,
}

/// One of screen 04's workflow cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowOverview {
    /// The workflow's id (`task`).
    pub name: String,
    /// Its name as the card shows it (`Task`).
    pub title: String,
    /// A new project's `default_workflow`: the card's Default badge.
    pub default: bool,
    pub summary: String,
    /// The statuses a task moves through, in order (Canceled, the way out,
    /// isn't one of them).
    pub statuses: Vec<OverviewStatus>,
}

/// A status in a [`WorkflowOverview`]'s sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewStatus {
    pub id: String,
    /// The status's name in the screen's sentence case (`To do`).
    pub label: String,
    /// Which status icon and color it takes.
    pub category: StatusCategory,
}

/// The workflows a project starts with, as screen 04 shows them: the shipped
/// Task, Subtask and, in a new project (not one `picked_up`, whose workflows
/// are its own), Research. These are the definitions the scaffolder writes
/// (`shelbi_core::task_workflow`, `subtask_workflow`, `research_workflow`),
/// their statuses named from the shipped `statuses.yaml`
/// (`default_project_statuses`), and Task marked as the default (the project's
/// `default_workflow`). `no_git` picks the summaries for a project without Git.
fn created_workflows(picked_up: bool, no_git: bool) -> Vec<WorkflowOverview> {
    let catalog = shelbi_core::default_project_statuses();
    let research = (!picked_up).then(shelbi_core::research_workflow);
    [shelbi_core::task_workflow(), shelbi_core::subtask_workflow()]
        .into_iter()
        .chain(research)
        .map(|wf| {
            let wf = wf.clone().resolve_against(&catalog).unwrap_or(wf);
            overview(&wf, no_git)
        })
        .collect()
}

fn overview(wf: &Workflow, no_git: bool) -> WorkflowOverview {
    let summary = match (wf.name.as_str(), no_git) {
        (shelbi_core::TASK_WORKFLOW_NAME, false) => TASK_SUMMARY.to_string(),
        (shelbi_core::TASK_WORKFLOW_NAME, true) => TASK_IN_FOLDER_SUMMARY.to_string(),
        (shelbi_core::SUBTASK_WORKFLOW_NAME, false) => SUBTASK_SUMMARY.to_string(),
        (shelbi_core::SUBTASK_WORKFLOW_NAME, true) => SUBTASK_IN_FOLDER_SUMMARY.to_string(),
        (shelbi_core::RESEARCH_WORKFLOW_NAME, false) => RESEARCH_SUMMARY.to_string(),
        (shelbi_core::RESEARCH_WORKFLOW_NAME, true) => RESEARCH_IN_FOLDER_SUMMARY.to_string(),
        _ => wf.description.clone().unwrap_or_default(),
    };
    WorkflowOverview {
        name: wf.name.clone(),
        title: capitalized(&wf.name),
        default: wf.name == shelbi_core::TASK_WORKFLOW_NAME,
        summary,
        statuses: wf
            .statuses
            .iter()
            .filter(|s| s.category != StatusCategory::Archived)
            .map(|s| OverviewStatus {
                id: s.id.clone(),
                label: status_label(&s.name),
                category: s.category,
            })
            .collect(),
    }
}

/// A status's name in sentence case: the stock `Todo` and `In Progress`
/// read `To do` and `In progress` (as the board's headers read `TO DO`),
/// any other name as it is.
pub fn status_label(name: &str) -> String {
    match name {
        "Todo" => "To do".to_string(),
        "In Progress" | "InProgress" => "In progress".to_string(),
        other => other.to_string(),
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The text a check is for: the path field, and the typed name if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckKey {
    pub path: String,
    pub name: Option<String>,
}

/// The focusable controls, each screen's in Tab order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// Screen 01's path field (shown once a folder is chosen).
    Path,
    Browse,
    /// Screen 01's name field (shown when the folder's name clashes).
    Name,
    /// The Agent defaults screen's pickers.
    Harness,
    Model,
    /// Screen 01's choice in a plain folder: initialize Git, or do without.
    Git(GitSetup),
    /// Screen 01's offer to pick up the committed config.
    PickUp,
    /// Screen 01's agreement to commit the files it lists.
    CommitAnyway,
    /// The Issues chooser's rows' buttons (Connect, or File system's Use).
    Tracker(Tracker),
    /// Screen 02's cards.
    Card(ConfigMode),
    Back,
    /// Continue, or Create Project.
    Primary,
}

/// What the host should do after a key or a click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Stay,
    /// Open the native folder picker; its answer goes to
    /// [`Wizard::folder_picked`].
    Browse,
    /// Open (or close) a picker's menu ([`Focus::Harness`] or
    /// [`Focus::Model`]); its choice goes to [`Wizard::select_runner`] /
    /// [`Wizard::select_model`].
    Menu(Focus),
    /// Close the wizard (before Create Project, nothing was written).
    Close,
    /// Run the creation engine for this request (once per press: a running
    /// creation takes no second one).
    Create(Box<CreateRequest>),
    /// Open the created project (its Orchestrator), then close the wizard.
    /// The host answers a failure with [`Wizard::open_failed`].
    Open(Created),
}

/// Which run of one request a [`CreateRequest`] is
/// (`project_create::Attempt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempt {
    New,
    /// Try Again after a failure: finish the same project.
    Retry,
}

/// What Create Project hands the creation engine: every step's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateRequest {
    pub plan: NewProject,
    pub attempt: Attempt,
}

/// Screen 03's state: which stages finished, which is running, where it
/// stopped.
#[derive(Debug, Clone, Default)]
struct Progress {
    /// The request being (or last) created; Try Again repeats it.
    request: Option<CreateRequest>,
    /// The engine is working on it.
    running: bool,
    done: Vec<Stage>,
    active: Option<Stage>,
    /// The stage that failed and why.
    failed: Option<(Stage, String)>,
    warnings: Vec<String>,
}

/// The wizard's values and where it is.
#[derive(Debug, Clone)]
pub struct Wizard {
    origin: Origin,
    screen: Screen,
    focus: Focus,
    /// The path field's text, as shown (`~/…` under the home folder).
    path: String,
    /// A folder was chosen (screen 01 shows the field rather than the
    /// prompt from then on, even if the field is cleared).
    chosen: bool,
    /// The name typed after a clash; `None` uses the folder's name.
    name: Option<String>,
    mode: ConfigMode,
    /// The Agent defaults screen's choice.
    picker: HarnessPicker,
    /// Why the Agent defaults screen's Continue was refused.
    defaults_error: Option<String>,
    /// The latest check, and the text it was for.
    check: Option<(CheckKey, FolderCheck)>,
    /// The text a check is running for.
    in_flight: Option<CheckKey>,
    progress: Progress,
    created: Option<Created>,
    /// Okay was pressed and the host is opening the project.
    opening: bool,
    /// Why the last open failed (Okay tries again).
    open_error: Option<String>,
    home: Option<PathBuf>,
    /// Screen 01's choice for a plain folder, and its offer.
    git: GitSetup,
    pick_up: bool,
    /// How many files initializing Git would commit.
    count: FileCount,
    /// Screen 01's look at the first commit, when Git is to be initialized.
    commit: CommitGate,
    /// The Issues screen: Connect to an issue tracker's screens, for a
    /// project that doesn't exist yet.
    flow: TrackerFlow,
    /// The folder whose defaults the later screens were seeded with, and
    /// the screens the user changed since (a new folder leaves those alone).
    seeded: Option<PathBuf>,
    chose_runner: bool,
    chose_issues: bool,
    chose_mode: bool,
}

impl Wizard {
    /// A fresh wizard: no folder, settings outside the project (the form's
    /// default before it). `home` abbreviates a picked folder to `~/…`.
    pub fn new(origin: Origin, home: Option<PathBuf>) -> Self {
        Self {
            origin,
            screen: Screen::Folder,
            focus: Focus::Browse,
            path: String::new(),
            chosen: false,
            name: None,
            mode: ConfigMode::Global,
            picker: HarnessPicker::default(),
            defaults_error: None,
            check: None,
            in_flight: None,
            progress: Progress::default(),
            created: None,
            opening: false,
            open_error: None,
            home,
            git: GitSetup::Initialize,
            pick_up: true,
            count: FileCount::default(),
            commit: CommitGate::default(),
            flow: TrackerFlow::for_new_project(None, NEW_PROJECT_RULES),
            seeded: None,
            chose_runner: false,
            chose_issues: false,
            chose_mode: false,
        }
    }

    pub fn origin(&self) -> Origin {
        self.origin
    }

    pub fn screen(&self) -> Screen {
        self.screen
    }

    pub fn focus(&self) -> Focus {
        self.focus
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn chosen(&self) -> bool {
        self.chosen
    }

    /// The clash field's text, while it shows.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn mode(&self) -> ConfigMode {
        self.mode
    }

    /// The Agent defaults screen's choice (Claude Code on its default model
    /// until changed).
    pub fn picker(&self) -> &HarnessPicker {
        &self.picker
    }

    /// The Agent defaults screen's line under Default model in place of its
    /// helper: why it's disabled.
    pub fn model_note(&self) -> Option<String> {
        (!self.picker.takes_model()).then(|| crate::harness_picker::no_model_note(self.picker.runner()))
    }

    /// Why the Agent defaults screen's Continue was refused.
    pub fn defaults_error(&self) -> Option<&str> {
        self.defaults_error.as_deref()
    }

    /// Choose the default runner (a Harness row). Its model starts on the
    /// runner's default.
    pub fn select_runner(&mut self, kind: RunnerKind) {
        if self.screen == Screen::Defaults {
            self.chose_runner = true;
            self.picker.set_runner(kind, None);
            self.defaults_error = None;
            self.settle_focus();
        }
    }

    /// Choose the default model (a Default model row, or a typed name;
    /// `None` and blank are the runner's default).
    pub fn select_model(&mut self, model: Option<&str>) {
        if self.screen == Screen::Defaults {
            self.picker.set_model(model);
            self.defaults_error = None;
        }
    }

    /// ← → / ↑ ↓ on a focused picker: its previous or next choice, in place.
    fn step_choice(&mut self, picker: Focus, forward: bool) {
        match picker {
            Focus::Harness => {
                let rows = self.picker.harnesses();
                let at = rows.iter().position(|h| h.selected).unwrap_or(0);
                let next = if forward { (at + 1).min(rows.len() - 1) } else { at.saturating_sub(1) };
                self.select_runner(rows[next].kind);
            }
            Focus::Model => {
                let rows = self.picker.models();
                if rows.is_empty() {
                    return;
                }
                let at = rows.iter().position(|o| o.selected).unwrap_or(0);
                let next = if forward { (at + 1).min(rows.len() - 1) } else { at.saturating_sub(1) };
                let model = rows[next].model.clone();
                self.select_model(model.as_deref());
            }
            _ => {}
        }
    }

    /// Screen 03: how `stage`'s row shows.
    pub fn row(&self, stage: Stage) -> RowState {
        let p = &self.progress;
        if p.failed.as_ref().is_some_and(|(s, _)| *s == stage) {
            RowState::Failed
        } else if p.active == Some(stage) {
            RowState::Active
        } else if p.done.contains(&stage) {
            RowState::Done
        } else {
            RowState::Pending
        }
    }

    /// The creation engine is working.
    pub fn running(&self) -> bool {
        self.progress.running
    }

    /// Screen 03 after a failure: the stage it stopped in and why.
    pub fn failure(&self) -> Option<(Stage, &str)> {
        self.progress.failed.as_ref().map(|(s, m)| (*s, m.as_str()))
    }

    /// What the engine warned about during this creation.
    pub fn warnings(&self) -> &[String] {
        &self.progress.warnings
    }

    /// The project, once created.
    pub fn created(&self) -> Option<&Created> {
        self.created.as_ref()
    }

    /// Screen 04: Okay was pressed and the host is opening the project.
    pub fn opening(&self) -> bool {
        self.opening
    }

    /// Screen 04: why opening the project failed.
    pub fn open_error(&self) -> Option<&str> {
        self.open_error.as_deref()
    }

    /// The host couldn't open the created project: screen 04 stays, with
    /// `message`, and Okay opens it again (the project isn't created again).
    pub fn open_failed(&mut self, message: impl Into<String>) {
        if self.screen == Screen::Created && self.opening {
            self.opening = false;
            self.open_error = Some(message.into());
            self.focus = Focus::Primary;
        }
    }

    /// The text the next check is for.
    pub fn key(&self) -> CheckKey {
        CheckKey {
            path: self.path.trim().to_string(),
            name: self.name.as_ref().map(|n| n.trim().to_string()),
        }
    }

    /// The check for the current text, once it has landed.
    pub fn check(&self) -> Option<&FolderCheck> {
        self.check.as_ref().filter(|(k, _)| *k == self.key()).map(|(_, c)| c)
    }

    /// A check is due or running for the current text.
    pub fn checking(&self) -> bool {
        self.chosen && self.check().is_none()
    }

    /// The text a check is due for: `Some` when a folder is chosen, the
    /// current text has no answer, and none is running for it. The host
    /// calls [`Self::begin_check`], runs it, then [`Self::finish_check`].
    pub fn check_due(&self) -> Option<CheckKey> {
        if !self.chosen || self.check().is_some() {
            return None;
        }
        let key = self.key();
        (self.in_flight.as_ref() != Some(&key)).then_some(key)
    }

    pub fn begin_check(&mut self, key: CheckKey) {
        self.in_flight = Some(key);
    }

    /// A check landed. An answer for text that has since changed is
    /// dropped (the host asks [`Self::check_due`] again). A clash opens the
    /// name field, seeded with the folder's name.
    pub fn finish_check(&mut self, key: CheckKey, check: FolderCheck) {
        if self.in_flight.as_ref() == Some(&key) {
            self.in_flight = None;
        }
        if key != self.key() {
            return;
        }
        self.seed(&check);
        if self.name.is_none() && check.wants_name() {
            let seed = check
                .name
                .clone()
                .or_else(|| folder_name(&check.path))
                .unwrap_or_default();
            self.name = Some(seed);
            // The seeded name is the same text the check was for, so this
            // answer stands for it.
            let key = self.key();
            self.check = Some((key, check));
            return;
        }
        self.check = Some((key, check));
    }

    /// A check for a new folder brings its defaults to every later screen
    /// the user hasn't changed: the detected runner, the recommended board
    /// and settings location, Git to be initialized and the pick-up on.
    fn seed(&mut self, check: &FolderCheck) {
        if check.problem.is_some() || self.seeded.as_ref() == Some(&check.path) {
            return;
        }
        self.seeded = Some(check.path.clone());
        let facts = &check.facts;
        if !self.chose_runner {
            self.picker = HarnessPicker::new(facts.recommended_runner(), None);
        }
        if !self.chose_issues {
            self.flow = TrackerFlow::for_new_project(facts.github_repo.as_deref(), NEW_PROJECT_RULES);
        }
        if !self.chose_mode {
            self.mode = facts.recommended_mode;
        }
        self.git = GitSetup::Initialize;
        self.pick_up = true;
    }

    /// What screen 01 asks about the checked folder: how a plain one uses Git
    /// (the choice), and whether to pick up the committed config, each `Some`
    /// while it applies. A pick-up takes the committed config as it is, so
    /// Git isn't asked about with one.
    pub fn offers(&self) -> (Option<GitSetup>, Option<bool>) {
        let Some(check) = self.check().filter(|c| c.usable()) else {
            return (None, None);
        };
        let pick_up = check.facts.pick_up.as_ref().map(|_| self.pick_up);
        let git = (check.asks_about_git() && pick_up != Some(true)).then_some(self.git);
        (git, pick_up)
    }

    /// How the project will use Git: the choice, or the repository there.
    pub fn git(&self) -> GitSetup {
        self.offers().0.unwrap_or_default()
    }

    /// Choose how a plain folder uses Git.
    pub fn select_git(&mut self, git: GitSetup) {
        if self.screen == Screen::Folder && self.offers().0.is_some() {
            if git != self.git {
                self.git = git;
                self.commit.reset();
            }
            self.focus = Focus::Git(git);
        }
    }

    /// The plain folder whose files are to be counted now, once each: the
    /// host counts them off the UI thread and answers with
    /// [`Self::count_answer`].
    pub fn count_due(&mut self) -> Option<PathBuf> {
        self.offers().0?;
        let folder = self.check()?.path.clone();
        self.count.due(&folder)
    }

    pub fn count_answer(&mut self, folder: &Path, files: Option<usize>) {
        self.count.answer(folder, files);
    }

    /// Whether `folder`, due a moment ago, is still the one shown: a path
    /// being typed passes through folders nobody means to pick, so the host
    /// waits before it counts. If it isn't, it's due again when it's back.
    pub fn count_wanted(&mut self, folder: &Path) -> bool {
        let wanted = self.offers().0.is_some() && self.check().is_some_and(|c| c.path == folder);
        if !wanted {
            self.count.forget(folder);
        }
        wanted
    }

    /// The lines under `choice` on screen 01: none once the first commit's
    /// files are listed, or why it can't be made is: those need the room.
    pub fn git_lines(&self, choice: GitSetup) -> Vec<String> {
        if self.commit().is_some_and(|c| c.shown().is_some() || c.error().is_some()) {
            return Vec::new();
        }
        choice.lines(self.count.files())
    }

    /// The footer line: "Step 2 of 4", or of 3 without Git.
    pub fn step_label(&self) -> String {
        self.screen.step().label(self.git())
    }

    /// The checked folder's committed config is to be picked up.
    pub fn picking_up(&self) -> bool {
        self.offers().1 == Some(true)
    }

    /// Whether the project has no Git: the choice, or what the config being
    /// picked up says.
    fn no_git(&self) -> bool {
        let committed = self.check().and_then(|c| c.facts.pick_up.as_ref());
        match committed {
            Some(pick_up) if self.picking_up() => pick_up.no_git,
            _ => self.git() == GitSetup::Without,
        }
    }

    /// Screen 04's cards: the workflows the project was created with.
    pub fn created_workflows(&self) -> Vec<WorkflowOverview> {
        created_workflows(self.picking_up(), self.no_git())
    }

    /// Screen 04's line over them.
    pub fn created_intro(&self) -> &'static str {
        if self.picking_up() {
            PICKED_UP_INTRO
        } else {
            CREATED_INTRO
        }
    }

    /// Screen 01's look at the first commit: what to agree to, or why Git
    /// can't commit. `None` while Git isn't to be initialized.
    pub fn commit(&self) -> Option<&CommitGate> {
        (self.git() == GitSetup::Initialize).then_some(&self.commit)
    }

    /// The folder whose first commit is to be read now, marked running: the
    /// host reads it off the UI thread and answers with
    /// [`Self::first_commit_answer`].
    pub fn first_commit_due(&mut self) -> Option<PathBuf> {
        self.commit.due()
    }

    /// The host read `folder`'s first commit: on to the Agent defaults, or
    /// screen 01 shows what to look at.
    pub fn first_commit_answer(&mut self, folder: &Path, read: Result<FirstCommit, String>) {
        if self.commit.answer(folder, read) {
            self.go_to_defaults();
        } else if self.commit.shown().is_some() {
            self.focus = Focus::CommitAnyway;
        }
        self.settle_focus();
    }

    fn go_to_defaults(&mut self) {
        self.screen = Screen::Defaults;
        self.focus = Focus::Harness;
    }

    /// The Issues screen's flow.
    pub fn flow(&self) -> &TrackerFlow {
        &self.flow
    }

    /// The Issues screen's flow, to change as its controls do (a picker's
    /// row, a key typed, Verify, Change account, a rule's switch). The host
    /// calls [`Self::flow_changed`] after.
    pub fn flow_mut(&mut self) -> &mut TrackerFlow {
        self.chose_issues = true;
        &mut self.flow
    }

    /// After the flow changed: a finished choice moves on to the settings.
    pub fn flow_changed(&mut self) {
        if self.flow.take_complete() && self.screen == Screen::Issues {
            self.screen = Screen::Settings;
            self.focus = Focus::Card(self.mode);
        }
        self.settle_focus();
    }

    /// The flow's next read (the tracker's authorization, Choose project's
    /// pickers, its preflight), marked running: the host runs it off the UI
    /// thread and answers with [`Self::linear_answer`] /
    /// [`Self::github_answer`]. Call until it answers `None`.
    pub fn flow_due(&mut self) -> Option<FlowRequest> {
        if self.screen != Screen::Issues {
            return None;
        }
        self.flow.due()
    }

    /// The host's answer to a [`FlowRequest::Linear`].
    pub fn linear_answer(&mut self, answer: LinearAnswer) {
        self.flow.linear_answer(answer);
        self.flow_changed();
    }

    /// The host's answer to a [`FlowRequest::Github`].
    pub fn github_answer(&mut self, answer: GithubAnswer) {
        self.flow.github_answer(answer);
        self.flow_changed();
    }

    /// The Connected chooser's beat, once ([`TrackerFlow::beat_due`]).
    pub fn beat_due(&mut self) -> Option<u32> {
        if self.screen != Screen::Issues {
            return None;
        }
        self.flow.beat_due()
    }

    pub fn beat_done(&mut self, token: u32) {
        self.flow.beat_done(token);
        self.settle_focus();
    }

    /// A chooser row's button: Connect (its authorization, then its
    /// screens) or File system's Use (on to the settings).
    pub fn connect_tracker(&mut self, tracker: Tracker) {
        if self.screen == Screen::Issues && self.flow.connect(tracker) {
            self.chose_issues = true;
            self.focus = Focus::Tracker(tracker);
            self.flow_changed();
        }
    }

    /// The chooser rows whose button can be pressed.
    fn offered_trackers(&self) -> Vec<Tracker> {
        if self.flow.step() != FlowStep::Chooser {
            return Vec::new();
        }
        self.flow
            .cards()
            .into_iter()
            .filter(|c| matches!(c.state, CardState::Connect | CardState::Use))
            .map(|c| c.tracker)
            .collect()
    }

    /// Screen 02's line under the cards: the recommendation and why.
    pub fn mode_recommendation(&self) -> Option<String> {
        self.check().filter(|c| c.usable()).map(|c| c.facts.mode_recommendation(self.git()))
    }

    /// The answers Create Project creates, once the folder checked out.
    pub fn plan(&self) -> Option<NewProject> {
        let check = self.check().filter(|c| c.usable())?;
        let mut plan = NewProject::detected(check);
        plan.pick_up = self.picking_up();
        plan.git = self.git();
        plan.commit_anyway = self.commit().map(CommitGate::agreed).unwrap_or_default();
        plan.defaults = self.picker.defaults();
        // The Issues screen's last finished choice (untouched, the
        // detected default stands, as for a pick-up).
        if let Some(cfg) = self.flow.answer() {
            plan.issue_tracker = cfg.clone();
        }
        plan.mode = self.mode;
        if plan.git == GitSetup::Without {
            plan = plan.without_git();
        }
        Some(plan)
    }

    /// Continue / Create Project can be pressed.
    pub fn primary_enabled(&self) -> bool {
        match self.screen {
            Screen::Folder if self.commit().is_some_and(CommitGate::busy) => false,
            Screen::Folder | Screen::Defaults | Screen::Settings => {
                self.check().is_some_and(FolderCheck::usable)
            }
            Screen::Issues => self.check().is_some_and(FolderCheck::usable) && self.flow.ready(),
            // Try Again, once a creation has failed.
            Screen::Creating => !self.progress.running && self.progress.failed.is_some(),
            Screen::Created => self.created.is_some() && !self.opening,
        }
    }

    /// Back can be pressed.
    pub fn back_enabled(&self) -> bool {
        match self.screen {
            Screen::Folder => self.origin == Origin::Workspace,
            Screen::Defaults | Screen::Settings => true,
            // The chooser's Back returns to the Agent defaults; a sub-screen's
            // to the screen before it.
            Screen::Issues => self.flow.step() == FlowStep::Chooser || self.flow.can_back(),
            Screen::Creating | Screen::Created => false,
        }
    }

    /// The path field's text changed (typed, pasted). A different folder
    /// drops a typed name.
    pub fn set_path(&mut self, text: impl Into<String>) {
        let text = text.into();
        if text == self.path {
            return;
        }
        self.path = text;
        self.chosen = true;
        self.name = None;
        self.commit.reset();
    }

    /// The name field's text changed.
    pub fn set_name(&mut self, text: impl Into<String>) {
        if self.name.is_some() {
            self.name = Some(text.into());
        }
    }

    /// The folder picker closed: `Some` chose a folder, `None` cancelled
    /// (the previous choice stands).
    pub fn folder_picked(&mut self, path: Option<&Path>) {
        if let Some(path) = path {
            let shown = tilde(path, self.home.as_deref());
            self.set_path(shown);
        }
    }

    /// The controls Tab visits on this screen, in order (disabled buttons
    /// are skipped).
    pub fn tab_order(&self) -> Vec<Focus> {
        let mut order = Vec::new();
        match self.screen {
            Screen::Folder => {
                if self.chosen {
                    order.push(Focus::Path);
                }
                order.push(Focus::Browse);
                if self.name.is_some() {
                    order.push(Focus::Name);
                }
                let (git, pick_up) = self.offers();
                if pick_up.is_some() {
                    order.push(Focus::PickUp);
                }
                if git.is_some() {
                    order.extend(GitSetup::CHOICES.map(Focus::Git));
                }
                if self.commit().is_some_and(|c| c.shown().is_some()) {
                    order.push(Focus::CommitAnyway);
                }
            }
            Screen::Issues => order.extend(self.offered_trackers().into_iter().map(Focus::Tracker)),
            Screen::Defaults => {
                order.push(Focus::Harness);
                if self.picker.takes_model() {
                    order.push(Focus::Model);
                }
            }
            Screen::Settings => {
                order.push(Focus::Card(ConfigMode::InRepo));
                order.push(Focus::Card(ConfigMode::Global));
            }
            Screen::Creating | Screen::Created => {}
        }
        if self.back_enabled() {
            order.push(Focus::Back);
        }
        if self.primary_enabled() {
            order.push(Focus::Primary);
        }
        order
    }

    /// Move focus to `focus` (a click on a control).
    pub fn set_focus(&mut self, focus: Focus) {
        self.focus = focus;
    }

    /// Keep focus on a control this screen still offers: a button that just
    /// went disabled hands it to the screen's first control.
    pub fn settle_focus(&mut self) {
        let order = self.tab_order();
        if !order.contains(&self.focus) {
            if let Some(first) = order.first() {
                self.focus = *first;
            }
        }
    }

    fn step_focus(&mut self, forward: bool) {
        let order = self.tab_order();
        if order.is_empty() {
            return;
        }
        let at = order.iter().position(|f| *f == self.focus);
        let next = match (at, forward) {
            (Some(i), true) => (i + 1) % order.len(),
            (Some(i), false) => (i + order.len() - 1) % order.len(),
            (None, true) => 0,
            (None, false) => order.len() - 1,
        };
        self.focus = order[next];
    }

    /// Pick where settings live (a click on a card, or Space / an arrow on
    /// one).
    pub fn select_mode(&mut self, mode: ConfigMode) {
        if self.screen == Screen::Settings {
            self.chose_mode = true;
            self.mode = mode;
            self.focus = Focus::Card(mode);
        }
    }

    /// Back: screen 02 returns to the Agent defaults, they to the chosen
    /// folder (every choice kept); screen 01 closes the wizard when it was
    /// opened from a project window.
    pub fn back(&mut self) -> Action {
        if !self.back_enabled() {
            return Action::Stay;
        }
        match self.screen {
            Screen::Folder => Action::Close,
            Screen::Defaults => {
                self.screen = Screen::Folder;
                self.defaults_error = None;
                self.focus = Focus::Primary;
                self.settle_focus();
                Action::Stay
            }
            Screen::Issues if self.flow.step() == FlowStep::Chooser => {
                self.screen = Screen::Defaults;
                self.focus = Focus::Primary;
                self.settle_focus();
                Action::Stay
            }
            Screen::Issues => {
                self.flow.back();
                self.focus = Focus::Primary;
                self.settle_focus();
                Action::Stay
            }
            Screen::Settings => {
                self.screen = match self.git() {
                    GitSetup::Without => Screen::Defaults,
                    GitSetup::Existing | GitSetup::Initialize => Screen::Issues,
                };
                self.focus = Focus::Primary;
                self.settle_focus();
                Action::Stay
            }
            Screen::Creating | Screen::Created => Action::Stay,
        }
    }

    /// Continue, Create Project, Try Again or Okay: the screen's primary
    /// action, when enabled. Create Project moves to [`Screen::Creating`] and
    /// Try Again runs again, and neither can be pressed while the engine
    /// works, so a request is never sent twice; Okay can't be pressed while
    /// the host opens the project, so it opens once.
    pub fn primary(&mut self) -> Action {
        // The flow's Continue says why it can't go on (on Add API key, it
        // verifies the key), so it's pressed even when not ready.
        if self.screen == Screen::Issues {
            if self.check().is_some_and(FolderCheck::usable) {
                self.chose_issues = true;
                self.flow.advance();
                self.flow_changed();
            }
            return Action::Stay;
        }
        if !self.primary_enabled() {
            return Action::Stay;
        }
        match self.screen {
            // A pick-up takes the committed config: nothing else to ask.
            Screen::Folder if self.picking_up() => self.create_now(),
            Screen::Folder => {
                match self.check().map(|c| c.path.clone()) {
                    Some(folder) if self.git() == GitSetup::Initialize => self.commit.press(&folder),
                    _ => self.go_to_defaults(),
                }
                Action::Stay
            }
            Screen::Defaults => {
                // A new project declares no generic runner, so it can't
                // default to one (the orchestrator onboarding's refusal).
                if self.picker.runner() == RunnerKind::Generic {
                    self.defaults_error = Some(RunnerSetupError::NotDeclared(RunnerKind::Generic).to_string());
                    return Action::Stay;
                }
                self.defaults_error = None;
                if self.git() == GitSetup::Without {
                    self.screen = Screen::Settings;
                    self.focus = Focus::Card(self.mode);
                    return Action::Stay;
                }
                self.screen = Screen::Issues;
                self.focus = Focus::Tracker(self.flow.choice());
                self.settle_focus();
                Action::Stay
            }
            Screen::Issues => Action::Stay,
            Screen::Settings => self.create_now(),
            Screen::Creating => self.retry(),
            Screen::Created => match &self.created {
                Some(created) => {
                    self.opening = true;
                    self.open_error = None;
                    Action::Open(created.clone())
                }
                None => Action::Stay,
            },
        }
    }

    /// Create Project (or a pick-up's Continue): on to the checklist with
    /// every step's answer.
    fn create_now(&mut self) -> Action {
        let Some(plan) = self.plan() else {
            return Action::Stay;
        };
        self.screen = Screen::Creating;
        self.focus = Focus::Primary;
        self.start(CreateRequest { plan, attempt: Attempt::New })
    }

    /// Run `request`: a fresh checklist.
    fn start(&mut self, request: CreateRequest) -> Action {
        self.progress = Progress {
            request: Some(request.clone()),
            running: true,
            ..Progress::default()
        };
        Action::Create(Box::new(request))
    }

    /// Try Again: the failed request again, as a retry. The checklist starts
    /// over, and the engine checks each stage off again as it confirms it
    /// (stages that finished before go quickly: their files are there).
    pub fn retry(&mut self) -> Action {
        if self.screen != Screen::Creating || self.progress.running || self.progress.failed.is_none() {
            return Action::Stay;
        }
        let Some(mut request) = self.progress.request.clone() else {
            return Action::Stay;
        };
        request.attempt = Attempt::Retry;
        self.start(request)
    }

    /// The engine started `stage`: it's the one active row.
    pub fn stage_started(&mut self, stage: Stage) {
        if self.creating() {
            self.progress.done.retain(|s| *s != stage);
            self.progress.active = Some(stage);
        }
    }

    /// The engine finished `stage`: its row is checked.
    pub fn stage_finished(&mut self, stage: Stage) {
        if self.creating() {
            if self.progress.active == Some(stage) {
                self.progress.active = None;
            }
            if !self.progress.done.contains(&stage) {
                self.progress.done.push(stage);
            }
        }
    }

    /// The engine stopped in `stage` with `message`.
    pub fn stage_failed(&mut self, stage: Stage, message: impl Into<String>) {
        if self.creating() {
            self.progress.active = None;
            self.progress.failed = Some((stage, message.into()));
        }
    }

    /// The engine warned about something (shown with the created project),
    /// as [`prose`].
    pub fn warning(&mut self, line: &str) {
        if self.creating() {
            let line = prose(line);
            if !self.progress.warnings.contains(&line) {
                self.progress.warnings.push(line);
            }
        }
    }

    /// The engine is running on screen 03 (events for anything else are
    /// stale and dropped).
    fn creating(&self) -> bool {
        self.screen == Screen::Creating && self.progress.running
    }

    /// The engine created the project `slug`: every row is checked and the
    /// wizard moves on to [`Screen::Created`].
    pub fn creation_succeeded(&mut self, slug: impl Into<String>) {
        if !self.creating() {
            return;
        }
        let name = self.progress.request.as_ref().map(|r| r.plan.name.clone()).unwrap_or_default();
        self.progress.running = false;
        self.progress.active = None;
        self.progress.done = Stage::ALL.to_vec();
        self.created = Some(Created {
            slug: slug.into(),
            name,
            warnings: self.progress.warnings.clone(),
        });
        self.screen = Screen::Created;
        self.focus = Focus::Primary;
    }

    /// Activate the focused control (Space, or a click).
    pub fn activate(&mut self, focus: Focus) -> Action {
        self.focus = focus;
        match focus {
            Focus::Browse if self.screen == Screen::Folder => Action::Browse,
            Focus::Harness if self.screen == Screen::Defaults => Action::Menu(Focus::Harness),
            Focus::Model if self.screen == Screen::Defaults && self.picker.takes_model() => {
                Action::Menu(Focus::Model)
            }
            Focus::Card(mode) => {
                self.select_mode(mode);
                Action::Stay
            }
            Focus::Git(choice) => {
                self.select_git(choice);
                Action::Stay
            }
            Focus::CommitAnyway => {
                self.commit.toggle_anyway();
                Action::Stay
            }
            Focus::PickUp if self.offers().1.is_some() => {
                self.pick_up = !self.pick_up;
                self.commit.reset();
                Action::Stay
            }
            Focus::Tracker(tracker) => {
                self.connect_tracker(tracker);
                Action::Stay
            }
            Focus::Back => self.back(),
            Focus::Primary => self.primary(),
            _ => Action::Stay,
        }
    }

    /// Feed one key. `in_text` says a text field has the keyboard, so Space
    /// and the arrows are its (it already took them); Tab, Return and Esc are
    /// the wizard's everywhere.
    pub fn handle_key(&mut self, chord: KeyChord, in_text: bool) -> Action {
        let bare = chord.mods == Mods::NONE;
        match chord.code {
            Key::Tab if bare => {
                self.step_focus(true);
                Action::Stay
            }
            Key::BackTab => {
                self.step_focus(false);
                Action::Stay
            }
            Key::Tab if chord.mods == Mods::SHIFT => {
                self.step_focus(false);
                Action::Stay
            }
            // Return is the default button's, wherever focus is.
            Key::Enter if bare => self.primary(),
            // While the engine works it can't be stopped halfway, nor the
            // project's opening; once it's done or failed, Esc closes.
            Key::Esc if bare => {
                if self.progress.running || self.opening {
                    Action::Stay
                } else {
                    Action::Close
                }
            }
            Key::Char(' ') if bare && !in_text => self.activate(self.focus),
            Key::Up | Key::Down | Key::Left | Key::Right
                if bare && !in_text && matches!(self.focus, Focus::Harness | Focus::Model) =>
            {
                let forward = matches!(chord.code, Key::Down | Key::Right);
                self.step_choice(self.focus, forward);
                Action::Stay
            }
            // Which issues belong on this board?: the arrows pick.
            Key::Up | Key::Down | Key::Left | Key::Right
                if bare && !in_text && self.screen == Screen::Issues && self.flow.step() == FlowStep::BoardIssues =>
            {
                self.flow.step_starter(matches!(chord.code, Key::Down | Key::Right));
                Action::Stay
            }
            // The arrows move between the chooser's rows.
            Key::Up | Key::Down | Key::Left | Key::Right if bare && !in_text && matches!(self.focus, Focus::Tracker(_)) => {
                let forward = matches!(chord.code, Key::Down | Key::Right);
                let rows = self.offered_trackers();
                if let (Focus::Tracker(at), false) = (self.focus, rows.is_empty()) {
                    let i = rows.iter().position(|t| *t == at).unwrap_or(0);
                    let next = if forward { (i + 1).min(rows.len() - 1) } else { i.saturating_sub(1) };
                    self.focus = Focus::Tracker(rows[next]);
                }
                Action::Stay
            }
            Key::Up | Key::Down | Key::Left | Key::Right if bare && !in_text => {
                if let Focus::Git(_) = self.focus {
                    self.select_git(self.git.other());
                }
                if let Focus::Card(_) = self.focus {
                    let other = match self.mode {
                        ConfigMode::InRepo => ConfigMode::Global,
                        ConfigMode::Global => ConfigMode::InRepo,
                    };
                    self.select_mode(other);
                }
                Action::Stay
            }
            _ => Action::Stay,
        }
    }

    /// The creation failed with `message`: screen 03 keeps its checked rows
    /// and marks where it stopped, and offers Try Again. A stage the engine
    /// already reported failed keeps its own message; a failure before any
    /// stage (the request didn't validate) lands on the first unchecked row.
    pub fn creation_failed(&mut self, message: impl Into<String>) {
        if !self.creating() {
            return;
        }
        let p = &mut self.progress;
        p.running = false;
        if p.failed.is_none() {
            let stage = p
                .active
                .take()
                .or_else(|| Stage::ALL.into_iter().find(|s| !p.done.contains(s)))
                .unwrap_or(Stage::Workflows);
            p.failed = Some((stage, message.into()));
        }
        p.active = None;
        self.focus = Focus::Primary;
    }

    /// Screen 02's line under a card: where that mode keeps the settings,
    /// from the chosen folder and the real Shelbi home.
    pub fn storage_path(&self, mode: ConfigMode) -> Option<String> {
        let check = self.check()?;
        match mode {
            ConfigMode::InRepo => {
                let folder = folder_name(&check.path)?;
                Some(format!("{folder}/.shelbi"))
            }
            ConfigMode::Global => check
                .global_dir
                .as_deref()
                .map(|d| tilde(d, self.home.as_deref())),
        }
    }
}

/// `path` with `home` shortened to `~` (`~/Projects/acme`), as the path
/// field shows it; anywhere else as is.
pub fn tilde(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", slashed(rest)),
        None => path.display().to_string(),
    }
}

/// `path` shown with `/` separators: a path under `~/` (so it doesn't read
/// `~/Projects\acme` on Windows) or one on a far, POSIX machine. Unix shows
/// it as is.
pub(crate) fn slashed(path: &Path) -> String {
    let shown = path.display().to_string();
    if cfg!(windows) {
        shown.replace('\\', "/")
    } else {
        shown
    }
}

/// An engine warning as one paragraph: the CLI's `shelbi:` prefixes and its
/// terminal line breaks taken out, the first letter capitalized.
pub fn prose(warning: &str) -> String {
    let text = warning
        .lines()
        .map(|l| l.trim().strip_prefix("shelbi:").unwrap_or(l.trim()).trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracker_connect::starter::StarterKind;
    use crate::github_setup::{fixture as github_fixture, GithubRequest};
    use crate::linear_setup::{fixture as linear_fixture, Filter, LinearRequest, TEAM_REQUIRED};
    use crate::new_project::github_config;
    use shelbi_core::{AgentRules, IssueTrackerConfig, LinearConnection};
    use crate::overlay::test_keys::{ch, key};

    fn home() -> PathBuf {
        PathBuf::from("/Users/me")
    }

    fn wizard(origin: Origin) -> Wizard {
        Wizard::new(origin, Some(home()))
    }

    fn found(path: &str, name: &str, repo: Repo) -> FolderCheck {
        let path = PathBuf::from(path);
        FolderCheck {
            in_repo_dir: path.join(".shelbi"),
            path,
            name: Some(name.into()),
            slug: Some(name.to_lowercase().replace(' ', "-")),
            repo: Some(repo),
            problem: None,
            global_dir: Some(home().join(".shelbi/projects").join(name.to_lowercase())),
            facts: Facts::default(),
        }
    }

    /// Answer the due check with `check`.
    fn answer(w: &mut Wizard, check: FolderCheck) {
        let key = w.check_due().expect("a check is due");
        w.begin_check(key.clone());
        assert_eq!(w.check_due(), None, "one check at a time per text");
        w.finish_check(key, check);
    }

    fn chosen(origin: Origin) -> Wizard {
        let mut w = wizard(origin);
        w.folder_picked(Some(Path::new("/Users/me/Projects/acme")));
        answer(&mut w, found("/Users/me/Projects/acme", "acme", Repo::Git));
        w
    }

    #[test]
    fn it_starts_with_no_folder_and_continue_disabled() {
        let w = wizard(Origin::Workspace);
        assert_eq!(w.screen(), Screen::Folder);
        assert!(!w.chosen());
        assert_eq!(w.path(), "");
        assert_eq!(w.check_due(), None, "nothing to check before a folder is chosen");
        assert!(!w.primary_enabled());
        assert_eq!(w.step_label(), "Step 1 of 4");
        assert_eq!(w.tab_order(), [Focus::Browse, Focus::Back]);
        assert_eq!(w.focus(), Focus::Browse);
    }

    #[test]
    fn a_picked_folder_shows_under_home_as_tilde_and_is_checked() {
        let mut w = wizard(Origin::Workspace);
        assert_eq!(w.activate(Focus::Browse), Action::Browse);
        w.folder_picked(Some(Path::new("/Users/me/My Projects/web app")));
        assert_eq!(w.path(), "~/My Projects/web app", "spaces kept, home shortened");
        assert!(w.checking());
        assert_eq!(
            w.check_due(),
            Some(CheckKey { path: "~/My Projects/web app".into(), name: None })
        );
        answer(&mut w, found("/Users/me/My Projects/web app", "web app", Repo::Git));
        assert!(w.primary_enabled());
        assert_eq!(w.tab_order(), [Focus::Path, Focus::Browse, Focus::Back, Focus::Primary]);
    }

    #[test]
    fn cancelling_the_picker_keeps_the_previous_folder() {
        let mut w = chosen(Origin::Workspace);
        w.folder_picked(None);
        assert_eq!(w.path(), "~/Projects/acme");
        assert!(w.primary_enabled(), "the earlier check still stands");
    }

    #[test]
    fn a_stale_check_is_dropped_and_the_new_text_rechecked() {
        let mut w = wizard(Origin::Workspace);
        w.set_path("~/old");
        let old = w.check_due().unwrap();
        w.begin_check(old.clone());
        // The user changes the path while the old check runs.
        w.set_path("~/new");
        assert_eq!(w.check_due().unwrap().path, "~/new", "the new text is due at once");
        w.finish_check(old, found("/Users/me/old", "old", Repo::Git));
        assert!(w.check().is_none(), "the old answer is dropped");
        assert!(!w.primary_enabled());
        answer(&mut w, FolderCheck::failed(PathBuf::from("/Users/me/new"), Problem::NotFound));
        assert_eq!(w.check().unwrap().message(), "This folder doesn't exist.");
        assert_eq!(w.check().unwrap().tone(), Tone::Error);
        assert!(!w.primary_enabled(), "a missing folder can't continue");
    }

    #[test]
    fn a_non_git_folder_continues_and_a_worktree_is_named() {
        let mut w = wizard(Origin::Workspace);
        w.set_path("/tmp/scratch");
        answer(&mut w, found("/tmp/scratch", "scratch", Repo::NotGit));
        assert!(w.primary_enabled());
        assert_eq!(w.check().unwrap().tone(), Tone::Normal, "it's asked about, not warned about");
        assert_eq!(w.check().unwrap().message(), "This folder isn't a Git repository.");

        w.set_path("/tmp/wt/alpha");
        answer(&mut w, found("/tmp/wt/alpha", "alpha", Repo::Worktree));
        assert!(w.primary_enabled());
        assert!(w.check().unwrap().message().starts_with("Git worktree detected"));
    }

    #[test]
    fn a_name_clash_opens_the_name_field_and_a_new_name_is_rechecked() {
        let mut w = wizard(Origin::Workspace);
        w.set_path("~/src/acme");
        let mut taken = found("/Users/me/src/acme", "acme", Repo::Git);
        taken.problem = Some(Problem::Taken { slug: "acme".into() });
        answer(&mut w, taken);
        assert_eq!(w.name(), Some("acme"), "seeded with the folder's name");
        assert!(w.check().is_some(), "the clash stands for the seeded name");
        assert!(w.check().unwrap().message().contains("“acme” already exists"));
        assert!(!w.primary_enabled());
        assert!(w.tab_order().contains(&Focus::Name));

        w.set_name("acme two");
        assert_eq!(w.check_due().unwrap().name.as_deref(), Some("acme two"));
        answer(&mut w, found("/Users/me/src/acme", "acme two", Repo::Git));
        assert!(w.primary_enabled());

        // Another folder drops the typed name.
        w.set_path("~/src/other");
        assert_eq!(w.name(), None);
    }

    /// Through the Agent defaults screen, keeping its choice.
    fn to_settings(w: &mut Wizard) {
        assert_eq!(w.primary(), Action::Stay);
        assert_eq!(w.screen(), Screen::Defaults);
        assert_eq!(w.primary(), Action::Stay);
        assert_eq!(w.screen(), Screen::Issues);
        assert_eq!(w.primary(), Action::Stay, "no GitHub origin: the file system");
        assert_eq!(w.screen(), Screen::Settings);
    }

    /// The plan Create Project hands over for the `chosen` folder.
    fn plan_for(mode: ConfigMode) -> NewProject {
        NewProject {
            root: "/Users/me/Projects/acme".into(),
            name: "acme".into(),
            pick_up: false,
            git: GitSetup::Existing,
            commit_anyway: Vec::new(),
            defaults: shelbi_core::AgentDefaults::default(),
            issue_tracker: shelbi_core::IssueTrackerConfig::default(),
            mode,
            default_branch: "main".into(),
            remote: None,
        }
    }

    #[test]
    fn the_flow_is_folder_then_agent_defaults_then_settings() {
        let mut w = chosen(Origin::Workspace);
        assert_eq!(w.step_label(), "Step 1 of 4");
        assert_eq!(w.handle_key(key(Key::Enter), false), Action::Stay);
        assert_eq!(w.screen(), Screen::Defaults);
        assert_eq!(w.screen().title(), "Agent defaults");
        assert_eq!(w.step_label(), "Step 2 of 4");
        assert_eq!(w.focus(), Focus::Harness);
        assert_eq!(w.tab_order(), [Focus::Harness, Focus::Model, Focus::Back, Focus::Primary]);
        // Claude Code on its default model until changed.
        assert_eq!(w.picker().runner(), RunnerKind::Claude);
        assert_eq!(w.picker().model(), None);
        assert_eq!(w.model_note(), None);

        assert_eq!(w.handle_key(key(Key::Enter), false), Action::Stay);
        assert_eq!(w.screen(), Screen::Issues);
        assert_eq!(w.screen().title(), "Where should issues live?");
        assert_eq!(w.step_label(), "Step 3 of 4");
        assert_eq!(w.focus(), Focus::Tracker(Tracker::FileSystem));
        assert_eq!(w.handle_key(key(Key::Enter), false), Action::Stay);
        assert_eq!(w.screen(), Screen::Settings);
        assert_eq!(w.step_label(), "Step 4 of 4");
        assert_eq!(w.mode_recommendation().as_deref(), Some("Recommended: Global (not a Git repo yet)"));
        assert_eq!(w.back(), Action::Stay);
        assert_eq!(w.screen(), Screen::Issues);
        assert_eq!(w.back(), Action::Stay);
        assert_eq!(w.screen(), Screen::Defaults);
        assert_eq!(w.back(), Action::Stay);
        assert_eq!(w.screen(), Screen::Folder);
    }

    #[test]
    fn agent_defaults_pick_by_click_or_arrow_and_survive_back_and_continue() {
        let mut w = chosen(Origin::Workspace);
        w.primary();
        assert_eq!(w.activate(Focus::Harness), Action::Menu(Focus::Harness), "a click opens its menu");
        w.select_runner(RunnerKind::Codex);
        assert_eq!(w.picker().runner(), RunnerKind::Codex);
        assert_eq!(w.picker().model(), None, "a new runner starts on its default");
        assert_eq!(w.activate(Focus::Model), Action::Menu(Focus::Model));
        w.select_model(Some("gpt-5-codex"));

        // Arrows on a focused picker step its choice in place.
        w.set_focus(Focus::Model);
        w.handle_key(key(Key::Up), false);
        assert_eq!(w.picker().model(), Some("gpt-5"));
        w.set_focus(Focus::Harness);
        w.handle_key(key(Key::Left), false);
        assert_eq!(w.picker().runner(), RunnerKind::Claude);
        w.handle_key(key(Key::Right), false);
        assert_eq!(w.picker().runner(), RunnerKind::Codex);
        w.set_focus(Focus::Model);
        w.handle_key(key(Key::Down), false);
        w.handle_key(key(Key::Down), false);
        assert_eq!(w.picker().model(), Some("gpt-5-codex"));
        w.handle_key(key(Key::Down), false);
        assert_eq!(w.picker().model(), Some("gpt-5-codex"), "it stops at the last");

        // Back to the folder and forward again keeps the choice; so does a
        // trip back from the settings.
        w.back();
        assert_eq!(w.screen(), Screen::Folder);
        w.primary();
        assert_eq!((w.picker().runner(), w.picker().model()), (RunnerKind::Codex, Some("gpt-5-codex")));
        w.primary();
        w.primary();
        w.select_mode(ConfigMode::InRepo);
        w.back();
        w.back();
        assert_eq!((w.picker().runner(), w.picker().model()), (RunnerKind::Codex, Some("gpt-5-codex")));
        w.primary();
        w.primary();
        assert_eq!(w.mode(), ConfigMode::InRepo);
        let Action::Create(request) = w.primary() else { panic!("Create Project") };
        assert_eq!(
            request.plan.defaults,
            shelbi_core::AgentDefaults { runner: RunnerKind::Codex, model: Some("gpt-5-codex".into()) }
        );
    }

    #[test]
    fn a_generic_default_is_refused_with_the_reason() {
        let mut w = chosen(Origin::Workspace);
        w.primary();
        w.select_runner(RunnerKind::Generic);
        assert_eq!(w.tab_order(), [Focus::Harness, Focus::Back, Focus::Primary], "no model to pick");
        assert_eq!(w.model_note().as_deref(), Some("Generic runners take no model."));
        assert_eq!(w.activate(Focus::Model), Action::Stay);
        assert_eq!(w.primary(), Action::Stay);
        assert_eq!(w.screen(), Screen::Defaults);
        assert!(w.defaults_error().is_some_and(|e| e.contains("generic")), "{:?}", w.defaults_error());
        w.select_runner(RunnerKind::Claude);
        assert_eq!(w.defaults_error(), None, "a new choice clears it");
        w.primary();
        assert_eq!(w.screen(), Screen::Issues);
    }

    #[test]
    fn settings_cards_select_and_persist_through_back_and_continue() {
        let mut w = chosen(Origin::Workspace);
        to_settings(&mut w);
        assert_eq!(w.step_label(), "Step 4 of 4");
        assert_eq!(w.mode(), ConfigMode::Global);
        assert_eq!(w.focus(), Focus::Card(ConfigMode::Global));

        // An arrow on the cards moves the choice.
        w.handle_key(key(Key::Up), false);
        assert_eq!(w.mode(), ConfigMode::InRepo);
        assert_eq!(w.focus(), Focus::Card(ConfigMode::InRepo));

        assert_eq!(w.back(), Action::Stay);
        assert_eq!(w.back(), Action::Stay);
        assert_eq!(w.back(), Action::Stay);
        assert_eq!(w.screen(), Screen::Folder);
        assert_eq!(w.path(), "~/Projects/acme", "the folder survives Back");
        assert!(w.primary_enabled());

        to_settings(&mut w);
        assert_eq!(w.mode(), ConfigMode::InRepo, "the card survives Back / Continue");

        // A click on the other card.
        w.activate(Focus::Card(ConfigMode::Global));
        assert_eq!(w.mode(), ConfigMode::Global);
    }

    #[test]
    fn storage_paths_come_from_the_folder_and_the_shelbi_home() {
        let mut w = chosen(Origin::Workspace);
        to_settings(&mut w);
        assert_eq!(w.storage_path(ConfigMode::InRepo).as_deref(), Some("acme/.shelbi"));
        assert_eq!(
            w.storage_path(ConfigMode::Global).as_deref(),
            Some("~/.shelbi/projects/acme")
        );
    }

    #[test]
    fn create_is_requested_once() {
        let mut w = chosen(Origin::Workspace);
        to_settings(&mut w);
        w.select_mode(ConfigMode::InRepo);
        let request = CreateRequest { plan: plan_for(ConfigMode::InRepo), attempt: Attempt::New };
        assert_eq!(w.handle_key(key(Key::Enter), false), Action::Create(Box::new(request)));
        assert_eq!(w.screen(), Screen::Creating);
        assert!(w.running());
        assert_eq!(w.step_label(), "Step 4 of 4");
        assert_eq!(w.handle_key(key(Key::Enter), false), Action::Stay, "no second submit");
        assert_eq!(w.activate(Focus::Primary), Action::Stay);
        assert_eq!(w.retry(), Action::Stay, "nothing to retry while it runs");
        assert_eq!(w.handle_key(key(Key::Esc), false), Action::Stay, "Esc waits for the creation");
        assert_eq!(w.back(), Action::Stay);
        assert!(w.tab_order().is_empty());
    }

    /// The wizard on screen 03, its engine running.
    fn creating() -> Wizard {
        let mut w = chosen(Origin::Workspace);
        to_settings(&mut w);
        assert!(matches!(w.primary(), Action::Create(_)));
        w
    }

    fn rows(w: &Wizard) -> Vec<RowState> {
        Stage::ALL.iter().map(|s| w.row(*s)).collect()
    }

    #[test]
    fn the_checklist_follows_the_engines_stages_one_at_a_time() {
        use RowState::*;
        let mut w = creating();
        assert_eq!(rows(&w), [Pending, Pending, Pending], "nothing runs until the engine says so");
        w.stage_started(Stage::Config);
        assert_eq!(rows(&w), [Active, Pending, Pending]);
        w.stage_finished(Stage::Config);
        assert_eq!(rows(&w), [Done, Pending, Pending], "checked only when it finishes");
        w.stage_started(Stage::Agents);
        assert_eq!(rows(&w), [Done, Active, Pending]);
        w.warning("shelbi: installed a guard");
        w.warning("shelbi: installed a guard");
        w.stage_finished(Stage::Agents);
        w.stage_started(Stage::Workflows);
        assert_eq!(rows(&w), [Done, Done, Active]);
        w.stage_finished(Stage::Workflows);
        assert_eq!(rows(&w), [Done, Done, Done]);
        assert_eq!(w.screen(), Screen::Creating, "the engine's answer moves on, not the last check");

        w.creation_succeeded("acme");
        assert_eq!(w.screen(), Screen::Created);
        let created = Created {
            slug: "acme".into(),
            name: "acme".into(),
            warnings: vec!["Installed a guard".into()],
        };
        assert_eq!(w.created(), Some(&created));
        // The created screen waits for the user before the project opens.
        assert_eq!(w.tab_order(), [Focus::Primary]);
        assert_eq!(w.handle_key(key(Key::Enter), false), Action::Open(created));
        // A late event changes nothing.
        w.stage_failed(Stage::Config, "late");
        assert_eq!(w.failure(), None);
    }

    /// The wizard on screen 04, `acme` created.
    fn created() -> Wizard {
        let mut w = creating();
        w.creation_succeeded("acme");
        assert_eq!(w.screen(), Screen::Created);
        w
    }

    #[test]
    fn screen_four_waits_for_okay_and_opens_once() {
        let mut w = created();
        assert_eq!(w.screen().title(), "You’re all set!");
        assert!(w.primary_enabled());
        assert!(!w.back_enabled(), "nothing to go back to once it exists");
        assert!(matches!(w.handle_key(key(Key::Enter), false), Action::Open(c) if c.slug == "acme"));
        assert!(w.opening());
        assert!(!w.primary_enabled(), "Okay waits while the project opens");
        assert_eq!(w.handle_key(key(Key::Enter), false), Action::Stay, "a second Return opens nothing");
        assert_eq!(w.activate(Focus::Primary), Action::Stay, "nor a second click");
        assert_eq!(w.handle_key(key(Key::Esc), false), Action::Stay, "Esc waits for the open");
        assert!(w.tab_order().is_empty());
    }

    #[test]
    fn a_failed_open_keeps_screen_four_and_okay_opens_again() {
        let mut w = created();
        assert!(matches!(w.primary(), Action::Open(_)));
        w.open_failed("no window");
        assert_eq!(w.screen(), Screen::Created);
        assert_eq!(w.open_error(), Some("no window"));
        assert!(!w.opening());
        assert_eq!(w.tab_order(), [Focus::Primary]);
        // Okay again: the open, never a creation.
        assert!(matches!(w.handle_key(key(Key::Enter), false), Action::Open(c) if c.slug == "acme"));
        assert_eq!(w.open_error(), None, "the old reason goes with the new try");
        // Esc closes once nothing runs: the project stays created.
        w.open_failed("again");
        assert_eq!(w.handle_key(key(Key::Esc), false), Action::Close);
        // A failure report with no open in flight changes nothing.
        let mut w = created();
        w.open_failed("stale");
        assert_eq!(w.open_error(), None);
    }

    #[test]
    fn the_overview_is_the_shipped_workflows() {
        use StatusCategory::*;
        let workflows = created().created_workflows();
        let shape: Vec<(&str, &str, bool)> =
            workflows.iter().map(|w| (w.name.as_str(), w.title.as_str(), w.default)).collect();
        assert_eq!(shape, [("task", "Task", true), ("subtask", "Subtask", false), ("research", "Research", false)]);
        assert!(created().created_intro().starts_with("Three "), "the intro counts them");
        assert_eq!(workflows[2].summary, RESEARCH_SUMMARY);
        assert_eq!(workflows[0].summary, TASK_SUMMARY);
        assert_eq!(workflows[1].summary, SUBTASK_SUMMARY);
        let seq = |w: &WorkflowOverview| -> Vec<(String, StatusCategory)> {
            w.statuses.iter().map(|s| (s.label.clone(), s.category)).collect()
        };
        let owned = |v: &[(&str, StatusCategory)]| -> Vec<(String, StatusCategory)> {
            v.iter().map(|(l, c)| (l.to_string(), *c)).collect()
        };
        assert_eq!(
            seq(&workflows[0]),
            owned(&[("Backlog", Backlog), ("To do", Ready), ("In progress", Active), ("Review", Handoff), ("Done", Done)])
        );
        assert_eq!(
            seq(&workflows[1]),
            owned(&[("Backlog", Backlog), ("To do", Ready), ("In progress", Active), ("Done", Done)])
        );
        assert_eq!(seq(&workflows[2]), seq(&workflows[0]), "Research has a review too");
        // The ids are the shipped workflows' own, in their order, less the
        // way out (Canceled).
        for (overview, shipped) in workflows.iter().zip([
            shelbi_core::task_workflow(),
            shelbi_core::subtask_workflow(),
            shelbi_core::research_workflow(),
        ]) {
            let ids: Vec<&str> = overview.statuses.iter().map(|s| s.id.as_str()).collect();
            let want: Vec<&str> = shipped
                .statuses
                .iter()
                .filter(|s| s.category != Archived)
                .map(|s| s.id.as_str())
                .collect();
            assert_eq!(ids, want);
        }
    }

    #[test]
    fn status_labels_read_in_sentence_case() {
        assert_eq!(status_label("Todo"), "To do");
        assert_eq!(status_label("In Progress"), "In progress");
        assert_eq!(status_label("QA"), "QA");
    }

    #[test]
    fn a_failure_keeps_the_checked_rows_and_try_again_retries_the_same_request() {
        use RowState::*;
        let mut w = creating();
        w.stage_started(Stage::Config);
        w.stage_finished(Stage::Config);
        w.stage_started(Stage::Agents);
        w.stage_failed(Stage::Agents, "agents is a file");
        w.creation_failed("Add project failed: agents is a file");
        assert_eq!(rows(&w), [Done, Failed, Pending]);
        assert_eq!(w.failure(), Some((Stage::Agents, "agents is a file")), "the stage's own reason");
        assert!(!w.running());
        assert_eq!(w.screen(), Screen::Creating, "it stays on the checklist");
        assert_eq!(w.path(), "~/Projects/acme", "the folder is kept");
        assert_eq!(w.mode(), ConfigMode::Global);
        assert_eq!(w.tab_order(), [Focus::Primary], "Try Again, and no Back");

        let again = CreateRequest { plan: plan_for(ConfigMode::Global), attempt: Attempt::Retry };
        assert_eq!(w.handle_key(key(Key::Enter), false), Action::Create(Box::new(again)));
        assert!(w.running());
        assert_eq!(rows(&w), [Pending, Pending, Pending], "the engine confirms each stage again");
        assert_eq!(w.failure(), None);
        assert_eq!(w.handle_key(key(Key::Enter), false), Action::Stay, "one retry at a time");
        w.stage_started(Stage::Config);
        w.stage_finished(Stage::Config);
        w.stage_started(Stage::Agents);
        w.stage_finished(Stage::Agents);
        w.stage_started(Stage::Workflows);
        w.stage_finished(Stage::Workflows);
        w.creation_succeeded("acme");
        assert_eq!(w.screen(), Screen::Created);
    }

    #[test]
    fn a_failure_before_any_stage_lands_on_the_first_unchecked_row() {
        let mut w = creating();
        w.creation_failed("a project already lives at `acme`");
        assert_eq!(w.failure(), Some((Stage::Config, "a project already lives at `acme`")));
        assert_eq!(w.row(Stage::Config), RowState::Failed);
        // Esc closes once nothing runs.
        assert_eq!(w.handle_key(key(Key::Esc), false), Action::Close);

        let mut w = creating();
        w.stage_started(Stage::Config);
        w.creation_failed("lost");
        assert_eq!(w.failure(), Some((Stage::Config, "lost")), "the running stage");
    }

    #[test]
    fn screen_one_back_closes_from_a_workspace_and_is_disabled_on_first_launch() {
        let mut w = wizard(Origin::Workspace);
        assert!(w.back_enabled());
        assert_eq!(w.back(), Action::Close);

        let mut w = wizard(Origin::FirstLaunch);
        assert!(!w.back_enabled());
        assert_eq!(w.back(), Action::Stay);
        assert_eq!(w.tab_order(), [Focus::Browse], "a disabled Back takes no focus");
        // Esc still closes (on first launch that quits the app).
        assert_eq!(w.handle_key(key(Key::Esc), false), Action::Close);
    }

    #[test]
    fn tab_cycles_the_screens_controls_and_space_activates() {
        let mut w = chosen(Origin::Workspace);
        w.set_focus(Focus::Path);
        w.handle_key(key(Key::Tab), true);
        assert_eq!(w.focus(), Focus::Browse);
        w.handle_key(key(Key::Tab), false);
        assert_eq!(w.focus(), Focus::Back);
        w.handle_key(key(Key::Tab), false);
        assert_eq!(w.focus(), Focus::Primary);
        w.handle_key(key(Key::Tab), false);
        assert_eq!(w.focus(), Focus::Path, "it wraps");
        w.handle_key(key(Key::BackTab), true);
        assert_eq!(w.focus(), Focus::Primary);

        // Space in the path field types a space (the field took it).
        w.set_focus(Focus::Path);
        assert_eq!(w.handle_key(ch(' '), true), Action::Stay);
        assert_eq!(w.screen(), Screen::Folder);
        // Space on Browse opens the picker.
        w.set_focus(Focus::Browse);
        assert_eq!(w.handle_key(ch(' '), false), Action::Browse);
    }

    #[test]
    fn focus_leaves_a_button_that_goes_disabled() {
        let mut w = chosen(Origin::FirstLaunch);
        w.set_focus(Focus::Primary);
        w.set_path("~/Projects/acme2");
        w.settle_focus();
        assert_eq!(w.focus(), Focus::Path);
    }

    #[test]
    fn a_warning_reads_as_one_paragraph() {
        assert_eq!(
            prose("shelbi: installed a hook at /r/.git/hooks/pre-commit.\n shelbi:   It blocks commits\n shelbi:   in agent panes."),
            "Installed a hook at /r/.git/hooks/pre-commit. It blocks commits in agent panes."
        );
        assert_eq!(prose("plain"), "Plain");
    }

    #[test]
    fn tilde_shortens_only_the_home_folder() {
        let home = Path::new("/Users/me");
        assert_eq!(tilde(Path::new("/Users/me"), Some(home)), "~");
        assert_eq!(tilde(Path::new("/Users/me/a b"), Some(home)), "~/a b");
        assert_eq!(tilde(Path::new("/Users/meg/x"), Some(home)), "/Users/meg/x");
        assert_eq!(tilde(Path::new("/opt/x"), None), "/opt/x");
    }

    /// Run the wizard's due reads (and the Connected chooser's beat), GitHub's
    /// answered by `github`, Linear's by `linear`.
    fn run_reads(
        w: &mut Wizard,
        github: fn(GithubRequest) -> GithubAnswer,
        linear: &dyn Fn(LinearRequest) -> LinearAnswer,
    ) {
        loop {
            match w.flow_due() {
                Some(FlowRequest::Github(req)) => w.github_answer(github(req)),
                Some(FlowRequest::Linear(req)) => w.linear_answer(linear(req)),
                Some(other) => panic!("a new project asks for no {other:?}"),
                None => match w.beat_due() {
                    Some(token) => w.beat_done(token),
                    None => return,
                },
            }
        }
    }

    fn signed_in(w: &mut Wizard) {
        run_reads(w, github_fixture::answer, &linear_fixture::answer);
    }

    /// A folder with a GitHub origin on `acme/acme`, through Agent defaults.
    fn at_issues_with_github() -> Wizard {
        let mut w = wizard(Origin::Workspace);
        w.folder_picked(Some(Path::new("/Users/me/Projects/acme")));
        let mut check = found("/Users/me/Projects/acme", "acme", Repo::Git);
        check.facts = Facts {
            default_branch: "trunk".into(),
            remote: Some("git@github.com:acme/acme.git".into()),
            github_repo: Some("acme/acme".into()),
            recommended_mode: ConfigMode::InRepo,
            mode_reason: "origin remote + 3 committers".into(),
            runners: vec![RunnerKind::Codex],
            ..Facts::default()
        };
        answer(&mut w, check);
        w.primary();
        assert_eq!(w.picker().runner(), RunnerKind::Codex, "the detected install");
        w.primary();
        assert_eq!(w.screen(), Screen::Issues);
        w
    }

    #[test]
    fn the_issues_step_is_the_connect_flows_chooser_with_a_file_system_row() {
        let w = at_issues_with_github();
        let flow = w.flow();
        assert_eq!(flow.step(), FlowStep::Chooser);
        assert_eq!(flow.heading(), crate::new_project::ISSUES_TITLE, "the wizard's own heading");
        assert_eq!(flow.subheading(), crate::new_project::ISSUES_INTRO);
        let cards: Vec<_> = flow.cards().iter().map(|c| (c.tracker, c.state)).collect();
        assert_eq!(
            cards,
            [
                (Tracker::Github, CardState::Connect),
                (Tracker::Linear, CardState::Connect),
                (Tracker::FileSystem, CardState::Use),
            ]
        );
        assert_eq!(flow.choice(), Tracker::Github, "a GitHub origin is the chooser's Continue");
        assert_eq!(w.focus(), Focus::Tracker(Tracker::Github));
        assert_eq!(
            w.tab_order(),
            [
                Focus::Tracker(Tracker::Github),
                Focus::Tracker(Tracker::Linear),
                Focus::Tracker(Tracker::FileSystem),
                Focus::Back,
                Focus::Primary
            ]
        );
        assert_eq!(w.step_label(), "Step 3 of 4");
    }

    #[test]
    fn github_checks_the_sign_in_then_chooses_the_repo_runs_the_preflight_and_the_rules() {
        let mut w = at_issues_with_github();
        w.activate(Focus::Tracker(Tracker::Github));
        assert_eq!(w.flow_due(), Some(FlowRequest::Github(GithubRequest::Account)), "the gh sign-in first");
        w.github_answer(github_fixture::answer(GithubRequest::Account));
        assert_eq!(w.flow().authorized(), Some(Tracker::Github), "Connected on the chooser");
        signed_in(&mut w);
        assert_eq!(w.flow().step(), FlowStep::ChooseProject);
        assert_eq!(w.flow().heading(), "Choose your GitHub project");
        assert_eq!(w.flow().repo(), "acme/acme", "the origin's repo preselected");

        // Continue runs the gh preflight; a failure stays.
        assert_eq!(w.primary(), Action::Stay);
        assert_eq!(
            w.flow_due(),
            Some(FlowRequest::Github(GithubRequest::Preflight { repo: "acme/acme".into() }))
        );
        assert!(!w.primary_enabled(), "one preflight at a time");
        w.github_answer(GithubAnswer::Preflight { repo: "acme/acme".into(), result: Err("gh is not signed in".into()) });
        assert_eq!(w.flow().step(), FlowStep::ChooseProject);
        assert_eq!(w.flow().error().as_deref(), Some("gh is not signed in"));
        w.primary();
        signed_in(&mut w);
        assert_eq!(w.flow().step(), FlowStep::BoardIssues);
        assert_eq!(w.flow().starter_count(StarterKind::Everything), None, "a new project counts nothing");
        w.primary();
        assert_eq!(w.flow().step(), FlowStep::AgentRules);
        assert_eq!(w.flow().heading(), "How should agents handle issues created in GitHub?");
        assert_eq!(w.flow().rules(), NEW_PROJECT_RULES, "today's rules");

        w.primary();
        assert_eq!(w.screen(), Screen::Settings, "the rules finish the step");
        assert_eq!(w.mode(), ConfigMode::InRepo, "the recommendation");
        let Action::Create(request) = w.primary() else { panic!("Create Project") };
        assert_eq!(request.plan.default_branch, "trunk");
        assert_eq!(request.plan.remote.as_deref(), Some("git@github.com:acme/acme.git"));
        assert_eq!(request.plan.issue_tracker, github_config("acme/acme").unwrap(), "what the wizard wrote before");
    }

    #[test]
    fn back_walks_every_sub_screen_to_step_two_and_the_answers_survive() {
        let mut w = at_issues_with_github();
        w.activate(Focus::Tracker(Tracker::Github));
        signed_in(&mut w);
        w.flow_mut().set_repo("acme/app");
        w.primary();
        signed_in(&mut w);
        w.flow_mut().select_starter(StarterKind::Mine);
        w.primary();
        let rules = AgentRules { require_review: true, assigned_only: false };
        w.flow_mut().set_rules(rules);
        w.primary();
        assert_eq!(w.screen(), Screen::Settings);
        w.select_mode(ConfigMode::Global);

        assert_eq!(w.back(), Action::Stay);
        assert_eq!((w.screen(), w.flow().step()), (Screen::Issues, FlowStep::AgentRules), "back to the rules");
        assert_eq!(w.flow().rules(), rules);
        w.back();
        assert_eq!((w.flow().step(), w.flow().starter().kind()), (FlowStep::BoardIssues, StarterKind::Mine));
        w.back();
        assert_eq!(w.flow().step(), FlowStep::ChooseProject);
        assert_eq!(w.flow().repo(), "acme/app");
        w.back();
        assert_eq!(w.flow().step(), FlowStep::Chooser);
        assert!(w.back_enabled());
        w.back();
        assert_eq!(w.screen(), Screen::Defaults, "the chooser's Back is step 2's");

        // Forward again: every answer kept.
        w.primary();
        assert_eq!((w.screen(), w.flow().step()), (Screen::Issues, FlowStep::Chooser));
        w.primary();
        assert_eq!(w.flow().step(), FlowStep::ChooseProject, "the Connected chooser's Continue");
        assert_eq!(w.flow().repo(), "acme/app");
        w.primary();
        assert_eq!(w.flow().step(), FlowStep::BoardIssues, "the repo passed already");
        w.primary();
        w.primary();
        assert_eq!((w.screen(), w.mode()), (Screen::Settings, ConfigMode::Global));
        let Action::Create(request) = w.primary() else { panic!("Create Project") };
        let mut want = w.flow().starter().github("acme/app").config(&IssueTrackerConfig::default());
        assert_eq!(want.github.as_ref().unwrap().rules[0].name, "Assigned to me");
        want.agent_rules = rules;
        assert_eq!(request.plan.issue_tracker, want);
    }

    #[test]
    fn file_system_needs_no_sub_screens_and_replaces_a_tracker_picked_before() {
        let mut w = at_issues_with_github();
        w.activate(Focus::Tracker(Tracker::Github));
        signed_in(&mut w);
        w.primary();
        signed_in(&mut w);
        w.primary();
        w.primary();
        assert_eq!(w.screen(), Screen::Settings);
        w.back();
        w.back();
        w.back();
        w.back();
        assert_eq!(w.flow().step(), FlowStep::Chooser);

        w.activate(Focus::Tracker(Tracker::FileSystem));
        assert_eq!(w.screen(), Screen::Settings, "Use goes straight on");
        assert_eq!(w.plan().unwrap().issue_tracker, IssueTrackerConfig::default());
        w.back();
        assert_eq!((w.screen(), w.flow().step()), (Screen::Issues, FlowStep::Chooser));
        assert_eq!(w.flow().choice(), Tracker::FileSystem, "Continue keeps the file system");
        w.primary();
        assert_eq!(w.screen(), Screen::Settings);
        assert_eq!(w.plan().unwrap().issue_tracker, IssueTrackerConfig::default());
    }

    #[test]
    fn screen_one_asks_about_git_and_a_pick_up_creates_from_there() {
        let mut w = wizard(Origin::Workspace);
        w.folder_picked(Some(Path::new("/Users/me/Projects/plain")));
        answer(&mut w, found("/Users/me/Projects/plain", "plain", Repo::NotGit));
        assert_eq!(w.offers(), (Some(GitSetup::Initialize), None), "Git is the default");
        assert_eq!(w.plan().unwrap().git, GitSetup::Initialize);
        assert_eq!(w.step_label(), "Step 1 of 4");
        let plain = PathBuf::from("/Users/me/Projects/plain");
        assert_eq!((w.count_due(), w.count_due()), (Some(plain.clone()), None), "counted once");
        w.count_answer(&plain, Some(42));
        assert_eq!(w.git_lines(GitSetup::Initialize)[1], "Commits the 42 files already here.");
        assert!(w.count_wanted(&plain));
        w.set_path("/Users/me/Projects/plain-2");
        assert!(!w.count_wanted(&plain), "typed past");

        let mut w = wizard(Origin::Workspace);
        w.folder_picked(Some(Path::new("/Users/me/Projects/clone")));
        let mut check = found("/Users/me/Projects/clone", "team", Repo::Git);
        let config = PathBuf::from("/Users/me/Projects/clone/.shelbi/project.yaml");
        check.facts.pick_up = Some(PickUp { name: "team".into(), config, no_git: false });
        answer(&mut w, check);
        assert_eq!(w.offers(), (None, Some(true)));
        let Action::Create(request) = w.primary() else { panic!("a pick-up creates from screen 01") };
        assert!(request.plan.pick_up);
        assert_eq!(w.screen(), Screen::Creating);
        // Its workflows are the project's own: Research isn't added to them.
        w.creation_succeeded("team");
        let names: Vec<String> = w.created_workflows().into_iter().map(|o| o.name).collect();
        assert_eq!(names, ["task", "subtask"]);
        assert!(w.created_intro().starts_with("Two "));
        assert_eq!(w.created_workflows()[0].summary, TASK_SUMMARY);
    }

    /// A config committed by a project without Git says so itself: the folder
    /// isn't asked about.
    #[test]
    fn a_picked_up_project_without_git_says_nothing_about_merging() {
        let mut w = wizard(Origin::Workspace);
        w.folder_picked(Some(Path::new("/Users/me/Projects/shared")));
        let mut check = found("/Users/me/Projects/shared", "shared", Repo::NotGit);
        let config = PathBuf::from("/Users/me/Projects/shared/.shelbi/project.yaml");
        check.facts.pick_up = Some(PickUp { name: "shared".into(), config, no_git: true });
        answer(&mut w, check);
        assert!(matches!(w.primary(), Action::Create(_)));
        w.creation_succeeded("shared");
        let summaries: Vec<String> = w.created_workflows().into_iter().map(|o| o.summary).collect();
        assert_eq!(summaries, [TASK_IN_FOLDER_SUMMARY, SUBTASK_IN_FOLDER_SUMMARY]);
    }

    #[test]
    fn without_git_there_is_no_first_commit_no_issues_screen_and_local_issues() {
        let mut w = wizard(Origin::Workspace);
        w.folder_picked(Some(Path::new("/Users/me/Projects/plain")));
        answer(&mut w, found("/Users/me/Projects/plain", "plain", Repo::NotGit));
        // Through the Issues screen with a tracker chosen, then back.
        w.primary();
        let folder = w.first_commit_due().unwrap();
        w.first_commit_answer(&folder, Ok(FirstCommit { gitignore: true, ..FirstCommit::default() }));
        w.primary();
        assert_eq!(w.screen(), Screen::Issues);
        w.back();
        w.back();

        let both = GitSetup::CHOICES.map(Focus::Git);
        assert!(both.iter().all(|f| w.tab_order().contains(f)));
        w.set_focus(both[0]);
        w.handle_key(key(Key::Down), false);
        assert_eq!((w.git(), w.focus()), (GitSetup::Without, both[1]), "an arrow moves the choice");
        w.activate(both[0]);
        assert_eq!(w.git(), GitSetup::Initialize);
        w.set_focus(both[1]);
        w.handle_key(key(Key::Char(' ')), false);
        assert_eq!(w.git(), GitSetup::Without);
        assert_eq!(w.step_label(), "Step 1 of 3");

        w.primary();
        assert_eq!(w.first_commit_due(), None, "nothing to commit");
        assert_eq!((w.screen(), w.step_label().as_str()), (Screen::Defaults, "Step 2 of 3"));
        w.primary();
        assert_eq!((w.screen(), w.step_label().as_str()), (Screen::Settings, "Step 3 of 3"));
        assert_eq!(w.focus(), Focus::Card(ConfigMode::Global));
        assert!(w.mode_recommendation().unwrap().contains("no Git"));
        assert!(!mode_body(ConfigMode::InRepo, w.git()).contains("Git"));
        w.back();
        assert_eq!(w.screen(), Screen::Defaults);
        w.primary();
        let Action::Create(request) = w.primary() else { panic!("Create Project") };
        assert_eq!(request.plan.git, GitSetup::Without);
        assert_eq!(request.plan.issue_tracker, IssueTrackerConfig::default());

        // The last screen: the same workflows, and nothing merges.
        w.creation_succeeded("plain");
        assert_eq!(w.screen(), Screen::Created);
        let workflows = w.created_workflows();
        let names: Vec<&str> = workflows.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["task", "subtask", "research"]);
        for o in &workflows {
            assert!(!o.summary.to_lowercase().contains("merg"), "{}: {}", o.name, o.summary);
        }
        for o in &workflows[..2] {
            assert!(o.summary.contains("already") && o.summary.contains("in your folder"), "{}: {}", o.name, o.summary);
        }
    }

    #[test]
    fn initializing_git_shows_what_it_would_commit_before_moving_on() {
        let mut w = wizard(Origin::Workspace);
        w.folder_picked(Some(Path::new("/Users/me/Projects/plain")));
        answer(&mut w, found("/Users/me/Projects/plain", "plain", Repo::NotGit));
        let plain = PathBuf::from("/Users/me/Projects/plain");
        let secret = FirstCommit { files: 2, gitignore: true, secrets: vec![".env".into()], ..FirstCommit::default() };

        assert_eq!(w.primary(), Action::Stay);
        assert_eq!(w.screen(), Screen::Folder, "it waits for the read");
        assert!(!w.primary_enabled());
        assert_eq!(w.first_commit_due(), Some(plain.clone()));
        w.first_commit_answer(&plain, Ok(secret.clone()));
        assert_eq!((w.screen(), w.focus()), (Screen::Folder, Focus::CommitAnyway));
        assert!(w.tab_order().contains(&Focus::CommitAnyway));
        assert!(w.git_lines(GitSetup::Initialize).is_empty(), "the list needs the room");
        assert!(w.plan().unwrap().commit_anyway.is_empty());

        w.handle_key(key(Key::Char(' ')), false);
        w.primary();
        w.first_commit_due().unwrap();
        w.first_commit_answer(&plain, Ok(secret.clone()));
        assert_eq!((w.screen(), w.focus()), (Screen::Defaults, Focus::Harness));
        assert_eq!(w.plan().unwrap().commit_anyway, [".env"]);

        // Another folder asks afresh; its read outlives a changed path.
        w.back();
        w.primary();
        let old = w.first_commit_due().unwrap();
        w.set_path("/Users/me/Projects/other");
        w.first_commit_answer(&old, Ok(secret));
        assert_eq!(w.screen(), Screen::Folder);
        assert!(w.commit().is_none());
    }

    #[test]
    fn linear_without_a_key_asks_for_one_then_its_team_then_the_rules() {
        let mut w = wizard(Origin::Workspace);
        w.folder_picked(Some(Path::new("/Users/me/Projects/acme")));
        answer(&mut w, found("/Users/me/Projects/acme", "acme", Repo::Git));
        w.primary();
        w.primary();
        assert_eq!(w.screen(), Screen::Issues);
        assert_eq!(w.flow_due(), None, "nothing to read on the chooser");
        assert_eq!(w.focus(), Focus::Tracker(Tracker::FileSystem), "no GitHub origin: the file system");
        w.handle_key(key(Key::Up), false);
        assert_eq!(w.focus(), Focus::Tracker(Tracker::Linear), "an arrow moves between the rows");

        let keyed = std::cell::Cell::new(false);
        let linear = |req: LinearRequest| {
            if matches!(req, LinearRequest::Login(_)) {
                keyed.set(true);
            }
            if keyed.get() { linear_fixture::answer(req) } else { linear_fixture::no_key(req) }
        };
        w.handle_key(ch(' '), false);
        run_reads(&mut w, github_fixture::answer, &linear);
        assert_eq!(w.flow().step(), FlowStep::Authorize);
        assert_eq!(w.flow().heading(), "Add API key");
        assert!(w.back_enabled());
        w.flow_mut().linear_mut().set_key_input("lin_api_x");
        w.handle_key(key(Key::Enter), false);
        run_reads(&mut w, github_fixture::answer, &linear);
        assert_eq!(w.flow().verified_line().as_deref(), Some("Verified · Ada Lovelace <ada@example.com>"));
        w.primary();
        run_reads(&mut w, github_fixture::answer, &linear);
        assert_eq!(w.flow().step(), FlowStep::ChooseProject);
        assert_eq!(w.flow().heading(), "Choose your Linear project");

        // The team is required.
        w.primary();
        assert_eq!(w.flow().error().as_deref(), Some(TEAM_REQUIRED));
        w.flow_mut().linear_mut().select_team("ENG");
        w.flow_changed();
        run_reads(&mut w, github_fixture::answer, &linear);
        w.flow_mut().linear_mut().select_filter(Filter::Project, Some("Shelbi"));
        w.primary();
        run_reads(&mut w, github_fixture::answer, &linear);
        assert_eq!(w.flow().step(), FlowStep::BoardIssues);
        w.primary();
        assert_eq!(w.flow().heading(), "How should agents handle issues created in Linear?");
        w.primary();
        assert_eq!(w.screen(), Screen::Settings);

        let Action::Create(request) = w.primary() else { panic!("Create Project") };
        let cfg = request.plan.issue_tracker;
        assert_eq!(cfg.connection_blocks(), vec!["linear"]);
        // What the wizard wrote before for the same team and project.
        let mut before = crate::new_project::IssuesChoice::linear_with(LinearConnection {
            project: Some("Shelbi".into()),
            ..LinearConnection::for_team("ENG")
        });
        before.linear_mut().select_team("ENG");
        before.linear_mut().select_filter(Filter::Project, Some("Shelbi"));
        assert_eq!(cfg, before.linear().config());
    }

    #[test]
    fn linear_with_a_saved_key_skips_add_api_key() {
        let mut w = wizard(Origin::Workspace);
        w.folder_picked(Some(Path::new("/Users/me/Projects/acme")));
        answer(&mut w, found("/Users/me/Projects/acme", "acme", Repo::Git));
        w.primary();
        w.primary();
        w.activate(Focus::Tracker(Tracker::Linear));
        signed_in(&mut w);
        assert_eq!(w.flow().step(), FlowStep::ChooseProject);
        assert!(w.flow().linear().workspace().loaded().is_some(), "the key's workspace shows");
    }

    #[test]
    fn the_created_config_matches_the_old_issues_choice_for_the_same_answers() {
        use crate::new_project::IssuesChoice;
        use crate::tracker_connect::{ConnectTracker, TrackerChoice};
        // File system.
        assert_eq!(IssuesChoice::recommended(None).config(), IssueTrackerConfig::default());
        // GitHub, and Linear with a team and filters: Connect to an issue
        // tracker's write over a fresh project, with today's rules, is the
        // old choice's config (the CLI's cross-front-end test compares the
        // files written).
        let mut gh = IssuesChoice::recommended(Some("acme/app"));
        gh.preflight_passed("acme/app");
        let linear = LinearConnection {
            project: Some("Shelbi".into()),
            label: Some("shelbi".into()),
            assignee: Some("me".into()),
            ..LinearConnection::for_team("ENG")
        };
        let old_linear = IssuesChoice::linear_with(linear.clone());
        for (choice, old) in [
            (TrackerChoice::github("acme/app"), gh.config()),
            (TrackerChoice::Linear(linear.with_filters_as_rules()), old_linear.linear().config()),
        ] {
            let new = ConnectTracker::new(choice, false).with_rules(NEW_PROJECT_RULES).config(&IssueTrackerConfig::default());
            assert_eq!(new, old);
        }
    }
}
