//! The remote API on this machine's hub: reads from the readers the windows
//! use (the sidebar model, the open board, the jobs store, a review's diff),
//! writes through the daemon's mutations, and change notes from the hub's
//! `subscribe` stream.
//!
//! The pure part, turning those read models into the API's answers, is in
//! the `shape_*` functions, which the tests drive without a project. The
//! writes go through a [`HubDaemon`]: this machine's daemon on a real hub, the
//! daemon's own code run in-process in the tests.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use shelbi_app::board::{BoardOutcome, BoardRead};
use shelbi_app::changes::ChangeWake;
use shelbi_app::diff::backend::{DiffTarget, HostBackend, TargetKind};
use shelbi_app::diff::model::{Changeset, FileStatus, LineKind as DiffLineKind};
use shelbi_app::diff::CommitScope;
use shelbi_app::exec::ExecError;
use shelbi_app::jobs::{JobRow, JobState as RowState, JobsRead};
use shelbi_app::source::ProjectSource;
use shelbi_app::view::{ReviewRow, SidebarModel, WorkspaceBadge, WorkspaceRow};
use shelbi_core::{IssuePr, ResultOutcome, StatusCategory};
use shelbi_proto::control::{AddSpec, EditSpec, ExpectedState, MutationKind, StateWrite};
use shelbi_proto::SessionTarget;
use shelbi_remote_api::{
    AgentState, Answer, Board, BoardColumn, Call, ChangeNote, ChangedFile, DiffHunk, DiffLine, ErrorKind, FileChange,
    FileDiff, IssueCard, IssueDetail, IssueRevision, JobInfo, JobState, LineKind, MachineSummary, NeedsYouItem,
    NeedsYouKind, NeedsYouTarget, ProjectInfo, PullRequest, RemoteError, Review, ReviewDiff, ReviewOutcome,
    SessionInfo, SessionKind, Topic, UnreadProject, ZenState,
};
use shelbi_client::MutationDone;
use shelbi_state::{IssueFile, ZenModeState};

use super::RemoteBackend;
use crate::source::LocalSource;

/// The `reason=` the daemon's events carry for a write from the remote API.
const REASON: &str = "user:remote";

/// What the backend's writes ask of this machine's daemon, the single writer
/// of its projects: [`LiveDaemon`] on a real hub.
pub trait HubDaemon: Send + Sync {
    /// Run one of the daemon's mutations behind its expected-state gate.
    fn mutate(
        &self,
        project: &str,
        id: &str,
        expected: Option<ExpectedState>,
        kind: MutationKind,
    ) -> Result<MutationDone, ExecError>;

    /// Make one write to a project's state.
    fn write_state(&self, project: &str, write: StateWrite) -> Result<(), ExecError>;
}

/// This machine's daemon, started on demand, as `shelbi issue` reaches it.
#[derive(Debug, Default)]
pub struct LiveDaemon;

impl HubDaemon for LiveDaemon {
    fn mutate(
        &self,
        project: &str,
        id: &str,
        expected: Option<ExpectedState>,
        kind: MutationKind,
    ) -> Result<MutationDone, ExecError> {
        shelbi_app::exec_daemon::mutate_kind(project, id, expected, kind)
    }

    fn write_state(&self, project: &str, write: StateWrite) -> Result<(), ExecError> {
        shelbi_app::exec_daemon::write_state(project, write)
    }
}

/// The remote API over this machine's projects.
pub struct LocalBackend {
    daemon: Arc<dyn HubDaemon>,
}

impl Default for LocalBackend {
    fn default() -> Self {
        LocalBackend::new(Arc::new(LiveDaemon))
    }
}

impl LocalBackend {
    /// The backend, writing through `daemon`.
    pub fn new(daemon: Arc<dyn HubDaemon>) -> Self {
        LocalBackend { daemon }
    }
}

impl RemoteBackend for LocalBackend {
    fn call(&self, call: &Call) -> Result<Answer, RemoteError> {
        match call {
            Call::MachineSummary => Ok(Answer::MachineSummary(machine_summary())),
            Call::Projects => Ok(Answer::Projects { projects: projects() }),
            Call::NeedsYou { project: Some(project) } => Ok(Answer::NeedsYou {
                items: needs_you(project)?,
                unread: Vec::new(),
            }),
            Call::NeedsYou { project: None } => Ok(needs_you_everywhere(registered(), needs_you)),
            Call::Board { project } => {
                exists(project)?;
                shape_board(project, &LocalSource::new(project.clone()).open_board()).map(Answer::Board)
            }
            Call::Issue { project, id } => issue(project, id).map(Answer::Issue),
            Call::Sessions { project } => {
                let model = sidebar(project)?;
                let title = shelbi_app::session::remote::local_orchestrator_title(project);
                Ok(Answer::Sessions {
                    sessions: shape_sessions(&model, title.as_deref()),
                })
            }
            Call::Jobs { project } => {
                exists(project)?;
                shape_jobs(shelbi_app::jobs::read_local(project)).map(|jobs| Answer::Jobs { jobs })
            }
            Call::Review { project, id } => review(project, id).map(Answer::Review),
            Call::ReviewDiff { project, id } => review_diff(project, id).map(Answer::ReviewDiff),
            Call::Move { project, id, to, expected } => self.mutate(
                project,
                id,
                expected,
                MutationKind::Move {
                    to: to.clone(),
                    reason: Some(REASON.into()),
                    skip_transition_actions: false,
                },
            ),
            Call::Accept { project, id, head, expected } => {
                let kind = accept_kind(project, id, head, expected)?;
                self.mutate(project, id, expected, kind)
            }
            Call::SendBack { project, id, reason, expected } => {
                if reason.trim().is_empty() {
                    return Err(RemoteError::new(ErrorKind::BadRequest, "Say why you're sending it back."));
                }
                self.mutate(project, id, expected, MutationKind::Reject { reason: reason.clone() })
            }
            Call::Add { project, title, body, status, workflow, top } => {
                exists(project)?;
                if title.trim().is_empty() {
                    return Err(RemoteError::new(ErrorKind::BadRequest, "A new issue needs a title."));
                }
                let spec = AddSpec {
                    title: title.clone(),
                    id: None,
                    status: status.clone().unwrap_or_else(|| "backlog".into()),
                    body: body.clone(),
                    depends_on: Vec::new(),
                    prefers_machine: None,
                    workflow: workflow.clone(),
                    branch: None,
                    top: *top,
                    tracked: None,
                    reason: Some(REASON.into()),
                    review_path: None,
                    rule_ask: Default::default(),
                };
                self.daemon
                    .mutate(project, "", None, MutationKind::Add(Box::new(spec)))
                    .map(|done| Answer::Added { id: done.id })
                    .map_err(|e| exec_error(project, "", None, e))
            }
            Call::Edit { project, id, title, body, expect_title, expect_body, expected } => {
                if title.is_none() && body.is_none() {
                    return Err(RemoteError::new(ErrorKind::BadRequest, "Nothing to change."));
                }
                // Each text changed names the text it replaces, so an edit never
                // overwrites one it hasn't seen, even where the revision can't
                // tell (a tracker's).
                if title.is_some() && expect_title.is_none() {
                    return Err(RemoteError::new(ErrorKind::BadRequest, "Say which title you're changing."));
                }
                if body.is_some() && expect_body.is_none() {
                    return Err(RemoteError::new(ErrorKind::BadRequest, "Say which text you're changing."));
                }
                let spec = EditSpec {
                    title: title.clone(),
                    body_replace: body.clone(),
                    body_append: None,
                    subs: Vec::new(),
                    allow_no_match: false,
                    workflow: None,
                    branch: None,
                    prefers_machine: None,
                    reason: Some(REASON.into()),
                    expect_title: expect_title.clone(),
                    expect_body: expect_body.clone(),
                    frontmatter: BTreeMap::new(),
                };
                self.mutate(project, id, expected, MutationKind::Edit(Box::new(spec)))
            }
            Call::Start { project, id, workspace, expected } => self.mutate(
                project,
                id,
                expected,
                MutationKind::Start {
                    workspace: workspace.clone(),
                    branch: None,
                    reason: Some(REASON.into()),
                    force: false,
                    take: false,
                },
            ),
            Call::SetZen { project, to, expected } => self.set_zen(project, *to, *expected),
            Call::Unknown => Err(RemoteError::new(ErrorKind::UnknownMethod, "Shelbi doesn't know this request.")),
        }
    }

