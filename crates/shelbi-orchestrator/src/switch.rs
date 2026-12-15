//! Switching a running agent session to another provider (runner) or model
//! from the app, with no Shelbi restart (`orchestrator-provider-switch`,
//! generalized to every session by `agent-provider-switcher`).
//!
//! The project's daemon runs [`switch_session`] for a client's
//! [`StateWrite::SwitchSession`](shelbi_proto::control::StateWrite::SwitchSession)
//! (and the older `SwitchOrchestrator`, which is the orchestrator saved as
//! its default). The scope ([`SwitchScope`]) decides what is saved:
//!
//! - **This session** ([`SwitchScope::Session`]): an override kept with the
//!   session's state ([`shelbi_state::session_runner`]), which the session's
//!   launch reads and which ends with the session. The agent's settings are
//!   untouched.
//! - **Agent default** ([`SwitchScope::AgentDefault`]): the agent's settings,
//!   where Settings ▸ Agents edits them (for the orchestrator also
//!   `orchestrator.runner`); any override the session had is dropped.
//!
//! The orchestrator ([`switch_orchestrator_with`]):
//!
//! 1. **Save** ([`SwitchPhase::Saving`]), keeping a byte snapshot of every
//!    file it touches for step 4.
//! 2. **Handoff** ([`SwitchPhase::Handoff`]): the live orchestrator is asked
//!    for its handoff, exactly as `shelbi reload` asks
//!    ([`crate::handoff::request_orchestrator_handoff`]). This runs after the
//!    save on purpose: its runner-transition preflight reads the runner the
//!    orchestrator launches on next, so a Codex → Claude switch hands the
//!    Codex event queue over and archives the native thread here, and a
//!    same-runner Codex model change keeps its native thread.
//! 3. **Start** ([`SwitchPhase::Starting`]): the orchestrator's session is
//!    replaced ([`crate::replace_orchestrator_session`]); the new one reads
//!    the saved runner and model and ingests the handoff. Workers, review
//!    slots and the daemon are never touched. The replacement must still be
//!    alive after [`SETTLE`]: a runner whose CLI isn't installed exits at
//!    once, and its session with it.
//! 4. **Roll back** ([`SwitchPhase::RollingBack`]) when step 2 refuses or
//!    step 3 fails: the snapshot is put back and the orchestrator relaunched
//!    on the previous runner, so the project is never left without one. The
//!    error says what failed and that the previous runner is back.
//!
//! A worker ([`switch_worker_with`]): the session of the issue its workspace
//! is working (a dev workspace's Developer or gate agent, a review slot's
//! Review agent), under the same four steps plus a wait:
//!
//! 1. **Save**, as above, for the issue's agent. A runner the agent's
//!    `requires.runner_kinds` leaves out is refused, and so is an agent
//!    default the project's `agents.<name>.runner` pin would override.
//! 2. **Wait** ([`SwitchPhase::Waiting`]): a worker mid-turn is waited for
//!    (up to [`TURN_WAIT`]) so its turn isn't cut off.
//! 3. **Handoff**: the worker is asked to write its handoff in its worktree
//!    (on whichever machine that is); the hub keeps it for the relaunch
//!    ([`shelbi_state::session_runner::write_workspace_handoff`]).
//! 4. **Start**: the worker is relaunched on the same issue: a dev slot
//!    through the stranded-slot resume ([`crate::workspace::resume_workspace_on_task_with`]:
//!    the same branch and worktree, the issue left in its status, the
//!    handoff in its prompt), a review slot by reloading its review. A
//!    conversation is resumed only when the runner kind stays the same.
//! 5. **Roll back** when it won't start: settings back, relaunched on the
//!    previous runner, the handoff kept for it.
//!
//! Every step logs on `events.log` with the project and the session
//! (`orchestrator-switch` / `workspace=<ws> agent-switch`).

use std::path::PathBuf;
use std::time::Duration;

use crate::offline::StartedBy;
use crate::session_backend::SessionBackend;

