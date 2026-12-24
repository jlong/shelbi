//! A running agent session's own harness and model (`agent-provider-switcher`).
//!
//! The provider chip on a session's view switches that session onto another
//! runner (harness) or model. "<Agent> default" saves the choice in the
//! agent's settings, where Settings ▸ Agents edits it. "This session" instead
//! records an override here, beside the session's other hub-side state, and
//! the agent's settings are left alone:
//!
//! - A worker's override lives at
//!   `~/.shelbi/projects/<project>/workspaces/<ws>/session-runner.json` and
//!   names the issue and agent it was made for. A launch reads it only for
//!   that same issue and agent ([`workspace_session_runner_for`]), and it
//!   ends with the session ([`end_stale_workspace_session_runner`]): every
//!   fresh dispatch onto the workspace removes it, even one of the same
//!   issue (an issue bounced back from review and re-dispatched gets a new
//!   session, on the agent's default). Only the same session coming back
//!   keeps it: the supervisor's crash relaunch, the switch's own relaunch
//!   onto the new runner, and the resume of a slot stranded by a quit.
//! - The orchestrator's lives at
//!   `~/.shelbi/projects/<project>/orchestrator-session-runner.json`. Its
//!   launch paths read the project through [`load_orchestrator_project`],
//!   which puts the override on the copy of the project they launch from. A
//!   normal restart or reload (and quitting the project) removes it; a crash
//!   relaunch keeps it, since that is the same session coming back.
//!
//! Neither file is config: nothing here is ever written to a project YAML or
//! an `agent.yaml`.
//!
//! A worker switch also hands the outgoing session's handoff to the next one
//! through `workspaces/<ws>/session-handoff.md`
//! ([`write_workspace_handoff`] / [`take_workspace_handoff`]): the worker
//! writes it in its worktree (which may be on another machine), the hub
//! copies it here, and the relaunch splices it into the new prompt. When the hub
//! could read the outgoing session's conversation instead, that file names where
//! it saved it, and `saved-conversation.json` ([`SavedConversation`]) keeps track
//! of the saved file until it is removed.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::{AgentRunnerSpec, Project, Result, RunnerKind};

use crate::{atomic_write, ensure_dir, project_dir, workspaces_dir};

/// The orchestrator's override, under the project's state dir.
pub const ORCHESTRATOR_SESSION_RUNNER_FILE: &str = "orchestrator-session-runner.json";
/// A worker's override, beside its `status.yaml`.
pub const WORKSPACE_SESSION_RUNNER_FILE: &str = "session-runner.json";
/// A worker switch's handoff, beside its `status.yaml`.
pub const WORKSPACE_HANDOFF_FILE: &str = "session-handoff.md";
/// What Shelbi saved of a switched-away session's conversation: the
/// orchestrator's under the project's state dir, a worker's beside its
/// `status.yaml`.
pub const SAVED_CONVERSATION_FILE: &str = "saved-conversation.json";

/// A runner kind and the model on it (`None`: whatever the agent's settings
/// give that runner, else the runner's own default).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerChoice {
    pub runner: RunnerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// A worker session's override: the issue and agent it was made for, and
/// what that session runs on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSessionRunner {
    pub task: String,
    pub agent: String,
    pub runner: RunnerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl WorkspaceSessionRunner {
    pub fn choice(&self) -> RunnerChoice {
        RunnerChoice { runner: self.runner, model: self.model.clone() }
    }

    /// The override speaks for a session of `agent` working `task`.
    pub fn applies_to(&self, task: &str, agent: &str) -> bool {
        self.task == task && self.agent == agent
    }
}

/// Every session override a project has on disk, as the clients read them
/// (with the agents config, so a remote window reads the far machine's).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionRunners {
    pub orchestrator: Option<RunnerChoice>,
    /// By workspace name. Stale ones (an issue that has since ended) are
    /// included; a reader checks [`WorkspaceSessionRunner::applies_to`].
    pub workspaces: BTreeMap<String, WorkspaceSessionRunner>,
}

