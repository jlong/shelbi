//! Settings ▸ Project's shared form (`settings-properties-page`; the page
//! was named Properties until `settings-project-rename`): the
//! project YAML's own settings, the ones no other project page covers.
//!
//! ```text
//!  Project
//!  Name, repository and defaults for this project.
//!
//!  Details
//!    Name                                         [ Shelbi                ]
//!    Renaming keeps the project's ID.
//!    Icon                 [▣] site/public/favicon.svg  [Choose…] [Remove]
//!    Shows on the project's tab.
//!    Dark icon            [▣] Same as Icon             [Choose…]
//!    Repository                                   [ git@github.com:jlong… ]
//!    Default branch                               [ main                  ]
//!    Where workspace branches start, unless a workflow sets its own.
//!    Default workflow                             [ task                ⇅ ]
//!    For new issues that don't name one.
//!    Code host                                    [ Automatic           ⇅ ]
//!    Automatic reads the repository's origin. Local git merges without
//!    pull requests.
//!    (or, in the help's place, what's wrong:
//!    ⚠ Not signed in to GitHub. Run `gh auth login`, then check again.)
//!
//!  Polling
//!    Check workspaces every                                   [   5   sec ]
//!    Check GitHub for merged pull requests every              [ 900   sec ]
//!    0 turns it off.
//! ```
//!
//! The icons are the desktop's, which is where a project's tab is.
//!
//! The desktop draws both groups as sections. The TUI keeps Polling under
//! an Advanced disclosure ([`ADVANCED_LABEL`], [`PropertiesForm::advanced_open`])
//! and the file's path under the title ([`PropertiesForm::subtitle`]), where
//! the desktop has its header's ⋯ menu.
//!
//! The values live beside `default_workflow:` and `orchestrator.awareness:`,
//! so the form loads and saves them through the project's
//! [`WorkflowConfig`] ([`WorkflowConfig::properties`],
//! [`WorkflowConfig::set_properties`]): one hash-checked, comment-preserving
//! plan sent to the daemon that owns the project, here or on the far
//! machine.
//!
//! The project YAML's `editor:` isn't on the page: nothing in Shelbi reads
//! it (every editor launch uses Settings ▸ General's), and a save leaves it
//! as the file has it.
//!
//! Saving works as the General and Workflows pages' do: there is no Save
//! button. A text field saves when it's committed (Enter, or focus leaving
//! it); a picker saves when a choice is made. Each value is checked first
//! ([`project_properties::check`]); one that's refused keeps its text, shows
//! its error under the field, and isn't written, while the other fields'
//! changes still save. The project file is checked as `shelbi config lint`
//! would before it's written (the state layer refuses a file the loader
//! wouldn't take), so nothing invalid lands on disk. Saves run one at a
//! time; a commit made while one is in flight is saved when it lands
//! ([`PropertiesForm::saved_result`] hands it back).
//!
//! The issue tracker has a page of its own, Settings ▸ Issues, over its own
//! form ([`crate::settings::tracker`]): a connection isn't a YAML edit, so
//! it saves on Connect, not as each field is committed.
//!
//! Toolkit-free: the desktop app's and the TUI's Properties pages draw
//! [`PropertiesForm`] with the labels here.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use shelbi_core::{GitHost, IconSetting, ProjectIcon};
use shelbi_state::git_host::{self, Capabilities};
use shelbi_state::project_properties::{self, Field, Properties};
use shelbi_state::workflow_config::WorkflowConfig;

use crate::settings::orchestrator::SaveStatus;
use crate::settings::store::{self, ConfigStore};
use crate::settings::summary::display_path;

/// The page's title.
pub const TITLE: &str = "Project";
/// The first section: the project's name, remote, branch and workflow.
pub const DETAILS_SECTION: &str = "Details";
/// The second section: the two intervals (the TUI's Advanced).
pub const POLLING_SECTION: &str = "Polling";
/// The Advanced group's disclosure (the TUI's; the desktop shows Polling
/// as a section).
pub const ADVANCED_LABEL: &str = "Advanced";
/// The unit after an interval field (the TUI's).
pub const SECONDS: &str = "seconds";
/// The unit inside an interval field (the desktop's number field).
pub const SECONDS_UNIT: &str = "sec";

/// A field the page edits as text. The Default workflow is a picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Text {
    Label,
    Repository,
    DefaultBranch,
    PollInterval,
    ReconcileInterval,
}

/// The text fields, top to bottom: the main group, then Advanced's.
pub const TEXTS: [Text; 5] = [
    Text::Label,
    Text::Repository,
    Text::DefaultBranch,
    Text::PollInterval,
    Text::ReconcileInterval,
];

