//! Each agent session's own id, whichever harness runs it.
//!
//! A harness names the conversation it runs: Claude and Grok a session id,
//! Codex a thread id, OpenCode a session id Shelbi derives. This ledger keeps
//! that id on the hub, so a relaunch can ask for the same conversation by
//! name. It lives at
//! `~/.shelbi/projects/<project>/workspaces/<ws>/agent-sessions.yaml`,
//! beside `status.yaml` but not in it, because `status.yaml` is deleted when
//! a slot is reaped and an OpenCode generation that went back to 0 would
//! reopen an old conversation.
//!
//! - Every worker launch is recorded ([`begin_agent_session`]), keyed by
//!   task, with the runner, machine and folder it ran on.
//! - A resume (a supervised restart included) keeps the entry's *generation* and
//!   id, so the pane reopens the same conversation. Any other launch (a fresh
//!   `issue start`, `issue resume --fresh`) bumps the generation and gets a new
//!   id.
//! - Claude's id is a UUID Shelbi makes up and passes to `--session-id`
//!   ([`IdSource::Minted`]). It is written before the launch, and
//!   `confirmed_at` is set once the pane came up ([`confirm_agent_session`]).
//!   A `/clear` moves the pane to an id of Claude's own, which the next launch
//!   on the slot reads back ([`adopt_agent_session`]).
//! - OpenCode's id is derived from the project, workspace, task and generation
//!   ([`shelbi_core::opencode_session_id`]).
//! - Codex makes its own id up. A launch is recorded with none
//!   ([`IdSource::None`]), and once Codex has saved the conversation Shelbi
//!   reads the id from there ([`capture_agent_session`]).
//! - Launches on the other runners are recorded with no id.
//! - The slot's current id is mirrored into `status.yaml`
//!   ([`crate::WorkspaceStatus::agent_session`]) on every save, and the
//!   poller archives a task's OpenCode sessions once the task is done
//!   (`archived` keeps it from doing that twice).
//!
//! The ledger replaces `opencode-sessions.yaml`, which held the same for
//! OpenCode alone. A workspace that only has the old file is read from it,
//! and the first change writes the new one; the old file is left in place.
//!
//! The orchestrator has one session per project, so its id is a single record
//! at `~/.shelbi/projects/<project>/orchestrator-session.json`
//! ([`OrchestratorSession`]): written by [`begin_orchestrator_session`] and
//! [`resume_orchestrator_session`] as it is launched, kept up to date by the
//! orchestrator's SessionStart hook ([`report_orchestrator_session`]), and
//! cleared of its id when the next launch must start over
//! ([`end_orchestrator_session`]).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use shelbi_core::{Result, RunnerKind};

use crate::{acquire_file_lock, atomic_write, project_dir, workspaces_dir};

/// A workspace's ledger, beside its `status.yaml`.
pub const AGENT_SESSIONS_FILE: &str = "agent-sessions.yaml";
/// The OpenCode-only ledger earlier releases kept there.
const LEGACY_OPENCODE_SESSIONS_FILE: &str = "opencode-sessions.yaml";
/// The orchestrator's record, under the project's state dir.
pub const ORCHESTRATOR_SESSION_FILE: &str = "orchestrator-session.json";

/// How many tasks' sessions a ledger keeps, newest first. Every status save
/// reads the ledger, so it can't grow with every task a slot ever ran.
/// OpenCode sessions don't count and are never dropped: a forgotten
/// generation would reopen an old conversation.
const MAX_TASKS: usize = 100;

/// How Shelbi knows a session's id.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IdSource {
    /// Shelbi made the id up and passed it to the harness (Claude, Grok).
    Minted,
    /// The harness made it up and Shelbi read it back (Codex, or Claude after a
    /// `/clear`).
    Captured,
    /// Shelbi computed it from the project, workspace, task and generation
    /// (OpenCode).
    Derived,
    /// There is no id.
    #[default]
    None,
}

/// One workspace's agent sessions, keyed by task id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessions {
    /// The task the slot's pane was last launched on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// The newest session of each task.
    #[serde(default)]
    pub tasks: BTreeMap<String, AgentSession>,
    /// The sessions a task left behind when it moved to another runner: the
    /// newest one per runner. A task that comes back to OpenCode goes on from
    /// its old generation, and the archive pass still finds its sessions.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub earlier: BTreeMap<String, Vec<AgentSession>>,
}

/// The newest session Shelbi launched for one task on one runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSession {
    pub runner: RunnerKind,
    /// The harness's own session or thread id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub id_source: IdSource,
    /// Bumped on every launch that isn't a resume.
    #[serde(default)]
    pub generation: u32,
    /// The machine it ran on, which is where its transcript is. `None` for a
    /// session recorded before Shelbi kept this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// The folder it ran in, on that machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The runner command the pane ran, which the archive pass runs too.
    #[serde(default)]
    pub command: String,
    /// When the pane was last launched on it, resumes included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launched_at: Option<DateTime<Utc>>,
    /// When the id was first known to name a real session: the pane came up
    /// on it, or it was read back from the harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_at: Option<DateTime<Utc>>,
    /// Shelbi archived this task's OpenCode sessions after the task reached
    /// done.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// Archive attempts that failed (the host was unreachable, OpenCode
    /// wasn't found). The pass gives up after a few.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub archive_attempts: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl AgentSession {
    /// Every OpenCode session id Shelbi has launched for this task here,
    /// oldest first: one per generation. Meaningful for an OpenCode session.
    pub fn opencode_ids(&self, project: &str, workspace: &str, task: &str) -> Vec<String> {
        (0..=self.generation)
            .map(|g| shelbi_core::opencode_session_id(project, workspace, task, g))
            .collect()
    }
}

impl AgentSessions {
    /// The session the slot's pane was last launched on.
    pub fn current_session(&self) -> Option<&AgentSession> {
        self.tasks.get(self.current.as_deref()?)
    }