impl SessionRunners {
    /// Read `project`'s overrides. Unreadable files read as none.
    pub fn read(project: &str) -> SessionRunners {
        let orchestrator = read_orchestrator_session_runner(project);
        let mut workspaces = BTreeMap::new();
        if let Ok(dir) = workspaces_dir(project) {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if let Some(over) = read_workspace_session_runner(project, &name) {
                        workspaces.insert(name, over);
                    }
                }
            }
        }
        SessionRunners { orchestrator, workspaces }
    }

    /// `workspace`'s override, when it speaks for `agent` on `task`.
    pub fn workspace(&self, workspace: &str, task: &str, agent: &str) -> Option<&WorkspaceSessionRunner> {
        self.workspaces.get(workspace).filter(|o| o.applies_to(task, agent))
    }
}

// ---------------------------------------------------------------------------
// The orchestrator's

pub fn orchestrator_session_runner_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join(ORCHESTRATOR_SESSION_RUNNER_FILE))
}

pub fn read_orchestrator_session_runner(project: &str) -> Option<RunnerChoice> {
    read_json(&orchestrator_session_runner_path(project).ok()?)
}

pub fn write_orchestrator_session_runner(project: &str, choice: &RunnerChoice) -> Result<()> {
    write_json(&orchestrator_session_runner_path(project)?, choice)
}

/// Remove the orchestrator's override: its session ends with a normal
/// restart, a reload or a quit. Idempotent.
pub fn clear_orchestrator_session_runner(project: &str) -> Result<()> {
    remove(&orchestrator_session_runner_path(project)?)
}

/// `project` with the orchestrator's override (if any) put on it: the copy
/// the orchestrator's launch, its Codex bridge and its handoff read. The
/// runner it names becomes `orchestrator.runner` (a runner of that kind the
/// project declares, else one synthesized from the kind's default command)
/// and its model wins over the configured chain. Returns the override it
/// applied. Never save a project this touched.
pub fn apply_orchestrator_session_runner(project: &mut Project) -> Option<RunnerChoice> {
    let choice = read_orchestrator_session_runner(&project.name)?;
    let name = project
        .agent_runners
        .iter()
        .find(|(_, spec)| RunnerKind::detect(spec) == choice.runner)
        .map(|(name, _)| name.clone());
    let name = match name {
        Some(name) => name,
        None => {
            let spec = match project.runner_for_kind(choice.runner) {
                Some(spec) => spec.clone(),
                None => AgentRunnerSpec {
                    command: choice.runner.default_command()?.to_string(),
                    flags: Vec::new(),
                    prompt_injection: None,
                    dialog_signatures: Vec::new(),
                    integration: None,
                },
            };
            let name = choice.runner.as_str().to_string();
            project.agent_runners.insert(name.clone(), spec);
            name
        }
    };
    project.orchestrator.runner = name;
    project.orchestrator.session_model = choice.model.clone();
    Some(choice)
}

/// [`crate::load_project`] with the orchestrator's override applied
/// ([`apply_orchestrator_session_runner`]): what the orchestrator session
/// launches on now.
pub fn load_orchestrator_project(project: &str) -> Result<Project> {
    let mut loaded = crate::load_project(project)?;
    apply_orchestrator_session_runner(&mut loaded);
    Ok(loaded)
}

// ---------------------------------------------------------------------------
// A worker's

pub fn workspace_session_runner_path(project: &str, workspace: &str) -> Result<PathBuf> {
    crate::ensure_flat_path_component("workspace", workspace)?;
    Ok(workspaces_dir(project)?.join(workspace).join(WORKSPACE_SESSION_RUNNER_FILE))
}

pub fn read_workspace_session_runner(project: &str, workspace: &str) -> Option<WorkspaceSessionRunner> {
    read_json(&workspace_session_runner_path(project, workspace).ok()?)
}

/// `workspace`'s override when it speaks for `agent` working `task`.
pub fn workspace_session_runner_for(
    project: &str,
    workspace: &str,
    task: &str,
    agent: &str,
) -> Option<WorkspaceSessionRunner> {
    read_workspace_session_runner(project, workspace).filter(|o| o.applies_to(task, agent))
}

pub fn write_workspace_session_runner(project: &str, workspace: &str, over: &WorkspaceSessionRunner) -> Result<()> {
    write_json(&workspace_session_runner_path(project, workspace)?, over)
}

