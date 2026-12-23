//! The TUI's new-project flow: the steps every front end shares
//! ([`crate::new_project::Step`]), as pages of one dialog, with the desktop
//! wizard's copy ([`crate::add_project_wizard`]):
//!
//! 1. **Folder** ("Add a project"): the project's **name** and **repo path**,
//!    with the "Detected:" line and the derived id. Continue asks the host to
//!    check the folder ([`Step::Validate`]: it runs
//!    `shelbi_orchestrator::project_create::check_folder`, the shared
//!    detection, and answers with [`Form::folder_checked`]). When the folder
//!    isn't a repository the page asks whether to initialize Git (the
//!    default) or do without ([`GitSetup`]), and when it holds a committed
//!    config the page offers to pick it up; the next Continue takes the
//!    answer; a pick-up creates the project from there
//!    ([`Step::Submit`]). With Git to be initialized, the host reads the files
//!    its first commit would hold ([`Form::first_commit_due`]) and the page
//!    stays while there's something to agree to ([`crate::first_commit`]).
//! 2. **Agent defaults**: the runner (the detected install preselected) and
//!    model, on the shared [`HarnessPicker`].
//! 3. **Issues** ("Where should issues live?"): GitHub Issues (preselected
//!    for a GitHub origin) or the file system ([`IssuesChoice`]). A GitHub
//!    repo has to pass the `gh` preflight first ([`Step::Preflight`]). A
//!    project without Git keeps its issues here, so it has no such page.
//! 4. **Settings** ("Where should settings live?"): the **config location**,
//!    the folder's recommendation preselected.
//!
//! Each page has Back and its primary button (Continue, then Create Project)
//! under a "Step N of 4" line (of 3 without Git). Create Project hands back [`Step::Submit`] and
//! the host creates [`Form::plan`] through the one engine every front end
//! uses. The form never touches the filesystem itself.
//!
//! The "Detected:" line reports whether the repo path is a git repo. Checking
//! means running git, so the form only says *when* a check is due
//! ([`Form::detection_due`]); the host runs it and hands the answer back with
//! [`Form::set_detected`].

use std::path::{Path, PathBuf};

use shelbi_core::{AgentDefaults, ConfigMode, RunnerKind};

use crate::first_commit::{CommitGate, FileCount, FirstCommit};
use crate::linear_setup::{Filter, LinearAnswer, LinearRequest};
use crate::new_project::{FolderCheck, GitSetup, IssuesChoice, NewProject, Problem, Tracker};
use crate::tracker_connect::starter::StarterKind;
use shelbi_state::keymap::{Key, KeyChord, Mods};
use shelbi_state::orchestrator_setup::RunnerSetupError;

use super::typed_char;
use crate::add_project_wizard as wiz;
use crate::harness_picker::{no_model_note, HarnessPicker};

/// Page 1's title.
pub const TITLE: &str = "Add a project";

/// The footer's buttons.
pub const BACK: &str = "Back";
pub const CONTINUE: &str = "Continue";
pub const CREATE: &str = "Create Project";

/// The pages, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Folder,
    Defaults,
    Issues,
    Settings,
}

impl Page {
    /// The shared step this page is.
    pub fn step(self) -> crate::new_project::Step {
        use crate::new_project::Step as S;
        match self {
            Page::Folder => S::Folder,
            Page::Defaults => S::Agents,
            Page::Issues => S::Issues,
            Page::Settings => S::Settings,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Page::Folder => TITLE,
            Page::Defaults => wiz::DEFAULTS_TITLE,
            Page::Issues => crate::new_project::ISSUES_TITLE,
            Page::Settings => wiz::SETTINGS_TITLE,
        }
    }

    /// The line under the title (page 1 has none).
    pub fn intro(self) -> Option<&'static str> {
        match self {
            Page::Folder => None,
            Page::Defaults => Some(wiz::DEFAULTS_INTRO),
            Page::Issues => Some(crate::new_project::ISSUES_INTRO),
            Page::Settings => Some(wiz::SETTINGS_INTRO),
        }
    }

    /// The primary button's label.
    pub fn primary(self) -> &'static str {
        match self {
            Page::Folder | Page::Defaults | Page::Issues => CONTINUE,
            Page::Settings => CREATE,
        }
    }
}

/// The focusable controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// Page 1's text fields.
    Name,
    Root,
    /// Page 1's choice in a plain folder: initialize Git, or do without.
    Git,
    /// Page 1's offer to pick up the committed config.
    PickUp,
    /// Page 1's agreement to commit the files it lists.
    CommitAnyway,
    /// Page 3's board choice, and its GitHub repo field.
    Tracker,
    Repo,
    /// The board rule a GitHub board starts with
    /// ([`crate::tracker_connect::starter`]), and its label. (Linear's
    /// filter pickers are its own.)
    Starter,
    StarterLabel,
    /// Page 3's Linear fields: the key (while there's no working key), the
    /// team picker and the optional filter pickers. A picker's
    /// [`Step::Menu`] lists [`IssuesChoice::linear`]'s rows; the choice goes
    /// to [`Form::select_linear_team`] / [`Form::select_linear_filter`].
    LinearKey,
    LinearTeam,
    LinearFilter(Filter),
    /// Page 2's pickers.
    Harness,
    Model,
    /// Page 3's location.
    Config,
    /// The footer's buttons: Back, and Continue / Create Project.
    Back,
    Primary,
}

/// What one key or click resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Keep editing.
    Continue,
    /// Page 1's Continue: check the folder and answer with
    /// [`Form::folder_checked`]; when that returns `Validate` again, validate
    /// the name and path and answer with [`Form::folder_valid`] or
    /// [`Form::set_error`].
    Validate,
    /// Create [`Form::plan`]'s project.
    Submit,
    /// Page 3's Continue on GitHub: run the `gh` preflight for this repo,
    /// then answer with [`Form::preflight_passed`] or
    /// [`Form::preflight_failed`].
    Preflight(String),
    Cancel,
    /// Open (or close) a picker's menu ([`Field::Harness`] /
    /// [`Field::Model`]); its choice goes to [`Form::select_runner`] /
    /// [`Form::select_model`].
    Menu(Field),
}

/// What the repo path looks like, for the "Detected:" line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detected {
    NotFound,
    GitRepo,
    NotGitRepo,
}

impl Detected {
    /// The line's text.
    pub fn message(self) -> &'static str {
        match self {
            Detected::NotFound => "Detected: path not found",
            Detected::GitRepo => "Detected: git repo ✓",
            Detected::NotGitRepo => "Detected: not a git repo (Continue asks whether to use Git)",
        }
    }

    /// Whether the line reads as good news (green) rather than a warning.
    pub fn is_ok(self) -> bool {
        self == Detected::GitRepo
    }
}