impl Text {
    /// The field's label. The intervals' read as a sentence with their
    /// value ("Check workspaces every 5 sec").
    pub fn label(self) -> &'static str {
        match self {
            Text::Label => "Name",
            Text::Repository => "Repository",
            Text::DefaultBranch => "Default branch",
            Text::PollInterval => "Check workspaces every",
            Text::ReconcileInterval => "Check GitHub for merged pull requests every",
        }
    }

    /// The line under the field, where the label doesn't say it all.
    pub fn help(self) -> Option<&'static str> {
        match self {
            Text::Label => Some("Renaming keeps the project’s ID."),
            Text::Repository | Text::PollInterval => None,
            Text::DefaultBranch => Some("Where workspace branches start, unless a workflow sets its own."),
            Text::ReconcileInterval => Some("0 turns it off."),
        }
    }

    /// Whether its value is code, set in the monospace face (a remote, a
    /// branch name).
    pub fn mono(self) -> bool {
        matches!(self, Text::Repository | Text::DefaultBranch)
    }

    /// Whether it sits under Advanced.
    pub fn advanced(self) -> bool {
        matches!(self, Text::PollInterval | Text::ReconcileInterval)
    }

    /// Whether it holds a number of seconds.
    pub fn numeric(self) -> bool {
        self.advanced()
    }

    fn field(self) -> Field {
        match self {
            Text::Label => Field::Label,
            Text::Repository => Field::GithubUrl,
            Text::DefaultBranch => Field::DefaultBranch,
            Text::PollInterval => Field::PollInterval,
            Text::ReconcileInterval => Field::ReconcileInterval,
        }
    }

    fn of(field: Field) -> Option<Text> {
        TEXTS.into_iter().find(|t| t.field() == field)
    }

    /// The field's text for `p`.
    fn shown(self, p: &Properties) -> String {
        match self {
            Text::Label => p.label.clone().unwrap_or_default(),
            Text::Repository => p.github_url.clone().unwrap_or_default(),
            Text::DefaultBranch => p.default_branch.clone(),
            Text::PollInterval => p.workspace_poll_interval_secs.to_string(),
            Text::ReconcileInterval => p.github_reconcile_interval_secs.to_string(),
        }
    }

    /// `p` with this field set from `text`, or why `text` can't be one.
    fn set(self, p: &mut Properties, text: &str) -> Result<(), String> {
        let text = text.trim();
        let optional = || (!text.is_empty()).then(|| text.to_string());
        let secs = || {
            text.parse::<u64>()
                .map_err(|_| "Use a whole number of seconds.".to_string())
        };
        match self {
            Text::Label => p.label = optional(),
            Text::Repository => p.github_url = optional(),
            Text::DefaultBranch => p.default_branch = text.to_string(),
            Text::PollInterval => p.workspace_poll_interval_secs = secs()?,
            Text::ReconcileInterval => p.github_reconcile_interval_secs = secs()?,
        }
        Ok(())
    }
}

/// The Default workflow picker's label.
pub const DEFAULT_WORKFLOW_LABEL: &str = "Default workflow";
/// Its help line.
pub const DEFAULT_WORKFLOW_HELP: &str = "For new issues that don’t name one.";

/// The icon rows' labels.
pub fn icon_label(dark: bool) -> &'static str {
    if dark { "Dark icon" } else { "Icon" }
}

/// Their help lines.
pub fn icon_help(dark: bool) -> &'static str {
    if dark { "Used in dark mode." } else { "Shows on the project’s tab. A PNG, SVG, JPEG or ICO file." }
}

/// What the Icon row says with no icon.
pub const NO_ICON: &str = "None";
/// What the Dark icon row says with none of its own.
pub const SAME_AS_ICON: &str = "Same as Icon";

/// The Code host picker's label: where the repository lives (`git.host:`).
pub const GIT_HOST_LABEL: &str = "Code host";
/// Its help line.
pub const GIT_HOST_HELP: &str =
    "Automatic reads the repository’s origin. Local git merges without pull requests.";
/// Its help line on a project with no Git.
pub const NO_GIT_HELP: &str = "Workspaces share this folder. No branches, pull requests or merges.";
/// The button that looks at the code host again (the desktop's; the TUI's
/// `r` reads the page again).
pub const CHECK_AGAIN: &str = "Check Again";
/// The Code host picker's choices, in order: automatic (no `git.host:`),
/// the two hosts, then No Git (`git.host: none`), where one workspace works
/// right in the project's folder.
pub const GIT_HOST_CHOICES: [Option<GitHost>; 4] =
    [None, Some(GitHost::Github), Some(GitHost::Local), Some(GitHost::NoGit)];

/// A Code host choice's name on the page.
pub fn git_host_label(choice: Option<GitHost>) -> &'static str {
    match choice {
        None => "Automatic",
        Some(GitHost::Github) => "GitHub",
        Some(GitHost::Local) => "Local git",
        Some(GitHost::NoGit) => "No Git",
    }
}

/// What a project's Git and GitHub turned out to be when last looked at, for
/// the Code host's warning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeHost {
    /// The `git.host:` it was looked at with. The answer says nothing about
    /// another one.
    pub setting: Option<GitHost>,
    pub found: Capabilities,
}

impl CodeHost {
    /// Look at `project`'s hub checkout, and for one on GitHub ask `gh`
    /// whether it's signed in. `None` when the project doesn't load. Starts
    /// `git` and `gh`: run it off the UI thread, on the project's machine.
    pub fn read(project: &str) -> Option<CodeHost> {
        let project = shelbi_state::load_project(project).ok()?;
        Some(CodeHost { setting: project.git_host(), found: git_host::check(&project) })
    }
}

/// The line under the Code host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitHostNote {
    /// What the choice means.
    Help(&'static str),
    /// Why the choice doesn't work, and the fix. Takes the help's place.
    Warning(String),
}

