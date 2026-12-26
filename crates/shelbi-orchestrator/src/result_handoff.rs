//! The hub's half of an issue that hands off a written result instead of
//! commits (`Plans/standalone-project-workflows.md` §2).
//!
//! A worker on a result workflow ([`Workflow::produces_no_branch`]) writes
//! `.shelbi/result.md` ([`shelbi_core::RESULT_WORKTREE_PATH`]) in its
//! workspace, then the ready marker. At handoff the poller:
//!
//! 1. reads the file ([`check_result_handoff`]). A workflow that *says*
//!    `produces: result` refuses a handoff with no result (`no-result`), an
//!    unreadable one or one that isn't an ordinary file of a sensible size
//!    (`invalid-result`), or a workspace with changed files or commits
//!    (`unexpected-changes`): once per reason, with a message to the worker,
//!    deleting nothing. A workflow that only reads as one is never refused;
//! 2. saves it in the hub's state ([`save_handoff_result`]), one file per round;
//! 3. posts it as a comment when the issue lives in a tracker
//!    ([`post_result_comment`]). A failed post is retried later, less and less
//!    often ([`retry_pending_result_comments`]), given up on after
//!    [`shelbi_state::results::MAX_COMMENT_TRIES`], and never blocks the handoff;
//! 4. moves the card, then removes the worktree's copy
//!    ([`clear_worktree_result`]) so a bounced round starts without one.
//!
//! Every read and write of the workspace goes through the machine's host, so
//! the same path works on a remote machine over SSH.

use std::path::Path;

use chrono::{DateTime, Utc};
use shelbi_core::{Host, IssueResult, Machine, Produces, Project, Workflow, WorkspaceSpec};

use crate::worktree_file::{self, NotTaken, WorktreeFile};

/// What a workspace's `.shelbi/result.md` holds for a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorktreeResult {
    /// No file, or one left by another task.
    Missing,
    /// A file that doesn't parse, and why.
    Invalid(String),
    /// Something the hub doesn't take a result from, such as a link.
    NotTaken(NotTaken),
    Found(IssueResult),
    /// The machine couldn't be asked.
    Unreadable,
}

/// Read `worktree`'s result for `task_id`. The file counts only when the
/// worktree's handoff stamp names this task (the stamp dispatch writes, see
/// `git::claim_worktree_pr_body`), so a result another task left behind is
/// never handed off as this one's.
pub(crate) fn read_worktree_result(host: &Host, worktree: &Path, task_id: &str) -> WorktreeResult {
    match worktree_file::read_for_task(host, worktree, &worktree_file::RESULT, task_id) {
        WorktreeFile::Missing => WorktreeResult::Missing,
        WorktreeFile::Unreadable(_) => WorktreeResult::Unreadable,
        WorktreeFile::Refused(why) => WorktreeResult::NotTaken(why),
        WorktreeFile::Found(text) => match IssueResult::parse(&text) {
            Ok(r) => WorktreeResult::Found(r),
            Err(why) => WorktreeResult::Invalid(why),
        },
    }
}

/// Tell the worker its result wasn't taken by a handoff that goes ahead without
/// one. Where a result is required, the refusal says it instead.
fn tell_result_not_taken(host: &Host, worktree: &Path, task_id: &str, why: &NotTaken) {
    let and_so = "The handoff went ahead without a result. If it should have one, fix the file and tell the \
                  orchestrator.";
    worktree_file::tell_worker_once(host, worktree, &worktree_file::RESULT, task_id, why, and_so);
}

/// Remove the worktree's result once the hub has it. Best-effort.
pub(crate) fn clear_worktree_result(host: &Host, worktree: &Path) {
    let wt = worktree.to_string_lossy().into_owned();
    if let Err(e) = crate::git::run_in_dir(host, &wt, &["rm", "-f", shelbi_core::RESULT_WORKTREE_PATH]) {
        tracing::warn!(worktree = %wt, error = %e, "removing the worktree result failed");
    }
}

