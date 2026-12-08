//! A session view's Switch provider, toolkit-free
//! (`orchestrator-provider-switch`, every session since
//! `agent-provider-switcher`): pick the harness and model a running agent
//! session runs on (the orchestrator, a workspace's Developer or gate agent,
//! a review slot's Review agent), choose whether that lasts for this session
//! or becomes the agent's default, confirm, and it comes back up on them
//! with no Shelbi restart. Both clients drive this one state and only render
//! it ([`SwitchState::model`]).
//!
//! ```text
//! ┌ alpha · Developer ─────────────────────────── [ Claude Code · Opus ▾ ] ┐
//! │   Switch provider for alpha (Developer)                                │
//! │   Harness  [ Codex        ▾ ]                                          │
//! │   Model    [ GPT-6.2      ▾ ]                                          │
//! │   Apply to  (•) This session   ( ) Developer default                   │
//! │   alpha writes a handoff, then restarts on the new provider and        │
//! │   continues its issue. Other sessions keep running.                    │
//! │                                       [ Cancel ]  [ Switch & reload ]  │
//! └────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! What the session runs on is read from the project's agents ([`load`], the
//! window's source, so a remote window reads the far machine's), which carry
//! the running sessions' own overrides
//! ([`AgentsConfig::session_runners`]): a "This session" switch's override
//! when one speaks for the session, else its agent's default (for the
//! orchestrator, the kind of the runner `orchestrator.runner` names; for a
//! worker, the project's pin for its agent, else the agent's preferred
//! runner), on the model its launch uses (the project's `runners.<kind>.model`,
//! else the agent's). The pickers are the onboarding's ([`HarnessPicker`]),
//! with only the harnesses the agent's `requires.runner_kinds` allows.
//!
//! Switch & reload sends one [`StateWrite::SwitchSession`] to the project's
//! daemon ([`run`]), which saves the choice (the session's override, or the
//! agent's settings where Settings ▸ Agents shows them), waits for a worker
//! mid-turn, asks the outgoing session for its handoff, replaces the session
//! and puts the previous runner back if the new one won't start
//! (`shelbi_orchestrator::switch`). The daemon reports each phase while it
//! runs; [`SwitchState::progress`] turns them into the panel's line
//! ("Waiting for its turn to end…", "Starting Codex…"). A failure keeps the
//! panel open with the daemon's message, which says which runner the session
//! is on now, and offers Keep <previous> or Try again.

use shelbi_core::RunnerKind;
use shelbi_proto::control::{SwitchPhase, SwitchScope, SwitchSession};
use shelbi_state::agents_config::AgentsConfig;

use crate::harness_picker::{model_label, HarnessPicker};
use crate::settings::agents::{runner_label, sentence};
use crate::source::ProjectLink;
use crate::state_write::{self, StateWrite};
use crate::view::{OrchestratorSwitchModel, ScopeOption};

/// The header chip's tooltip and the palette command's title.
pub const OPEN_LABEL: &str = "Switch provider";
/// The orchestrator's panel title.
pub const TITLE: &str = "Switch provider for the orchestrator";
pub const HARNESS_LABEL: &str = "Harness";
pub const MODEL_LABEL: &str = "Model";
pub const SCOPE_LABEL: &str = "Apply to";
pub const THIS_SESSION: &str = "This session";
/// The orchestrator's body with "This session" chosen.
pub const BODY: &str = "The orchestrator writes a handoff, then restarts on the new provider until its next \
                        restart. Workers keep running.";
pub const CANCEL: &str = "Cancel";
pub const SWITCH: &str = "Switch & reload";
pub const TRY_AGAIN: &str = "Try again";
/// Shown in the pickers while the agents are read.
pub const LOADING: &str = "Loading…";

/// Read what the switch shows and starts from: the project's agents through
/// the window's source (with the running sessions' overrides). Blocking: run
/// it off the UI thread.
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