/// The form's values and transient UI state.
#[derive(Debug, Clone)]
pub struct Form {
    page: Page,
    name: String,
    root: String,
    mode: ConfigMode,
    /// Page 2's choice.
    picker: HarnessPicker,
    focus: Field,
    error: Option<String>,
    /// The launch directory a relative repo path resolves against.
    cwd: PathBuf,
    /// The latest detection, and the root text it was computed for.
    detected: Option<(String, Detected)>,
    /// The folder check page 1's Continue ran: the defaults the later steps
    /// start on, and the offers it makes.
    check: Option<FolderCheck>,
    /// The folder whose offers page 1 has shown (the next Continue takes
    /// them).
    offered: Option<PathBuf>,
    /// Page 1's choice for a plain folder, and its offer.
    git: GitSetup,
    pick_up: bool,
    /// How many files initializing Git would commit.
    count: FileCount,
    /// Page 1's look at the first commit, when Git is to be initialized.
    commit: CommitGate,
    /// Page 3's choice.
    issues: IssuesChoice,
    /// The steps the user changed, which a new folder's defaults leave alone.
    chose_runner: bool,
    chose_issues: bool,
    chose_mode: bool,
}

impl Form {
    /// Seed the form: the repo path prefills to `cwd` (the default `shelbi
    /// init` offers). The later steps start on Claude Code, the file system
    /// and global until the folder check brings the folder's defaults.
    pub fn new(cwd: &Path) -> Self {
        Self {
            page: Page::Folder,
            name: String::new(),
            root: cwd.display().to_string(),
            mode: ConfigMode::Global,
            picker: HarnessPicker::default(),
            focus: Field::Name,
            error: None,
            cwd: cwd.to_path_buf(),
            detected: None,
            check: None,
            offered: None,
            git: GitSetup::Initialize,
            pick_up: true,
            count: FileCount::default(),
            commit: CommitGate::default(),
            issues: IssuesChoice::default(),
            chose_runner: false,
            chose_issues: false,
            chose_mode: false,
        }
    }

