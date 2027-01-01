//! The production mutation path for the app model: route an [`Effect::Mutate`]
//! to the daemon's control socket.
//!
//! [`exec`](crate::exec) defines the executor seam as pure data; this module is
//! the `rt-mutations-daemon` half the doc there promises — it maps the issue
//! [`Mutation`]s onto the [`shelbi_proto::control`] wire protocol and runs them
//! through [`shelbi_client::ControlClient`], starting the daemon on demand. The
//! app composes this with its own client-local navigation handling to form a
//! full [`Executor`](crate::exec::Executor).
//!
//! Only the issue mutations (`MoveIssue` … `PrioritizeIssue`) are daemon-routed here;
//! the lifecycle mutations ([`Mutation::ToggleZen`], [`Mutation::AddProject`])
//! are not part of the issue control protocol and are left to the host.

use shelbi_proto::control::{
    AddSpec, EditSpec, ExpectedState, MutationKind, MutationRequest, ReviewSessionOp,
    ReviewSessionRequest, StateWrite, StateWriteRequest, Stream, WorkspaceSessionOp,
    WorkspaceSessionRequest,
};

use shelbi_client::ControlClient;

use crate::exec::{ExecError, ExecOutcome, Mutation};

/// Run one [`Mutation`] against the daemon. Output lines the daemon streams back
/// are passed to `on_line` (the app routes them to its UI; pass a no-op to
/// discard). Issue mutations route through the control socket; `ToggleZen` and
/// `AddProject` are not issue mutations and return a [`ExecError::Backend`] so
/// the host performs them.
pub fn execute_mutation(
    mutation: &Mutation,
    on_line: &mut dyn FnMut(Stream, &str),
) -> ExecOutcome {
    let (project, id, kind) = map_to_kind(mutation)?;
    // The `(status, revision)` the app last saw, so the daemon can reject a
    // command whose issue moved on. `add` has no prior state. Read through the
    // store (shelbi-state), not the orchestrator, to keep this crate light.
    let expected = match &kind {
        MutationKind::Add(_) => None,
        _ => read_expected(&project, &id),
    };
    route(&project, &id, expected, kind, on_line).map(|_| ())
}

/// [`execute_mutation`] with the expected state supplied by the caller: the
/// `(status, revision)` the client was **looking at** when the user acted,
/// rather than one re-read at send time. A board that renders a snapshot passes
/// the card's read state, so if another client moved the issue after that
/// snapshot the daemon refuses the mutation ([`ExecError::Conflict`]) instead
/// of applying it to state the user never saw. `None` sends no expectation
/// (the daemon applies unconditionally); `add` ignores it.
///
/// On success it returns the issue's `(status, revision)` right after the
/// change, when the daemon reports one: the state this client's next mutation
/// of the same issue should expect, since its read still shows the state
/// before its own change until the board re-reads.
pub fn execute_mutation_expecting(
    mutation: &Mutation,
    expected: Option<ExpectedState>,
    on_line: &mut dyn FnMut(Stream, &str),
) -> Result<Option<ExpectedState>, ExecError> {
    let (project, id, kind) = map_to_kind(mutation)?;
    let expected = match &kind {
        MutationKind::Add(_) => None,
        _ => expected,
    };
    route(&project, &id, expected, kind, on_line)
}

/// Run a [`Mutation::AddIssue`] against the daemon and answer with the id it
/// created (`None` from a daemon that doesn't report one). Any other mutation
/// is refused as [`ExecError::Backend`]: only an add has an id to learn.
pub fn add_issue(
    mutation: &Mutation,
    on_line: &mut dyn FnMut(Stream, &str),
) -> Result<Option<String>, ExecError> {
    on_local_daemon(|client| add_issue_over(client, mutation, on_line))
}

/// [`add_issue`] over an already connected control client (a remote
/// window's, on its host's `control` service).
pub(crate) fn add_issue_over(
    client: &mut ControlClient,
    mutation: &Mutation,
    on_line: &mut dyn FnMut(Stream, &str),
) -> Result<Option<String>, ExecError> {
    let (project, id, kind) = map_to_kind(mutation)?;
    if !matches!(kind, MutationKind::Add(_)) {
        return Err(ExecError::Backend("not an add".to_string()));
    }
    if let Some(err) = out_of_date_gate(&client.daemon_version, shelbi_state::CLIENT_VERSION) {
        return Err(err);
    }
    let req = MutationRequest {
        request_id: 1,
        project,
        id,
        expected: None,
        kind,
    };
    client
        .mutate_done(&req, on_line)
        .map(|done| done.id)
        .map_err(map_client_err)
}

