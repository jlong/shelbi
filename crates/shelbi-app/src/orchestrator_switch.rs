//! The Orchestrator view's Switch provider, toolkit-free
//! (`orchestrator-provider-switch`): pick the harness and model the
//! orchestrator runs on, confirm, and it comes back up on them with no
//! Shelbi restart. Both clients drive this one state and only render it
//! ([`SwitchState::model`]).
//!
//! ```text
//! ┌ Orchestrator ─────────────────────────────── [ Claude Code · Opus ▾ ] ┐
//! │   Switch orchestrator                                                 │
//! │   Harness  [ Codex        ▾ ]                                         │
//! │   Model    [ GPT-5        ▾ ]                                         │
//! │   The current orchestrator writes a handoff, then restarts on the     │
//! │   new provider. Workers keep running.                                 │
//! │                                       [ Cancel ]  [ Switch & reload ] │
//! └───────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! The current choice is read from the project's agents ([`load`], the
//! window's source, so a remote window reads the far machine's): the kind
//! of the runner `orchestrator.runner` names
//! ([`AgentsConfig::orchestrator_runner`]) and the model its launch uses
//! (the project's `runners.<kind>.model`, else the orchestrator agent's).
//! The pickers are the onboarding's ([`HarnessPicker`]).
//!
//! Switch & reload sends one [`StateWrite::SwitchOrchestrator`] to the
//! project's daemon ([`run`]), which saves the choice where Settings ▸
//! Agents does, asks the outgoing orchestrator for its handoff, replaces its
//! session, and puts the previous runner back if the new one won't start
//! (`shelbi_orchestrator::switch`). The daemon reports each phase while it
//! runs; [`SwitchState::progress`] turns them into the panel's line
//! ("Writing handoff…", "Starting Codex…"). A failure keeps the panel open
//! with the daemon's message, which says which runner the orchestrator is on
//! now, and offers Keep <previous> or Try again.

use shelbi_core::RunnerKind;
use shelbi_proto::control::SwitchPhase;
use shelbi_state::agents_config::AgentsConfig;

use crate::harness_picker::{model_label, HarnessPicker};
use crate::settings::agents::{runner_label, sentence};
use crate::source::ProjectLink;
use crate::state_write::{self, StateWrite};
use crate::view::OrchestratorSwitchModel;

/// The header chip's tooltip and the palette command's title.
pub const OPEN_LABEL: &str = "Switch provider";
pub const TITLE: &str = "Switch orchestrator";
pub const HARNESS_LABEL: &str = "Harness";
pub const MODEL_LABEL: &str = "Model";
pub const BODY: &str =
    "The current orchestrator writes a handoff, then restarts on the new provider. Workers keep running.";
pub const CANCEL: &str = "Cancel";
pub const SWITCH: &str = "Switch & reload";
pub const TRY_AGAIN: &str = "Try again";
/// Shown in the pickers while the agents are read.
pub const LOADING: &str = "Loading…";

/// The agent whose settings the switch writes.
const AGENT: &str = shelbi_state::ORCHESTRATOR_AGENT;

/// Read what the switch shows and starts from: the project's agents through
/// the window's source. Blocking: run it off the UI thread.
pub fn load(source: &dyn crate::source::ProjectSource) -> Result<AgentsConfig, String> {
    source.agents_config()
}

/// What a header chip says for `runner` on `model`: "Claude Code · Opus",
/// "Codex" (the runner's default model).
pub fn chip_label(runner: RunnerKind, model: Option<&str>) -> String {
    match model {
        Some(model) => format!("{} · {}", runner_label(runner), model_label(model)),
        None => runner_label(runner).to_string(),
    }
}

/// Where a switch stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Idle,
    /// The daemon is running it; the phase it last reported.
    Running(Phase),
    /// It failed; the daemon's message (which runner is on now included).
    Failed(String),
}

/// A running switch's phase, as the panel names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Saving,
    Handoff,
    Starting(RunnerKind),
    RollingBack(RunnerKind),
}

impl Phase {
    /// The panel's progress line.
    pub fn message(self) -> String {
        match self {
            Phase::Saving => "Saving…".into(),
            Phase::Handoff => "Writing handoff…".into(),
            Phase::Starting(kind) => format!("Starting {}…", runner_label(kind)),
            Phase::RollingBack(kind) => format!("Going back to {}…", runner_label(kind)),
        }
    }
}