/// Remove `workspace`'s override. Idempotent.
pub fn clear_workspace_session_runner(project: &str, workspace: &str) -> Result<()> {
    remove(&workspace_session_runner_path(project, workspace)?)
}

/// A launch of `task` onto `workspace`: remove the override when the
/// session it was made for has ended. A `fresh_dispatch` starts a new
/// session, so any override ends, even one made for this same issue (a
/// bounced issue's re-dispatch). A relaunch of the same session (a crash
/// restart, a switch's relaunch, a stranded slot's resume) keeps one made
/// for this issue; one made for another issue is stale either way.
/// Best-effort.
pub fn end_stale_workspace_session_runner(project: &str, workspace: &str, task: &str, fresh_dispatch: bool) {
    if fresh_dispatch || read_workspace_session_runner(project, workspace).is_some_and(|o| o.task != task) {
        if let Err(error) = clear_workspace_session_runner(project, workspace) {
            tracing::warn!(project, workspace, %error, "couldn't remove an ended session's runner override");
        }
    }
}

// ---------------------------------------------------------------------------
// A worker switch's handoff

/// What a worker handed its next session, for the task it was working.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredHandoff {
    task: String,
    /// Empty when `missing`, and when there is a `conversation` instead.
    text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    missing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conversation: Option<ConversationFile>,
}

/// A switched-away session's conversation, saved for the one that takes over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationFile {
    /// Its path on the workspace's machine.
    pub path: String,
    /// What the session ran on.
    pub runner: RunnerKind,
}

/// What a switched-away worker session left the one that replaces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceHandoff {
    /// The handoff it wrote.
    Written(String),
    /// It was replaced without writing one, which its successor is told.
    Missing,
    /// It wasn't asked for one: Shelbi saved its conversation to read instead.
    Conversation(ConversationFile),
}

pub fn workspace_handoff_path(project: &str, workspace: &str) -> Result<PathBuf> {
    crate::ensure_flat_path_component("workspace", workspace)?;
    Ok(workspaces_dir(project)?.join(workspace).join(WORKSPACE_HANDOFF_FILE))
}

/// Keep `handoff` for the next launch of `workspace` on `task`, replacing any
/// kept before.
pub fn write_workspace_handoff(project: &str, workspace: &str, task: &str, handoff: &WorkspaceHandoff) -> Result<()> {
    let (text, missing, conversation) = match handoff {
        WorkspaceHandoff::Written(text) => (text.clone(), false, None),
        WorkspaceHandoff::Missing => (String::new(), true, None),
        WorkspaceHandoff::Conversation(file) => (String::new(), false, Some(file.clone())),
    };
    let stored = StoredHandoff { task: task.to_string(), text, missing, conversation };
    write_json(&workspace_handoff_path(project, workspace)?, &stored)
}

/// Claim the handoff kept for `workspace`'s launch on `task`, removing it. A
/// handoff kept for another task is removed and not returned (that session
/// is gone).
pub fn take_workspace_handoff(project: &str, workspace: &str, task: &str) -> Option<WorkspaceHandoff> {
    let path = workspace_handoff_path(project, workspace).ok()?;
    let stored: Option<StoredHandoff> = read_json(&path);
    let _ = remove(&path);
    stored.filter(|h| h.task == task).map(|h| match (h.conversation, h.missing) {
        (Some(file), _) => WorkspaceHandoff::Conversation(file),
        (None, true) => WorkspaceHandoff::Missing,
        (None, false) => WorkspaceHandoff::Written(h.text),
    })
}

// ---------------------------------------------------------------------------
// A switched-away session's saved conversation

/// The conversation file Shelbi saved at a switch: where it is, so it can be
/// removed, and which sessions are in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedConversation {
    /// The issue it was about. `None` for the orchestrator's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The machine `path` is on. `None` for the orchestrator's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    pub path: String,
    pub saved_at: DateTime<Utc>,
    /// Newest first.
    pub sessions: Vec<SavedSession>,
}

/// One harness session, by its own id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSession {
    pub runner: RunnerKind,
    pub id: String,
}