/// Ask the daemon to start or stop a review slot's editor/diff/server sessions
/// (`rt-tui-review`). The single-process TUI calls this off its UI thread when
/// a review view is switched to (`Ensure`) and when a review is closed
/// (`Close`); the daemon owns the sessions so they outlive a client detach and
/// the teardown frees the slot's port. Streamed lines go to `on_line`.
pub fn review_session(
    project: &str,
    task: &str,
    op: ReviewSessionOp,
    on_line: &mut dyn FnMut(Stream, &str),
) -> ExecOutcome {
    on_local_daemon(|client| review_session_over(client, project, task, op.clone(), on_line))
}

/// [`review_session`] over an already connected control client (a remote
/// window's, on its host's `control` service).
pub(crate) fn review_session_over(
    client: &mut ControlClient,
    project: &str,
    task: &str,
    op: ReviewSessionOp,
    on_line: &mut dyn FnMut(Stream, &str),
) -> ExecOutcome {
    let req = ReviewSessionRequest {
        request_id: 1,
        project: project.to_string(),
        task: task.to_string(),
        op,
    };
    client.review_session(&req, on_line).map_err(map_client_err)
}

/// Ask the daemon to start or stop a dev workspace's editor/diff content
/// sessions (the workspace-sidebar task) — the dev-workspace twin of
/// [`review_session`]. The TUI calls this off its UI thread when a workspace
/// view is switched to (`Ensure`) and when the workspace sidebar is closed
/// (`Close`); the daemon owns the sessions so they outlive a client detach.
pub fn workspace_session(
    project: &str,
    workspace: &str,
    op: WorkspaceSessionOp,
    on_line: &mut dyn FnMut(Stream, &str),
) -> ExecOutcome {
    on_local_daemon(|client| workspace_session_over(client, project, workspace, op.clone(), on_line))
}

/// [`workspace_session`] over an already connected control client.
pub(crate) fn workspace_session_over(
    client: &mut ControlClient,
    project: &str,
    workspace: &str,
    op: WorkspaceSessionOp,
    on_line: &mut dyn FnMut(Stream, &str),
) -> ExecOutcome {
    let req = WorkspaceSessionRequest {
        request_id: 1,
        project: project.to_string(),
        workspace: workspace.to_string(),
        op,
    };
    client.workspace_session(&req, on_line).map_err(map_client_err)
}

/// Ask this machine's daemon, started on demand, to make one write to
/// `project`'s state files (control protocol v7): the daemon is their single
/// writer and announces the change to its other clients. A remote window's
/// writes go to its host's daemon instead
/// ([`ProjectLink::write_state`](crate::source::ProjectLink::write_state)).
pub fn write_state(project: &str, write: StateWrite) -> ExecOutcome {
    write_state_with_progress(project, write, &mut |_| {})
}

/// [`write_state`], handing `progress` each line the daemon reports for the
/// write before it replies. Blocking.
pub fn write_state_with_progress(project: &str, write: StateWrite, progress: &mut dyn FnMut(&str)) -> ExecOutcome {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(writer) = crate::state_write::test_support::local_writer() {
        return writer(project, &write).map_err(ExecError::Backend);
    }
    on_local_daemon(|client| write_state_over_with_progress(client, project, write.clone(), progress))
}

/// Run one of the app's requests ([`crate::far::Request`]) on this
/// machine's daemon, started on demand (the docs' reads and writes, which
/// the daemon is the single writer of). Blocking.
pub fn app_request(project: &str, request: &crate::far::Request) -> Result<crate::far::Reply, ExecError> {
    let body = serde_json::to_value(request).map_err(|e| ExecError::Backend(e.to_string()))?;
    let req = shelbi_proto::control::AppRequest {
        request_id: 1,
        project: project.to_string(),
        body,
    };
    let body = on_local_daemon(|client| client.app_request(&req).map_err(map_client_err))?;
    serde_json::from_value(body).map_err(|e| ExecError::Backend(format!("the daemon answered something this build can't read: {e}")))
}

