//! The Documentation pane's first run, toolkit-free: the two steps a project
//! with no docs shows in place of the tree and the document, and the save
//! the second one makes. Both clients drive this one state and only render
//! it, as they do the Orchestrator's onboarding ([`crate::onboarding`]).
//!
//! 1. **Intro** ("Your project’s docs"): Get started.
//! 2. **Choose** ("Where do you want to store your docs?"): a separate
//!    branch (default `docs/planning`), a folder of the repo (default
//!    `docs/`), each with its own field, or Shelbi's folder for the project,
//!    which has none and needs no repo. Set up docs writes the project
//!    YAML's `docs:` block and asks the hub to set the docs up, the same
//!    [`DocsWork::SetUp`] Settings ▸ Documentation's Set up docs runs.
//!
//! Nothing is created before Set up docs is pressed: the only work queued
//! before then is the config's read ([`DocsWork::Load`]), which asks the
//! hub nothing.
//!
//! The fields are checked as they're typed, as Settings checks them
//! ([`shelbi_core::docs::check_branch`], [`shelbi_core::docs::check_path`]):
//! an invalid value shows its error under its field, and while the chosen
//! one's is invalid Set up docs is disabled. An empty field stands for its
//! default.
//!
//! While a setup runs, its steps show in place of the form
//! ([`DocsSetupStep::SettingUp`], [`crate::docs_setup`]): this client's own, or
//! one the hub is running when the page opens. A client hands every status it
//! reads to [`DocsOnboarding::hub_status`], and reads one whenever
//! [`DocsOnboarding::poll_due`] says to. A failed setup says which step failed
//! and why, with Try Again and Back (to the form, every choice kept).
//!
//! The read, the save and the setup block, so each is [`DocsWork`] a client
//! runs off its UI thread and hands back with [`DocsOnboarding::done`].

use shelbi_core::docs::{check_branch, check_path, DEFAULT_DOCS_BRANCH};
use shelbi_core::{DocsConfig, DocsSource};
use shelbi_state::workflow_config::WorkflowConfig;

use std::time::Instant;

use crate::docs::DocsStatus;
use crate::docs_setup::{Outcome, SetupProgress};
use crate::settings::docs::{filled, DocsDone, DocsWork};

// ---------------------------------------------------------------------------
// Copy both clients show

pub const INTRO_TITLE: &str = "Your project’s docs";
pub const INTRO_BODY: &str = "Plans, designs and decisions that you and your agents share. \
     Agents read them before they start work and write plans here instead of in the repo.";
pub const GET_STARTED: &str = "Get started";

pub const CHOOSE_TITLE: &str = "Where do you want to store your docs?";
pub const CHOOSE_BODY: &str = "You can change this later in Settings ▸ Documentation.";
pub const SET_UP: &str = "Set up docs";
/// In the sidebar, in place of the tree, while the docs are being set up.
pub const SETTING_UP_DOCS: &str = "Setting up the docs…";
/// Shown while the project's settings are still being read.
pub const LOADING: &str = "Loading…";

/// The folder option's field as it starts (the wireframe's `docs/`).
pub const DEFAULT_FOLDER_TEXT: &str = "docs/";

/// The sources, in the order the choices list them.
pub const SOURCES: [DocsSource; 3] = DocsSource::ALL;

/// A choice's title.
pub fn option_title(source: DocsSource) -> &'static str {
    match source {
        DocsSource::Branch => "A separate branch in this repo",
        DocsSource::Folder => "A folder in the repo",
        DocsSource::State => "Shelbi’s folder for the project",
    }
}

/// The line under a choice's title.
pub fn option_body(source: DocsSource) -> &'static str {
    match source {
        DocsSource::Branch => "Kept on their own orphan branch, so docs commits never mix with code or need a PR.",
        DocsSource::Folder => "Kept beside the code on the default branch, and reviewed in pull requests like any other change.",
        DocsSource::State => "Kept on the project’s machine only, with no repo needed. There’s no history, and nothing is synced.",
    }
}

/// A choice's field label: Branch or Folder. `None` for a choice with no
/// field.
pub fn field_label(source: DocsSource) -> Option<&'static str> {
    crate::settings::docs::location_label(source)
}

/// What an empty field stands for.
pub fn placeholder(source: DocsSource) -> &'static str {
    match source {
        DocsSource::Branch => DEFAULT_DOCS_BRANCH,
        DocsSource::Folder => DEFAULT_FOLDER_TEXT,
        DocsSource::State => "",
    }
}

/// Which step shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocsSetupStep {
    /// "Your project’s docs" with Get started.
    Intro,
    /// "Where do you want to store your docs?" with Set up docs.
    Choose,
    /// "Setting up your docs": the steps, or where they failed with Try
    /// Again and Back ([`DocsOnboarding::progress`]).
    SettingUp,
}

