//! Switching the orchestrator to another provider (runner) or model from the
//! app, with no Shelbi restart (`orchestrator-provider-switch`).
//!
//! The project's daemon runs [`switch_orchestrator`] for a client's
//! [`StateWrite::SwitchOrchestrator`](shelbi_proto::control::StateWrite::SwitchOrchestrator):
//!
//! 1. **Save** ([`SwitchPhase::Saving`]): the runner and model go into the
//!    files Settings ▸ Agents edits, through
//!    [`shelbi_state::orchestrator_setup::set_orchestrator_choice`], which
//!    keeps a byte snapshot of both for step 4.
//! 2. **Handoff** ([`SwitchPhase::Handoff`]): the live orchestrator is asked
//!    for its handoff, exactly as `shelbi reload` asks
//!    ([`crate::handoff::request_orchestrator_handoff`]). This runs after the
//!    save on purpose: its runner-transition preflight reads the configured
//!    runner, so a Codex → Claude switch hands the Codex event queue over and
//!    archives the native thread here (the queue's actionable batches travel
//!    in the handoff and the event cursor moves past them, so no event is
//!    lost or delivered twice), and a same-runner Codex model change keeps
//!    its native thread.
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
//! A Codex model change on Codex keeps the native thread: the relaunched
//! bridge starts `codex app-server` with the new `-c model=` override and
//! resumes the same thread on it, so the conversation carries over and the
//! new model answers from the next turn.

use std::time::{Duration, Instant};

use crate::session_backend::SessionBackend;

use shelbi_core::RunnerKind;
use shelbi_proto::control::SwitchPhase;
use shelbi_state::orchestrator_setup::{self, ChoiceSnapshot, RunnerSetupError};

use crate::handoff::HandoffOutcome;
use crate::{Error, Result};

/// How long the replacement session must stay alive to count as started.
pub const SETTLE: Duration = Duration::from_secs(5);
const SETTLE_POLL: Duration = Duration::from_millis(100);

/// The orchestrator's runner kind and model (`None`: the runner's default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestratorChoice {
    pub runner: RunnerKind,
    pub model: Option<String>,
}

impl OrchestratorChoice {
    /// "Codex", "Claude Code on opus": how an error names it.
    pub fn describe(&self) -> String {
        match &self.model {
            Some(model) => format!("{} on {model}", runner_name(self.runner)),
            None => runner_name(self.runner).to_string(),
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
/// `orchestrator.runner` names and [`shelbi_core::orchestrator_model`].
pub fn current_choice(project: &str) -> Result<OrchestratorChoice> {
    let loaded = shelbi_state::load_project(project)?;
    let manifest = shelbi_state::load_agent_manifest(project, shelbi_state::ORCHESTRATOR_AGENT)
        .ok()
        .flatten();
    Ok(OrchestratorChoice {
        runner: orchestrator_setup::orchestrator_runner_kind(&loaded),
        model: shelbi_core::orchestrator_model(&loaded, manifest.as_ref()),
    })
}

/// A switch that landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchOutcome {
    pub from: OrchestratorChoice,
    pub to: OrchestratorChoice,
    pub handoff: HandoffOutcome,
}

/// Switch `project`'s orchestrator to `runner` on `model` and restart it
/// there (see the module docs), reporting each phase to `progress`. `Err`
/// is the message the Orchestrator view shows: what failed, and which
/// runner the orchestrator is on now. Blocking: the handoff waits up to its
/// timeout and the start up to [`SETTLE`].
pub fn switch_orchestrator(
    project: &str,
    runner: RunnerKind,
    model: Option<&str>,
    progress: &mut dyn FnMut(SwitchPhase),
) -> std::result::Result<SwitchOutcome, String> {
    switch_with(&LiveOps, project, runner, model, progress)
}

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
        let backend = crate::backend();
        let deadline = Instant::now() + SETTLE;
        loop {
            if !backend.probe(&crate::Host::Local, &target, None).is_alive() {
                return false;
            }
            if Instant::now() >= deadline {
                return true;
            }
            std::thread::sleep(SETTLE_POLL);
        }
    }
}

pub(crate) fn switch_with(
    ops: &dyn SwitchOps,
    project: &str,
    runner: RunnerKind,
    model: Option<&str>,
    progress: &mut dyn FnMut(SwitchPhase),
) -> std::result::Result<SwitchOutcome, String> {
    let from = current_choice(project).map_err(|e| format!("Couldn't read the orchestrator's settings: {e}"))?;
    let model = model.map(str::trim).filter(|m| !m.is_empty() && shelbi_core::takes_model(runner));

    progress(SwitchPhase::Saving);
    let snapshot = orchestrator_setup::set_orchestrator_choice(project, runner, model).map_err(|e| {
        let why = match e {
            RunnerSetupError::NotDeclared(_) => e.to_string(),
            RunnerSetupError::File { .. } => format!("Couldn't save the orchestrator's settings: {e}"),
        };
        format!("{why} The orchestrator is still on {}.", from.describe())
    })?;
    let to = current_choice(project).map_err(|e| {
        restore(project, &snapshot);
        format!("Couldn't read the new settings back: {e}. The orchestrator is still on {}.", from.describe())
    })?;
    log(project, &from, &to, "begin", "-");

    progress(SwitchPhase::Handoff);
    let handoff = match ops.handoff(project) {
        Ok(outcome) => outcome,
        Err(e) => {
            // Refused before anything was killed: the old orchestrator runs
            // on, so its settings go back under it.
            restore(project, &snapshot);
            log(project, &from, &to, "handoff-refused", &e.to_string());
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
            log(project, &from, &to, "ok", handoff.event_token());
            let _ = shelbi_state::clear_orchestrator_supervision_status(project);
            Ok(SwitchOutcome { from, to, handoff })
        }
        Err(why) => {
            progress(SwitchPhase::RollingBack);
            log(project, &from, &to, "rolled-back", &why);
            let failed = format!("Couldn't start {}: {why}.", to.describe());
            if let Err(e) = snapshot.restore() {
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

fn restore(project: &str, snapshot: &ChoiceSnapshot) {
    if let Err(error) = snapshot.restore() {
        tracing::warn!(project, %error, "couldn't put the orchestrator's settings back");
    }
}

/// An error's text without the trailing period, to sit inside a sentence.
fn trim(e: &Error) -> String {
    e.to_string().trim().trim_end_matches('.').to_string()
}

/// One `orchestrator-switch` line on `events.log`. Best-effort.
fn log(project: &str, from: &OrchestratorChoice, to: &OrchestratorChoice, result: &str, detail: &str) {
    let token = |c: &OrchestratorChoice| match &c.model {
        Some(model) => format!("{}/{model}", c.runner.as_str()),
        None => c.runner.as_str().to_string(),
    };
    let detail: String = detail.chars().take(200).collect();
    if let Err(error) =
        shelbi_state::append_orchestrator_switch_event(project, result, &token(from), &token(to), &detail)
    {
        tracing::debug!(project, %error, "couldn't log the orchestrator switch");
    }
}

#[cfg(test)]
#[path = "switch_tests.rs"]
mod tests;