    fn watch(&self, notes: Sender<ChangeNote>) -> Box<dyn Send> {
        let (subscription, wakes) = shelbi_app::changes::spawn_all();
        std::thread::spawn(move || {
            for (project, wake) in wakes {
                if let Some(note) = note_for(&project, &wake) {
                    if notes.send(note).is_err() {
                        return;
                    }
                }
            }
        });
        Box::new(subscription)
    }
}

/// The note a hub change is worth, if any: docs don't reach the remote API.
pub fn note_for(project: &str, wake: &ChangeWake) -> Option<ChangeNote> {
    let topics = match wake {
        ChangeWake::Board => vec![Topic::Board, Topic::Sessions, Topic::Jobs, Topic::Zen],
        ChangeWake::Workspace(_) => vec![Topic::Sessions],
        ChangeWake::Reload { .. } => Vec::new(),
        ChangeWake::Docs { .. } | ChangeWake::DocsStatus { .. } => return None,
    };
    Some(ChangeNote {
        project: Some(project.to_string()),
        topics,
    })
}

/// This machine's projects, by id, with their labels.
fn registered() -> Vec<(String, String)> {
    shelbi_state::list_projects()
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            let label = p.display_name.clone().unwrap_or_else(|| p.name.clone());
            (p.name, label)
        })
        .collect()
}

fn not_found(project: &str) -> RemoteError {
    RemoteError::new(ErrorKind::NotFound, format!("There's no project `{project}` on this machine."))
}

/// `Ok` when `project` is one of this machine's.
fn exists(project: &str) -> Result<(), RemoteError> {
    if registered().iter().any(|(name, _)| name == project) {
        Ok(())
    } else {
        Err(not_found(project))
    }
}

fn sidebar(project: &str) -> Result<SidebarModel, RemoteError> {
    exists(project)?;
    LocalSource::new(project.to_string())
        .sidebar()
        .ok_or_else(|| RemoteError::failed(format!("Couldn't read project `{project}`.")))
}

fn daemon_running() -> bool {
    shelbi_state::control_socket_path()
        .ok()
        .is_some_and(|path| shelbi_client::transport::connect_local(&path).is_ok())
}

fn machine_summary() -> MachineSummary {
    let projects = projects();
    MachineSummary {
        machine: shelbi_client::hostname(),
        shelbi_version: env!("CARGO_PKG_VERSION").to_string(),
        daemon_running: daemon_running(),
        projects: projects.len() as u32,
        working: projects.iter().map(|p| p.working).sum(),
        needs_you: projects.iter().map(|p| p.needs_you).sum(),
    }
}

fn projects() -> Vec<ProjectInfo> {
    registered()
        .into_iter()
        .map(|(name, label)| match LocalSource::new(name.clone()).sidebar() {
            Some(model) => {
                let title = shelbi_app::session::remote::local_orchestrator_title(&name);
                shape_project(&name, &label, &model, title.as_deref())
            }
            None => ProjectInfo {
                error: Some("Couldn't read the project.".into()),
                label,
                name,
                ..ProjectInfo::default()
            },
        })
        .collect()
}

fn needs_you(project: &str) -> Result<Vec<NeedsYouItem>, RemoteError> {
    let model = sidebar(project)?;
    let title = shelbi_app::session::remote::local_orchestrator_title(project);
    Ok(shape_needs_you(project, &model, title.as_deref()))
}

/// What needs the user in each of `projects` (id, label), read by `read`,
/// and the ones that couldn't be read, so a phone can say so rather than
/// show them as quiet.
pub fn needs_you_everywhere(
    projects: Vec<(String, String)>,
    read: impl Fn(&str) -> Result<Vec<NeedsYouItem>, RemoteError>,
) -> Answer {
    let mut items = Vec::new();
    let mut unread = Vec::new();
    for (name, label) in projects {
        match read(&name) {
            Ok(more) => items.extend(more),
            Err(e) => unread.push(UnreadProject {
                project: name,
                project_label: label,
                error: e.message,
            }),
        }
    }
    Answer::NeedsYou { items, unread }
}

/// Zen Mode's state, as the API spells it.
pub fn zen_state(zen: ZenModeState) -> ZenState {
    match zen {
        ZenModeState::Off => ZenState::Off,
        ZenModeState::On => ZenState::On,
        ZenModeState::Paused => ZenState::Paused,
    }
}