/// The first run's state. See the module docs.
#[derive(Debug, Clone)]
pub struct DocsOnboarding {
    /// [`DocsSetupStep::Intro`] or [`DocsSetupStep::Choose`]: what shows
    /// when no setup does.
    step: DocsSetupStep,
    source: DocsSource,
    branch: String,
    folder: String,
    /// A field was typed in or a choice made: a late read doesn't overwrite
    /// them.
    touched: bool,
    /// The project's config, once read.
    config: Option<WorkflowConfig>,
    load_error: Option<String>,
    /// Why Set up docs couldn't begin.
    error: Option<String>,
    progress: SetupProgress,
    finished: bool,
    work: Vec<DocsWork>,
}

impl Default for DocsOnboarding {
    fn default() -> Self {
        Self::new()
    }
}

impl DocsOnboarding {
    /// On step 1, the branch chosen with its default, the project's config
    /// queued to be read.
    pub fn new() -> DocsOnboarding {
        DocsOnboarding {
            step: DocsSetupStep::Intro,
            source: DocsSource::Branch,
            branch: DEFAULT_DOCS_BRANCH.to_string(),
            folder: DEFAULT_FOLDER_TEXT.to_string(),
            touched: false,
            config: None,
            load_error: None,
            error: None,
            progress: SetupProgress::default(),
            finished: false,
            work: vec![DocsWork::Load],
        }
    }

    pub fn step(&self) -> DocsSetupStep {
        if self.progress.shows() {
            DocsSetupStep::SettingUp
        } else {
            self.step
        }
    }

    /// The setup's steps, while [`DocsSetupStep::SettingUp`] shows.
    pub fn progress(&self) -> &SetupProgress {
        &self.progress
    }

    /// The source chosen.
    pub fn source(&self) -> DocsSource {
        self.source
    }

    /// `source`'s field as typed (empty for one with no field).
    pub fn text(&self, source: DocsSource) -> &str {
        match source {
            DocsSource::Branch => &self.branch,
            DocsSource::Folder => &self.folder,
            DocsSource::State => "",
        }
    }

    /// The project's settings have been read (or failed to).
    pub fn loaded(&self) -> bool {
        self.config.is_some() || self.load_error.is_some()
    }

    /// A setup is running.
    pub fn busy(&self) -> bool {
        self.progress.busy()
    }

    /// Whether the client should read the hub's status now, for where its
    /// setup is ([`SetupProgress::poll_due`]).
    pub fn poll_due(&mut self, now: Instant) -> bool {
        self.progress.poll_due(now)
    }

    /// The hub's status was read. `true` when it ends this client's setup with
    /// the docs set up.
    pub fn hub_status(&mut self, status: &DocsStatus) -> bool {
        // Never over a form that is being filled in: the hub retries a failed
        // setup on its own.
        let follow = self.step != DocsSetupStep::Choose || self.progress.shows();
        let outcome = self.progress.status(status, follow);
        self.ended(outcome)
    }

    /// The hub's status couldn't be read.
    pub fn hub_status_failed(&mut self) {
        self.progress.status_failed();
    }

    fn ended(&mut self, outcome: Outcome) -> bool {
        let mine = outcome == Outcome::SetUp { mine: true };
        self.finished |= mine;
        mine
    }

    /// The setup landed: the hub has the docs set up.
    pub fn finished(&self) -> bool {
        self.finished
    }

    /// Why the settings didn't read, or why the setup couldn't begin: the
    /// line under Set up docs.
    pub fn error(&self) -> Option<&str> {
        self.load_error.as_deref().or(self.error.as_deref())
    }

    // -----------------------------------------------------------------------
    // Work

    /// Whether there's work for the client.
    pub fn work_due(&self) -> bool {
        !self.work.is_empty()
    }

    /// The work to run now, each handed back with [`Self::done`].
    pub fn take_work(&mut self) -> Vec<DocsWork> {
        std::mem::take(&mut self.work)
    }

    /// A piece of work landed.
    pub fn done(&mut self, done: DocsDone) {
        match done {
            DocsDone::Loaded(Ok(config)) => {
                // A block already in the file (written by hand, or by a setup
                // the hub then refused) is where the choices start.
                if !self.touched {
                    if let Some(block) = config.docs() {
                        self.source = block.source;
                        if let Some(b) = &block.branch {
                            self.branch = b.clone();
                        }
                        if let Some(p) = &block.path {
                            self.folder = p.clone();
                        }
                    }
                }
                self.config = Some(config);
                self.load_error = None;
            }
            DocsDone::Loaded(Err(e)) => {
                self.load_error = Some(format!("Couldn’t read the project’s settings: {}", sentence(&e)));
            }
            DocsDone::Saved(Ok(config)) => {
                self.config = Some(config);
                self.progress.saved();
                self.work.push(DocsWork::SetUp);
            }
            DocsDone::Saved(Err(e)) => self.progress.save_failed(&e),
            DocsDone::SetUp(reply) => {
                let outcome = self.progress.replied(&reply);
                self.ended(outcome);
            }
            DocsDone::Status(_) | DocsDone::Synced(_) => {}
        }
    }