/// Whether a ready handoff may go ahead, and with which result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResultCheck {
    /// Go ahead. `Some` carries the result to save; `None` is a workflow
    /// that hands off changes, or a result workflow by inference whose worker
    /// wrote none.
    Proceed(Option<IssueResult>),
    /// Leave the card and the marker for the next tick: refused (the worker
    /// was told) or the workspace couldn't be read.
    Hold,
}

/// A handoff refusal: its `reason=` token and what the worker is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub reason: &'static str,
    /// Which of the reason's kinds it is, where the worker is told about each.
    pub kind: Option<&'static str>,
    pub message: String,
}

/// Decide a result workflow's handoff from what its workspace holds
/// (`read`) and what it changed (`changes`, asked only when needed). Pure, so
/// the rules are testable without a workspace.
pub(crate) fn decide_result_handoff(
    workflow: &Workflow,
    read: WorktreeResult,
    changes: impl FnOnce() -> Option<crate::workspace::ResultHandoffChanges>,
) -> std::result::Result<Option<IssueResult>, Option<Refusal>> {
    if !workflow.produces_no_branch() {
        return Ok(None);
    }
    let declared = workflow.produces == Some(Produces::Result);
    let found = match read {
        WorktreeResult::Unreadable => return Err(None),
        WorktreeResult::Found(r) => r,
        // A result workflow by inference is asked for a result, never refused
        // one: it hands off as it did before the result existed.
        WorktreeResult::Missing | WorktreeResult::Invalid(_) | WorktreeResult::NotTaken(_) if !declared => {
            return Ok(None)
        }
        WorktreeResult::Missing => {
            return Err(Some(Refusal {
                reason: "no-result",
                kind: None,
                message: no_result_message(),
            }))
        }
        WorktreeResult::Invalid(why) => {
            return Err(Some(Refusal {
                reason: "invalid-result",
                kind: None,
                message: format!(
                    "Handoff refused: `{path}` can't be read: {why}. Fix the file. The ready marker \
                     is still in place, so the handoff goes ahead on the next poll once it reads.",
                    path = shelbi_core::RESULT_WORKTREE_PATH,
                ),
            }))
        }
        WorktreeResult::NotTaken(why) => {
            return Err(Some(Refusal {
                reason: "invalid-result",
                kind: Some(why.token()),
                message: format!(
                    "Handoff refused: {} The ready marker is still in place, so the handoff goes ahead on \
                     the next poll once that is fixed.",
                    why.describe(&worktree_file::RESULT),
                ),
            }))
        }
    };
    if declared {
        if let Some(c) = changes() {
            return Err(Some(Refusal {
                reason: "unexpected-changes",
                kind: None,
                message: unexpected_changes_message(c),
            }));
        }
    }
    Ok(Some(found))
}

fn no_result_message() -> String {
    format!(
        "Handoff refused: this issue's workflow hands off a written result, and your workspace \
         has no `{path}`. Write it there: the first line is the summary, and optional frontmatter \
         sets `outcome: succeeded | failed | partial` and `links:`. The ready marker is still in \
         place, so the handoff goes ahead on the next poll once the file exists.",
        path = shelbi_core::RESULT_WORKTREE_PATH,
    )
}

fn unexpected_changes_message(c: crate::workspace::ResultHandoffChanges) -> String {
    let mut what = Vec::new();
    if c.files > 0 {
        what.push(format!("{} changed file(s)", c.files));
    }
    if c.commits > 0 {
        what.push(format!("{} commit(s)", c.commits));
    }
    format!(
        "Handoff refused: this issue's workflow hands off a written result, not changes, but your \
         workspace has {}. Nothing was deleted. Put what you made in `{path}` or in the project's \
         docs (`shelbi docs`), then undo the changes yourself. If the issue really needs to change \
         the project's files, ask for it to move to a workflow that produces changes. The ready \
         marker is still in place, so the handoff goes ahead once the workspace is clean.",
        what.join(" and "),
        path = shelbi_core::RESULT_WORKTREE_PATH,
    )
}