/// One project's line in the list.
pub fn shape_project(name: &str, label: &str, model: &SidebarModel, orchestrator_title: Option<&str>) -> ProjectInfo {
    ProjectInfo {
        name: name.to_string(),
        label: label.to_string(),
        zen: zen_state(model.zen_mode),
        working: model.workspaces.iter().filter(|w| w.badge == WorkspaceBadge::Working).count() as u32,
        needs_you: shelbi_app::notify::needs_you(name, model, orchestrator_title).len() as u32,
        in_review: model.reviews.len() as u32,
        running_jobs: model.active_jobs as u32,
        error: model.config_error.clone(),
    }
}

/// What needs the user in one project, by the desktop's notice rules.
pub fn shape_needs_you(project: &str, model: &SidebarModel, orchestrator_title: Option<&str>) -> Vec<NeedsYouItem> {
    use shelbi_app::notify::{Kind, Target};
    shelbi_app::notify::needs_you(project, model, orchestrator_title)
        .into_iter()
        .map(|waiting| {
            let n = waiting.notice;
            let kind = match (n.kind, waiting.permission) {
                (_, true) => NeedsYouKind::Permission,
                (Kind::ReviewReady, false) => NeedsYouKind::Review,
                (Kind::WorkspaceBlocked | Kind::OrchestratorWaiting, false) => NeedsYouKind::Question,
            };
            let target = match n.target {
                Target::Orchestrator => NeedsYouTarget::Orchestrator,
                Target::Workspace(workspace) => NeedsYouTarget::Workspace { workspace },
                Target::Review(id) => NeedsYouTarget::Review { id },
            };
            NeedsYouItem {
                project: project.to_string(),
                project_label: model.project_label.clone(),
                kind,
                target,
                title: n.title,
                body: n.body,
                issue: waiting.issue,
            }
        })
        .collect()
}

fn agent_state(badge: WorkspaceBadge) -> AgentState {
    match badge {
        WorkspaceBadge::Working => AgentState::Working,
        WorkspaceBadge::AwaitingInput => AgentState::AwaitingInput,
        WorkspaceBadge::AwaitingPermission => AgentState::AwaitingPermission,
        WorkspaceBadge::Waiting => AgentState::Waiting,
        WorkspaceBadge::Paused | WorkspaceBadge::LimitReached => AgentState::Paused,
        WorkspaceBadge::Idle => AgentState::Idle,
        _ => AgentState::Unknown,
    }
}

fn orchestrator_state(title: Option<&str>) -> AgentState {
    use shelbi_state::WorkspaceState;
    match title.and_then(shelbi_state::parse_orchestrator_title_state) {
        Some(WorkspaceState::Working) => AgentState::Working,
        Some(WorkspaceState::AwaitingInput) => AgentState::AwaitingInput,
        Some(WorkspaceState::Blocked) => AgentState::AwaitingPermission,
        Some(WorkspaceState::Waiting) => AgentState::Waiting,
        Some(WorkspaceState::Paused) => AgentState::Paused,
        _ => AgentState::Unknown,
    }
}

/// A project's sessions: the orchestrator, then each workspace.
pub fn shape_sessions(model: &SidebarModel, orchestrator_title: Option<&str>) -> Vec<SessionInfo> {
    let mut out = vec![SessionInfo {
        kind: SessionKind::Orchestrator,
        name: "Orchestrator".into(),
        state: orchestrator_state(orchestrator_title),
        issue: None,
        machine: String::new(),
        detail: model.orchestrator_status.clone(),
        attach: SessionTarget::Orchestrator,
    }];
    out.extend(model.workspaces.iter().map(|w: &WorkspaceRow| SessionInfo {
        kind: SessionKind::Workspace,
        name: w.name.clone(),
        state: agent_state(w.badge),
        issue: w.current_task.clone(),
        machine: w.machine.clone(),
        detail: w.pause_reason.clone(),
        attach: SessionTarget::Workspace {
            workspace: w.name.clone(),
        },
    }));
    out
}

fn revision_of(file: &IssueFile) -> IssueRevision {
    let state = crate::mutate::state_of(&file.task);
    IssueRevision {
        status: state.status,
        updated_at: state.updated_at,
    }
}

fn card_of(file: &IssueFile) -> IssueCard {
    IssueCard {
        id: file.task.id.clone(),
        title: file.task.title.clone(),
        revision: revision_of(file),
        workspace: file.task.assigned_to.clone(),
        number: None,
    }
}

fn pull_request(pr: &IssuePr) -> PullRequest {
    PullRequest {
        number: pr.number,
        url: pr.url.clone().unwrap_or_default(),
    }
}

/// The board's open issues by status, in the catalog's order: every status
/// that isn't terminal, and any terminal one that still has an issue.
pub fn shape_board(project: &str, read: &BoardRead) -> Result<Board, RemoteError> {
    let (banner, tasks) = match &read.board {
        BoardOutcome::Failed(message) => return Err(RemoteError::failed(message.clone())),
        BoardOutcome::Cold { banner } => (
            Some(banner.clone().unwrap_or_else(|| "The board is still loading.".into())),
            &[][..],
        ),
        BoardOutcome::Warm { banner, base_tasks } => (banner.clone(), &base_tasks[..]),
    };
    let mut by_status: BTreeMap<String, Vec<&IssueFile>> = BTreeMap::new();
    for file in tasks {
        by_status.entry(file.task.column.as_str().to_string()).or_default().push(file);
    }
    let mut columns = Vec::new();
    let mut shown = BTreeSet::new();
    if let Ok(statuses) = &read.project_statuses {
        for status in &statuses.statuses {
            let terminal = matches!(status.category, StatusCategory::Done | StatusCategory::Archived);
            if terminal && !by_status.contains_key(&status.id) {
                continue;
            }
            shown.insert(status.id.clone());
            columns.push(column(&status.id, &status.name, by_status.get(&status.id)));
        }
    }
    // Statuses the catalog doesn't name (or no catalog): after the rest.
    for (status, files) in &by_status {
        if !shown.contains(status) {
            columns.push(column(status, status, Some(files)));
        }
    }
    Ok(Board {
        project: project.to_string(),
        columns,
        banner,
    })
}

fn column(id: &str, label: &str, files: Option<&Vec<&IssueFile>>) -> BoardColumn {
    let mut files: Vec<&IssueFile> = files.cloned().unwrap_or_default();
    files.sort_by(|a, b| a.task.priority.cmp(&b.task.priority).then_with(|| a.task.id.cmp(&b.task.id)));
    BoardColumn {
        id: id.to_string(),
        label: label.to_string(),
        issues: files.into_iter().map(card_of).collect(),
    }
}