    pub fn page(&self) -> Page {
        self.page
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    pub fn mode(&self) -> ConfigMode {
        self.mode
    }

    /// Page 2's choice.
    pub fn picker(&self) -> &HarnessPicker {
        &self.picker
    }

    /// The agents' default runner and model, as chosen.
    pub fn defaults(&self) -> AgentDefaults {
        self.picker.defaults()
    }

    /// The line under Default model in place of its helper: why it's
    /// disabled.
    pub fn model_note(&self) -> Option<String> {
        (!self.picker.takes_model()).then(|| no_model_note(self.picker.runner()))
    }

    pub fn focus(&self) -> Field {
        self.focus
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn error(&self) -> Option<&str> {
        match self.page {
            Page::Issues => self.error.as_deref().or(self.issues.error()),
            Page::Folder => self.error.as_deref().or(self.commit().and_then(CommitGate::error)),
            _ => self.error.as_deref(),
        }
    }

    /// The name or path didn't validate (page 1's Continue, or Create
    /// Project): page 1 shows `msg` until the next edit.
    pub fn set_error(&mut self, msg: impl Into<String>) {
        self.error = Some(msg.into());
        if self.page != Page::Folder {
            self.page = Page::Folder;
            self.focus = Field::Name;
        }
    }

    /// Page 1 validated: on to the Agent defaults, once the first commit has
    /// been looked at when Git is to be initialized
    /// ([`Self::first_commit_due`]).
    pub fn folder_valid(&mut self) {
        if self.page != Page::Folder {
            return;
        }
        self.error = None;
        match &self.check {
            Some(check) if self.git() == GitSetup::Initialize => {
                let folder = check.path.clone();
                self.commit.press(&folder);
            }
            _ => self.go_to_defaults(),
        }
    }

    fn go_to_defaults(&mut self) {
        self.page = Page::Defaults;
        self.focus = Field::Harness;
    }

    /// How the project will use Git: the choice for a plain folder, or the
    /// repository that's there.
    pub fn git(&self) -> GitSetup {
        match &self.check {
            Some(check) if check.asks_about_git() && !(self.pick_up && check.facts.pick_up.is_some()) => self.git,
            _ => GitSetup::Existing,
        }
    }

    /// Choose how a plain folder uses Git (page 1's rows).
    pub fn select_git(&mut self, git: GitSetup) {
        if self.page == Page::Folder && self.offers().0.is_some() {
            if git != self.git {
                self.git = git;
                self.commit.reset();
            }
            self.focus = Field::Git;
            self.error = None;
        }
    }

    /// The plain folder whose files are to be counted now, once each; the
    /// host answers with [`Self::count_answer`].
    pub fn count_due(&mut self) -> Option<PathBuf> {
        self.offers().0?;
        let folder = self.check.as_ref()?.path.clone();
        self.count.due(&folder)
    }

    pub fn count_answer(&mut self, folder: &Path, files: Option<usize>) {
        self.count.answer(folder, files);
    }

    /// The lines under `choice` on page 1: none once the first commit's files
    /// are listed, or why it can't be made is: those need the room.
    pub fn git_lines(&self, choice: GitSetup) -> Vec<String> {
        if self.commit().is_some_and(|c| c.shown().is_some() || c.error().is_some()) {
            return Vec::new();
        }
        choice.lines(self.count.files())
    }

    /// "Step 2 of 4", or of 3 without Git.
    pub fn step_label(&self) -> String {
        self.page.step().label(self.git())
    }

    /// The folder whose first commit is to be read now, marked running; the
    /// host answers with [`Self::first_commit_answer`].
    pub fn first_commit_due(&mut self) -> Option<PathBuf> {
        self.commit.due()
    }

    /// The host read `folder`'s first commit: on to the Agent defaults, or
    /// page 1 shows what to look at.
    pub fn first_commit_answer(&mut self, folder: &Path, read: Result<FirstCommit, String>) {
        if self.commit.answer(folder, read) {
            self.go_to_defaults();
        } else if self.commit.shown().is_some() {
            self.focus = Field::CommitAnyway;
        }
        self.settle();
    }

    /// Page 1's look at the first commit: what to agree to, or why Git can't
    /// commit. `None` while Git isn't to be initialized.
    pub fn commit(&self) -> Option<&CommitGate> {
        (self.offers().0 == Some(GitSetup::Initialize)).then_some(&self.commit)
    }

    /// The folder check page 1's Continue asked for landed. A folder that
    /// can't be added shows why. A new folder brings its defaults to every
    /// step the user hasn't changed (the detected runner, the recommended
    /// board and settings location) and what page 1 asks (how a plain folder
    /// uses Git, whether to pick up a committed config), which it shows
    /// before the next Continue takes the answers. Returns what's next: [`Step::Continue`] (stay on
    /// page 1), [`Step::Submit`] (pick the committed config up), or
    /// [`Step::Validate`] (the host validates the name and path).
    pub fn folder_checked(&mut self, check: FolderCheck) -> Step {
        if self.page != Page::Folder {
            return Step::Continue;
        }
        if let Some(
            Problem::Empty | Problem::NotFound | Problem::NotDirectory | Problem::GitMissing | Problem::Unreadable(_),
        ) = &check.problem
        {
            self.error = Some(check.message());
            return Step::Continue;
        }
        let new_folder = self.check.as_ref().map(|c| &c.path) != Some(&check.path);
        if new_folder {
            let facts = &check.facts;
            if !self.chose_runner {
                self.picker = HarnessPicker::new(facts.recommended_runner(), None);
            }
            if !self.chose_issues {
                self.issues = facts.recommended_issues();
            }
            if !self.chose_mode {
                self.mode = facts.recommended_mode;
            }
            self.git = GitSetup::Initialize;
            self.pick_up = true;
            self.commit.reset();
        }
        let offers = check.facts.pick_up.is_some() || check.asks_about_git();
        let shown = self.offered.as_ref() == Some(&check.path);
        let picking_up = self.pick_up && check.facts.pick_up.is_some();
        self.check = Some(check);
        if offers && !shown {
            self.offered = self.check.as_ref().map(|c| c.path.clone());
            self.error = None;
            self.settle();
            self.focus = self.fields()[0];
            if let Some(f) = self.fields().into_iter().find(|f| matches!(f, Field::PickUp | Field::Git)) {
                self.focus = f;
            }
            return Step::Continue;
        }
        if picking_up {
            Step::Submit
        } else {
            Step::Validate
        }
    }

    /// The folder check page 1 last ran.
    pub fn check(&self) -> Option<&FolderCheck> {
        self.check.as_ref()
    }

    /// What page 1 asks about the folder in the path field, as shown: how a
    /// plain one uses Git (the choice), and whether to pick up the committed
    /// config.
    pub fn offers(&self) -> (Option<GitSetup>, Option<bool>) {
        let Some(check) = self.check.as_ref().filter(|c| self.offered.as_ref() == Some(&c.path)) else {
            return (None, None);
        };
        if self.detection_due().is_some() || check.path != absolute(&self.cwd, &self.root) {
            return (None, None);
        }
        let pick_up = check.facts.pick_up.is_some().then_some(self.pick_up);
        // A pick-up takes the committed config as it is.
        let git = (check.asks_about_git() && !(self.pick_up && pick_up.is_some())).then_some(self.git);
        (git, pick_up)
    }

    /// Page 3's choice.
    pub fn issues(&self) -> &IssuesChoice {
        &self.issues
    }

    /// Choose the board (page 3's rows).
    pub fn select_tracker(&mut self, tracker: Tracker) {
        if self.page == Page::Issues {
            self.issues.select(tracker);
            self.chose_issues = true;
            self.focus = Field::Tracker;
            self.error = None;
        }
    }

    /// The GitHub repo passed the preflight: on to the settings.
    pub fn preflight_passed(&mut self, repo: &str) {
        self.issues.preflight_passed(repo);
        if self.page == Page::Issues && self.issues.ready() {
            self.page = Page::Settings;
            self.focus = Field::Config;
        }
    }

    /// The GitHub repo failed the preflight with `message` (the fix to show).
    pub fn preflight_failed(&mut self, repo: &str, message: impl Into<String>) {
        self.issues.preflight_failed(repo, message);
    }

    /// The Linear read due now (Linear is chosen on page 3), marked running;
    /// the host answers with [`Self::linear_answer`]. Call until `None`.
    pub fn linear_due(&mut self) -> Option<LinearRequest> {
        if self.page != Page::Issues {
            return None;
        }
        self.issues.linear_due()
    }

    /// The host's answer to a [`Self::linear_due`] request. A preflight that
    /// passed moves on to the settings, as GitHub's does.
    pub fn linear_answer(&mut self, answer: LinearAnswer) {
        let preflight = matches!(answer, LinearAnswer::Preflight { .. });
        self.issues.linear_answer(answer);
        if preflight && self.page == Page::Issues && self.issues.ready() {
            self.page = Page::Settings;
            self.focus = Field::Config;
        }
        self.settle();
    }

    /// Pick the Linear team (a team menu row's value).
    pub fn select_linear_team(&mut self, team: &str) {
        if self.page == Page::Issues {
            self.issues.linear_mut().select_team(team);
            self.chose_issues = true;
            self.focus = Field::LinearTeam;
        }
    }

    /// Pick a Linear filter (a menu row's value; `None` or blank: none).
    pub fn select_linear_filter(&mut self, filter: Filter, value: Option<&str>) {
        if self.page == Page::Issues {
            self.issues.linear_mut().select_filter(filter, value);
            self.chose_issues = true;
            self.focus = Field::LinearFilter(filter);
        }
    }

    /// The Linear key field's Verify: check the pasted key and store it
    /// (the host runs the login from `linear_due`). False when nothing was
    /// sent (an empty field says so).
    pub fn verify_linear_key(&mut self) -> bool {
        self.page == Page::Issues && self.issues.linear_mut().submit_key()
    }

    /// "Change key…" on the Linear account row, and its Cancel.
    pub fn change_linear_key(&mut self) {
        self.issues.linear_mut().change_key();
    }

    pub fn cancel_linear_key(&mut self) {
        self.issues.linear_mut().cancel_change_key();
    }

    /// Ask Linear again for the lists whose read failed.
    pub fn retry_linear(&mut self) {
        self.issues.linear_mut().retry();
    }

    /// A Linear picker has rows to show.
    fn linear_menu(&self, field: Field) -> bool {
        let linear = self.issues.linear();
        match field {
            Field::LinearTeam => linear.teams().loaded().is_some(),
            Field::LinearFilter(filter) => linear.filter_options(filter).loaded().is_some(),
            _ => false,
        }
    }

    /// The answers [`Step::Submit`] creates: the checked folder with every
    /// step's choice, `None` before page 1's check.
    pub fn plan(&self) -> Option<NewProject> {
        let check = self.check.as_ref()?;
        let mut plan = NewProject::detected(check);
        if !self.name.trim().is_empty() {
            plan.name = self.name.trim().to_string();
        }
        plan.pick_up = self.pick_up && check.facts.pick_up.is_some();
        plan.git = self.git();
        if plan.git == GitSetup::Initialize {
            plan.commit_anyway = self.commit.agreed();
        }
        plan.defaults = self.picker.defaults();
        plan.issue_tracker = self.issues.config();
        plan.mode = self.mode;
        if plan.git == GitSetup::Without {
            plan = plan.without_git();
        }
        Some(plan)
    }

    /// The latest detection, possibly for an earlier root text while a new
    /// check is in flight.
    pub fn detected(&self) -> Option<Detected> {
        self.detected.as_ref().map(|(_, d)| *d)
    }

    /// The root text a detection is due for: `Some` when the last answer (if
    /// any) was for different text. The host checks it and calls
    /// [`Self::set_detected`].
    pub fn detection_due(&self) -> Option<String> {
        match &self.detected {
            Some((root, _)) if *root == self.root => None,
            _ => Some(self.root.clone()),
        }
    }

    /// Record a detection for `root`. An answer for text the user has since
    /// changed is still shown until a fresher one lands, and
    /// [`Self::detection_due`] keeps asking for the current text.
    pub fn set_detected(&mut self, root: &str, detected: Detected) {
        self.detected = Some((root.to_string(), detected));
    }

    /// The controls the page shows, in Tab order.
    pub fn fields(&self) -> Vec<Field> {
        let mut out = match self.page {
            Page::Folder => {
                let mut f = vec![Field::Name, Field::Root];
                let (git, pick_up) = self.offers();
                if pick_up.is_some() {
                    f.push(Field::PickUp);
                }
                if git.is_some() {
                    f.push(Field::Git);
                }
                if self.commit().is_some_and(|c| c.shown().is_some()) {
                    f.push(Field::CommitAnyway);
                }
                f
            }
            Page::Issues => {
                let mut f = vec![Field::Tracker];
                match self.issues.tracker() {
                    Tracker::Github => {
                        f.extend([Field::Repo, Field::Starter]);
                        if self.issues.starter().kind() == StarterKind::Labelled {
                            f.push(Field::StarterLabel);
                        }
                    }
                    Tracker::Linear => {
                        let linear = self.issues.linear();
                        if linear.needs_key() {
                            f.push(Field::LinearKey);
                        }
                        f.push(Field::LinearTeam);
                        if linear.team_option().is_some() {
                            f.extend(Filter::ALL.map(Field::LinearFilter));
                        }
                    }
                    Tracker::FileSystem => {}
                }
                f
            }
            Page::Defaults if self.picker.takes_model() => vec![Field::Harness, Field::Model],
            Page::Defaults => vec![Field::Harness],
            Page::Settings => vec![Field::Config],
        };
        out.extend([Field::Back, Field::Primary]);
        out
    }

    fn step_focus(&mut self, forward: bool) {
        let fields = self.fields();
        let at = fields.iter().position(|f| *f == self.focus).unwrap_or(0);
        let n = fields.len();
        self.focus = fields[if forward { (at + 1) % n } else { (at + n - 1) % n }];
    }

    /// Keep focus on a control the page shows.
    fn settle(&mut self) {
        let fields = self.fields();
        if !fields.contains(&self.focus) {
            self.focus = fields[0];
        }
    }

    // -----------------------------------------------------------------------
    // Page 2

    /// Choose the default runner. Its model starts on the runner's default.
    pub fn select_runner(&mut self, kind: RunnerKind) {
        if self.page == Page::Defaults {
            self.chose_runner = true;
            self.picker.set_runner(kind, None);
            self.error = None;
            self.settle();
        }
    }

    /// Choose the default model (`None` and blank are the runner's default).
    pub fn select_model(&mut self, model: Option<&str>) {
        if self.page == Page::Defaults {
            self.picker.set_model(model);
            self.error = None;
        }
    }

    /// ← → on a picker: its previous or next choice, in place.
    fn step_choice(&mut self, field: Field, forward: bool) {
        match field {
            Field::Harness => {
                let rows = self.picker.harnesses();
                let at = rows.iter().position(|h| h.selected).unwrap_or(0);
                let next = if forward { (at + 1).min(rows.len() - 1) } else { at.saturating_sub(1) };
                self.select_runner(rows[next].kind);
            }
            Field::Model => {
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

    // -----------------------------------------------------------------------
    // Buttons

    /// Back: page 1 cancels the form; pages 2 and 3 go back a page, keeping
    /// every value.
    pub fn back(&mut self) -> Step {
        self.error = None;
        match self.page {
            Page::Folder => return Step::Cancel,
            Page::Defaults => self.page = Page::Folder,
            Page::Issues => self.page = Page::Defaults,
            Page::Settings if self.git() == GitSetup::Without => self.page = Page::Defaults,
            Page::Settings => self.page = Page::Issues,
        }
        self.focus = Field::Primary;
        Step::Continue
    }

    /// The page's primary button: Continue (page 1 asks the host to check
    /// the folder first, and a GitHub board its preflight), then Create
    /// Project. A generic default runner is
    /// refused: a new project declares none (the orchestrator onboarding's
    /// refusal).
    pub fn primary(&mut self) -> Step {
        match self.page {
            Page::Folder => Step::Validate,
            Page::Defaults => {
                if self.picker.runner() == RunnerKind::Generic {
                    self.error = Some(RunnerSetupError::NotDeclared(RunnerKind::Generic).to_string());
                    return Step::Continue;
                }
                self.error = None;
                (self.page, self.focus) = match self.git() {
                    GitSetup::Without => (Page::Settings, Field::Config),
                    GitSetup::Existing | GitSetup::Initialize => (Page::Issues, Field::Tracker),
                };
                Step::Continue
            }
            Page::Issues => {
                if self.issues.ready() {
                    self.page = Page::Settings;
                    self.focus = Field::Config;
                    return Step::Continue;
                }
                if self.issues.tracker() == Tracker::Linear {
                    // The host runs the login or preflight from `linear_due`.
                    self.issues.press_linear();
                    return Step::Continue;
                }
                match self.issues.preflight_due() {
                    Some(repo) => Step::Preflight(repo),
                    None => Step::Continue,
                }
            }
            Page::Settings => Step::Submit,
        }
    }

    /// Feed one key. Esc cancels and Enter presses the primary button from
    /// any control; Tab / BackTab cycle the page's controls; a text field
    /// takes typed characters and Backspace; Space presses the focused
    /// button or opens the focused picker; on a picker ← → step its choice,
    /// on the location Space or an arrow flips it. Any edit clears a stale
    /// error.
    pub fn handle_key(&mut self, chord: KeyChord) -> Step {
        self.settle();
        let bare = chord.mods == Mods::NONE;
        match chord.code {
            Key::Esc => Step::Cancel,
            Key::Enter => self.primary(),
            Key::Tab => {
                self.step_focus(true);
                Step::Continue
            }
            Key::BackTab => {
                self.step_focus(false);
                Step::Continue
            }
            _ => match self.focus {
                Field::Name => {
                    edit_text(&mut self.name, &mut self.error, chord);
                    Step::Continue
                }
                Field::Root => {
                    edit_text(&mut self.root, &mut self.error, chord);
                    Step::Continue
                }
                Field::Config => {
                    if toggle_config(&mut self.mode, &mut self.error, chord) {
                        self.chose_mode = true;
                    }
                    Step::Continue
                }
                Field::Tracker => match chord.code {
                    Key::Char(' ') | Key::Right | Key::Down if bare => {
                        self.toggle(Field::Tracker);
                        Step::Continue
                    }
                    Key::Left | Key::Up if bare => {
                        self.issues.step(false);
                        self.chose_issues = true;
                        self.error = None;
                        Step::Continue
                    }
                    _ => Step::Continue,
                },
                Field::Git | Field::PickUp | Field::CommitAnyway => match chord.code {
                    Key::Char(' ') | Key::Left | Key::Right | Key::Up | Key::Down if bare => {
                        self.toggle(self.focus);
                        Step::Continue
                    }
                    _ => Step::Continue,
                },
                Field::LinearKey => {
                    let mut key = self.issues.linear().key_input().to_string();
                    edit_text(&mut key, &mut self.error, chord);
                    self.issues.linear_mut().set_key_input(key);
                    Step::Continue
                }
                Field::LinearTeam | Field::LinearFilter(_) => match chord.code {
                    Key::Char(' ') if bare => self.click(self.focus),
                    Key::Up | Key::Down | Key::Left | Key::Right if bare => {
                        let forward = matches!(chord.code, Key::Down | Key::Right);
                        self.chose_issues = true;
                        match self.focus {
                            Field::LinearTeam => self.issues.linear_mut().step_team(forward),
                            Field::LinearFilter(filter) => self.issues.linear_mut().step_filter(filter, forward),
                            _ => {}
                        }
                        Step::Continue
                    }
                    _ => Step::Continue,
                },
                Field::Repo => {
                    let mut repo = self.issues.repo().to_string();
                    edit_text(&mut repo, &mut self.error, chord);
                    self.issues.set_repo(repo);
                    Step::Continue
                }
                Field::Starter => match chord.code {
                    Key::Char(' ') | Key::Right | Key::Down | Key::Left | Key::Up if bare => {
                        self.issues.starter_mut().step(!matches!(chord.code, Key::Left | Key::Up));
                        self.chose_issues = true;
                        self.error = None;
                        Step::Continue
                    }
                    _ => Step::Continue,
                },
                Field::StarterLabel => {
                    let mut label = self.issues.starter().label().to_string();
                    edit_text(&mut label, &mut self.error, chord);
                    if label != self.issues.starter().label() {
                        self.issues.starter_mut().set_label(&label);
                        self.chose_issues = true;
                    }
                    Step::Continue
                }
                Field::Harness | Field::Model => match chord.code {
                    Key::Char(' ') if bare => self.click(self.focus),
                    Key::Left | Key::Up if bare => {
                        self.step_choice(self.focus, false);
                        Step::Continue
                    }
                    Key::Right | Key::Down if bare => {
                        self.step_choice(self.focus, true);
                        Step::Continue
                    }
                    _ => Step::Continue,
                },
                Field::Back | Field::Primary => match chord.code {
                    Key::Char(' ') if bare => self.click(self.focus),
                    Key::Left | Key::Up if bare => {
                        self.step_focus(false);
                        Step::Continue
                    }
                    Key::Right | Key::Down if bare => {
                        self.step_focus(true);
                        Step::Continue
                    }
                    _ => Step::Continue,
                },
            },
        }
    }

    /// Move focus to `field`.
    pub fn set_focus(&mut self, field: Field) {
        self.focus = field;
    }

    /// A click on a control (or Space on it): focus it, and press a button,
    /// open a picker's menu, or flip the location (a click on the location
    /// once it has focus flips it, as Space would).
    pub fn click(&mut self, field: Field) -> Step {
        if !self.fields().contains(&field) {
            return Step::Continue;
        }
        let refocus = self.focus == field;
        self.focus = field;
        match field {
            Field::Back => self.back(),
            Field::Primary => self.primary(),
            Field::Harness | Field::Model => Step::Menu(field),
            Field::LinearTeam | Field::LinearFilter(_) if self.linear_menu(field) => Step::Menu(field),
            Field::LinearTeam | Field::LinearFilter(_) => Step::Continue,
            Field::Config => {
                if refocus {
                    self.mode = flip(self.mode);
                    self.chose_mode = true;
                }
                self.error = None;
                Step::Continue
            }
            Field::Git | Field::PickUp | Field::CommitAnyway => {
                self.toggle(field);
                Step::Continue
            }
            Field::Tracker => {
                if refocus {
                    self.toggle(field);
                }
                Step::Continue
            }
            Field::Name | Field::Root | Field::Repo | Field::Starter | Field::StarterLabel | Field::LinearKey => {
                self.error = None;
                Step::Continue
            }
        }
    }

    /// Pick the board rule a GitHub board starts with; the label option goes
    /// on to its label.
    pub fn select_starter(&mut self, kind: StarterKind) {
        if self.page == Page::Issues && self.issues.tracker() == Tracker::Github {
            self.issues.starter_mut().select(kind);
            self.chose_issues = true;
            self.error = None;
            self.focus = if kind == StarterKind::Labelled { Field::StarterLabel } else { Field::Starter };
        }
    }

    /// Flip a toggle: page 1's choice and offer, page 3's board.
    fn toggle(&mut self, field: Field) {
        match field {
            Field::Git => self.select_git(self.git.other()),
            Field::CommitAnyway => self.commit.toggle_anyway(),
            Field::PickUp => {
                self.pick_up = !self.pick_up;
                self.commit.reset();
                self.settle();
            }
            Field::Tracker => {
                self.issues.step(true);
                self.chose_issues = true;
            }
            _ => return,
        }
        self.error = None;
    }

    /// Pick where settings live (page 4's rows).
    pub fn select_mode(&mut self, mode: ConfigMode) {
        if self.page == Page::Settings {
            self.chose_mode = true;
            self.mode = mode;
            self.focus = Field::Config;
        }
    }

    /// The "Folder / id:" preview: the derived slug and where its config will
    /// be written, or `None` while the name has nothing to build an id from.
    pub fn preview(&self) -> Option<(String, String)> {
        let slug = derived_slug(&self.name)?;
        let path = match self.mode {
            ConfigMode::Global => format!("~/.shelbi/projects/{slug}.yaml"),
            ConfigMode::InRepo => "<repo>/.shelbi/project.yaml".to_string(),
        };
        Some((slug, path))
    }
}

/// Slugify the entered name the way the scaffolder will. `None` when it has
/// no `[a-z0-9]` to build an id from.
pub fn derived_slug(name: &str) -> Option<String> {
    shelbi_core::normalize_project_name(name.trim()).ok()
}

fn edit_text(buf: &mut String, error: &mut Option<String>, chord: KeyChord) {
    if let Some(c) = typed_char(&chord) {
        buf.push(c);
        *error = None;
    } else if chord.code == Key::Backspace {
        buf.pop();
        *error = None;
    }
}

/// Flip the location on Space or an arrow: `true` when it flipped.
fn toggle_config(mode: &mut ConfigMode, error: &mut Option<String>, chord: KeyChord) -> bool {
    if matches!(
        chord.code,
        Key::Left | Key::Right | Key::Up | Key::Down | Key::Char(' ')
    ) {
        *mode = flip(*mode);
        *error = None;
        return true;
    }
    false
}

/// The path field's text as the check resolves it.
fn absolute(cwd: &Path, root: &str) -> PathBuf {
    let raw = root.trim();
    let expanded = match raw.strip_prefix("~/") {
        Some(rest) => dirs_home().map(|h| h.join(rest)),
        None if raw == "~" => dirs_home(),
        None => None,
    }
    .unwrap_or_else(|| PathBuf::from(raw));
    if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    }
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn flip(mode: ConfigMode) -> ConfigMode {
    match mode {
        ConfigMode::InRepo => ConfigMode::Global,
        ConfigMode::Global => ConfigMode::InRepo,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::test_keys::{ch, ctrl, key};

    fn form() -> Form {
        Form::new(Path::new("/tmp/alpha"))
    }

    /// The host's folder check for `path`: a git repo with `facts`.
    fn checked(path: &str, repo: crate::new_project::Repo, facts: crate::new_project::Facts) -> FolderCheck {
        let path = PathBuf::from(path);
        FolderCheck {
            in_repo_dir: path.join(".shelbi"),
            name: crate::new_project::folder_name(&path),
            slug: crate::new_project::folder_name(&path),
            path,
            repo: Some(repo),
            problem: None,
            global_dir: None,
            facts,
        }
    }

    /// `f` past page 1, its name and path validated.
    fn on_defaults() -> Form {
        let mut f = form();
        for c in "acme".chars() {
            f.handle_key(ch(c));
        }
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Validate);
        assert_eq!(f.page(), Page::Folder, "it waits for the host");
        let check = checked("/tmp/alpha", crate::new_project::Repo::Git, Default::default());
        assert_eq!(f.folder_checked(check), Step::Validate, "no offers: the host validates");
        f.folder_valid();
        f
    }

    #[test]
    fn new_prefills_the_root_and_defaults_to_claude_and_global() {
        let f = form();
        assert_eq!(f.page(), Page::Folder);
        assert_eq!(f.step_label(), "Step 1 of 4");
        assert_eq!(f.name(), "");
        assert_eq!(f.root(), "/tmp/alpha");
        assert_eq!(f.mode(), ConfigMode::Global);
        assert_eq!(f.defaults(), AgentDefaults::default());
        assert_eq!(f.focus(), Field::Name);
        assert_eq!(f.detection_due().as_deref(), Some("/tmp/alpha"));
    }

    #[test]
    fn the_pages_are_folder_then_agent_defaults_then_issues_then_settings() {
        let mut f = on_defaults();
        assert_eq!(f.page(), Page::Defaults);
        assert_eq!(f.page().title(), "Agent defaults");
        assert_eq!(f.page().intro(), Some("Choose the provider and model that agents should use by default."));
        assert_eq!(f.step_label(), "Step 2 of 4");
        assert_eq!(f.focus(), Field::Harness);
        assert_eq!(f.fields(), [Field::Harness, Field::Model, Field::Back, Field::Primary]);
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Continue);
        assert_eq!(f.page(), Page::Issues);
        assert_eq!(f.page().title(), "Where should issues live?");
        assert_eq!(f.step_label(), "Step 3 of 4");
        assert_eq!(f.fields(), [Field::Tracker, Field::Back, Field::Primary], "no GitHub origin: the file system");
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Continue);
        assert_eq!(f.page(), Page::Settings);
        assert_eq!(f.page().title(), "Where should settings live?");
        assert_eq!(f.step_label(), "Step 4 of 4");
        assert_eq!(f.page().primary(), "Create Project");
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Submit);
    }

    #[test]
    fn linear_on_page_three_needs_a_team_and_its_preflight() {
        use crate::linear_setup::{LinearAnswer, LinearFailure, PickOption, TEAM_REQUIRED};
        let mut f = on_defaults();
        f.primary();
        assert_eq!(f.page(), Page::Issues);
        // From the file system, ← reaches Linear (the cards wrap).
        f.handle_key(key(Key::Left));
        assert_eq!(f.issues().tracker(), Tracker::Linear);
        assert_eq!(f.linear_due(), Some(LinearRequest::Teams));
        f.linear_answer(LinearAnswer::Teams(Err(LinearFailure::MissingKey("no key".into()))));
        assert_eq!(f.fields(), [Field::Tracker, Field::LinearKey, Field::LinearTeam, Field::Back, Field::Primary]);
        f.set_focus(Field::LinearKey);
        for c in "lin_api_x".chars() {
            f.handle_key(ch(c));
        }
        assert_eq!(f.issues().linear().key_input(), "lin_api_x");
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Continue);
        assert!(matches!(f.linear_due(), Some(LinearRequest::Login(_))));
        f.linear_answer(LinearAnswer::Login(Ok("ada".into())));
        assert_eq!(f.linear_due(), Some(LinearRequest::Teams));
        let eng = PickOption { id: "team-eng".into(), value: "ENG".into(), label: "ENG".into(), detail: None };
        f.linear_answer(LinearAnswer::Teams(Ok(vec![eng])));

        assert_eq!(f.handle_key(key(Key::Enter)), Step::Continue);
        assert_eq!((f.page(), f.error()), (Page::Issues, Some(TEAM_REQUIRED)));
        assert_eq!(f.click(Field::LinearTeam), Step::Menu(Field::LinearTeam));
        f.select_linear_team("ENG");
        assert_eq!(f.linear_due(), Some(LinearRequest::TeamLists { team_id: "team-eng".into() }));
        assert!(f.fields().contains(&Field::LinearFilter(Filter::Label)));
        f.handle_key(key(Key::Enter));
        let Some(LinearRequest::Preflight(conn)) = f.linear_due() else { panic!("preflight due") };
        f.linear_answer(LinearAnswer::Preflight { connection: conn, result: Ok("ENG".into()) });
        assert_eq!(f.page(), Page::Settings);
        assert_eq!(f.plan().unwrap().issue_tracker.connection_blocks(), vec!["linear"]);
    }

    #[test]
    fn back_and_continue_keep_every_choice() {
        let mut f = on_defaults();
        assert_eq!(f.click(Field::Harness), Step::Menu(Field::Harness));
        f.select_runner(RunnerKind::Codex);
        f.select_model(Some("gpt-5"));
        f.primary();
        f.primary();
        f.select_mode(ConfigMode::InRepo);
        assert_eq!(f.back(), Step::Continue);
        assert_eq!(f.page(), Page::Issues);
        assert_eq!(f.back(), Step::Continue);
        assert_eq!(f.page(), Page::Defaults);
        assert_eq!(f.click(Field::Back), Step::Continue);
        assert_eq!(f.page(), Page::Folder);
        assert_eq!(f.name(), "acme");
        assert_eq!(f.back(), Step::Cancel, "page 1's Back cancels");
        f.folder_valid();
        assert_eq!(f.defaults(), AgentDefaults { runner: RunnerKind::Codex, model: Some("gpt-5".into()) });
        f.primary();
        assert_eq!(f.mode(), ConfigMode::InRepo);
        // The same folder checked again keeps every choice.
        f.back();
        f.back();
        f.back();
        let check = checked("/tmp/alpha", crate::new_project::Repo::Git, Default::default());
        assert_eq!(f.folder_checked(check), Step::Validate);
        assert_eq!(f.defaults().runner, RunnerKind::Codex);
        assert_eq!(f.mode(), ConfigMode::InRepo);
    }

    #[test]
    fn arrows_step_a_focused_picker() {
        let mut f = on_defaults();
        f.handle_key(key(Key::Right));
        assert_eq!(f.picker().runner(), RunnerKind::Codex);
        f.handle_key(key(Key::Tab));
        assert_eq!(f.focus(), Field::Model);
        f.handle_key(key(Key::Right));
        assert_eq!(f.picker().model(), Some("gpt-5"));
        f.handle_key(key(Key::Left));
        assert_eq!(f.picker().model(), None);
        assert_eq!(f.handle_key(ch(' ')), Step::Menu(Field::Model));
        f.handle_key(key(Key::BackTab));
        f.handle_key(key(Key::Right));
        assert_eq!(f.picker().runner(), RunnerKind::OpenCode);
        assert_eq!(f.fields(), [Field::Harness, Field::Model, Field::Back, Field::Primary], "OpenCode takes a model");
        f.handle_key(key(Key::Right));
        assert_eq!(f.picker().runner(), RunnerKind::Grok);
        assert_eq!(f.fields(), [Field::Harness, Field::Model, Field::Back, Field::Primary], "Grok takes a model");
        f.handle_key(key(Key::Right));
        assert_eq!(f.picker().runner(), RunnerKind::Antigravity);
        assert_eq!(f.fields(), [Field::Harness, Field::Model, Field::Back, Field::Primary], "Antigravity takes a model");
        f.handle_key(key(Key::Right));
        assert_eq!(f.picker().runner(), RunnerKind::Pi);
        assert_eq!(f.fields(), [Field::Harness, Field::Model, Field::Back, Field::Primary], "Pi takes a model");
        f.handle_key(key(Key::Right));
        assert_eq!(f.picker().runner(), RunnerKind::Generic);
        assert_eq!(f.fields(), [Field::Harness, Field::Back, Field::Primary], "no model to pick");
        assert_eq!(f.model_note().as_deref(), Some("Generic runners take no model."));
    }

    #[test]
    fn a_generic_default_is_refused() {
        let mut f = on_defaults();
        f.select_runner(RunnerKind::Generic);
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Continue);
        assert_eq!(f.page(), Page::Defaults);
        assert!(f.error().is_some_and(|e| e.contains("generic")));
        f.select_runner(RunnerKind::Claude);
        assert_eq!(f.error(), None);
    }