/// [`app_request`] on this machine's daemon only when it's running: `None`
/// when nothing answers (nothing is started).
pub fn app_request_if_running(
    project: &str,
    request: &crate::far::Request,
) -> Option<Result<crate::far::Reply, ExecError>> {
    let mut client = connect_running()?;
    let body = match serde_json::to_value(request) {
        Ok(body) => body,
        Err(e) => return Some(Err(ExecError::Backend(e.to_string()))),
    };
    let req = shelbi_proto::control::AppRequest {
        request_id: 1,
        project: project.to_string(),
        body,
    };
    Some(
        client
            .app_request(&req)
            .map_err(map_client_err)
            .and_then(|body| serde_json::from_value(body).map_err(|e| ExecError::Backend(e.to_string()))),
    )
}

/// [`write_state`] over an already connected control client (a remote
/// window's, on its host's `control` service), handing `progress` the
/// daemon's lines for the write.
pub(crate) fn write_state_over_with_progress(
    client: &mut ControlClient,
    project: &str,
    write: StateWrite,
    progress: &mut dyn FnMut(&str),
) -> ExecOutcome {
    let req = StateWriteRequest {
        request_id: 1,
        project: project.to_string(),
        write,
    };
    client.write_state_with_progress(&req, progress).map_err(map_client_err)
}

/// Map an app [`Mutation`] to `(project, issue id, wire kind)`. The two
/// lifecycle variants have no issue-control-socket representation.
fn map_to_kind(m: &Mutation) -> Result<(String, String, MutationKind), ExecError> {
    Ok(match m {
        Mutation::MoveIssue {
            project,
            id,
            to_status,
        } => (
            project.clone(),
            id.clone(),
            MutationKind::Move {
                to: to_status.clone(),
                reason: Some("user:app".to_string()),
                skip_transition_actions: false,
            },
        ),
        Mutation::StartIssue { project, id } => (
            project.clone(),
            id.clone(),
            MutationKind::Start {
                workspace: None,
                branch: None,
                reason: Some("user:app:start".to_string()),
                force: false,
                take: false,
            },
        ),
        Mutation::AssignIssue {
            project,
            id,
            workspace,
        } => (
            project.clone(),
            id.clone(),
            MutationKind::Assign {
                to: workspace.clone(),
                force: false,
            },
        ),
        Mutation::ApproveReview { project, id } => {
            (project.clone(), id.clone(), MutationKind::Approve)
        }
        Mutation::RejectReview {
            project,
            id,
            reason,
        } => (
            project.clone(),
            id.clone(),
            MutationKind::Reject {
                reason: reason.clone(),
            },
        ),
        Mutation::EditIssue {
            project,
            id,
            title,
            body,
            workflow,
            expect_title,
            expect_body,
        } => (
            project.clone(),
            id.clone(),
            MutationKind::Edit(Box::new(EditSpec {
                title: title.clone(),
                body_replace: body.clone(),
                workflow: workflow.clone(),
                expect_title: expect_title.clone(),
                expect_body: expect_body.clone(),
                ..Default::default()
            })),
        ),
        Mutation::AddIssue {
            project,
            title,
            body,
            workflow,
            status,
            top,
            rule_ask,
        } => (
            project.clone(),
            String::new(),
            MutationKind::Add(Box::new(AddSpec {
                title: title.clone(),
                id: None,
                status: status.clone().unwrap_or_else(|| "backlog".to_string()),
                body: body.clone(),
                depends_on: Vec::new(),
                prefers_machine: None,
                workflow: workflow.clone(),
                branch: None,
                top: *top,
                tracked: None,
                reason: Some("user:app:add".to_string()),
                review_path: None,
                rule_ask: rule_ask.clone(),
            })),
        ),
        Mutation::PrioritizeIssue {
            project,
            id,
            position,
        } => (
            project.clone(),
            id.clone(),
            MutationKind::Prioritize {
                position: *position,
            },
        ),
        Mutation::DeleteIssue { project, id } => (project.clone(), id.clone(), MutationKind::Delete),
        Mutation::MoveIssueHome { project, id, to } => (project.clone(), id.clone(), MutationKind::MoveHome { to: *to, rule_ask: Default::default() }),
        Mutation::ToggleZen { .. } | Mutation::AddProject { .. } => {
            return Err(ExecError::Backend(
                "lifecycle mutation not handled by the daemon mutation executor".to_string(),
            ))
        }
    })
}