use shelbi_core::{IssueLaunchConfig, Project, RunnerKind, WorkspaceSpec};
use shelbi_proto::control::{SwitchPhase, SwitchScope, SwitchSession};
use shelbi_state::orchestrator_setup::{self, ChoiceSnapshot, RunnerSetupError};
use shelbi_state::session_runner::{self as sr, FileSnapshot, RunnerChoice, WorkspaceSessionRunner};

use crate::handoff::HandoffOutcome;
use crate::{Error, Result};

/// How long the replacement session must stay alive to count as started.
pub const SETTLE: Duration = Duration::from_secs(5);
const SETTLE_POLL: Duration = Duration::from_millis(100);

/// How long a worker switch waits for a worker mid-turn to finish before it
/// gives up (and changes nothing).
pub const TURN_WAIT: Duration = Duration::from_secs(10 * 60);
const TURN_POLL: Duration = Duration::from_secs(2);

/// How long a worker has to write its handoff once asked.
const WORKER_HANDOFF_TIMEOUT: Duration = Duration::from_secs(90);
const WORKER_HANDOFF_POLL: Duration = Duration::from_millis(500);

/// A session's runner kind and model (`None`: the runner's default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionChoice {
    pub runner: RunnerKind,
    pub model: Option<String>,
}

/// The orchestrator's choice: [`SessionChoice`] by its older name.
pub type OrchestratorChoice = SessionChoice;

impl SessionChoice {
    /// "Codex", "Claude Code on opus": how an error names it.
    pub fn describe(&self) -> String {
        match &self.model {
            Some(model) => format!("{} on {model}", runner_name(self.runner)),
            None => runner_name(self.runner).to_string(),
        }
    }

    /// `codex`, `claude/opus`: how an event line names it.
    fn token(&self) -> String {
        match &self.model {
            Some(model) => format!("{}/{model}", self.runner.as_str()),
            None => self.runner.as_str().to_string(),
        }
    }
}

/// A runner kind as the user knows it.
pub fn runner_name(kind: RunnerKind) -> &'static str {
    match kind {
        RunnerKind::Claude => "Claude Code",
        RunnerKind::Codex => "Codex",
        RunnerKind::OpenCode => "OpenCode",
        RunnerKind::Grok => "Grok",
        RunnerKind::Antigravity => "Antigravity",
        RunnerKind::Pi => "Pi",
        RunnerKind::Generic => "the custom runner",
    }
}

/// What `project`'s orchestrator launches on now: the kind of the runner
/// `orchestrator.runner` names and [`shelbi_core::orchestrator_model`], with
/// its session's own override on top
/// ([`sr::load_orchestrator_project`]).
pub fn current_choice(project: &str) -> Result<OrchestratorChoice> {
    let loaded = sr::load_orchestrator_project(project)?;
    let manifest = shelbi_state::load_agent_manifest(project, shelbi_state::ORCHESTRATOR_AGENT)
        .ok()
        .flatten();
    Ok(SessionChoice {
        runner: orchestrator_setup::orchestrator_runner_kind(&loaded),
        model: shelbi_core::orchestrator_model(&loaded, manifest.as_ref()),
    })
}

/// A switch that landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchOutcome {
    pub from: SessionChoice,
    pub to: SessionChoice,
    pub handoff: HandoffOutcome,
}

/// Switch one of `project`'s running sessions to `runner` on `model` for
/// `scope` and restart it there (see the module docs), reporting each phase
/// to `progress`. `Err` is the message the session's view shows: what
/// failed, and which runner the session is on now. Blocking.
pub fn switch_session(
    project: &str,
    session: &SwitchSession,
    runner: RunnerKind,
    model: Option<&str>,
    scope: SwitchScope,
    progress: &mut dyn FnMut(SwitchPhase),
) -> std::result::Result<SwitchOutcome, String> {
    match session {
        SwitchSession::Orchestrator => switch_orchestrator_with(&LiveOps, project, runner, model, scope, progress),
        SwitchSession::Workspace { workspace } => {
            switch_worker_with(&LiveWorkerOps, project, workspace, runner, model, scope, progress)
        }
    }
}