/// A switch to run off the UI thread ([`run`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchJob {
    pub project: String,
    pub runner: RunnerKind,
    pub model: Option<String>,
}

/// Send `job` to the project's daemon through the window's `link` (`None`:
/// this machine's), handing `progress` each phase line it reports (for
/// [`SwitchState::progress`]). Blocking: the daemon waits for the handoff
/// and for the new session to settle.
pub fn run(job: &SwitchJob, link: Option<&ProjectLink>, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
    state_write::write_with_progress(&job.project, link, job.write(), progress).map_err(|e| sentence(&e))
}

impl SwitchJob {
    /// The write [`run`] sends.
    pub fn write(&self) -> StateWrite {
        StateWrite::SwitchOrchestrator {
            runner: self.runner.as_str().to_string(),
            model: self.model.clone(),
        }
    }
}

/// The switch panel's state.
#[derive(Debug, Clone)]
pub struct SwitchState {
    project: String,
    config: Option<AgentsConfig>,
    load_error: Option<String>,
    open: bool,
    picker: HarnessPicker,
    status: Status,
    /// The running (or last) switch's runners: what it starts, what it
    /// would go back to.
    running: Option<(RunnerKind, RunnerKind)>,
}

impl SwitchState {
    pub fn new(project: &str) -> SwitchState {
        SwitchState {
            project: project.to_string(),
            config: None,
            load_error: None,
            open: false,
            picker: HarnessPicker::default(),
            status: Status::Idle,
            running: None,
        }
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    /// [`load`]'s result. A closed panel's pickers follow it; an open one
    /// keeps the choice being made.
    pub fn loaded(&mut self, read: Result<AgentsConfig, String>) {
        match read {
            Ok(config) => {
                self.config = Some(config);
                self.load_error = None;
                if !self.open {
                    self.reset_picker();
                }
            }
            Err(e) => {
                self.load_error = Some(format!("Couldn’t read the orchestrator’s settings: {}", sentence(&e)));
            }
        }
    }

    /// The agents have been read.
    pub fn is_loaded(&self) -> bool {
        self.config.is_some()
    }

    /// The runner and model the orchestrator launches on now, once read.
    pub fn current(&self) -> Option<(RunnerKind, Option<String>)> {
        let config = self.config.as_ref()?;
        let runner = config.orchestrator_runner()?;
        Some((runner, effective_model(config, runner)))
    }

    /// The header chip's label, once read.
    pub fn chip(&self) -> Option<String> {
        self.current().map(|(runner, model)| chip_label(runner, model.as_deref()))
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// A switch is running.
    pub fn busy(&self) -> bool {
        matches!(self.status, Status::Running(_))
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// Open the panel on the current choice (the chip, the palette's
    /// Switch orchestrator provider). A running switch's panel just shows.
    pub fn open(&mut self) {
        if !self.open && !self.busy() {
            self.reset_picker();
            self.status = Status::Idle;
        }
        self.open = true;
    }

    /// Cancel, or Keep <previous> after a failure: close the panel. Not
    /// while a switch runs (it can't be called back).
    pub fn close(&mut self) {
        if self.busy() {
            return;
        }
        self.open = false;
        self.status = Status::Idle;
        self.reset_picker();
    }

    /// Choose the harness: its model starts as the one it already uses.
    pub fn select_runner(&mut self, kind: RunnerKind) {
        if self.busy() || kind == self.picker.runner() {
            return;
        }
        let model = self.config.as_ref().and_then(|c| effective_model(c, kind));
        self.picker.set_runner(kind, model);
        self.clear_failure();
    }

    /// Choose the model: a suggestion, any other text (trimmed; blank is the
    /// runner's default), or `None`.
    pub fn select_model(&mut self, model: Option<&str>) {
        if self.busy() || !self.picker.takes_model() {
            return;
        }
        self.picker.set_model(model);
        self.clear_failure();
    }

    /// The runner chosen.
    pub fn runner(&self) -> RunnerKind {
        self.picker.runner()
    }

    /// The model chosen (`None`: the runner's default).
    pub fn model_choice(&self) -> Option<&str> {
        self.picker.model()
    }

    /// The choice differs from what the orchestrator runs on.
    pub fn changed(&self) -> bool {
        match self.current() {
            Some((runner, model)) => runner != self.picker.runner() || model.as_deref() != self.picker.model(),
            None => false,
        }
    }

    /// Switch & reload (or Try again): the job to run ([`run`]), or `None`
    /// when there's nothing to switch to, the agents aren't read, or one runs.
    pub fn begin(&mut self) -> Option<SwitchJob> {
        if !self.open || self.busy() || !self.changed() {
            return None;
        }
        let (from, _) = self.current()?;
        let runner = self.picker.runner();
        self.running = Some((runner, from));
        self.status = Status::Running(Phase::Saving);
        Some(SwitchJob {
            project: self.project.clone(),
            runner,
            model: self.picker.model().map(str::to_string),
        })
    }

    /// A line the daemon reported while the switch runs: a phase token moves
    /// the progress line; anything else is ignored.
    pub fn progress(&mut self, line: &str) {
        let (Status::Running(_), Some((to, from))) = (&self.status, self.running) else {
            return;
        };
        let phase = match SwitchPhase::from_token(line) {
            Some(SwitchPhase::Saving) => Phase::Saving,
            Some(SwitchPhase::Handoff) => Phase::Handoff,
            Some(SwitchPhase::Starting) => Phase::Starting(to),
            Some(SwitchPhase::RollingBack) => Phase::RollingBack(from),
            None => return,
        };
        self.status = Status::Running(phase);
    }

    /// [`run`]'s result. Done: the panel closes (the client reads the agents
    /// again so the chip follows, and its terminal reattaches to the new
    /// session). Failed: the panel stays with the message and Keep / Try
    /// again; the client reads the agents again too (the daemon put the
    /// previous runner back).
    pub fn finished(&mut self, result: Result<(), String>) {
        if !self.busy() {
            return;
        }
        match result {
            Ok(()) => {
                self.status = Status::Idle;
                self.open = false;
            }
            Err(e) => self.status = Status::Failed(e),
        }
    }

    fn clear_failure(&mut self) {
        if matches!(self.status, Status::Failed(_)) {
            self.status = Status::Idle;
        }
    }

    fn reset_picker(&mut self) {
        if let Some((runner, model)) = self.current() {
            self.picker = HarnessPicker::new(runner, model);
        }
    }

    // -----------------------------------------------------------------------
    // What a client draws

    pub fn model(&self) -> OrchestratorSwitchModel {
        let loaded = self.current().is_some();
        let failed = matches!(self.status, Status::Failed(_));
        let previous = self.running.map(|(_, from)| from).or_else(|| self.current().map(|(r, _)| r));
        OrchestratorSwitchModel {
            chip: self.chip(),
            open: self.open,
            loading: !loaded,
            harnesses: self.picker.harnesses(),
            models: self.picker.models(),
            model_label: self.picker.model_label(),
            model_enabled: loaded && !self.busy() && self.picker.takes_model(),
            model_note: self.model_note(),
            progress: match self.status {
                Status::Running(phase) => Some(phase.message()),
                _ => None,
            },
            error: match &self.status {
                Status::Failed(e) => Some(e.clone()),
                _ => self.load_error.clone(),
            },
            cancel_label: match (failed, previous) {
                (true, Some(kind)) => format!("Keep {}", runner_label(kind)),
                _ => CANCEL.into(),
            },
            switch_label: if failed { TRY_AGAIN.into() } else { SWITCH.into() },
            can_switch: loaded && !self.busy() && self.changed(),
            busy: self.busy(),
        }
    }

    fn model_note(&self) -> Option<String> {
        let runner = self.picker.runner();
        if !self.picker.takes_model() {
            return Some(crate::harness_picker::no_model_note(runner));
        }
        let project = self.config.as_ref()?.project_model(runner)?;
        (self.picker.model() != Some(project)).then(|| {
            format!(
                "The project’s settings set {} for every {} agent, over this choice.",
                model_label(project),
                runner_label(runner)
            )
        })
    }
}

/// The model `kind` launches the orchestrator with: the project's
/// `runners.<kind>.model`, else the orchestrator agent's.
fn effective_model(config: &AgentsConfig, kind: RunnerKind) -> Option<String> {
    config
        .project_model(kind)
        .or_else(|| config.agent(AGENT)?.model(kind))
        .map(str::to_string)
}

#[cfg(test)]
#[path = "orchestrator_switch_tests.rs"]
mod tests;