/// An agent's name as a person reads it: `developer` → `Developer`, `qa` →
/// `QA`.
pub fn agent_title(agent: &str) -> String {
    match agent {
        "qa" => "QA".to_string(),
        _ => {
            let mut chars = agent.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
    }
}

/// The session a switch panel is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The project's orchestrator.
    Orchestrator,
    /// The agent session of a workspace working (or serving) `task`.
    Workspace { workspace: String, agent: String, task: String },
}

impl Target {
    /// The agent the session runs.
    pub fn agent(&self) -> &str {
        match self {
            Target::Orchestrator => shelbi_state::ORCHESTRATOR_AGENT,
            Target::Workspace { agent, .. } => agent,
        }
    }

    /// The workspace, for a worker.
    pub fn workspace(&self) -> Option<&str> {
        match self {
            Target::Orchestrator => None,
            Target::Workspace { workspace, .. } => Some(workspace),
        }
    }

    /// The session as the daemon's write names it.
    pub fn session(&self) -> SwitchSession {
        match self {
            Target::Orchestrator => SwitchSession::Orchestrator,
            Target::Workspace { workspace, .. } => SwitchSession::Workspace { workspace: workspace.clone() },
        }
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
    /// A worker is mid-turn: waiting for it to finish.
    Waiting,
    Handoff,
    Starting(RunnerKind),
    RollingBack(RunnerKind),
}

impl Phase {
    /// The panel's progress line.
    pub fn message(self) -> String {
        match self {
            Phase::Saving => "Saving…".into(),
            Phase::Waiting => "Waiting for its turn to end…".into(),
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
    pub session: SwitchSession,
    pub runner: RunnerKind,
    pub model: Option<String>,
    pub scope: SwitchScope,
}

/// Send `job` to the project's daemon through the window's `link` (`None`:
/// this machine's), handing `progress` each phase line it reports (for
/// [`SwitchState::progress`]). Blocking: the daemon waits for a worker's turn
/// to end, for the handoff and for the new session to settle.
pub fn run(job: &SwitchJob, link: Option<&ProjectLink>, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
    state_write::write_with_progress(&job.project, link, job.write(), progress).map_err(|e| sentence(&e))
}

impl SwitchJob {
    /// The write [`run`] sends.
    pub fn write(&self) -> StateWrite {
        StateWrite::SwitchSession {
            session: self.session.clone(),
            runner: self.runner.as_str().to_string(),
            model: self.model.clone(),
            scope: self.scope,
        }
    }
}

/// The switch panel's state.
#[derive(Debug, Clone)]
pub struct SwitchState {
    project: String,
    target: Target,
    config: Option<AgentsConfig>,
    load_error: Option<String>,
    open: bool,
    picker: HarnessPicker,
    scope: SwitchScope,
    status: Status,
    /// The running (or last) switch's runners: what it starts, what it
    /// would go back to.
    running: Option<(RunnerKind, RunnerKind)>,
}

impl SwitchState {
    /// The orchestrator's panel.
    pub fn new(project: &str) -> SwitchState {
        SwitchState::for_target(project, Target::Orchestrator)
    }

    /// The panel for `target`'s session.
    pub fn for_target(project: &str, target: Target) -> SwitchState {
        SwitchState {
            project: project.to_string(),
            target,
            config: None,
            load_error: None,
            open: false,
            picker: HarnessPicker::default(),
            scope: SwitchScope::Session,
            status: Status::Idle,
            running: None,
        }
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    /// The session moved on (a worker's row now names another issue or
    /// agent). A closed panel follows it; an open or running one keeps the
    /// session it was opened for, and follows once closed.
    pub fn set_target(&mut self, target: Target) {
        if target == self.target || self.open || self.busy() {
            return;
        }
        self.target = target;
        self.status = Status::Idle;
        self.reset_picker();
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
                self.load_error = Some(format!("Couldn’t read the agents’ settings: {}", sentence(&e)));
            }
        }
    }

    /// The agents have been read.
    pub fn is_loaded(&self) -> bool {
        self.config.is_some()
    }

    /// The runner and model the session launches on now, once read: its own
    /// override when one speaks for it, else its agent's default.
    pub fn current(&self) -> Option<(RunnerKind, Option<String>)> {
        let config = self.config.as_ref()?;
        let sessions = config.session_runners();
        let over = match &self.target {
            Target::Orchestrator => sessions.orchestrator.clone(),
            Target::Workspace { workspace, agent, task } => sessions.workspace(workspace, task, agent).map(|o| o.choice()),
        };
        match over {
            Some(choice) => {
                let model = choice.model.or_else(|| effective_model(config, choice.runner, self.target.agent()));
                Some((choice.runner, model))
            }
            None => self.agent_default(),
        }
    }

    /// The runner and model the session's agent starts on by default.
    pub fn agent_default(&self) -> Option<(RunnerKind, Option<String>)> {
        let config = self.config.as_ref()?;
        let agent = self.target.agent();
        let runner = match &self.target {
            Target::Orchestrator => config.orchestrator_runner()?,
            Target::Workspace { .. } => config
                .project_runner_pin(agent)
                .or_else(|| config.agent(agent).and_then(|a| a.preferred_runner()))
                .unwrap_or(RunnerKind::Claude),
        };
        Some((runner, effective_model(config, runner, agent)))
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
            self.scope = SwitchScope::Session;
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

    /// The harnesses the session's agent may run on (its
    /// `requires.runner_kinds`; every one when it lists none).
    pub fn allows(&self, kind: RunnerKind) -> bool {
        let Some(agent) = self.config.as_ref().and_then(|c| c.agent(self.target.agent())) else {
            return true;
        };
        match &agent.manifest().requires {
            Some(requires) if !requires.runner_kinds.is_empty() => requires.runner_kinds.contains(&kind),
            _ => true,
        }
    }

    /// Choose the harness: its model starts as the one it already uses. One
    /// the agent doesn't allow is ignored.
    pub fn select_runner(&mut self, kind: RunnerKind) {
        if self.busy() || kind == self.picker.runner() || !self.allows(kind) {
            return;
        }
        let model = self.config.as_ref().and_then(|c| effective_model(c, kind, self.target.agent()));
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

    /// Choose what the switch applies to.
    pub fn select_scope(&mut self, scope: SwitchScope) {
        if self.busy() || scope == self.scope {
            return;
        }
        self.scope = scope;
        self.clear_failure();
    }

    pub fn scope(&self) -> SwitchScope {
        self.scope
    }

    /// The runner chosen.
    pub fn runner(&self) -> RunnerKind {
        self.picker.runner()
    }

    /// The model chosen (`None`: the runner's default).
    pub fn model_choice(&self) -> Option<&str> {
        self.picker.model()
    }

    /// The choice differs from what the session runs on, or (saving the
    /// agent's default) from that default.
    pub fn changed(&self) -> bool {
        let differs = |current: Option<(RunnerKind, Option<String>)>| match current {
            Some((runner, model)) => runner != self.picker.runner() || model.as_deref() != self.picker.model(),
            None => false,
        };
        differs(self.current()) || (self.scope == SwitchScope::AgentDefault && differs(self.agent_default()))
    }

    /// Why the agent's default can't take this choice: the project pins the
    /// agent to another runner over its default.
    fn pinned(&self) -> Option<String> {
        if self.scope != SwitchScope::AgentDefault {
            return None;
        }
        let Target::Workspace { agent, .. } = &self.target else {
            return None;
        };
        let pin = self.config.as_ref()?.project_runner_pin(agent)?;
        (pin != self.picker.runner()).then(|| {
            format!(
                "The project’s settings pin the {} agent to {}, over its default. Switch this session only, or \
                 change the pin.",
                agent_title(agent),
                runner_label(pin)
            )
        })
    }

    /// Switch & reload (or Try again): the job to run ([`run`]), or `None`
    /// when there's nothing to switch to, the agents aren't read, or one runs.
    pub fn begin(&mut self) -> Option<SwitchJob> {
        if !self.open || self.busy() || !self.changed() || self.pinned().is_some() {
            return None;
        }
        let (from, _) = self.current()?;
        let runner = self.picker.runner();
        self.running = Some((runner, from));
        self.status = Status::Running(Phase::Saving);
        Some(SwitchJob {
            project: self.project.clone(),
            session: self.target.session(),
            runner,
            model: self.picker.model().map(str::to_string),
            scope: self.scope,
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
            Some(SwitchPhase::Waiting) => Phase::Waiting,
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

    /// The line a client flashes once a switch landed.
    pub fn switched_line(&self) -> String {
        let to = chip_label(self.picker.runner(), self.picker.model());
        match &self.target {
            Target::Orchestrator => format!("Orchestrator restarted on {to}."),
            Target::Workspace { workspace, .. } => format!("{workspace} restarted on {to}."),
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

    /// The panel's title.
    pub fn title(&self) -> String {
        match &self.target {
            Target::Orchestrator => TITLE.to_string(),
            Target::Workspace { workspace, agent, .. } => {
                format!("Switch provider for {workspace} ({})", agent_title(agent))
            }
        }
    }

    /// What the switch does, for the scope chosen.
    pub fn body(&self) -> String {
        let agent = agent_title(self.target.agent());
        match (self.scope, &self.target) {
            (SwitchScope::Session, Target::Orchestrator) => BODY.to_string(),
            (SwitchScope::Session, Target::Workspace { workspace, .. }) => format!(
                "{workspace} writes a handoff, then restarts on the new provider and continues its issue. Other \
                 sessions keep running."
            ),
            (SwitchScope::AgentDefault, _) => format!(
                "Saves {} as the {agent} default. New {agent} sessions start on it; this session restarts on it now.",
                chip_label(self.picker.runner(), self.picker.model())
            ),
        }
    }

    /// The scope choices: This session, <Agent> default.
    pub fn scopes(&self) -> Vec<ScopeOption> {
        let agent = agent_title(self.target.agent());
        [(SwitchScope::Session, THIS_SESSION.to_string()), (SwitchScope::AgentDefault, format!("{agent} default"))]
            .into_iter()
            .map(|(scope, label)| ScopeOption { scope, label, selected: scope == self.scope })
            .collect()
    }

    pub fn model(&self) -> OrchestratorSwitchModel {
        let loaded = self.current().is_some();
        let failed = matches!(self.status, Status::Failed(_));
        let previous = self.running.map(|(_, from)| from).or_else(|| self.current().map(|(r, _)| r));
        let mut harnesses = self.picker.harnesses();
        harnesses.retain(|h| self.allows(h.kind));
        OrchestratorSwitchModel {
            chip: self.chip(),
            open: self.open,
            loading: !loaded,
            title: self.title(),
            harnesses,
            models: self.picker.models(),
            model_label: self.picker.model_label(),
            model_enabled: loaded && !self.busy() && self.picker.takes_model(),
            model_note: self.model_note(),
            scopes: self.scopes(),
            scope_enabled: loaded && !self.busy(),
            scope_note: self.pinned(),
            body: self.body(),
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
            can_switch: loaded && !self.busy() && self.changed() && self.pinned().is_none(),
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

/// The model `kind` launches `agent` with: the project's
/// `runners.<kind>.model`, else the agent's.
fn effective_model(config: &AgentsConfig, kind: RunnerKind, agent: &str) -> Option<String> {
    config
        .project_model(kind)
        .or_else(|| config.agent(agent)?.model(kind))
        .map(str::to_string)
}

#[cfg(test)]
#[path = "orchestrator_switch_tests.rs"]
mod tests;