/// Switch `project`'s orchestrator to `runner` on `model`, saved as its
/// default: the protocol-v12 `SwitchOrchestrator`.
pub fn switch_orchestrator(
    project: &str,
    runner: RunnerKind,
    model: Option<&str>,
    progress: &mut dyn FnMut(SwitchPhase),
) -> std::result::Result<SwitchOutcome, String> {
    switch_orchestrator_with(&LiveOps, project, runner, model, SwitchScope::AgentDefault, progress)
}

// ===========================================================================
// The orchestrator

/// The steps that reach the live orchestrator, behind a seam so the switch's
/// saves, handover and rollback are tested without spawning a session.
pub(crate) trait SwitchOps {
    /// Ask the outgoing orchestrator for its handoff.
    fn handoff(&self, project: &str) -> Result<HandoffOutcome>;
    /// Replace the orchestrator's session with one on the configured runner.
    fn replace(&self, project: &str) -> Result<()>;
    /// The replacement is still running after [`SETTLE`].
    fn came_up(&self, project: &str) -> bool;
}

struct LiveOps;

impl SwitchOps for LiveOps {
    fn handoff(&self, project: &str) -> Result<HandoffOutcome> {
        crate::handoff::request_orchestrator_handoff(project)
    }

    fn replace(&self, project: &str) -> Result<()> {
        crate::replace_orchestrator_session(project)
    }

    fn came_up(&self, project: &str) -> bool {
        let target = crate::SessionTarget::session(format!("shelbi-{project}"));
        stays_alive(&crate::Host::Local, &target)
    }
}

/// `target` is alive now and still after [`SETTLE`].
fn stays_alive(host: &crate::Host, target: &crate::SessionTarget) -> bool {
    let backend = crate::backend();
    let deadline = std::time::Instant::now() + SETTLE;
    loop {
        if !backend.probe(host, target, None).is_alive() {
            return false;
        }
        if std::time::Instant::now() >= deadline {
            return true;
        }
        std::thread::sleep(SETTLE_POLL);
    }
}

/// What a switch's save changed, to put back.
#[derive(Default)]
struct Undo {
    orchestrator: Option<ChoiceSnapshot>,
    files: Vec<FileSnapshot>,
}

