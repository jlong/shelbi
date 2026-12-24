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
//! Before anything changes, the outgoing session's saved conversation is read
//! and put where the next one can read it ([`SwitchPhase::Reading`],
//! [`crate::takeover`]). The next session works out from that and from the real
//! state where things stand, so the outgoing one is asked for nothing and
//! waited for in nothing: it may be mid-turn, out of usage or stuck. The waits
//! and the handoff below are for a conversation that can't be read (a harness
//! Shelbi has no reader for, a missing file, or several that could be it).
//!
//! The orchestrator ([`switch_orchestrator_with`]):
//!
//! 1. **Save** ([`SwitchPhase::Saving`]), keeping a byte snapshot of every
//!    file it touches for step 4.
//! 2. **Handoff** ([`SwitchPhase::Handoff`]): word of the saved conversation is
//!    left for the next orchestrator
//!    ([`crate::handoff::hand_over_conversation`]). Without one, the live
//!    orchestrator is asked for its handoff, exactly as `shelbi reload` asks
//!    ([`crate::handoff::request_orchestrator_handoff`]). Either runs after the
//!    save on purpose: its runner-transition preflight reads the runner the
//!    orchestrator launches on next, so a Codex → Claude switch hands the
//!    Codex event queue over and archives the native thread here, and a
//!    same-runner Codex model change keeps its native thread.
//! 3. **Start** ([`SwitchPhase::Starting`]): the orchestrator's session is
//!    replaced ([`crate::replace_orchestrator_session`]); the new one reads
//!    the saved runner and model and ingests the handoff. Workers, review
//!    slots and the daemon are never touched. The replacement must still be
//!    alive [`SETTLE`] after it came up: a runner whose CLI isn't installed
//!    exits at once, and its session with it.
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
//! 2. **Wait** ([`SwitchPhase::Waiting`]), only for a worker that has to write a
//!    handoff: one mid-turn is waited for
//!    (up to [`TURN_WAIT`]) so its turn isn't cut off. The wait also ends
//!    when its session does. If Shelbi's supervisor has already relaunched
//!    it, on the runner saved in step 1, that session is the switch's.
//! 3. **Handoff**, likewise: the worker is asked to write it in its worktree
//!    (on whichever machine that is); the hub keeps it for the relaunch
//!    ([`shelbi_state::session_runner::write_workspace_handoff`]).
//! 4. **Start**: the worker is relaunched on the same issue: a dev slot
//!    through the stranded-slot resume ([`crate::workspace::resume_workspace_on_task`]:
//!    the same branch and worktree, the issue left in its status, the
//!    handoff in its prompt), a review slot by reloading its review. A
//!    conversation is resumed only when the runner kind stays the same.
//! 5. **Roll back** when it won't start: settings back, relaunched on the
//!    previous runner, the handoff kept for it.
//!
//! **With neither** ([`SkipReason`]): a session that is out of usage
//! ([`crate::session_limit`]) can't finish its turn or write anything, so
//! neither is waited for, and the user can end either wait at any time
//! ([`skip_handoff`]). The next session is told there is no handoff. The live
//! session is checked as the switch starts and throughout both waits, whatever
//! its saved status says.
//!
//! Every step logs on `events.log` with the project and the session
//! (`orchestrator-switch` / `workspace=<ws> agent-switch`).

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::offline::StartedBy;
use crate::session_backend::{Liveness, SessionBackend, SlotSession};
use crate::session_limit::SessionLimit;

use shelbi_app::orchestrator_switch::{LimitFound, SessionCheck, SwitchReply, SwitchRequest};
use shelbi_core::{IssueLaunchConfig, Project, RunnerKind, WorkspaceSpec};
use shelbi_proto::control::{SwitchPhase, SwitchScope, SwitchSession};
use shelbi_state::orchestrator_setup::{self, ChoiceSnapshot, RunnerSetupError};
use shelbi_state::session_runner::{self as sr, FileSnapshot, RunnerChoice, WorkspaceHandoff, WorkspaceSessionRunner};

use crate::handoff::{HandoffOutcome, SkipReason};
use crate::takeover::{self, Takeover};
use crate::{Error, Result};

