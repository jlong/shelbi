//! [`move_issue_with`] against a stub store and a stub [`TransitionRunner`]:
//! no git, no `gh`. Both stubs append to one shared call log, so a test can
//! assert not just *that* an action ran but where it ran relative to the
//! status write — the property the gated merge exists for.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use shelbi_core::Issue;
use shelbi_state::issue_store::{
    Cursor, IssueChange, IssueComment, IssueFields, NewIssue, PrioMove, StatusMove,
};

use super::super::tests::{bare_project, bare_task};
use super::*;
use crate::test_lock;

/// `bare_project()`'s name — the project the fixture home holds.
const PROJECT: &str = "fixture";

/// The workflow every test issue runs under: a `review -> done` accept edge
/// with a pre-merge prefix, the merge, and a post-merge cleanup action, plus
/// an `in-progress -> review` edge that declares no merge.
const WORKFLOW: &str = r#"name: mergewf
statuses:
  - { id: backlog,     owner: user                       }
  - { id: todo,        owner: agent, agent: orchestrator  }
  - { id: in-progress, owner: agent, agent: developer     }
  - { id: review,      owner: user                        }
  - { id: done,        owner: user                        }
  - { id: canceled,    owner: user                        }
transitions:
  - { from: in-progress, to: review, actions: [push_branch, open_pr] }
  - { from: review, to: done, actions: [push_branch, merge, delete_branch] }
  - { from: review, to: canceled, actions: [close_pr, delete_branch] }
  - { from: todo, to: canceled, run: [./note.sh], actions: [delete_branch] }
"#;

/// Approve, then deploy: an accept edge that runs a command and doesn't merge.
const DEPLOY_WORKFLOW: &str = r#"name: deploywf
statuses:
  - { id: todo,        owner: agent, agent: orchestrator  }
  - { id: in-progress, owner: agent, agent: developer     }
  - { id: review,      owner: user                        }
  - { id: done,        owner: user                        }
transitions:
  - { from: review, to: done, run: [./deploy.sh] }
"#;

type CallLog = Arc<Mutex<Vec<String>>>;