/// The Properties page's state: the project's config as read, the fields as
/// typed, what each field's last check said, and the save in flight.
#[derive(Debug, Clone, Default)]
pub struct PropertiesForm {
    /// `None` until it's read, or while it doesn't read.
    config: Option<WorkflowConfig>,
    unreadable: Option<String>,
    drafts: HashMap<Text, String>,
    /// The Default workflow as picked, until it's saved.
    workflow: Option<String>,
    /// The Code host as picked, until it's saved.
    git_host: Option<Option<GitHost>>,
    /// The icon as picked, until it's saved.
    icon: Option<Option<IconSetting>>,
    /// Why the file last chosen can't be the light, or the dark, icon.
    icon_refused: [Option<String>; 2],
    /// What the last look at the code host found.
    code_host: Option<CodeHost>,
    errors: HashMap<Text, String>,
    saving: bool,
    /// A commit came in while a save was in flight.
    queued: bool,
    status: SaveStatus,
    advanced: bool,
}

impl PropertiesForm {
    /// The config was read: `Ok` with it, or why it doesn't read. Ignored
    /// while a save is in flight (its result is newer). A field the user has
    /// changed keeps its text; the rest show the file's.
    pub fn load(&mut self, read: Result<WorkflowConfig, String>) {
        if self.saving {
            return;
        }
        match read {
            Ok(config) => {
                for t in TEXTS {
                    if !self.dirty(t) {
                        self.drafts.insert(t, t.shown(config.properties()));
                        self.errors.remove(&t);
                    }
                }
                if self.workflow.as_deref() == Some(config.default_workflow()) {
                    self.workflow = None;
                }
                self.take_git_host(&config);
                self.take_icon(&config);
                self.config = Some(config);
                self.unreadable = None;
            }
            Err(e) => {
                self.config = None;
                self.unreadable = Some(e);
            }
        }
    }

    /// The Code host `config`'s file has: a pick it already holds is saved.
    fn take_git_host(&mut self, config: &WorkflowConfig) {
        let host = config.properties().git_host;
        if self.git_host == Some(host) {
            self.git_host = None;
        }
    }

    /// The same for the icon.
    fn take_icon(&mut self, config: &WorkflowConfig) {
        if self.icon.as_ref() == Some(&config.properties().icon) {
            self.icon = None;
        }
    }

    /// Forget everything (another project is shown). A save in flight is
    /// the client's to drop by its ticket.
    pub fn reset(&mut self) {
        *self = PropertiesForm::default();
    }

    /// Whether the config has been read (or failed to).
    pub fn loaded(&self) -> bool {
        self.config.is_some() || self.unreadable.is_some()
    }

    /// Why the config doesn't read, if it doesn't.
    pub fn unreadable(&self) -> Option<&str> {
        self.unreadable.as_deref()
    }

    /// Whether the fields take edits: the config read.
    pub fn editable(&self) -> bool {
        self.config.is_some()
    }

    /// Whether a save is in flight.
    pub fn saving(&self) -> bool {
        self.saving
    }

    /// The config as last read or saved.
    pub fn config(&self) -> Option<&WorkflowConfig> {
        self.config.as_ref()
    }

    /// The line under the title: the file the page edits (the TUI's; the
    /// desktop names it in its header's ⋯ menu).
    pub fn subtitle(&self) -> String {
        match &self.config {
            Some(c) => format!("Settings for this project, stored in {}.", display_path(c.project_path())),
            None => "Settings for this project.".into(),
        }
    }

    /// `t`'s text as typed (the file's until it's edited).
    pub fn text(&self, t: Text) -> &str {
        self.drafts.get(&t).map(String::as_str).unwrap_or("")
    }

    /// `t`'s text as saved.
    fn saved_text(&self, t: Text) -> String {
        self.config.as_ref().map(|c| t.shown(c.properties())).unwrap_or_default()
    }

    /// What an empty `t` stands for.
    pub fn placeholder(&self, t: Text) -> String {
        match t {
            Text::Label => self.config.as_ref().map(|c| c.project().to_string()).unwrap_or_default(),
            Text::Repository => "git@github.com:owner/repo.git".into(),
            Text::DefaultBranch => project_properties::DEFAULT_BRANCH.into(),
            Text::PollInterval => project_properties::DEFAULT_POLL_SECS.to_string(),
            Text::ReconcileInterval => project_properties::DEFAULT_RECONCILE_SECS.to_string(),
        }
    }