    #[test]
    fn a_validation_error_shows_on_page_one() {
        let mut f = on_defaults();
        f.primary();
        f.set_error("taken");
        assert_eq!((f.page(), f.focus(), f.error()), (Page::Folder, Field::Name, Some("taken")));
        f.handle_key(ch('x'));
        assert_eq!(f.error(), None, "an edit clears it");
    }

    #[test]
    fn tab_and_back_tab_cycle_the_pages_controls() {
        let mut f = form();
        f.handle_key(key(Key::Tab));
        assert_eq!(f.focus(), Field::Root);
        f.handle_key(key(Key::Tab));
        assert_eq!(f.focus(), Field::Back);
        f.handle_key(key(Key::Tab));
        assert_eq!(f.focus(), Field::Primary);
        f.handle_key(key(Key::Tab));
        assert_eq!(f.focus(), Field::Name);
        f.handle_key(key(Key::BackTab));
        assert_eq!(f.focus(), Field::Primary);
        assert_eq!(f.handle_key(ch(' ')), Step::Validate, "Space presses it");
    }

    #[test]
    fn typing_edits_the_focused_field_only() {
        let mut f = form();
        for c in "My App".chars() {
            let mods = if c.is_ascii_uppercase() { Mods::SHIFT } else { Mods::NONE };
            f.handle_key(KeyChord::new(Key::Char(c), mods));
        }
        f.handle_key(ctrl('a'));
        assert_eq!(f.name(), "My App");
        f.handle_key(key(Key::Backspace));
        assert_eq!(f.name(), "My Ap");
        f.handle_key(key(Key::Tab));
        f.handle_key(ch('/'));
        assert_eq!(f.root(), "/tmp/alpha/");
        assert_eq!(f.detection_due().as_deref(), Some("/tmp/alpha/"));
    }