/// One issue, in full.
pub fn shape_issue(file: &IssueFile, status_label: &str) -> IssueDetail {
    IssueDetail {
        card: card_of(file),
        status_label: status_label.to_string(),
        body: file.body.clone(),
        workflow: file.task.workflow.clone(),
        branch: file.task.branch.clone(),
        depends_on: file.task.depends_on.clone(),
        pr: file.task.pr.as_ref().map(pull_request),
    }
}

fn find_issue(project: &str, id: &str) -> Result<(IssueFile, String), RemoteError> {
    exists(project)?;
    let store = crate::mutate::issue_store(project).map_err(|e| RemoteError::failed(e.to_string()))?;
    let file = store
        .get(id)
        .map_err(|e| RemoteError::failed(e.to_string()))?
        .ok_or_else(|| RemoteError::new(ErrorKind::NotFound, format!("There's no issue `{id}` in `{project}`.")))?;
    let status = file.task.column.as_str().to_string();
    let label = LocalSource::new(project.to_string())
        .open_board()
        .project_statuses
        .ok()
        .and_then(|s| s.statuses.into_iter().find(|s| s.id == status).map(|s| s.name))
        .unwrap_or(status);
    Ok((file, label))
}

fn issue(project: &str, id: &str) -> Result<IssueDetail, RemoteError> {
    let (file, label) = find_issue(project, id)?;
    Ok(shape_issue(&file, &label))
}

fn job_state(state: &RowState) -> (JobState, Option<String>, Option<i32>) {
    use shelbi_state::awareness::JobStatus;
    match state {
        RowState::Running => (JobState::Running, None, None),
        RowState::Finished {
            status,
            exit_code,
            finished_at,
        } => {
            let state = match status {
                JobStatus::Ok => JobState::Succeeded,
                JobStatus::Failed => JobState::Failed,
                JobStatus::Canceled => JobState::Canceled,
                JobStatus::Exited | JobStatus::Merged | JobStatus::Closed => JobState::Ended,
            };
            (state, Some(finished_at.to_rfc3339()), *exit_code)
        }
    }
}

/// A project's jobs, running first.
pub fn shape_jobs(read: JobsRead) -> Result<Vec<JobInfo>, RemoteError> {
    let rows: Vec<JobRow> = match read {
        JobsRead::Jobs { running, finished, tails } => shelbi_app::jobs::job_rows(&running, &finished, &tails),
        // Only a window on another machine reads these.
        JobsRead::Unavailable | JobsRead::NotHere(_) => Vec::new(),
        JobsRead::Failed(message) => return Err(RemoteError::failed(message)),
    };
    Ok(rows
        .into_iter()
        .map(|row| {
            let (state, finished_at, exit_code) = job_state(&row.state);
            JobInfo {
                id: row.id,
                label: row.description,
                state,
                started_at: row.started_at.to_rfc3339(),
                finished_at,
                estimate_secs: row.estimate.map(|d| d.as_secs()),
                exit_code,
                last_line: row.last_line,
                workspace: row.started_by.map(|s| s.workspace),
            }
        })
        .collect())
}

fn outcome(row: &ReviewRow) -> (ReviewOutcome, String) {
    match &row.result {
        None => (ReviewOutcome::None, String::new()),
        Some(result) => (
            match result.outcome {
                None => ReviewOutcome::None,
                Some(ResultOutcome::Succeeded) => ReviewOutcome::Done,
                Some(ResultOutcome::Partial) => ReviewOutcome::Partial,
                Some(ResultOutcome::Failed) => ReviewOutcome::Failed,
            },
            result.summary.clone(),
        ),
    }
}

fn file_change(status: FileStatus) -> FileChange {
    match status {
        FileStatus::Added => FileChange::Added,
        FileStatus::Modified => FileChange::Modified,
        FileStatus::Deleted => FileChange::Deleted,
        FileStatus::Renamed => FileChange::Renamed,
    }
}

/// A changeset's files, without their lines.
pub fn shape_files(changes: &Changeset) -> Vec<ChangedFile> {
    changes
        .files
        .iter()
        .map(|f| ChangedFile {
            path: f.path.clone(),
            old_path: f.old_path.clone(),
            change: file_change(f.status),
            added: f.additions,
            removed: f.deletions,
            binary: f.binary,
        })
        .collect()
}