    /// The help under `t`, if it has any.
    pub fn help(&self, t: Text) -> Option<&'static str> {
        t.help()
    }

    /// Type into `t`. Its last error goes until it's checked again.
    pub fn set_text(&mut self, t: Text, text: &str) {
        if !self.editable() {
            return;
        }
        self.drafts.insert(t, text.to_string());
        self.errors.remove(&t);
    }

    /// Put `t` back on the file's value (Esc).
    pub fn revert(&mut self, t: Text) {
        let saved = self.saved_text(t);
        self.drafts.insert(t, saved);
        self.errors.remove(&t);
    }

    /// Whether `t` differs from the file.
    pub fn dirty(&self, t: Text) -> bool {
        self.config.is_some() && self.drafts.get(&t).is_some_and(|d| *d != self.saved_text(t))
    }

    /// Whether anything differs from the file.
    pub fn any_dirty(&self) -> bool {
        TEXTS.into_iter().any(|t| self.dirty(t)) || self.workflow.is_some() || self.git_host.is_some() || self.icon.is_some()
    }

    /// `t`'s last error.
    pub fn error(&self, t: Text) -> Option<&str> {
        self.errors.get(&t).map(String::as_str)
    }

    /// The workflows to pick the default from, in name order.
    pub fn workflows(&self) -> Vec<String> {
        self.config
            .as_ref()
            .map(|c| c.workflows().map(|w| w.name.clone()).collect())
            .unwrap_or_default()
    }

    /// The default workflow shown: the one being saved, else the file's.
    pub fn default_workflow(&self) -> &str {
        self.workflow
            .as_deref()
            .or(self.config.as_ref().map(WorkflowConfig::default_workflow))
            .unwrap_or("")
    }

    /// The icon shown: the one being saved, else the file's.
    pub fn icon(&self) -> Option<&ProjectIcon> {
        let setting = match &self.icon {
            Some(picked) => picked.as_ref(),
            None => self.config.as_ref().and_then(|c| c.properties().icon.as_ref()),
        };
        setting.and_then(IconSetting::icon)
    }

    /// The path the light, or the `dark`, icon row shows; `None` with none of
    /// its own.
    pub fn icon_path(&self, dark: bool) -> Option<&str> {
        let icon = self.icon()?;
        if dark { icon.dark.as_deref() } else { Some(&icon.light) }
    }

    /// Whether the light, or the `dark`, icon can be chosen: a dark one goes
    /// with a light one.
    pub fn takes_icon(&self, dark: bool) -> bool {
        self.editable() && (!dark || self.icon().is_some())
    }

    /// Make the project's file at `path` the light, or the `dark`, icon: saves
    /// it. It was checked where the project is
    /// (`crate::project_icon::IconRequest::Check`).
    pub fn choose_icon(&mut self, dark: bool, path: &str) -> Option<WorkflowConfig> {
        if !self.takes_icon(dark) {
            return None;
        }
        let mut icon = self.icon().cloned().unwrap_or_else(|| ProjectIcon::new(path));
        if dark {
            icon.dark = Some(path.to_string());
        } else {
            icon.light = path.to_string();
        }
        self.pick_icon(IconSetting::Icon(icon))
    }

    /// Take the light, or the `dark`, icon away: saves it. With no light one
    /// there's no dark one either.
    pub fn remove_icon(&mut self, dark: bool) -> Option<WorkflowConfig> {
        let light = self.icon()?.light.clone();
        self.pick_icon(if dark { IconSetting::Icon(ProjectIcon::new(light)) } else { IconSetting::Removed })
    }

    fn pick_icon(&mut self, icon: IconSetting) -> Option<WorkflowConfig> {
        if !self.editable() {
            return None;
        }
        self.icon_refused = Default::default();
        self.icon = Some(Some(icon));
        self.commit()
    }

    /// The file chosen for the light, or the `dark`, icon can't be one, and
    /// why. `None` as another is being chosen.
    pub fn refuse_icon(&mut self, dark: bool, why: Option<String>) {
        self.icon_refused[usize::from(dark)] = why;
    }

    /// Why the file last chosen for the light, or the `dark`, icon can't be
    /// one.
    pub fn icon_refused(&self, dark: bool) -> Option<&str> {
        self.icon_refused[usize::from(dark)].as_deref()
    }

    /// The Code host shown: the one being saved, else the file's (`None`
    /// is automatic).
    pub fn git_host(&self) -> Option<GitHost> {
        match self.git_host {
            Some(picked) => picked,
            None => self.config.as_ref().and_then(|c| c.properties().git_host),
        }
    }

    /// Pick the Code host: saves it.
    pub fn choose_git_host(&mut self, choice: Option<GitHost>) -> Option<WorkflowConfig> {
        if !self.editable() {
            return None;
        }
        self.git_host = Some(choice);
        self.commit()
    }

    /// The Code host `steps` places from the shown one, wrapping (a
    /// keyboard's ←/→).
    pub fn step_git_host(&mut self, steps: isize) -> Option<WorkflowConfig> {
        let choices = self.git_host_choices();
        let n = choices.len() as isize;
        let at = choices.iter().position(|c| *c == self.git_host()).unwrap_or(0) as isize;
        self.choose_git_host(choices[(at + steps).rem_euclid(n) as usize])
    }

    /// The Code hosts to pick from: [`GIT_HOST_CHOICES`].
    pub fn git_host_choices(&self) -> Vec<Option<GitHost>> {
        GIT_HOST_CHOICES.to_vec()
    }

    /// The code host was looked at ([`CodeHost::read`]); `None` when it
    /// couldn't be, which shows no warning.
    pub fn code_host_checked(&mut self, found: Option<CodeHost>) {
        self.code_host = found;
    }

    /// The line under the Code host: the last look's problem, or what the
    /// choice means. A look made with another setting than the one shown says
    /// nothing about it (a pick is being saved, the file was edited).
    pub fn git_host_note(&self) -> GitHostNote {
        let shown = self.git_host();
        let problem = self
            .code_host
            .as_ref()
            .filter(|host| host.setting == shown)
            .and_then(|host| host.found.problem());
        match problem {
            Some(problem) => GitHostNote::Warning(problem.message(true)),
            None if shown == Some(GitHost::NoGit) => GitHostNote::Help(NO_GIT_HELP),
            None => GitHostNote::Help(GIT_HOST_HELP),
        }
    }

    /// Whether Advanced is open (it opens itself for an error inside it).
    pub fn advanced_open(&self) -> bool {
        self.advanced || TEXTS.into_iter().any(|t| t.advanced() && self.errors.contains_key(&t))
    }

    pub fn toggle_advanced(&mut self) {
        self.advanced = !self.advanced_open();
    }

    /// Pick the default workflow: saves it.
    pub fn choose_workflow(&mut self, name: &str) -> Option<WorkflowConfig> {
        if !self.editable() {
            return None;
        }
        self.workflow = Some(name.to_string());
        self.commit()
    }

    /// The default workflow `steps` places from the shown one, wrapping (a
    /// keyboard's ←/→).
    pub fn step_workflow(&mut self, steps: isize) -> Option<WorkflowConfig> {
        let all = self.workflows();
        if all.is_empty() {
            return None;
        }
        let at = all.iter().position(|w| w == self.default_workflow()).unwrap_or(0) as isize;
        let next = all[(at + steps).rem_euclid(all.len() as isize) as usize].clone();
        self.choose_workflow(&next)
    }

    /// Check every field and save what changed: the config to write
    /// ([`save`]), or `None` when nothing valid changed, the form can't
    /// save, or a save is in flight (this one follows it,
    /// [`Self::saved_result`]). A refused field keeps its text and error and
    /// is left as the file has it.
    pub fn commit(&mut self) -> Option<WorkflowConfig> {
        let config = self.config.as_ref()?;
        if self.saving {
            self.queued = true;
            return None;
        }
        let saved = config.properties().clone();
        let mut next = saved.clone();
        let mut errors = HashMap::new();
        for t in TEXTS {
            if !self.dirty(t) {
                continue;
            }
            let mut candidate = next.clone();
            match t.set(&mut candidate, self.text(t)) {
                Ok(()) => match project_properties::check(&candidate).into_iter().find(|p| Text::of(p.field) == Some(t)) {
                    Some(problem) => {
                        errors.insert(t, problem.message);
                    }
                    None => next = candidate,
                },
                Err(e) => {
                    errors.insert(t, e);
                }
            }
        }
        self.errors = errors;
        if let Some(host) = self.git_host {
            next.git_host = host;
        }
        if let Some(icon) = &self.icon {
            next.icon = icon.clone();
        }
        let mut out = config.clone();
        if let Some(workflow) = self.workflow.clone() {
            if workflow != config.default_workflow() {
                match out.set_default_workflow(&workflow) {
                    Ok(c) => out = c,
                    Err(e) => {
                        self.workflow = None;
                        self.status = SaveStatus::Failed(sentence(&e.to_string()));
                        return None;
                    }
                }
            }
        }
        if next != saved {
            match out.set_properties(next) {
                Ok(c) => out = c,
                Err(e) => {
                    self.status = SaveStatus::Failed(sentence(&e.to_string()));
                    return None;
                }
            }
        }
        if !out.is_dirty() {
            self.workflow = None;
            self.git_host = None;
            self.icon = None;
            return None;
        }
        self.saving = true;
        self.status = SaveStatus::Saving;
        Some(out)
    }

    /// The save landed. On success the form holds the config as now on
    /// disk; on failure the fields keep what was typed and the status says
    /// why. Returns the next save to start: a commit made while this one was
    /// in flight.
    pub fn saved_result(&mut self, result: Result<WorkflowConfig, String>) -> Option<WorkflowConfig> {
        if !std::mem::take(&mut self.saving) {
            return None;
        }
        match result {
            Ok(config) => {
                for t in TEXTS {
                    // A field saved as typed reads back the file's spelling
                    // (trimmed); one typed into since keeps its text.
                    let typed = self.text(t).trim().to_string();
                    if typed == t.shown(config.properties()) {
                        self.drafts.insert(t, t.shown(config.properties()));
                    }
                }
                if self.workflow.as_deref() == Some(config.default_workflow()) {
                    self.workflow = None;
                }
                self.take_git_host(&config);
                self.take_icon(&config);
                self.config = Some(config);
                self.status = SaveStatus::Saved;
            }
            Err(e) => {
                self.workflow = None;
                self.git_host = None;
                self.icon = None;
                self.status = SaveStatus::Failed(e);
                self.queued = false;
                return None;
            }
        }
        if std::mem::take(&mut self.queued) {
            return self.commit();
        }
        None
    }

    /// A save the form handed out was carried out by someone else (a
    /// client's leave prompt) and landed: stop waiting for it. The page reads
    /// the file again when it's next shown.
    pub fn forget_save(&mut self, result: Result<(), String>) {
        if !std::mem::take(&mut self.saving) {
            return;
        }
        self.queued = false;
        self.status = match result {
            Ok(()) => SaveStatus::Saved,
            Err(e) => SaveStatus::Failed(e),
        };
    }

    pub fn status(&self) -> &SaveStatus {
        &self.status
    }

    /// The save's line on the page, if any (the TUI's; the desktop shows
    /// the header's save indicator, and a failure as a callout).
    pub fn status_message(&self) -> Option<String> {
        match &self.status {
            SaveStatus::Idle => None,
            SaveStatus::Saving => Some("Saving…".into()),
            SaveStatus::Saved => Some(match &self.config {
                Some(c) => format!("Saved to {}", display_path(c.project_path())),
                None => "Saved".into(),
            }),
            SaveStatus::Failed(e) => Some(e.clone()),
        }
    }

    /// Forget the save line (a new visit to the page), and why a file was
    /// refused.
    pub fn clear_status(&mut self) {
        self.icon_refused = Default::default();
        if !self.saving {
            self.status = SaveStatus::Idle;
        }
    }
}