/// How long the replacement session has to come up after its launch.
const COME_UP: Duration = Duration::from_secs(10);
/// How long the replacement session must then stay alive to count as started.
pub const SETTLE: Duration = Duration::from_secs(5);
const SETTLE_POLL: Duration = Duration::from_millis(100);

/// How long a worker switch waits for a worker mid-turn to finish before it
/// gives up (and changes nothing).
pub const TURN_WAIT: Duration = Duration::from_secs(10 * 60);
const TURN_POLL: Duration = Duration::from_secs(2);

/// How long a worker has to write its handoff once asked.
const WORKER_HANDOFF_TIMEOUT: Duration = Duration::from_secs(90);
const WORKER_HANDOFF_POLL: Duration = Duration::from_millis(500);

/// How often a handoff wait looks again at whether the session is out of usage.
const LIMIT_POLL: Duration = Duration::from_secs(2);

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

/// What a switch changes a session to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchTo<'a> {
    pub runner: RunnerKind,
    /// `None`: the runner's default.
    pub model: Option<&'a str>,
    pub scope: SwitchScope,
    /// The user confirmed Switch without handoff: wait for neither the turn
    /// nor a handoff. A conversation that can be read is still handed over.
    pub without_handoff: bool,
}

/// Switch one of `project`'s running sessions as `to` says and restart it
/// there (see the module docs), reporting each phase to `progress`. `Err` is
/// the message the session's view shows: what failed, and which runner the
/// session is on now. Blocking.
pub fn switch_session(
    project: &str,
    session: &SwitchSession,
    to: SwitchTo<'_>,
    progress: &mut dyn FnMut(SwitchPhase),
) -> std::result::Result<SwitchOutcome, String> {
    match session {
        SwitchSession::Orchestrator => switch_orchestrator_with(&LiveOps, project, to, progress),
        SwitchSession::Workspace { workspace } => switch_worker_with(&LiveWorkerOps, project, workspace, to, progress),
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
    let to = SwitchTo { runner, model, scope: SwitchScope::AgentDefault, without_handoff: false };
    switch_orchestrator_with(&LiveOps, project, to, progress)
}

// ===========================================================================
// Going on without the handoff

/// A running switch, as [`skip_handoff`] reaches it from another request's
/// thread.
#[derive(Default)]
pub(crate) struct Control {
    skip: Mutex<bool>,
    changed: Condvar,
}

impl Control {
    fn skip(&self) {
        *lock(&self.skip) = true;
        self.changed.notify_all();
    }

    fn skipped(&self) -> bool {
        *lock(&self.skip)
    }

    /// Wait `limit`, or until the user stops the wait.
    fn wait(&self, limit: Duration) {
        let guard = lock(&self.skip);
        let _ = self.changed.wait_timeout_while(guard, limit, |skip| !*skip);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The switches this process runs, by project and workspace (`None`: the
/// orchestrator). The daemon runs every switch, and answers every
/// [`skip_handoff`], so one process sees both.
type SessionKey = (String, Option<String>);
static RUNNING: LazyLock<Mutex<HashMap<SessionKey, Arc<Control>>>> = LazyLock::new(Mutex::default);

/// A session's entry in [`RUNNING`], removed when its switch ends.
struct Running {
    key: SessionKey,
    control: Arc<Control>,
}

impl Running {
    /// Start a switch of the session. Refused while another one runs: the
    /// two would restart the session under each other.
    fn begin(project: &str, workspace: Option<&str>) -> std::result::Result<Running, String> {
        let key = (project.to_string(), workspace.map(str::to_string));
        let mut running = lock(&RUNNING);
        if running.contains_key(&key) {
            return Err(format!("{} is already being switched.", workspace.unwrap_or("The orchestrator")));
        }
        let control = Arc::new(Control::default());
        running.insert(key.clone(), control.clone());
        Ok(Running { key, control })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        lock(&RUNNING).remove(&self.key);
    }
}

/// Switch without handoff, chosen while `session`'s switch waits for a turn or
/// a handoff: stop waiting and go on. `false` when no switch of it is running.
pub fn skip_handoff(project: &str, session: &SwitchSession) -> bool {
    let workspace = match session {
        SwitchSession::Orchestrator => None,
        SwitchSession::Workspace { workspace } => Some(workspace.clone()),
    };
    let control = lock(&RUNNING).get(&(project.to_string(), workspace)).cloned();
    control.inspect(|control| control.skip()).is_some()
}

/// How many times each workspace's session was replaced by a switch, by project
/// and workspace.
static REPLACED: LazyLock<Mutex<HashMap<(String, String), u64>>> = LazyLock::new(Mutex::default);

fn replaced(project: &str, workspace: &str) {
    *lock(&REPLACED).entry((project.to_string(), workspace.to_string())).or_default() += 1;
}

/// A number that changes when a switch replaces `workspace`'s session. What the
/// poller learned from the old session's screen (a limit it's paused at, and
/// the resume scheduled for its reset) isn't true of the new one.
pub(crate) fn session_generation(project: &str, workspace: &str) -> u64 {
    lock(&REPLACED).get(&(project.to_string(), workspace.to_string())).copied().unwrap_or_default()
}

/// Whether a switch of `workspace`'s session is running, so nothing else should
/// type into it.
pub(crate) fn is_switching(project: &str, workspace: &str) -> bool {
    lock(&RUNNING).contains_key(&(project.to_string(), Some(workspace.to_string())))
}

/// Why a switch should go on without the handoff now, if it should.
struct Skip<'a> {
    control: &'a Control,
    /// The session is out of usage.
    out_of_usage: &'a dyn Fn() -> bool,
    /// Confirmed as the switch started ([`SwitchTo::without_handoff`]).
    confirmed: bool,
    looked: Cell<Option<Instant>>,
}

impl<'a> Skip<'a> {
    fn new(control: &'a Control, confirmed: bool, out_of_usage: &'a dyn Fn() -> bool) -> Skip<'a> {
        Skip { control, out_of_usage, confirmed, looked: Cell::new(None) }
    }

    /// Ask now, looking at the live session.
    fn now(&self) -> Option<SkipReason> {
        self.looked.set(Some(Instant::now()));
        if (self.out_of_usage)() {
            return Some(SkipReason::UsageLimit);
        }
        (self.confirmed || self.control.skipped()).then_some(SkipReason::ByUser)
    }

    /// [`now`](Self::now) for a wait that polls fast: the live session is
    /// looked at every [`LIMIT_POLL`] only.
    fn while_waiting(&self) -> Option<SkipReason> {
        if self.control.skipped() || self.looked.get().is_none_or(|at| at.elapsed() >= LIMIT_POLL) {
            return self.now();
        }
        None
    }
}

/// Look at `project`'s live `session` ([`SessionCheck`]). Blocking: a worker
/// on another machine is read over its relay.
pub fn check_session(project: &str, session: &SwitchSession) -> std::result::Result<SessionCheck, String> {
    let loaded = shelbi_state::load_project(project).map_err(|e| format!("Couldn't read the project: {e}."))?;
    let no_git = loaded.no_git();
    match session {
        SwitchSession::Orchestrator => {
            let from = current_choice(project).map_err(|e| e.to_string())?;
            // Codex's own thread carries on, and Shelbi reopens the other two.
            let keeps = match from.runner {
                RunnerKind::Codex => crate::wake::has_persisted_codex_thread(project).unwrap_or(false),
                RunnerKind::Claude | RunnerKind::OpenCode => true,
                _ => false,
            };
            Ok(SessionCheck {
                limit: LiveOps.limit(project, from.runner).map(|limit| limit_found(from.runner, limit)),
                keeps_conversation_on: keeps.then(|| from.runner.as_str().to_string()),
                no_git,
                conversation_readable: takeover::orchestrator_is_readable(project),
            })
        }
        SwitchSession::Workspace { workspace } => {
            let w = worker_session(&loaded, workspace)?;
            let from = worker_choice(&loaded, &w).runner;
            Ok(SessionCheck {
                limit: LiveWorkerOps.limit(&loaded, &w, from).map(|limit| limit_found(from, limit)),
                keeps_conversation_on: (!w.review && resumes_conversation(from)).then(|| from.as_str().to_string()),
                no_git,
                conversation_readable: takeover::worker_is_readable(&outgoing(&loaded, &w, from)),
            })
        }
    }
}

fn limit_found(runner: RunnerKind, limit: SessionLimit) -> LimitFound {
    LimitFound { runner: runner.as_str().to_string(), limit: limit.limit, resets: limit.resets }
}

/// Answer a client's switch dialog (`shelbi_app::orchestrator_switch::ask`).
pub(crate) fn answer(project: &str, request: SwitchRequest) -> SwitchReply {
    match request {
        SwitchRequest::Check { session } => match check_session(project, &session) {
            Ok(check) => SwitchReply::Checked(check),
            Err(e) => SwitchReply::Failed(e),
        },
        SwitchRequest::SkipHandoff { session } => SwitchReply::Skipped(skip_handoff(project, &session)),
    }
}

/// A worker relaunched on this runner kind goes on with its conversation
/// (`crate::workspace::resume_workspace_on_task`).
fn resumes_conversation(kind: RunnerKind) -> bool {
    matches!(kind, RunnerKind::Claude | RunnerKind::Codex | RunnerKind::OpenCode | RunnerKind::Grok)
}

/// `w`'s session, on `runner`, as [`crate::takeover`] looks for its conversation.
fn outgoing<'a>(project: &'a Project, w: &'a WorkerSession, runner: RunnerKind) -> takeover::Worker<'a> {
    takeover::Worker { project, workspace: &w.workspace, task: &w.task, runner }
}

/// The takeover, when there is one. Why there is none is only logged: the switch
/// goes on by asking for a handoff.
fn readable(saved: std::result::Result<Takeover, String>, session: &str) -> Option<Takeover> {
    saved
        .inspect_err(|why| tracing::info!(session, %why, "can't read the conversation, so asking for a handoff"))
        .ok()
}

// ===========================================================================
// The orchestrator

/// The steps that reach the live orchestrator, behind a seam so the switch's
/// saves, handover and rollback are tested without spawning a session.
pub(crate) trait SwitchOps {
    /// Save the outgoing orchestrator's conversation for the next one. `Err`
    /// says why it can't be read.
    fn take_over(&self, project: &str) -> std::result::Result<Takeover, String>;
    /// The outgoing orchestrator, on `runner`, is out of usage.
    fn limit(&self, project: &str, runner: RunnerKind) -> Option<SessionLimit>;
    /// Ask the outgoing orchestrator, on `runner`, for its handoff, until
    /// `skip` says to go on without it.
    fn handoff(
        &self,
        project: &str,
        runner: RunnerKind,
        skip: &dyn Fn() -> Option<SkipReason>,
    ) -> Result<HandoffOutcome>;
    /// Replace the orchestrator's session with one on the configured runner.
    fn replace(&self, project: &str) -> Result<()>;
    /// The replacement, launched at `since`, came up and is still running
    /// after [`SETTLE`].
    fn came_up(&self, project: &str, since: chrono::DateTime<chrono::Utc>) -> bool;
}

struct LiveOps;

fn orchestrator_target(project: &str) -> crate::SessionTarget {
    crate::SessionTarget::session(format!("shelbi-{project}"))
}

impl SwitchOps for LiveOps {
    fn take_over(&self, project: &str) -> std::result::Result<Takeover, String> {
        takeover::save_orchestrator(project)
    }

    fn limit(&self, project: &str, runner: RunnerKind) -> Option<SessionLimit> {
        crate::session_limit::on_screen(runner, &crate::Host::Local, &orchestrator_target(project), None)
    }

    fn handoff(
        &self,
        project: &str,
        runner: RunnerKind,
        skip: &dyn Fn() -> Option<SkipReason>,
    ) -> Result<HandoffOutcome> {
        crate::handoff::request_orchestrator_handoff_unless(project, Some(runner), skip)
    }

    fn replace(&self, project: &str) -> Result<()> {
        crate::replace_orchestrator_session(project)
    }

    fn came_up(&self, project: &str, since: chrono::DateTime<chrono::Utc>) -> bool {
        comes_up(&crate::Host::Local, &orchestrator_target(project), since)
    }
}

/// `target`'s session, launched at `since`, comes up and stays up.
fn comes_up(host: &crate::Host, target: &crate::SessionTarget, since: chrono::DateTime<chrono::Utc>) -> bool {
    let backend = crate::backend();
    stays_up(|| backend.probe(host, target, None), || backend.ended_since(host, target, since), COME_UP, SETTLE)
}

/// A just-launched session answers `probe` within `come_up` and keeps
/// answering for `settle`.
///
/// A launch returns once the session's process is started, a few milliseconds
/// before that process has written the record a probe finds it by. So a probe
/// that finds nothing yet is not a session that died: only one that was seen
/// alive and then isn't, or whose exit is on record (`ended`), did. A machine
/// that stops answering says nothing either way.
fn stays_up(
    mut probe: impl FnMut() -> Liveness,
    mut ended: impl FnMut() -> bool,
    come_up: Duration,
    settle: Duration,
) -> bool {
    let started = Instant::now();
    let mut up_since: Option<Instant> = None;
    loop {
        match (probe(), up_since) {
            (Liveness::Alive, None) => up_since = Some(Instant::now()),
            (Liveness::Dead, Some(_)) => return false,
            (_, None) if ended() || started.elapsed() >= come_up => return false,
            _ => {}
        }
        if up_since.is_some_and(|at| at.elapsed() >= settle) {
            return true;
        }
        std::thread::sleep(SETTLE_POLL.min(settle));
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
    wanted: SwitchTo<'_>,
    progress: &mut dyn FnMut(SwitchPhase),
) -> std::result::Result<SwitchOutcome, String> {
    let SwitchTo { runner, model, scope, without_handoff } = wanted;
    let running = Running::begin(project, None)?;
    let from = current_choice(project).map_err(|e| format!("Couldn't read the orchestrator's settings: {e}"))?;
    let model = clean_model(runner, model);
    let log = |from: &SessionChoice, to: &SessionChoice, result: &str, detail: &str| {
        log_orchestrator(project, from, to, result, detail, scope)
    };

    progress(SwitchPhase::Reading);
    let takeover = readable(ops.take_over(project), "orchestrator");

    progress(SwitchPhase::Saving);
    let still = |why: String| format!("{why} The orchestrator is still on {}.", from.describe());
    let undo = save_orchestrator(project, runner, model, scope).map_err(still)?;
    let to = current_choice(project).map_err(|e| {
        undo.restore_quietly(project);
        still(format!("Couldn't read the new settings back: {e}."))
    })?;
    log(&from, &to, "begin", "-");

    let asked = match &takeover {
        Some(takeover) => crate::handoff::hand_over_conversation(project, takeover),
        None => {
            progress(SwitchPhase::Handoff);
            let out_of_usage = || ops.limit(project, from.runner).is_some();
            let skip = Skip::new(&running.control, without_handoff, &out_of_usage);
            ops.handoff(project, from.runner, &|| skip.while_waiting())
        }
    };
    let handoff = match asked {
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
    let since = chrono::Utc::now();
    let started = ops.replace(project).map_err(|e| trim(&e)).and_then(|()| {
        if ops.came_up(project, since) {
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
            // A launch that came up and then died has claimed it. One that comes
            // back in the same conversation isn't shown it.
            if let (HandoffOutcome::Conversation { .. }, Some(takeover)) = (&handoff, &takeover) {
                if let Err(error) = takeover::leave_for_orchestrator(project, takeover) {
                    tracing::warn!(project, %error, "couldn't tell the previous orchestrator about its conversation");
                }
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
    // Another runner's launch replaces the recorded conversation. Going back to
    // this one goes back to it.
    let conversation = shelbi_state::orchestrator_session_path(project).map_err(|e| e.to_string())?;
    let override_snapshot = FileSnapshot::take([override_path, conversation]).map_err(|e| e.to_string())?;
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
    /// Save the worker's conversation, on `runner`, for the next session. `Err`
    /// says why it can't be read.
    fn take_over(
        &self,
        project: &Project,
        w: &WorkerSession,
        runner: RunnerKind,
    ) -> std::result::Result<Takeover, String>;
    /// The worker's saved status says it's mid-turn.
    fn mid_turn(&self, project: &str, w: &WorkerSession) -> bool;
    /// The session its slot runs now.
    fn session(&self, project: &Project, w: &WorkerSession) -> SlotSession;
    /// The worker, on `runner`, is out of usage.
    fn limit(&self, project: &Project, w: &WorkerSession, runner: RunnerKind) -> Option<SessionLimit>;
    /// Wait between two looks at a worker mid-turn, or until `control` says
    /// the user is done waiting.
    fn pause(&self, wait: Duration, control: &Control);
    /// Ask the worker, on `runner`, for its handoff until `skip` says to go on
    /// without it: the outcome, and its text when it wrote one.
    fn handoff(
        &self,
        project: &Project,
        w: &WorkerSession,
        runner: RunnerKind,
        skip: &dyn Fn() -> Option<SkipReason>,
    ) -> (HandoffOutcome, Option<String>);
    /// Relaunch the worker on its issue with what the settings name now.
    fn relaunch(&self, project: &str, w: &WorkerSession, continue_conversation: bool) -> Result<()>;
    /// The session relaunched at `since` came up and is still running after
    /// [`SETTLE`].
    fn came_up(&self, project: &Project, w: &WorkerSession, since: chrono::DateTime<chrono::Utc>) -> bool;
}

struct LiveWorkerOps;

impl WorkerOps for LiveWorkerOps {
    fn take_over(
        &self,
        project: &Project,
        w: &WorkerSession,
        runner: RunnerKind,
    ) -> std::result::Result<Takeover, String> {
        takeover::save_worker(&outgoing(project, w, runner))
    }

    fn mid_turn(&self, project: &str, w: &WorkerSession) -> bool {
        shelbi_state::load_workspace_status(project, &w.workspace.name)
            .ok()
            .flatten()
            .is_some_and(|s| s.state == shelbi_state::WorkspaceState::Working)
    }

    fn session(&self, project: &Project, w: &WorkerSession) -> SlotSession {
        match worker_address(project, w) {
            Some((host, target)) => crate::backend().slot_session(&host, &target),
            None => SlotSession::Unknown,
        }
    }

    fn limit(&self, project: &Project, w: &WorkerSession, runner: RunnerKind) -> Option<SessionLimit> {
        let workspace = &w.workspace.name;
        if runner == RunnerKind::OpenCode {
            let report = shelbi_state::read_runner_state(&project.name, workspace)?;
            return crate::session_limit::in_report(&report, &w.task);
        }
        let (host, target) = worker_address(project, w)?;
        let status = shelbi_state::load_workspace_status(&project.name, workspace).ok().flatten();
        crate::session_limit::on_screen(runner, &host, &target, status.map(|s| s.last_transition))
    }

    fn pause(&self, wait: Duration, control: &Control) {
        control.wait(wait);
    }

    fn handoff(
        &self,
        project: &Project,
        w: &WorkerSession,
        runner: RunnerKind,
        skip: &dyn Fn() -> Option<SkipReason>,
    ) -> (HandoffOutcome, Option<String>) {
        request_worker_handoff(project, w, runner, skip)
    }

    fn relaunch(&self, project: &str, w: &WorkerSession, continue_conversation: bool) -> Result<()> {
        relaunch_worker(project, w, continue_conversation)
    }

    fn came_up(&self, project: &Project, w: &WorkerSession, since: chrono::DateTime<chrono::Utc>) -> bool {
        worker_address(project, w).is_some_and(|(host, target)| comes_up(&host, &target, since))
    }
}

/// The machine `w` runs on, and its session there.
fn worker_address(project: &Project, w: &WorkerSession) -> Option<(crate::Host, crate::SessionTarget)> {
    let machine = project.machine(&w.workspace.machine)?;
    let target = crate::workspace::workspace_target(project, &w.workspace).ok()?;
    Some((machine.host(), target))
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

/// Deliver the handoff request into `w`'s session, on `runner`, and wait for
/// the file until `skip` says to go on without it, through the
/// verified-submit path the orchestrator's handoff uses.
fn request_worker_handoff(
    project: &Project,
    w: &WorkerSession,
    runner: RunnerKind,
    skip: &dyn Fn() -> Option<SkipReason>,
) -> (HandoffOutcome, Option<String>) {
    let (Some((host, target)), Some(path)) = (worker_address(project, w), worker_handoff_path(project, &w.workspace))
    else {
        return (HandoffOutcome::PaneNotAlive, None);
    };
    if !crate::backend().probe(&host, &target, None).is_alive() {
        return (HandoffOutcome::PaneNotAlive, None);
    }
    let path_text = path.to_string_lossy().into_owned();
    let _ = shelbi_ssh::run(&host, ["rm", "-f", path_text.as_str()]);
    let profile = crate::submit::SubmitProfile::for_kind(runner);
    let baseline = crate::submit::PaneBaseline::capture(&host, &target, profile);
    let request = worker_handoff_request(&path, &w.task);
    if let Some(outcome) = crate::handoff::send_handoff_request(&host, &target, &request, &baseline, skip) {
        return (outcome, None);
    }
    let deadline = Instant::now() + WORKER_HANDOFF_TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(out) = shelbi_ssh::run(&host, ["cat", path_text.as_str()]) {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if out.status.success() && !text.is_empty() {
                let _ = shelbi_ssh::run(&host, ["rm", "-f", path_text.as_str()]);
                return (HandoffOutcome::Written { path }, Some(text));
            }
        }
        if let Some(reason) = skip() {
            return (HandoffOutcome::Skipped(reason), None);
        }
        std::thread::sleep(WORKER_HANDOFF_POLL);
    }
    (HandoffOutcome::Timeout, None)
}

/// Relaunch `w` on its issue: a dev slot resumes in place (same branch and
/// worktree, the issue left where it is); a review slot reloads its review.
fn relaunch_worker(project_name: &str, w: &WorkerSession, continue_conversation: bool) -> Result<()> {
    if w.review {
        return crate::load::relaunch_review_task(project_name, &w.task, &w.workspace.name).map(|_| ());
    }
    let project = shelbi_state::load_project(project_name)?;
    let store = shelbi_state::issue_store_for_project(&project)?;
    let tf = store
        .get(&w.task)?
        .ok_or_else(|| Error::Other(format!("issue `{}` isn't on the board any more", w.task)))?;
    let workflow = shelbi_state::load_task_workflow(&project.name, &project, &tf.task)?;
    let checkout = crate::branch::checkout_for_task(&project, &workflow, &tf.task)?;
    let spec = crate::workspace::StartSpec {
        project: &project,
        workspace: &w.workspace,
        task_id: &w.task,
        checkout: &checkout,
        task_body: &tf.body,
        agent: Some(&w.agent),
        launch_override: tf.task.launch.as_ref(),
        // The switched session itself, now on its new runner.
        fresh_dispatch: false,
        started_by: StartedBy::User,
    };
    if continue_conversation {
        crate::workspace::resume_workspace_on_task(spec, shelbi_state::ResumeReason::Switch)
    } else {
        // Another runner can't resume the old one's conversation. It gets a copy
        // to read, or the handoff.
        crate::workspace::relaunch_workspace_fresh(spec, "runner-switched")
    }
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
    wanted: SwitchTo<'_>,
    progress: &mut dyn FnMut(SwitchPhase),
) -> std::result::Result<SwitchOutcome, String> {
    let SwitchTo { runner, model, scope, without_handoff } = wanted;
    let running = Running::begin(project_name, Some(workspace))?;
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
    progress(SwitchPhase::Reading);
    let takeover = readable(ops.take_over(&project, &w, from.runner), workspace);

    progress(SwitchPhase::Saving);
    let undo = save_worker(&project, &w, runner, model, scope).map_err(still)?;
    // Read what the session launches on now, from the saved files.
    let reloaded = shelbi_state::load_project(project_name).map_err(|e| {
        undo.restore_quietly(project_name);
        still(format!("Couldn't read the new settings back: {e}."))
    })?;
    let to = worker_choice(&reloaded, &w);
    log(&from, &to, "begin", "-");

    // Nothing to wait for when its conversation is already saved: what it was
    // doing is there, and its files are kept.
    let (handoff, left) = if let Some(takeover) = &takeover {
        (HandoffOutcome::Conversation { path: takeover.path.clone() }, WorkspaceHandoff::Conversation(takeover.file()))
    } else {
        // Don't cut a turn off: wait for it to end, unless there's no point.
        let session = ops.session(&project, &w);
        let out_of_usage = || ops.limit(&project, &w, from.runner).is_some();
        let skip = Skip::new(&running.control, without_handoff, &out_of_usage);
        let mut skipped = skip.now();
        let another = |now: &SlotSession| {
            matches!((&session, now), (SlotSession::Live(before), SlotSession::Live(now)) if before != now)
        };
        let mut waited = Duration::ZERO;
        while skipped.is_none() && ops.mid_turn(project_name, &w) {
            if waited.is_zero() {
                progress(SwitchPhase::Waiting);
                log(&from, &to, "waiting", "mid-turn");
            }
            // The status outlives the session it was read from.
            let now = ops.session(&project, &w);
            if now == SlotSession::Gone || another(&now) {
                break;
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
            ops.pause(TURN_POLL, &running.control);
            waited += TURN_POLL;
            skipped = skip.now();
        }
        let now = ops.session(&project, &w);
        let relaunched = another(&now);
        if relaunched || (now == SlotSession::Gone && session != SlotSession::Gone) {
            log(&from, &to, "waited", if relaunched { "session-relaunched" } else { "session-exited" });
        }
        if !waited.is_zero() || relaunched {
            // The turn that ended may have been its last on this issue.
            let working = worker_session(&reloaded, workspace).is_ok_and(|now| now.task == w.task && now.agent == w.agent);
            if !working {
                undo.restore_quietly(project_name);
                log(&from, &to, "session-over", "-");
                return Err(format!(
                    "{workspace} finished its work on `{}` while the switch waited, so there was nothing left to switch.",
                    w.task
                ));
            }
        }

        if relaunched && worker_choice(&reloaded, &w) == to {
            // It was relaunched after the save, so on the new runner already, and
            // the session that could have written a handoff is gone.
            progress(SwitchPhase::Starting);
            if ops.came_up(&reloaded, &w, chrono::Utc::now()) {
                let handoff = HandoffOutcome::PaneNotAlive;
                log(&from, &to, "ok", handoff.event_token());
                return Ok(SwitchOutcome { from, to, handoff });
            }
        }

        let (handoff, text) = match skipped {
            Some(reason) => (HandoffOutcome::Skipped(reason), None),
            // The session there now has done nothing to hand off.
            None if relaunched => (HandoffOutcome::PaneNotAlive, None),
            None => {
                progress(SwitchPhase::Handoff);
                ops.handoff(&reloaded, &w, from.runner, &|| skip.while_waiting())
            }
        };
        (handoff, text.map_or(WorkspaceHandoff::Missing, WorkspaceHandoff::Written))
    };
    // Kept for the relaunch even when there is none, so it says so, and an
    // older one is never taken for this switch's.
    let keep_handoff = || {
        if let Err(e) = sr::write_workspace_handoff(project_name, workspace, &w.task, &left) {
            tracing::warn!(project = project_name, workspace, error = %e, "couldn't keep the worker's handoff");
        }
    };
    keep_handoff();

    progress(SwitchPhase::Starting);
    let continue_conversation = from.runner == to.runner;
    let since = chrono::Utc::now();
    let relaunch = |continue_conversation: bool| {
        let result = ops.relaunch(project_name, &w, continue_conversation);
        replaced(project_name, workspace);
        if result.is_ok() {
            crate::poller::clear_pause(&reloaded, &w.workspace, &w.task);
        }
        result
    };
    let started = relaunch(continue_conversation).map_err(|e| trim(&e)).and_then(|()| {
        if ops.came_up(&reloaded, &w, since) {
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
            keep_handoff();
            match relaunch(true) {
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