/// A changeset, read at commit `head`, as a plain diff.
pub fn shape_diff(id: &str, changes: &Changeset, head: &str) -> ReviewDiff {
    let files = shape_files(changes);
    ReviewDiff {
        id: id.to_string(),
        head: head.to_string(),
        note: None,
        omitted: changes.files.iter().filter(|f| f.omitted.is_some()).map(|f| f.path.clone()).collect(),
        files: changes
            .files
            .iter()
            .zip(files)
            .map(|(f, file)| FileDiff {
                file,
                hunks: f
                    .hunks
                    .iter()
                    .map(|h| DiffHunk {
                        header: h.header(),
                        lines: h
                            .lines
                            .iter()
                            .map(|l| DiffLine {
                                kind: match l.kind {
                                    DiffLineKind::Context => LineKind::Context,
                                    DiffLineKind::Added => LineKind::Added,
                                    DiffLineKind::Deleted => LineKind::Removed,
                                },
                                text: l.text.clone(),
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// The review row for `id`, or why there isn't one.
fn review_row(project: &str, id: &str) -> Result<ReviewRow, RemoteError> {
    sidebar(project)?
        .reviews
        .into_iter()
        .find(|r| r.task_id == id)
        .ok_or_else(|| RemoteError::new(ErrorKind::NotFound, format!("`{id}` isn't in review in `{project}`.")))
}

/// The review slot `row` is loaded on, as a diff backend.
fn slot_backend(project: &str, row: &ReviewRow) -> Result<HostBackend, String> {
    let slot = row
        .workspace
        .clone()
        .ok_or_else(|| "It isn't loaded on a review slot yet, so its changes can't be read.".to_string())?;
    let target = DiffTarget {
        project: project.to_string(),
        workspace: slot,
        kind: TargetKind::Review,
        task: Some(row.task_id.clone()),
    };
    let agent: shelbi_app::diff::backend::AgentSend =
        Arc::new(|_, _| Err("A review's agent can't be sent to from here.".to_string()));
    HostBackend::for_target(&target, agent)
}

/// `id`'s changes, from the review slot it is loaded on, and the commit they
/// were read at.
fn changeset(project: &str, row: &ReviewRow) -> Result<(Changeset, String), String> {
    let backend = slot_backend(project, row)?;
    use shelbi_app::diff::backend::DiffBackend;
    let raw = backend.changeset(&CommitScope::All, &backend.base_branch)?;
    Ok((raw.parse(), raw.head.clone()))
}

/// The commit review `row`'s changes would be read at now: what its review
/// and diff name as `head`. `Err` with why when it can't be read.
fn review_head(project: &str, row: &ReviewRow) -> Result<String, String> {
    let backend = slot_backend(project, row)?;
    let args = ["rev-parse", "--verify", "HEAD"].map(String::from);
    let head = backend.git.git(&args, &[0]).map(|out| out.trim().to_string())?;
    if head.is_empty() {
        return Err("Its review slot names no commit.".to_string());
    }
    Ok(head)
}

/// The daemon's accept of review `id`, which the client reviewed at `head`.
///
/// An issue with a branch is accepted only as [`MutationKind::ApproveReviewed`]:
/// refused here as stale when the review slot is no longer at `head`, refused
/// when its head can't be read (nothing to hold the merge to), and otherwise
/// sent with `head`, which the daemon's merge lands and nothing else (`gh pr
/// merge --match-head-commit`, or a git merge refused unless the branch is at
/// it). A commit pushed from elsewhere after the review, the slot not yet
/// moved, so fails in the merge, not here. An issue with no branch (it hands
/// off a result) has nothing to merge, and is accepted as
/// [`MutationKind::Approve`] whatever `head` says. An issue no longer in
/// review is refused by its revision instead.
fn accept_kind(project: &str, id: &str, head: &str, expected: &IssueRevision) -> Result<MutationKind, RemoteError> {
    match review_row(project, id) {
        Ok(row) => {
            let (file, _) = find_issue(project, id)?;
            let has_branch = file.task.branch.as_deref().is_some_and(|b| !b.trim().is_empty());
            held_accept(id, has_branch, head, || review_head(project, &row))
        }
        Err(not_in_review) => match crate::mutate::current_state(project, id) {
            Ok(actual) if actual.status != expected.status || actual.updated_at != expected.updated_at => {
                Err(RemoteError::stale_issue(id, expected.clone(), revision(actual)))
            }
            _ => Err(not_in_review),
        },
    }
}

/// [`accept_kind`] for an issue in review: with a branch, held to `head`
/// when `now` (the review slot's head) reads and is `head`; without one,
/// a plain accept.
fn held_accept(
    id: &str,
    has_branch: bool,
    head: &str,
    now: impl FnOnce() -> Result<String, String>,
) -> Result<MutationKind, RemoteError> {
    if !has_branch {
        return Ok(MutationKind::Approve);
    }
    let now = now().map_err(|why| {
        RemoteError::failed(format!(
            "{id} can't be accepted from here: the commit its branch is at can't be read, so Shelbi can't tell \
             it's what you reviewed. {why} Nothing was changed."
        ))
    })?;
    if now != head {
        return Err(RemoteError::stale_head(id, head, &now));
    }
    Ok(MutationKind::ApproveReviewed { head: now })
}

fn review(project: &str, id: &str) -> Result<Review, RemoteError> {
    let row = review_row(project, id)?;
    let (file, _) = find_issue(project, id)?;
    let (outcome, summary) = outcome(&row);
    let (files, files_error, head) = match changeset(project, &row) {
        Ok((changes, head)) => (shape_files(&changes), None, head),
        Err(e) => (Vec::new(), Some(e), String::new()),
    };
    Ok(Review {
        card: card_of(&file),
        outcome,
        summary,
        branch: row.branch.clone(),
        pr: row.pr.as_ref().or(file.task.pr.as_ref()).map(pull_request),
        files,
        files_error,
        head,
    })
}

fn review_diff(project: &str, id: &str) -> Result<ReviewDiff, RemoteError> {
    let row = review_row(project, id)?;
    let (changes, head) = changeset(project, &row).map_err(RemoteError::failed)?;
    Ok(shape_diff(id, &changes, &head))
}

fn expected_state(rev: &IssueRevision) -> ExpectedState {
    ExpectedState {
        status: rev.status.clone(),
        updated_at: rev.updated_at.clone(),
    }
}

fn revision(state: ExpectedState) -> IssueRevision {
    IssueRevision {
        status: state.status,
        updated_at: state.updated_at,
    }
}

/// A daemon failure as the API says it. A stale one reads the issue again to
/// say what it is now.
fn exec_error(project: &str, id: &str, expected: Option<&IssueRevision>, e: shelbi_app::exec::ExecError) -> RemoteError {
    use shelbi_app::exec::ExecError;
    match e {
        ExecError::Conflict(message) => match (expected, crate::mutate::current_state(project, id)) {
            (Some(expected), Ok(actual)) => RemoteError::stale_issue(id, expected.clone(), revision(actual)),
            _ => RemoteError::new(ErrorKind::Stale, message),
        },
        ExecError::NotFound(what) => RemoteError::new(ErrorKind::NotFound, format!("Not found: {what}.")),
        ExecError::NoAnswer => RemoteError::failed("Shelbi's daemon didn't answer. The change may still happen."),
        ExecError::Backend(message) | ExecError::ShuttingDown(message) => RemoteError::failed(message),
    }
}

impl LocalBackend {
    /// Run one of the daemon's mutations on issue `id`, expecting `expected`.
    fn mutate(&self, project: &str, id: &str, expected: &IssueRevision, kind: MutationKind) -> Result<Answer, RemoteError> {
        exists(project)?;
        self.daemon
            .mutate(project, id, Some(expected_state(expected)), kind)
            .map(|done| Answer::Written {
                revision: done.state.map(revision),
            })
            .map_err(|e| exec_error(project, id, Some(expected), e))
    }

    /// Set Zen Mode to `to` when it is `expected`: in one step, by the
    /// daemon, so two phones at once can't undo each other.
    fn set_zen(&self, project: &str, to: ZenState, expected: ZenState) -> Result<Answer, RemoteError> {
        exists(project)?;
        let (to_mode, expected_mode) = match (zen_mode(to), zen_mode(expected)) {
            (Some(to), Some(expected)) => (to, expected),
            _ => return Err(RemoteError::new(ErrorKind::BadRequest, "That isn't a Zen Mode this Shelbi knows.")),
        };
        let now = || {
            shelbi_state::read_state(project)
                .map(|state| zen_state(state.zen_mode))
                .map_err(|e| RemoteError::failed(e.to_string()))
        };
        // What the client asked for already holds, or it saw something else:
        // answered without a write. The daemon checks again in its own step.
        let seen = now()?;
        if seen == to {
            return Ok(Answer::Zen { zen: seen });
        }
        if seen != expected {
            return Err(zen_stale(expected, seen));
        }
        let write = StateWrite::SetZen {
            to: to_mode.as_str().into(),
            expected: expected_mode.as_str().into(),
            source: REASON.into(),
        };
        match self.daemon.write_state(project, write) {
            Ok(()) => Ok(Answer::Zen { zen: now().unwrap_or(to) }),
            // Refused: someone else changed it between the read and the write.
            Err(e) => match now()? {
                after if after != expected && after != to => Err(zen_stale(expected, after)),
                _ => Err(RemoteError::failed(e.to_string())),
            },
        }
    }
}

/// The mode `zen` names, or `None` for one this build doesn't know.
fn zen_mode(zen: ZenState) -> Option<ZenModeState> {
    match zen {
        ZenState::Off => Some(ZenModeState::Off),
        ZenState::On => Some(ZenModeState::On),
        ZenState::Paused => Some(ZenModeState::Paused),
        ZenState::Other => None,
    }
}

/// Zen Mode wasn't what the client saw.
fn zen_stale(saw: ZenState, is: ZenState) -> RemoteError {
    let word = |z: ZenState| match z {
        ZenState::Off => "off",
        ZenState::On => "on",
        ZenState::Paused => "paused",
        ZenState::Other => "changed",
    };
    RemoteError::new(
        ErrorKind::Stale,
        format!(
            "Zen Mode is {} now (you saw it {}). Nothing was changed: refresh and try again.",
            word(is),
            word(saw)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_app::view::{ReviewState, WorkspaceRow};
    use shelbi_core::statuses::{ProjectStatus, ProjectStatuses};
    use shelbi_core::{Column, Issue};

    fn issue(id: &str, status: &str, priority: u32) -> IssueFile {
        let at = chrono::DateTime::parse_from_rfc3339("2027-01-01T10:00:00Z").unwrap().with_timezone(&chrono::Utc);
        IssueFile {
            task: Issue {
                id: id.into(),
                title: format!("Task {id}"),
                column: Column::from_status_id(status),
                priority,
                assigned_to: None,
                workflow: None,
                branch: None,
                pr: None,
                depends_on: Vec::new(),
                prefers_machine: None,
                zen: None,
                launch: None,
                created_at: at,
                updated_at: at,
                params: BTreeMap::new(),
            },
            body: format!("Body of {id}"),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    fn read(tasks: Vec<IssueFile>) -> BoardRead {
        let mut read: BoardRead = serde_json::from_str("{}").unwrap();
        read.project_statuses = Ok(ProjectStatuses {
            managed_by: None,
            statuses: vec![
                ProjectStatus::new("backlog", "Backlog", StatusCategory::Backlog),
                ProjectStatus::new("in-progress", "In Progress", StatusCategory::Active),
                ProjectStatus::new("review", "Review", StatusCategory::Handoff),
                ProjectStatus::new("done", "Done", StatusCategory::Done),
                ProjectStatus::new("canceled", "Canceled", StatusCategory::Archived),
            ],
        });
        read.board = BoardOutcome::Warm { banner: None, base_tasks: tasks };
        read
    }

    #[test]
    fn the_board_keeps_the_catalogs_order_and_drops_empty_terminal_columns() {
        let board = shape_board(
            "web",
            &read(vec![issue("web-2", "review", 1), issue("web-1", "review", 0), issue("web-3", "done", 0), issue("web-4", "odd", 0)]),
        )
        .unwrap();
        let ids: Vec<&str> = board.columns.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["backlog", "in-progress", "review", "done", "odd"]);
        let review = &board.columns[2];
        assert_eq!(review.label, "Review");
        assert_eq!(review.issues.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["web-1", "web-2"]);
        assert_eq!(
            review.issues[0].revision,
            IssueRevision { status: "review".into(), updated_at: "2027-01-01T10:00:00+00:00".into() },
            "the revision a write names is the daemon's own"
        );
    }

    #[test]
    fn a_cold_board_says_so_and_a_failed_one_is_an_error() {
        let mut cold = read(vec![]);
        cold.board = BoardOutcome::Cold { banner: None };
        assert_eq!(shape_board("web", &cold).unwrap().banner.as_deref(), Some("The board is still loading."));
        let mut failed = read(vec![]);
        failed.board = BoardOutcome::Failed("no store".into());
        assert_eq!(shape_board("web", &failed).unwrap_err().message, "no store");
    }

    fn model() -> SidebarModel {
        let ws = |name: &str, badge| WorkspaceRow {
            name: name.into(),
            machine: "local".into(),
            is_remote: false,
            current_task: Some("web-2".into()),
            agent: None,
            badge,
            pause_reason: None,
            pause_detail: None,
            waiting_on: None,
        };
        SidebarModel {
            project_label: "Web".into(),
            workspaces: vec![ws("alpha", WorkspaceBadge::AwaitingPermission), ws("beta", WorkspaceBadge::Working)],
            reviews: vec![ReviewRow {
                task_id: "web-1".into(),
                title: "Find field".into(),
                branch: "jlong/web-1".into(),
                location: None,
                workspace: None,
                state: ReviewState::Pending,
                number: None,
                pr: None,
                review_path: None,
                result: None,
            }],
            board_loading: false,
            board_failed: false,
            active_jobs: 2,
            ..SidebarModel::skeleton("web")
        }
    }

    #[test]
    fn needs_you_follows_the_desktops_rules() {
        let items = shape_needs_you("web", &model(), Some("shelbi:idle"));
        let kinds: Vec<NeedsYouKind> = items.iter().map(|i| i.kind).collect();
        assert_eq!(kinds, [NeedsYouKind::Question, NeedsYouKind::Permission, NeedsYouKind::Review]);
        assert_eq!(items[1].target, NeedsYouTarget::Workspace { workspace: "alpha".into() });
        assert_eq!(items[1].title, "alpha needs permission");
        assert_eq!(items[2].target, NeedsYouTarget::Review { id: "web-1".into() });

        let project = shape_project("web", "Web", &model(), Some("shelbi:working"));
        assert_eq!((project.working, project.needs_you, project.in_review, project.running_jobs), (1, 2, 1, 2));
    }

    #[test]
    fn sessions_are_the_orchestrator_then_each_workspace_with_what_to_attach() {
        let sessions = shape_sessions(&model(), Some("✳ Claude shelbi:blocked"));
        assert_eq!(sessions[0].attach, SessionTarget::Orchestrator);
        assert_eq!(sessions[0].state, AgentState::AwaitingPermission);
        assert_eq!(sessions[1].attach, SessionTarget::Workspace { workspace: "alpha".into() });
        assert_eq!(sessions[2].state, AgentState::Working);
        assert_eq!(shape_sessions(&model(), None)[0].state, AgentState::Unknown);
    }

    #[test]
    fn hub_changes_become_notes_and_docs_stay_out() {
        assert_eq!(note_for("web", &ChangeWake::Workspace("alpha".into())).unwrap().topics, [Topic::Sessions]);
        assert!(note_for("web", &ChangeWake::Board).unwrap().topics.contains(&Topic::Board));
        assert_eq!(note_for("web", &ChangeWake::DocsStatus { status: "synced".into() }), None);
    }

    // --- writes, in a temporary home --------------------------------------
    //
    // The daemon's own code, run in-process: its expected-state gate
    // (`mutate::apply_expecting`), its mutations and its state writes.

    struct InProcess;

    impl HubDaemon for InProcess {
        fn mutate(
            &self,
            project: &str,
            id: &str,
            expected: Option<ExpectedState>,
            kind: MutationKind,
        ) -> Result<MutationDone, ExecError> {
            use shelbi_proto::control::MutationError;
            let mut sink = crate::mutate::NullSink;
            crate::mutate::apply_expecting(project, id, expected.as_ref(), &kind, &mut sink, &crate::mutate::apply)
                .map(|note| MutationDone {
                    state: note.state(),
                    id: (!note.id.is_empty()).then(|| note.id.clone()),
                })
                .map_err(|e| match MutationError::from(e) {
                    e @ MutationError::Stale { .. } => ExecError::Conflict(e.to_string()),
                    MutationError::NotFound { id } => ExecError::NotFound(id),
                    e => ExecError::Backend(e.to_string()),
                })
        }

        fn write_state(&self, project: &str, write: StateWrite) -> Result<(), ExecError> {
            crate::state_write::apply(project, &write).map_err(ExecError::Backend)
        }
    }

    fn backend() -> LocalBackend {
        LocalBackend::new(Arc::new(InProcess))
    }

    /// A filesystem-board project `p` in the home `SHELBI_HOME` names.
    fn project_p() {
        let projects = shelbi_state::projects_dir().unwrap();
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(
            projects.join("p.yaml"),
            "name: p\nrepo: /tmp/p\ndefault_branch: main\n\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/p\n\
             workspaces:\n  - { name: dev, machine: local, runner: claude }\n",
        )
        .unwrap();
    }

    fn zen_now() -> ZenModeState {
        shelbi_state::read_state("p").unwrap().zen_mode
    }

    fn zen_at(mode: ZenModeState) {
        shelbi_state::update_state("p", |state| {
            state.zen_mode = mode;
            Ok(())
        })
        .unwrap();
    }

    fn set_zen_call(to: ZenState, expected: ZenState) -> Call {
        Call::SetZen { project: "p".into(), to, expected }
    }

    #[test]
    fn zen_is_set_from_the_mode_the_client_saw_in_one_step() {
        let _home = crate::test_lock::isolated_home();
        project_p();
        let b = backend();

        // Off from each mode, seen as it is.
        for from in [ZenModeState::On, ZenModeState::Off, ZenModeState::Paused] {
            zen_at(from);
            let answer = b.call(&set_zen_call(ZenState::Off, zen_state(from))).unwrap();
            assert_eq!(answer, Answer::Zen { zen: ZenState::Off }, "off from {from:?}");
            assert_eq!(zen_now(), ZenModeState::Off, "off from {from:?}");
        }

        // Paused, seen as on: stale, and it stays paused. (A toggle turned it on.)
        zen_at(ZenModeState::Paused);
        let e = b.call(&set_zen_call(ZenState::Off, ZenState::On)).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Stale);
        assert_eq!(e.message, "Zen Mode is paused now (you saw it on). Nothing was changed: refresh and try again.");
        assert_eq!(zen_now(), ZenModeState::Paused);
        assert_eq!(b.call(&set_zen_call(ZenState::Other, ZenState::Paused)).unwrap_err().kind, ErrorKind::BadRequest);

        // Two phones turning it off at once: off.
        zen_at(ZenModeState::On);
        let b = Arc::new(b);
        let phones: Vec<_> = (0..2)
            .map(|_| {
                let b = b.clone();
                std::thread::spawn(move || b.call(&set_zen_call(ZenState::Off, ZenState::On)))
            })
            .collect();
        for phone in phones {
            assert_eq!(phone.join().unwrap().unwrap(), Answer::Zen { zen: ZenState::Off });
        }
        assert_eq!(zen_now(), ZenModeState::Off);
    }

    #[test]
    fn a_write_names_the_revision_it_saw_and_a_stale_one_changes_nothing() {
        let _home = crate::test_lock::isolated_home();
        project_p();
        let b = backend();
        let Answer::Added { id: Some(id) } = b
            .call(&Call::Add {
                project: "p".into(),
                title: "Phone pairing".into(),
                body: Some("Pair a phone.".into()),
                status: None,
                workflow: None,
                top: false,
            })
            .unwrap()
        else {
            panic!("an add answers its id")
        };
        let Answer::Issue(issue) = b.call(&Call::Issue { project: "p".into(), id: id.clone() }).unwrap() else {
            panic!()
        };
        let seen = issue.card.revision;
        assert_eq!(seen.status, "backlog");

        // Someone else edits it: the phone's view is now out of date.
        let mut other = seen.clone();
        let Answer::Written { revision: Some(after) } = b
            .call(&Call::Edit {
                project: "p".into(),
                id: id.clone(),
                title: Some("Pair a phone".into()),
                body: None,
                expect_title: Some("Phone pairing".into()),
                expect_body: None,
                expected: seen.clone(),
            })
            .unwrap()
        else {
            panic!("a write answers the revision it made")
        };
        assert_ne!(after, seen);
        other.updated_at = after.updated_at.clone();

        let e = b
            .call(&Call::Move { project: "p".into(), id: id.clone(), to: "todo".into(), expected: seen })
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Stale);
        assert_eq!(e.message, format!("{id} changed since you last looked. Nothing was changed: refresh and try again."));
        let Answer::Written { revision: Some(moved) } =
            b.call(&Call::Move { project: "p".into(), id: id.clone(), to: "todo".into(), expected: other }).unwrap()
        else {
            panic!()
        };
        assert_eq!(moved.status, "todo");

        // An edit over text it hasn't seen, and one that doesn't say which.
        let e = b
            .call(&Call::Edit {
                project: "p".into(),
                id: id.clone(),
                title: None,
                body: Some("Mine.".into()),
                expect_title: None,
                expect_body: Some("What I read.".into()),
                expected: moved.clone(),
            })
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Stale);
        let e = b
            .call(&Call::Edit {
                project: "p".into(),
                id: id.clone(),
                title: Some("Mine".into()),
                body: None,
                expect_title: None,
                expect_body: None,
                expected: moved,
            })
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::BadRequest);
        let body = shelbi_state::load_task("p", &id).unwrap().body;
        assert_eq!(body.trim_end(), "Pair a phone.", "nothing was written");

        // An accept of an issue that left review is stale by its revision.
        let e = b
            .call(&Call::Accept {
                project: "p".into(),
                id: id.clone(),
                head: String::new(),
                expected: IssueRevision { status: "review".into(), updated_at: String::new() },
            })
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Stale, "{e:?}");
        assert!(e.message.starts_with(&format!("{id} moved to todo")), "{}", e.message);
    }

    #[test]
    fn an_accept_is_held_to_the_reviewed_head_when_there_is_a_branch() {
        let reads = |head: &'static str| move || Ok::<_, String>(head.to_string());

        // A branch at the reviewed head: accepted, the merge held to it.
        assert_eq!(
            held_accept("web-1", true, "abc123", reads("abc123")).unwrap(),
            MutationKind::ApproveReviewed { head: "abc123".into() }
        );
        // Moved since: stale, and it says so.
        let e = held_accept("web-1", true, "abc123", reads("def456")).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Stale);
        assert!(e.message.contains("has new commits since you reviewed it"), "{}", e.message);
        // Its head can't be read: refused, with why, whatever the client saw.
        for seen in ["abc123", ""] {
            let e = held_accept("web-1", true, seen, || Err("It isn't loaded on a review slot yet.".into())).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Failed);
            assert!(e.message.contains("can't be read") && e.message.contains("review slot"), "{}", e.message);
        }
        // No branch (it hands off a result): nothing merges, so it's accepted,
        // without reading a head at all.
        for seen in ["", "abc123"] {
            let kind = held_accept("web-1", false, seen, || panic!("no head to read")).unwrap();
            assert_eq!(kind, MutationKind::Approve);
        }
    }

    /// On a GitHub board the revision can't tell an edit over newer text (a
    /// same-status bump reads as a self-write), so the text the phone started
    /// from does.
    #[test]
    fn an_edit_on_a_tracker_board_never_overwrites_newer_text() {
        let _home = crate::test_lock::isolated_home();
        let projects = shelbi_state::projects_dir().unwrap();
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(
            projects.join("gh.yaml"),
            "name: gh\nrepo: /tmp/gh\ndefault_branch: main\n\
             issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/gh\n\
             workspaces:\n  - { name: dev, machine: local, runner: claude }\n",
        )
        .unwrap();
        let node = r#"{"data":{"rateLimit":{"remaining":4999},"repository":{"issue":{"number":7,"title":"T","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"someone's newer body","assignees":{"nodes":[]},"labels":{"nodes":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}]}}}}}"#;
        let rest = r#"{"number":7,"title":"T","body":"someone's newer body","state":"open","assignees":[],"labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = calls.clone();
        shelbi_state::set_test_gh_runner(move |args: &[&str]| {
            let joined = args.join(" ");
            seen.lock().unwrap().push(joined.clone());
            if args.contains(&"graphql") && joined.contains("IdSearch") {
                return Ok(r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[{"number":7}]}}}"#.to_string());
            }
            if args.contains(&"graphql") {
                return Ok(node.to_string());
            }
            Ok(rest.to_string())
        });
        let patched = || calls.lock().unwrap().iter().any(|c| c.contains("PATCH"));
        // The phone read the issue earlier, at a revision the tracker has
        // since bumped (someone else's edit): same status, so the revision
        // alone lets it through.
        let expected = IssueRevision { status: "todo".into(), updated_at: "2026-08-01T12:00:00+00:00".into() };
        let edit = |expect_body: &str| {
            backend().call(&Call::Edit {
                project: "gh".into(),
                id: "t".into(),
                title: None,
                body: Some("mine".into()),
                expect_title: None,
                expect_body: Some(expect_body.into()),
                expected: expected.clone(),
            })
        };

        let e = edit("the body the phone read").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Stale, "{e:?}");
        assert!(!patched(), "a refused edit writes nothing");

        let _ = edit("someone's newer body\n");
        assert!(patched(), "an edit over the text it read goes to GitHub");
        shelbi_state::clear_test_gh_runner();
    }

    #[test]
    fn needs_you_across_projects_says_which_couldnt_be_read() {
        let projects = vec![("web".to_string(), "Web".to_string()), ("api".to_string(), "API".to_string())];
        let answer = needs_you_everywhere(projects, |name| match name {
            "web" => Ok(shape_needs_you("web", &model(), Some("shelbi:idle"))),
            _ => Err(RemoteError::failed("Couldn't read project `api`.")),
        });
        let Answer::NeedsYou { items, unread } = answer else { panic!() };
        assert_eq!(items.len(), 3, "web's items are all there");
        assert_eq!(
            unread,
            [UnreadProject { project: "api".into(), project_label: "API".into(), error: "Couldn't read project `api`.".into() }]
        );
    }

    #[test]
    fn a_job_store_that_fails_is_an_error_and_one_out_of_reach_is_empty() {
        assert_eq!(shape_jobs(JobsRead::Unavailable).unwrap(), Vec::new());
        assert_eq!(shape_jobs(JobsRead::Failed("bad".into())).unwrap_err().message, "bad");
    }
}