/// Read and check `workspace`'s result for `task` at a ready handoff (see
/// [`decide_result_handoff`]). A refusal is recorded on `events.log` and sent
/// to the worker once per reason, deduped with the same sidecar the commit
/// checks use, so an idle worker isn't nudged every tick.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_result_handoff(
    project: &Project,
    workspace: &WorkspaceSpec,
    machine: &Machine,
    host: &Host,
    workflow: &Workflow,
    task: &shelbi_core::Issue,
    task_id: &str,
) -> ResultCheck {
    let worktree = crate::workspace::workspace_worktree(machine, workspace);
    if !workflow.produces_no_branch() {
        // With No Git an issue that changes files is asked for a result too,
        // and one it wrote is kept and shown. It isn't required.
        if project.no_git() {
            match read_worktree_result(host, &worktree, task_id) {
                WorktreeResult::Found(r) => return ResultCheck::Proceed(Some(r)),
                WorktreeResult::NotTaken(why) => tell_result_not_taken(host, &worktree, task_id, &why),
                _ => {}
            }
        }
        return ResultCheck::Proceed(None);
    }
    let read = read_worktree_result(host, &worktree, task_id);
    if let WorktreeResult::Invalid(why) = &read {
        tracing::warn!(workspace = %workspace.name, task = %task_id, "worktree result doesn't parse: {why}");
    }
    if let WorktreeResult::NotTaken(why) = &read {
        if workflow.produces != Some(Produces::Result) {
            tell_result_not_taken(host, &worktree, task_id, why);
        }
    }
    // With No Git there is no git to say what changed: the folder workspace's
    // listing is the review's to show, and a scratch directory is the
    // worker's own.
    let changes = || {
        if project.no_git() {
            return None;
        }
        worktree_result_changes(project, workflow, task, host, &worktree)
    };
    let refused_marker = crate::workspace::workspace_ready_refused_marker(machine, workspace);
    match decide_result_handoff(workflow, read, changes) {
        Ok(result) => ResultCheck::Proceed(result),
        Err(None) => ResultCheck::Hold,
        Err(Some(refusal)) => {
            let mut token = format!("{task_id}:{}", refusal.reason);
            if let Some(kind) = refusal.kind {
                token = format!("{token}:{kind}");
            }
            let already = matches!(
                crate::workspace::read_deferred_marker(host, &refused_marker),
                Ok(Some(prev)) if prev == token
            );
            if !already {
                if let Err(e) = shelbi_state::append_result_event(
                    &project.name,
                    task_id,
                    &workspace.name,
                    "refused",
                    None,
                    None,
                    Some(refusal.reason),
                ) {
                    tracing::warn!(workspace = %workspace.name, task = %task_id, error = %e, "append_result_event failed");
                }
                crate::workspace::push_worker_directive(host, &worktree, task_id, &refusal.message);
                if let Err(e) = crate::workspace::write_deferred_marker(host, &refused_marker, &token) {
                    tracing::debug!(workspace = %workspace.name, task = %task_id, error = %e, "write refusal sidecar failed");
                }
            }
            tracing::warn!(workspace = %workspace.name, task = %task_id, reason = refusal.reason, "result handoff refused; leaving the card and the marker in place");
            ResultCheck::Hold
        }
    }
}