/// Where the [`SavedConversation`] of `workspace` (`None`: the orchestrator) is
/// recorded.
pub fn saved_conversation_path(project: &str, workspace: Option<&str>) -> Result<PathBuf> {
    let dir = match workspace {
        Some(workspace) => {
            crate::ensure_flat_path_component("workspace", workspace)?;
            workspaces_dir(project)?.join(workspace)
        }
        None => project_dir(project)?,
    };
    Ok(dir.join(SAVED_CONVERSATION_FILE))
}

pub fn read_saved_conversation(project: &str, workspace: Option<&str>) -> Option<SavedConversation> {
    read_json(&saved_conversation_path(project, workspace).ok()?)
}

pub fn write_saved_conversation(project: &str, workspace: Option<&str>, saved: &SavedConversation) -> Result<()> {
    write_json(&saved_conversation_path(project, workspace)?, saved)
}

/// Forget the record, once its file is gone. Idempotent.
pub fn clear_saved_conversation(project: &str, workspace: Option<&str>) -> Result<()> {
    remove(&saved_conversation_path(project, workspace)?)
}

// ---------------------------------------------------------------------------
// Snapshots, for a switch's rollback

/// Files as they stood on disk, byte for byte: what a switch whose new
/// runner won't start puts back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileSnapshot {
    files: Vec<(PathBuf, Option<Vec<u8>>)>,
}

impl FileSnapshot {
    /// Take each of `paths` (`None` for one that doesn't exist).
    pub fn take<I: IntoIterator<Item = PathBuf>>(paths: I) -> Result<FileSnapshot> {
        let mut files = Vec::new();
        for path in paths {
            let bytes = match fs::read(&path) {
                Ok(bytes) => Some(bytes),
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                Err(e) => return Err(shelbi_core::Error::Io(e)),
            };
            files.push((path, bytes));
        }
        Ok(FileSnapshot { files })
    }