    #[test]
    fn config_toggles_and_never_types() {
        let mut f = on_defaults();
        f.primary();
        f.primary();
        assert_eq!(f.focus(), Field::Config);
        f.handle_key(ch(' '));
        assert_eq!(f.mode(), ConfigMode::InRepo);
        f.handle_key(key(Key::Left));
        assert_eq!(f.mode(), ConfigMode::Global);
        f.handle_key(ch('x'));
        assert_eq!(f.name(), "acme");
        assert_eq!(f.root(), "/tmp/alpha");
    }

    #[test]
    fn esc_cancels_from_any_page() {
        let mut f = on_defaults();
        assert_eq!(f.handle_key(key(Key::Esc)), Step::Cancel);
        f.primary();
        assert_eq!(f.handle_key(key(Key::Esc)), Step::Cancel);
    }

    #[test]
    fn detection_is_due_until_answered_for_the_current_root() {
        let mut f = form();
        f.set_detected("/tmp/alpha", Detected::GitRepo);
        assert_eq!(f.detection_due(), None);
        assert_eq!(f.detected(), Some(Detected::GitRepo));
        f.handle_key(key(Key::Tab));
        f.handle_key(ch('x'));
        // The stale answer still shows while the new one is due.
        assert_eq!(f.detected(), Some(Detected::GitRepo));
        assert_eq!(f.detection_due().as_deref(), Some("/tmp/alphax"));
        f.set_detected("/tmp/alphax", Detected::NotFound);
        assert_eq!(f.detection_due(), None);
        assert_eq!(f.detected().map(Detected::message), Some("Detected: path not found"));
    }