/// What the worker changed in `worktree`: uncommitted files, and commits over
/// the base the worktree was checked out at. A `produces: result` issue has no
/// branch, so its commits are on the detached `HEAD`, counted from
/// [`crate::branch::no_branch_base`], the same rule dispatch checks it out by
/// (a project whose `git.base_branch` is ahead of its `default_branch` would
/// otherwise count the base's own commits as the worker's).
pub(crate) fn worktree_result_changes(
    project: &Project,
    workflow: &Workflow,
    task: &shelbi_core::Issue,
    host: &Host,
    worktree: &Path,
) -> Option<crate::workspace::ResultHandoffChanges> {
    let branch = crate::branch::task_branch(project, Some(workflow), task).ok().flatten();
    let base_branch = crate::branch::no_branch_base(project, workflow, task)
        .unwrap_or_else(|_| project.base_branch().to_string());
    let base_ref = crate::workspace::fetch_origin_base_ref(host, worktree, &base_branch);
    crate::workspace::result_handoff_changes(host, worktree, branch.as_deref(), &base_ref)
}

/// Save `result`, handed off by `workspace`, as `tf`'s next round. An issue
/// that lives in a tracker is marked for a comment, posted after the move by
/// [`post_result_comment`]; a local one (an untracked workflow's, or any
/// issue of a project with no tracker) keeps its result on the hub only.
pub(crate) fn save_handoff_result(
    project: &Project,
    tf: &shelbi_state::IssueFile,
    workspace: &str,
    result: &IssueResult,
) -> shelbi_core::Result<shelbi_state::SavedResult> {
    let id = &tf.task.id;
    let had = shelbi_state::latest_result(&project.name, id)?.map(|s| s.round);
    let saved = shelbi_state::save_result(&project.name, id, Some(workspace), result)?;
    if had != Some(saved.round) {
        if !tf.home.is_local() {
            shelbi_state::results::mark_comment_pending(&project.name, id, saved.round)?;
        }
        if let Err(e) = shelbi_state::append_result_event(
            &project.name,
            id,
            workspace,
            "saved",
            Some(saved.round),
            Some(saved.result.outcome.as_str()),
            None,
        ) {
            tracing::warn!(task = %id, error = %e, "append_result_event failed");
        }
    }
    Ok(saved)
}

/// Post round `round` of `task_id`'s result to its tracker, if it's still
/// waiting to be. `true` once nothing is left to post. A failure stays pending
/// for [`retry_pending_result_comments`]; `announce` records it on
/// `events.log` (the handoff's own attempt does, a retry only logs). The last
/// try allowed gives the comment up, which is always recorded.
pub(crate) fn post_result_comment(
    project: &Project,
    task_id: &str,
    workspace: &str,
    round: u32,
    announce: bool,
) -> bool {
    post_result_comment_at(project, task_id, workspace, round, announce, Utc::now())
}

fn post_result_comment_at(
    project: &Project,
    task_id: &str,
    workspace: &str,
    round: u32,
    announce: bool,
    now: DateTime<Utc>,
) -> bool {
    let name = &project.name;
    if !shelbi_state::results::comment_pending(name, task_id, round) {
        return true;
    }
    let event = |status: &str, reason: Option<&str>| {
        if let Err(e) =
            shelbi_state::append_result_event(name, task_id, workspace, status, Some(round), None, reason)
        {
            tracing::warn!(task = %task_id, error = %e, "append_result_event failed");
        }
    };
    let failed = |e: shelbi_core::Error| {
        tracing::warn!(task = %task_id, round, error = %e, "posting the result to the tracker failed");
        if announce {
            event("comment-failed", Some(&e.to_string()));
        }
        match shelbi_state::results::comment_failed(name, task_id, round, now) {
            Ok(None) => false,
            Ok(Some(tries)) => {
                event("comment-abandoned", Some(&format!("gave-up-after-{tries}-tries: {e}")));
                true
            }
            Err(e) => {
                tracing::warn!(task = %task_id, round, error = %e, "counting a failed result comment failed");
                false
            }
        }
    };
    let saved = match shelbi_state::list_results(name, task_id) {
        Ok(all) => all.into_iter().find(|s| s.round == round),
        Err(e) => return failed(e),
    };
    let Some(saved) = saved else {
        // The round is gone: nothing to post.
        let _ = shelbi_state::results::clear_comment_pending(name, task_id, round);
        return true;
    };
    let posted = shelbi_state::issue_store_for_project(project).and_then(|store| {
        match store.get(task_id)? {
            Some(_) => store.add_comment(task_id, &saved.result.comment_body(round)).map(Some),
            None => Ok(None),
        }
    });
    match posted {
        Ok(posted) => {
            let _ = shelbi_state::results::clear_comment_pending(name, task_id, round);
            if posted.is_some() {
                event("comment-posted", None);
            }
            true
        }
        Err(e) => failed(e),
    }
}