    /// Every session in the ledger with its task, including those of tasks that
    /// have since moved to another runner.
    pub fn sessions(&self) -> impl Iterator<Item = (&str, &AgentSession)> {
        let earlier = self.earlier.iter().flat_map(|(task, s)| s.iter().map(move |s| (task, s)));
        self.tasks.iter().chain(earlier).map(|(task, s)| (task.as_str(), s))
    }

    /// The OpenCode ones among [`Self::sessions`].
    pub fn opencode_sessions(&self) -> impl Iterator<Item = (&str, &AgentSession)> {
        self.sessions().filter(|(_, s)| s.runner == RunnerKind::OpenCode)
    }

    /// `task`'s newest session on `runner`, whether or not the task has since
    /// moved to another runner.
    pub fn session_mut(&mut self, task: &str, runner: RunnerKind) -> Option<&mut AgentSession> {
        let newest = self.tasks.get_mut(task).filter(|s| s.runner == runner);
        newest.or_else(|| self.earlier.get_mut(task)?.iter_mut().find(|s| s.runner == runner))
    }

    /// Put `session` down as `task`'s newest, moving another runner's session
    /// to `earlier`.
    fn record(&mut self, task: &str, session: AgentSession) {
        if let Some(earlier) = self.earlier.get_mut(task) {
            earlier.retain(|s| s.runner != session.runner);
        }
        let runner = session.runner;
        if let Some(prior) = self.tasks.insert(task.to_string(), session).filter(|s| s.runner != runner) {
            self.earlier.entry(task.to_string()).or_default().push(prior);
        }
        self.earlier.retain(|_, s| !s.is_empty());
        self.current = Some(task.to_string());
        self.prune();
    }

    /// Drop the oldest tasks past [`MAX_TASKS`]. A task with an OpenCode
    /// session stays, and so does the current one.
    fn prune(&mut self) {
        let keeps = |task: &str| {
            self.current.as_deref() == Some(task) || self.opencode_sessions().any(|(t, _)| t == task)
        };
        let mut droppable: Vec<_> = self
            .tasks
            .iter()
            .filter(|(task, _)| !keeps(task))
            .map(|(task, s)| (s.launched_at, task.clone()))
            .collect();
        let excess = droppable.len().saturating_sub(MAX_TASKS - 1);
        droppable.sort();
        for (_, task) in droppable.into_iter().take(excess) {
            self.tasks.remove(&task);
            self.earlier.remove(&task);
        }
    }
}

/// One launch of an agent on a workspace, for [`begin_agent_session`].
#[derive(Debug, Clone, Copy)]
pub struct SessionLaunch<'a> {
    pub runner: RunnerKind,
    /// The runner command.
    pub command: &'a str,
    /// The workspace's machine.
    pub machine: &'a str,
    /// The folder the agent runs in, on that machine.
    pub cwd: &'a Path,
    /// The task's session coming back, and why, rather than a new one.
    pub resume: Option<ResumeReason>,
    /// The runner takes an id Shelbi makes up, so a new session gets one.
    pub mint: bool,
}

/// Why a session is coming back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeReason {
    /// `shelbi issue resume`.
    Manual,
    /// It died with no one asking it to.
    Crash,
    /// The project was quit and opened again.
    Quit,
    /// Its machine was restarted.
    Reboot,
    /// It ended some other way (a user's `/exit`, a bounce) and the slot came
    /// back up.
    Reopen,
    /// The user switched its model.
    Switch,
}

impl ResumeReason {
    /// The `reason=` token on `events.log`.
    pub fn as_str(self) -> &'static str {
        match self {
            ResumeReason::Manual => "manual",
            ResumeReason::Crash => "crash",
            ResumeReason::Quit => "quit",
            ResumeReason::Reboot => "reboot",
            ResumeReason::Reopen => "reopen",
            ResumeReason::Switch => "switch",
        }
    }
}

/// Which conversation a launch runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionPlan {
    /// A new one. `id` is set when Shelbi names it.
    Fresh { id: Option<String> },
    /// The one this id names, coming back.
    Resume { id: String, note: ResumeReason },
    /// A resume with no id on record: whatever the runner does without one
    /// (`--continue`, or the "Resumed" banner on a new conversation).
    Legacy,
}

impl SessionPlan {
    /// The id to launch on, when there is one.
    pub fn id(&self) -> Option<&str> {
        match self {
            SessionPlan::Fresh { id } => id.as_deref(),
            SessionPlan::Resume { id, .. } => Some(id),
            SessionPlan::Legacy => None,
        }
    }

    /// The pane comes back to a conversation it had, or tries to.
    pub fn resumes(&self) -> bool {
        !matches!(self, SessionPlan::Fresh { .. })
    }
}

/// `~/.shelbi/projects/<project>/workspaces/<ws>/agent-sessions.yaml`.
pub fn agent_sessions_path(project: &str, workspace: &str) -> Result<PathBuf> {
    crate::ensure_flat_path_component("workspace", workspace)?;
    Ok(workspaces_dir(project)?.join(workspace).join(AGENT_SESSIONS_FILE))
}

/// The ledger for `workspace`, read from the OpenCode-only file of an earlier
/// release when there is no newer one; empty when there is neither.
pub fn load_agent_sessions(project: &str, workspace: &str) -> Result<AgentSessions> {
    let path = agent_sessions_path(project, workspace)?;
    if let Some(ledger) = read_yaml(&path)? {
        return Ok(ledger);
    }
    let legacy: Option<LegacyOpenCodeSessions> =
        read_yaml(&path.with_file_name(LEGACY_OPENCODE_SESSIONS_FILE))?;
    Ok(legacy.map(AgentSessions::from).unwrap_or_default())
}

/// Read-modify-write the ledger under its lock, so a dispatch and the
/// poller's archive pass can't drop each other's change. A ledger `f` leaves
/// as it was isn't written (and a missing one isn't created).
pub fn update_agent_sessions<T>(
    project: &str,
    workspace: &str,
    f: impl FnOnce(&mut AgentSessions) -> T,
) -> Result<T> {
    let path = agent_sessions_path(project, workspace)?;
    let _lock = acquire_file_lock(&path.with_extension("lock"))?;
    let mut ledger = load_agent_sessions(project, workspace)?;
    let before = ledger.clone();
    let out = f(&mut ledger);
    if ledger != before {
        atomic_write(&path, yaml_serde::to_string(&ledger)?.as_bytes())?;
    }
    Ok(out)
}