    // -----------------------------------------------------------------------
    // Steps

    /// Get started: on to step 2.
    pub fn get_started(&mut self) {
        if self.step() == DocsSetupStep::Intro {
            self.step = DocsSetupStep::Choose;
        }
    }

    /// Back, keeping the choices: to the intro from step 2 (Esc), to step 2
    /// from a failed setup. Not while the setup runs.
    pub fn back(&mut self) {
        if self.progress.failed() {
            self.progress.dismiss();
            self.step = DocsSetupStep::Choose;
        } else if !self.busy() {
            self.step = DocsSetupStep::Intro;
        }
    }

    /// Choose `source`.
    pub fn choose(&mut self, source: DocsSource) {
        if self.busy() || self.source == source {
            return;
        }
        self.source = source;
        self.touched = true;
    }

    /// The source `steps` places from the chosen one, stopping at the ends
    /// (the arrow keys).
    pub fn step_source(&mut self, steps: isize) {
        let at = SOURCES.iter().position(|s| *s == self.source).unwrap_or(0) as isize;
        let next = (at + steps).clamp(0, SOURCES.len() as isize - 1) as usize;
        self.choose(SOURCES[next]);
    }

    /// `source`'s field changed.
    pub fn set_text(&mut self, source: DocsSource, text: &str) {
        if self.busy() {
            return;
        }
        match source {
            DocsSource::Branch => self.branch = text.to_string(),
            DocsSource::Folder => self.folder = text.to_string(),
            DocsSource::State => return,
        }
        self.touched = true;
    }

    /// What's wrong with `source`'s field, as a sentence (empty is the
    /// default, so fine).
    pub fn field_error(&self, source: DocsSource) -> Option<String> {
        let text = self.text(source).trim();
        if text.is_empty() {
            return None;
        }
        let checked = match source {
            DocsSource::Branch => check_branch(text),
            DocsSource::Folder => check_path(text),
            DocsSource::State => Ok(()),
        };
        checked.err().map(|e| sentence(&e))
    }

    /// Set up docs (or a failed setup's Try Again) takes a press: the
    /// settings read, nothing running, and the chosen field valid.
    pub fn can_set_up(&self) -> bool {
        self.step() != DocsSetupStep::Intro
            && self.config.is_some()
            && !self.busy()
            && self.field_error(self.source).is_none()
    }

    /// The block Set up docs writes: the file's (its sync kept) with the
    /// chosen source and its location spelled out.
    pub fn block(&self) -> DocsConfig {
        let mut block = self.config.as_ref().and_then(WorkflowConfig::docs).cloned().unwrap_or_default();
        block.source = self.source;
        let typed = self.text(self.source).trim();
        match self.source {
            DocsSource::Branch => block.branch = (!typed.is_empty()).then(|| typed.to_string()),
            DocsSource::Folder => {
                // `docs/` is the folder `docs`: the block names it plainly.
                let folder = typed.trim_end_matches(['/', '\\']);
                block.path = (!folder.is_empty()).then(|| folder.to_string());
            }
            DocsSource::State => {}
        }
        filled(block)
    }

    /// Set up docs, or Try Again: queue the block's write (when the file's
    /// differs), which the hub's setup follows, or else that setup. `false`
    /// when it takes no press now.
    pub fn set_up(&mut self) -> bool {
        if !self.can_set_up() {
            return false;
        }
        let block = self.block();
        if let Err(e) = block.validate() {
            return self.refuse(&e.to_string());
        }
        let Some(config) = self.config.as_ref() else {
            return false;
        };
        let write = if config.docs() == Some(&block) {
            None
        } else {
            match config.set_docs(Some(block)) {
                Ok(c) => Some(c),
                Err(e) => return self.refuse(&e.to_string()),
            }
        };
        self.error = None;
        self.progress.begin(write.is_some());
        self.work.push(write.map_or(DocsWork::SetUp, |w| DocsWork::Save(Box::new(w))));
        true
    }

    /// The setup can't begin, for `why`: said under the form's button.
    fn refuse(&mut self, why: &str) -> bool {
        self.progress.dismiss();
        self.step = DocsSetupStep::Choose;
        self.error = Some(sentence(why));
        false
    }
}

/// `msg` as a sentence: its first letter capitalized.
fn sentence(msg: &str) -> String {
    let mut chars = msg.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests;