/// An isolated `SHELBI_HOME` holding the fixture project and its workflow —
/// the config `move_issue_with` reads through `shelbi_state`. The issue itself
/// lives only in the [`StubStore`].
struct Fixture {
    home: PathBuf,
    log: CallLog,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let lock = test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-move-issue-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        shelbi_state::save_project(&bare_project()).unwrap();
        let wf_dir = shelbi_state::workflows_dir(PROJECT).unwrap();
        std::fs::create_dir_all(&wf_dir).unwrap();
        std::fs::write(wf_dir.join("mergewf.yaml"), WORKFLOW).unwrap();
        std::fs::write(wf_dir.join("deploywf.yaml"), DEPLOY_WORKFLOW).unwrap();
        Self {
            home,
            log: CallLog::default(),
            _lock: lock,
        }
    }

    fn store(&self, column: Column) -> StubStore {
        let mut task = bare_task("t");
        task.column = column;
        task.workflow = Some("mergewf".into());
        StubStore {
            issue: Mutex::new(task),
            log: self.log.clone(),
        }
    }

    /// Like [`Self::store`] but with the task assigned to a workspace — the
    /// state a worker's card is in when it crosses active→handoff.
    fn store_assigned(&self, column: Column, workspace: &str) -> StubStore {
        let mut task = bare_task("t");
        task.column = column;
        task.workflow = Some("mergewf".into());
        task.assigned_to = Some(workspace.into());
        StubStore {
            issue: Mutex::new(task),
            log: self.log.clone(),
        }
    }

    /// The deploy workflow's task, assigned to `alpha`, in `column`.
    fn deploy_store(&self, column: Column) -> StubStore {
        let store = self.store_assigned(column, "alpha");
        store.issue.lock().unwrap().workflow = Some("deploywf".into());
        store
    }

    fn runner(&self) -> StubRunner {
        StubRunner {
            log: self.log.clone(),
            fail: None,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    /// The lines written to `events.log` (empty when it was never created).
    fn events(&self) -> Vec<String> {
        std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .map(|s| s.lines().map(String::from).collect())
            .unwrap_or_default()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

/// A one-issue in-memory board. Only the two calls a move makes are live;
/// anything else is a test bug.
struct StubStore {
    issue: Mutex<Issue>,
    log: CallLog,
}

impl StubStore {
    fn column(&self) -> Column {
        self.issue.lock().unwrap().column.clone()
    }
}

impl IssueStore for StubStore {
    fn get(&self, id: &str) -> Result<Option<IssueFile>> {
        let issue = self.issue.lock().unwrap();
        Ok((issue.id == id).then(|| IssueFile {
            task: issue.clone(),
            body: "body".into(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }))
    }
    fn move_status(&self, id: &str, to: &Column, reason: &str) -> Result<Option<StatusMove>> {
        self.log
            .lock()
            .unwrap()
            .push(format!("move_status {id} -> {} reason={reason}", to.as_str()));
        let mut issue = self.issue.lock().unwrap();
        if issue.column == *to {
            return Ok(None);
        }
        let from = std::mem::replace(&mut issue.column, to.clone());
        Ok(Some(StatusMove {
            from,
            to: to.clone(),
            workflow: issue.workflow_or_default().to_string(),
        }))
    }

    fn list(&self) -> Result<Vec<IssueFile>> {
        unreachable!()
    }
    fn list_in_status(&self, _status: &Column) -> Result<Vec<IssueFile>> {
        unreachable!()
    }
    fn add(&self, _spec: NewIssue) -> Result<Issue> {
        unreachable!()
    }
    fn set_priority(&self, _id: &str, _pos: PrioMove) -> Result<()> {
        unreachable!()
    }
    fn set_fields(&self, _id: &str, _fields: IssueFields) -> Result<()> {
        unreachable!()
    }
    fn cancel(&self, _id: &str, _reason: &str) -> Result<Option<StatusMove>> {
        unreachable!()
    }
    fn move_status_and_unassign(
        &self,
        _id: &str,
        _to: &Column,
        _reason: &str,
    ) -> Result<Option<StatusMove>> {
        unreachable!()
    }
    fn delete(&self, _id: &str) -> Result<()> {
        unreachable!()
    }
    fn renumber(&self, _status: &Column) -> Result<()> {
        unreachable!()
    }
    fn park_review(&self, _id: &str) -> Result<Option<String>> {
        unreachable!()
    }
    fn clear_parked(&self, _id: &str) -> Result<()> {
        unreachable!()
    }
    fn reject_review(
        &self,
        _id: &str,
        _ready: &Column,
        _reason: &str,
        _date: &str,
    ) -> Result<Option<StatusMove>> {
        unreachable!()
    }
    fn poll_changes(&self, _since: &Cursor) -> Result<(Vec<IssueChange>, Cursor)> {
        unreachable!()
    }
    fn list_comments(&self, _id: &str) -> Result<Vec<IssueComment>> {
        unreachable!()
    }
    fn add_comment(&self, _id: &str, _body: &str) -> Result<IssueComment> {
        unreachable!()
    }
}

/// Records each transition call instead of touching git. `fail` names the one
/// call (`cut_branch` / `gated_merge` / `remaining_actions`) that errors.
struct StubRunner {
    log: CallLog,
    fail: Option<&'static str>,
}

impl StubRunner {
    fn failing(mut self, call: &'static str) -> Self {
        self.fail = Some(call);
        self
    }

    fn record(&self, call: &'static str, line: String) -> Result<()> {
        self.log.lock().unwrap().push(line);
        match self.fail {
            Some(f) if f == call => Err(Error::Other(format!("{call} exploded"))),
            _ => Ok(()),
        }
    }
}

impl TransitionRunner for StubRunner {
    fn cut_branch(&self, _project: &Project, task_id: &str) -> Result<()> {
        self.record("cut_branch", format!("cut_branch {task_id}"))
    }

    fn gated_merge(
        &self,
        edge: &TransitionEdge<'_>,
        workspace_label: &str,
    ) -> Result<Option<GatedMerge>> {
        self.record(
            "gated_merge",
            format!(
                "gated_merge {} {} -> {} workspace={workspace_label}",
                edge.issue.task.id, edge.from, edge.to
            ),
        )?;
        // What the live gate reports: the pre-merge prefix plus `merge`.
        let actions = edge.workflow.actions_for_transition(edge.from, edge.to);
        let merge_pos = actions
            .iter()
            .position(|a| *a == TransitionAction::Merge)
            .expect("gated_merge is only called for a merge edge");
        Ok(Some(GatedMerge {
            detail: "pr:42:abc123".into(),
            ran: actions[..=merge_pos].to_vec(),
        }))
    }

    fn remaining_actions(
        &self,
        edge: &TransitionEdge<'_>,
        skip: &[TransitionAction],
    ) -> Result<Vec<ActionOutcome>> {
        let remaining: Vec<String> = edge
            .workflow
            .actions_for_transition(edge.from, edge.to)
            .iter()
            .filter(|a| !skip.contains(a))
            .map(|a| a.to_string())
            .collect();
        self.record(
            "remaining_actions",
            format!(
                "remaining_actions {} {} -> {} run=[{}]",
                edge.issue.task.id,
                edge.from,
                edge.to,
                remaining.join(", ")
            ),
        )?;
        Ok(Vec::new())
    }

    fn edge_commands(&self, edge: &TransitionEdge<'_>) -> Result<()> {
        self.record(
            "edge_commands",
            format!("edge_commands {} {} -> {}", edge.issue.task.id, edge.from, edge.to),
        )
    }

    fn terminal_actions(&self, edge: &TransitionEdge<'_>) -> Result<Vec<ActionOutcome>> {
        let actions: Vec<String> = edge
            .workflow
            .actions_for_transition(edge.from, edge.to)
            .iter()
            .map(|a| a.to_string())
            .collect();
        self.record(
            "terminal_actions",
            format!(
                "terminal_actions {} {} -> {} run=[{}]",
                edge.issue.task.id,
                edge.from,
                edge.to,
                actions.join(", ")
            ),
        )?;
        Ok(Vec::new())
    }

    fn publish_branch(&self, edge: &TransitionEdge<'_>) -> Result<()> {
        self.record("publish_branch", format!("publish_branch {}", edge.issue.task.id))
    }

    fn detach_worktree_on_handoff(&self, _project_name: &str, task: &Issue) {
        self.log
            .lock()
            .unwrap()
            .push(format!("detach_worktree_on_handoff {}", task.id));
    }
}

/// How `shelbi issue move` calls in.
fn cli_request(to: &str) -> MoveRequest<'_> {
    MoveRequest {
        project: PROJECT,
        id: "t",
        to,
        reason: "user:cli",
        workspace_fallback: "cli",
        skip_transition_actions: false,
    }
}

/// How the TUI board's background persistence chain calls in.
fn board_request(to: &str) -> MoveRequest<'_> {
    MoveRequest {
        project: PROJECT,
        id: "t",
        to,
        reason: "user:tui",
        workspace_fallback: "board",
        skip_transition_actions: false,
    }
}

fn no_warnings(w: MoveWarning) {
    panic!("unexpected warning: {w}");
}

#[test]
fn accept_edge_merges_before_the_status_write_then_deletes_the_branch() {
    // The headline: a card dragged `review -> done` on the board runs the
    // edge's gated merge BEFORE the status is written, and the edge's
    // remaining action (`delete_branch`) after it.
    let fx = Fixture::new("accept");
    let store = fx.store(Column::review());

    let outcome =
        move_issue_with(&store, &fx.runner(), &board_request("done"), &mut no_warnings).unwrap();

    assert_eq!(
        fx.calls(),
        vec![
            "gated_merge t review -> done workspace=board",
            "move_status t -> done reason=user:tui",
            "remaining_actions t review -> done run=[delete_branch]",
        ],
    );
    assert_eq!(outcome.column, Column::done());
    assert!(outcome.moved);
    assert_eq!(
        outcome.merge.map(|gm| gm.detail).as_deref(),
        Some("pr:42:abc123"),
        "the merge result is handed back for the caller to report",
    );
    assert_eq!(store.column(), Column::done());
    let events = fx.events();
    assert_eq!(events.len(), 1, "events: {events:?}");
    assert!(events[0].contains(" review -> done "), "line: {}", events[0]);
    assert!(events[0].contains(" reason=user:tui "), "line: {}", events[0]);
}

#[test]
fn leaving_or_reentering_handoff_ends_the_tasks_zen_flow() {
    use shelbi_state::zen_flow::{self, ZenFlowPhase, ZenFlowRecord};

    let fx = Fixture::new("zen-flow");
    let record = ZenFlowRecord {
        task_id: "t".into(),
        repository: "github.com/example/repo".into(),
        repository_id: "R_1".into(),
        base_branch: "main".into(),
        base_sha: "base".into(),
        integration_sha: Some("integration".into()),
        integration_tree: None,
        head_sha: "head".into(),
        published_head_sha: "head".into(),
        phase: ZenFlowPhase::CiGreen { pr: 7 },
    };
    zen_flow::save(PROJECT, &record).unwrap();

    // Bounced back to work: what the probe pinned no longer describes the task.
    let store = fx.store(Column::review());
    move_issue_with(&store, &fx.runner(), &board_request("todo"), &mut no_warnings).unwrap();
    assert_eq!(zen_flow::load(PROJECT, "t").unwrap(), None);

    // A record that outlived a bounce some other way (`app-icon`: a review
    // reject) pinned an earlier version, so arriving in review drops it too.
    zen_flow::save(PROJECT, &record).unwrap();
    let store = fx.store(Column::in_progress());
    move_issue_with(&store, &fx.runner(), &board_request("review"), &mut no_warnings).unwrap();
    assert_eq!(zen_flow::load(PROJECT, "t").unwrap(), None);
}

#[test]
fn board_and_cli_moves_run_the_same_transition_actions() {
    // Same edge, driven the way each surface drives it. Apart from the
    // caller's own labels (`reason=`, the merge event's fallback `workspace=`)
    // the calls are identical, in the same order.
    fn normalized(calls: Vec<String>) -> Vec<String> {
        calls
            .into_iter()
            .map(|c| {
                c.replace("user:cli", "<reason>")
                    .replace("user:tui", "<reason>")
                    .replace("workspace=cli", "workspace=<fallback>")
                    .replace("workspace=board", "workspace=<fallback>")
            })
            .collect()
    }

    let cli = {
        let fx = Fixture::new("same-cli");
        let store = fx.store(Column::review());
        move_issue_with(&store, &fx.runner(), &cli_request("done"), &mut no_warnings).unwrap();
        fx.calls()
    };
    let board = {
        let fx = Fixture::new("same-board");
        let store = fx.store(Column::review());
        move_issue_with(&store, &fx.runner(), &board_request("done"), &mut no_warnings).unwrap();
        fx.calls()
    };

    assert_eq!(cli.len(), 3, "calls: {cli:?}");
    assert_eq!(normalized(cli), normalized(board));
}

#[test]
fn failed_gated_merge_leaves_the_issue_where_it_was() {
    let fx = Fixture::new("merge-fails");
    let store = fx.store(Column::review());
    let runner = fx.runner().failing("gated_merge");

    let err = move_issue_with(&store, &runner, &board_request("done"), &mut no_warnings)
        .unwrap_err();

    // The gate ran and nothing after it did: no status write, no cleanup.
    assert_eq!(fx.calls(), vec!["gated_merge t review -> done workspace=board"]);
    assert_eq!(store.column(), Column::review());
    assert!(fx.events().is_empty(), "no move event for a move that didn't happen");
    assert!(matches!(err, MoveError::Merge { .. }), "err: {err:?}");
    assert_eq!(
        err.to_string(),
        "merge for `t` failed; leaving it in `review` \
         (NOT advancing to `done`): gated_merge exploded",
    );
}

#[test]
fn failed_post_merge_cleanup_warns_but_the_move_stands() {
    let fx = Fixture::new("cleanup-fails");
    let store = fx.store(Column::review());
    let runner = fx.runner().failing("remaining_actions");

    let mut warnings = Vec::new();
    let outcome = move_issue_with(&store, &runner, &cli_request("done"), &mut |w| {
        warnings.push(w.to_string())
    })
    .unwrap();

    assert!(outcome.moved);
    assert_eq!(store.column(), Column::done());
    assert_eq!(
        warnings,
        vec![
            "post-merge cleanup for `t` failed (merge already landed): \
             remaining_actions exploded"
        ],
    );
}

#[test]
fn skip_transition_actions_crosses_a_merge_edge_without_the_runner() {
    let fx = Fixture::new("skip");
    let store = fx.store(Column::review());
    let req = MoveRequest {
        skip_transition_actions: true,
        ..cli_request("done")
    };

    let outcome = move_issue_with(&store, &fx.runner(), &req, &mut no_warnings).unwrap();

    assert_eq!(fx.calls(), vec!["move_status t -> done reason=user:cli"]);
    assert_eq!(outcome.merge, None);
    let events = fx.events();
    assert_eq!(events.len(), 1, "events: {events:?}");
    assert!(events[0].ends_with(" actions=skipped"), "line: {}", events[0]);
}

#[test]
fn edge_without_a_merge_fires_no_actions_from_either_surface() {
    // Pins `shelbi issue move`'s existing contract, now shared by the board: a
    // hand move only runs the actions of an edge that declares `merge`. The
    // `push_branch` / `open_pr` of `in-progress -> review` belong to the
    // poller's ready-marker handoff, not to a hand move.
    for req in [cli_request("review"), board_request("review")] {
        let fx = Fixture::new("no-merge");
        let store = fx.store(Column::in_progress());

        let outcome = move_issue_with(&store, &fx.runner(), &req, &mut no_warnings).unwrap();

        assert_eq!(
            fx.calls(),
            vec![format!("move_status t -> review reason={}", req.reason)],
        );
        assert_eq!(outcome.merge, None);
        assert_eq!(store.column(), Column::review());
    }
}

#[test]
fn cancel_runs_the_whole_edge_after_the_status_write() {
    // A cancel edge doesn't merge, but it lands the card in an archived
    // status, so its `close_pr` and `delete_branch` run, after the move.
    for req in [cli_request("canceled"), board_request("canceled")] {
        let fx = Fixture::new("cancel");
        let store = fx.store_assigned(Column::review(), "alpha");

        let outcome = move_issue_with(&store, &fx.runner(), &req, &mut no_warnings).unwrap();

        assert_eq!(
            fx.calls(),
            vec![
                format!("move_status t -> canceled reason={}", req.reason),
                "terminal_actions t review -> canceled run=[close_pr, delete_branch]".to_string(),
            ],
        );
        assert!(outcome.moved);
        assert_eq!(outcome.merge, None);
    }
}

#[test]
fn a_run_only_accept_edge_runs_its_commands_before_the_status_write() {
    // Approve, then deploy: the `run:` gates the move, and with no git
    // actions on the edge there's nothing to run after it.
    let fx = Fixture::new("deploy");
    let store = fx.deploy_store(Column::review());

    move_issue_with(&store, &fx.runner(), &board_request("done"), &mut no_warnings).unwrap();

    assert_eq!(
        fx.calls(),
        vec![
            "edge_commands t review -> done",
            "move_status t -> done reason=user:tui",
        ],
    );
    assert_eq!(store.column(), Column::done());
}

#[test]
fn a_terminal_edge_runs_commands_first_and_git_actions_last() {
    let fx = Fixture::new("commands-and-actions");
    let store = fx.store(Column::todo());

    move_issue_with(&store, &fx.runner(), &cli_request("canceled"), &mut no_warnings).unwrap();

    assert_eq!(
        fx.calls(),
        vec![
            "edge_commands t todo -> canceled",
            "move_status t -> canceled reason=user:cli",
            "terminal_actions t todo -> canceled run=[delete_branch]",
        ],
    );
}

#[test]
fn a_failed_terminal_edge_command_leaves_the_card_in_place() {
    for req in [cli_request("done"), board_request("done")] {
        let fx = Fixture::new("deploy-fails");
        let store = fx.deploy_store(Column::review());
        let runner = fx.runner().failing("edge_commands");

        let err = move_issue_with(&store, &runner, &req, &mut no_warnings).unwrap_err();

        assert!(matches!(err, MoveError::Run { .. }), "err: {err:?}");
        assert_eq!(
            err.to_string(),
            "`t` stays in `review`: the `review -> done` edge's command failed: \
             edge_commands exploded. To move it without running the edge, add \
             --skip-transition-actions",
        );
        assert_eq!(fx.calls(), vec!["edge_commands t review -> done"]);
        assert_eq!(store.column(), Column::review());
        assert!(fx.events().is_empty(), "no move event for a move that didn't happen");
    }
}

#[test]
fn a_failed_terminal_edge_action_warns_but_the_move_stands() {
    let fx = Fixture::new("cancel-cleanup-fails");
    let store = fx.store(Column::review());
    let runner = fx.runner().failing("terminal_actions");

    let mut warnings = Vec::new();
    let outcome = move_issue_with(&store, &runner, &cli_request("canceled"), &mut |w| {
        warnings.push(w.to_string())
    })
    .unwrap();

    assert!(outcome.moved);
    assert_eq!(store.column(), Column::from_status_id("canceled"));
    assert_eq!(
        warnings,
        vec!["`t` moved to `canceled`, but the edge's cleanup failed: terminal_actions exploded"],
    );
}

#[test]
fn skip_transition_actions_cancels_without_running_the_edge() {
    let fx = Fixture::new("cancel-skip");
    let store = fx.store(Column::todo());
    let req = MoveRequest {
        skip_transition_actions: true,
        ..cli_request("canceled")
    };

    move_issue_with(&store, &fx.runner(), &req, &mut no_warnings).unwrap();

    assert_eq!(fx.calls(), vec!["move_status t -> canceled reason=user:cli"]);
}

#[test]
fn a_move_into_a_terminal_status_along_an_undeclared_edge_runs_nothing() {
    let fx = Fixture::new("cancel-undeclared");
    let store = fx.store(Column::in_progress());

    move_issue_with(&store, &fx.runner(), &cli_request("canceled"), &mut no_warnings).unwrap();

    assert_eq!(fx.calls(), vec!["move_status t -> canceled reason=user:cli"]);
}

#[test]
fn move_into_in_progress_cuts_the_branch_before_the_status_write() {
    let fx = Fixture::new("cut");
    let store = fx.store(Column::todo());

    move_issue_with(&store, &fx.runner(), &board_request("in-progress"), &mut no_warnings)
        .unwrap();

    assert_eq!(
        fx.calls(),
        vec!["cut_branch t", "move_status t -> in-progress reason=user:tui"],
    );
}

#[test]
fn failed_branch_cut_aborts_the_move() {
    let fx = Fixture::new("cut-fails");
    let store = fx.store(Column::todo());
    let runner = fx.runner().failing("cut_branch");

    // `in_progress` is the CLI's friendly spelling of `in-progress`.
    let err = move_issue_with(&store, &runner, &cli_request("in_progress"), &mut no_warnings)
        .unwrap_err();

    assert!(matches!(err, MoveError::BranchCut(_)), "err: {err:?}");
    assert_eq!(fx.calls(), vec!["cut_branch t"]);
    assert_eq!(store.column(), Column::todo());
}

#[test]
fn undeclared_target_errors_before_any_side_effect() {
    let fx = Fixture::new("undeclared");
    let store = fx.store(Column::review());

    let err = move_issue_with(&store, &fx.runner(), &cli_request("qa"), &mut no_warnings)
        .unwrap_err();

    assert_eq!(
        err.to_string(),
        "`qa` is not a status in workflow `mergewf` \
         (valid: backlog, todo, in-progress, review, done, canceled)",
    );
    assert!(fx.calls().is_empty(), "calls: {:?}", fx.calls());
}

#[test]
fn move_to_the_current_status_is_a_quiet_no_op() {
    let fx = Fixture::new("noop");
    let store = fx.store(Column::done());

    let outcome =
        move_issue_with(&store, &fx.runner(), &cli_request("done"), &mut no_warnings).unwrap();

    assert!(!outcome.moved);
    assert_eq!(fx.calls(), vec!["move_status t -> done reason=user:cli"]);
    assert!(fx.events().is_empty());
}

#[test]
fn active_to_handoff_move_of_an_assigned_card_publishes_then_detaches() {
    // The headline for the non-marker handoff: an `in-progress -> review` hand
    // move (the shape of `shelbi issue move <id> --to review`, incl. the
    // orchestrator's heartbeat recovery) of an *assigned* card releases the
    // worker's worktree from the task branch, after the status write — so a
    // later `shelbi zen probe` isn't refused by the still-held branch. The
    // branch goes to origin first, while the move can still be refused.
    for req in [cli_request("review"), board_request("review")] {
        let fx = Fixture::new("handoff-detach");
        let store = fx.store_assigned(Column::in_progress(), "alpha");

        move_issue_with(&store, &fx.runner(), &req, &mut no_warnings).unwrap();

        assert_eq!(
            fx.calls(),
            vec![
                "publish_branch t".to_string(),
                format!("move_status t -> review reason={}", req.reason),
                "detach_worktree_on_handoff t".to_string(),
            ],
            "detach must run, and only after the status write",
        );
    }
}

#[test]
fn a_handoff_whose_branch_cannot_be_pushed_is_refused() {
    for req in [cli_request("review"), board_request("review")] {
        let fx = Fixture::new("handoff-push-fails");
        let store = fx.store_assigned(Column::in_progress(), "alpha");
        let runner = fx.runner().failing("publish_branch");

        let err = move_issue_with(&store, &runner, &req, &mut no_warnings).unwrap_err();

        assert_eq!(
            err.to_string(),
            "`t` stays in `in-progress`: publish_branch exploded. To move it without pushing, \
             add --skip-transition-actions",
        );
        assert_eq!(fx.calls(), vec!["publish_branch t"]);
        assert_eq!(store.column(), Column::in_progress());
        assert!(fx.events().is_empty());
    }
}

#[test]
fn a_handoff_that_skips_its_actions_pushes_nothing() {
    let fx = Fixture::new("handoff-skip");
    let store = fx.store_assigned(Column::in_progress(), "alpha");
    let req = MoveRequest { skip_transition_actions: true, ..cli_request("review") };

    move_issue_with(&store, &fx.runner(), &req, &mut no_warnings).unwrap();

    assert_eq!(
        fx.calls(),
        vec!["move_status t -> review reason=user:cli", "detach_worktree_on_handoff t"],
    );
}

#[test]
fn active_to_handoff_move_of_an_unassigned_card_detaches_nothing() {
    // No assigned workspace means no worktree holds the branch, so the
    // non-marker handoff has nothing to release — the detach seam is never
    // called (this is what keeps `edge_without_a_merge_*` a pure status move).
    let fx = Fixture::new("handoff-unassigned");
    let store = fx.store(Column::in_progress());

    move_issue_with(&store, &fx.runner(), &cli_request("review"), &mut no_warnings).unwrap();

    assert_eq!(
        fx.calls(),
        vec!["move_status t -> review reason=user:cli"],
        "an unassigned card's handoff must not reach the detach seam",
    );
}

#[test]
fn non_handoff_move_of_an_assigned_card_detaches_nothing() {
    // The detach is gated on the active→handoff *edge*, not merely on a moved,
    // assigned card: a `review -> done` accept of an assigned card crosses
    // handoff→done and must NOT re-detach (the ready-marker handoff already
    // freed it; the accept edge only merges + deletes the branch).
    let fx = Fixture::new("handoff-wrong-edge");
    let store = fx.store_assigned(Column::review(), "alpha");

    move_issue_with(&store, &fx.runner(), &board_request("done"), &mut no_warnings).unwrap();

    assert!(
        !fx.calls()
            .iter()
            .any(|c| c.starts_with("detach_worktree_on_handoff")),
        "a handoff→done accept must not reach the detach seam: {:?}",
        fx.calls(),
    );
}

/// The fixture task, saved at `column` on the project's real filesystem board,
/// so a test can run a real move and read it back through the real Zen scan.
fn real_board(column: Column) -> Box<dyn IssueStore> {
    let store = shelbi_state::issue_store_for(PROJECT).unwrap();
    let mut issue = NewIssue::new("t", "t", column, "body");
    issue.workflow = Some("mergewf".into());
    store.add(issue).unwrap();
    store
}

fn zen_scan() -> Vec<String> {
    crate::zen::mechanically_eligible(&bare_project()).unwrap()
}

fn request_with_reason<'a>(to: &'a str, reason: &'a str) -> MoveRequest<'a> {
    MoveRequest {
        project: PROJECT,
        id: "t",
        to,
        reason,
        workspace_fallback: "cli",
        skip_transition_actions: false,
    }
}

#[test]
fn a_board_demotion_keeps_zen_off_the_card_past_log_rotation_until_re_promoted() {
    let fx = Fixture::new("demotion");
    let store = real_board(Column::todo());
    let runner = fx.runner();

    // The user drags the card back. The real event line carries `workflow=`
    // between the id and the transition: the shape that used to defeat the latch.
    move_issue_with(store.as_ref(), &runner, &board_request("backlog"), &mut no_warnings).unwrap();
    let events = fx.events();
    assert!(
        events
            .iter()
            .any(|l| l.contains(" task=t workflow=mergewf todo -> backlog reason=user:tui ")),
        "{events:?}"
    );
    assert!(zen_scan().is_empty(), "a demoted card must not be eligible");

    // Rotation drops the line, and the demotion outlives it.
    std::fs::remove_file(shelbi_state::events_log_path().unwrap()).unwrap();
    assert!(zen_scan().is_empty(), "the demotion must survive rotation");

    // Re-promoting by hand clears it. A later non-user return to the backlog
    // (Zen's own rollback) leaves the card eligible again.
    move_issue_with(store.as_ref(), &runner, &board_request("todo"), &mut no_warnings).unwrap();
    move_issue_with(
        store.as_ref(),
        &runner,
        &request_with_reason("backlog", "zen:rollback"),
        &mut no_warnings,
    )
    .unwrap();
    assert_eq!(zen_scan(), ["t"]);
}

#[test]
fn a_demotion_from_the_desktop_or_cli_also_stops_zen() {
    // `user:app` is what the desktop's daemon mutation sends; `user:cli` is the
    // default for `shelbi issue move`.
    for reason in ["user:app", "user:cli"] {
        let fx = Fixture::new("demotion-sources");
        let store = real_board(Column::todo());
        move_issue_with(
            store.as_ref(),
            &fx.runner(),
            &request_with_reason("backlog", reason),
            &mut no_warnings,
        )
        .unwrap();
        assert!(zen_scan().is_empty(), "{reason} should demote");
    }
}

#[test]
fn zen_moving_a_card_does_not_lift_the_users_demotion() {
    let fx = Fixture::new("demotion-zen");
    let store = real_board(Column::todo());
    let runner = fx.runner();
    move_issue_with(store.as_ref(), &runner, &board_request("backlog"), &mut no_warnings).unwrap();
    for (to, reason) in [
        ("todo", "orchestrator:zen-promote category=1"),
        ("backlog", "zen:rollback"),
    ] {
        move_issue_with(
            store.as_ref(),
            &runner,
            &request_with_reason(to, reason),
            &mut no_warnings,
        )
        .unwrap();
    }
    assert!(zen_scan().is_empty());
}