/// `text` as a sentence: its first letter capitalized.
fn sentence(text: &str) -> String {
    crate::settings::workspace_form::sentence(text)
}

/// What a rename in place changes the name to: `typed`, trimmed. `None` keeps
/// `current`: nothing was typed, or nothing different.
pub fn renamed(typed: &str, current: &str) -> Option<String> {
    let name = typed.trim();
    (!name.is_empty() && name != current).then(|| name.to_string())
}

/// Give the project `store` is for the display name `name` (its `name:`),
/// and change nothing else: its ID, folder and branches stay. Blocking: run
/// it off the UI thread.
pub fn rename(store: &dyn ConfigStore, name: &str) -> Result<(), String> {
    let config = store.workflows()?;
    let mut properties = config.properties().clone();
    Text::Label.set(&mut properties, name)?;
    let next = config.set_properties(properties).map_err(|e| sentence(&e.to_string()))?;
    if !next.is_dirty() {
        return Ok(());
    }
    save(store, &next).map(|_| ())
}

/// Write `config` (from [`PropertiesForm::commit`]) through `store` and read
/// it back. Blocking: run it off the UI thread.
pub fn save(store: &dyn ConfigStore, config: &WorkflowConfig) -> Result<WorkflowConfig, String> {
    store::save_workflows(store, config)
        .map(|saved| saved.config)
        .map_err(|e| sentence(&e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp home with project `props`, whose YAML carries comments.
    fn home(tag: &str) -> (crate::settings::agents::fixture::Home, crate::settings::store::Store) {
        let lock = crate::test_env::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = crate::settings::agents::fixture::Home::new("props", tag, lock);
        let store = store::Disk::store(tag);
        (home, store)
    }

    fn project_yaml(tag: &str) -> String {
        let path = shelbi_state::projects_dir().unwrap().join(format!("{tag}.yaml"));
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn the_copy_matches_the_redesign() {
        let help: Vec<Option<&str>> = TEXTS.iter().map(|t| t.help()).collect();
        assert_eq!(
            help,
            [
                Some("Renaming keeps the project’s ID."),
                None,
                Some("Where workspace branches start, unless a workflow sets its own."),
                None,
                Some("0 turns it off."),
            ]
        );
        assert_eq!(DEFAULT_WORKFLOW_HELP, "For new issues that don’t name one.");
        assert_eq!(TITLE, "Project");
        assert_eq!((DETAILS_SECTION, POLLING_SECTION, SECONDS_UNIT), ("Details", "Polling", "sec"));
        let mono: Vec<Text> = TEXTS.into_iter().filter(|t| t.mono()).collect();
        assert_eq!(mono, [Text::Repository, Text::DefaultBranch]);
    }

    #[test]
    fn a_rename_writes_only_the_name() {
        let (_home, store) = home("props-rename");
        let before = shelbi_state::load_project("props-rename").unwrap();
        rename(store.as_ref(), " Cash Drawer ").unwrap();
        let after = shelbi_state::load_project("props-rename").unwrap();
        assert_eq!(after.display_label(), "Cash Drawer");
        assert_eq!(after.name, "props-rename", "the ID stays");
        let mut as_before = after.clone();
        as_before.label = before.label.clone();
        as_before.display_name = before.display_name.clone();
        assert_eq!(format!("{as_before:?}"), format!("{before:?}"), "and so does everything else");
    }

    #[test]
    fn an_empty_or_unchanged_name_is_no_rename() {
        assert_eq!(renamed("", "Shelbi"), None);
        assert_eq!(renamed("   ", "Shelbi"), None);
        assert_eq!(renamed(" Shelbi ", "Shelbi"), None);
        assert_eq!(renamed(" Cash Drawer ", "Shelbi"), Some("Cash Drawer".into()));
    }

    #[test]
    fn nothing_saves_before_the_config_reads() {
        let mut form = PropertiesForm::default();
        assert!(!form.loaded() && !form.editable());
        form.set_text(Text::Label, "x");
        assert_eq!(form.text(Text::Label), "", "no edits before the load");
        assert!(form.commit().is_none());
        form.load(Err("no project YAML".into()));
        assert_eq!(form.unreadable(), Some("no project YAML"));
        assert!(form.choose_workflow("task").is_none());
        assert_eq!(form.status(), &SaveStatus::Idle);
    }

    #[test]
    fn load_edit_validate_and_save_round_trip_keeping_comments() {
        let (home, store) = home("props-page");
        let path = shelbi_state::projects_dir().unwrap().join("props-page.yaml");
        let original = format!("# The project's own header.\n{}", project_yaml("props-page"));
        std::fs::write(&path, &original).unwrap();

        let mut form = PropertiesForm::default();
        form.load(store.workflows());
        assert!(form.editable());
        assert!(form.subtitle().starts_with("Settings for this project, stored in "));
        assert!(form.subtitle().ends_with("props-page.yaml."));
        assert_eq!(form.text(Text::DefaultBranch), "main");
        assert_eq!(form.text(Text::PollInterval), "5");
        assert_eq!(form.placeholder(Text::Label), "props-page", "an empty name shows the id");
        assert!(form.commit().is_none(), "nothing changed");

        // A bad value shows under its field and isn't written; the good
        // ones save.
        form.set_text(Text::PollInterval, "0");
        form.set_text(Text::ReconcileInterval, "soon");
        form.set_text(Text::Label, "  Props Page ");
        assert!(!form.advanced_open() || form.error(Text::PollInterval).is_some());
        let next = form.commit().expect("the name saves");
        assert_eq!(form.error(Text::PollInterval), Some("Use 1 to 3600 seconds."));
        assert_eq!(form.error(Text::ReconcileInterval), Some("Use a whole number of seconds."));
        assert!(form.advanced_open(), "Advanced opens on its fields' errors");
        assert!(form.saving() && form.status() == &SaveStatus::Saving);
        form.set_text(Text::Repository, "git@github.com:a/props.git");
        assert!(form.commit().is_none(), "one save at a time");
        let follow = form.saved_result(save(store.as_ref(), &next));
        assert_eq!(form.text(Text::Label), "Props Page", "it reads back trimmed");
        let followed = follow.expect("the commit made mid-save follows");
        assert_eq!(form.status(), &SaveStatus::Saving, "and starts at once");
        assert!(form.saved_result(save(store.as_ref(), &followed)).is_none());
        assert_eq!(form.status(), &SaveStatus::Saved);
        assert_eq!(shelbi_state::load_project("props-page").unwrap().github_url.as_deref(), Some("git@github.com:a/props.git"));
        assert_eq!(form.text(Text::PollInterval), "0", "the refused value keeps its text");

        let text = project_yaml("props-page");
        assert!(text.starts_with("# The project's own header.\n"), "comments stay: {text}");
        assert!(text.contains("name: Props Page"));
        assert!(!text.contains("workspace_poll_interval_secs"), "the refused value wasn't written");
        let project = shelbi_state::load_project("props-page").unwrap();
        assert_eq!(project.display_label(), "Props Page");

        // Fixing it saves it; Esc puts a field back.
        form.set_text(Text::PollInterval, "10");
        form.set_text(Text::ReconcileInterval, "0");
        let next = form.commit().unwrap();
        assert_eq!(form.error(Text::PollInterval), None);
        form.saved_result(save(store.as_ref(), &next));
        let project = shelbi_state::load_project("props-page").unwrap();
        assert_eq!(project.workspace_poll_interval_secs, 10);
        assert_eq!(project.github_reconcile_interval_secs, 0);
        form.set_text(Text::DefaultBranch, "bad branch");
        assert!(form.commit().is_none(), "nothing valid changed");
        assert!(form.error(Text::DefaultBranch).unwrap().contains("isn't a valid branch name"));
        form.revert(Text::DefaultBranch);
        assert_eq!((form.text(Text::DefaultBranch), form.error(Text::DefaultBranch)), ("main", None));
        drop(home);
    }

    #[test]
    fn the_page_offers_no_editor_and_a_save_keeps_its_key() {
        let (home, store) = home("props-editor");
        let path = shelbi_state::projects_dir().unwrap().join("props-editor.yaml");
        let original = project_yaml("props-editor");
        let with_editor = format!("{original}editor: hx --vsplit   # mine\n");
        std::fs::write(&path, &with_editor).unwrap();

        let mut form = PropertiesForm::default();
        form.load(store.workflows());
        assert!(form.editable(), "a project YAML with editor: loads");
        let labels: Vec<&str> = TEXTS.iter().map(|t| t.label()).collect();
        assert_eq!(
            labels,
            ["Name", "Repository", "Default branch", "Check workspaces every", "Check GitHub for merged pull requests every"]
        );

        form.set_text(Text::DefaultBranch, "trunk");
        let next = form.commit().unwrap();
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(form.status(), &SaveStatus::Saved);
        let text = project_yaml("props-editor");
        assert!(text.contains("editor: hx --vsplit   # mine\n"), "editor: is kept as it was: {text}");
        let project = shelbi_state::load_project("props-editor").unwrap();
        assert_eq!((project.editor.as_deref(), project.default_branch.as_str()), (Some("hx --vsplit"), "trunk"));
        drop(home);
    }

    #[test]
    fn the_pickers_save_at_once() {
        let (home, store) = home("props-pick");
        let mut form = PropertiesForm::default();
        form.load(store.workflows());
        let all = form.workflows();
        assert!(all.len() > 1, "the fixture ships more than one workflow: {all:?}");
        let other = all.iter().find(|w| *w != form.default_workflow()).unwrap().clone();
        let next = form.choose_workflow(&other).unwrap();
        assert_eq!(form.default_workflow(), other, "the pick shows while it saves");
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(form.default_workflow(), other);
        assert_eq!(store.workflows().unwrap().default_workflow(), other);

        // The Code host steps Automatic -> GitHub -> Local git -> No Git ->
        // Automatic, each step a save of `git.host:`.
        assert_eq!(form.git_host(), None);
        assert_eq!(git_host_label(form.git_host()), "Automatic");
        let next = form.step_git_host(2).unwrap();
        assert_eq!(form.git_host(), Some(GitHost::Local), "the pick shows while it saves");
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(shelbi_state::load_project("props-pick").unwrap().git_host(), Some(GitHost::Local));
        let next = form.step_git_host(1).unwrap();
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(form.git_host(), Some(GitHost::NoGit));
        assert!(shelbi_state::load_project("props-pick").unwrap().no_git());
        let next = form.step_git_host(1).unwrap();
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(form.git_host(), None);
        assert_eq!(shelbi_state::load_project("props-pick").unwrap().git_host(), None);
        assert!(!form.any_dirty());

        // A failed write keeps what was typed and says why.
        form.set_text(Text::Label, "Mine");
        let _ = form.commit().unwrap();
        assert!(form.saved_result(Err("Changed since it was loaded".into())).is_none());
        assert_eq!(form.status_message().as_deref(), Some("Changed since it was loaded"));
        assert_eq!(form.text(Text::Label), "Mine");
        assert!(form.dirty(Text::Label));
        drop(home);
    }

    #[test]
    fn an_icon_is_chosen_changed_and_removed() {
        let (home, store) = home("props-icon");
        let mut form = PropertiesForm::default();
        assert!(form.choose_icon(false, "a.svg").is_none(), "nothing before the config reads");
        form.load(store.workflows());
        assert_eq!((form.icon(), form.takes_icon(false), form.takes_icon(true)), (None, true, false));
        assert!(form.choose_icon(true, "b.svg").is_none(), "never only a dark one");
        assert!(form.remove_icon(false).is_none(), "nothing to remove");
        let saved = || shelbi_state::load_project("props-icon").unwrap().icon;

        form.refuse_icon(false, Some("no".into()));
        let next = form.choose_icon(false, "a.svg").unwrap();
        assert_eq!((form.icon_path(false), form.icon_refused(false)), (Some("a.svg"), None), "it shows while it saves");
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(saved(), Some(IconSetting::Icon(ProjectIcon::new("a.svg"))));
        assert_eq!((form.any_dirty(), form.icon_path(true)), (false, None));
        assert!(form.choose_icon(false, "a.svg").is_none(), "the same one is no change");

        let next = form.choose_icon(true, "b.svg").unwrap();
        form.saved_result(save(store.as_ref(), &next));
        let next = form.choose_icon(false, "c.svg").unwrap();
        form.saved_result(save(store.as_ref(), &next));
        let both = ProjectIcon { light: "c.svg".into(), dark: Some("b.svg".into()) };
        assert_eq!(saved(), Some(IconSetting::Icon(both)), "the dark one stays");
        let next = form.remove_icon(true).unwrap();
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(saved(), Some(IconSetting::Icon(ProjectIcon::new("c.svg"))));

        // A write that fails leaves the file's.
        form.remove_icon(false).unwrap();
        form.saved_result(Err("no".into()));
        assert_eq!(form.icon_path(false), Some("c.svg"));
        let next = form.remove_icon(false).unwrap();
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!((saved(), form.icon()), (Some(IconSetting::Removed), None), "removed, not just unset");
        drop(home);
    }

    #[test]
    fn no_git_is_offered_and_read_from_the_file() {
        let (home, store) = home("props-no-git");
        let mut form = PropertiesForm::default();
        form.load(store.workflows());
        assert_eq!(form.git_host_choices(), GIT_HOST_CHOICES);
        assert_eq!(form.git_host_choices().last(), Some(&Some(GitHost::NoGit)));
        assert_eq!(form.git_host_note(), GitHostNote::Help(GIT_HOST_HELP));

        let path = shelbi_state::projects_dir().unwrap().join("props-no-git.yaml");
        std::fs::write(&path, format!("{}git:\n  host: none\n", project_yaml("props-no-git"))).unwrap();
        form.load(store.workflows());
        assert_eq!(git_host_label(form.git_host()), "No Git");
        assert_eq!(form.git_host_note(), GitHostNote::Help(NO_GIT_HELP));

        // A step off it is saved, and can be taken back.
        let next = form.step_git_host(1).unwrap();
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(shelbi_state::load_project("props-no-git").unwrap().git_host(), None);
        let next = form.step_git_host(-1).unwrap();
        form.saved_result(save(store.as_ref(), &next));
        assert!(shelbi_state::load_project("props-no-git").unwrap().no_git());
        form.reset();
        assert_eq!(form.git_host_choices(), GIT_HOST_CHOICES);
        drop(home);
    }

    #[test]
    fn a_code_host_problem_takes_the_helps_place_until_another_is_picked() {
        let (home, store) = home("props-problem");
        let mut form = PropertiesForm::default();
        form.load(store.workflows());
        let found = |setting, cause| {
            let problem = git_host::Problem { cause, folder: "/work/handbook".into(), on_github: true };
            Some(CodeHost { setting, found: Capabilities::Problem(problem) })
        };
        let warning = |form: &PropertiesForm| match form.git_host_note() {
            GitHostNote::Warning(why) => why,
            GitHostNote::Help(help) => panic!("no warning: {help}"),
        };
        form.code_host_checked(found(None, git_host::Cause::NoRepository));
        let why = warning(&form);
        assert_eq!(why, "No Git repository found in /work/handbook. Initialize one, or choose No Git.");
        form.code_host_checked(found(None, git_host::Cause::NotSignedIn));
        assert_eq!(warning(&form), "Not signed in to GitHub. Run `gh auth login`, then check again.");

        // The answer was for Automatic: it says nothing about Local git.
        let next = form.choose_git_host(Some(GitHost::Local)).unwrap();
        assert_eq!(form.git_host_note(), GitHostNote::Help(GIT_HOST_HELP));
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(form.git_host_note(), GitHostNote::Help(GIT_HOST_HELP));
        form.code_host_checked(Some(CodeHost {
            setting: Some(GitHost::Local),
            found: Capabilities::LocalGit { origin: false },
        }));
        assert_eq!(form.git_host_note(), GitHostNote::Help(GIT_HOST_HELP));
        drop(home);
    }
}