impl Undo {
    fn restore(&self) -> std::result::Result<(), String> {
        if let Some(snapshot) = &self.orchestrator {
            snapshot.restore().map_err(|e| e.to_string())?;
        }
        for snapshot in &self.files {
            snapshot.restore().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn restore_quietly(&self, project: &str) {
        if let Err(error) = self.restore() {
            tracing::warn!(project, %error, "couldn't put the session's settings back");
        }
    }
}

/// The model a switch saves: trimmed, blank and a runner that takes none
/// read as `None`.
fn clean_model(runner: RunnerKind, model: Option<&str>) -> Option<&str> {
    model.map(str::trim).filter(|m| !m.is_empty() && shelbi_core::takes_model(runner))
}

pub(crate) fn switch_orchestrator_with(
    ops: &dyn SwitchOps,
    project: &str,
    runner: RunnerKind,
    model: Option<&str>,
    scope: SwitchScope,
    progress: &mut dyn FnMut(SwitchPhase),
) -> std::result::Result<SwitchOutcome, String> {
    let from = current_choice(project).map_err(|e| format!("Couldn't read the orchestrator's settings: {e}"))?;
    let model = clean_model(runner, model);
    let log = |from: &SessionChoice, to: &SessionChoice, result: &str, detail: &str| {
        log_orchestrator(project, from, to, result, detail, scope)
    };

    progress(SwitchPhase::Saving);
    let still = |why: String| format!("{why} The orchestrator is still on {}.", from.describe());
    let undo = save_orchestrator(project, runner, model, scope).map_err(still)?;
    let to = current_choice(project).map_err(|e| {
        undo.restore_quietly(project);
        still(format!("Couldn't read the new settings back: {e}."))
    })?;
    log(&from, &to, "begin", "-");

    progress(SwitchPhase::Handoff);
    let handoff = match ops.handoff(project) {
        Ok(outcome) => outcome,
        Err(e) => {
            // Refused before anything was killed: the old orchestrator runs
            // on, so its settings go back under it.
            undo.restore_quietly(project);
            log(&from, &to, "handoff-refused", &e.to_string());
            return Err(format!(
                "The orchestrator didn't hand off: {}. It's still running on {}.",
                trim(&e),
                from.describe()
            ));
        }
    };

    progress(SwitchPhase::Starting);
    let started = ops.replace(project).map_err(|e| trim(&e)).and_then(|()| {
        if ops.came_up(project) {
            Ok(())
        } else {
            Err(format!("it exited as it started (is the `{}` CLI installed and signed in?)", runner.as_str()))
        }
    });
    match started {
        Ok(()) => {
            log(&from, &to, "ok", handoff.event_token());
            let _ = shelbi_state::clear_orchestrator_supervision_status(project);
            Ok(SwitchOutcome { from, to, handoff })
        }
        Err(why) => {
            progress(SwitchPhase::RollingBack);
            log(&from, &to, "rolled-back", &why);
            let failed = format!("Couldn't start {}: {why}.", to.describe());
            if let Err(e) = undo.restore() {
                return Err(format!(
                    "{failed} Putting {} back failed too ({e}); choose a runner in Settings ▸ Agents.",
                    from.describe()
                ));
            }
            match ops.replace(project) {
                Ok(()) => Err(format!("{failed} The orchestrator is back on {}.", from.describe())),
                Err(e) => Err(format!(
                    "{failed} Its settings are back on {}, but it didn't restart ({}); Shelbi keeps retrying, \
                     or restart it from Settings ▸ Orchestrator.",
                    from.describe(),
                    trim(&e)
                )),
            }
        }
    }
}

/// Save the orchestrator's new choice for `scope`; what to put back.
fn save_orchestrator(
    project: &str,
    runner: RunnerKind,
    model: Option<&str>,
    scope: SwitchScope,
) -> std::result::Result<Undo, String> {
    let override_path = sr::orchestrator_session_runner_path(project).map_err(|e| e.to_string())?;
    let override_snapshot = FileSnapshot::take([override_path]).map_err(|e| e.to_string())?;
    let mut undo = Undo { orchestrator: None, files: vec![override_snapshot] };
    match scope {
        SwitchScope::AgentDefault => {
            let snapshot = orchestrator_setup::set_orchestrator_choice(project, runner, model).map_err(|e| match e {
                RunnerSetupError::NotDeclared(_) => e.to_string(),
                RunnerSetupError::File { .. } => format!("Couldn't save the orchestrator's settings: {e}"),
            })?;
            undo.orchestrator = Some(snapshot);
            // The default is what runs now: a session override would hide it.
            if let Err(e) = sr::clear_orchestrator_session_runner(project) {
                undo.restore_quietly(project);
                return Err(format!("Couldn't clear the orchestrator's session override: {e}"));
            }
        }
        SwitchScope::Session => {
            let loaded = shelbi_state::load_project(project).map_err(|e| e.to_string())?;
            if runner == RunnerKind::Generic && !orchestrator_setup::runner_declared(&loaded, runner) {
                return Err(RunnerSetupError::NotDeclared(runner).to_string());
            }
            let choice = RunnerChoice { runner, model: model.map(str::to_string) };
            sr::write_orchestrator_session_runner(project, &choice)
                .map_err(|e| format!("Couldn't save the orchestrator's session override: {e}"))?;
        }
    }
    Ok(undo)
}

/// One `orchestrator-switch` line on `events.log`. Best-effort.
fn log_orchestrator(
    project: &str,
    from: &SessionChoice,
    to: &SessionChoice,
    result: &str,
    detail: &str,
    scope: SwitchScope,
) {
    let detail: String = detail.chars().take(200).collect();
    if let Err(error) = shelbi_state::append_orchestrator_switch_event(
        project,
        result,
        &from.token(),
        &to.token(),
        &detail,
        scope.token(),
    ) {
        tracing::debug!(project, %error, "couldn't log the orchestrator switch");
    }
}

// ===========================================================================
// A worker

/// The worker session a switch acts on: the issue its workspace is working,
/// and the agent running it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSession {
    pub workspace: WorkspaceSpec,
    pub task: String,
    pub agent: String,
    /// A review slot serving the issue (the Review agent), rather than a dev
    /// workspace working it.
    pub review: bool,
    /// The issue's own `launch:` block.
    pub task_launch: Option<IssueLaunchConfig>,
}

/// Find `workspace`'s running session: the issue it is working (a dev slot)
/// or serving (a review slot), through the board the daemon keeps.
pub fn worker_session(project: &Project, workspace: &str) -> std::result::Result<WorkerSession, String> {
    let spec = project
        .workspace(workspace)
        .cloned()
        .ok_or_else(|| format!("`{workspace}` isn't a workspace in this project."))?;
    let occupancy = shelbi_state::occupancy::BoardOccupancy::read(project)
        .map_err(|e| format!("Couldn't read the board: {e}."))?;
    let (issue, review) = match occupancy.of(workspace) {
        shelbi_state::occupancy::SlotOccupancy::Working { issue } => (issue, false),
        shelbi_state::occupancy::SlotOccupancy::Serving { issue } => (issue, true),
        _ => return Err(format!("{workspace} isn't working an issue, so there's no session to switch.")),
    };
    let agent = if review {
        shelbi_state::REVIEW_AGENT.to_string()
    } else {
        crate::dispatch::resolve_active_agent(&project.name, &issue)
    };
    Ok(WorkerSession { workspace: spec, task: issue.id.clone(), agent, review, task_launch: issue.launch.clone() })
}

/// What `w`'s session launches on now: its agent's chain, its issue's
/// `launch:` block, and its own override on top.
pub fn worker_choice(project: &Project, w: &WorkerSession) -> SessionChoice {
    let manifest = shelbi_state::load_agent_manifest(&project.name, &w.agent).ok().flatten();
    let session = crate::workspace::session_launch_override(
        project,
        &w.workspace,
        Some(&w.agent),
        &w.task,
        w.task_launch.as_ref(),
    );
    let launch = shelbi_core::resolve_agent_launch(
        project,
        &w.agent,
        manifest.as_ref(),
        session.as_ref().or(w.task_launch.as_ref()),
    );
    SessionChoice { runner: launch.kind, model: launch.model }
}

/// The steps that reach a live worker, behind a seam for the tests.
pub(crate) trait WorkerOps {
    /// The worker is mid-turn.
    fn mid_turn(&self, project: &str, w: &WorkerSession) -> bool;
    /// Wait between two [`mid_turn`](Self::mid_turn) checks.
    fn pause(&self, wait: Duration);
    /// Ask the worker for its handoff: the outcome, and its text when it
    /// wrote one.
    fn handoff(&self, project: &Project, w: &WorkerSession) -> (HandoffOutcome, Option<String>);
    /// Relaunch the worker on its issue with what the settings name now.
    fn relaunch(&self, project: &str, w: &WorkerSession, continue_conversation: bool) -> Result<()>;
    /// The relaunched session is still running after [`SETTLE`].
    fn came_up(&self, project: &Project, w: &WorkerSession) -> bool;
}

struct LiveWorkerOps;

impl WorkerOps for LiveWorkerOps {
    fn mid_turn(&self, project: &str, w: &WorkerSession) -> bool {
        shelbi_state::load_workspace_status(project, &w.workspace.name)
            .ok()
            .flatten()
            .is_some_and(|s| s.state == shelbi_state::WorkspaceState::Working)
    }