/// Record a launch of `task` on `workspace` and return the conversation it
/// runs. A resume runs the recorded one; anything else starts the next
/// generation (0 for the task's first launch here), with an id of its own when
/// Shelbi names it. The slot's `status.yaml`, when there is one, is rewritten to
/// show the id.
pub fn begin_agent_session(
    project: &str,
    workspace: &str,
    task: &str,
    launch: &SessionLaunch<'_>,
) -> Result<SessionPlan> {
    let minted = if launch.mint && launch.resume.is_none() { Some(new_uuid()?) } else { None };
    let plan = update_agent_sessions(project, workspace, |ledger| {
        let prior = ledger.session_mut(task, launch.runner).cloned();
        let generation = match &prior {
            Some(prior) if launch.resume.is_some() => prior.generation,
            Some(prior) => prior.generation.saturating_add(1),
            None => 0,
        };
        let resumed = prior.filter(|_| launch.resume.is_some());
        let (id, id_source) = match (launch.runner, &resumed) {
            (RunnerKind::OpenCode, _) => (
                Some(shelbi_core::opencode_session_id(project, workspace, task, generation)),
                IdSource::Derived,
            ),
            (_, Some(prior)) => (prior.id.clone(), prior.id_source),
            (_, None) if minted.is_some() => (minted, IdSource::Minted),
            (_, None) => (None, IdSource::None),
        };
        let plan = match (&id, launch.resume) {
            (Some(id), Some(note)) if resumed.is_some() => SessionPlan::Resume { id: id.clone(), note },
            (None, Some(_)) => SessionPlan::Legacy,
            _ => SessionPlan::Fresh { id: id.clone() },
        };
        ledger.record(
            task,
            AgentSession {
                runner: launch.runner,
                id,
                id_source,
                generation,
                machine: Some(launch.machine.to_string()),
                cwd: Some(launch.cwd.to_string_lossy().into_owned()),
                command: launch.command.to_string(),
                launched_at: Some(Utc::now()),
                confirmed_at: resumed.and_then(|prior| prior.confirmed_at),
                archived: false,
                archive_attempts: 0,
            },
        );
        plan
    })?;
    refresh_status_mirror(project, workspace);
    Ok(plan)
}

/// The pane `task` was launched in came up on session `id`.
pub fn confirm_agent_session(project: &str, workspace: &str, task: &str, id: &str) -> Result<()> {
    update_agent_sessions(project, workspace, |ledger| {
        let session = ledger.tasks.get_mut(task).filter(|s| s.id.as_deref() == Some(id));
        if let Some(session) = session {
            session.confirmed_at.get_or_insert_with(Utc::now);
        }
    })
}

/// The pane running `task` on `runner` and `machine` reported that its
/// conversation is `id`: put that down when it isn't the one on record (Claude
/// moved to a new one on `/clear`, or came back through `--continue`). Nothing
/// happens when the ledger has no such session.
pub fn adopt_agent_session(
    project: &str,
    workspace: &str,
    task: &str,
    runner: RunnerKind,
    machine: &str,
    id: &str,
) -> Result<()> {
    let adopted = update_agent_sessions(project, workspace, |ledger| {
        let session = ledger
            .session_mut(task, runner)
            .filter(|s| s.machine.as_deref() == Some(machine) && s.id.as_deref() != Some(id));
        let Some(session) = session else { return false };
        session.id = Some(id.to_string());
        session.id_source = IdSource::Captured;
        session.confirmed_at = Some(Utc::now());
        true
    })?;
    if adopted {
        refresh_status_mirror(project, workspace);
    }
    Ok(())
}

/// The conversation launched as `launch` for `task` turned out to be `id`. Put
/// it down, unless the ledger has something else for the task by now: another
/// launch, or an id that was found first.
pub fn capture_agent_session(
    project: &str,
    workspace: &str,
    task: &str,
    launch: &AgentSession,
    id: &str,
) -> Result<bool> {
    let captured = update_agent_sessions(project, workspace, |ledger| {
        let Some(session) = ledger.session_mut(task, launch.runner).filter(|s| *s == launch) else {
            return false;
        };
        session.id = Some(id.to_string());
        session.id_source = IdSource::Captured;
        session.confirmed_at = Some(Utc::now());
        true
    })?;
    if captured {
        refresh_status_mirror(project, workspace);
    }
    Ok(captured)
}

/// Whether `id` is shaped like a UUID. An id a harness reports goes on a command
/// line and into a glob, so nothing else counts as one.
pub fn is_session_uuid(id: &str) -> bool {
    id.len() == 36 && !id.starts_with('-') && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// A random (version 4) UUID.
fn new_uuid() -> Result<String> {
    let mut b = [0u8; 16];
    shelbi_core::platform::random_bytes(&mut b)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    Ok([&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-"))
}

/// The session id the slot's pane runs for `task`, when its last launch was
/// on that task and the id is known.
pub fn current_agent_session(project: &str, workspace: &str, task: Option<&str>) -> Option<String> {
    let task = task?;
    let ledger = load_agent_sessions(project, workspace).ok()?;
    if ledger.current.as_deref() != Some(task) {
        return None;
    }
    ledger.current_session()?.id.clone()
}

/// Re-save an existing `status.yaml` that shows another id than the ledger's,
/// so it picks up the change now rather than on the next poll. Best-effort:
/// the poll writes it anyway.
fn refresh_status_mirror(project: &str, workspace: &str) {
    if let Ok(Some(status)) = crate::load_workspace_status(project, workspace) {
        if status.agent_session != current_agent_session(project, workspace, status.current_task.as_deref()) {
            let _ = crate::save_workspace_status(project, &status);
        }
    }
}

/// The orchestrator's own session, for the runners Shelbi names one for
/// (Claude and Grok). Codex's thread is in the bridge's `codex-thread.json`,
/// and OpenCode's id is derived from the project
/// ([`shelbi_core::opencode_orchestrator_session_id`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrchestratorSession {
    pub runner: RunnerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub id_source: IdSource,
    /// Bumped on every launch that isn't a resume.
    #[serde(default)]
    pub generation: u32,
    /// Hash of the composed instructions the conversation was started with, so a
    /// resume can tell that they have changed since. A resume leaves it alone:
    /// Claude replays the system prompt it recorded back then on every resume
    /// that doesn't tell it otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launched_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_at: Option<DateTime<Utc>>,
}

/// `~/.shelbi/projects/<project>/orchestrator-session.json`.
pub fn orchestrator_session_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join(ORCHESTRATOR_SESSION_FILE))
}