/// How often the poller looks for results whose tracker comment is due a retry.
pub(crate) const RESULT_COMMENT_RETRY: std::time::Duration = std::time::Duration::from_secs(300);

/// Retry every result in `project` whose tracker comment is due one: the wait
/// doubles with each failure ([`shelbi_state::results::comment_due`]).
pub(crate) fn retry_pending_result_comments(project: &Project) {
    retry_pending_result_comments_at(project, Utc::now());
}

pub(crate) fn retry_pending_result_comments_at(project: &Project, now: DateTime<Utc>) {
    for (task_id, round) in shelbi_state::results::pending_comments(&project.name) {
        if !shelbi_state::results::comment_due(&project.name, &task_id, round, now) {
            continue;
        }
        let workspace = shelbi_state::list_results(&project.name, &task_id)
            .ok()
            .and_then(|all| all.into_iter().find(|s| s.round == round))
            .and_then(|s| s.workspace)
            .unwrap_or_default();
        post_result_comment_at(project, &task_id, &workspace, round, false, now);
    }
}

/// Whether `task_id`, on `workflow`, is reviewed as a result
/// (`Plans/standalone-project-workflows.md` §3): its workflow says `produces:
/// result`, or reads as one and a round was saved. Such an issue opens with no
/// review slot and no Review agent, even when its status is tagged `review`.
///
/// An inferred result workflow with no saved round reviews as before, since
/// its handoff may have pushed commits ([`decide_result_handoff`] never refuses
/// one).
pub fn is_result_issue(project_name: &str, workflow: &Workflow, task_id: &str) -> bool {
    if !workflow.produces_no_branch() {
        return false;
    }
    workflow.produces == Some(Produces::Result)
        || shelbi_state::latest_result(project_name, task_id).is_ok_and(|r| r.is_some())
}

/// `task`'s workflow, when its review opens as a card with no review slot: a
/// result issue ([`is_result_issue`]), and every issue of a project with No
/// Git, which has no branch for a slot to serve. One of those whose workflow
/// can't be loaded still has no slot to go to, so it reads as the default,
/// which hands off changes.
pub(crate) fn slotless_workflow(project: &Project, task: &shelbi_core::Issue) -> Option<Workflow> {
    let workflow = shelbi_state::load_task_workflow(&project.name, project, task);
    if project.no_git() {
        return Some(workflow.unwrap_or_else(|e| {
            tracing::debug!(task = %task.id, error = %e, "reading a No Git issue's review by the default workflow");
            shelbi_core::default_workflow()
        }));
    }
    workflow.ok().filter(|w| is_result_issue(&project.name, w, &task.id))
}

/// Every saved round of `task_id`'s result, as a client reads them, oldest
/// first. A round that can't be read is left out (and logged) rather than
/// hiding the rest.
pub fn result_rounds(project_name: &str, task_id: &str) -> Vec<shelbi_app::source::ResultRound> {
    match shelbi_state::list_results(project_name, task_id) {
        Ok(rounds) => rounds.into_iter().map(client_round).collect(),
        Err(e) => {
            tracing::warn!(task = %task_id, error = %e, "couldn't read the issue's saved results");
            Vec::new()
        }
    }
}

fn client_round(saved: shelbi_state::SavedResult) -> shelbi_app::source::ResultRound {
    shelbi_app::source::ResultRound {
        round: saved.round,
        outcome: saved.result.outcome,
        links: saved.result.links,
        body: saved.result.body,
        workspace: saved.workspace,
        saved_at: saved.saved_at,
    }
}