    /// Put every file back as it was taken (removing one that didn't exist).
    pub fn restore(&self) -> Result<()> {
        for (path, bytes) in &self.files {
            match bytes {
                Some(bytes) => {
                    if let Some(parent) = path.parent() {
                        ensure_dir(parent)?;
                    }
                    atomic_write(path, bytes)?
                }
                None => remove(path)?,
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// An agent's default

/// Make `kind` on `model` (`None`: the runner's default) `agent`'s default
/// in its `agent.yaml` (`preferred_runner` and `runners.<kind>.model`),
/// through the agent editor's comment-preserving save, where Settings ▸
/// Agents shows it. A model the launch would already use writes nothing,
/// and neither does a runner the agent already prefers. Returns the file as
/// it stood, for [`FileSnapshot::restore`]; a failure part way restores it
/// itself. The orchestrator's default is saved by
/// [`crate::orchestrator_setup::set_orchestrator_choice`] instead (its
/// runner also lives in the project YAML).
pub fn set_agent_choice(
    project: &str,
    agent: &str,
    kind: RunnerKind,
    model: Option<&str>,
) -> std::result::Result<FileSnapshot, String> {
    use crate::agents_config::AgentsConfig;

    let config = AgentsConfig::load(project).map_err(|e| e.to_string())?;
    let manifest = config.agent_dir(agent).join("agent.yaml");
    let snapshot = FileSnapshot::take([manifest]).map_err(|e| e.to_string())?;
    let save = || -> std::result::Result<(), String> {
        let current = config.agent(agent).ok_or_else(|| format!("this project has no `{agent}` agent"))?;
        let effective = config.project_model(kind).or_else(|| current.model(kind)).map(str::to_string);
        let prefers = current.preferred_runner();
        let mut config = config.clone();
        if prefers != Some(kind) {
            config = config.set_preferred_runner(agent, Some(kind)).map_err(|e| e.to_string())?;
        }
        let model = model.map(str::trim).filter(|m| !m.is_empty());
        if shelbi_core::takes_model(kind) && model.map(str::to_string) != effective {
            config = config.set_model(agent, kind, model).map_err(|e| e.to_string())?;
        }
        if config.is_dirty() {
            config.save().map_err(|e| e.to_string())?;
        }
        Ok(())
    };
    match save() {
        Ok(()) => Ok(snapshot),
        Err(e) => {
            if let Err(undo) = snapshot.restore() {
                tracing::warn!(project, agent, error = %undo, "couldn't put the agent's settings back");
            }
            Err(e)
        }
    }
}

// ---------------------------------------------------------------------------

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    let mut body = serde_json::to_vec_pretty(value)
        .map_err(|e| shelbi_core::Error::Other(format!("encoding {}: {e}", path.display())))?;
    body.push(b'\n');
    atomic_write(path, &body)
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = "demo";

    fn yaml() -> &'static str {
        "repo: /tmp/demo\ndefault_branch: main\norchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\nmachines:\n  - name: local\n    kind: local\n    work_dir: /tmp/demo\n"
    }

    struct HomeGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev: Option<std::ffi::OsString>,
        home: PathBuf,
    }

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var("SHELBI_HOME", v),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            let _ = fs::remove_dir_all(&self.home);
        }
    }

    fn setup() -> HomeGuard {
        let lock = crate::test_lock::LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = std::env::temp_dir().join(format!(
            "shelbi-session-runner-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&home).unwrap();
        let prev = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);
        let guard = HomeGuard { _lock: lock, prev, home };
        let projects = crate::projects_dir().unwrap();
        fs::create_dir_all(projects.join(PROJECT)).unwrap();
        fs::write(projects.join(format!("{PROJECT}.yaml")), yaml()).unwrap();
        guard
    }

    #[test]
    fn a_worker_override_speaks_only_for_its_issue_and_agent() {
        let _home = setup();
        let over = WorkspaceSessionRunner {
            task: "fix-login".into(),
            agent: "developer".into(),
            runner: RunnerKind::Codex,
            model: Some("gpt-6.2".into()),
        };
        write_workspace_session_runner(PROJECT, "alpha", &over).unwrap();
        assert_eq!(workspace_session_runner_for(PROJECT, "alpha", "fix-login", "developer"), Some(over.clone()));
        assert_eq!(workspace_session_runner_for(PROJECT, "alpha", "fix-login", "qa"), None, "another agent");
        assert_eq!(workspace_session_runner_for(PROJECT, "alpha", "next", "developer"), None, "another issue");
        assert_eq!(SessionRunners::read(PROJECT).workspaces.get("alpha"), Some(&over));

    }

    #[test]
    fn a_worker_override_ends_with_its_session() {
        let _home = setup();
        let over = WorkspaceSessionRunner {
            task: "fix-login".into(),
            agent: "developer".into(),
            runner: RunnerKind::Codex,
            model: None,
        };
        let kept = |task: &str, fresh: bool| {
            write_workspace_session_runner(PROJECT, "alpha", &over).unwrap();
            end_stale_workspace_session_runner(PROJECT, "alpha", task, fresh);
            read_workspace_session_runner(PROJECT, "alpha").is_some()
        };
        // The same session coming back (crash relaunch, switch, resume).
        assert!(kept("fix-login", false), "a relaunch of its own session keeps it");
        // A fresh dispatch is a new session, even for the same issue (a bounce).
        assert!(!kept("fix-login", true), "the same issue re-dispatched starts fresh");
        assert!(!kept("next", true), "the next issue removes it");
        assert!(!kept("next", false), "another issue's override is stale either way");

        // A file that no longer parses goes on a fresh dispatch too.
        let path = workspace_session_runner_path(PROJECT, "alpha").unwrap();
        fs::write(&path, b"not json").unwrap();
        end_stale_workspace_session_runner(PROJECT, "alpha", "fix-login", false);
        assert!(path.exists(), "a relaunch leaves what it can't read");
        end_stale_workspace_session_runner(PROJECT, "alpha", "fix-login", true);
        assert!(!path.exists());
    }

    #[test]
    fn the_orchestrator_override_goes_on_the_launch_copy_only() {
        let _home = setup();
        assert_eq!(load_orchestrator_project(PROJECT).unwrap().orchestrator.runner, "claude");
        let choice = RunnerChoice { runner: RunnerKind::Codex, model: Some("gpt-6.2".into()) };
        write_orchestrator_session_runner(PROJECT, &choice).unwrap();

        let launch = load_orchestrator_project(PROJECT).unwrap();
        assert_eq!(launch.orchestrator.runner, "codex");
        assert_eq!(launch.runner("codex").unwrap().command, "codex");
        assert_eq!(shelbi_core::orchestrator_model(&launch, None).as_deref(), Some("gpt-6.2"));
        // The project itself is untouched.
        let config = crate::load_project(PROJECT).unwrap();
        assert_eq!(config.orchestrator.runner, "claude");
        assert!(!config.agent_runners.contains_key("codex"));

        clear_orchestrator_session_runner(PROJECT).unwrap();
        assert_eq!(load_orchestrator_project(PROJECT).unwrap().orchestrator.runner, "claude");
    }

    #[test]
    fn a_handoff_is_claimed_once_and_only_by_its_task() {
        let _home = setup();
        write_workspace_handoff(PROJECT, "alpha", "fix-login", &WorkspaceHandoff::Missing).unwrap();
        assert_eq!(take_workspace_handoff(PROJECT, "alpha", "fix-login"), Some(WorkspaceHandoff::Missing));
        let written = WorkspaceHandoff::Written("Halfway through the parser.".into());
        write_workspace_handoff(PROJECT, "alpha", "fix-login", &written).unwrap();
        assert_eq!(take_workspace_handoff(PROJECT, "alpha", "fix-login"), Some(written));
        assert_eq!(take_workspace_handoff(PROJECT, "alpha", "fix-login"), None, "claimed once");
        write_workspace_handoff(PROJECT, "alpha", "fix-login", &WorkspaceHandoff::Written("x".into())).unwrap();
        assert_eq!(take_workspace_handoff(PROJECT, "alpha", "other"), None);
        assert!(!workspace_handoff_path(PROJECT, "alpha").unwrap().exists(), "a stale one is dropped");
    }

    #[test]
    fn a_saved_conversation_is_named_to_the_next_session_and_recorded_until_removed() {
        let _home = setup();
        let file = ConversationFile { path: "/wt/alpha/.shelbi/previous-session.md".into(), runner: RunnerKind::Claude };
        let handoff = WorkspaceHandoff::Conversation(file.clone());
        write_workspace_handoff(PROJECT, "alpha", "fix-login", &handoff).unwrap();
        assert_eq!(take_workspace_handoff(PROJECT, "alpha", "fix-login"), Some(handoff));
        // One an older Shelbi left.
        let path = workspace_handoff_path(PROJECT, "alpha").unwrap();
        fs::write(&path, r#"{"task":"fix-login","text":"Half done."}"#).unwrap();
        let written = WorkspaceHandoff::Written("Half done.".into());
        assert_eq!(take_workspace_handoff(PROJECT, "alpha", "fix-login"), Some(written));

        let saved = SavedConversation {
            task: Some("fix-login".into()),
            machine: Some("local".into()),
            path: file.path,
            saved_at: Utc::now(),
            sessions: vec![SavedSession { runner: RunnerKind::Claude, id: "aaaa".into() }],
        };
        write_saved_conversation(PROJECT, Some("alpha"), &saved).unwrap();
        assert_eq!(read_saved_conversation(PROJECT, Some("alpha")), Some(saved));
        assert_eq!(read_saved_conversation(PROJECT, None), None, "the orchestrator's is another");
        assert!(read_saved_conversation(PROJECT, Some("../alpha")).is_none());
        for _ in 0..2 {
            clear_saved_conversation(PROJECT, Some("alpha")).unwrap();
        }
        assert_eq!(read_saved_conversation(PROJECT, Some("alpha")), None);
    }

    #[test]
    fn a_snapshot_puts_files_back_byte_for_byte() {
        let _home = setup();
        let kept = workspace_session_runner_path(PROJECT, "alpha").unwrap();
        let absent = orchestrator_session_runner_path(PROJECT).unwrap();
        fs::create_dir_all(kept.parent().unwrap()).unwrap();
        fs::write(&kept, b"{ \"before\": 1 }").unwrap();
        let snap = FileSnapshot::take([kept.clone(), absent.clone()]).unwrap();
        fs::write(&kept, b"after").unwrap();
        fs::write(&absent, b"new").unwrap();
        snap.restore().unwrap();
        assert_eq!(fs::read(&kept).unwrap(), b"{ \"before\": 1 }");
        assert!(!absent.exists());
    }
}