/// The orchestrator's recorded session, if any.
pub fn load_orchestrator_session(project: &str) -> Result<Option<OrchestratorSession>> {
    match read_text(&orchestrator_session_path(project)?)? {
        Some(text) => Ok(Some(serde_json::from_str(&text).map_err(json_error)?)),
        None => Ok(None),
    }
}

/// Read-modify-write the orchestrator's record under its lock. Leaving it
/// `None` removes the file; leaving it as it was writes nothing.
pub fn update_orchestrator_session<T>(
    project: &str,
    f: impl FnOnce(&mut Option<OrchestratorSession>) -> T,
) -> Result<T> {
    let path = orchestrator_session_path(project)?;
    let _lock = acquire_file_lock(&path.with_extension("lock"))?;
    let mut session = load_orchestrator_session(project)?;
    let before = session.clone();
    let out = f(&mut session);
    if session != before {
        match &session {
            Some(session) => atomic_write(&path, &serde_json::to_vec_pretty(session).map_err(json_error)?)?,
            None => fs::remove_file(&path)?,
        }
    }
    Ok(out)
}

/// Record an orchestrator launch that starts a new conversation on `runner`, and
/// return the id it is launched with.
pub fn begin_orchestrator_session(
    project: &str,
    runner: RunnerKind,
    instructions_hash: Option<String>,
) -> Result<String> {
    let id = new_uuid()?;
    update_orchestrator_session(project, |session| {
        *session = Some(OrchestratorSession {
            runner,
            id: Some(id.clone()),
            id_source: IdSource::Minted,
            generation: session.as_ref().map_or(0, |s| s.generation.saturating_add(1)),
            instructions_hash,
            launched_at: Some(Utc::now()),
            confirmed_at: None,
        });
    })?;
    Ok(id)
}

/// Record an orchestrator launch that brings the recorded conversation back.
pub fn resume_orchestrator_session(project: &str) -> Result<()> {
    update_orchestrator_session(project, |session| {
        if let Some(session) = session {
            session.launched_at = Some(Utc::now());
        }
    })
}

/// The orchestrator's Claude reported, from its SessionStart hook, that it runs
/// conversation `id`, and why (`source`: `startup`, `resume`, `clear`,
/// `compact`). The recorded one is confirmed. Another one is put in its place,
/// since `/clear` and `/resume` move Claude to it, except at `startup`: Shelbi
/// names the conversation it launches, so that is some other Claude.
pub fn report_orchestrator_session(project: &str, id: &str, source: &str) -> Result<()> {
    if !is_session_uuid(id) || load_orchestrator_session(project)?.is_none() {
        return Ok(());
    }
    update_orchestrator_session(project, |session| {
        let Some(session) = session.as_mut().filter(|s| s.runner == RunnerKind::Claude && s.id.is_some()) else {
            return;
        };
        if session.id.as_deref() == Some(id) {
            session.confirmed_at.get_or_insert_with(Utc::now);
        } else if source != "startup" {
            session.id = Some(id.to_string());
            session.id_source = IdSource::Captured;
            session.confirmed_at = Some(Utc::now());
        }
    })
}

/// Have the orchestrator's next launch start a new conversation.
pub fn end_orchestrator_session(project: &str) -> Result<()> {
    if load_orchestrator_session(project)?.is_none() {
        return Ok(());
    }
    update_orchestrator_session(project, |session| {
        if let Some(session) = session {
            session.id = None;
            session.id_source = IdSource::None;
            session.confirmed_at = None;
        }
    })
}

/// Drop the record: the orchestrator is launched on a runner whose orchestrator
/// conversations Shelbi doesn't name, so the recorded one is no longer the one to come back to.
pub fn forget_orchestrator_session(project: &str) -> Result<()> {
    if !orchestrator_session_path(project)?.exists() {
        return Ok(());
    }
    update_orchestrator_session(project, |session| *session = None)
}

fn json_error(e: serde_json::Error) -> shelbi_core::Error {
    shelbi_core::Error::Other(format!("{ORCHESTRATOR_SESSION_FILE}: {e}"))
}

fn read_text(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

fn read_yaml<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    read_text(path)?.map(|text| Ok(yaml_serde::from_str(&text)?)).transpose()
}

/// `opencode-sessions.yaml`, as earlier releases wrote it.
#[derive(Deserialize)]
struct LegacyOpenCodeSessions {
    #[serde(default)]
    current: Option<String>,
    #[serde(default)]
    tasks: BTreeMap<String, LegacyOpenCodeSession>,
}

#[derive(Deserialize)]
struct LegacyOpenCodeSession {
    generation: u32,
    id: String,
    command: String,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    archive_attempts: u32,
}