/// Run one of the daemon's mutations, `kind`, on issue `id` of `project`
/// (this machine's), expecting the issue at `expected`: for a caller that
/// builds the daemon's request itself (the remote API,
/// `shelbi_orchestrator::remote_api`). Answers the issue's state right after
/// and the issue it acted on (for an add, the id it created).
pub fn mutate_kind(
    project: &str,
    id: &str,
    expected: Option<ExpectedState>,
    kind: MutationKind,
) -> Result<shelbi_client::MutationDone, ExecError> {
    on_local_daemon(|client| {
        send_mutation_done(client, project, id, expected.clone(), kind.clone(), &mut |_, _| {})
    })
}

/// Ensure the daemon, connect, send the mutation, and map the result to an
/// [`ExecError`]. `Ok` carries the issue's post-change state, when reported.
fn route(
    project: &str,
    id: &str,
    expected: Option<ExpectedState>,
    kind: MutationKind,
    on_line: &mut dyn FnMut(Stream, &str),
) -> Result<Option<ExpectedState>, ExecError> {
    on_local_daemon(|client| send_mutation(client, project, id, expected.clone(), kind.clone(), on_line))
}

/// Run one request on this machine's daemon, started on demand. A daemon on its
/// way out refuses new work, so wait and send it to the one that replaces it.
fn on_local_daemon<T>(send: impl FnMut(&mut ControlClient) -> Result<T, ExecError>) -> Result<T, ExecError> {
    retry_through_drain(connect_local, send)
}

/// [`shelbi_client::retry_through_drain`] for a request with [`ExecError`]s: a
/// local or a remote project's daemon, by `connect`.
pub(crate) fn retry_through_drain<T>(
    connect: impl FnMut() -> Result<ControlClient, ExecError>,
    send: impl FnMut(&mut ControlClient) -> Result<T, ExecError>,
) -> Result<T, ExecError> {
    shelbi_client::retry_through_drain(shelbi_state::DAEMON_RESTART_WINDOW, connect, send, |e| {
        matches!(e, ExecError::ShuttingDown(_))
    })
}

/// This machine's daemon, started on demand, past the control hello.
fn connect_local() -> Result<ControlClient, ExecError> {
    shelbi_state::ensure_daemon_running().map_err(|e| ExecError::Backend(e.to_string()))?;
    let sock = shelbi_state::control_socket_path().map_err(|e| ExecError::Backend(e.to_string()))?;
    ControlClient::connect(&sock, shelbi_state::CLIENT_VERSION).map_err(|e| ExecError::Backend(e.to_string()))
}

/// This machine's daemon past the control hello, when it is running: `None`
/// when nothing answers its control socket (nothing is started).
pub(crate) fn connect_running() -> Option<ControlClient> {
    let sock = shelbi_state::control_socket_path().ok()?;
    ControlClient::connect(&sock, shelbi_state::CLIENT_VERSION).ok()
}

/// The out-of-date refusal for a request on `client`: `Some` when its
/// daemon runs another version than this client, which must relaunch first.
pub(crate) fn out_of_date(client: &ControlClient) -> Option<ExecError> {
    out_of_date_gate(&client.daemon_version, shelbi_state::CLIENT_VERSION)
}

/// [`execute_mutation_expecting`] over an already connected control client
/// (a remote window's, on its host's `control` service).
pub(crate) fn mutate_over(
    client: &mut ControlClient,
    mutation: &Mutation,
    expected: Option<ExpectedState>,
    on_line: &mut dyn FnMut(Stream, &str),
) -> Result<Option<ExpectedState>, ExecError> {
    let (project, id, kind) = map_to_kind(mutation)?;
    let expected = match &kind {
        MutationKind::Add(_) => None,
        _ => expected,
    };
    send_mutation(client, &project, &id, expected, kind, on_line)
}