/// The review row of an issue with a [`slotless_workflow`]: its latest
/// round's outcome and summary. A No Git issue that hands off changes may have
/// written no result: its row says how many files it changed.
pub fn review_row_result(project: &Project, workflow: &Workflow, task_id: &str) -> shelbi_app::view::ReviewRowResult {
    use shelbi_app::view::{FilesChanged, ReviewRowResult};
    match shelbi_state::latest_result(&project.name, task_id).ok().flatten() {
        Some(saved) => ReviewRowResult {
            outcome: Some(saved.result.outcome),
            summary: saved.result.summary().to_string(),
            files: None,
        },
        None if project.no_git() && !workflow.produces_no_branch() => ReviewRowResult {
            files: Some(match crate::folder::changes(project, task_id) {
                Some(c) if !c.gave_up => FilesChanged::Count(c.total),
                _ => FilesChanged::Unknown,
            }),
            ..Default::default()
        },
        None => ReviewRowResult::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::ResultHandoffChanges;
    use shelbi_core::ResultOutcome;

    fn workflow(head: &str, edges: &str) -> Workflow {
        Workflow::from_yaml_str(&format!(
            "name: w\n{head}statuses:\n  \
             - {{ id: in-progress, owner: agent, agent: developer }}\n  \
             - {{ id: review, owner: user }}\n  - {{ id: done, owner: user }}\n{edges}"
        ))
        .unwrap()
    }

    fn declared() -> Workflow {
        workflow("produces: result\n", "")
    }

    fn inferred() -> Workflow {
        workflow("", "transitions:\n  - { from: in-progress, to: review }\n")
    }

    fn changes() -> Workflow {
        workflow("", "transitions:\n  - { from: in-progress, to: review, actions: [push_branch] }\n")
    }

    fn found() -> WorktreeResult {
        WorktreeResult::Found(IssueResult {
            outcome: ResultOutcome::Succeeded,
            links: vec![],
            body: "Done.".into(),
        })
    }

    fn no_changes() -> Option<ResultHandoffChanges> {
        None
    }

    fn dirty() -> Option<ResultHandoffChanges> {
        Some(ResultHandoffChanges { files: 2, commits: 1 })
    }

    fn reason(r: std::result::Result<Option<IssueResult>, Option<Refusal>>) -> &'static str {
        r.unwrap_err().unwrap().reason
    }

    #[test]
    fn a_workflow_that_hands_off_changes_reads_nothing() {
        let asked = std::cell::Cell::new(false);
        let r = decide_result_handoff(&changes(), WorktreeResult::Missing, || {
            asked.set(true);
            None
        });
        assert_eq!(r, Ok(None));
        assert!(!asked.get());
    }

    #[test]
    fn a_declared_result_workflow_refuses_a_missing_or_broken_result() {
        assert_eq!(reason(decide_result_handoff(&declared(), WorktreeResult::Missing, no_changes)), "no-result");
        let r = decide_result_handoff(&declared(), WorktreeResult::Invalid("bad".into()), no_changes);
        let refusal = r.unwrap_err().unwrap();
        assert_eq!(refusal.reason, "invalid-result");
        assert!(refusal.message.contains("bad"), "{}", refusal.message);
    }

    #[test]
    fn a_declared_result_workflow_refuses_changes_and_names_them() {
        let r = decide_result_handoff(&declared(), found(), dirty);
        let refusal = r.unwrap_err().unwrap();
        assert_eq!(refusal.reason, "unexpected-changes");
        assert!(refusal.message.contains("2 changed file(s) and 1 commit(s)"), "{}", refusal.message);
        assert!(refusal.message.contains("Nothing was deleted"), "{}", refusal.message);
        assert!(matches!(decide_result_handoff(&declared(), found(), no_changes), Ok(Some(_))));
    }

    #[test]
    fn an_inferred_result_workflow_is_never_refused() {
        assert_eq!(decide_result_handoff(&inferred(), WorktreeResult::Missing, dirty), Ok(None));
        assert_eq!(decide_result_handoff(&inferred(), WorktreeResult::Invalid("x".into()), dirty), Ok(None));
        assert!(matches!(decide_result_handoff(&inferred(), found(), dirty), Ok(Some(_))));
    }

    #[test]
    fn a_result_that_isnt_taken_is_refused_where_one_is_required_and_never_saved() {
        let linked = || WorktreeResult::NotTaken(NotTaken::Link);
        let refusal = decide_result_handoff(&declared(), linked(), no_changes).unwrap_err().unwrap();
        assert_eq!((refusal.reason, refusal.kind), ("invalid-result", Some("link")));
        assert!(refusal.message.starts_with("Handoff refused: `.shelbi/result.md` is a link"), "{}", refusal.message);
        assert_eq!(decide_result_handoff(&inferred(), linked(), no_changes), Ok(None));
    }

    #[test]
    fn an_unreadable_workspace_holds_without_a_refusal() {
        assert_eq!(decide_result_handoff(&declared(), WorktreeResult::Unreadable, no_changes), Err(None));
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Shelbi Test")
            .env("GIT_AUTHOR_EMAIL", "test@shelbi.local")
            .env("GIT_COMMITTER_NAME", "Shelbi Test")
            .env("GIT_COMMITTER_EMAIL", "test@shelbi.local")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git failed to spawn");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn commit(dir: &Path, name: &str) {
        std::fs::write(dir.join(name), name).unwrap();
        git(dir, &["add", name]);
        git(dir, &["commit", "-q", "-m", name]);
    }

    #[test]
    fn changes_count_from_the_base_the_worktree_was_checked_out_at() {
        if std::process::Command::new("git").arg("--version").output().is_err() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "shelbi-result-base-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let (origin, wt) = (root.join("origin.git"), root.join("wt"));
        std::fs::create_dir_all(&wt).unwrap();
        git(&root, &["init", "-q", "--bare", "-b", "main", origin.to_str().unwrap()]);
        git(&wt, &["init", "-q", "-b", "main"]);
        git(&wt, &["remote", "add", "origin", origin.to_str().unwrap()]);
        commit(&wt, "a");
        git(&wt, &["push", "-q", "origin", "main"]);
        // `develop` is two commits ahead of `main`.
        git(&wt, &["checkout", "-q", "-b", "develop"]);
        commit(&wt, "b");
        commit(&wt, "c");
        git(&wt, &["push", "-q", "origin", "develop"]);
        git(&wt, &["checkout", "-q", "--detach", "origin/develop"]);

        let mut project = crate::transition::fixture_project();
        project.git.base_branch = Some("develop".into());
        let wf = declared();
        let now = chrono::Utc::now();
        let task = shelbi_core::Issue {
            id: "plan".into(),
            title: "plan".into(),
            column: shelbi_core::Column::todo(),
            priority: 0,
            assigned_to: None,
            workflow: Some("w".into()),
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: Default::default(),
        };
        assert_eq!(crate::branch::no_branch_base(&project, &wf, &task).unwrap(), "develop");

        // An untouched checkout of the base hands off nothing.
        let changes = || worktree_result_changes(&project, &wf, &task, &Host::Local, &wt);
        assert_eq!(changes(), None);
        assert!(matches!(decide_result_handoff(&wf, found(), changes), Ok(Some(_))));

        // One commit of the worker's own is still refused, as one commit.
        commit(&wt, "d");
        assert_eq!(changes(), Some(ResultHandoffChanges { files: 0, commits: 1 }));
        assert_eq!(reason(decide_result_handoff(&wf, found(), changes)), "unexpected-changes");

        let _ = std::fs::remove_dir_all(&root);
    }
}