impl From<LegacyOpenCodeSessions> for AgentSessions {
    fn from(legacy: LegacyOpenCodeSessions) -> Self {
        let session = |s: LegacyOpenCodeSession| AgentSession {
            runner: RunnerKind::OpenCode,
            id: Some(s.id),
            id_source: IdSource::Derived,
            generation: s.generation,
            machine: None,
            cwd: None,
            command: s.command,
            launched_at: None,
            confirmed_at: None,
            archived: s.archived,
            archive_attempts: s.archive_attempts,
        };
        AgentSessions {
            current: legacy.current,
            tasks: legacy.tasks.into_iter().map(|(task, s)| (task, session(s))).collect(),
            earlier: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_lock::LOCK as TEST_LOCK;
    use crate::{load_workspace_status, save_workspace_status, WorkspaceState, WorkspaceStatus};

    /// A `SHELBI_HOME` of the test's own, removed when it ends.
    struct Home {
        dir: PathBuf,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Home {
        fn new() -> Self {
            let lock = TEST_LOCK.lock().unwrap();
            let dir = std::env::temp_dir().join(format!(
                "shelbi-agent-sessions-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            std::env::set_var("SHELBI_HOME", &dir);
            Home { dir, _lock: lock }
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            std::env::remove_var("SHELBI_HOME");
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn launch(runner: RunnerKind, resume: bool) -> SessionLaunch<'static> {
        SessionLaunch {
            runner,
            command: runner.as_str(),
            machine: "hub",
            cwd: Path::new("/wt/bravo"),
            resume: resume.then_some(ResumeReason::Manual),
            mint: false,
        }
    }

    /// Launch OpenCode for `task` on `workspace` and return the session id.
    fn opencode(workspace: &str, task: &str, resume: bool) -> String {
        let plan = begin_agent_session("demo", workspace, task, &launch(RunnerKind::OpenCode, resume)).unwrap();
        plan.id().unwrap().to_string()
    }

    fn opencode_id(workspace: &str, task: &str, generation: u32) -> String {
        shelbi_core::opencode_session_id("demo", workspace, task, generation)
    }

    fn write_legacy(yaml: &str) -> PathBuf {
        let path = agent_sessions_path("demo", "bravo").unwrap().with_file_name(LEGACY_OPENCODE_SESSIONS_FILE);
        atomic_write(&path, yaml.as_bytes()).unwrap();
        path
    }

    fn status(task: &str) -> WorkspaceStatus {
        let now = Utc::now();
        WorkspaceStatus {
            workspace: "bravo".into(),
            current_task: Some(task.into()),
            state: WorkspaceState::Working,
            last_transition: now,
            last_seen: now,
            agent_session: None,
            pause: None,
        }
    }

    fn full_session(id_source: IdSource) -> AgentSession {
        AgentSession {
            runner: RunnerKind::Claude,
            id: Some("7d2c6c1e-0000-4000-8000-000000000000".into()),
            id_source,
            generation: 2,
            machine: Some("devbox".into()),
            cwd: Some("/home/me/src/shelbi/.shelbi/wt/golf".into()),
            command: "claude".into(),
            launched_at: Some("2026-12-18T14:02:11Z".parse().unwrap()),
            confirmed_at: Some("2026-12-18T14:02:40Z".parse().unwrap()),
            archived: true,
            archive_attempts: 1,
        }
    }

    #[test]
    fn a_resume_reopens_the_opencode_session_and_a_fresh_start_gets_a_new_one() {
        let _home = Home::new();
        let first = opencode("bravo", "fix", false);
        assert_eq!(first, opencode_id("bravo", "fix", 0));
        // Resumed (pane killed, `issue resume`): the same conversation.
        assert_eq!(opencode("bravo", "fix", true), first);
        // A fresh start: the next generation, a new session.
        let fresh = opencode("bravo", "fix", false);
        assert_eq!(fresh, opencode_id("bravo", "fix", 1));
        assert_eq!(opencode("bravo", "fix", true), fresh);

        // Another task on the slot, then back: the first task's generation
        // was kept, so its fresh start still doesn't reuse an old session.
        opencode("bravo", "other", false);
        let again = opencode("bravo", "fix", false);
        assert_eq!(again, opencode_id("bravo", "fix", 2));

        // A resume with nothing recorded starts at generation 0.
        assert_eq!(opencode("alpha", "new", true), opencode_id("alpha", "new", 0));

        let ledger = load_agent_sessions("demo", "bravo").unwrap();
        assert_eq!(ledger.current.as_deref(), Some("fix"));
        assert_eq!(ledger.tasks["fix"].opencode_ids("demo", "bravo", "fix"), vec![first, fresh, again]);
    }

    /// A launch on a runner whose id isn't known is recorded all the same,
    /// with nothing where the id would be.
    #[test]
    fn a_launch_without_an_id_is_recorded_with_its_runner_and_place() {
        let _home = Home::new();
        let begin = |resume| begin_agent_session("demo", "bravo", "fix", &launch(RunnerKind::Claude, resume)).unwrap();
        assert_eq!(begin(false), SessionPlan::Fresh { id: None });
        assert_eq!(begin(true), SessionPlan::Legacy);
        assert_eq!(begin(false), SessionPlan::Fresh { id: None });

        let ledger = load_agent_sessions("demo", "bravo").unwrap();
        let session = ledger.current_session().unwrap();
        assert_eq!((session.runner, session.generation), (RunnerKind::Claude, 1));
        assert_eq!((session.id.as_deref(), session.id_source), (None, IdSource::None));
        assert_eq!(session.command, "claude");
        assert_eq!(session.machine.as_deref(), Some("hub"));
        assert_eq!(session.cwd.as_deref(), Some("/wt/bravo"));
        assert!(session.launched_at.is_some());
    }

    /// A resume of a session with a recorded id returns that id, whichever
    /// runner it is, and keeps when it was confirmed.
    #[test]
    fn a_resume_returns_the_recorded_id() {
        let _home = Home::new();
        let recorded = full_session(IdSource::Captured);
        update_agent_sessions("demo", "bravo", |l| l.record("fix", recorded.clone())).unwrap();
        let plan = begin_agent_session("demo", "bravo", "fix", &launch(RunnerKind::Claude, true)).unwrap();
        assert_eq!(plan, SessionPlan::Resume { id: recorded.id.clone().unwrap(), note: ResumeReason::Manual });
        let session = load_agent_sessions("demo", "bravo").unwrap().tasks["fix"].clone();
        assert_eq!((session.id, session.id_source), (recorded.id, IdSource::Captured));
        assert_eq!((session.generation, session.confirmed_at), (2, recorded.confirmed_at));

        // A fresh start doesn't carry the old id over.
        let plan = begin_agent_session("demo", "bravo", "fix", &launch(RunnerKind::Claude, false)).unwrap();
        assert_eq!(plan, SessionPlan::Fresh { id: None });
    }

    /// A new Claude session gets an id of its own, on record before the pane is
    /// up. A resume runs that id, and the next new session another one.
    #[test]
    fn a_minted_id_is_kept_by_a_resume_and_replaced_by_a_fresh_start() {
        let _home = Home::new();
        let begin = |task: &str, resume| {
            let launch = SessionLaunch { mint: true, ..launch(RunnerKind::Claude, resume) };
            begin_agent_session("demo", "bravo", task, &launch).unwrap()
        };
        let entry = || load_agent_sessions("demo", "bravo").unwrap().tasks["fix"].clone();

        let SessionPlan::Fresh { id: Some(first) } = begin("fix", false) else { panic!("no id") };
        let groups: Vec<_> = first.split('-').map(str::len).collect();
        assert_eq!(groups, [8, 4, 4, 4, 12], "{first}");
        assert!(first.as_bytes()[14] == b'4' && b"89ab".contains(&first.as_bytes()[19]), "a v4 UUID: {first}");
        assert_eq!((entry().id, entry().id_source, entry().confirmed_at), (Some(first.clone()), IdSource::Minted, None));

        confirm_agent_session("demo", "bravo", "fix", "another").unwrap();
        assert_eq!(entry().confirmed_at, None, "only its own id confirms it");
        confirm_agent_session("demo", "bravo", "fix", &first).unwrap();
        let confirmed = entry().confirmed_at;
        assert!(confirmed.is_some());

        // Another task on the slot in between.
        let SessionPlan::Fresh { id: Some(other) } = begin("other", false) else { panic!("no id") };
        assert_ne!(other, first);
        assert_eq!(begin("fix", true), SessionPlan::Resume { id: first.clone(), note: ResumeReason::Manual });
        assert_eq!((entry().generation, entry().confirmed_at), (0, confirmed));

        let SessionPlan::Fresh { id: Some(second) } = begin("fix", false) else { panic!("no id") };
        assert_ne!(second, first);
        assert_eq!((entry().generation, entry().confirmed_at), (1, None));
    }

    /// The conversation a pane reports replaces the one on record, for the task
    /// it ran and nothing else.
    #[test]
    fn a_reported_id_replaces_the_one_on_record() {
        let _home = Home::new();
        save_workspace_status("demo", &status("fix")).unwrap();
        let claude = SessionLaunch { mint: true, ..launch(RunnerKind::Claude, false) };
        begin_agent_session("demo", "bravo", "fix", &claude).unwrap();
        let minted = load_agent_sessions("demo", "bravo").unwrap();

        let adopt = |task, runner, machine| adopt_agent_session("demo", "bravo", task, runner, machine, "cleared").unwrap();
        adopt("other", RunnerKind::Claude, "hub");
        adopt("fix", RunnerKind::Codex, "hub");
        adopt("fix", RunnerKind::Claude, "devbox");
        assert_eq!(load_agent_sessions("demo", "bravo").unwrap(), minted);

        adopt("fix", RunnerKind::Claude, "hub");
        let session = load_agent_sessions("demo", "bravo").unwrap().tasks["fix"].clone();
        assert_eq!((session.id.as_deref(), session.id_source), (Some("cleared"), IdSource::Captured));
        assert_eq!(session.generation, 0);
        let shown = load_workspace_status("demo", "bravo").unwrap().unwrap().agent_session;
        assert_eq!(shown.as_deref(), Some("cleared"));
    }

    #[test]
    fn a_captured_id_belongs_to_the_launch_it_was_found_for() {
        const THREAD: &str = "01a2a826-8d3b-7531-a3d4-bf5cfec2f307";
        let _home = Home::new();
        let begin = || {
            begin_agent_session("demo", "bravo", "fix", &launch(RunnerKind::Codex, false)).unwrap();
            load_agent_sessions("demo", "bravo").unwrap().tasks["fix"].clone()
        };
        let first = begin();
        let second = begin();
        let capture = |of: &AgentSession, id: &str| capture_agent_session("demo", "bravo", "fix", of, id).unwrap();
        assert!(!capture(&first, THREAD), "launched again since");
        assert!(capture(&second, THREAD));
        assert!(!capture(&second, "another"), "found already");

        let kept = load_agent_sessions("demo", "bravo").unwrap().tasks["fix"].clone();
        assert_eq!((kept.id.as_deref(), kept.id_source), (Some(THREAD), IdSource::Captured));
        assert!(kept.confirmed_at.is_some());
        let plan = begin_agent_session("demo", "bravo", "fix", &launch(RunnerKind::Codex, true)).unwrap();
        assert_eq!(plan, SessionPlan::Resume { id: THREAD.into(), note: ResumeReason::Manual });
    }

    /// A task that moves to another runner and back goes on from its OpenCode
    /// generation, and its OpenCode sessions stay findable in between.
    #[test]
    fn a_switch_of_runner_keeps_the_opencode_generation() {
        let _home = Home::new();
        opencode("bravo", "fix", false);
        opencode("bravo", "fix", false);
        begin_agent_session("demo", "bravo", "fix", &launch(RunnerKind::Claude, false)).unwrap();

        let ledger = load_agent_sessions("demo", "bravo").unwrap();
        assert_eq!(ledger.tasks["fix"].runner, RunnerKind::Claude);
        let found: Vec<_> = ledger.opencode_sessions().map(|(task, s)| (task, s.generation)).collect();
        assert_eq!(found, vec![("fix", 1)]);

        assert_eq!(opencode("bravo", "fix", false), opencode_id("bravo", "fix", 2));
        let ledger = load_agent_sessions("demo", "bravo").unwrap();
        assert_eq!(ledger.opencode_sessions().count(), 1);
        assert_eq!(ledger.earlier["fix"].len(), 1, "Claude's session moved aside");
    }

    #[test]
    fn status_yaml_shows_the_slots_current_session() {
        let _home = Home::new();
        // Before any launch with an id, the field is absent from the file.
        save_workspace_status("demo", &status("fix")).unwrap();
        let path = crate::workspace_status_path("demo", "bravo").unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("agent_session"));

        // The launch rewrites the existing status.yaml at once.
        let id = opencode("bravo", "fix", false);
        let shown = || load_workspace_status("demo", "bravo").unwrap().unwrap().agent_session;
        assert_eq!(shown().as_deref(), Some(id.as_str()));
        assert!(fs::read_to_string(&path).unwrap().contains(&format!("agent_session: {id}")));

        // A poll that rebuilds the status from scratch keeps it.
        save_workspace_status("demo", &status("fix")).unwrap();
        assert_eq!(shown().as_deref(), Some(id.as_str()));

        // A status for another task doesn't borrow this task's session.
        save_workspace_status("demo", &status("other")).unwrap();
        assert_eq!(shown(), None);

        // A slot relaunched on a runner with no known id drops it.
        save_workspace_status("demo", &status("fix")).unwrap();
        begin_agent_session("demo", "bravo", "fix", &launch(RunnerKind::Claude, false)).unwrap();
        assert_eq!(shown(), None);
    }

    /// A `status.yaml` from before the field was renamed still reads.
    #[test]
    fn status_yaml_reads_the_old_opencode_session_key() {
        let _home = Home::new();
        let id = opencode("bravo", "fix", false);
        save_workspace_status("demo", &status("fix")).unwrap();
        let path = crate::workspace_status_path("demo", "bravo").unwrap();
        let old = fs::read_to_string(&path).unwrap().replace("agent_session:", "opencode_session:");
        fs::write(&path, old).unwrap();
        let back = load_workspace_status("demo", "bravo").unwrap().unwrap();
        assert_eq!(back.agent_session, Some(id));
    }

    /// A workspace with only `opencode-sessions.yaml` reads the same
    /// generations and ids from it. The first change writes the new file and
    /// leaves the old one alone.
    #[test]
    fn an_opencode_ledger_is_migrated() {
        let _home = Home::new();
        let (fix, landed) = (opencode_id("bravo", "fix", 3), opencode_id("bravo", "landed", 0));
        let yaml = format!(
            "current: fix\ntasks:\n  fix:\n    generation: 3\n    id: {fix}\n    command: /opt/opencode\n    \
             archive_attempts: 2\n  landed:\n    generation: 0\n    id: {landed}\n    command: opencode\n    \
             archived: true\n"
        );
        let old_path = write_legacy(&yaml);
        let new_path = agent_sessions_path("demo", "bravo").unwrap();

        let ledger = load_agent_sessions("demo", "bravo").unwrap();
        assert_eq!(ledger.current.as_deref(), Some("fix"));
        let session = &ledger.tasks["fix"];
        assert_eq!((session.runner, session.id_source), (RunnerKind::OpenCode, IdSource::Derived));
        assert_eq!((session.generation, session.id.as_deref()), (3, Some(fix.as_str())));
        assert_eq!((session.command.as_str(), session.archive_attempts), ("/opt/opencode", 2));
        assert!(!session.archived);
        assert_eq!((session.machine.as_deref(), session.launched_at), (None, None));
        assert!(ledger.tasks["landed"].archived);
        assert_eq!(ledger.tasks["landed"].id.as_deref(), Some(landed.as_str()));
        assert_eq!(current_agent_session("demo", "bravo", Some("fix")), Some(fix.clone()));
        assert!(!new_path.exists(), "reading writes nothing");

        // A resume reopens the migrated session; a fresh start goes on from it.
        assert_eq!(opencode("bravo", "fix", true), fix);
        assert_eq!(opencode("bravo", "fix", false), opencode_id("bravo", "fix", 4));
        let ledger = load_agent_sessions("demo", "bravo").unwrap();
        assert!(ledger.tasks["landed"].archived, "the other tasks came along");
        assert!(new_path.exists());
        assert_eq!(fs::read_to_string(&old_path).unwrap(), yaml);
    }

    #[test]
    fn every_ledger_field_round_trips() {
        let _home = Home::new();
        for source in [IdSource::Minted, IdSource::Captured, IdSource::Derived, IdSource::None] {
            let ledger = AgentSessions {
                current: Some("fix".into()),
                tasks: BTreeMap::from([("fix".into(), full_session(source))]),
                earlier: BTreeMap::from([(
                    "fix".into(),
                    vec![AgentSession { runner: RunnerKind::OpenCode, ..full_session(IdSource::Derived) }],
                )]),
            };
            update_agent_sessions("demo", "bravo", |l| *l = ledger.clone()).unwrap();
            assert_eq!(load_agent_sessions("demo", "bravo").unwrap(), ledger);
        }
        update_agent_sessions("demo", "bravo", |l| l.record("fix", full_session(IdSource::Minted))).unwrap();
        let text = fs::read_to_string(agent_sessions_path("demo", "bravo").unwrap()).unwrap();
        for line in [
            "current: fix",
            "runner: claude",
            "id: 7d2c6c1e-0000-4000-8000-000000000000",
            "id_source: minted",
            "generation: 2",
            "machine: devbox",
            "cwd: /home/me/src/shelbi/.shelbi/wt/golf",
            "command: claude",
            "launched_at: 2026-12-18T14:02:11Z",
            "confirmed_at: 2026-12-18T14:02:40Z",
            "archived: true",
            "archive_attempts: 1",
        ] {
            assert!(text.contains(line), "no `{line}` in:\n{text}");
        }
    }

    #[test]
    fn a_ledger_entry_reads_with_only_its_runner() {
        let session: AgentSession = yaml_serde::from_str("runner: codex\n").unwrap();
        assert_eq!(
            session,
            AgentSession {
                runner: RunnerKind::Codex,
                id: None,
                id_source: IdSource::None,
                generation: 0,
                machine: None,
                cwd: None,
                command: String::new(),
                launched_at: None,
                confirmed_at: None,
                archived: false,
                archive_attempts: 0,
            }
        );
    }

    #[test]
    fn an_unchanged_ledger_is_not_written() {
        let _home = Home::new();
        update_agent_sessions("demo", "bravo", |_| ()).unwrap();
        assert!(!agent_sessions_path("demo", "bravo").unwrap().exists());
    }

    /// Two writers at once both land: each change is made under the lock.
    #[test]
    fn concurrent_updates_keep_both_changes() {
        let _home = Home::new();
        std::thread::scope(|s| {
            for writer in ["a", "b"] {
                s.spawn(move || {
                    for n in 0..20 {
                        opencode("bravo", &format!("{writer}{n}"), false);
                    }
                });
            }
        });
        assert_eq!(load_agent_sessions("demo", "bravo").unwrap().tasks.len(), 40);
    }

    /// The ledger keeps the newest tasks, and every OpenCode one.
    #[test]
    fn old_tasks_are_dropped_but_never_opencode_ones() {
        let mut ledger = AgentSessions::default();
        let at = |minute: i64| Some(DateTime::from_timestamp(minute * 60, 0).unwrap());
        let session = |runner, minute| AgentSession { runner, launched_at: at(minute), ..full_session(IdSource::None) };
        ledger.record("opencode", session(RunnerKind::OpenCode, 0));
        ledger.record("switched", session(RunnerKind::OpenCode, 0));
        ledger.record("switched", session(RunnerKind::Claude, 0));
        for n in 0..MAX_TASKS as i64 + 5 {
            ledger.record(&format!("t{n}"), session(RunnerKind::Claude, n + 1));
        }
        assert_eq!(ledger.tasks.len(), MAX_TASKS + 2);
        assert!(ledger.tasks.contains_key("opencode") && ledger.tasks.contains_key("switched"));
        assert!(!ledger.tasks.contains_key("t4") && ledger.tasks.contains_key("t5"));
    }

    #[test]
    fn the_orchestrators_session_round_trips() {
        let _home = Home::new();
        assert_eq!(load_orchestrator_session("demo").unwrap(), None);
        let session = OrchestratorSession {
            runner: RunnerKind::Claude,
            id: Some("9b4ea629-0000-4000-8000-000000000000".into()),
            id_source: IdSource::Minted,
            generation: 4,
            instructions_hash: Some("abc123".into()),
            launched_at: Some("2026-12-18T14:02:11Z".parse().unwrap()),
            confirmed_at: Some("2026-12-18T14:02:40Z".parse().unwrap()),
        };
        update_orchestrator_session("demo", |s| *s = Some(session.clone())).unwrap();
        assert_eq!(load_orchestrator_session("demo").unwrap(), Some(session));
        let path = orchestrator_session_path("demo").unwrap();
        let json: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "runner": "claude",
                "id": "9b4ea629-0000-4000-8000-000000000000",
                "id_source": "minted",
                "generation": 4,
                "instructions_hash": "abc123",
                "launched_at": "2026-12-18T14:02:11Z",
                "confirmed_at": "2026-12-18T14:02:40Z",
            })
        );

        // Only the runner is required on read.
        fs::write(&path, r#"{"runner":"grok"}"#).unwrap();
        let bare = load_orchestrator_session("demo").unwrap().unwrap();
        assert_eq!((bare.runner, bare.id, bare.id_source), (RunnerKind::Grok, None, IdSource::None));

        update_orchestrator_session("demo", |s| *s = None).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn the_orchestrators_record_follows_its_conversation() {
        const CLEARED: &str = "c1ea4ed0-0000-4000-8000-000000000000";
        let _home = Home::new();
        let now = || load_orchestrator_session("demo").unwrap();
        // Nothing recorded: a report or an end makes no record.
        report_orchestrator_session("demo", CLEARED, "clear").unwrap();
        end_orchestrator_session("demo").unwrap();
        forget_orchestrator_session("demo").unwrap();
        assert_eq!(now(), None);

        let first = begin_orchestrator_session("demo", RunnerKind::Claude, Some("a".into())).unwrap();
        assert!(is_session_uuid(&first));
        let begun = now().unwrap();
        assert_eq!((begun.id.as_deref(), begun.generation), (Some(first.as_str()), 0));
        assert_eq!((begun.id_source, begun.confirmed_at), (IdSource::Minted, None));

        report_orchestrator_session("demo", &first, "startup").unwrap();
        assert!(now().unwrap().confirmed_at.is_some());
        // Another Claude starting up, and an id no harness would report.
        report_orchestrator_session("demo", CLEARED, "startup").unwrap();
        report_orchestrator_session("demo", "../../x", "clear").unwrap();
        assert_eq!(now().unwrap().id.as_deref(), Some(first.as_str()));

        // A `/clear` moves it, and a resume keeps the hash it was started with.
        report_orchestrator_session("demo", CLEARED, "clear").unwrap();
        resume_orchestrator_session("demo").unwrap();
        let cleared = now().unwrap();
        assert_eq!((cleared.id.as_deref(), cleared.id_source), (Some(CLEARED), IdSource::Captured));
        assert_eq!((cleared.instructions_hash.as_deref(), cleared.generation), (Some("a"), 0));

        // Ended: the old Claude can't bring itself back on its way out.
        end_orchestrator_session("demo").unwrap();
        report_orchestrator_session("demo", CLEARED, "clear").unwrap();
        assert_eq!(now().unwrap().id, None);
        let second = begin_orchestrator_session("demo", RunnerKind::Claude, None).unwrap();
        assert_ne!(second, first);
        assert_eq!(now().unwrap().generation, 1);

        forget_orchestrator_session("demo").unwrap();
        assert_eq!(now(), None);
    }
}