    #[test]
    fn the_preview_follows_the_name_and_location() {
        let mut f = form();
        assert_eq!(f.preview(), None);
        for c in "web app".chars() {
            f.handle_key(ch(c));
        }
        let (slug, path) = f.preview().unwrap();
        assert_eq!(slug, "web-app");
        assert_eq!(path, "~/.shelbi/projects/web-app.yaml");
        f.folder_valid();
        f.primary();
        f.primary();
        f.click(Field::Config);
        assert_eq!(f.mode(), ConfigMode::InRepo, "a click on the focused location flips it");
        assert_eq!(f.preview().unwrap().1, "<repo>/.shelbi/project.yaml");
    }

    #[test]
    fn a_folders_defaults_seed_the_later_steps() {
        use crate::new_project::{Facts, Repo};
        let mut f = form();
        f.handle_key(ch('a'));
        f.handle_key(key(Key::Enter));
        let facts = Facts {
            default_branch: "trunk".into(),
            remote: Some("git@github.com:acme/app.git".into()),
            github_repo: Some("acme/app".into()),
            recommended_mode: ConfigMode::InRepo,
            mode_reason: "origin remote + 2 committers".into(),
            runners: vec![RunnerKind::Codex],
            ..Facts::default()
        };
        assert_eq!(f.folder_checked(checked("/tmp/alpha", Repo::Git, facts)), Step::Validate);
        f.folder_valid();
        assert_eq!(f.defaults().runner, RunnerKind::Codex, "the detected install");
        f.primary();
        assert_eq!(f.issues().tracker(), Tracker::Github, "a GitHub origin");
        assert_eq!(f.fields(), [Field::Tracker, Field::Repo, Field::Starter, Field::Back, Field::Primary]);
        // Labelled needs its label before Continue checks the repo.
        f.select_starter(StarterKind::Labelled);
        assert_eq!(f.focus(), Field::StarterLabel);
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Continue);
        assert_eq!(f.error(), Some(crate::tracker_connect::starter::LABEL_REQUIRED));
        f.handle_key(ch('x'));
        assert_eq!(f.error(), None);
        assert_eq!(f.issues().config().github.unwrap().rules[0].name, "Labelled x");
        f.select_starter(StarterKind::Mine);
        f.handle_key(key(Key::Left));
        assert_eq!(f.issues().starter().kind(), StarterKind::Everything);
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Preflight("acme/app".into()));
        assert_eq!(f.page(), Page::Issues, "it waits for the preflight");
        f.preflight_failed("acme/app", "gh is not signed in");
        assert_eq!(f.error(), Some("gh is not signed in"));
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Preflight("acme/app".into()), "Continue retries");
        f.preflight_passed("acme/app");
        assert_eq!(f.page(), Page::Settings);
        assert_eq!(f.mode(), ConfigMode::InRepo, "the recommendation");
        let plan = f.plan().unwrap();
        assert_eq!(plan.default_branch, "trunk");
        assert_eq!(plan.remote.as_deref(), Some("git@github.com:acme/app.git"));
        assert_eq!(plan.issue_tracker.github.unwrap().repo, "acme/app");
        assert_eq!(plan.name, "a");
        assert_eq!(plan.mode, ConfigMode::InRepo);
    }

    #[test]
    fn page_one_shows_the_offers_before_continuing() {
        use crate::new_project::{Facts, PickUp, Repo};
        // Not a repo: offer to initialize one, on.
        let mut f = form();
        f.set_detected("/tmp/alpha", Detected::NotGitRepo);
        f.handle_key(ch('a'));
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Validate);
        let plain = checked("/tmp/alpha", Repo::NotGit, Facts::default());
        assert_eq!(f.folder_checked(plain.clone()), Step::Continue, "the offer shows first");
        assert_eq!(f.offers(), (Some(GitSetup::Initialize), None), "Git is the default");
        assert_eq!(f.focus(), Field::Git);
        assert_eq!((f.count_due(), f.count_due()), (Some("/tmp/alpha".into()), None), "counted once");
        f.count_answer(Path::new("/tmp/alpha"), Some(42));
        assert_eq!(f.git_lines(GitSetup::Initialize)[1], "Commits the 42 files already here.");
        f.handle_key(key(Key::Down));
        assert_eq!(f.offers(), (Some(GitSetup::Without), None), "an arrow moves the choice");
        f.handle_key(ch(' '));
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Validate);
        assert_eq!(f.folder_checked(plain), Step::Validate, "the next Continue takes it");
        f.folder_valid();
        assert_eq!(f.plan().unwrap().git, GitSetup::Initialize);
        // It reads what the first commit would hold, and asks about a secret.
        let alpha = PathBuf::from("/tmp/alpha");
        let secret = FirstCommit { files: 1, gitignore: true, secrets: vec![".env".into()], ..FirstCommit::default() };
        assert_eq!((f.page(), f.first_commit_due()), (Page::Folder, Some(alpha.clone())));
        f.first_commit_answer(&alpha, Ok(secret.clone()));
        assert_eq!((f.page(), f.focus()), (Page::Folder, Field::CommitAnyway));
        f.handle_key(ch(' '));
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Validate);
        assert_eq!(f.folder_checked(checked("/tmp/alpha", Repo::NotGit, Facts::default())), Step::Validate);
        f.folder_valid();
        f.first_commit_due().unwrap();
        f.first_commit_answer(&alpha, Ok(secret));
        assert_eq!(f.page(), Page::Defaults);
        assert_eq!(f.plan().unwrap().commit_anyway, [".env"]);

        // A committed config: offer to pick it up, which creates from page 1.
        let mut f = form();
        f.set_detected("/tmp/alpha", Detected::GitRepo);
        let facts = Facts {
            pick_up: Some(PickUp { name: "team".into(), config: "/tmp/alpha/.shelbi/project.yaml".into(), no_git: false }),
            ..Facts::default()
        };
        let clone = checked("/tmp/alpha", Repo::Git, facts);
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Validate);
        assert_eq!(f.folder_checked(clone.clone()), Step::Continue);
        assert_eq!(f.offers(), (None, Some(true)));
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Validate);
        assert_eq!(f.folder_checked(clone.clone()), Step::Submit);
        let plan = f.plan().unwrap();
        assert!(plan.pick_up);
        assert_eq!(plan.name, "alpha", "an empty name keeps the check's");
        // Declined: the usual steps follow.
        f.click(Field::PickUp);
        assert_eq!(f.offers(), (None, Some(false)));
        assert_eq!(f.folder_checked(clone), Step::Validate);
        assert!(!f.plan().unwrap().pick_up);
    }

    #[test]
    fn without_git_there_is_no_first_commit_no_issues_page_and_local_issues() {
        use crate::new_project::{Facts, Repo};
        let mut f = form();
        f.set_detected("/tmp/alpha", Detected::NotGitRepo);
        f.handle_key(ch('a'));
        f.handle_key(key(Key::Enter));
        let plain = checked("/tmp/alpha", Repo::NotGit, Facts::default());
        assert_eq!(f.folder_checked(plain.clone()), Step::Continue);
        f.select_git(GitSetup::Without);
        assert_eq!(f.step_label(), "Step 1 of 3");
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Validate);
        assert_eq!(f.folder_checked(plain), Step::Validate);
        f.folder_valid();
        assert_eq!(f.first_commit_due(), None, "nothing to commit");
        assert_eq!((f.page(), f.step_label().as_str()), (Page::Defaults, "Step 2 of 3"));
        f.handle_key(key(Key::Enter));
        assert_eq!((f.page(), f.focus(), f.step_label().as_str()), (Page::Settings, Field::Config, "Step 3 of 3"));
        f.back();
        assert_eq!(f.page(), Page::Defaults);
        f.primary();
        assert_eq!(f.handle_key(key(Key::Enter)), Step::Submit);
        let plan = f.plan().unwrap();
        assert_eq!((plan.git, plan.mode), (GitSetup::Without, ConfigMode::Global));
        assert_eq!(plan.issue_tracker, shelbi_core::IssueTrackerConfig::default());
    }

    #[test]
    fn a_missing_folder_fails_on_page_one() {
        let mut f = form();
        f.handle_key(key(Key::Enter));
        let gone = FolderCheck::failed("/tmp/alpha".into(), Problem::NotFound);
        assert_eq!(f.folder_checked(gone), Step::Continue);
        assert_eq!(f.error(), Some("This folder doesn't exist."));
        assert_eq!(f.page(), Page::Folder);

        // So does a repository with no Git to read it with.
        let unread = FolderCheck::failed("/tmp/alpha".into(), Problem::GitMissing);
        assert_eq!(f.folder_checked(unread), Step::Continue);
        assert!(f.error().unwrap().starts_with("This folder is a Git repository, but Git isn't installed."));
        assert_eq!(f.page(), Page::Folder);
    }
}