    fn pause(&self, wait: Duration) {
        std::thread::sleep(wait);
    }

    fn handoff(&self, project: &Project, w: &WorkerSession) -> (HandoffOutcome, Option<String>) {
        request_worker_handoff(project, w)
    }

    fn relaunch(&self, project: &str, w: &WorkerSession, continue_conversation: bool) -> Result<()> {
        relaunch_worker(project, w, continue_conversation)
    }

    fn came_up(&self, project: &Project, w: &WorkerSession) -> bool {
        let Some(machine) = project.machine(&w.workspace.machine) else {
            return false;
        };
        let Ok(target) = crate::workspace::workspace_target(project, &w.workspace) else {
            return false;
        };
        stays_alive(&machine.host(), &target)
    }
}

/// `<worktree>/.shelbi/shelbi-handoff.md`: where a worker writes its handoff
/// when a switch asks (`.shelbi/` is the worktree's git-excluded namespace).
pub fn worker_handoff_path(project: &Project, workspace: &WorkspaceSpec) -> Option<PathBuf> {
    let machine = project.machine(&workspace.machine)?;
    Some(crate::workspace::workspace_worktree(machine, workspace).join(".shelbi").join("shelbi-handoff.md"))
}

fn worker_handoff_request(path: &std::path::Path, task: &str) -> String {
    format!(
        "[shelbi handoff request] This session is about to be restarted on another provider or model, \
         to continue issue `{task}` in this same worktree and branch. Write a handoff for the next session \
         to `{path}`: what you've done, what's in flight, what you were about to do next, and anything \
         the user asked that you haven't finished. Free-form markdown. Don't commit it, and don't do \
         anything else: once the file lands this session is restarted.",
        path = path.display(),
    )
}

/// Deliver the handoff request into `w`'s session and wait for the file,
/// through the verified-submit path the orchestrator's handoff uses.
fn request_worker_handoff(project: &Project, w: &WorkerSession) -> (HandoffOutcome, Option<String>) {
    let (Some(machine), Some(path)) = (project.machine(&w.workspace.machine), worker_handoff_path(project, &w.workspace))
    else {
        return (HandoffOutcome::PaneNotAlive, None);
    };
    let host = machine.host();
    let Ok(target) = crate::workspace::workspace_target(project, &w.workspace) else {
        return (HandoffOutcome::PaneNotAlive, None);
    };
    if !crate::backend().probe(&host, &target, None).is_alive() {
        return (HandoffOutcome::PaneNotAlive, None);
    }
    let path_text = path.to_string_lossy().into_owned();
    let _ = shelbi_ssh::run(&host, ["rm", "-f", path_text.as_str()]);
    let runner = match crate::workspace::resolve_session_launch(
        project,
        &w.workspace,
        Some(&w.agent),
        &w.task,
        w.task_launch.as_ref(),
    ) {
        Ok(launch) => launch.runner,
        Err(e) => return (HandoffOutcome::SendFailed { reason: e.to_string() }, None),
    };
    let profile = crate::submit::SubmitProfile::for_runner(&runner);
    let baseline = crate::submit::PaneBaseline::capture(&host, &target, profile);
    let request = worker_handoff_request(&path, &w.task);
    let status = match crate::submit::send_verified(&host, &target, &request, &baseline) {
        Ok(status) => status,
        Err(e) => return (HandoffOutcome::SendFailed { reason: e.to_string() }, None),
    };
    if let Some(outcome) = crate::handoff::submit_failure(status) {
        return (outcome, None);
    }
    let deadline = std::time::Instant::now() + WORKER_HANDOFF_TIMEOUT;
    while std::time::Instant::now() < deadline {
        if let Ok(out) = shelbi_ssh::run(&host, ["cat", path_text.as_str()]) {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if out.status.success() && !text.is_empty() {
                let _ = shelbi_ssh::run(&host, ["rm", "-f", path_text.as_str()]);
                return (HandoffOutcome::Written { path }, Some(text));
            }
        }
        std::thread::sleep(WORKER_HANDOFF_POLL);
    }
    (HandoffOutcome::Timeout, None)
}

/// Relaunch `w` on its issue: a dev slot resumes in place (same branch and
/// worktree, the issue left where it is); a review slot reloads its review.
fn relaunch_worker(project_name: &str, w: &WorkerSession, continue_conversation: bool) -> Result<()> {
    if w.review {
        return crate::load::load_review_task(project_name, &w.task, &w.workspace.name).map(|_| ());
    }
    let project = shelbi_state::load_project(project_name)?;
    let store = shelbi_state::issue_store_for_project(&project)?;
    let tf = store
        .get(&w.task)?
        .ok_or_else(|| Error::Other(format!("issue `{}` isn't on the board any more", w.task)))?;
    let workflow = shelbi_state::load_task_workflow(&project.name, &project, &tf.task)?;
    let branch = crate::branch::branch_name_for_task(&project, Some(&workflow), &tf.task)?;
    crate::workspace::resume_workspace_on_task_with(
        crate::workspace::StartSpec {
            project: &project,
            workspace: &w.workspace,
            task_id: &w.task,
            branch: &branch,
            task_body: &tf.body,
            agent: Some(&w.agent),
            launch_override: tf.task.launch.as_ref(),
            // The switched session itself, now on its new runner.
            fresh_dispatch: false,
            started_by: StartedBy::User,
        },
        continue_conversation,
    )
    .map(|_| ())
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

pub(crate) fn switch_worker_with(
    ops: &dyn WorkerOps,
    project_name: &str,
    workspace: &str,
    runner: RunnerKind,
    model: Option<&str>,
    scope: SwitchScope,
    progress: &mut dyn FnMut(SwitchPhase),
) -> std::result::Result<SwitchOutcome, String> {
    let project = shelbi_state::load_project(project_name).map_err(|e| format!("Couldn't read the project: {e}."))?;
    let w = worker_session(&project, workspace)?;
    let agent = agent_title(&w.agent);
    let from = worker_choice(&project, &w);
    let model = clean_model(runner, model);
    let log = |from: &SessionChoice, to: &SessionChoice, result: &str, detail: &str| {
        let detail: String = detail.chars().take(200).collect();
        if let Err(error) = shelbi_state::append_agent_switch_event(
            project_name,
            workspace,
            &w.agent,
            result,
            &from.token(),
            &to.token(),
            &detail,
            scope.token(),
        ) {
            tracing::debug!(project = project_name, %error, "couldn't log the agent switch");
        }
    };
    let still = |why: String| format!("{why} {workspace} is still on {}.", from.describe());

    progress(SwitchPhase::Saving);
    let manifest = shelbi_state::load_agent_manifest(project_name, &w.agent).ok().flatten();
    if let Some(allowed) = manifest.as_ref().and_then(|m| m.requires.as_ref()).map(|r| &r.runner_kinds) {
        if !allowed.is_empty() && !allowed.contains(&runner) {
            let names: Vec<&str> = allowed.iter().map(|k| runner_name(*k)).collect();
            return Err(still(format!(
                "The {agent} agent doesn't run on {} (its agent.yaml allows {}).",
                runner_name(runner),
                names.join(", ")
            )));
        }
    }
    let undo = save_worker(&project, &w, runner, model, scope).map_err(still)?;
    // Read what the session launches on now, from the saved files.
    let reloaded = shelbi_state::load_project(project_name).map_err(|e| {
        undo.restore_quietly(project_name);
        still(format!("Couldn't read the new settings back: {e}."))
    })?;
    let to = worker_choice(&reloaded, &w);
    log(&from, &to, "begin", "-");

    // Don't cut a turn off: wait for it to end.
    let mut waited = Duration::ZERO;
    while ops.mid_turn(project_name, &w) {
        if waited.is_zero() {
            progress(SwitchPhase::Waiting);
            log(&from, &to, "waiting", "mid-turn");
        }
        if waited >= TURN_WAIT {
            undo.restore_quietly(project_name);
            log(&from, &to, "still-busy", "-");
            return Err(format!(
                "{workspace} was still mid-turn after {} minutes, so nothing was switched. It's still on {}; \
                 try again once it's idle.",
                TURN_WAIT.as_secs() / 60,
                from.describe()
            ));
        }
        ops.pause(TURN_POLL);
        waited += TURN_POLL;
    }

    progress(SwitchPhase::Handoff);
    let (handoff, text) = ops.handoff(&reloaded, &w);
    if let Some(text) = &text {
        if let Err(e) = sr::write_workspace_handoff(project_name, workspace, &w.task, text) {
            tracing::warn!(project = project_name, workspace, error = %e, "couldn't keep the worker's handoff");
        }
    }

    progress(SwitchPhase::Starting);
    let continue_conversation = from.runner == to.runner;
    let started = ops.relaunch(project_name, &w, continue_conversation).map_err(|e| trim(&e)).and_then(|()| {
        if ops.came_up(&reloaded, &w) {
            Ok(())
        } else {
            Err(format!("it exited as it started (is the `{}` CLI installed and signed in?)", runner.as_str()))
        }
    });
    match started {
        Ok(()) => {
            log(&from, &to, "ok", handoff.event_token());
            Ok(SwitchOutcome { from, to, handoff })
        }
        Err(why) => {
            progress(SwitchPhase::RollingBack);
            log(&from, &to, "rolled-back", &why);
            let failed = format!("Couldn't start {} on {}: {why}.", workspace, to.describe());
            if let Err(e) = undo.restore() {
                return Err(format!(
                    "{failed} Putting {} back failed too ({e}); choose a runner in Settings ▸ Agents.",
                    from.describe()
                ));
            }
            // The relaunch on the previous runner gets the handoff too (a
            // launch that came up and then died has already claimed it).
            if let Some(text) = &text {
                let _ = sr::write_workspace_handoff(project_name, workspace, &w.task, text);
            }
            match ops.relaunch(project_name, &w, true) {
                Ok(()) => Err(format!("{failed} {workspace} is back on {}.", from.describe())),
                Err(e) => Err(format!(
                    "{failed} Its settings are back on {}, but it didn't restart ({}); Shelbi's supervisor \
                     resumes it, or resume it with `shelbi issue resume {}`.",
                    from.describe(),
                    trim(&e),
                    w.task
                )),
            }
        }
    }
}

/// Save a worker's new choice for `scope`; what to put back.
fn save_worker(
    project: &Project,
    w: &WorkerSession,
    runner: RunnerKind,
    model: Option<&str>,
    scope: SwitchScope,
) -> std::result::Result<Undo, String> {
    let name = &project.name;
    let override_path = sr::workspace_session_runner_path(name, &w.workspace.name).map_err(|e| e.to_string())?;
    let mut undo = Undo { orchestrator: None, files: vec![FileSnapshot::take([override_path]).map_err(|e| e.to_string())?] };
    match scope {
        SwitchScope::Session => {
            if runner == RunnerKind::Generic && project.runner_for_kind(runner).is_none() {
                return Err(RunnerSetupError::NotDeclared(runner).to_string());
            }
            let over = WorkspaceSessionRunner {
                task: w.task.clone(),
                agent: w.agent.clone(),
                runner,
                model: model.map(str::to_string),
            };
            sr::write_workspace_session_runner(name, &w.workspace.name, &over)
                .map_err(|e| format!("Couldn't save the session's override: {e}"))?;
        }
        SwitchScope::AgentDefault => {
            if let Some(pin) = project.agents.get(&w.agent).and_then(|a| a.runner) {
                if pin != runner {
                    return Err(format!(
                        "The project's settings pin the {} agent to {} (`agents.{}.runner`), over its default. \
                         Switch this session only, or change the pin.",
                        agent_title(&w.agent),
                        runner_name(pin),
                        w.agent
                    ));
                }
            }
            let snapshot = sr::set_agent_choice(name, &w.agent, runner, model)
                .map_err(|e| format!("Couldn't save the {} agent's settings: {e}", agent_title(&w.agent)))?;
            undo.files.push(snapshot);
            // The default is what runs now: an override would hide it.
            if let Err(e) = sr::clear_workspace_session_runner(name, &w.workspace.name) {
                undo.restore_quietly(name);
                return Err(format!("Couldn't clear the session's override: {e}"));
            }
        }
    }
    Ok(undo)
}

/// An error's text without the trailing period, to sit inside a sentence.
fn trim(e: &Error) -> String {
    e.to_string().trim().trim_end_matches('.').to_string()
}

#[cfg(test)]
#[path = "switch_tests.rs"]
mod tests;