/// Send one mutation on `client` and map the result to an [`ExecError`].
fn send_mutation(
    client: &mut ControlClient,
    project: &str,
    id: &str,
    expected: Option<ExpectedState>,
    kind: MutationKind,
    on_line: &mut dyn FnMut(Stream, &str),
) -> Result<Option<ExpectedState>, ExecError> {
    send_mutation_done(client, project, id, expected, kind, on_line).map(|done| done.state)
}

/// [`send_mutation`], answering everything the daemon's `Done` carries.
fn send_mutation_done(
    client: &mut ControlClient,
    project: &str,
    id: &str,
    expected: Option<ExpectedState>,
    kind: MutationKind,
    on_line: &mut dyn FnMut(Stream, &str),
) -> Result<shelbi_client::MutationDone, ExecError> {
    // Out-of-date gate (removing-tmux Phase 4f, "Versions and upgrades"): if the
    // daemon answered its hello with a different version than ours, this client
    // is out of date and must NOT send a mutation — it should re-exec / relaunch
    // first. Refusing here, after the hello but before the `Mutate` frame, is
    // what makes "an out-of-date client sends no mutations before it re-execs"
    // hold for the daemon-routed path.
    if let Some(err) = out_of_date_gate(&client.daemon_version, shelbi_state::CLIENT_VERSION) {
        return Err(err);
    }

    let req = MutationRequest {
        request_id: 1,
        project: project.to_string(),
        id: id.to_string(),
        expected,
        kind,
    };
    client.mutate_done(&req, on_line).map_err(map_client_err)
}

/// The out-of-date mutation gate: `Some(err)` when `daemon_version` differs
/// from `client_version`, so the caller refuses the mutation before sending it.
/// Pure so "an out-of-date client sends no mutations before it re-execs" is
/// unit-testable without a daemon.
fn out_of_date_gate(daemon_version: &str, client_version: &str) -> Option<ExecError> {
    if daemon_version == client_version {
        return None;
    }
    Some(ExecError::Backend(format!(
        "hub daemon is {daemon_version} but this client is {client_version} — \
         relaunch to continue; no change was made"
    )))
}

/// Issue `id`'s `(status, revision)` as `project`'s store has it now: what a
/// mutation sent without a client snapshot expects. Blocking (a store read).
pub fn read_expected(project: &str, id: &str) -> Option<ExpectedState> {
    let store = shelbi_state::issue_store_for(project).ok()?;
    let tf = store.get(id).ok()??;
    Some(ExpectedState {
        status: tf.task.column.as_str().to_string(),
        updated_at: tf.task.updated_at.to_rfc3339(),
    })
}

pub(crate) fn map_client_err(e: shelbi_client::ClientError) -> ExecError {
    use shelbi_proto::control::MutationError;
    match e {
        shelbi_client::ClientError::Mutation(MutationError::Stale { expected, actual }) => {
            ExecError::Conflict(format!(
                "you saw `{}` rev {}, it is now `{}` rev {}",
                expected.status, expected.updated_at, actual.status, actual.updated_at
            ))
        }
        shelbi_client::ClientError::Mutation(MutationError::NotFound { id }) => {
            ExecError::NotFound(id)
        }
        shelbi_client::ClientError::Mutation(e @ MutationError::ShuttingDown) => {
            ExecError::ShuttingDown(e.to_string())
        }
        other => ExecError::Backend(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_of_date_gate_refuses_a_version_mismatch_and_allows_a_match() {
        // AC7: an out-of-date client sends no mutations before it re-execs. A
        // version mismatch yields a refusal (returned before the Mutate frame),
        // while a matching version lets the mutation through.
        assert!(out_of_date_gate("0.9.0", "0.9.0").is_none(), "a match sends");
        let err = out_of_date_gate("0.10.0", "0.9.0").expect("a mismatch refuses");
        match err {
            ExecError::Backend(msg) => {
                assert!(msg.contains("0.10.0") && msg.contains("0.9.0"), "msg: {msg}");
                assert!(msg.contains("no change was made"), "msg names the no-op: {msg}");
            }
            other => panic!("expected a Backend refusal, got {other:?}"),
        }
    }
}
