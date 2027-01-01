//! Workflow action primitives — `push_branch`, `open_pr`, `merge`,
//! `close_pr`, `delete_branch`, `restack`.
//!
//! Each function does one git/gh thing the workflow `transitions:` block
//! can name (see Plans/workflows.md, "Action set"). They are deliberately
//! single-purpose so the workflow engine — and a human at the CLI — can
//! sequence them per the active workflow without the primitive deciding
//! what should run next. The one exception is `merge`, which auto-fires
//! `restack` on every not-`Done` child task that lists the merging task
//! in its `depends_on:` — stacked workflows are only coherent if the
//! cascade happens atomically with the parent's merge, so we bake it in
//! rather than asking every workflow YAML to declare it.
//!
//! All actions are idempotent and silently no-op when not applicable:
//!
//! - `push_branch` pushes the task's branch from the workspace's worktree
//!   when the local branch has commits origin lacks. A branch that is up to
//!   date, behind origin, or present only on origin is a no-op (origin
//!   already has the work); one missing everywhere is an error.
//! - `open_pr` opens a PR for the task's branch. If one is already open,
//!   returns its number unchanged. The base branch is picked by a fallback
//!   chain — see [`open_pr`].
//! - `merge` integrates the task's branch into the target branch using the
//!   project's configured merge strategy. Two paths: if a PR is open, runs
//!   `gh pr merge --<strategy>`; otherwise the hub fetches from origin and
//!   performs `git merge --<strategy>` in a throwaway temp worktree, then
//!   pushes the result to `origin/<target>` — the hub's own checkout never
//!   moves. After the integration commit lands, fires `restack` on every
//!   not-`Done` child that depends on this task. See [`merge`].
//!
//! A project that isn't on GitHub ([`shelbi_state::git_host`]) never calls
//! `gh`: `open_pr` and `close_pr` have nothing to do, and `merge` is a plain
//! git merge, hub-side through `origin` when the project has one, in the hub
//! checkout's own refs when it has no remote (see the `local` submodule).
//! Without a remote, `push_branch` has nothing to push to and `delete_branch`
//! only removes the local ref.
//!
//! A project with no Git (`git.host: none`) runs none of these: an edge skips
//! them ([`crate::transition`]), and called directly they say so rather than
//! run git in a folder some other repository may contain.
//! - `close_pr` closes any *open* PR for the task's branch; with no open
//!   PR it returns `None` instead of erroring.
//! - `delete_branch` removes the branch from origin and from the hub's
//!   local refs. Skipped when a workspace still has it checked out so we
//!   don't yank a branch out from under an active task.
//! - `restack` rewrites a child task's branch onto a new base — typically
//!   fired after the parent task's branch was merged — and retargets its
//!   open PR (if any). See [`restack`].
//!
//! `push_branch` and `open_pr` run against the workspace's worktree (that's
//! where the branch lives, and `gh pr create` needs a remote-tracking
//! branch to associate with). `merge`, `close_pr`, and `delete_branch`
//! run on the hub — by the time the orchestrator is integrating or
//! cleaning up a branch the branch is on origin, so gh / git from any
//! hub checkout work fine.

use shelbi_core::{validate_branch, Column, Error, Host, MergeStrategy, PrState, Project, Result, Issue};

use crate::git::{
    compose_pr_body, gh_pr_merge, locate_hub_workdir,
    locate_workspace_worktree, lookup_merged_pr, lookup_open_pr, lookup_pr_base,
    lookup_pr_changed_files,
    parse_pr_number_from_url, pr_title, run_in_dir, squash_merge_subject,
    wait_for_merge_commit_sha,
};
use crate::workspace::workspace_worktree;
use crate::zen_flow::GitLandingPin;

mod local;

/// What `project` has (GitHub, an `origin`), read from its hub
/// checkout at `dir`. Every action asks this before it would call `gh` or
/// talk to `origin`; see [`shelbi_state::git_host`].
fn hosting_at(project: &Project, dir: &std::path::Path) -> shelbi_state::git_host::Capabilities {
    shelbi_state::git_host::for_repo(project.git_host(), dir)
}

/// Outcome of [`delete_branch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// Branch was removed from at least one of (origin, hub local).
    Deleted,
    /// A workspace still has the branch checked out; nothing was touched.
    /// Per the workflow spec, the branch will be replaced naturally on
    /// that workspace's next dispatch.
    Skipped { reason: String },
    /// A **review** slot still had the branch checked out, so the local ref
    /// couldn't be `git branch -D`'d (git refuses to delete a branch checked
    /// out in a linked worktree). The branch WAS removed from origin — the
    /// remote delete is a remote-side fact a worktree doesn't gate — and the
    /// local ref is cleaned when the review slot frees. Distinct from
    /// [`DeleteOutcome::Skipped`], which touches nothing: on the accept path a
    /// held review branch must still leave `origin/<branch>` gone.
    RemoteDeletedLocalDeferred { workspace: String },
    /// The branch holds `commits` commits that no other branch, remote branch
    /// or tag reaches, so deleting it would lose them: nothing was touched.
    /// Only [`delete_branch_keeping_only_copy`] reports this.
    KeptOnlyCopy { commits: usize },
    /// Branch wasn't present in either location — there was nothing to do.
    NotPresent,
}

impl DeleteOutcome {
    /// Single-line wire format printed on stdout by `shelbi action
    /// delete-branch`. Prefix-keyed so a caller can match on
    /// `deleted` / `skipped:` / `not-present` without parsing JSON.
    pub fn as_line(&self) -> String {
        match self {
            DeleteOutcome::Deleted => "deleted".to_string(),
            DeleteOutcome::Skipped { reason } => {
                let safe = reason.replace('\n', " ");
                format!("skipped:{safe}")
            }
            DeleteOutcome::RemoteDeletedLocalDeferred { workspace } => {
                format!("remote-deleted-local-deferred:{workspace}")
            }
            DeleteOutcome::KeptOnlyCopy { commits } => format!("kept:only-copy:commits={commits}"),
            DeleteOutcome::NotPresent => "not-present".to_string(),
        }
    }
}

/// Outcome of [`merge`]. Tells the caller which path actually ran so a
/// follow-on action (or the user staring at stdout) can tell whether the
/// integration went through GitHub or stayed entirely on the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    /// An open PR for the task's branch was found and merged via
    /// `gh pr merge --<strategy>`. GitHub picked the merge commit SHA.
    /// `sha` is `None` when GitHub reported the PR merged but hadn't
    /// recorded the merge commit yet after our polling window (merge
    /// queues, busy repos) — the merge itself succeeded.
    ViaPr { pr: u64, sha: Option<String> },
    /// No PR was open. The hub fetched the branch from origin, ran
    /// `git merge --<strategy>` against `origin/<target>` in a throwaway
    /// temp worktree, and pushed the result to `origin/<target>`. The
    /// SHA is the resulting remote tip of `target`; the hub work_dir's
    /// own checkout is never touched.
    HubSide { sha: String, target: String },
    /// No *open* PR existed, but GitHub reports a PR for the branch already
    /// **MERGED** — someone landed it out-of-band (`gh pr merge`, or a human
    /// merging in the GitHub UI). The transition is treated as already
    /// satisfied: nothing re-integrates, `target` is never advanced a second
    /// time, and `sha` is the *existing* merge commit GitHub recorded (`None`
    /// only in the rare window before GitHub materializes it). `pr` is the
    /// merged PR number; `target` is the branch it merged into. This is what
    /// makes `review -> done` idempotent w.r.t. an out-of-band merge instead
    /// of stranding the card once its branch is deleted from origin.
    AlreadyMerged {
        pr: u64,
        sha: Option<String>,
        target: String,
    },
    /// No open *and* no merged PR, but the hub-side probe found the branch's
    /// content is already present on `target` — an ancestor branch, or an
    /// empty `git merge --squash` (its work landed earlier under a different
    /// SHA, e.g. a prior squash that GitHub records under no PR we can see).
    /// `merge` ran as a satisfied no-op: nothing is re-integrated, `target`
    /// is never advanced, and no new commit is produced (so
    /// [`MergeOutcome::sha`] is `None`). This is the PR-less backstop to
    /// [`MergeOutcome::AlreadyMerged`] that keeps a double-merge harmless even
    /// for purely-local projects with no `gh`.
    AlreadyIntegrated { target: String },
}

impl MergeOutcome {
    /// Single-line wire format printed on stdout by `shelbi action merge`.
    /// Prefix-keyed (`pr:` / `hub:`) so a caller can tell the two paths
    /// apart without parsing JSON. A ViaPr merge whose SHA GitHub hasn't
    /// recorded yet prints the literal token `sha-pending` in the SHA
    /// slot.
    pub fn as_line(&self) -> String {
        match self {
            MergeOutcome::ViaPr { pr, sha } => {
                format!("pr:{pr}:{}", sha.as_deref().unwrap_or("sha-pending"))
            }
            MergeOutcome::HubSide { sha, target } => format!("hub:{target}:{sha}"),
            MergeOutcome::AlreadyMerged { pr, sha, target } => {
                format!(
                    "already-merged:{pr}:{}:{target}",
                    sha.as_deref().unwrap_or("sha-pending")
                )
            }
            MergeOutcome::AlreadyIntegrated { target } => {
                format!("already-integrated:{target}")
            }
        }
    }

    /// SHA of the integration commit, regardless of which path took it
    /// there. The caller usually wants this to log the merge or to feed
    /// a follow-on `delete_branch` / restack pass. `None` only for a
    /// ViaPr merge whose SHA GitHub hadn't recorded yet.
    pub fn sha(&self) -> Option<&str> {
        match self {
            MergeOutcome::ViaPr { sha, .. } => sha.as_deref(),
            MergeOutcome::HubSide { sha, .. } => Some(sha),
            MergeOutcome::AlreadyMerged { sha, .. } => sha.as_deref(),
            MergeOutcome::AlreadyIntegrated { .. } => None,
        }
    }
}

/// Bundled return shape for [`merge`]: the integration commit on top, plus
/// one [`RestackOutcome`] per child task that depends on the merged task.
/// Children appear in `shelbi_state::list_tasks` order so the wire format
/// is deterministic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeResult {
    pub merge: MergeOutcome,
    pub restacks: Vec<RestackOutcome>,
}

/// Outcome of a single [`restack`] pass against one child task. The two
/// variants split "we rewrote the branch" from "we left it alone" so the
/// caller (and a human at the CLI) can tell at a glance whether anything
/// moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestackOutcome {
    /// Child branch was rebased onto `new_base` and force-pushed. `sha`
    /// is the resulting tip of the branch on origin. `retargeted_pr` is
    /// `Some(n)` when an open PR existed and was retargeted to `new_base`
    /// in the same pass, `None` otherwise.
    Restacked {
        task_id: String,
        branch: String,
        new_base: String,
        sha: String,
        retargeted_pr: Option<u64>,
    },
    /// Nothing was rewritten. `reason` is a short token-style label
    /// (`held-by-<workspace>`, `no-branch`, `already-restacked`,
    /// `restack-deferred:waiting-on=<ids>`,
    /// `no-commits-beyond-from-base`, `rebase-conflict`, …) so a caller
    /// can match on a prefix without parsing free-form text.
    Skipped { task_id: String, reason: String },
}

impl RestackOutcome {
    /// Single-line wire format printed on stdout by `shelbi action restack`
    /// and by `shelbi action merge` (one line per auto-fired child).
    /// Prefix-keyed (`restacked:` / `skipped:`) so a caller can dispatch on
    /// the first colon without parsing the rest.
    pub fn as_line(&self) -> String {
        match self {
            RestackOutcome::Restacked {
                task_id,
                branch,
                new_base,
                sha,
                retargeted_pr,
            } => {
                let pr = retargeted_pr
                    .map(|p| format!(" pr={p}"))
                    .unwrap_or_default();
                format!("restacked:{task_id}:{branch}:{new_base}:{sha}{pr}")
            }
            RestackOutcome::Skipped { task_id, reason } => {
                let safe = reason.replace('\n', " ");
                format!("skipped:{task_id}:{safe}")
            }
        }
    }
}

/// Push the task's branch from the workspace's worktree to `origin`.
///
/// The purpose is publishing local work origin doesn't have yet, so the
/// push only runs when the local branch could add something:
///
/// | local branch           | origin branch | result                        |
/// |------------------------|---------------|-------------------------------|
/// | same tip as origin     | present       | no-op                         |
/// | absent                 | present       | no-op: origin is the branch   |
/// | behind (ancestor of) origin | present  | no-op: never rewind origin    |
/// | ahead / diverged       | present       | `git push` (as before)        |
/// | present                | absent        | `git push` (first publish)    |
/// | absent                 | absent        | error naming the branch       |
///
/// The "absent locally" row is the umbrella shape: a branch created on
/// origin and only ever advanced there (subtasks squash-merged into it),
/// assigned to a review worktree detached elsewhere. Every downstream
/// consumer (`merge`, `open_pr`) reads `origin/<branch>`, so there is
/// nothing a local ref would add. The local branch is deliberately left
/// alone in the "behind" case too: fast-forwarding it could move a branch a
/// worktree has checked out.
///
/// Errors when the task has no assigned workspace or no `branch` field — both
/// are caller bugs (the workflow contract guarantees both fields by the
/// time this fires). Re-pushing an up-to-date branch is a clean success.
pub fn push_branch(project: &Project, task: &Issue) -> Result<()> {
    crate::git::require_git(project)?;
    let branch = require_branch(task)?;
    // No remote: the branch lives in the repository every local workspace
    // shares with the hub, which is where `merge` reads it.
    if let Ok((_, hub)) = locate_hub_workdir(project) {
        if !hosting_at(project, &hub).has_origin() {
            return Ok(());
        }
    }
    let (host, worktree) = locate_workspace_worktree(project, task)?;
    let wt = worktree.to_string_lossy().into_owned();

    // No-op when `origin/<branch>` already holds this exact local tip. The
    // poller's pre-handoff push (`push_workspace_branch_to_origin`) publishes
    // the branch — and updates the local `refs/remotes/origin/<branch>`
    // tracking ref — *before* this transition's `[push_branch, open_pr]` runs,
    // so by the time we get here the branch is usually already on origin. A
    // second `git push` would then be pure redundancy that can nonetheless
    // hang on a flaky SSH path and, by short-circuiting the edge, skip
    // `open_pr` — the exact review-with-no-PR incident this guards against.
    // The comparison is a purely local ref read (no network), so it can't
    // itself wedge.
    let local = rev_parse_commit(&host, &wt, &format!("refs/heads/{branch}"))?;
    let tracking = rev_parse_commit(&host, &wt, &format!("refs/remotes/origin/{branch}"))?;
    if let (Some(l), Some(r)) = (&local, &tracking) {
        if l == r {
            return Ok(());
        }
    }

    // Past the fast path the tracking ref is stale or missing, and we are
    // about to talk to origin anyway, so refresh it: the decision below has
    // to be made against what origin holds *now*.
    let origin = fetch_origin_branch(&host, &wt, &branch)?;

    let Some(local) = local else {
        return match origin {
            // Branch lives only on origin: nothing local to publish.
            OriginBranch::Present(_) => Ok(()),
            OriginBranch::Missing => Err(Error::Other(format!(
                "branch `{branch}` exists neither in workspace worktree {wt} nor on \
                 origin — nothing to push or merge; check the task's `branch:` field"
            ))),
            OriginBranch::Unknown(e) => Err(Error::Other(format!(
                "branch `{branch}` has no local ref in workspace worktree {wt}, and \
                 checking origin for it failed: {e}"
            ))),
        };
    };

    if let OriginBranch::Present(remote) = &origin {
        // Up to date, or behind: origin already has every local commit. A push
        // would be a no-op or a non-fast-forward rejection — and must never
        // move origin backwards — so skip it.
        if *remote == local || is_ancestor(&host, &wt, &local, remote)? {
            return Ok(());
        }
        // Zen published the squash of this head as the PR's head. It has
        // diverged from the local ref on purpose, and it's what CI graded.
        if crate::zen_flow::published_for_head(project, &task.id, &local, remote) {
            return Ok(());
        }
    }

    let out = run_in_dir(&host, &wt, &["git", "push", "-u", "origin", "--", &branch])?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("git -C {wt} push -u origin -- {branch}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(())
}

/// What [`fetch_origin_branch`] learned about `origin/<branch>`.
#[derive(Debug)]
enum OriginBranch {
    /// Fetched; the tracking ref now points at this SHA.
    Present(String),
    /// Origin answered and has no such branch.
    Missing,
    /// The fetch failed for some other reason (network, auth). Carries the
    /// error so a caller with nothing else to go on can surface it.
    Unknown(Error),
}

/// Refresh `refs/remotes/origin/<branch>` from origin and report what origin
/// holds. A failed fetch is classified with `git ls-remote --exit-code`
/// (exit 2 = no matching ref, locale-independent) so "origin has no such
/// branch" is told apart from "origin couldn't be reached".
fn fetch_origin_branch(host: &Host, wt: &str, branch: &str) -> Result<OriginBranch> {
    let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
    let out = run_in_dir(host, wt, &["git", "fetch", "-q", "origin", "--", &refspec])?;
    if out.status.success() {
        return Ok(
            match rev_parse_commit(host, wt, &format!("refs/remotes/origin/{branch}"))? {
                Some(sha) => OriginBranch::Present(sha),
                None => OriginBranch::Missing,
            },
        );
    }
    let fetch_err = Error::Command {
        cmd: format!("git -C {wt} fetch -q origin -- {refspec}"),
        status: out.status.to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    };
    let probe = run_in_dir(
        host,
        wt,
        &[
            "git",
            "ls-remote",
            "--exit-code",
            "--heads",
            "origin",
            &format!("refs/heads/{branch}"),
        ],
    )?;
    Ok(match probe.status.code() {
        Some(2) => OriginBranch::Missing,
        _ => OriginBranch::Unknown(fetch_err),
    })
}

/// `git merge-base --is-ancestor <ancestor> <descendant>`: exit 0 is yes,
/// 1 is no, anything else (bad object) is a real error.
fn is_ancestor(host: &Host, wt: &str, ancestor: &str, descendant: &str) -> Result<bool> {
    let out = run_in_dir(
        host,
        wt,
        &["git", "merge-base", "--is-ancestor", ancestor, descendant],
    )?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(Error::Command {
            cmd: format!("git -C {wt} merge-base --is-ancestor {ancestor} {descendant}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }),
    }
}

/// Resolve `refspec` to its commit SHA via `git rev-parse --verify --quiet`,
/// returning `Ok(None)` when the ref doesn't exist (the quiet flag makes a
/// missing ref a clean non-zero exit rather than an error). A spawn failure
/// is a real error.
fn rev_parse_commit(host: &Host, wt: &str, refspec: &str) -> Result<Option<String>> {
    let arg = format!("{refspec}^{{commit}}");
    let out = run_in_dir(
        host,
        wt,
        &["git", "rev-parse", "--verify", "--quiet", &arg],
    )?;
    if !out.status.success() {
        return Ok(None);
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((!sha.is_empty()).then_some(sha))
}

/// Open a PR for the task's branch. Idempotent — if an open PR for the
/// branch already exists, returns its number instead of opening a second
/// one.
///
/// The PR's base branch is picked by the fallback chain documented in
/// `Plans/workflows.md` §12 ("Action set", `open_pr` row, and the
/// "Dependent tasks" subsection):
///
/// 1. **`target_override`** — the per-transition `target:` value the
///    workflow engine supplies for *this* edge. Highest precedence so a
///    workflow can declare multi-hop merges (e.g. feature → develop →
///    main) without forking actions per hop.
/// 2. **Parent task's branch via `depends_on:`** — when the task lists
///    one or more parents that are not yet `Done` and carry a `branch:`
///    in their frontmatter, the PR targets the first such parent's
///    branch. This is the stacked-PR semantic the spec walks through
///    verbatim ("the PR's base is the parent task's branch — not the
///    workflow's `base_branch`"). A parent already in `Done` is skipped
///    so we don't aim at a branch the `delete_branch` action may have
///    already removed.
/// 3. **`project.base_branch()`** — the effective project base (workflow
///    `git:` override or top-level `default_branch`). Always set; the
///    unconditional fallback.
///
/// A new PR's title is chosen from the branch's commits, or is the issue's
/// (`change_title`). An open PR keeps its title: someone may have edited it.
///
/// Push happens elsewhere — sequence `[push_branch, open_pr]` in the
/// workflow when the branch isn't yet on `origin`. We don't push from
/// `open_pr` so a workflow author can compose the two primitives
/// independently.
///
/// `Ok(None)` when the project isn't on GitHub: there is no PR to open, and
/// the branch is reviewed and merged locally.
pub fn open_pr(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    target_override: Option<&str>,
) -> Result<Option<u64>> {
    // What the project is comes first: with No Git, or off GitHub, filling in
    // a missing `branch:` wouldn't help.
    let (_, hub) = locate_hub_workdir(project)?;
    if !hosting_at(project, &hub).on_github() {
        return Ok(None);
    }
    let branch = require_branch(task)?;
    let (host, worktree) = locate_workspace_worktree(project, task)?;
    let wt = worktree.to_string_lossy().into_owned();

    // Idempotency: an open PR for this branch is the spec's "no-op if a
    // PR is already open" case. Picking `state=open` intentionally — a
    // closed/merged PR is stale; the next push warrants a fresh PR.
    if let Some(num) = lookup_open_pr(&host, &wt, &branch)? {
        let repo = crate::pr_record::PrRepo { host: &host, wt: &wt, repository: None };
        crate::pr_record::record_opened(project, &repo, task, &branch, num, None);
        return Ok(Some(num));
    }

    let target = resolve_pr_target(project, task, target_override)?;
    // What the PR will show is measured against its base as GitHub has it. If
    // that can't be fetched, the last known one still tells the commits apart.
    let base = match fetch_origin_branch(&host, &wt, &target)? {
        OriginBranch::Present(sha) => sha,
        OriginBranch::Missing | OriginBranch::Unknown(_) => format!("refs/remotes/origin/{target}"),
    };
    let title = crate::change_title::describe_change(&host, &wt, &base, "HEAD", task).title;
    let task_path = shelbi_state::task_path(project_name, &task.id)
        .map_err(|e| Error::Other(format!("resolve task path for `{}`: {e}", task.id)))?
        .to_string_lossy()
        .into_owned();
    let body = compose_pr_body(&host, &wt, &task.id, task_body, &task_path);

    let out = run_in_dir(
        &host,
        &wt,
        &[
            "gh", "pr", "create", "--head", &branch, "--base", &target, "--title", &title,
            "--body", &body,
        ],
    )?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("gh pr create --head {branch} --base {target}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let num = parse_pr_number_from_url(stdout.trim()).ok_or_else(|| {
        Error::Other(format!(
            "gh pr create returned `{}` — couldn't parse a PR number out of it",
            stdout.trim()
        ))
    })?;
    let repo = crate::pr_record::PrRepo { host: &host, wt: &wt, repository: None };
    crate::pr_record::record_opened(project, &repo, task, &branch, num, Some(stdout.trim()));
    Ok(Some(num))
}

/// Run the [`open_pr`] target resolution chain. Disk lookup for parent
/// tasks is the only side-effect; nothing here pushes or talks to gh.
pub(crate) fn resolve_pr_target(
    project: &Project,
    task: &Issue,
    target_override: Option<&str>,
) -> Result<String> {
    let store = shelbi_state::issue_store_for_project(project)?;
    Ok(resolve_pr_target_from(
        project.base_branch(),
        task,
        target_override,
        |parent_id| store.get(parent_id).ok().flatten().map(|tf| tf.task),
    ))
}

/// Pure-logic core of [`resolve_pr_target`]. Splits the parent-task
/// lookup out behind a closure so the chain priorities are unit-testable
/// without a `SHELBI_HOME`.
fn resolve_pr_target_from<F>(
    project_base_branch: &str,
    task: &Issue,
    target_override: Option<&str>,
    parent_lookup: F,
) -> String
where
    F: Fn(&str) -> Option<Issue>,
{
    if let Some(t) = target_override {
        return t.to_string();
    }
    for parent_id in &task.depends_on {
        let Some(parent) = parent_lookup(parent_id) else {
            // Unknown parent — covered by `validate_depends_on` at save
            // time, so reaching this means an out-of-band edit. Don't
            // blow up here; fall through to the next candidate.
            continue;
        };
        if parent.column == Column::done() {
            // Parent's branch may already be gone (its Done-side
            // `delete_branch` action ran). Restack handles rewriting
            // the child's base when the parent merges, so by the time
            // open_pr fires the chain target should be the same as the
            // project base anyway. Skip the dead branch and keep
            // walking.
            continue;
        }
        if let Some(branch) = parent.branch {
            return branch;
        }
    }
    project_base_branch.to_string()
}

/// Integrate the task's branch into the target branch using the project's
/// configured [`MergeStrategy`].
///
/// Paths share this primitive, checked in order:
///
/// - **`gh pr merge` path** — when an open PR exists, the hub runs
///   `gh pr merge <pr> --<strategy>`. GitHub picks the merge commit and
///   we read the SHA back via `gh pr view --json mergeCommit` (polling —
///   GitHub records it asynchronously). The PR's own base wins; we don't
///   re-target it from `target_override` because `open_pr` was already
///   responsible for picking the right base, and the child restack
///   cascade uses that stored base (`baseRefName`) as its target.
/// - **already-merged path** — when no PR is *open* but GitHub reports a
///   PR for the branch already **MERGED** (someone landed it out-of-band
///   via `gh pr merge` or the GitHub UI), the transition is already
///   satisfied. `merge` records the existing merge SHA and skips
///   re-integration entirely — see [`MergeOutcome::AlreadyMerged`]. This
///   keeps `review -> done` idempotent instead of stranding the card once
///   the merged branch is deleted from origin. Checked *after* the open-PR
///   probe (an open PR always wins) and *before* the hub-side fetch (whose
///   "branch not on origin" error is exactly what we're avoiding).
/// - **Hub-side fetch path** — when no PR is open or merged, the hub
///   fetches the branch (and `target`) from origin, runs
///   `git merge --<strategy>` against `origin/<target>` in a throwaway
///   worktree, then pushes the result to origin. The hub's work_dir must be
///   clean of user changes (`.shelbi/` is ignored, the same way
///   `shelbi merge` preflight does it). If the fetch shows the branch's
///   content is *already* on `target` (an ancestor branch, or an empty
///   `git merge --squash` because a prior squash landed it under another
///   SHA), the merge is a satisfied no-op — [`MergeOutcome::AlreadyIntegrated`]
///   — rather than an error. This is the PR-less backstop to the
///   already-merged path: it keeps a double-merge harmless even for
///   purely-local projects with no `gh` to probe.
///
/// The effective target is `target_override` (the per-transition `target:`
/// from the workflow YAML) if set, else [`Project::base_branch`]. The
/// effective strategy is [`Project::merge_strategy`]. In v1 only `squash`
/// and `merge` are accepted — `rebase` is reserved for a follow-up and
/// returns a clear error rather than silently choosing one of the others.
///
/// `merge` does **not** delete the branch as a side-effect — that's
/// `delete_branch`'s job. Workflows sequence them as
/// `[merge, delete_branch]` so each action stays single-purpose and the
/// user can tweak the policy independently.
///
/// **Auto-fire: restack children.** After the integration commit lands,
/// `merge` walks every not-`Done` task that lists `task.id` in its
/// `depends_on:` and calls [`restack`] on each, passing the merged task's
/// `branch` as `from_base` and the merge `target` as `onto`. Children
/// without a branch, children whose branch is held by a live workspace, and
/// children whose branch is already based on the new target are skipped —
/// see [`RestackOutcome`]. Errors inside a single child's restack land in
/// the bundled outcome as `Skipped { reason: "restack-error:..." }` rather
/// than rolling back the parent's merge.
///
/// This piece is *not* single-purpose by design — stacked workflows are
/// only coherent if the child cascade fires atomically with the parent's
/// merge. The workflow YAML doesn't need to sequence it; `merge` owns it.
pub fn merge(
    project: &Project,
    project_name: &str,
    task: &Issue,
    target_override: Option<&str>,
) -> Result<MergeResult> {
    merge_reviewed(project, project_name, task, target_override, None)
}

/// [`merge`], held to `reviewed` when it is given: the commit the person
/// accepting reviewed, which is the only one it lands. A pull request is
/// merged with `gh pr merge --match-head-commit <reviewed>`, so GitHub refuses
/// it if the head moved, however late. A branch merged with git is read once,
/// refused unless it is at `reviewed`, and merged by that commit, so nothing
/// fetched meanwhile can join it (a branch that doesn't descend from the
/// target is rebased for the merge only, and stays as it is on origin).
pub fn merge_reviewed(
    project: &Project,
    project_name: &str,
    task: &Issue,
    target_override: Option<&str>,
    reviewed: Option<&str>,
) -> Result<MergeResult> {
    crate::git::require_git(project)?;
    let branch = require_branch(task)?;
    if reviewed.is_some_and(|head| head.trim().is_empty()) {
        return Err(Error::Other(format!(
            "`{}` can't be accepted: the commit that was reviewed isn't known, so what would \
             merge can't be checked against it",
            task.id
        )));
    }
    let strategy = require_supported_strategy(project.merge_strategy())?;
    let target = match target_override {
        Some(t) => t.to_string(),
        None => resolve_task_base_branch(project, project_name, task)?,
    };
    let (host, dir) = locate_hub_workdir(project)?;
    let wt = dir.to_string_lossy().into_owned();
    let hosting = hosting_at(project, &dir);

    let (outcome, merged_target) = if !hosting.on_github() {
        // Not on GitHub: there are no PRs to find or merge, so never call
        // `gh`. Merge with git in the hub checkout: through `origin` when the
        // project has one (fetch, merge, push), in its own refs when it has
        // no remote. The outcomes are the hub-side path's.
        //
        // When that's only a guess, ask before the first such merge: a merge
        // pushed past the pull request it should have had can't be taken back.
        if let Some(on) = shelbi_state::git_host::unknown_host(project.git_host(), &dir) {
            return Err(Error::Other(shelbi_state::git_host::unknown_host_message(&on, &task.id)));
        }
        // A Zen-flowed task lands only the commits the probe graded.
        let pin = crate::zen_flow::git_landing_pin(project, task)?;
        let pin = pin.as_ref();
        let merged = if hosting.has_origin() {
            merge_via_origin(&host, &wt, &branch, &target, strategy, &task.id, pin, reviewed)?
        } else {
            local::merge(&host, &wt, &branch, &target, strategy, &task.id, pin, reviewed)?
        };
        let outcome = match merged {
            HubMerge::Merged(sha) => MergeOutcome::HubSide { sha, target: target.clone() },
            HubMerge::AlreadyIntegrated => MergeOutcome::AlreadyIntegrated { target: target.clone() },
        };
        (outcome, target)
    } else if let Some(pr) = lookup_open_pr(&host, &wt, &branch)? {
        // gh pr merge respects the PR's *stored* base, which can differ
        // from `target_override`/`project.base_branch()` — in a stacked
        // workflow the PR merges into a parent branch, not the project
        // base. Read `baseRefName` before merging so the children we
        // restack land on the ref GitHub actually merged into.
        //
        // A Zen-flowed task lands only the commit CI graded, on the base it was
        // graded against. Checked first: a refusal must leave the PR alone.
        let pin = crate::zen_flow::landing_pin(project, task, &host, &wt, Some(pr))?;
        // Zen pins the head CI graded; a review, the one it read. Both must be
        // the same commit for either to hold.
        if let (Some(pin), Some(reviewed)) = (&pin, reviewed) {
            if pin.integration_sha != reviewed {
                return Err(moved_after_review(&branch, reviewed, &pin.integration_sha));
            }
        }
        refuse_empty_pr(project, project_name, task, &host, &wt, pr)?;
        let pr_base = lookup_pr_base(&host, &wt, pr)?;
        let sha = merge_via_pr(&host, &wt, pr, strategy, pin.as_ref(), reviewed)?;
        crate::pr_record::note_finished(project, pr, Some(&branch), PrState::Merged);
        (MergeOutcome::ViaPr { pr, sha }, pr_base)
    } else if let Some(merged) = lookup_merged_pr(&host, &wt, &branch)? {
        // No open PR, but GitHub already has a MERGED one for this branch:
        // the orchestrator (or a human) landed it out-of-band with
        // `gh pr merge` or the GitHub UI. Re-integrating is impossible and
        // pointless — the branch is typically already deleted from origin
        // (so `merge_hub_side` would error "branch not on origin"), and
        // re-pushing it wouldn't help (the auto-rebase onto the advanced
        // target leaves an empty squash → "nothing to merge"). Treat the
        // transition as satisfied: record the *existing* merge SHA and
        // restack children onto the branch GitHub actually merged into
        // (the PR's stored base), mirroring the ViaPr path.
        crate::pr_record::note_finished(project, merged.pr, Some(&branch), PrState::Merged);
        (
            MergeOutcome::AlreadyMerged {
                pr: merged.pr,
                sha: merged.sha,
                target: merged.base.clone(),
            },
            merged.base,
        )
    } else {
        // No open or merged PR. Fetch and merge hub-side — but if the branch's
        // content is already on `target` (an ancestor, or an empty squash
        // because a prior merge landed it under another SHA that no visible
        // PR records), report the no-op so the transition still advances. This
        // is the PR-less backstop to the already-merged path above; it covers
        // purely-local projects with no `gh` to probe.
        //
        // A Zen flow lands through its PR, so a flow that reached this point
        // has lost it. Integrating the branch here would skip every pin.
        crate::zen_flow::landing_pin(project, task, &host, &wt, None)?;
        let merged = match reviewed {
            None => merge_hub_side(&host, &wt, &branch, &target, strategy, &task.id)?,
            Some(_) => merge_via_origin(&host, &wt, &branch, &target, strategy, &task.id, None, reviewed)?,
        };
        match merged {
            HubMerge::Merged(sha) => (
                MergeOutcome::HubSide {
                    sha,
                    target: target.clone(),
                },
                target,
            ),
            HubMerge::AlreadyIntegrated => (
                MergeOutcome::AlreadyIntegrated {
                    target: target.clone(),
                },
                target,
            ),
        }
    };

    crate::zen_flow::finish(project, &task.id);
    let restacks = restack_children(project, task, &branch, &merged_target);

    Ok(MergeResult {
        merge: outcome,
        restacks,
    })
}

/// Refuse to merge a PR that changes nothing: every check passes on it, and the
/// merge lands no work while the card reads as done. A workflow that produces
/// no branch has nothing to land, so an empty PR is expected there. An unreadable
/// workflow can't claim that, so it gets the refusal.
fn refuse_empty_pr(
    project: &Project,
    project_name: &str,
    task: &Issue,
    host: &Host,
    wt: &str,
    pr: u64,
) -> Result<()> {
    if lookup_pr_changed_files(host, wt, pr)? > 0 {
        return Ok(());
    }
    let produces_no_branch = shelbi_state::load_task_workflow(project_name, project, task)
        .is_ok_and(|workflow| workflow.produces_no_branch());
    if produces_no_branch {
        return Ok(());
    }
    Err(Error::Other(format!(
        "refusing to merge `{}`: PR #{pr} has an empty diff. Nothing was merged. Check that its \
         head still holds the work, then re-run `shelbi zen probe {}`. If the work really landed \
         another way, close the PR and move the card with `--skip-transition-actions`",
        task.id, task.id
    )))
}

/// Resolve the branch a `merge` for `task` integrates into when the caller
/// supplies no explicit `--target`: the task's workflow `git.base_branch`
/// (with `{{var}}` placeholders substituted from the task's frontmatter)
/// when the workflow declares one, else the project's effective
/// [`Project::base_branch`].
///
/// This is the manual-CLI counterpart to the transition executor's
/// `resolve_effective_target`: a bare `shelbi action merge <task>` must land
/// on the *workflow's* base, never the repo default branch, so a subtask
/// whose `base_branch` is `feature/x` is never squashed onto `main`. A
/// workflow whose `git.base_branch` names a param the task can't satisfy is
/// a hard error (propagated from [`Workflow::resolve_git`]) rather than a
/// silent fall-through to the default branch — merging onto the wrong base is
/// the exact bug this guards against.
///
/// A task whose workflow can't be loaded at all genuinely has no workflow
/// base, so the project base is its effective base — matching the tolerant
/// `load_task_workflow` fallback the poller and transition executor use.
fn resolve_task_base_branch(project: &Project, project_name: &str, task: &Issue) -> Result<String> {
    let params = task.string_params();
    match shelbi_state::load_task_workflow(project_name, project, task) {
        Ok(workflow) => Ok(workflow
            .resolve_git(&params)?
            .and_then(|g| g.base_branch)
            .unwrap_or_else(|| project.base_branch().to_string())),
        Err(_) => Ok(project.base_branch().to_string()),
    }
}

/// Walk every not-`Done` task in the project, restacking the ones that
/// list `parent_task.id` in their `depends_on:`. Used by [`merge`] to keep
/// stacked PR chains coherent after the parent merges.
///
/// Multi-parent children defer until every parent dependency is Done. The
/// merge that just completed counts as Done for this decision even if the
/// caller supplied a pre-move task snapshot; TUI transitions persist the
/// Done column before firing actions, while manual `shelbi action merge`
/// calls do not. Once all parents are Done, the child is restacked once
/// using the dependency branch it was most likely cut from as the rebase
/// cutoff. Errors inside a single child's restack are captured as a
/// `Skipped` outcome rather than short-circuiting the cascade — the
/// parent has already been integrated, so a child rebase conflict
/// shouldn't roll back the merge.
fn restack_children(
    project: &Project,
    parent_task: &Issue,
    parent_branch: &str,
    onto: &str,
) -> Vec<RestackOutcome> {
    let mut outcomes = Vec::new();
    let tasks = match shelbi_state::issue_store_for_project(project)
        .and_then(|s| s.list())
    {
        Ok(t) => t,
        Err(e) => {
            // We can't enumerate tasks — surface a single synthetic skip
            // so the operator sees that the cascade didn't run, without
            // blowing up the merge that already succeeded.
            outcomes.push(RestackOutcome::Skipped {
                task_id: parent_task.id.clone(),
                reason: format!("list-tasks-error:{e}").replace(' ', "_"),
            });
            return outcomes;
        }
    };
    for tf in &tasks {
        let child = &tf.task;
        if child.column == Column::done() {
            continue;
        }
        if !child.depends_on.iter().any(|id| id == &parent_task.id) {
            continue;
        }
        let (from_base, deferred) =
            restack_base_for_child(child, &tasks, parent_task, parent_branch);
        if let Some(waiting_on) = deferred {
            outcomes.push(RestackOutcome::Skipped {
                task_id: child.id.clone(),
                reason: format!("restack-deferred:waiting-on={}", waiting_on.join(",")),
            });
            continue;
        }
        let id = child.id.clone();
        match restack(project, child, &from_base, Some(onto)) {
            Ok(outcome) => outcomes.push(outcome),
            Err(e) => outcomes.push(RestackOutcome::Skipped {
                task_id: id,
                reason: format!("restack-error:{e}").replace(' ', "_"),
            }),
        }
    }
    outcomes
}

fn restack_base_for_child(
    child: &Issue,
    tasks: &[shelbi_state::IssueFile],
    just_merged_parent: &Issue,
    just_merged_parent_branch: &str,
) -> (String, Option<Vec<String>>) {
    if child.depends_on.len() <= 1 {
        return (just_merged_parent_branch.to_string(), None);
    }

    let waiting_on = unfinished_multi_parent_deps(child, tasks, &just_merged_parent.id);
    if !waiting_on.is_empty() {
        return (just_merged_parent_branch.to_string(), Some(waiting_on));
    }

    (
        multi_parent_restack_cutoff(child, tasks)
            .unwrap_or_else(|| just_merged_parent_branch.to_string()),
        None,
    )
}

fn unfinished_multi_parent_deps(
    child: &Issue,
    tasks: &[shelbi_state::IssueFile],
    just_merged_parent_id: &str,
) -> Vec<String> {
    if child.depends_on.len() <= 1 {
        return Vec::new();
    }

    child
        .depends_on
        .iter()
        .filter(|dep_id| {
            if dep_id.as_str() == just_merged_parent_id {
                return false;
            }
            tasks
                .iter()
                .find(|tf| tf.task.id == **dep_id)
                .map(|tf| tf.task.column != Column::done())
                .unwrap_or(true)
        })
        .cloned()
        .collect()
}

fn multi_parent_restack_cutoff(child: &Issue, tasks: &[shelbi_state::IssueFile]) -> Option<String> {
    child.depends_on.iter().find_map(|dep_id| {
        tasks
            .iter()
            .find(|tf| tf.task.id == *dep_id)
            .and_then(|tf| tf.task.branch.as_deref())
            .map(str::trim)
            .filter(|branch| !branch.is_empty())
            .map(str::to_string)
    })
}

/// Rewrite `child_task`'s branch onto a new base.
///
/// The intended call shape is the cascade fired by [`merge`] after a
/// parent task lands: with `from_base` set to the parent task's branch and
/// `onto_override` set to the parent's merge target, this primitive does
/// `git rebase --onto <onto> <from_base> <child_branch>` and force-pushes
/// the result back to origin. The same primitive is reachable from the
/// CLI (`shelbi action restack`) so a human can re-anchor a child branch
/// manually after an out-of-band base change.
///
/// **Resolution of `onto`.** When `onto_override` is `Some(...)`, that
/// wins. Otherwise the project's effective `base_branch()` is used. Unlike
/// [`open_pr`], we don't walk `depends_on:` for a fallback parent — by the
/// time `restack` fires, the parent on top of which we *were* stacked has
/// just merged; there's no other "stacking parent" to chain through.
///
/// **Where it runs.** The hub. Restack provisions a detached worktree off
/// `origin/<child_branch>` under the system temp dir, runs the rebase
/// there, force-pushes with `--force-with-lease`, then removes the
/// worktree. The hub's main `work_dir` is never moved off whatever branch
/// the operator left it on. The hub must therefore be local
/// ([`locate_hub_workdir`] already enforces this).
///
/// **Skips.** Restack returns a [`RestackOutcome::Skipped`] (not an error)
/// for the cases the workflow contract says are normal:
///
/// - child task has no `branch:` field;
/// - a workspace has the child branch checked out (we'd otherwise diverge
///   it from under live work — same rule as `delete_branch`);
/// - the child branch isn't on `origin` yet (`push_branch` hasn't fired);
/// - the child is already based on `onto` (`origin/<onto>` is an ancestor
///   of `origin/<child_branch>`);
/// - the child has no commits beyond `from_base` (nothing to replay);
/// - the rebase produces conflicts (we abort and leave the branch alone).
///
/// Hard errors — missing `onto` ref on origin, push failure under
/// `--force-with-lease`, `gh pr edit` failure — propagate as
/// [`Error::Command`] so a misconfiguration surfaces loudly.
pub fn restack(
    project: &Project,
    child_task: &Issue,
    from_base: &str,
    onto_override: Option<&str>,
) -> Result<RestackOutcome> {
    let task_id = child_task.id.clone();
    let Some(child_branch) = child_task.branch.clone() else {
        return Ok(RestackOutcome::Skipped {
            task_id,
            reason: "no-branch".into(),
        });
    };
    // The child branch doesn't come through `require_branch`, so guard it
    // here — it's spliced into `--force-with-lease={branch}` and
    // `HEAD:{branch}`, where a crafted value becomes a git option.
    validate_branch(&child_branch).map_err(|e| Error::Other(format!("task `{task_id}`: {e}")))?;

    if let Some(workspace_name) = workspace_holding_branch(project, &child_branch)? {
        return Ok(RestackOutcome::Skipped {
            task_id,
            reason: format!("held-by-{workspace_name}"),
        });
    }

    let onto = onto_override
        .map(str::to_string)
        .unwrap_or_else(|| project.base_branch().to_string());

    let (host, dir) = locate_hub_workdir(project)?;
    let wt = dir.to_string_lossy().into_owned();
    let hosting = hosting_at(project, &dir);
    if !hosting.has_origin() {
        return local::restack(project, child_task, from_base, Some(&onto));
    }

    // Fetch every ref we'll touch in one pass so the rebase sees their
    // current tips on origin. A missing ref aborts the fetch with a
    // non-zero exit — handle the "not on origin" cases below explicitly
    // so the error message names the action the operator should run.
    if !remote_branch_exists(&host, &wt, &child_branch)? {
        return Ok(RestackOutcome::Skipped {
            task_id,
            reason: "child-branch-not-on-origin".into(),
        });
    }
    if !remote_branch_exists(&host, &wt, from_base)? {
        return Ok(RestackOutcome::Skipped {
            task_id,
            reason: format!("from-base-not-on-origin:{from_base}"),
        });
    }
    if !remote_branch_exists(&host, &wt, &onto)? {
        return Err(Error::Other(format!(
            "restack: target branch `{onto}` is not on origin — push it first \
             or fix the workflow `target:`/project `base_branch` config"
        )));
    }
    run_or_command_err(
        &host,
        &wt,
        &[
            "git",
            "fetch",
            "origin",
            "--",
            &child_branch,
            from_base,
            &onto,
        ],
        || format!("git -C {wt} fetch origin -- {child_branch} {from_base} {onto}"),
    )?;

    let onto_ref = format!("origin/{onto}");
    let child_ref = format!("origin/{child_branch}");
    let from_ref = format!("origin/{from_base}");

    // Already-restacked guard: if the child branch already contains every
    // commit on `onto`, there's nothing for us to do. Re-running the
    // rebase would still rewrite SHAs (rebasing onto an ancestor produces
    // identical-content but different-author-date commits if dates
    // changed), which is a needless force-push from a primitive that's
    // supposed to be idempotent.
    let behind_onto = run_capture_stdout(
        &host,
        &wt,
        &[
            "git",
            "rev-list",
            "--count",
            &format!("{child_ref}..{onto_ref}"),
        ],
    )?;
    if behind_onto.trim() == "0" {
        return Ok(RestackOutcome::Skipped {
            task_id,
            reason: "already-restacked".into(),
        });
    }

    // Nothing-to-replay guard: if the child branch has zero commits past
    // `from_base`, the rebase would advance the branch tip to `onto` —
    // turning an empty stack-tip into "the target," which is almost
    // certainly not what the user wants. Surface it as a skip rather than
    // a silent fast-forward.
    let ahead_of_from = run_capture_stdout(
        &host,
        &wt,
        &[
            "git",
            "rev-list",
            "--count",
            &format!("{from_ref}..{child_ref}"),
        ],
    )?;
    if ahead_of_from.trim() == "0" {
        return Ok(RestackOutcome::Skipped {
            task_id,
            reason: "no-commits-beyond-from-base".into(),
        });
    }

    let tmp_path = unique_temp_worktree_path("restack", &task_id);
    // git worktree add refuses to overwrite an existing path. Clean up
    // any stale dir from a previous crashed restack before we re-add.
    let _ = std::fs::remove_dir_all(&tmp_path);
    let tmp = tmp_path.to_string_lossy().into_owned();

    run_or_command_err(
        &host,
        &wt,
        &["git", "worktree", "add", "--detach", &tmp, &child_ref],
        || format!("git -C {wt} worktree add --detach {tmp} {child_ref}"),
    )?;

    let rebase = run_in_dir(
        &host,
        &tmp,
        &["git", "rebase", "--onto", &onto_ref, &from_ref],
    )?;
    if !rebase.status.success() {
        // Abort the rebase so the worktree is in a clean state for the
        // remove that follows, then remove the worktree. Both are
        // best-effort — even on failure we still want to surface the
        // skip rather than tangle the cleanup with the conflict report.
        let _ = run_in_dir(&host, &tmp, &["git", "rebase", "--abort"]);
        let _ = run_in_dir(&host, &wt, &["git", "worktree", "remove", "--force", &tmp]);
        let _ = std::fs::remove_dir_all(&tmp_path);
        return Ok(RestackOutcome::Skipped {
            task_id,
            reason: "rebase-conflict".into(),
        });
    }

    let new_sha = run_capture_stdout(&host, &tmp, &["git", "rev-parse", "HEAD"])?
        .trim()
        .to_string();

    // --force-with-lease without an expected SHA uses the local copy of
    // refs/remotes/origin/<branch> as the lease. We just fetched that ref
    // above, so a race between fetch and push is the only way the lease
    // would (correctly) fail — exactly the case we want to refuse.
    let push = run_in_dir(
        &host,
        &tmp,
        &[
            "git",
            "push",
            &format!("--force-with-lease={child_branch}"),
            "origin",
            "--",
            &format!("HEAD:{child_branch}"),
        ],
    )?;
    let push_status = push.status;
    let push_stderr = String::from_utf8_lossy(&push.stderr).into_owned();

    // Tear the worktree down before bailing on a push error so we don't
    // leak it; the error is what the caller gets, regardless.
    let _ = run_in_dir(&host, &wt, &["git", "worktree", "remove", "--force", &tmp]);
    let _ = std::fs::remove_dir_all(&tmp_path);

    if !push_status.success() {
        return Err(Error::Command {
            cmd: format!(
                "git -C {tmp} push --force-with-lease={child_branch} origin HEAD:{child_branch}"
            ),
            status: push_status.to_string(),
            stderr: push_stderr,
        });
    }

    // Retargeting the PR only applies on GitHub: a project whose origin is
    // elsewhere still gets the rebase + push above, and has no PR to move.
    let open_pr = if hosting.on_github() {
        lookup_open_pr(&host, &wt, &child_branch)?
    } else {
        None
    };
    let retargeted_pr = match open_pr {
        Some(pr) => {
            let pr_str = pr.to_string();
            let out = run_in_dir(&host, &wt, &["gh", "pr", "edit", &pr_str, "--base", &onto])?;
            if !out.status.success() {
                return Err(Error::Command {
                    cmd: format!("gh pr edit {pr_str} --base {onto}"),
                    status: out.status.to_string(),
                    stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
                });
            }
            Some(pr)
        }
        None => None,
    };

    Ok(RestackOutcome::Restacked {
        task_id,
        branch: child_branch,
        new_base: onto,
        sha: new_sha,
        retargeted_pr,
    })
}

/// Detect an *open* GitHub PR for `branch` of `project`, returning its number
/// if one exists. `Ok(None)` without calling `gh` when the project isn't on
/// GitHub ([`shelbi_state::git_host`]); on GitHub a real gh failure (auth,
/// network) propagates.
pub fn detect_open_pr(project: &Project, branch: &str) -> Result<Option<u64>> {
    let (host, dir) = locate_hub_workdir(project)?;
    if !hosting_at(project, &dir).on_github() {
        return Ok(None);
    }
    lookup_open_pr(&host, &dir.to_string_lossy(), branch)
}

/// Merge open PR number `pr` for the repo at `wt` on `host` via GitHub's own
/// PR merge, using `strategy`. Returns the squash-merge commit SHA once GitHub
/// records it (`None` while it's still pending). A rejected or failed merge is
/// a hard error — the caller must not mark the task done with the change
/// unshipped.
///
/// This is the public wrapper the `shelbi merge` CLI calls; it shares the exact
/// `gh pr merge` primitive ([`crate::git::gh_pr_merge`]) with the per-workflow
/// `merge` action and Zen's required-PR landing path, so board-accept, Zen, and
/// the CLI all land a PR the same way.
pub fn merge_pr(
    host: &Host,
    wt: &str,
    pr: u64,
    strategy: MergeStrategy,
) -> Result<Option<String>> {
    merge_via_pr(host, wt, pr, strategy, None, None)
}

/// Why a merge held to the reviewed commit `reviewed` is refused: `branch` is
/// at `now`.
fn moved_after_review(branch: &str, reviewed: &str, now: &str) -> Error {
    Error::Other(format!(
        "branch `{branch}` moved after it was reviewed: the review read {}, and the branch is \
         now at {}. Review it again before accepting",
        short_sha(reviewed),
        short_sha(now)
    ))
}

/// The first 12 characters of a commit id, for a person to read.
fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// Refuse unless `tip`, the commit about to be merged from `branch`, is
/// `reviewed`, the one the person accepting reviewed.
pub(crate) fn check_reviewed(branch: &str, tip: &str, reviewed: &str) -> Result<()> {
    if tip == reviewed {
        Ok(())
    } else {
        Err(moved_after_review(branch, reviewed, tip))
    }
}

/// Unique-per-call `$TMPDIR` path for a throwaway git worktree. The
/// process id + a process-wide counter keep concurrent calls (and
/// parallel test runs) from colliding on the same path — `git worktree
/// add` refuses to overwrite an existing one.
fn unique_temp_worktree_path(kind: &str, id: &str) -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "shelbi-{kind}-{}-{}-{}",
        std::process::id(),
        sanitize_path_segment(id),
        seq,
    ))
}

/// Map a task id (already validated to be kebab/snake alphanumeric) to a
/// safe filesystem segment for the temp worktree path. Belt-and-suspenders
/// against an out-of-band frontmatter edit that snuck a `/` past
/// validation — the worktree path lives in $TMPDIR, never inside the
/// repo.
fn sanitize_path_segment(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `gh pr merge <pr> --<strategy>` on the hub, then read the resulting
/// merge commit SHA back with `gh pr view`. Mirrors the shape of
/// [`crate::zen::pr_merge`] but stops short of `--delete-branch` — the
/// workflow's `delete_branch` action is responsible for that.
///
/// Returns `None` when the PR reports `MERGED` but GitHub hadn't recorded
/// the merge commit yet after the polling window — see
/// [`wait_for_merge_commit_sha`].
///
/// With a `pin`, GitHub merges only if the PR's head is still the pinned commit.
fn merge_via_pr(
    host: &Host,
    wt: &str,
    pr: u64,
    strategy: MergeStrategy,
    pin: Option<&crate::zen_flow::LandingPin>,
    reviewed: Option<&str>,
) -> Result<Option<String>> {
    let repo = pin.map(|p| p.repository.as_str());
    // Pin the squash commit's title to the PR title so a bounce-and-rework
    // cycle (feature commit + later fix-up) can't let GitHub title the merge
    // after whichever commit landed last. Only squash needs it — a `--merge`
    // keeps every commit, so there's no single title to get wrong.
    let subject = match strategy {
        MergeStrategy::Squash => Some(squash_merge_subject(&pr_title(host, wt, pr, repo)?, pr)),
        _ => None,
    };
    // GitHub refuses the merge unless the head is this commit: the one Zen's
    // CI graded, or the one reviewed (the caller made sure they agree).
    let head = reviewed.or(pin.map(|p| p.integration_sha.as_str()));
    let out = gh_pr_merge(host, wt, pr, strategy, repo, subject.as_deref(), head)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("gh pr merge {pr} {}", strategy.gh_flag()),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }

    // gh pr merge doesn't print the merge SHA. Ask gh for it separately,
    // polling — GitHub records the merge commit asynchronously.
    wait_for_merge_commit_sha(host, wt, pr)
}

/// Outcome of [`merge_hub_side`]: either a fresh integration commit landed,
/// or the branch turned out to be already integrated into the target and the
/// merge was a satisfied no-op. Split from the raw SHA so the idempotency
/// path stays type-checked rather than smuggled through a sentinel string.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HubMerge {
    /// A `git merge --<strategy>` produced a new tip pushed to
    /// `origin/<target>`; the wrapped value is that SHA.
    Merged(String),
    /// The branch is present on origin but adds nothing to `target` (it is an
    /// ancestor of the target, or its content already landed under a
    /// different SHA — a prior squash). Nothing was pushed.
    AlreadyIntegrated,
}

/// Hub-side fetch + local merge — used when no *open* PR exists for the
/// branch. Steps:
/// 1. If the branch never made it to origin, refuse — that's a workflow
///    contract violation: `merge` runs after `push_branch` (or after the
///    user pushed the branch some other way). The error names the missing
///    ref so the operator can fix it. (A branch already *merged and deleted*
///    is caught earlier by the MERGED-PR check in [`merge`], so it never
///    reaches this refusal.)
/// 2. `git fetch origin <target> <branch>` so we have the latest tips.
/// 3. If the branch has no commits beyond `origin/<target>`, it is already
///    integrated (an ancestor of the target) — return
///    [`HubMerge::AlreadyIntegrated`] so the transition proceeds, rather than
///    erroring or recording yesterday's HEAD as a "merge SHA."
/// 4. Run `git merge --<strategy>` against `origin/<branch>` in a
///    throwaway temp worktree detached at `origin/<target>` — the same
///    isolation [`restack`] uses. Each concurrent merge gets its own
///    index and working tree, so two tasks merging at once can't
///    interleave git state in the shared work_dir, and the hub's
///    checked-out branch never moves (matching the ViaPr path, which
///    doesn't touch the local checkout either). For `--squash`, follow
///    with a commit since `--squash` only stages — but if the squash stages
///    nothing (the branch's content is already on the target under another
///    SHA), return [`HubMerge::AlreadyIntegrated`] instead of failing on the
///    empty commit.
/// 5. Push the resulting tip to `origin/<target>` and return its SHA.
///
/// The hub's local `<target>` branch ref is deliberately left alone:
/// integration is a remote-side fact, and every consumer (probe,
/// restack, the next merge) re-fetches `origin/<target>` before acting.
/// If a concurrent merge lands on the target between our fetch and our
/// push, the push is rejected as a non-fast-forward — re-running the
/// action re-fetches and re-merges on top of the freshly landed tip.
fn merge_hub_side(
    host: &Host,
    wt: &str,
    branch: &str,
    target: &str,
    strategy: MergeStrategy,
    task_id: &str,
) -> Result<HubMerge> {
    merge_via_origin(host, wt, branch, target, strategy, task_id, None, None)
}

/// [`merge_hub_side`], held to `pin` and to the `reviewed` commit when there
/// are. Then the tips are read once after the fetch, and the commits compared
/// with them are the ones merged, whatever else fetches meanwhile. A branch
/// that has to be rebased is rebased only for the merge, and stays as it is on
/// origin.
#[allow(clippy::too_many_arguments)]
fn merge_via_origin(
    host: &Host,
    wt: &str,
    branch: &str,
    target: &str,
    strategy: MergeStrategy,
    task_id: &str,
    pin: Option<&GitLandingPin>,
    reviewed: Option<&str>,
) -> Result<HubMerge> {
    // Probe `origin` for the branch *before* fetching so we can surface
    // the workflow-contract violation directly. A bare `git fetch
    // origin <branch>` against a missing ref dies with `couldn't find
    // remote ref <branch>`, which is accurate but doesn't tell the
    // operator the action they need to run.
    if !remote_branch_exists(host, wt, branch)? {
        return Err(Error::Other(format!(
            "branch `{branch}` is not on origin — run the `push_branch` action \
             first, or push the branch manually and retry"
        )));
    }

    if pin.is_some() || reviewed.is_some() {
        let (branch_tip, target_tip) = fetch_tips(host, wt, branch, target)?;
        if let Some(reviewed) = reviewed {
            check_reviewed(branch, &branch_tip, reviewed)?;
        }
        let source = match pin {
            Some(pin) => {
                checked_landing(host, wt, branch, &branch_tip, target, &target_tip, task_id, pin)?
            }
            None => reviewed_landing(host, wt, branch, &branch_tip, target, &target_tip, task_id)?,
        };
        return match source {
            Some(source) => merge_tips_and_push(
                host, wt, &source, &target_tip, branch, target, strategy, task_id, pin,
            ),
            None => Ok(HubMerge::AlreadyIntegrated),
        };
    }

    run_or_command_err(
        host,
        wt,
        &["git", "fetch", "origin", "--", target, branch],
        || format!("git -C {wt} fetch origin -- {target} {branch}"),
    )?;

    // Idempotency: no commits beyond target means the branch is already an
    // ancestor of it — its work is integrated. Report the no-op so the
    // transition proceeds (delete_branch runs, the card advances) instead of
    // failing and stranding a task whose change already shipped.
    let ahead = run_capture_stdout(
        host,
        wt,
        &[
            "git",
            "rev-list",
            "--count",
            &format!("origin/{target}..origin/{branch}"),
        ],
    )?;
    if ahead.trim() == "0" {
        return Ok(HubMerge::AlreadyIntegrated);
    }

    // Ancestry guard: refuse to squash-merge a branch cut from the wrong
    // base. A branch whose history diverges from `origin/<target>` (a
    // subtask branched off `main` instead of its feature branch) can revert
    // sibling subtasks already integrated on the target when squashed in —
    // corruption a green zen probe does not catch. Auto-rebase it onto the
    // target when that lands cleanly, otherwise reject rather than merge a
    // wrong-base branch. `merge()` stays in handoff on the error.
    ensure_branch_descends_from_target(host, wt, branch, target, task_id)?;

    merge_tips_and_push(
        host,
        wt,
        &format!("origin/{branch}"),
        &format!("origin/{target}"),
        branch,
        target,
        strategy,
        task_id,
        None,
    )
}

/// Fetch `branch` and `target` from origin and return the commits they are at.
/// The refspecs are spelled out so the answer is what origin holds now, however
/// the clone's own fetch settings are narrowed.
fn fetch_tips(host: &Host, wt: &str, branch: &str, target: &str) -> Result<(String, String)> {
    let tracking = |name: &str| format!("refs/remotes/origin/{name}");
    let refspec = |name: &str| format!("+refs/heads/{name}:{}", tracking(name));
    let (branch_spec, target_spec) = (refspec(branch), refspec(target));
    run_or_command_err(
        host,
        wt,
        &["git", "fetch", "-q", "origin", "--", &target_spec, &branch_spec],
        || format!("git -C {wt} fetch -q origin -- {target_spec} {branch_spec}"),
    )?;
    let tip = |name: &str| {
        rev_parse_commit(host, wt, &tracking(name))?.ok_or_else(|| {
            Error::Other(format!("`origin/{name}` isn't in the hub checkout {wt} after a fetch"))
        })
    };
    Ok((tip(branch)?, tip(target)?))
}

/// The tree of commit `rev`.
fn tree_of(host: &Host, wt: &str, rev: &str) -> Result<String> {
    let tree = run_capture_stdout(host, wt, &["git", "rev-parse", &format!("{rev}^{{tree}}")])?;
    Ok(tree.trim().to_string())
}

/// Hold a merge of `branch_tip` into `target_tip` to `pin`, before any branch
/// moves. Returns the commit to merge: `branch_tip`, or a rebase of it when it
/// doesn't descend from the target. `None` when the checked work is on the
/// target already.
#[allow(clippy::too_many_arguments)]
fn checked_landing(
    host: &Host,
    wt: &str,
    branch: &str,
    branch_tip: &str,
    target: &str,
    target_tip: &str,
    task_id: &str,
    pin: &GitLandingPin,
) -> Result<Option<String>> {
    pin.check_branch(branch, branch_tip)?;
    let nothing_to_merge = is_ancestor(host, wt, branch_tip, target_tip)?
        || local::content_already_in(host, wt, branch_tip, target_tip);
    if nothing_to_merge && pin.landed_already(branch_tip, &tree_of(host, wt, target_tip)?) {
        return Ok(None);
    }
    pin.check_target(target, target_tip)?;
    if nothing_to_merge || is_ancestor(host, wt, target_tip, branch_tip)? {
        return Ok(Some(branch_tip.to_string()));
    }
    local::rebase_detached(host, wt, branch, branch_tip, target, target_tip, task_id).map(Some)
}

/// The commit to merge for a branch held to the reviewed commit `branch_tip`
/// (already checked) into `target_tip`: the tip itself, or a rebase of it when
/// it doesn't descend from the target. `None` when its work is on the target
/// already. Nothing here moves a branch.
fn reviewed_landing(
    host: &Host,
    wt: &str,
    branch: &str,
    branch_tip: &str,
    target: &str,
    target_tip: &str,
    task_id: &str,
) -> Result<Option<String>> {
    if is_ancestor(host, wt, branch_tip, target_tip)?
        || local::content_already_in(host, wt, branch_tip, target_tip)
    {
        return Ok(None);
    }
    if is_ancestor(host, wt, target_tip, branch_tip)? {
        return Ok(Some(branch_tip.to_string()));
    }
    local::rebase_detached(host, wt, branch, branch_tip, target, target_tip, task_id).map(Some)
}

/// Merge `source` into `base` in a throwaway worktree and push the result to
/// `target` on origin. The two are the tips of `branch` and `target`.
#[allow(clippy::too_many_arguments)]
fn merge_tips_and_push(
    host: &Host,
    wt: &str,
    source: &str,
    base: &str,
    branch: &str,
    target: &str,
    strategy: MergeStrategy,
    task_id: &str,
    pin: Option<&GitLandingPin>,
) -> Result<HubMerge> {
    let tmp_path = unique_temp_worktree_path("merge", task_id);
    // git worktree add refuses to overwrite an existing path. Clean up
    // any stale dir from a previous crashed merge before we re-add.
    let _ = std::fs::remove_dir_all(&tmp_path);
    let tmp = tmp_path.to_string_lossy().into_owned();
    run_or_command_err(
        host,
        wt,
        &["git", "worktree", "add", "--detach", &tmp, base],
        || format!("git -C {wt} worktree add --detach {tmp} {base}"),
    )?;

    let merged =
        merge_and_push_in_worktree(host, &tmp, source, base, branch, target, strategy, task_id, pin);

    // Tear the worktree down regardless of outcome — a conflicted merge
    // must not leak a half-merged tree into $TMPDIR. Best-effort, same
    // as restack: the merge result (or its error) is what the caller
    // gets either way.
    let _ = run_in_dir(host, wt, &["git", "worktree", "remove", "--force", &tmp]);
    let _ = std::fs::remove_dir_all(&tmp_path);

    merged
}

/// The mutating half of [`merge_tips_and_push`], run entirely inside the
/// throwaway worktree at `tmp` (detached at `base`). Split
/// out so the caller can tear the worktree down on every exit path
/// without repeating the cleanup before each `?`.
#[allow(clippy::too_many_arguments)]
fn merge_and_push_in_worktree(
    host: &Host,
    tmp: &str,
    source: &str,
    base: &str,
    branch: &str,
    target: &str,
    strategy: MergeStrategy,
    task_id: &str,
    pin: Option<&GitLandingPin>,
) -> Result<HubMerge> {
    let merged = merge_into_worktree(host, tmp, source, base, branch, strategy, task_id)?;
    if let Some(pin) = pin {
        pin.check_result(branch, &tree_of(host, tmp, "HEAD")?)?;
    }
    if !merged {
        return Ok(HubMerge::AlreadyIntegrated);
    }

    run_or_command_err(
        host,
        tmp,
        &["git", "push", "origin", &format!("HEAD:{target}")],
        || format!("git -C {tmp} push origin HEAD:{target}"),
    )?;

    worktree_head(host, tmp).map(HubMerge::Merged)
}

/// `git rev-parse HEAD` in `tmp`, refusing an empty answer.
fn worktree_head(host: &Host, tmp: &str) -> Result<String> {
    let sha = run_capture_stdout(host, tmp, &["git", "rev-parse", "HEAD"])?
        .trim()
        .to_string();
    if sha.is_empty() {
        return Err(Error::Other(format!(
            "post-merge `git rev-parse HEAD` returned empty output in {tmp}"
        )));
    }
    Ok(sha)
}

/// Merge `source` (the branch's tip, `origin/<branch>` or `refs/heads/<branch>`)
/// into the worktree at `tmp`, which is detached at `base` (the target's tip),
/// with `strategy`, and commit. `Ok(false)` when there was nothing to merge:
/// the branch's content is already on the target. Shared by the hub-side path
/// (which pushes the result to origin) and the local path (which moves the
/// local target ref).
fn merge_into_worktree(
    host: &Host,
    tmp: &str,
    source: &str,
    base: &str,
    branch: &str,
    strategy: MergeStrategy,
    task_id: &str,
) -> Result<bool> {
    match strategy {
        MergeStrategy::Squash => {
            run_or_command_err(
                host,
                tmp,
                &["git", "merge", "--squash", source],
                || format!("git -C {tmp} merge --squash {source}"),
            )?;
            // Idempotency: if `--squash` staged nothing, the branch's content
            // is already on the target (it landed earlier under a different
            // SHA — e.g. a prior `zen pr-merge`). Committing here would fail
            // with "nothing to commit" and strand the card; report the no-op
            // instead so the transition proceeds. This backstops the
            // MERGED-PR check in `merge` and works even for non-GitHub
            // projects where no PR exists to probe.
            if !worktree_has_staged_changes(host, tmp)? {
                return Ok(false);
            }
            // `--squash` only stages; we still owe a commit. Title it after
            // the branch's *first* commit — the feature it introduces — not
            // whichever commit happened to land last. A bounce-and-rework
            // cycle (feature commit + later fix-up) must not retitle the
            // merged change after the fix-up, mirroring the PR path's pinned
            // `--subject`. Fall back to the legacy `shelbi merge` shape only
            // if the first subject can't be read (it always can here: the
            // branch is ahead of the target and staged changes exist).
            let msg = first_commit_subject(host, tmp, base, source)?
                .unwrap_or_else(|| format!("shelbi: merge {task_id} from {branch}"));
            run_or_command_err(host, tmp, &["git", "commit", "-m", &msg], || {
                format!("git -C {tmp} commit -m \"{msg}\"")
            })?;
        }
        MergeStrategy::Merge => {
            // `--no-ff` forces a merge commit even when the branch could
            // fast-forward — the spec's "Merge" strategy explicitly
            // preserves the branch's commits *plus* a merge commit on
            // top, which is what `gh pr merge --merge` produces on
            // GitHub. `--no-edit` keeps git from launching $EDITOR; the
            // default `Merge branch '…'` message stays.
            run_or_command_err(
                host,
                tmp,
                &["git", "merge", "--no-ff", "--no-edit", source],
                || format!("git -C {tmp} merge --no-ff {source}"),
            )?;
        }
        MergeStrategy::Rebase => unreachable!("rejected upstream by require_supported_strategy"),
    }
    Ok(true)
}

/// Whether the worktree at `tmp` has anything staged in its index. Used after
/// `git merge --squash` to distinguish a real merge (changes to commit) from
/// an already-integrated no-op (nothing staged). `git diff --cached --quiet`
/// exits 0 when the index matches HEAD and 1 when it differs, so a
/// non-success exit means there *are* staged changes.
fn worktree_has_staged_changes(host: &Host, tmp: &str) -> Result<bool> {
    let out = run_in_dir(host, tmp, &["git", "diff", "--cached", "--quiet"])?;
    Ok(!out.status.success())
}

/// Subject of the *first* (oldest) commit the branch adds over the target —
/// the feature it introduces. Used to title the hub-side squash commit so a
/// feature-plus-fixup branch keeps the feature's title rather than the fix-up
/// commit that landed last. `base` and `source` are the target's and the
/// branch's tips (`origin/<target>` and `origin/<branch>` on the hub-side
/// path); the range `base..source` is exactly the commits the caller already
/// counted as "ahead". Returns `None` only when the range is somehow empty
/// (every reachable commit already on the target), letting the caller fall
/// back to a generic message.
fn first_commit_subject(
    host: &Host,
    tmp: &str,
    base: &str,
    source: &str,
) -> Result<Option<String>> {
    let range = format!("{base}..{source}");
    // `--reverse` puts the oldest commit first; take its subject.
    let out = run_capture_stdout(
        host,
        tmp,
        &["git", "log", "--reverse", "--no-merges", "--format=%s", &range],
    )?;
    Ok(out.lines().next().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
}

/// Ancestry guard for [`merge_hub_side`]: refuse to squash-merge a branch
/// that was cut from the wrong base.
///
/// A subtask branched off `main` (rather than its feature branch) diverges
/// from `origin/<target>`: `origin/<target>` is *not* an ancestor of
/// `origin/<branch>`. Squash-merging it as-is folds the branch's stale view
/// of the target back in, which can **revert sibling subtasks** already
/// integrated on the target — corruption a green zen probe does not catch
/// (the "probe green can hide sibling revert" failure class).
///
/// Remedy, in order:
/// 1. If `origin/<branch>` already descends from `origin/<target>`, return
///    immediately — no spurious rebase, no force-push.
/// 2. Otherwise auto-rebase the branch onto `origin/<target>` in a
///    throwaway worktree (the same isolation the merge itself uses) and,
///    when it lands cleanly, force-push the corrected history back so the
///    follow-on squash merges only the branch's own commits. Re-verify the
///    descendant relationship before returning `Ok`.
/// 3. If the rebase conflicts, refuse with a loud [`Error`] naming the
///    branch and target. The caller propagates it, so `merge()` leaves the
///    task in handoff rather than merging a wrong-base branch.
fn ensure_branch_descends_from_target(
    host: &Host,
    wt: &str,
    branch: &str,
    target: &str,
    task_id: &str,
) -> Result<()> {
    if branch_descends_from_target(host, wt, branch, target)? {
        return Ok(());
    }

    // Wrong-base branch. Rebase it onto origin/<target> in a throwaway
    // worktree checked out at the branch tip, then push the corrected
    // history. The worktree is torn down on every exit path so a conflicted
    // rebase can't leak a half-rebased tree into $TMPDIR — same discipline
    // as [`merge_hub_side`] and [`restack`].
    let origin_branch = format!("origin/{branch}");
    let tmp_path = unique_temp_worktree_path("merge-rebase", task_id);
    let _ = std::fs::remove_dir_all(&tmp_path);
    let tmp = tmp_path.to_string_lossy().into_owned();
    run_or_command_err(
        host,
        wt,
        &["git", "worktree", "add", "--detach", &tmp, &origin_branch],
        || format!("git -C {wt} worktree add --detach {tmp} {origin_branch}"),
    )?;

    let rebased = rebase_branch_onto_target(host, wt, &tmp, branch, target);

    let _ = run_in_dir(host, wt, &["git", "worktree", "remove", "--force", &tmp]);
    let _ = std::fs::remove_dir_all(&tmp_path);

    rebased
}

/// The mutating half of [`ensure_branch_descends_from_target`], run inside
/// the throwaway worktree `tmp` (checked out at `origin/<branch>`). Split
/// out so the caller can tear the worktree down on every exit path.
///
/// Aborts a conflicted rebase before returning so `git worktree remove`
/// sees a clean tree, and converts the conflict into a loud error that
/// names both branch and target.
fn rebase_branch_onto_target(
    host: &Host,
    wt: &str,
    tmp: &str,
    branch: &str,
    target: &str,
) -> Result<()> {
    let origin_target = format!("origin/{target}");
    let rebase = run_in_dir(host, tmp, &["git", "rebase", &origin_target])?;
    if !rebase.status.success() {
        // Abort so the worktree is clean for the remove that follows.
        let _ = run_in_dir(host, tmp, &["git", "rebase", "--abort"]);
        // The tip the branch has to be rebased onto, so the worker told to do
        // it by hand knows which parent commit it is chasing.
        let target_tip = run_capture_stdout(host, tmp, &["git", "rev-parse", &origin_target])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        return Err(Error::RebaseConflict {
            branch: branch.to_string(),
            target: target.to_string(),
            target_tip,
        });
    }

    // Push the corrected history. --force-with-lease without an expected
    // SHA leases against our local origin/<branch> ref (just read to build
    // the worktree above), so a race between that read and this push is the
    // only way the lease fails — exactly the case we want to refuse.
    let push = run_in_dir(
        host,
        tmp,
        &[
            "git",
            "push",
            &format!("--force-with-lease={branch}"),
            "origin",
            "--",
            &format!("HEAD:{branch}"),
        ],
    )?;
    if !push.status.success() {
        return Err(Error::Command {
            cmd: format!("git -C {tmp} push --force-with-lease={branch} origin HEAD:{branch}"),
            status: push.status.to_string(),
            stderr: String::from_utf8_lossy(&push.stderr).into_owned(),
        });
    }

    // Re-fetch the branch (the push already advanced the shared
    // remote-tracking ref, but fetch keeps the invariant explicit) and
    // re-verify. If the rebase somehow didn't produce a descendant — e.g.
    // `origin/<target>` moved under a concurrent merge — refuse rather than
    // merge on a stale assumption; the operator can retry against the new
    // tip.
    run_or_command_err(host, wt, &["git", "fetch", "origin", "--", branch], || {
        format!("git -C {wt} fetch origin -- {branch}")
    })?;
    if !branch_descends_from_target(host, wt, branch, target)? {
        return Err(Error::Other(format!(
            "branch `{branch}` still does not descend from `{target}` after an \
             auto-rebase (did `{target}` move under a concurrent merge?) — \
             refusing to squash-merge; retry the merge"
        )));
    }
    Ok(())
}

/// Whether `origin/<target>` is an ancestor of `origin/<branch>` — i.e. the
/// branch descends from the merge target. `git merge-base --is-ancestor A
/// B` exits 0 when A is an ancestor of B, 1 when it is not, and >1 on a
/// real error (bad object, broken repo). Surface the last as an error
/// rather than silently reading it as "not a descendant."
fn branch_descends_from_target(host: &Host, wt: &str, branch: &str, target: &str) -> Result<bool> {
    let origin_target = format!("origin/{target}");
    let origin_branch = format!("origin/{branch}");
    let out = run_in_dir(
        host,
        wt,
        &[
            "git",
            "merge-base",
            "--is-ancestor",
            &origin_target,
            &origin_branch,
        ],
    )?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(Error::Command {
            cmd: format!(
                "git -C {wt} merge-base --is-ancestor origin/{target} origin/{branch}"
            ),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }),
    }
}

/// v1 of the `merge` action supports `squash` and `merge`. `rebase` is
/// reserved (see Plans/workflows.md §12 "Action set"); reject it loudly
/// rather than silently picking one of the other strategies.
fn require_supported_strategy(strategy: MergeStrategy) -> Result<MergeStrategy> {
    match strategy {
        MergeStrategy::Squash | MergeStrategy::Merge => Ok(strategy),
        MergeStrategy::Rebase => Err(Error::Other(
            "merge action does not support `merge_strategy: rebase` yet — \
             set `git.merge_strategy` to `squash` or `merge` in the project \
             or workflow YAML"
                .into(),
        )),
    }
}

/// `run_in_dir` + convert a non-zero status into [`Error::Command`] using
/// a caller-supplied `cmd` description. Sugar to keep the merge orchestration
/// readable.
fn run_or_command_err<F>(host: &Host, wt: &str, argv: &[&str], cmd_for_err: F) -> Result<()>
where
    F: FnOnce() -> String,
{
    let out = run_in_dir(host, wt, argv)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: cmd_for_err(),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(())
}

/// `run_in_dir` and return stdout as an owned String, surfacing failures
/// as [`Error::Command`]. Sugar for the merge orchestration's read
/// commands.
fn run_capture_stdout(host: &Host, wt: &str, argv: &[&str]) -> Result<String> {
    let out = run_in_dir(host, wt, argv)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: argv.join(" "),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Close any open PR for the task's branch on the hub.
///
/// Returns `Some(pr_number)` when a PR was closed, `None` when no open PR
/// existed for the branch (the spec's "no-op if none open" case).
pub fn close_pr(project: &Project, task: &Issue) -> Result<Option<u64>> {
    let (host, dir) = locate_hub_workdir(project)?;
    let wt = dir.to_string_lossy().into_owned();
    if !hosting_at(project, &dir).on_github() {
        return Ok(None);
    }
    let branch = require_branch(task)?;

    let Some(num) = lookup_open_pr(&host, &wt, &branch)? else {
        return Ok(None);
    };
    let num_str = num.to_string();
    let out = run_in_dir(&host, &wt, &["gh", "pr", "close", &num_str])?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("gh pr close {num_str}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    crate::pr_record::note_finished(project, num, Some(&branch), PrState::Closed);
    Ok(Some(num))
}

/// Delete the task's branch from origin and from the hub's local refs.
///
/// Returns [`DeleteOutcome::NotPresent`] when the branch is already gone in
/// both places (idempotent).
///
/// **Worktree-held branches.** A branch checked out in a linked worktree
/// can't be `git branch -D`'d — git refuses. How that gates the delete
/// depends on which slot holds it:
///
/// - A **non-review** (dev) workspace actively holding the branch skips the
///   delete entirely ([`DeleteOutcome::Skipped`]) — yanking a branch out from
///   under live work would force that workspace into a detached HEAD on its
///   next fetch, and the branch is replaced naturally on its next dispatch.
/// - A **review** slot holding the branch is the accept path: the work is
///   merged and the slot is being torn down, so `origin/<branch>` must still
///   go. The remote delete runs; only the local `git branch -D` defers (the
///   ref is cleaned when the slot frees), reported as
///   [`DeleteOutcome::RemoteDeletedLocalDeferred`]. Without this, an accepted
///   task's branch stayed on origin forever (`gh` warned `cannot delete
///   branch … used by worktree` and the whole delete no-op'd).
pub fn delete_branch(project: &Project, task: &Issue) -> Result<DeleteOutcome> {
    delete_branch_with(project, task, false)
}

/// [`delete_branch`], unless the branch holds the only copy of some commits:
/// commits that no other branch, remote branch or tag reaches. Then nothing is
/// deleted and the outcome is [`DeleteOutcome::KeptOnlyCopy`].
///
/// For an edge that deletes a branch without merging it first (canceling a
/// card), where the branch's commits may exist nowhere else. A merge edge uses
/// [`delete_branch`]: a squash merge leaves the branch's commits reachable from
/// nothing but the branch, though their change is on the target.
///
/// When origin has the branch it's fetched first, so commits pushed from
/// another machine count. A check that can't finish keeps the branch.
pub fn delete_branch_keeping_only_copy(project: &Project, task: &Issue) -> Result<DeleteOutcome> {
    delete_branch_with(project, task, true)
}

fn delete_branch_with(project: &Project, task: &Issue, keep_only_copy: bool) -> Result<DeleteOutcome> {
    crate::git::require_git(project)?;
    let branch = require_branch(task)?;

    let holder = workspace_holding_branch(project, &branch)?;
    // A dev slot actively holding the branch blocks the whole delete; a review
    // slot only defers the local ref (the remote delete still runs below).
    let holder_is_review = holder.as_deref().is_some_and(|name| {
        project
            .workspace(name)
            .is_some_and(|ws| project.effective_tags(ws).contains("review"))
    });
    if let Some(ref workspace_name) = holder {
        if !holder_is_review {
            return Ok(DeleteOutcome::Skipped {
                reason: format!("branch is checked out in workspace `{workspace_name}`"),
            });
        }
    }

    if let Some(child_id) = deferred_multi_parent_child_needing_branch(project, task, &branch) {
        return Ok(DeleteOutcome::Skipped {
            reason: format!("restack-deferred:needed-by={child_id}"),
        });
    }

    let (host, dir) = locate_hub_workdir(project)?;
    let wt = dir.to_string_lossy().into_owned();

    let local_present = local_branch_exists(&host, &wt, &branch)?;
    // No remote: the local ref is the only copy to remove.
    let remote_present =
        hosting_at(project, &dir).has_origin() && remote_branch_exists(&host, &wt, &branch)?;
    if !local_present && !remote_present {
        return Ok(DeleteOutcome::NotPresent);
    }

    if keep_only_copy {
        let commits = commits_only_on_branch(&host, &wt, &branch, local_present, remote_present)?;
        if commits > 0 {
            return Ok(DeleteOutcome::KeptOnlyCopy { commits });
        }
    }

    if remote_present {
        let out = run_in_dir(
            &host,
            &wt,
            &["git", "push", "origin", "--delete", "--", &branch],
        )?;
        if !out.status.success() {
            // Race: the remote branch was removed between our probe and
            // the push (e.g. by a concurrent `gh pr merge --delete-branch`).
            // git reports `remote ref does not exist` and exits non-zero;
            // for an idempotent primitive that's a benign success.
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            if !stderr.contains("remote ref does not exist") {
                return Err(Error::Command {
                    cmd: format!("git -C {wt} push origin --delete -- {branch}"),
                    status: out.status.to_string(),
                    stderr,
                });
            }
        }
    }

    // A review slot still has the branch checked out, so `git branch -D` from
    // the hub would fail (`cannot delete branch … checked out at <worktree>`).
    // The remote is gone; defer the local ref for the slot to clean up.
    if let Some(workspace_name) = holder {
        return Ok(DeleteOutcome::RemoteDeletedLocalDeferred {
            workspace: workspace_name,
        });
    }

    if local_present {
        let out = run_in_dir(&host, &wt, &["git", "branch", "-D", "--", &branch])?;
        if !out.status.success() {
            return Err(Error::Command {
                cmd: format!("git -C {wt} branch -D -- {branch}"),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
    }

    Ok(DeleteOutcome::Deleted)
}

/// How many commits on `branch` (the hub's ref and origin's) no other branch,
/// remote branch or tag reaches: the commits deleting the branch would lose.
///
/// Origin's copy is fetched into `refs/remotes/origin/<branch>` first. A
/// worktree's detached `HEAD` doesn't count as a copy: it moves on with the
/// workspace's next issue.
fn commits_only_on_branch(
    host: &Host,
    wt: &str,
    branch: &str,
    local_present: bool,
    remote_present: bool,
) -> Result<usize> {
    let remote_ref = format!("refs/remotes/origin/{branch}");
    if remote_present {
        let refspec = format!("+refs/heads/{branch}:{remote_ref}");
        let out = run_in_dir(host, wt, &["git", "fetch", "--quiet", "origin", &refspec])?;
        if !out.status.success() {
            return Err(Error::Command {
                cmd: format!("git -C {wt} fetch origin {refspec}"),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
    }
    let mut tips = Vec::new();
    if local_present {
        tips.push(format!("refs/heads/{branch}"));
    }
    if remote_present {
        tips.push(remote_ref);
    }
    if tips.is_empty() {
        return Ok(0);
    }
    // `--exclude` takes the short name for `--branches` / `--remotes`, and
    // applies only to the option right after it. A ref name can't hold a glob
    // character, so the branch name matches only itself.
    let not_local = format!("--exclude={branch}");
    let not_remote = format!("--exclude=origin/{branch}");
    let mut argv = vec!["git", "rev-list", "--count"];
    argv.extend(tips.iter().map(String::as_str));
    argv.extend([
        "--not",
        &not_local,
        "--branches",
        &not_remote,
        "--remotes",
        "--tags",
    ]);
    let out = run_in_dir(host, wt, &argv)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("git -C {wt} {}", argv[1..].join(" ")),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim().parse().map_err(|_| {
        Error::Other(format!("git rev-list --count printed `{}`, not a count", text.trim()))
    })
}

fn deferred_multi_parent_child_needing_branch(
    project: &Project,
    parent_task: &Issue,
    parent_branch: &str,
) -> Option<String> {
    let tasks = shelbi_state::issue_store_for_project(project)
        .and_then(|s| s.list())
        .ok()?;
    tasks
        .iter()
        .map(|tf| &tf.task)
        .find(|child| {
            child.column != Column::done()
                && child.depends_on.len() > 1
                && child.depends_on.iter().any(|id| id == &parent_task.id)
                && !unfinished_multi_parent_deps(child, &tasks, &parent_task.id).is_empty()
                && multi_parent_restack_cutoff(child, &tasks).as_deref() == Some(parent_branch)
        })
        .map(|child| child.id.clone())
}

// ---------------------------------------------------------------------------
// helpers

fn require_branch(task: &Issue) -> Result<String> {
    let branch = task.branch.clone().ok_or_else(|| {
        Error::Other(format!(
            "task `{}` has no branch — populate `branch:` in its frontmatter \
             before running this action",
            task.id
        ))
    })?;
    // `save_task` validates `branch:` at write time, but frontmatter can
    // be edited out of band — re-check before the value reaches git argv,
    // where a dashed name would be parsed as an option.
    validate_branch(&branch).map_err(|e| Error::Other(format!("task `{}`: {e}", task.id)))?;
    Ok(branch)
}

/// Return the name of the first workspace whose worktree has `branch` checked
/// out, or `None` if no workspace is holding it. Workspaces whose worktree
/// doesn't exist yet are silently skipped — they can't be holding any
/// branch.
fn workspace_holding_branch(project: &Project, branch: &str) -> Result<Option<String>> {
    for workspace in &project.workspaces {
        let Some(machine) = project.machine(&workspace.machine) else {
            // Misconfiguration — `validate_workspaces` already rejects this
            // shape on project load, so we can defensively skip it here
            // without short-circuiting the whole delete on an unrelated
            // YAML typo.
            continue;
        };
        let host = machine.host();
        let wt = workspace_worktree(machine, workspace);
        match worktree_branch(&host, &wt.to_string_lossy())? {
            Some(b) if b == branch => return Ok(Some(workspace.name.clone())),
            _ => {}
        }
    }
    Ok(None)
}

/// Return the current branch name in `wt`, or `None` if the worktree
/// doesn't exist yet (a fresh workspace that's never been dispatched) or is
/// in a detached HEAD state.
fn worktree_branch(host: &Host, wt: &str) -> Result<Option<String>> {
    let out = run_in_dir(host, wt, &["git", "rev-parse", "--abbrev-ref", "HEAD"])?;
    if !out.status.success() {
        // No worktree, no git repo, or read failure — none of which means
        // "this workspace is holding our branch." Treat as "nothing to skip
        // here" rather than failing the delete.
        return Ok(None);
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() || s == "HEAD" {
        // Detached HEAD: the branch ref doesn't gate the delete, so
        // we don't need to know what commit they're on.
        return Ok(None);
    }
    Ok(Some(s))
}

fn local_branch_exists(host: &Host, wt: &str, branch: &str) -> Result<bool> {
    let ref_name = format!("refs/heads/{branch}");
    let out = run_in_dir(
        host,
        wt,
        &["git", "rev-parse", "--verify", "--quiet", &ref_name],
    )?;
    match out.status.code() {
        // Ref resolves → the branch exists.
        Some(0) => Ok(true),
        // `--verify --quiet` exits 1 with no output when the ref simply
        // doesn't resolve — that's the genuine "branch absent" answer.
        Some(1) => Ok(false),
        // Anything else — notably 128 (not a git repo / bad worktree /
        // corrupt refs) — is a real failure, not "no such branch".
        // Reporting it as absent would let `delete_branch` mis-route on a
        // broken repo; surface it instead.
        _ => Err(Error::Command {
            cmd: format!("git -C {wt} rev-parse --verify --quiet {ref_name}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }),
    }
}

fn remote_branch_exists(host: &Host, wt: &str, branch: &str) -> Result<bool> {
    let out = run_in_dir(host, wt, &["git", "ls-remote", "--heads", "origin", branch])?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("git -C {wt} ls-remote --heads origin {branch}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    // ls-remote prints one `<sha>\t<ref>` line per match, or empty when
    // the ref doesn't exist on the remote.
    Ok(!String::from_utf8_lossy(&out.stdout).trim().is_empty())
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use crate::repo_snapshot::Snapshot;
    use super::*;
    use shelbi_core::{
        AgentRunnerSpec, Column, HeartbeatConfig, Machine, MachineKind, OrchestratorSpec,
        WorkspaceSpec, ZenConfig,
    };
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::process::Command;

    // --- DeleteOutcome wire format -----------------------------------------

    #[test]
    fn delete_outcome_as_line_is_prefix_keyed() {
        assert_eq!(DeleteOutcome::Deleted.as_line(), "deleted");
        assert_eq!(DeleteOutcome::NotPresent.as_line(), "not-present");
        let line = DeleteOutcome::Skipped {
            reason: "branch is checked out in workspace `alice`".into(),
        }
        .as_line();
        assert!(line.starts_with("skipped:"));
        assert!(line.contains("alice"));
        assert!(!line.contains('\n'));
        assert_eq!(
            DeleteOutcome::RemoteDeletedLocalDeferred {
                workspace: "review-1".into()
            }
            .as_line(),
            "remote-deleted-local-deferred:review-1"
        );
    }

    #[test]
    fn delete_outcome_skipped_flattens_newlines() {
        let line = DeleteOutcome::Skipped {
            reason: "first line\nsecond".into(),
        }
        .as_line();
        assert!(!line.contains('\n'));
    }

    // --- require_branch contract ------------------------------------------

    fn bare_task(id: &str) -> Issue {
        let now = chrono::Utc::now();
        Issue {
            id: id.into(),
            title: id.into(),
            column: Column::in_progress(),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            params: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn require_branch_errors_when_task_has_none() {
        let t = bare_task("orphan");
        let err = require_branch(&t).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("orphan"), "{msg}");
        assert!(msg.contains("branch"), "{msg}");
    }

    #[test]
    fn require_branch_returns_branch_when_present() {
        let mut t = bare_task("ok");
        t.branch = Some("shelbi/ok".into());
        assert_eq!(require_branch(&t).unwrap(), "shelbi/ok");
    }

    #[test]
    fn require_branch_rejects_git_option_shaped_values() {
        // `save_task` already rejects these at write time, but frontmatter
        // can be edited out of band — the action layer is the last stop
        // before git argv.
        for bad in ["--delete", "-f", "HEAD:other", "a b"] {
            let mut t = bare_task("evil");
            t.branch = Some(bad.into());
            let err = require_branch(&t).unwrap_err();
            assert!(err.to_string().contains("invalid branch"), "{bad}: {err}");
        }
    }

    // --- git-backed primitives against fixture repos ----------------------

    fn run_git(cwd: &std::path::Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(cwd)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed in {}", cwd.display());
    }

    /// Build a tiny fixture repo with a `main` branch and an extra
    /// `feature` branch. Returns the repo path.
    fn fixture_repo_with_feature() -> (tempfile::TempDir, PathBuf) {
        static REPO: OnceLock<Snapshot> = OnceLock::new();
        let tmp = REPO
            .get_or_init(|| {
                Snapshot::of(|repo| {
                    run_git(repo, &["init", "-q", "-b", "main", "."]);
                    run_git(repo, &["config", "user.email", "test@example.com"]);
                    run_git(repo, &["config", "user.name", "Test"]);
                    std::fs::write(repo.join("README.md"), "hi\n").unwrap();
                    run_git(repo, &["add", "README.md"]);
                    run_git(repo, &["commit", "-q", "-m", "init"]);
                    run_git(repo, &["branch", "feature"]);
                })
            })
            .write_out();
        let repo = tmp.path().to_path_buf();
        (tmp, repo)
    }

    #[test]
    fn local_branch_exists_finds_present_and_missing() {
        let (_tmp, repo) = fixture_repo_with_feature();
        let wt = repo.to_string_lossy().into_owned();
        assert!(local_branch_exists(&Host::Local, &wt, "main").unwrap());
        assert!(local_branch_exists(&Host::Local, &wt, "feature").unwrap());
        assert!(!local_branch_exists(&Host::Local, &wt, "nope").unwrap());
    }

    #[test]
    fn worktree_branch_returns_current_branch() {
        let (_tmp, repo) = fixture_repo_with_feature();
        let wt = repo.to_string_lossy().into_owned();
        assert_eq!(
            worktree_branch(&Host::Local, &wt).unwrap().as_deref(),
            Some("main"),
        );
    }

    #[test]
    fn worktree_branch_returns_none_for_missing_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist");
        let wt = missing.to_string_lossy().into_owned();
        // No git repo here — the helper must report "no branch" rather
        // than error, so the delete probe can keep looking at the
        // remaining workspaces.
        assert_eq!(worktree_branch(&Host::Local, &wt).unwrap(), None);
    }

    /// Build a project with one local workspace pointed at `repo` so the
    /// worktree-branch probe finds the right HEAD. We piggy-back on
    /// `workspace_worktree`'s `<work_dir>/.shelbi/wt/<workspace>` derivation
    /// by creating a worktree at that path off `repo`.
    fn project_with_local_workspace_holding(
        repo: &std::path::Path,
        workspace: &str,
        branch: &str,
    ) -> Project {
        let wt_path = repo.join(".shelbi").join("wt").join(workspace);
        // git worktree add requires the parent dir to exist.
        std::fs::create_dir_all(wt_path.parent().unwrap()).unwrap();
        run_git(
            repo,
            &["worktree", "add", wt_path.to_str().unwrap(), branch],
        );
        project_with_workspace(repo, workspace)
    }

    /// Like [`project_with_local_workspace_holding`], but the workspace
    /// worktree is *detached* at `commit` — the shape of a review slot that
    /// synced to some old commit and never checked the task's branch out.
    fn project_with_detached_workspace(
        repo: &std::path::Path,
        workspace: &str,
        commit: &str,
    ) -> Project {
        let wt_path = repo.join(".shelbi").join("wt").join(workspace);
        std::fs::create_dir_all(wt_path.parent().unwrap()).unwrap();
        run_git(
            repo,
            &["worktree", "add", "--detach", wt_path.to_str().unwrap(), commit],
        );
        project_with_workspace(repo, workspace)
    }

    /// A project whose single local workspace `workspace` lives at
    /// `<repo>/.shelbi/wt/<workspace>` (the caller materializes it).
    fn project_with_workspace(repo: &std::path::Path, workspace: &str) -> Project {
        let mut runners = BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        Project { session: Default::default(),
            name: "fixture".into(),
            label: None,
            display_name: None,
            repo: repo.to_string_lossy().into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: repo.to_path_buf(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![WorkspaceSpec {
                name: workspace.into(),
                machine: "hub".into(),
                tags: Vec::new(),
                slot: None,
            }],
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: ZenConfig::default(),
            heartbeat: HeartbeatConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
            git: shelbi_core::GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
        }
    }

    #[test]
    fn workspace_holding_branch_finds_the_holder() {
        let (_tmp, repo) = fixture_repo_with_feature();
        let project = project_with_local_workspace_holding(&repo, "alice", "feature");

        let holder = workspace_holding_branch(&project, "feature").unwrap();
        assert_eq!(holder.as_deref(), Some("alice"));

        // A branch nobody holds returns None.
        assert!(workspace_holding_branch(&project, "other")
            .unwrap()
            .is_none());
    }

    #[test]
    fn workspace_holding_branch_ignores_missing_worktrees() {
        // A workspace whose worktree hasn't been provisioned yet must not
        // count as holding any branch — otherwise a delete_branch on a
        // fresh project would always say "skipped".
        let (_tmp, repo) = fixture_repo_with_feature();
        let mut runners = BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        let project = Project { session: Default::default(),
            name: "fixture".into(),
            label: None,
            display_name: None,
            repo: repo.to_string_lossy().into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: repo.to_path_buf(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![WorkspaceSpec {
                name: "never-spawned".into(),
                machine: "hub".into(),
                tags: Vec::new(),
                slot: None,
            }],
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: ZenConfig::default(),
            heartbeat: HeartbeatConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
            git: shelbi_core::GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
        };
        assert!(workspace_holding_branch(&project, "feature")
            .unwrap()
            .is_none());
    }

    fn task_on_branch(id: &str, branch: &str) -> Issue {
        let mut t = bare_task(id);
        t.branch = Some(branch.into());
        t
    }

    #[test]
    fn delete_branch_skipped_when_a_workspace_holds_it() {
        let (_tmp, repo) = fixture_repo_with_feature();
        let project = project_with_local_workspace_holding(&repo, "alice", "feature");

        let out = delete_branch(&project, &task_on_branch("t", "feature")).unwrap();
        match out {
            DeleteOutcome::Skipped { reason } => {
                assert!(reason.contains("alice"), "{reason}");
            }
            other => panic!("expected Skipped, got {other:?}"),
        }
        // Branch must still exist.
        let wt = repo.to_string_lossy().into_owned();
        assert!(local_branch_exists(&Host::Local, &wt, "feature").unwrap());
    }

    /// Origin-bearing repo with one **review**-tagged workspace whose
    /// worktree has `branch` checked out — the accept-path shape where the
    /// branch is merged but the review slot still holds it.
    fn project_with_review_workspace_holding(
        local: &std::path::Path,
        workspace: &str,
        branch: &str,
    ) -> Project {
        let wt_path = local.join(".shelbi").join("wt").join(workspace);
        std::fs::create_dir_all(wt_path.parent().unwrap()).unwrap();
        run_git(local, &["worktree", "add", wt_path.to_str().unwrap(), branch]);

        let mut runners = BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        Project { session: Default::default(),
            name: "fixture".into(),
            label: None,
            display_name: None,
            repo: local.to_string_lossy().into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: local.to_path_buf(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![WorkspaceSpec {
                name: workspace.into(),
                machine: "hub".into(),
                tags: vec!["review".into()],
                slot: None,
            }],
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: ZenConfig::default(),
            heartbeat: HeartbeatConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
            git: shelbi_core::GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
        }
    }

    #[test]
    fn delete_branch_removes_remote_but_defers_local_when_review_slot_holds_it() {
        let _home = crate::test_lock::shared_home();
        // Accept path: the branch is merged, but the review slot still has it
        // checked out. `git branch -D` from the hub can't run (git refuses to
        // delete a branch checked out in a linked worktree), but the REMOTE
        // delete must still land — otherwise the accepted task's branch lives
        // on origin forever. The local ref is left for the slot to clean up.
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        let project = project_with_review_workspace_holding(&local, "review-1", "feature");
        let wt = local.to_string_lossy().into_owned();

        assert!(
            remote_branch_exists(&Host::Local, &wt, "feature").unwrap(),
            "precondition: origin/feature exists"
        );

        let out = delete_branch(&project, &task_on_branch("t", "feature")).unwrap();
        assert_eq!(
            out,
            DeleteOutcome::RemoteDeletedLocalDeferred {
                workspace: "review-1".into()
            },
            "{out:?}"
        );

        // Remote is gone; local ref survives (deferred).
        assert!(
            !remote_branch_exists(&Host::Local, &wt, "feature").unwrap(),
            "origin/feature must be deleted even though a review worktree holds it"
        );
        assert!(
            local_branch_exists(&Host::Local, &wt, "feature").unwrap(),
            "local feature ref is deferred (still checked out in the review worktree)"
        );
    }

    #[test]
    fn delete_branch_not_present_when_branch_already_gone() {
        let _home = crate::test_lock::shared_home();
        // Use the origin-bearing fixture so `remote_branch_exists` has
        // a remote to probe; a hub repo without `origin` configured is
        // not a realistic shape for this primitive.
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        run_git(&local, &["push", "origin", "--delete", "feature"]);
        run_git(&local, &["branch", "-D", "feature"]);

        let mut runners = BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        let project = Project { session: Default::default(),
            name: "fixture".into(),
            label: None,
            display_name: None,
            repo: local.to_string_lossy().into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: local.clone(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: Vec::new(),
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: ZenConfig::default(),
            heartbeat: HeartbeatConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
            git: shelbi_core::GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
        };
        let out = delete_branch(&project, &task_on_branch("t", "feature")).unwrap();
        assert!(matches!(out, DeleteOutcome::NotPresent), "{out:?}");
    }

    /// Build two linked local repos: a "remote" bare repo and a working
    /// clone whose `origin` points at it. Lets us drive `delete_branch`'s
    /// remote-side codepath without GitHub.
    fn fixture_repo_with_origin() -> (tempfile::TempDir, PathBuf, PathBuf) {
        static REPOS: OnceLock<Snapshot> = OnceLock::new();
        let tmp = REPOS.get_or_init(|| Snapshot::of(build_repo_with_origin)).write_out();
        let (remote, local) = (tmp.path().join("origin.git"), tmp.path().join("local"));
        (tmp, remote, local)
    }

    fn build_repo_with_origin(dir: &std::path::Path) {
        let local = dir.join("local");
        run_git(dir, &["init", "-q", "--bare", "origin.git"]);

        std::fs::create_dir_all(&local).unwrap();
        run_git(&local, &["init", "-q", "-b", "main", "."]);
        run_git(&local, &["config", "user.email", "test@example.com"]);
        run_git(&local, &["config", "user.name", "Test"]);
        run_git(&local, &["remote", "add", "origin", dir.join("origin.git").to_str().unwrap()]);
        std::fs::write(local.join("README.md"), "hi\n").unwrap();
        run_git(&local, &["add", "README.md"]);
        run_git(&local, &["commit", "-q", "-m", "init"]);
        run_git(&local, &["push", "-u", "origin", "main"]);
        run_git(&local, &["branch", "feature"]);
        run_git(&local, &["push", "-u", "origin", "feature"]);
    }

    #[test]
    fn push_branch_is_a_noop_when_origin_already_holds_the_tip() {
        // `fixture_repo_with_origin` pushes `feature` to origin, so the
        // worktree's `refs/remotes/origin/feature` already equals the local
        // tip — the shape the pre-handoff push leaves behind. `push_branch`
        // must recognize that and skip the redundant `git push` entirely.
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        let project = project_with_local_workspace_holding(&local, "alice", "feature");
        let mut task = task_on_branch("t", "feature");
        task.assigned_to = Some("alice".into());

        crate::git::record_git_invocations();
        push_branch(&project, &task).expect("push_branch");
        let invocations = crate::git::take_git_invocations();

        assert!(
            !invocations.iter().any(|argv| argv.contains(&"push".to_string())),
            "push_branch should not run `git push` when origin already holds the tip; ran: {invocations:?}"
        );
        // Sanity: it did *something* (the local-vs-tracking ref comparison),
        // so the no-op is the equality check firing, not an empty short-circuit.
        assert!(
            invocations
                .iter()
                .any(|argv| argv.iter().any(|a| a == "rev-parse")),
            "expected the up-to-date check to rev-parse the refs; ran: {invocations:?}"
        );
    }

    #[test]
    fn push_branch_pushes_when_local_is_ahead_of_origin() {
        let _home = crate::test_lock::shared_home();
        // Local `feature` advanced past `origin/feature` (a normal commit the
        // worker made) — `push_branch` must actually push it.
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        let project = project_with_local_workspace_holding(&local, "alice", "feature");
        // Advance the branch inside the workspace worktree without pushing, so
        // the local tip is ahead of the tracking ref.
        let wt_path = local.join(".shelbi").join("wt").join("alice");
        run_git(&wt_path, &["commit", "--allow-empty", "-q", "-m", "more work"]);
        let mut task = task_on_branch("t", "feature");
        task.assigned_to = Some("alice".into());

        crate::git::record_git_invocations();
        push_branch(&project, &task).expect("push_branch");
        let invocations = crate::git::take_git_invocations();

        assert!(
            invocations.iter().any(|argv| argv.contains(&"push".to_string())),
            "push_branch must run `git push` when local is ahead of origin; ran: {invocations:?}"
        );
        // And the push actually reached origin.
        let wt = local.to_string_lossy().into_owned();
        let local_tip = rev_parse_commit(&Host::Local, &wt, "refs/heads/feature")
            .unwrap()
            .unwrap();
        let remote_tip = rev_parse_commit(&Host::Local, &wt, "refs/remotes/origin/feature")
            .unwrap()
            .unwrap();
        assert_eq!(local_tip, remote_tip, "origin/feature should now match local");
    }

    /// Advance `branch` on `remote` from a separate clone, so the fixture's
    /// `local` repo has neither the commit nor an up-to-date tracking ref —
    /// the shape of a branch other workspaces moved on origin. `start` is
    /// the origin branch the new branch is cut from when it doesn't exist
    /// yet. Returns the new origin tip.
    fn commit_on_origin_from_other_clone(
        remote: &std::path::Path,
        branch: &str,
        start: &str,
        subject: &str,
    ) -> String {
        let parent = remote.parent().unwrap();
        let other = parent.join(format!("other-{}", branch.replace('/', "-")));
        if !other.exists() {
            run_git(
                parent,
                &["clone", "-q", remote.to_str().unwrap(), other.to_str().unwrap()],
            );
            run_git(&other, &["config", "user.email", "test@example.com"]);
            run_git(&other, &["config", "user.name", "Test"]);
        }
        run_git(&other, &["fetch", "-q", "origin"]);
        let exists = Command::new("git")
            .current_dir(&other)
            .args(["rev-parse", "--verify", "--quiet", &format!("refs/remotes/origin/{branch}")])
            .status()
            .unwrap()
            .success();
        let from = if exists { branch } else { start };
        run_git(
            &other,
            &["checkout", "-q", "--no-track", "-B", branch, &format!("origin/{from}")],
        );
        let stem: String = subject
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let file = format!("{stem}.txt");
        std::fs::write(other.join(&file), format!("{subject}\n")).unwrap();
        run_git(&other, &["add", &file]);
        run_git(&other, &["commit", "-q", "-m", subject]);
        run_git(&other, &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")]);
        let wt = other.to_string_lossy().into_owned();
        rev_parse_commit(&Host::Local, &wt, "HEAD").unwrap().unwrap()
    }

    /// The remote-window umbrella incident: the task's branch was created on
    /// origin and only ever advanced there, and the assigned review worktree
    /// is detached at an old commit with no local branch of that name.
    /// `push_branch` used to run `git push -u origin -- <branch>` and die on
    /// `src refspec <branch> does not match any`, aborting the merge. It must
    /// now skip the push, and the merge must integrate what origin has.
    #[test]
    fn push_branch_skips_branch_that_exists_only_on_origin_and_merge_lands_it() {
        let (_tmp, remote, local) = fixture_repo_with_origin();
        commit_on_origin_from_other_clone(&remote, "umbrella", "main", "feat: subtask one");
        commit_on_origin_from_other_clone(&remote, "umbrella", "main", "feat: subtask two");
        // The review slot: detached at the initial commit, no `umbrella` ref.
        let project = project_with_detached_workspace(&local, "review", "main");
        let wt = local.to_string_lossy().into_owned();
        assert!(!local_branch_exists(&Host::Local, &wt, "umbrella").unwrap());
        let mut task = task_on_branch("remote-window", "umbrella");
        task.assigned_to = Some("review".into());

        crate::git::record_git_invocations();
        push_branch(&project, &task).expect("push_branch must not fail on an origin-only branch");
        let invocations = crate::git::take_git_invocations();
        assert!(
            !invocations.iter().any(|argv| argv.iter().any(|a| a == "push")),
            "nothing local to publish, so no `git push`; ran: {invocations:?}"
        );
        // No local branch was invented as a side effect.
        assert!(!local_branch_exists(&Host::Local, &wt, "umbrella").unwrap());

        // The merge that follows integrates origin's branch.
        expect_merged_sha(
            merge_hub_side(&Host::Local, &wt, "umbrella", "main", MergeStrategy::Squash, "t")
                .unwrap(),
        );
        run_git(&local, &["fetch", "-q", "origin"]);
        let tree = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "ls-tree", "--name-only", "origin/main"],
        )
        .unwrap();
        assert!(tree.contains("feat--subtask-one.txt"), "{tree}");
        assert!(tree.contains("feat--subtask-two.txt"), "{tree}");
    }

    #[test]
    fn push_branch_skips_local_branch_behind_origin_without_rewinding_it() {
        // The local `feature` stays at `init` while another clone advances
        // origin/feature. The tracking ref is refreshed so the fast path
        // can't hide the gap: local != tracking, and local is the ancestor.
        let (_tmp, remote, local) = fixture_repo_with_origin();
        let origin_tip =
            commit_on_origin_from_other_clone(&remote, "feature", "main", "feat: from elsewhere");
        run_git(&local, &["fetch", "-q", "origin"]);
        let project = project_with_detached_workspace(&local, "review", "main");
        let mut task = task_on_branch("t", "feature");
        task.assigned_to = Some("review".into());

        crate::git::record_git_invocations();
        push_branch(&project, &task).expect("a behind branch must not fail push_branch");
        let invocations = crate::git::take_git_invocations();
        assert!(
            !invocations.iter().any(|argv| argv.iter().any(|a| a == "push")),
            "origin already has every local commit, so no `git push`; ran: {invocations:?}"
        );

        // Origin was not moved backwards.
        let bare = remote.to_string_lossy().into_owned();
        let tip = rev_parse_commit(&Host::Local, &bare, "refs/heads/feature")
            .unwrap()
            .unwrap();
        assert_eq!(tip, origin_tip);
    }

    #[test]
    fn push_branch_skips_behind_branch_even_with_a_stale_tracking_ref() {
        // Same as above but the hub never fetched: local == tracking (stale),
        // origin is ahead. The local fast path already treats that as done;
        // pin it so a future change doesn't start pushing a stale tip.
        let (_tmp, remote, local) = fixture_repo_with_origin();
        let origin_tip =
            commit_on_origin_from_other_clone(&remote, "feature", "main", "feat: from elsewhere");
        let project = project_with_detached_workspace(&local, "review", "main");
        let mut task = task_on_branch("t", "feature");
        task.assigned_to = Some("review".into());

        push_branch(&project, &task).expect("push_branch");
        let bare = remote.to_string_lossy().into_owned();
        let tip = rev_parse_commit(&Host::Local, &bare, "refs/heads/feature")
            .unwrap()
            .unwrap();
        assert_eq!(tip, origin_tip);
    }

    #[test]
    fn push_branch_pushes_a_branch_origin_has_never_seen() {
        // Local-only branch: the first publish still happens.
        let (_tmp, remote, local) = fixture_repo_with_origin();
        run_git(&local, &["branch", "fresh"]);
        let project = project_with_detached_workspace(&local, "review", "main");
        let mut task = task_on_branch("t", "fresh");
        task.assigned_to = Some("review".into());

        push_branch(&project, &task).expect("push_branch");
        let bare = remote.to_string_lossy().into_owned();
        assert!(rev_parse_commit(&Host::Local, &bare, "refs/heads/fresh")
            .unwrap()
            .is_some());
    }

    #[test]
    fn push_branch_errors_naming_a_branch_missing_everywhere() {
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        let project = project_with_detached_workspace(&local, "review", "main");
        let mut task = task_on_branch("t", "ghost-branch");
        task.assigned_to = Some("review".into());

        let err = push_branch(&project, &task).expect_err("no branch anywhere must fail");
        let msg = err.to_string();
        assert!(msg.contains("`ghost-branch`"), "{msg}");
        assert!(msg.contains("nor on origin"), "{msg}");
        assert!(!msg.contains("src refspec"), "{msg}");
    }

    #[test]
    fn delete_branch_removes_local_and_remote() {
        let _home = crate::test_lock::shared_home();
        let (_tmp, _remote, local) = fixture_repo_with_origin();

        let mut runners = BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        let project = Project { session: Default::default(),
            name: "fixture".into(),
            label: None,
            display_name: None,
            repo: local.to_string_lossy().into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: local.clone(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: Vec::new(),
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: ZenConfig::default(),
            heartbeat: HeartbeatConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
            git: shelbi_core::GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
        };

        let wt = local.to_string_lossy().into_owned();
        assert!(local_branch_exists(&Host::Local, &wt, "feature").unwrap());
        assert!(remote_branch_exists(&Host::Local, &wt, "feature").unwrap());

        let out = delete_branch(&project, &task_on_branch("t", "feature")).unwrap();
        assert!(matches!(out, DeleteOutcome::Deleted), "{out:?}");

        assert!(!local_branch_exists(&Host::Local, &wt, "feature").unwrap());
        assert!(!remote_branch_exists(&Host::Local, &wt, "feature").unwrap());

        // Idempotent — second call sees nothing to do.
        let again = delete_branch(&project, &task_on_branch("t", "feature")).unwrap();
        assert!(matches!(again, DeleteOutcome::NotPresent), "{again:?}");
    }

    /// Commit a new file on `branch` in `repo` (checked out, then back to main).
    fn commit_on(repo: &std::path::Path, branch: &str, file: &str) {
        run_git(repo, &["checkout", "-q", branch]);
        std::fs::write(repo.join(file), "work\n").unwrap();
        run_git(repo, &["add", file]);
        run_git(repo, &["commit", "-q", "-m", file]);
        run_git(repo, &["checkout", "-q", "main"]);
    }

    #[test]
    fn keeping_delete_keeps_a_branch_holding_the_only_copy_of_its_commits() {
        let _home = crate::test_lock::shared_home();
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        commit_on(&local, "feature", "a.txt");
        commit_on(&local, "feature", "b.txt");
        run_git(&local, &["push", "-q", "origin", "feature"]);
        let project = project_with_workspace(&local, "never-spawned");
        let wt = local.to_string_lossy().into_owned();

        let out = delete_branch_keeping_only_copy(&project, &task_on_branch("t", "feature"))
            .unwrap();

        // Origin's copy is the same branch, so it doesn't count as elsewhere.
        assert_eq!(out, DeleteOutcome::KeptOnlyCopy { commits: 2 });
        assert_eq!(out.as_line(), "kept:only-copy:commits=2");
        assert!(local_branch_exists(&Host::Local, &wt, "feature").unwrap());
        assert!(remote_branch_exists(&Host::Local, &wt, "feature").unwrap());
    }

    #[test]
    fn keeping_delete_counts_commits_only_origin_has() {
        // Pushed from another clone: the hub's own refs have never seen them.
        let _home = crate::test_lock::shared_home();
        let (tmp, remote, local) = fixture_repo_with_origin();
        let other = tmp.path().join("other");
        run_git(
            tmp.path(),
            &["clone", "-q", remote.to_str().unwrap(), other.to_str().unwrap()],
        );
        run_git(&other, &["config", "user.email", "test@example.com"]);
        run_git(&other, &["config", "user.name", "Test"]);
        run_git(&other, &["checkout", "-q", "feature"]);
        commit_on(&other, "feature", "remote.txt");
        run_git(&other, &["push", "-q", "origin", "feature"]);
        let project = project_with_workspace(&local, "never-spawned");

        let out = delete_branch_keeping_only_copy(&project, &task_on_branch("t", "feature"))
            .unwrap();

        assert_eq!(out, DeleteOutcome::KeptOnlyCopy { commits: 1 });
        let wt = local.to_string_lossy().into_owned();
        assert!(remote_branch_exists(&Host::Local, &wt, "feature").unwrap());
    }

    #[test]
    fn keeping_delete_deletes_a_branch_whose_commits_exist_elsewhere() {
        let _home = crate::test_lock::shared_home();
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        let wt = local.to_string_lossy().into_owned();
        let project = project_with_workspace(&local, "never-spawned");

        // No commits of its own: everything is on main.
        let out = delete_branch_keeping_only_copy(&project, &task_on_branch("t", "feature"))
            .unwrap();
        assert_eq!(out, DeleteOutcome::Deleted);
        assert!(!local_branch_exists(&Host::Local, &wt, "feature").unwrap());
        assert!(!remote_branch_exists(&Host::Local, &wt, "feature").unwrap());

        // Its commits are also on another branch (a child cut from it).
        run_git(&local, &["branch", "work", "main"]);
        commit_on(&local, "work", "c.txt");
        run_git(&local, &["branch", "child", "work"]);
        let out = delete_branch_keeping_only_copy(&project, &task_on_branch("t", "work"))
            .unwrap();
        assert_eq!(out, DeleteOutcome::Deleted);
        assert!(!local_branch_exists(&Host::Local, &wt, "work").unwrap());
        assert!(local_branch_exists(&Host::Local, &wt, "child").unwrap());
    }

    #[test]
    fn keeping_delete_ignores_a_detached_worktree_at_the_branch_tip() {
        // A handoff leaves the worker's worktree detached at the tip; it moves
        // on with its next issue, so it's no copy.
        let _home = crate::test_lock::shared_home();
        let (_tmp, repo) = fixture_repo_with_feature();
        commit_on(&repo, "feature", "a.txt");
        let project = project_with_detached_workspace(&repo, "alpha", "feature");

        let out = delete_branch_keeping_only_copy(&project, &task_on_branch("t", "feature"))
            .unwrap();

        assert_eq!(out, DeleteOutcome::KeptOnlyCopy { commits: 1 });
    }

    #[test]
    fn delete_branch_preserves_cutoff_for_deferred_multi_parent_child() {
        let _home = crate::test_lock::shared_home();

        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        add_second_parent_branch(&local);
        let project = project_with_no_workspaces(&local);

        let mut parent = bare_task("par");
        parent.branch = Some("parent".into());
        write_task_file("fixture", &parent);

        let mut other_parent = bare_task("par2");
        other_parent.branch = Some("parent2".into());
        write_task_file("fixture", &other_parent);

        let mut child = bare_task("ch");
        child.branch = Some("child".into());
        child.depends_on = vec!["par".into(), "par2".into()];
        write_task_file("fixture", &child);

        let out = delete_branch(&project, &parent).unwrap();
        assert_eq!(
            out,
            DeleteOutcome::Skipped {
                reason: "restack-deferred:needed-by=ch".into()
            }
        );

        let wt = local.to_string_lossy().into_owned();
        assert!(run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "rev-parse", "--verify", "parent"]
        )
        .is_ok());
        assert!(run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "rev-parse", "--verify", "origin/parent"],
        )
        .is_ok());
    }

    // --- open_pr target resolution chain ----------------------------------
    //
    // Pure-logic coverage of `resolve_pr_target_from` — the disk-free core
    // of the chain. The integration with `shelbi_state::load_task` is one
    // closure away; tests below build that closure in memory so the rules
    // are pinned without touching SHELBI_HOME or shelling out to gh.

    fn parent(id: &str, column: Column, branch: Option<&str>) -> Issue {
        let mut t = bare_task(id);
        t.column = column;
        t.branch = branch.map(str::to_string);
        t
    }

    fn child(id: &str, deps: &[&str]) -> Issue {
        let mut t = bare_task(id);
        t.depends_on = deps.iter().map(|s| s.to_string()).collect();
        t
    }

    fn lookup(parents: Vec<Issue>) -> impl Fn(&str) -> Option<Issue> {
        move |id: &str| parents.iter().find(|t| t.id == id).cloned()
    }

    /// A tracker project's local subtask under a GitHub-tracked parent
    /// (`Plans/tracker-per-workflow.md` D6): both the branch cut and the PR
    /// target find the parent through the split store and stack on its branch.
    #[test]
    fn a_local_subtask_stacks_on_its_tracked_parents_branch() {
        let _home = crate::test_lock::isolated_home();
        let home = PathBuf::from(std::env::var("SHELBI_HOME").unwrap());
        std::fs::create_dir_all(home.join("projects/split/tasks")).unwrap();
        let mut project: Project = yaml_serde::from_str(
            "name: split\nrepo: /tmp/split\ndefault_branch: main\n\
             orchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/split\nworkspaces: []\n\
             issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n",
        )
        .unwrap();
        project.name = "split".into();
        // The parent lives in GitHub, in progress on its own branch.
        let parent = r#"{"number":7,"title":"Parent","body":"<!-- shelbi:begin -->\n```yaml\nbranch: shelbi/par\n```\n<!-- shelbi:end -->","state":"open","labels":[{"name":"shelbi:id/par"},{"name":"shelbi:status/in-progress"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
        let node = r#"{"number":7,"title":"Parent","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"<!-- shelbi:begin -->\n```yaml\nbranch: shelbi/par\n```\n<!-- shelbi:end -->","assignees":{"nodes":[]},"labels":{"nodes":[{"name":"shelbi:id/par"},{"name":"shelbi:status/in-progress"}]}}"#;
        shelbi_state::set_test_gh_runner(move |args: &[&str]| {
            let joined = args.join(" ");
            if joined.contains("IdSearch") {
                let nodes = if joined.contains("shelbi:id/par") { r#"[{"number":7}]"# } else { "[]" };
                return Ok(format!(r#"{{"data":{{"rateLimit":{{"remaining":4999}},"search":{{"nodes":{nodes}}}}}}}"#));
            }
            if joined.contains("IssuesByNumber") {
                return Ok(format!(r#"{{"data":{{"rateLimit":{{"remaining":4999}},"repository":{{"i0":{node}}}}}}}"#));
            }
            if joined.contains("graphql") {
                return Ok(format!(r#"{{"data":{{"rateLimit":{{"remaining":4999}},"repository":{{"issue":{node}}}}}}}"#));
            }
            if joined.contains("/labels") || joined.contains("/comments") {
                return Ok(String::new());
            }
            Ok(parent.to_string())
        });

        // The subtask lives on Shelbi's board only.
        let mut sub = bare_task("sub");
        sub.column = Column::todo();
        sub.depends_on = vec!["par".into()];
        shelbi_state::save_task("split", &sub, "").unwrap();

        let store = shelbi_state::issue_store_for_project(&project).unwrap();
        let all = store.list().unwrap();
        assert!(all.iter().any(|tf| tf.task.id == "sub" && tf.home.is_local()));
        assert!(all.iter().any(|tf| tf.task.id == "par" && !tf.home.is_local()));
        let base = crate::lifecycle::resolve_base_branch(
            &project,
            &shelbi_core::default_workflow(),
            &sub,
            &all,
        )
        .unwrap();
        assert_eq!(base, "shelbi/par", "the branch is cut from the tracked parent's");
        assert_eq!(resolve_pr_target(&project, &sub, None).unwrap(), "shelbi/par");
        shelbi_state::clear_test_gh_runner();
    }

    #[test]
    fn target_override_wins_over_everything_else() {
        // Even when `depends_on:` would otherwise point at a parent branch,
        // the workflow engine's per-transition `target:` is the explicit
        // user signal. It must beat both the parent chain and the project
        // default — that's how a workflow declares an intermediate hop.
        let child = child("ch", &["par"]);
        let parents = lookup(vec![parent(
            "par",
            Column::in_progress(),
            Some("shelbi/par"),
        )]);
        let target = resolve_pr_target_from("main", &child, Some("develop"), parents);
        assert_eq!(target, "develop");
    }

    #[test]
    fn depends_on_parent_branch_targets_stacked_base() {
        // The spec's canonical stacked-PR shape: child's PR base is the
        // parent task's `branch:`, *not* the workflow's base_branch. No
        // override given.
        let ch = child("ch", &["par"]);
        let parents = lookup(vec![parent(
            "par",
            Column::in_progress(),
            Some("shelbi/par"),
        )]);
        let target = resolve_pr_target_from("main", &ch, None, parents);
        assert_eq!(target, "shelbi/par");
    }

    #[test]
    fn done_parent_is_skipped_so_we_dont_target_a_deleted_branch() {
        // Once the parent merges, the Done-side `delete_branch` action
        // removes the parent branch. Restack rewrites the child's base, but
        // a fresh `open_pr` after that point must aim at the project base
        // — not a dangling ref.
        let ch = child("ch", &["par"]);
        let parents = lookup(vec![parent("par", Column::done(), Some("shelbi/par"))]);
        let target = resolve_pr_target_from("main", &ch, None, parents);
        assert_eq!(target, "main");
    }

    #[test]
    fn parent_without_branch_falls_through_to_project_default() {
        // A parent that hasn't been dispatched yet (still in Backlog or
        // Todo) won't have a `branch:` field. The chain shouldn't synth a
        // branch out of the id; it should keep walking.
        let ch = child("ch", &["par"]);
        let parents = lookup(vec![parent("par", Column::backlog(), None)]);
        let target = resolve_pr_target_from("main", &ch, None, parents);
        assert_eq!(target, "main");
    }

    #[test]
    fn first_usable_parent_wins_for_multi_parent_tasks() {
        // The spec uses singular "parent task," but `depends_on:` is a
        // list. The first parent with a usable branch is the natural pick
        // — earlier deps shouldn't be skipped just because a later one
        // also has a branch.
        let ch = child("ch", &["par1", "par2"]);
        let parents = lookup(vec![
            parent("par1", Column::in_progress(), Some("shelbi/par1")),
            parent("par2", Column::in_progress(), Some("shelbi/par2")),
        ]);
        let target = resolve_pr_target_from("main", &ch, None, parents);
        assert_eq!(target, "shelbi/par1");
    }

    #[test]
    fn earlier_done_parent_yields_to_later_usable_parent() {
        // par1 already merged (Done, branch may be deleted), par2 is
        // still active. Resolution should keep walking past par1 and find
        // par2 rather than fall straight through to project base.
        let ch = child("ch", &["par1", "par2"]);
        let parents = lookup(vec![
            parent("par1", Column::done(), Some("shelbi/par1")),
            parent("par2", Column::in_progress(), Some("shelbi/par2")),
        ]);
        let target = resolve_pr_target_from("main", &ch, None, parents);
        assert_eq!(target, "shelbi/par2");
    }

    #[test]
    fn missing_parent_lookup_falls_through_silently() {
        // `depends_on:` validation catches dangling ids at save time, so a
        // None from the lookup here means an out-of-band edit. Don't blow
        // up the action; fall through to the next candidate (or project
        // default).
        let ch = child("ch", &["ghost"]);
        let parents = lookup(Vec::new());
        let target = resolve_pr_target_from("main", &ch, None, parents);
        assert_eq!(target, "main");
    }

    #[test]
    fn no_depends_on_uses_project_base_branch() {
        let ch = child("ch", &[]);
        let parents = lookup(Vec::new());
        let target = resolve_pr_target_from("trunk", &ch, None, parents);
        assert_eq!(target, "trunk");
    }

    // --- merge wire format + strategy gate --------------------------------

    #[test]
    fn merge_outcome_as_line_is_prefix_keyed() {
        let pr = MergeOutcome::ViaPr {
            pr: 42,
            sha: Some("deadbeefcafef00d".into()),
        };
        assert_eq!(pr.as_line(), "pr:42:deadbeefcafef00d");
        assert_eq!(pr.sha(), Some("deadbeefcafef00d"));

        // Merged but GitHub hadn't recorded the SHA yet — success line
        // with a stable placeholder token in the SHA slot.
        let pending = MergeOutcome::ViaPr { pr: 42, sha: None };
        assert_eq!(pending.as_line(), "pr:42:sha-pending");
        assert_eq!(pending.sha(), None);

        let hub = MergeOutcome::HubSide {
            sha: "beadc0de".into(),
            target: "main".into(),
        };
        assert_eq!(hub.as_line(), "hub:main:beadc0de");
        assert_eq!(hub.sha(), Some("beadc0de"));

        let already = MergeOutcome::AlreadyMerged {
            pr: 564,
            sha: Some("c0ffee1234".into()),
            target: "main".into(),
        };
        assert_eq!(already.as_line(), "already-merged:564:c0ffee1234:main");
        assert_eq!(already.sha(), Some("c0ffee1234"));

        // Out-of-band merge whose SHA GitHub hadn't recorded yet — same
        // stable placeholder token the ViaPr path uses.
        let already_pending = MergeOutcome::AlreadyMerged {
            pr: 564,
            sha: None,
            target: "main".into(),
        };
        assert_eq!(
            already_pending.as_line(),
            "already-merged:564:sha-pending:main"
        );
        assert_eq!(already_pending.sha(), None);

        // Hub-side no-op (no PR) — the branch's content was already on the
        // target, so no new commit and no pr token.
        let already_integrated = MergeOutcome::AlreadyIntegrated {
            target: "develop".into(),
        };
        assert_eq!(already_integrated.as_line(), "already-integrated:develop");
        assert_eq!(already_integrated.sha(), None);
    }

    #[test]
    fn supported_strategies_pass_through() {
        assert_eq!(
            require_supported_strategy(MergeStrategy::Squash).unwrap(),
            MergeStrategy::Squash
        );
        assert_eq!(
            require_supported_strategy(MergeStrategy::Merge).unwrap(),
            MergeStrategy::Merge
        );
    }

    #[test]
    fn rebase_strategy_errors_with_actionable_message() {
        let err = require_supported_strategy(MergeStrategy::Rebase).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("rebase"), "{msg}");
        // The message must name the YAML knob the user has to flip; a
        // bare "unsupported" wouldn't tell them where to look.
        assert!(msg.contains("merge_strategy"), "{msg}");
        assert!(msg.contains("squash"), "{msg}");
    }

    // --- merge hub-side integration ---------------------------------------
    //
    // We exercise the hub-side fetch path against the same bare-remote
    // fixture used by `delete_branch_removes_local_and_remote`. Tests
    // drive `merge_hub_side` directly rather than the public `merge()`
    // because `merge()`'s very first step is `gh pr list` — and gh
    // refuses to query a non-GitHub remote, so the fixture's plain
    // bare repo can't be probed. The PR-branching decision in `merge()`
    // is a one-line `if let`; integration testing against real GitHub
    // covers it (see `zen::pr_merge`'s existing harness, same shape).
    //
    // The gh-pr path is integration-only (requires GitHub), so we don't
    // try to simulate it here — the strategy flag selection and SHA
    // round-trip are covered by the existing `zen::pr_merge` tests on
    // real PRs.

    /// Build a project pointing at `local` with the given strategy.
    /// Kept around because the rebase-gate test still goes through the
    /// public `merge()` entry point.
    fn project_at(local: &std::path::Path, strategy: MergeStrategy) -> Project {
        let mut runners = BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        Project { session: Default::default(),
            name: "fixture".into(),
            label: None,
            display_name: None,
            repo: local.to_string_lossy().into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: local.to_path_buf(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: Vec::new(),
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: ZenConfig::default(),
            heartbeat: HeartbeatConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
            // These fixtures stand a bare repository on disk in for GitHub
            // (with `gh` stubbed), so they say so: auto-detection would call
            // a path origin local. `local_routing` covers auto.
            git: shelbi_core::GitConfig {
                base_branch: None,
                merge_strategy: strategy,
                host: Some(shelbi_core::GitHost::Github),
                ..Default::default()
            },
            review: shelbi_core::ReviewConfig::default(),
        }
    }

    /// Add a commit to `feature` so it has something beyond `main`, then
    /// push it.
    fn advance_feature_with_origin(local: &std::path::Path) {
        run_git(local, &["checkout", "feature"]);
        std::fs::write(local.join("feature.txt"), "from feature\n").unwrap();
        run_git(local, &["add", "feature.txt"]);
        run_git(local, &["commit", "-q", "-m", "feature work"]);
        run_git(local, &["push", "origin", "feature"]);
        run_git(local, &["checkout", "main"]);
    }

    /// Unwrap a [`HubMerge::Merged`] to its SHA, panicking on
    /// [`HubMerge::AlreadyIntegrated`]. The success-path merge tests all
    /// expect a fresh integration commit, so an already-integrated result is
    /// a test bug rather than an outcome to assert on.
    fn expect_merged_sha(outcome: HubMerge) -> String {
        match outcome {
            HubMerge::Merged(sha) => sha,
            HubMerge::AlreadyIntegrated => {
                panic!("expected a fresh hub-side merge, got AlreadyIntegrated")
            }
        }
    }

    #[test]
    fn hub_side_squash_merges_branch_into_target() {
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        advance_feature_with_origin(&local);
        let wt = local.to_string_lossy().into_owned();

        let head_before = run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let sha = expect_merged_sha(
            merge_hub_side(&Host::Local, &wt, "feature", "main", MergeStrategy::Squash, "t")
                .unwrap(),
        );
        assert!(!sha.is_empty());

        // The squashed change landed on origin/main — integration is a
        // remote-side fact now that the merge runs in a temp worktree.
        let remote_sha =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/main"])
                .unwrap()
                .trim()
                .to_string();
        assert_eq!(remote_sha, sha);

        // The squash commit is a single new commit on origin/main, titled
        // after the branch's first (only) commit, so log shape: init, then
        // the squashed feature.
        let log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/main", "--format=%s"],
        )
        .unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2, "{log}");
        assert_eq!(lines[0], "feature work");
        assert_eq!(lines[1], "init");

        // The hub work_dir's checkout never moved — like the ViaPr path.
        let head_after = run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(head_after, head_before, "hub checkout must not move");
    }

    #[test]
    fn hub_side_merge_strategy_preserves_branch_history() {
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        advance_feature_with_origin(&local);
        let wt = local.to_string_lossy().into_owned();

        let _sha = merge_hub_side(
            &Host::Local,
            &wt,
            "feature",
            "main",
            MergeStrategy::Merge,
            "t",
        )
        .unwrap();

        // `--merge` strategy preserves the feature commit AND adds a
        // merge commit on top, so three subjects show up in the remote
        // target's log: the merge commit, the feature commit, and the
        // initial commit. We don't pin their interleaving — git log's
        // default ordering for merges is topology-driven and can differ
        // between git versions — but all three must be present and
        // exactly one of them must be the merge commit.
        let log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/main", "--format=%s"],
        )
        .unwrap();
        let subjects: std::collections::HashSet<&str> = log.lines().collect();
        assert_eq!(subjects.len(), 3, "{log}");
        assert!(subjects.contains("feature work"), "{log}");
        assert!(subjects.contains("init"), "{log}");
        assert!(
            subjects.iter().any(|s| s.starts_with("Merge")),
            "expected a merge commit subject in {log}",
        );
    }

    #[test]
    fn hub_side_routes_merge_to_an_arbitrary_target() {
        // The `target_override` -> `merge_hub_side(target=...)` plumbing
        // shouldn't care which branch is named. Cut a `develop` branch
        // off `main` on both local and origin and aim the merge at it,
        // mirroring a workflow with `target: develop` on its review edge.
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        advance_feature_with_origin(&local);
        run_git(&local, &["branch", "develop"]);
        run_git(&local, &["push", "origin", "develop"]);
        let wt = local.to_string_lossy().into_owned();

        let _sha = merge_hub_side(
            &Host::Local,
            &wt,
            "feature",
            "develop",
            MergeStrategy::Squash,
            "t",
        )
        .unwrap();

        // origin/main untouched; origin/develop got the squash commit.
        let main_log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/main", "--format=%s"],
        )
        .unwrap();
        assert_eq!(main_log.trim(), "init");
        let dev_log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/develop", "--format=%s"],
        )
        .unwrap();
        let dev_lines: Vec<&str> = dev_log.lines().collect();
        assert_eq!(dev_lines[0], "feature work");
    }

    /// The bug this task fixes, on the no-PR (hub-side) path: a branch with a
    /// feature commit *and* a later fix-up commit must squash-merge under the
    /// feature's title, not whichever commit landed last.
    #[test]
    fn hub_side_squash_titles_from_first_commit_not_fixup() {
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        // Feature commit first, then a fix-up on top — the shape that
        // mistitled the merge after the fix-up.
        run_git(&local, &["checkout", "feature"]);
        std::fs::write(local.join("feature.txt"), "from feature\n").unwrap();
        run_git(&local, &["add", "feature.txt"]);
        run_git(&local, &["commit", "-q", "-m", "feat: implement the widget"]);
        std::fs::write(local.join("feature.txt"), "from feature, fixed\n").unwrap();
        run_git(&local, &["add", "feature.txt"]);
        run_git(&local, &["commit", "-q", "-m", "fix: pin a dependency for MSRV"]);
        run_git(&local, &["push", "origin", "feature"]);
        run_git(&local, &["checkout", "main"]);
        let wt = local.to_string_lossy().into_owned();

        expect_merged_sha(
            merge_hub_side(&Host::Local, &wt, "feature", "main", MergeStrategy::Squash, "t")
                .unwrap(),
        );

        let log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/main", "--format=%s"],
        )
        .unwrap();
        let lines: Vec<&str> = log.lines().collect();
        // One squash commit on top of init, titled after the feature commit.
        assert_eq!(lines.len(), 2, "{log}");
        assert_eq!(lines[0], "feat: implement the widget", "{log}");
        assert_eq!(lines[1], "init");
    }

    #[test]
    fn rebase_strategy_blocks_action_before_any_git_runs() {
        // The gate is at the top of `merge` so a misconfigured project
        // fails fast, before we touch the working tree. Use a fixture
        // that *would* otherwise be a clean merge candidate — the test
        // proves the gate fires regardless of whether the merge could
        // have succeeded. This is the one merge test that drives the
        // public `merge()` rather than `merge_hub_side`: the gate sits
        // before the `gh pr list` probe, so the bare-remote fixture
        // never hits gh.
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        advance_feature_with_origin(&local);
        let project = project_at(&local, MergeStrategy::Rebase);

        // The rebase gate fires before merge() reaches the child-task
        // enumeration, so it never touches shelbi_state. No SHELBI_HOME
        // dance needed here.
        let err = merge(&project, "fixture", &task_on_branch("t", "feature"), None).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("rebase"), "{msg}");

        // Tree untouched — main still at the initial commit.
        let wt = local.to_string_lossy().into_owned();
        let log =
            run_capture_stdout(&Host::Local, &wt, &["git", "log", "main", "--format=%s"]).unwrap();
        assert_eq!(log.trim(), "init");
    }

    #[test]
    fn missing_origin_branch_errors_pointing_at_push_branch() {
        // No `push_branch` ran first → no `origin/feature` ref. The
        // error must name the action the operator should run, not just
        // bubble up git's "couldn't find remote ref" message.
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        // Remove the feature branch from origin so the precondition fails.
        run_git(&local, &["push", "origin", "--delete", "feature"]);
        let wt = local.to_string_lossy().into_owned();

        let err = merge_hub_side(
            &Host::Local,
            &wt,
            "feature",
            "main",
            MergeStrategy::Squash,
            "t",
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("not on origin"), "{msg}");
        assert!(msg.contains("push_branch"), "{msg}");
    }

    #[test]
    fn no_commits_beyond_target_is_an_already_integrated_no_op() {
        // If feature is identical to main, there's nothing to merge — the
        // branch is already an ancestor of the target, so its work has
        // shipped. The idempotent merge reports this as a satisfied no-op so
        // the transition proceeds (delete_branch runs, the card advances)
        // rather than erroring and stranding a task whose change is already
        // in the base. origin/main must not move.
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        // `feature` was branched off init but never advanced, so it's
        // sitting at the same SHA as main. Push it so origin/feature
        // exists (the precondition).
        run_git(&local, &["push", "origin", "feature"]);
        let wt = local.to_string_lossy().into_owned();

        let main_before =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/main"])
                .unwrap()
                .trim()
                .to_string();

        let outcome = merge_hub_side(
            &Host::Local,
            &wt,
            "feature",
            "main",
            MergeStrategy::Squash,
            "t",
        )
        .unwrap();
        assert_eq!(outcome, HubMerge::AlreadyIntegrated);

        // The target never moved — no empty merge commit was recorded.
        run_or_command_err(&Host::Local, &wt, &["git", "fetch", "origin"], || {
            "git fetch origin".into()
        })
        .unwrap();
        let main_after =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/main"])
                .unwrap()
                .trim()
                .to_string();
        assert_eq!(main_before, main_after, "target must not move on a no-op");
    }

    /// On top of `fixture_repo_with_origin`, model a stacked workflow whose
    /// integration target is `feature`: land a sibling subtask's commit on
    /// `feature` (writing `sibling_file`), then cut a wrong-base subtask
    /// branch `subB` off `main` (not `feature`) that writes `b_file`. `subB`
    /// therefore does **not** descend from `origin/feature`. Returns the
    /// worktree path.
    ///
    /// Point `b_file` at the same path as `sibling_file` to force the
    /// rebase-onto-target to conflict; use distinct paths for a clean
    /// rebase.
    fn wrong_base_subtask_fixture(
        local: &std::path::Path,
        sibling_file: &str,
        b_file: &str,
    ) -> String {
        // Sibling subtask, already integrated on the target branch.
        run_git(local, &["checkout", "feature"]);
        std::fs::write(local.join(sibling_file), "sibling work\n").unwrap();
        run_git(local, &["add", sibling_file]);
        run_git(local, &["commit", "-q", "-m", "sibling work on feature"]);
        run_git(local, &["push", "origin", "feature"]);

        // Wrong-base subtask: branched off main instead of feature.
        run_git(local, &["checkout", "main"]);
        run_git(local, &["checkout", "-b", "subB"]);
        std::fs::write(local.join(b_file), "b work\n").unwrap();
        run_git(local, &["add", b_file]);
        run_git(local, &["commit", "-q", "-m", "subtask B work"]);
        run_git(local, &["push", "-u", "origin", "subB"]);
        run_git(local, &["checkout", "main"]);

        local.to_string_lossy().into_owned()
    }

    #[test]
    fn wrong_base_branch_is_rebased_onto_target_before_merge() {
        // A subtask cut off `main` instead of its feature branch does not
        // descend from `origin/feature`. The guard must rebase it onto the
        // target (here it lands cleanly — B touches a different file than
        // the sibling) and only then squash-merge, so the sibling's commit
        // is preserved and the branch is never squash-merged as-is.
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        let wt = wrong_base_subtask_fixture(&local, "sibling.txt", "b.txt");

        // Capture the pre-merge tips. The `feature` tip is what the guard
        // rebases subB onto; the merge then advances `feature` past it.
        let feature_tip = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "rev-parse", "origin/feature"],
        )
        .unwrap()
        .trim()
        .to_string();
        let sub_before =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/subB"])
                .unwrap()
                .trim()
                .to_string();

        // Pre-check: subB really does NOT descend from origin/feature.
        let pre = run_in_dir(
            &Host::Local,
            &wt,
            &[
                "git",
                "merge-base",
                "--is-ancestor",
                "origin/feature",
                "origin/subB",
            ],
        )
        .unwrap();
        assert!(!pre.status.success(), "subB should not descend pre-merge");

        let sha = expect_merged_sha(
            merge_hub_side(&Host::Local, &wt, "subB", "feature", MergeStrategy::Squash, "t")
                .unwrap(),
        );
        assert!(!sha.is_empty());

        // Refresh remote-tracking refs the push/merge advanced.
        run_or_command_err(&Host::Local, &wt, &["git", "fetch", "origin"], || {
            "git fetch origin".into()
        })
        .unwrap();

        // subB was rewritten (force-pushed after the rebase), and the
        // rewritten branch descends from the feature tip it was rebased
        // onto — proof the guard corrected the base rather than merging as
        // is. (origin/feature itself has since advanced with the squash
        // commit, so we verify against the captured pre-merge tip.)
        let sub_after =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/subB"])
                .unwrap()
                .trim()
                .to_string();
        assert_ne!(sub_before, sub_after, "subB should have been rebased");
        let post = run_in_dir(
            &Host::Local,
            &wt,
            &["git", "merge-base", "--is-ancestor", &feature_tip, "origin/subB"],
        )
        .unwrap();
        assert!(
            post.status.success(),
            "rebased subB should descend from the pre-merge feature tip"
        );

        // The merge landed on origin/feature with BOTH the sibling's file
        // and B's file present — the sibling subtask was not reverted.
        let tree = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "ls-tree", "-r", "--name-only", "origin/feature"],
        )
        .unwrap();
        assert!(tree.contains("sibling.txt"), "sibling reverted: {tree}");
        assert!(tree.contains("b.txt"), "B work missing: {tree}");
    }

    #[test]
    fn wrong_base_branch_that_cannot_rebase_is_rejected_leaving_target_intact() {
        // The sibling-revert scenario: the wrong-base subtask edits the
        // SAME file a sibling already changed on the target, so rebasing it
        // onto the target conflicts. The guard must refuse the merge with
        // an error naming the branch and target, and must NOT record a
        // squash commit — leaving origin/feature (the sibling's work)
        // untouched so `merge()` keeps the task in handoff.
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        let wt = wrong_base_subtask_fixture(&local, "shared.txt", "shared.txt");

        let feature_before =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/feature"])
                .unwrap()
                .trim()
                .to_string();

        let err = merge_hub_side(
            &Host::Local,
            &wt,
            "subB",
            "feature",
            MergeStrategy::Squash,
            "t",
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("subB"), "error must name the branch: {msg}");
        assert!(msg.contains("feature"), "error must name the target: {msg}");
        // Typed, so the ready handoff can tell the worker to rebase by hand,
        // and carrying the target tip the worker has to rebase onto.
        match &err {
            Error::RebaseConflict { branch, target, target_tip } => {
                assert_eq!(branch, "subB");
                assert_eq!(target, "feature");
                assert_eq!(target_tip.as_deref(), Some(feature_before.as_str()));
            }
            other => panic!("expected Error::RebaseConflict, got {other:?}"),
        }

        // origin/feature never moved — no squash commit, sibling intact.
        run_or_command_err(&Host::Local, &wt, &["git", "fetch", "origin"], || {
            "git fetch origin".into()
        })
        .unwrap();
        let feature_after =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/feature"])
                .unwrap()
                .trim()
                .to_string();
        assert_eq!(
            feature_before, feature_after,
            "target must be untouched on reject"
        );
    }

    #[test]
    fn descendant_branch_merges_without_a_spurious_rebase() {
        // A branch that already descends from origin/<target> must merge
        // unchanged: the guard returns early, so the branch tip on origin
        // is never rewritten (no force-push).
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        advance_feature_with_origin(&local);
        let wt = local.to_string_lossy().into_owned();

        let branch_before =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/feature"])
                .unwrap()
                .trim()
                .to_string();

        let sha = expect_merged_sha(
            merge_hub_side(&Host::Local, &wt, "feature", "main", MergeStrategy::Squash, "t")
                .unwrap(),
        );
        assert!(!sha.is_empty());

        run_or_command_err(&Host::Local, &wt, &["git", "fetch", "origin"], || {
            "git fetch origin".into()
        })
        .unwrap();
        let branch_after =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/feature"])
                .unwrap()
                .trim()
                .to_string();
        assert_eq!(
            branch_before, branch_after,
            "descendant branch must not be rebased/force-pushed"
        );
    }

    #[test]
    fn content_already_in_base_is_an_already_integrated_no_op() {
        // The reported failure class: the branch's content already landed on
        // the target under a *different* SHA (a prior `zen pr-merge` squashed
        // it in), so the branch's own commit is not an ancestor of the
        // target. A second squash stages nothing and `git commit` would fail
        // "nothing to commit," stranding the card. The idempotent merge must
        // detect the empty squash and report AlreadyIntegrated instead —
        // with no PR to probe (purely local), proving the hub-side content
        // check stands on its own.
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        advance_feature_with_origin(&local);

        // Land feature's content on main under a new SHA via a squash, then
        // push — mirroring what a prior merge / `zen pr-merge` already did.
        run_git(&local, &["checkout", "main"]);
        run_git(&local, &["merge", "--squash", "feature"]);
        run_git(&local, &["commit", "-q", "-m", "squashed feature earlier"]);
        run_git(&local, &["push", "origin", "main"]);
        let wt = local.to_string_lossy().into_owned();

        let main_before =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/main"])
                .unwrap()
                .trim()
                .to_string();

        // feature's own commit is NOT an ancestor of main (squash made a new
        // SHA), so the ahead-count guard does not short-circuit — the empty
        // squash inside the worktree is what has to be caught.
        let outcome = merge_hub_side(
            &Host::Local,
            &wt,
            "feature",
            "main",
            MergeStrategy::Squash,
            "t",
        )
        .unwrap();
        assert_eq!(outcome, HubMerge::AlreadyIntegrated);

        // origin/main never got an empty commit on top.
        run_or_command_err(&Host::Local, &wt, &["git", "fetch", "origin"], || {
            "git fetch origin".into()
        })
        .unwrap();
        let main_after =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/main"])
                .unwrap()
                .trim()
                .to_string();
        assert_eq!(
            main_before, main_after,
            "no empty squash commit may land on the target"
        );
    }

    #[test]
    fn dirty_hub_work_dir_neither_blocks_nor_leaks_into_the_merge() {
        // The merge runs in a throwaway temp worktree, so the state of
        // the hub work_dir — untracked scratch files, staged user edits,
        // `.shelbi/` scribbles — is irrelevant: it can't block the merge
        // and, more importantly, can't be swept into the integration
        // commit. (The old in-place implementation had to refuse on a
        // dirty tree precisely because a staged user change *would* have
        // ridden along with a `--squash` commit.)
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        advance_feature_with_origin(&local);

        // Untracked scratch file + a staged (but uncommitted) user edit.
        std::fs::write(local.join("user-wip.txt"), "scratch\n").unwrap();
        std::fs::write(local.join("README.md"), "staged user edit\n").unwrap();
        run_git(&local, &["add", "README.md"]);
        let wt = local.to_string_lossy().into_owned();

        let sha = expect_merged_sha(
            merge_hub_side(&Host::Local, &wt, "feature", "main", MergeStrategy::Squash, "t")
                .unwrap(),
        );

        // The squash commit contains exactly the feature's file — none of
        // the hub work_dir's dirt.
        let touched = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "show", "--name-only", "--format=", &sha],
        )
        .unwrap();
        let files: Vec<&str> = touched.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(files, vec!["feature.txt"], "{touched}");

        // And the user's in-flight state survived untouched.
        assert!(local.join("user-wip.txt").exists());
        let staged = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "diff", "--cached", "--name-only"],
        )
        .unwrap();
        assert_eq!(staged.trim(), "README.md", "staged user edit must survive");
    }

    #[test]
    fn hub_side_merge_leaves_hub_checkout_untouched() {
        // F11: the old implementation checked `target` out in the shared
        // work_dir and left it there. The temp-worktree implementation
        // must leave the hub's checked-out branch and HEAD exactly where
        // they were, and clean up its worktree.
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        advance_feature_with_origin(&local);
        let wt = local.to_string_lossy().into_owned();

        // Park the hub on a branch that is *not* the merge target so a
        // regression to "checkout target" is visible.
        run_git(&local, &["checkout", "-q", "-b", "parked"]);
        let head_before =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "HEAD"]).unwrap();

        let _sha = merge_hub_side(
            &Host::Local,
            &wt,
            "feature",
            "main",
            MergeStrategy::Squash,
            "t",
        )
        .unwrap();

        let branch_after = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "rev-parse", "--abbrev-ref", "HEAD"],
        )
        .unwrap();
        assert_eq!(
            branch_after.trim(),
            "parked",
            "checked-out branch must not change"
        );
        let head_after =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "HEAD"]).unwrap();
        assert_eq!(head_after, head_before, "HEAD must not move");

        // No leaked temp worktree — only the main working tree remains.
        let worktrees = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "worktree", "list", "--porcelain"],
        )
        .unwrap();
        let count = worktrees
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .count();
        assert_eq!(count, 1, "temp worktree must be removed:\n{worktrees}");
    }

    #[test]
    fn concurrent_hub_side_merges_do_not_interleave_shared_state() {
        // F2: two tasks merging at once used to run checkout/merge/commit
        // in the same shared work_dir. With per-merge temp worktrees each
        // merge owns its index, so concurrent merges can't cross-
        // contaminate — the only allowed interference is a loud, clean
        // failure (a non-fast-forward push or a transient ref lock),
        // which a retry resolves.
        let (_tmp, _remote, local) = fixture_repo_with_origin();

        // Two independent branches, each adding its own file.
        for (branch, file) in [("task-a", "a.txt"), ("task-b", "b.txt")] {
            run_git(&local, &["checkout", "-q", "-b", branch, "main"]);
            std::fs::write(local.join(file), format!("{branch}\n")).unwrap();
            run_git(&local, &["add", file]);
            run_git(&local, &["commit", "-q", "-m", &format!("{branch} work")]);
            run_git(&local, &["push", "-q", "origin", branch]);
        }
        run_git(&local, &["checkout", "-q", "main"]);
        let wt = local.to_string_lossy().into_owned();
        let head_before =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "HEAD"]).unwrap();

        std::thread::scope(|s| {
            let handles: Vec<_> = ["task-a", "task-b"]
                .into_iter()
                .map(|branch| {
                    let wt = wt.clone();
                    s.spawn(move || {
                        // Retry: losing the push race (or a fetch ref-lock
                        // collision) is the sanctioned loud failure; the
                        // orchestrator would re-run the action the same way.
                        for attempt in 0.. {
                            match merge_hub_side(
                                &Host::Local,
                                &wt,
                                branch,
                                "main",
                                MergeStrategy::Squash,
                                branch,
                            ) {
                                Ok(outcome) => return expect_merged_sha(outcome),
                                Err(e) if attempt < 5 => {
                                    eprintln!("{branch} attempt {attempt} retrying: {e}");
                                    std::thread::sleep(std::time::Duration::from_millis(50));
                                }
                                Err(e) => panic!("{branch} failed after retries: {e}"),
                            }
                        }
                        unreachable!()
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }
        });

        // Both squash commits landed on origin/main, and each touches
        // exactly its own file — no cross-contamination between the two
        // concurrent merges.
        run_git(&local, &["fetch", "-q", "origin", "main"]);
        let log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/main", "--format=%H %s"],
        )
        .unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 3, "init + two squash commits expected:\n{log}");
        for line in &lines[..2] {
            let (sha, subject) = line.split_once(' ').unwrap();
            let expected_file = if subject.contains("task-a") {
                "a.txt"
            } else if subject.contains("task-b") {
                "b.txt"
            } else {
                panic!("unexpected commit subject: {subject}");
            };
            let touched = run_capture_stdout(
                &Host::Local,
                &wt,
                &["git", "show", "--name-only", "--format=", sha],
            )
            .unwrap();
            let files: Vec<&str> = touched.lines().filter(|l| !l.trim().is_empty()).collect();
            assert_eq!(
                files,
                vec![expected_file],
                "commit {subject} must touch only its own file"
            );
        }

        // The shared work_dir came through clean and unmoved.
        let head_after =
            run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "HEAD"]).unwrap();
        assert_eq!(head_after, head_before, "hub HEAD must not move");
        let status =
            run_capture_stdout(&Host::Local, &wt, &["git", "status", "--porcelain"]).unwrap();
        assert_eq!(status.trim(), "", "hub work_dir must stay clean");
    }

    // --- restack: wire format ---------------------------------------------

    #[test]
    fn restack_outcome_as_line_is_prefix_keyed() {
        let restacked = RestackOutcome::Restacked {
            task_id: "child".into(),
            branch: "shelbi/child".into(),
            new_base: "main".into(),
            sha: "deadbeef".into(),
            retargeted_pr: None,
        };
        assert_eq!(
            restacked.as_line(),
            "restacked:child:shelbi/child:main:deadbeef"
        );

        let with_pr = RestackOutcome::Restacked {
            task_id: "child".into(),
            branch: "shelbi/child".into(),
            new_base: "main".into(),
            sha: "deadbeef".into(),
            retargeted_pr: Some(42),
        };
        assert_eq!(
            with_pr.as_line(),
            "restacked:child:shelbi/child:main:deadbeef pr=42"
        );

        let skipped = RestackOutcome::Skipped {
            task_id: "child".into(),
            reason: "already-restacked".into(),
        };
        assert_eq!(skipped.as_line(), "skipped:child:already-restacked");

        // Reason newlines collapse so the line stays parseable.
        let multiline = RestackOutcome::Skipped {
            task_id: "child".into(),
            reason: "first\nsecond".into(),
        };
        assert!(!multiline.as_line().contains('\n'));
    }

    // --- restack: hub-side integration ------------------------------------
    //
    // Build a stacked fixture: main → parent → child. After "parent" merges
    // into main, restack should rewrite child's history so its commits land
    // on top of main (no longer on top of parent).

    /// Build a fixture with `main`, `parent` (one commit past main), and
    /// `child` (one commit past parent). Origin tracks all three. Returns
    /// the temp dir guard, the bare remote path, and the working clone.
    fn fixture_repo_with_stacked_branches() -> (tempfile::TempDir, PathBuf, PathBuf) {
        static REPOS: OnceLock<Snapshot> = OnceLock::new();
        let tmp = REPOS.get_or_init(|| Snapshot::of(build_repo_with_stacked_branches)).write_out();
        let (remote, local) = (tmp.path().join("origin.git"), tmp.path().join("local"));
        (tmp, remote, local)
    }

    fn build_repo_with_stacked_branches(dir: &std::path::Path) {
        // The `feature` branch from the origin fixture isn't needed for
        // these tests: leave it alone.
        build_repo_with_origin(dir);
        let local = dir.join("local");

        // Create `parent` off main with a commit.
        run_git(&local, &["checkout", "-b", "parent", "main"]);
        std::fs::write(local.join("parent.txt"), "from parent\n").unwrap();
        run_git(&local, &["add", "parent.txt"]);
        run_git(&local, &["commit", "-q", "-m", "parent work"]);
        run_git(&local, &["push", "-u", "origin", "parent"]);

        // Create `child` off parent with a commit.
        run_git(&local, &["checkout", "-b", "child", "parent"]);
        std::fs::write(local.join("child.txt"), "from child\n").unwrap();
        run_git(&local, &["add", "child.txt"]);
        run_git(&local, &["commit", "-q", "-m", "child work"]);
        run_git(&local, &["push", "-u", "origin", "child"]);

        // Park HEAD on main so restack's hub work_dir starts in the same
        // state the orchestrator usually leaves it in.
        run_git(&local, &["checkout", "main"]);
    }

    /// Simulate that `parent` already merged into `main` on origin (squash
    /// strategy: one new commit on main containing parent's content). The
    /// `parent` branch itself is left in place so restack's `from_base`
    /// ref still resolves — `delete_branch` runs *after* restack in the
    /// workflow.
    ///
    /// We use `git merge --squash` with an explicit shelbi-flavored
    /// commit message instead of `cherry-pick` so the resulting commit
    /// SHA is guaranteed distinct from parent's tip — a cherry-pick on
    /// the same wall-clock second as the original commit collides on
    /// timestamps and (since everything else matches) produces an
    /// identical SHA, which silently breaks the "behind_onto" guard's
    /// preconditions in tests.
    fn advance_main_with_parent_squashed(local: &std::path::Path) {
        run_git(local, &["checkout", "main"]);
        run_git(local, &["merge", "--squash", "parent"]);
        run_git(
            local,
            &["commit", "-q", "-m", "shelbi: squash parent into main"],
        );
        run_git(local, &["push", "origin", "main"]);
    }

    fn add_second_parent_branch(local: &std::path::Path) {
        run_git(local, &["checkout", "-b", "parent2", "main"]);
        std::fs::write(local.join("parent2.txt"), "from parent2\n").unwrap();
        run_git(local, &["add", "parent2.txt"]);
        run_git(local, &["commit", "-q", "-m", "parent2 work"]);
        run_git(local, &["push", "-u", "origin", "parent2"]);
        run_git(local, &["checkout", "main"]);
    }

    fn advance_main_with_second_parent_squashed(local: &std::path::Path) {
        run_git(local, &["checkout", "main"]);
        run_git(local, &["merge", "--squash", "parent2"]);
        run_git(
            local,
            &["commit", "-q", "-m", "shelbi: squash parent2 into main"],
        );
        run_git(local, &["push", "origin", "main"]);
    }

    fn project_with_no_workspaces(local: &std::path::Path) -> Project {
        project_at(local, MergeStrategy::Squash)
    }

    /// [`project_with_no_workspaces`] left to detect its host: the fixture's
    /// origin is a bare repository on disk, so it isn't on GitHub and no
    /// step asks `gh` (the restacks without a stub).
    fn project_off_github(local: &std::path::Path) -> Project {
        let mut project = project_with_no_workspaces(local);
        project.git.host = None;
        project
    }

    fn child_task_on_branch(id: &str, branch: &str, depends_on: &[&str]) -> Issue {
        let mut t = bare_task(id);
        t.branch = Some(branch.into());
        t.depends_on = depends_on.iter().map(|s| s.to_string()).collect();
        t
    }

    // `restack()` probes for an open PR with `gh pr list` (and retargets one
    // with `gh pr edit`) through the login-shell runner, which resolves `gh`
    // from `$SHELL`, `$HOME/.profile` and `PATH`. Tests in sibling modules
    // (`zen`, `git`) point those process-wide vars at a stub `gh` while they
    // hold `crate::test_lock` alone, so a restack
    // test running beside them without the lock picks up the stub (a fake PR
    // number) or a `HOME` with no gh setup. Every restack test shares it.

    #[test]
    fn restack_rebases_child_onto_new_base_and_force_pushes() {
        let _home = crate::test_lock::shared_home();
        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        advance_main_with_parent_squashed(&local);

        let project = project_off_github(&local);
        let child = child_task_on_branch("ch", "child", &["par"]);

        let out = restack(&project, &child, "parent", Some("main")).unwrap();
        match out {
            RestackOutcome::Restacked {
                task_id,
                branch,
                new_base,
                sha,
                retargeted_pr,
            } => {
                assert_eq!(task_id, "ch");
                assert_eq!(branch, "child");
                assert_eq!(new_base, "main");
                assert!(!sha.is_empty());
                // No PR exists in this bare-remote fixture, so there's
                // nothing for gh pr edit to retarget.
                assert!(retargeted_pr.is_none());
            }
            other => panic!("expected Restacked, got {other:?}"),
        }

        // origin/child now sits on top of origin/main. Concretely: it
        // contains main + a single "child work" commit, NOT the original
        // "parent work" commit (that's been squashed into main).
        let wt = local.to_string_lossy().into_owned();
        // Refetch so the local repo sees the force-pushed history.
        run_or_command_err(&Host::Local, &wt, &["git", "fetch", "origin"], || {
            "git fetch origin".into()
        })
        .unwrap();
        let child_log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/child", "--format=%s"],
        )
        .unwrap();
        let subjects: Vec<&str> = child_log.lines().collect();
        assert_eq!(subjects[0], "child work", "{child_log}");
        // Subsequent commits are main's history (init + the squashed
        // parent commit our fixture wrote — the message matches
        // `advance_main_with_parent_squashed`).
        assert!(
            subjects.contains(&"shelbi: squash parent into main"),
            "{child_log}",
        );
        assert!(subjects.contains(&"init"), "{child_log}");

        // And the child branch is now a direct descendant of main —
        // i.e., origin/main is an ancestor of origin/child.
        let merge_base = run_capture_stdout(
            &Host::Local,
            &wt,
            &[
                "git",
                "merge-base",
                "--is-ancestor",
                "origin/main",
                "origin/child",
            ],
        );
        // `--is-ancestor` exits 0 iff true; run_capture_stdout already
        // errors on non-zero exit, so any value here means yes.
        assert!(merge_base.is_ok());
    }

    #[test]
    fn restack_is_idempotent_when_already_on_new_base() {
        let _home = crate::test_lock::shared_home();
        // After a successful restack, re-running with the same args must
        // be a clean no-op. The rebase that *would* run replays the same
        // commits onto the same base, but we'd still force-push — which
        // a primitive that claims idempotency shouldn't do.
        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        advance_main_with_parent_squashed(&local);

        let project = project_off_github(&local);
        let child = child_task_on_branch("ch", "child", &["par"]);

        // First pass: real work.
        let first = restack(&project, &child, "parent", Some("main")).unwrap();
        assert!(matches!(first, RestackOutcome::Restacked { .. }));

        // Second pass: already-restacked guard fires.
        let second = restack(&project, &child, "parent", Some("main")).unwrap();
        match second {
            RestackOutcome::Skipped { reason, .. } => {
                assert_eq!(reason, "already-restacked");
            }
            other => panic!("expected Skipped, got {other:?}"),
        }
    }

    #[test]
    fn restack_skips_when_workspace_holds_the_child_branch() {
        let _home = crate::test_lock::shared_home();
        // A workspace actively working in the child branch's worktree would
        // diverge from a force-push. Mirror `delete_branch`'s skip-on-hold
        // policy: surface the workspace name so the operator can choose to
        // wait or rotate the workspace, but don't tamper with origin.
        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        advance_main_with_parent_squashed(&local);

        let project = project_with_local_workspace_holding(&local, "alice", "child");
        let child = child_task_on_branch("ch", "child", &["par"]);

        let out = restack(&project, &child, "parent", Some("main")).unwrap();
        match out {
            RestackOutcome::Skipped { reason, .. } => {
                assert!(reason.starts_with("held-by-"), "{reason}");
                assert!(reason.contains("alice"), "{reason}");
            }
            other => panic!("expected Skipped(held), got {other:?}"),
        }

        // Origin/child is untouched (still has parent's commit in its
        // history, not main's squashed version).
        let wt = local.to_string_lossy().into_owned();
        let child_log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/child", "--format=%s"],
        )
        .unwrap();
        let subjects: Vec<&str> = child_log.lines().collect();
        assert_eq!(subjects[0], "child work");
        assert_eq!(subjects[1], "parent work");
    }

    #[test]
    fn restack_skips_when_child_has_no_branch() {
        let _home = crate::test_lock::shared_home();
        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        let project = project_with_no_workspaces(&local);

        let mut child = bare_task("ch");
        child.depends_on = vec!["par".into()];
        // No branch set.

        let out = restack(&project, &child, "parent", Some("main")).unwrap();
        match out {
            RestackOutcome::Skipped { task_id, reason } => {
                assert_eq!(task_id, "ch");
                assert_eq!(reason, "no-branch");
            }
            other => panic!("expected Skipped(no-branch), got {other:?}"),
        }
    }

    #[test]
    fn restack_skips_when_child_branch_is_not_on_origin() {
        let _home = crate::test_lock::shared_home();
        // push_branch hasn't fired yet — restack has nothing to rewrite.
        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        advance_main_with_parent_squashed(&local);
        // Remove origin/child but keep the local ref.
        run_git(&local, &["push", "origin", "--delete", "child"]);

        let project = project_with_no_workspaces(&local);
        let child = child_task_on_branch("ch", "child", &["par"]);

        let out = restack(&project, &child, "parent", Some("main")).unwrap();
        match out {
            RestackOutcome::Skipped { reason, .. } => {
                assert_eq!(reason, "child-branch-not-on-origin");
            }
            other => panic!("expected Skipped(child-branch-not-on-origin), got {other:?}"),
        }
    }

    #[test]
    fn restack_skips_when_child_has_no_commits_past_from_base() {
        let _home = crate::test_lock::shared_home();
        // If child's tip is at parent's tip (workspace's branch was opened
        // but never advanced), the rebase would slide the branch tip up
        // to `onto` — turning an empty stack into "the merged target."
        // Skip rather than do that silently.
        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        advance_main_with_parent_squashed(&local);

        // Reset origin/child back to origin/parent so it has no commits
        // beyond parent.
        run_git(&local, &["checkout", "child"]);
        run_git(&local, &["reset", "--hard", "parent"]);
        run_git(&local, &["push", "origin", "+child"]);
        run_git(&local, &["checkout", "main"]);

        let project = project_with_no_workspaces(&local);
        let child = child_task_on_branch("ch", "child", &["par"]);

        let out = restack(&project, &child, "parent", Some("main")).unwrap();
        match out {
            RestackOutcome::Skipped { reason, .. } => {
                assert_eq!(reason, "no-commits-beyond-from-base");
            }
            other => panic!("expected Skipped(no-commits), got {other:?}"),
        }
    }

    #[test]
    fn restack_skips_when_rebase_produces_conflicts() {
        let _home = crate::test_lock::shared_home();
        // Cook a conflict: have child write to a file that main also
        // changes (after the parent squash). When restack tries to replay
        // child's commit onto main, git refuses with a conflict.
        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();

        // Edit main on origin so it touches `child.txt` differently.
        run_git(&local, &["checkout", "main"]);
        std::fs::write(local.join("child.txt"), "main version\n").unwrap();
        run_git(&local, &["add", "child.txt"]);
        run_git(&local, &["commit", "-q", "-m", "conflicting main change"]);
        run_git(&local, &["push", "origin", "main"]);

        let project = project_with_no_workspaces(&local);
        let child = child_task_on_branch("ch", "child", &["par"]);

        let out = restack(&project, &child, "parent", Some("main")).unwrap();
        match out {
            RestackOutcome::Skipped { reason, .. } => {
                assert_eq!(reason, "rebase-conflict");
            }
            other => panic!("expected Skipped(rebase-conflict), got {other:?}"),
        }

        // origin/child is untouched.
        let wt = local.to_string_lossy().into_owned();
        let child_log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/child", "--format=%s"],
        )
        .unwrap();
        let subjects: Vec<&str> = child_log.lines().collect();
        assert_eq!(subjects[0], "child work");
        assert_eq!(subjects[1], "parent work");
    }

    // --- merge: auto-fire restack on not-Done children --------------------
    //
    // `merge()`'s very first step is a `gh pr list` probe, and `gh`
    // refuses to query a non-GitHub remote — so these tests can't drive
    // the public `merge()` against the bare-remote fixture (same caveat
    // the existing merge tests call out above `project_at`). Instead we
    // cover the cascade by driving the private `restack_children` helper
    // directly: it's the function that owns the "find not-Done children
    // and restack each" logic, and it's the only behaviour that's *new*
    // on top of an already-tested `merge()`.
    //
    // These tests need a `SHELBI_HOME` because `restack_children` calls
    // `shelbi_state::list_tasks`. Each has one of its own
    // (`test_lock::shared_home`), and a `gh` of its own where it needs one
    // (`test_lock::stub_gh`), so they run side by side.

    /// Merging, restacking and the PR actions for a project that isn't on
    /// GitHub (`git_host`), against the GitHub routing.
    mod local_routing;

    /// What a Zen check on record holds a merge off GitHub to.
    mod zen_pin;

    fn write_task_file(project: &str, task: &Issue) {
        shelbi_state::save_task(project, task, "").unwrap();
    }


    #[test]
    fn restack_children_cascades_only_to_not_done_dependents() {
        let _home = crate::test_lock::shared_home();

        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        advance_main_with_parent_squashed(&local);
        let project = project_off_github(&local);

        // Parent task at column=InProgress on branch `parent`.
        let mut parent = bare_task("par");
        parent.branch = Some("parent".into());
        write_task_file("fixture", &parent);

        // Child task at column=InProgress depending on `par`, branch `child`.
        let mut child = bare_task("ch");
        child.branch = Some("child".into());
        child.depends_on = vec!["par".into()];
        write_task_file("fixture", &child);

        // Done child that depends on `par` — must NOT be restacked even
        // though its dep list matches.
        let mut done_child = bare_task("done-ch");
        done_child.branch = Some("done-ch-branch".into());
        done_child.depends_on = vec!["par".into()];
        done_child.column = Column::done();
        write_task_file("fixture", &done_child);

        // Unrelated InProgress task with no dep on `par` — must NOT be
        // restacked. Catches a "scan returned everyone" regression.
        let mut unrelated = bare_task("solo");
        unrelated.branch = Some("solo-branch".into());
        write_task_file("fixture", &unrelated);

        let outcomes = restack_children(&project, &parent, "parent", "main");

        // Exactly one outcome — for `ch`.
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        match &outcomes[0] {
            RestackOutcome::Restacked {
                task_id, new_base, ..
            } => {
                assert_eq!(task_id, "ch");
                assert_eq!(new_base, "main");
            }
            other => panic!("expected Restacked for `ch`, got {other:?}"),
        }

        // origin/child is now on top of origin/main: its tip commit is
        // child work, and origin/main is an ancestor.
        let wt = local.to_string_lossy().into_owned();
        run_or_command_err(&Host::Local, &wt, &["git", "fetch", "origin"], || {
            "git fetch origin".into()
        })
        .unwrap();
        let child_log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/child", "--format=%s"],
        )
        .unwrap();
        let subjects: Vec<&str> = child_log.lines().collect();
        assert_eq!(subjects[0], "child work", "{child_log}");
    }

    #[test]
    fn restack_children_defers_multi_parent_child_until_all_parents_done() {
        let _home = crate::test_lock::shared_home();

        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        add_second_parent_branch(&local);
        advance_main_with_parent_squashed(&local);
        let project = project_with_no_workspaces(&local);

        let mut parent = bare_task("par");
        parent.branch = Some("parent".into());
        write_task_file("fixture", &parent);

        let mut other_parent = bare_task("par2");
        other_parent.branch = Some("parent2".into());
        write_task_file("fixture", &other_parent);

        let mut child = bare_task("ch");
        child.branch = Some("child".into());
        child.depends_on = vec!["par".into(), "par2".into()];
        write_task_file("fixture", &child);

        let outcomes = restack_children(&project, &parent, "parent", "main");
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        match &outcomes[0] {
            RestackOutcome::Skipped { task_id, reason } => {
                assert_eq!(task_id, "ch");
                assert_eq!(reason, "restack-deferred:waiting-on=par2");
            }
            other => panic!("expected deferred skip, got {other:?}"),
        }

        let wt = local.to_string_lossy().into_owned();
        run_or_command_err(&Host::Local, &wt, &["git", "fetch", "origin"], || {
            "git fetch origin".into()
        })
        .unwrap();
        let child_log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/child", "--format=%s"],
        )
        .unwrap();
        let subjects: Vec<&str> = child_log.lines().collect();
        assert_eq!(subjects[0], "child work", "{child_log}");
        assert_eq!(subjects[1], "parent work", "{child_log}");
    }

    #[test]
    fn restack_children_rebases_multi_parent_child_once_when_all_parents_done() {
        let _home = crate::test_lock::shared_home();

        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        add_second_parent_branch(&local);
        advance_main_with_parent_squashed(&local);
        advance_main_with_second_parent_squashed(&local);
        let project = project_off_github(&local);

        let mut parent = bare_task("par");
        parent.branch = Some("parent".into());
        parent.column = Column::done();
        write_task_file("fixture", &parent);

        let mut final_parent = bare_task("par2");
        final_parent.branch = Some("parent2".into());
        final_parent.column = Column::done();
        write_task_file("fixture", &final_parent);

        let mut child = bare_task("ch");
        child.branch = Some("child".into());
        child.depends_on = vec!["par".into(), "par2".into()];
        write_task_file("fixture", &child);

        let outcomes = restack_children(&project, &final_parent, "parent2", "main");
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        match &outcomes[0] {
            RestackOutcome::Restacked {
                task_id, new_base, ..
            } => {
                assert_eq!(task_id, "ch");
                assert_eq!(new_base, "main");
            }
            other => panic!("expected Restacked, got {other:?}"),
        }

        let wt = local.to_string_lossy().into_owned();
        run_or_command_err(&Host::Local, &wt, &["git", "fetch", "origin"], || {
            "git fetch origin".into()
        })
        .unwrap();
        let child_log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/child", "--format=%s"],
        )
        .unwrap();
        let subjects: Vec<&str> = child_log.lines().collect();
        assert_eq!(subjects[0], "child work", "{child_log}");
        assert!(subjects.contains(&"shelbi: squash parent into main"));
        assert!(subjects.contains(&"shelbi: squash parent2 into main"));
        assert!(
            !subjects.contains(&"parent work"),
            "child history should not replay the original parent branch:\n{child_log}"
        );
        assert!(
            !subjects.contains(&"parent2 work"),
            "child history should not replay the second parent branch:\n{child_log}"
        );
    }

    #[test]
    fn restack_children_with_no_dependents_returns_empty() {
        let _home = crate::test_lock::shared_home();

        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        advance_main_with_parent_squashed(&local);
        let project = project_with_no_workspaces(&local);

        // Parent on disk, but nobody depends on it.
        let mut parent = bare_task("par");
        parent.branch = Some("parent".into());
        write_task_file("fixture", &parent);

        let outcomes = restack_children(&project, &parent, "parent", "main");
        assert!(outcomes.is_empty(), "{outcomes:?}");
    }

    // --- merge via PR: restack target is the PR's stored base -------------
    //
    // The gh path is normally integration-only, but the F9 regression
    // (children restacked onto the recomputed project base instead of the
    // branch the PR actually merged into) needs pinning. We drive the
    // public `merge()` end-to-end with a stub `gh` (`test_lock::stub_gh`),
    // while `git` stays real.

    #[test]
    fn merge_via_pr_restacks_children_onto_the_prs_stored_base() {
        let _home = crate::test_lock::shared_home();

        // Stacked fixture, plus a `develop` branch simulating where PR #7
        // for `parent` really merged: develop = main + squashed parent.
        // The project base stays `main` — if merge() recomputes the
        // restack target instead of reading the PR's baseRefName, the
        // child lands on `main` and the assertion below catches it.
        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        run_git(&local, &["checkout", "-b", "develop", "main"]);
        run_git(&local, &["merge", "--squash", "parent"]);
        run_git(
            &local,
            &["commit", "-q", "-m", "squash parent into develop"],
        );
        run_git(&local, &["push", "-u", "origin", "develop"]);
        run_git(&local, &["checkout", "main"]);

        let _gh = crate::test_lock::stub_gh(
            r#"#!/bin/sh
case "$*" in
  *"pr list"*"--head parent"*) echo 7 ;;
  *"pr list"*) : ;;
  *"changedFiles"*) echo 1 ;;
  *"baseRefName"*) echo develop ;;
  *"--json title"*) echo "squash parent feature" ;;
  *"pr merge"*) : ;;
  *"state,mergeCommit"*) echo "MERGED feedfacecafebeef" ;;
esac
exit 0
"#,
        );


        let mut parent_task = bare_task("par");
        parent_task.branch = Some("parent".into());
        write_task_file("fixture", &parent_task);
        let mut child_task = bare_task("ch");
        child_task.branch = Some("child".into());
        child_task.depends_on = vec!["par".into()];
        write_task_file("fixture", &child_task);

        let project = project_with_no_workspaces(&local);
        let result = merge(&project, "fixture", &parent_task, None);

        let result = result.unwrap();
        match &result.merge {
            MergeOutcome::ViaPr { pr, sha } => {
                assert_eq!(*pr, 7);
                assert_eq!(sha.as_deref(), Some("feedfacecafebeef"));
            }
            other => panic!("expected ViaPr, got {other:?}"),
        }
        assert_eq!(result.restacks.len(), 1, "{:?}", result.restacks);
        match &result.restacks[0] {
            RestackOutcome::Restacked {
                task_id, new_base, ..
            } => {
                assert_eq!(task_id, "ch");
                // The F9 point: the child restacks onto the PR's stored
                // base (`develop`), not the project base (`main`).
                assert_eq!(new_base, "develop");
            }
            other => panic!("expected Restacked, got {other:?}"),
        }

        // And the git state agrees: origin/develop is now an ancestor of
        // origin/child — the child's new history contains the squashed
        // parent content that only exists on develop.
        let wt = local.to_string_lossy().into_owned();
        run_or_command_err(&Host::Local, &wt, &["git", "fetch", "origin"], || {
            "git fetch origin".into()
        })
        .unwrap();
        let is_ancestor = run_capture_stdout(
            &Host::Local,
            &wt,
            &[
                "git",
                "merge-base",
                "--is-ancestor",
                "origin/develop",
                "origin/child",
            ],
        );
        assert!(is_ancestor.is_ok(), "{is_ancestor:?}");
    }

    // --- merge held to the reviewed commit (remote API accept) ------------

    /// `origin/<branch>`'s commit in `local`, fetched first.
    fn origin_tip(local: &std::path::Path, branch: &str) -> String {
        run_git(local, &["fetch", "-q", "origin"]);
        let wt = local.to_string_lossy().into_owned();
        run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", &format!("origin/{branch}")])
            .unwrap()
            .trim()
            .to_string()
    }

    /// Push a commit nobody reviewed onto `parent`, as someone working from
    /// another machine would. Returns the branch's new tip.
    fn push_unseen_commit(local: &std::path::Path) -> String {
        run_git(local, &["checkout", "-q", "parent"]);
        std::fs::write(local.join("unseen.txt"), "pushed after the review\n").unwrap();
        run_git(local, &["add", "unseen.txt"]);
        run_git(local, &["commit", "-q", "-m", "unseen work"]);
        run_git(local, &["push", "-q", "origin", "parent"]);
        run_git(local, &["checkout", "-q", "main"]);
        origin_tip(local, "parent")
    }

    #[test]
    fn a_reviewed_pr_merges_only_at_the_head_that_was_reviewed() {
        let _home = crate::test_lock::shared_home();
        let (tmp, _remote, local) = fixture_repo_with_stacked_branches();
        let reviewed = origin_tip(&local, "parent");
        let now = push_unseen_commit(&local);
        assert_ne!(reviewed, now);

        // GitHub, as far as it matters here: `--match-head-commit` must name
        // the PR's head, or the merge is refused.
        let calls = tmp.path().join("gh-calls");
        let _gh = crate::test_lock::stub_gh(&format!(
            r#"#!/bin/sh
echo "$*" >> '{calls}'
case "$*" in
  *"pr list"*"--head parent"*) echo 7 ;;
  *"pr list"*) : ;;
  *"changedFiles"*) echo 1 ;;
  *"baseRefName"*) echo main ;;
  *"--json title"*) echo "parent feature" ;;
  *"pr merge"*"--match-head-commit {now}"*) : ;;
  *"pr merge"*"--match-head-commit"*) echo "Head branch was modified. Review and try the merge again." >&2; exit 1 ;;
  *"pr merge"*) : ;;
  *"state,mergeCommit"*) echo "MERGED feedfacecafebeef" ;;
esac
exit 0
"#,
            calls = calls.display(),
        ));
        let merges = || -> Vec<String> {
            std::fs::read_to_string(&calls)
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains("pr merge"))
                .map(String::from)
                .collect()
        };
        let mut task = bare_task("par");
        task.branch = Some("parent".into());
        write_task_file("fixture", &task);
        let project = project_with_no_workspaces(&local);

        // The branch moved after the review: the merge names the reviewed
        // head, and GitHub refuses it.
        let err = merge_reviewed(&project, "fixture", &task, None, Some(&reviewed)).unwrap_err();
        assert!(err.to_string().contains("Head branch was modified"), "{err}");
        let tried = merges();
        assert_eq!(tried.len(), 1, "{tried:?}");
        assert!(tried[0].contains(&format!("--match-head-commit {reviewed}")), "{tried:?}");

        // Reviewed at the head it's at: merged, pinned to it.
        let merged = merge_reviewed(&project, "fixture", &task, None, Some(&now)).unwrap();
        assert!(matches!(merged.merge, MergeOutcome::ViaPr { pr: 7, .. }), "{:?}", merged.merge);
        assert!(merges()[1].contains(&format!("--match-head-commit {now}")), "{:?}", merges());

        // A person's own accept doesn't pin the head, as before.
        merge(&project, "fixture", &task, None).unwrap();
        assert!(!merges()[2].contains("--match-head-commit"), "{:?}", merges());

        // No reviewed commit to hold it to: refused before anything runs.
        let err = merge_reviewed(&project, "fixture", &task, None, Some("")).unwrap_err();
        assert!(err.to_string().contains("the commit that was reviewed isn't known"), "{err}");
        assert_eq!(merges().len(), 3);
    }

    #[test]
    fn a_reviewed_branch_merged_with_git_lands_only_the_commit_that_was_reviewed() {
        let _home = crate::test_lock::shared_home();
        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        // No PR: the branch is merged with git, through origin.
        let _gh = crate::test_lock::stub_gh("#!/bin/sh\nexit 0\n");
        let reviewed = origin_tip(&local, "parent");
        let now = push_unseen_commit(&local);
        let main_before = origin_tip(&local, "main");
        let mut task = bare_task("par");
        task.branch = Some("parent".into());
        write_task_file("fixture", &task);
        let project = project_with_no_workspaces(&local);

        // Moved after the review: refused, and main doesn't move.
        let err = merge_reviewed(&project, "fixture", &task, None, Some(&reviewed)).unwrap_err().to_string();
        assert!(err.contains("moved after it was reviewed"), "{err}");
        assert!(err.contains(&reviewed[..12]) && err.contains(&now[..12]), "{err}");
        assert_eq!(origin_tip(&local, "main"), main_before, "nothing merged");

        // At the reviewed commit: merged, with the commit that was reviewed.
        let merged = merge_reviewed(&project, "fixture", &task, None, Some(&now)).unwrap();
        assert!(matches!(merged.merge, MergeOutcome::HubSide { .. }), "{:?}", merged.merge);
        let main_after = origin_tip(&local, "main");
        assert_ne!(main_after, main_before);
        let wt = local.to_string_lossy().into_owned();
        let files = run_capture_stdout(&Host::Local, &wt, &["git", "ls-tree", "--name-only", &main_after]).unwrap();
        assert!(files.lines().any(|f| f == "unseen.txt"), "{files}");
    }

    /// The daemon's accept for the remote API (`ApproveReviewed`) carries the
    /// reviewed head all the way into the merge: refused when the branch
    /// moved, the issue left in review; merged and moved on when it didn't.
    #[test]
    fn the_daemons_reviewed_accept_carries_the_head_into_the_merge() {
        use shelbi_proto::control::MutationKind;
        let _home = crate::test_lock::shared_home();
        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        let _gh = crate::test_lock::stub_gh("#!/bin/sh\nexit 0\n");
        let reviewed = origin_tip(&local, "parent");
        let now = push_unseen_commit(&local);
        let main_before = origin_tip(&local, "main");

        let mut project = project_with_no_workspaces(&local);
        project.default_workflow = Some("land".into());
        shelbi_state::save_project(&project).unwrap();
        shelbi_state::save_project_statuses("fixture", &shelbi_core::default_project_statuses()).unwrap();
        let wf_path = shelbi_state::workflow_path("fixture", "land").unwrap();
        std::fs::create_dir_all(wf_path.parent().unwrap()).unwrap();
        std::fs::write(
            &wf_path,
            "name: land\n\
             statuses:\n\
             \x20 - { id: in-progress, owner: agent, agent: developer }\n\
             \x20 - { id: review, owner: user }\n\
             \x20 - { id: done, owner: user }\n\
             transitions:\n\
             \x20 - { from: review, to: done, actions: [merge] }\n",
        )
        .unwrap();
        let mut task = bare_task("par");
        task.branch = Some("parent".into());
        task.workflow = Some("land".into());
        task.column = Column::review();
        write_task_file("fixture", &task);
        let column = || shelbi_state::load_task("fixture", "par").unwrap().task.column;
        let accept = |head: &str| {
            crate::mutate::apply(
                "fixture",
                "par",
                &MutationKind::ApproveReviewed { head: head.to_string() },
                &mut crate::mutate::NullSink,
                &mut || Ok(()),
            )
        };

        let err = accept(&reviewed).unwrap_err().to_string();
        assert!(err.contains("moved after it was reviewed"), "{err}");
        assert_eq!(column(), Column::review(), "a refused accept leaves it in review");
        assert_eq!(origin_tip(&local, "main"), main_before, "nothing merged");

        accept(&now).unwrap();
        assert_eq!(column(), Column::done());
        assert_ne!(origin_tip(&local, "main"), main_before, "merged");
    }

    #[test]
    fn a_reviewed_branch_in_a_repo_without_origin_is_held_to_the_reviewed_commit() {
        let _home = crate::test_lock::shared_home();
        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        run_git(&local, &["remote", "remove", "origin"]);
        let wt = local.to_string_lossy().into_owned();
        let tip = |rev: &str| run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", rev]).unwrap().trim().to_string();
        let reviewed = tip("parent");
        run_git(&local, &["checkout", "-q", "parent"]);
        std::fs::write(local.join("unseen.txt"), "committed after the review\n").unwrap();
        run_git(&local, &["add", "unseen.txt"]);
        run_git(&local, &["commit", "-q", "-m", "unseen work"]);
        run_git(&local, &["checkout", "-q", "main"]);
        let now = tip("parent");
        let main_before = tip("main");
        let mut task = bare_task("par");
        task.branch = Some("parent".into());
        write_task_file("fixture", &task);
        let project = project_off_github(&local);

        let err = merge_reviewed(&project, "fixture", &task, None, Some(&reviewed)).unwrap_err().to_string();
        assert!(err.contains("moved after it was reviewed"), "{err}");
        assert_eq!(tip("main"), main_before, "nothing merged");

        let merged = merge_reviewed(&project, "fixture", &task, None, Some(&now)).unwrap();
        assert!(matches!(merged.merge, MergeOutcome::HubSide { .. }), "{:?}", merged.merge);
        assert_ne!(tip("main"), main_before);
    }

    #[test]
    fn merge_without_target_uses_workflow_base_branch_not_default() {
        // `shelbi action merge <task>` (no --target) must integrate into the
        // task's workflow `git.base_branch`, never the repo default branch.
        // A subtask whose base is `feature` is squashed onto origin/feature;
        // origin/main is never touched. This is the manual-CLI counterpart to
        // the transition executor's target resolution, and the direct
        // regression for the incident where `shelbi action merge` dumped a
        // subtask's whole delta onto `main`.
        let _home = crate::test_lock::shared_home();

        let (_tmp, _remote, local) = fixture_repo_with_origin();
        // A `topic` branch cut from `feature` with a commit of its own,
        // pushed to origin — the subtask branch to merge.
        run_git(&local, &["checkout", "-b", "topic", "feature"]);
        std::fs::write(local.join("topic.txt"), "topic work\n").unwrap();
        run_git(&local, &["add", "topic.txt"]);
        run_git(&local, &["commit", "-q", "-m", "topic work"]);
        run_git(&local, &["push", "-u", "origin", "topic"]);
        run_git(&local, &["checkout", "main"]);
        let wt = local.to_string_lossy().into_owned();
        let main_before = run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/main"])
            .unwrap()
            .trim()
            .to_string();

        // Stub `gh` so `merge`'s `pr list` probe reports no open PR (hub-side
        // path).
        let _gh = crate::test_lock::stub_gh("#!/bin/sh\nexit 0\n");

        // Materialize a workflow whose base is `feature`, and a task that
        // references it. `load_task_workflow` reads these off SHELBI_HOME.
        shelbi_state::materialize_default_agents("fixture").unwrap();
        shelbi_state::save_project_statuses("fixture", &shelbi_core::default_project_statuses())
            .unwrap();
        let wf_path = shelbi_state::workflow_path("fixture", "sub").unwrap();
        std::fs::create_dir_all(wf_path.parent().unwrap()).unwrap();
        std::fs::write(
            &wf_path,
            r#"
name: sub
git:
  base_branch: feature
  merge_strategy: squash
statuses:
  - { id: in-progress, owner: agent, agent: developer }
  - { id: done,        owner: user }
transitions:
  - { from: in-progress, to: done, actions: [merge] }
"#,
        )
        .unwrap();
        let mut task = bare_task("t");
        task.branch = Some("topic".into());
        task.workflow = Some("sub".into());
        write_task_file("fixture", &task);

        let project = project_with_no_workspaces(&local);
        // No --target: the effective base must come from the workflow.
        let result = merge(&project, "fixture", &task, None);

        let result = result.expect("merge should resolve the workflow base and land on it");
        match &result.merge {
            MergeOutcome::HubSide { target, .. } => {
                assert_eq!(target, "feature", "merge must target the workflow base");
            }
            other => panic!("expected HubSide merge onto feature, got {other:?}"),
        }

        // origin/feature carries the squash; origin/main is untouched.
        run_or_command_err(&Host::Local, &wt, &["git", "fetch", "origin"], || {
            "git fetch origin".into()
        })
        .unwrap();
        let feature_log = run_capture_stdout(
            &Host::Local,
            &wt,
            &["git", "log", "origin/feature", "--format=%s"],
        )
        .unwrap();
        assert!(
            feature_log.contains("topic work"),
            "origin/feature must carry the squash merge titled after topic's \
             first commit; log: {feature_log}"
        );
        let main_after = run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/main"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(
            main_after, main_before,
            "origin/main must NOT have advanced — the merge belongs on feature"
        );
    }

    #[test]
    fn open_pr_records_a_new_pr_on_the_task_and_merge_keeps_it() {
        let _home = crate::test_lock::shared_home();
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        let _gh = crate::test_lock::stub_gh(
            r#"#!/bin/sh
case "$*" in
  *"--state merged"*) echo "2137 abc123 head 2026-11-05T12:00:00Z main" ;;
  *"pr create"*) echo "https://github.com/o/r/pull/2137" ;;
  *"pr list"*) : ;;
esac
exit 0
"#,
        );

        let mut task = bare_task("t");
        task.branch = Some("topic".into());
        task.assigned_to = Some("fixture-ws".into());
        write_task_file("fixture", &task);
        let mut project = project_with_workspace(&local, "fixture-ws");
        // The stub `gh` stands in for GitHub; the origin is a path.
        project.git.host = Some(shelbi_core::GitHost::Github);

        let wt = workspace_worktree(
            project.machines.first().unwrap(),
            project.workspace("fixture-ws").unwrap(),
        );
        std::fs::create_dir_all(&wt).unwrap();

        let opened = open_pr(&project, "fixture", &task, "body", None);
        let stored = shelbi_state::issue_store_for_project(&project)
            .and_then(|s| s.get("t"))
            .unwrap()
            .unwrap()
            .task;
        let cache = shelbi_state::pr_status::load("fixture");
        let merged = merge(&project, "fixture", &stored, None);
        let after = shelbi_state::pr_status::load("fixture");
        let kept = shelbi_state::issue_store_for_project(&project)
            .and_then(|s| s.get("t"))
            .unwrap()
            .unwrap()
            .task;

        assert_eq!(opened.unwrap(), Some(2137));
        assert_eq!(
            stored.pr,
            Some(shelbi_core::IssuePr::new(2137, Some("https://github.com/o/r/pull/2137".into())))
        );
        assert_eq!(cache.prs[&2137].state, Some(PrState::Open));
        assert_eq!(cache.prs[&2137].head, "topic");
        merged.expect("the merge finds the PR merged");
        assert_eq!(after.prs[&2137].state, Some(PrState::Merged));
        assert_eq!(kept.pr.map(|p| p.number), Some(2137), "a merged PR keeps its record");
    }

    /// Run `open_pr` for an issue titled "The issue" on a `topic` branch with the
    /// commits `build` makes, and return every `gh` call. `open` is the PR that's
    /// already open, if any.
    fn gh_calls_of_open_pr(open: &str, build: impl Fn(&std::path::Path)) -> String {
        let _home = crate::test_lock::shared_home();
        let (tmp, _remote, local) = fixture_repo_with_origin();
        let log = tmp.path().join("gh.log");
        let _gh = crate::test_lock::stub_gh(&format!(
            r#"#!/bin/sh
echo "$*" >> '{}'
case "$*" in
  *"pr create"*) echo "https://github.com/o/r/pull/2137" ;;
  *"pr view"*) echo "https://github.com/o/r/pull/55" ;;
  *"pr list"*) echo {open} ;;
esac
"#,
            log.display()
        ));

        let mut task = bare_task("t");
        task.title = "The issue".into();
        task.branch = Some("topic".into());
        task.assigned_to = Some("fixture-ws".into());
        write_task_file("fixture", &task);
        let mut project = project_with_workspace(&local, "fixture-ws");
        // The stub `gh` stands in for GitHub; the origin is a path.
        project.git.host = Some(shelbi_core::GitHost::Github);
        let wt = workspace_worktree(
            project.machines.first().unwrap(),
            project.workspace("fixture-ws").unwrap(),
        );
        run_git(&local, &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()]);
        build(&wt);

        let opened = open_pr(&project, "fixture", &task, "body", None);
        opened.unwrap();
        std::fs::read_to_string(log).unwrap()
    }

    fn commit_file(wt: &std::path::Path, name: &str, subject: &str) {
        std::fs::write(wt.join(name), subject).unwrap();
        run_git(wt, &["add", name]);
        run_git(wt, &["commit", "-q", "-m", subject]);
    }

    /// `main` moved on GitHub and the branch merged it, but the last `main` this
    /// repository knew is older: `open_pr` has to ask for the new one to tell the
    /// other change from this branch's.
    #[test]
    fn open_pr_names_the_pr_after_the_work_and_not_the_last_merge() {
        let calls = gh_calls_of_open_pr("", |wt| {
            commit_file(wt, "work.txt", "Hold the tabs still");
            run_git(wt, &["checkout", "-q", "--detach", "origin/main"]);
            commit_file(wt, "other.txt", "Somebody else's work");
            let theirs = run_capture_stdout(
                &Host::Local, &wt.to_string_lossy(), &["git", "rev-parse", "HEAD"],
            )
            .unwrap();
            let known = run_capture_stdout(
                &Host::Local, &wt.to_string_lossy(), &["git", "rev-parse", "origin/main"],
            )
            .unwrap();
            run_git(wt, &["push", "-q", "origin", "HEAD:main"]);
            run_git(wt, &["update-ref", "refs/remotes/origin/main", known.trim()]);
            run_git(wt, &["checkout", "-q", "topic"]);
            run_git(wt, &["merge", "-q", "--no-ff", "-m", "Merge main into topic", theirs.trim()]);
        });
        assert!(calls.contains("--title Hold the tabs still --body"), "{calls}");
    }

    #[test]
    fn open_pr_takes_the_issues_title_when_no_commit_speaks_for_the_branch() {
        let calls = gh_calls_of_open_pr("", |wt| {
            commit_file(wt, "a.txt", "Add the window");
            commit_file(wt, "b.txt", "Add the menu");
        });
        assert!(calls.contains("--title The issue --body"), "{calls}");
    }

    #[test]
    fn open_pr_leaves_the_title_of_an_open_pr_alone() {
        let calls = gh_calls_of_open_pr("55", |wt| {
            commit_file(wt, "a.txt", "Add the window");
        });
        assert!(!calls.contains("--title") && !calls.contains("pr edit"), "{calls}");
    }

    /// The squash commit takes the title the PR has when it's merged, whatever the
    /// commits or the issue are called.
    #[test]
    fn merge_lands_the_pr_under_the_title_it_has_now() {
        let _home = crate::test_lock::shared_home();
        let (tmp, _remote, local) = fixture_repo_with_origin();
        let log = tmp.path().join("gh.log");
        let _gh = crate::test_lock::stub_gh(&format!(
            r#"#!/bin/sh
echo "$*" >> '{}'
case "$*" in
  *"pr list"*) echo 55 ;;
  *changedFiles*) echo 1 ;;
  *baseRefName*) echo main ;;
  *mergeCommit*) echo "MERGED abc123" ;;
  *"--json title"*) echo "Edited on GitHub" ;;
esac
"#,
            log.display()
        ));
        let mut task = bare_task("t");
        task.branch = Some("feature".into());
        write_task_file("fixture", &task);
        let mut project = project_with_workspace(&local, "fixture-ws");
        // The stub `gh` stands in for GitHub; the origin is a path.
        project.git.host = Some(shelbi_core::GitHost::Github);

        let merged = merge(&project, "fixture", &task, None);

        merged.unwrap();
        let calls = std::fs::read_to_string(log).unwrap();
        assert!(calls.contains("pr merge 55 --squash --subject Edited on GitHub (#55)"), "{calls}");
    }

    #[test]
    fn open_pr_records_a_pr_it_finds_with_its_url() {
        let _home = crate::test_lock::shared_home();
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        let _gh = crate::test_lock::stub_gh(
            r#"#!/bin/sh
case "$*" in
  *"pr view"*) echo "https://github.com/o/r/pull/55" ;;
  *"pr list"*) echo 55 ;;
esac
exit 0
"#,
        );

        let mut task = bare_task("t");
        task.branch = Some("topic".into());
        task.assigned_to = Some("fixture-ws".into());
        write_task_file("fixture", &task);
        let mut project = project_with_workspace(&local, "fixture-ws");
        // The stub `gh` stands in for GitHub; the origin is a path.
        project.git.host = Some(shelbi_core::GitHost::Github);
        std::fs::create_dir_all(workspace_worktree(
            project.machines.first().unwrap(),
            project.workspace("fixture-ws").unwrap(),
        ))
        .unwrap();

        let opened = open_pr(&project, "fixture", &task, "body", None);
        let stored = shelbi_state::issue_store_for_project(&project)
            .and_then(|s| s.get("t"))
            .unwrap()
            .unwrap()
            .task;

        assert_eq!(opened.unwrap(), Some(55));
        assert_eq!(
            stored.pr,
            Some(shelbi_core::IssuePr::new(55, Some("https://github.com/o/r/pull/55".into())))
        );
    }

    #[test]
    fn close_pr_notes_the_state_and_keeps_the_record() {
        let _home = crate::test_lock::shared_home();
        let (_tmp, _remote, local) = fixture_repo_with_origin();
        let _gh = crate::test_lock::stub_gh(
            r#"#!/bin/sh
case "$*" in
  *"pr list"*) echo 55 ;;
esac
exit 0
"#,
        );
        let mut task = bare_task("t");
        task.branch = Some("topic".into());
        task.pr = Some(shelbi_core::IssuePr::new(55, Some("https://h/pull/55".into())));
        write_task_file("fixture", &task);
        let project = project_with_no_workspaces(&local);

        let closed = close_pr(&project, &task);
        let cache = shelbi_state::pr_status::load("fixture");
        let stored = shelbi_state::issue_store_for_project(&project)
            .and_then(|s| s.get("t"))
            .unwrap()
            .unwrap()
            .task;

        assert_eq!(closed.unwrap(), Some(55));
        assert_eq!(cache.prs[&55].state, Some(PrState::Closed));
        assert_eq!(stored.pr.map(|p| p.number), Some(55));
    }

    #[test]
    fn merge_treats_an_already_merged_pr_as_success_and_never_touches_the_target() {
        // Live 2026-08-15 incident: PRs merged out-of-band with `gh pr merge`
        // (branch deleted) stranded their cards in `review` because the
        // hub-side path errored "branch not on origin". merge() must now spot
        // the MERGED PR, record its existing merge SHA, and advance — without
        // re-integrating or advancing origin/main a second time.
        let _home = crate::test_lock::shared_home();

        let (_tmp, _remote, local) = fixture_repo_with_origin();
        let wt = local.to_string_lossy().into_owned();
        let main_before = run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/main"])
            .unwrap()
            .trim()
            .to_string();

        // No open PR for the branch; a MERGED PR #564 whose merge commit is
        // `abc123def`, whose head was `deadbeefhead`, merged at a fixed time,
        // and whose base was `main`. The branch itself is *not* on origin
        // (never created) — the already-merged path must not depend on it,
        // exactly the deleted-branch case. The line mirrors `lookup_merged_pr`'s
        // 5-field `--jq` output: `<number> <mergeOid> <headOid> <mergedAt> <base>`.
        let _gh = crate::test_lock::stub_gh(
            r#"#!/bin/sh
case "$*" in
  *"--state merged"*) echo "564 abc123def deadbeefhead 2026-10-05T12:00:00Z main" ;;
  *"pr list"*) : ;;
esac
exit 0
"#,
        );

        let mut task = bare_task("t");
        task.branch = Some("gone-topic".into());
        write_task_file("fixture", &task);

        let project = project_with_no_workspaces(&local);
        let result = merge(&project, "fixture", &task, None);


        let result = result.expect("an already-merged PR must resolve, not error");
        assert_eq!(
            result.merge,
            MergeOutcome::AlreadyMerged {
                pr: 564,
                sha: Some("abc123def".into()),
                target: "main".into(),
            },
            "merge must record the existing merge SHA from the MERGED PR"
        );
        assert!(result.restacks.is_empty(), "{:?}", result.restacks);

        // origin/main must be exactly where it was — nothing re-integrated.
        let main_after = run_capture_stdout(&Host::Local, &wt, &["git", "rev-parse", "origin/main"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(
            main_after, main_before,
            "origin/main must NOT advance for an already-merged PR"
        );
    }

    /// A `gh` stub for `merge`'s open-PR path, with PR #7 for branch `topic`
    /// reporting `changed_files`. `pr merge` leaves a mark to assert on.
    fn empty_pr_merge_stub(changed_files: u64, merged_mark: &std::path::Path) -> String {
        format!(
            r#"#!/bin/sh
case "$*" in
  *"pr list"*"--state merged"*) : ;;
  *"pr list"*) echo 7 ;;
  *"changedFiles"*) echo {changed_files} ;;
  *"baseRefName"*) echo main ;;
  *"--json title"*) echo "topic work" ;;
  *"pr merge"*) : > '{mark}' ;;
  *"state,mergeCommit"*) echo "MERGED feedfacecafebeef" ;;
esac
exit 0
"#,
            mark = merged_mark.display()
        )
    }

    #[test]
    fn merge_refuses_an_empty_pr_diff_and_never_calls_merge() {
        let _home = crate::test_lock::shared_home();
        let (tmp, _remote, local) = fixture_repo_with_origin();
        let mark = tmp.path().join("merged");
        let _gh = crate::test_lock::stub_gh(&empty_pr_merge_stub(0, &mark));
        let mut task = bare_task("t");
        task.branch = Some("topic".into());
        write_task_file("fixture", &task);

        let result = merge(&project_with_no_workspaces(&local), "fixture", &task, None);

        let error = result.expect_err("an empty PR must not merge").to_string();
        assert!(error.contains("PR #7"), "{error}");
        assert!(error.contains("empty diff"), "{error}");
        assert!(!mark.exists(), "`gh pr merge` must not run");
    }

    #[test]
    fn merge_refuses_when_the_diff_size_is_unreadable() {
        let _home = crate::test_lock::shared_home();
        let (tmp, _remote, local) = fixture_repo_with_origin();
        let mark = tmp.path().join("merged");
        let stub_script = empty_pr_merge_stub(0, &mark).replace("echo 0 ;;", "echo null ;;");
        let _gh = crate::test_lock::stub_gh(&stub_script);
        let mut task = bare_task("t");
        task.branch = Some("topic".into());
        write_task_file("fixture", &task);

        let result = merge(&project_with_no_workspaces(&local), "fixture", &task, None);

        let error = result.expect_err("an unread diff must not merge").to_string();
        assert!(error.contains("changedFiles"), "{error}");
        assert!(!mark.exists(), "`gh pr merge` must not run");
    }

    #[test]
    fn merge_lands_a_pr_with_changes() {
        let _home = crate::test_lock::shared_home();
        let (tmp, _remote, local) = fixture_repo_with_origin();
        let mark = tmp.path().join("merged");
        let _gh = crate::test_lock::stub_gh(&empty_pr_merge_stub(1, &mark));
        let mut task = bare_task("t");
        task.branch = Some("topic".into());
        write_task_file("fixture", &task);

        let result = merge(&project_with_no_workspaces(&local), "fixture", &task, None);

        result.expect("a PR with changes merges");
        assert!(mark.exists(), "`gh pr merge` must run");
    }

    #[test]
    fn merge_lets_a_workflow_that_produces_no_branch_land_an_empty_pr() {
        let _home = crate::test_lock::shared_home();
        let (tmp, _remote, local) = fixture_repo_with_origin();
        let mark = tmp.path().join("merged");
        let _gh = crate::test_lock::stub_gh(&empty_pr_merge_stub(0, &mark));

        shelbi_state::materialize_default_agents("fixture").unwrap();
        shelbi_state::save_project_statuses("fixture", &shelbi_core::default_project_statuses())
            .unwrap();
        let wf_path = shelbi_state::workflow_path("fixture", "plan").unwrap();
        std::fs::create_dir_all(wf_path.parent().unwrap()).unwrap();
        std::fs::write(
            &wf_path,
            r#"
name: plan
statuses:
  - { id: in-progress, owner: agent, agent: developer }
  - { id: done,        owner: user }
transitions:
  - { from: in-progress, to: done }
"#,
        )
        .unwrap();

        let mut task = bare_task("t");
        task.branch = Some("topic".into());
        task.workflow = Some("plan".into());
        write_task_file("fixture", &task);

        let result = merge(&project_with_no_workspaces(&local), "fixture", &task, None);

        result.expect("a workflow with no branch expects an empty PR");
        assert!(mark.exists(), "`gh pr merge` must run");
    }

    #[test]
    fn merge_still_errors_for_a_genuinely_unmerged_unpushed_branch() {
        // The guard against a false "already merged": no open PR, no merged
        // PR, and the branch never reached origin. merge() must still fail
        // loudly (pointing at push_branch) rather than silently advancing.
        let _home = crate::test_lock::shared_home();

        let (_tmp, _remote, local) = fixture_repo_with_origin();

        // gh reports nothing for either state — no open PR, no merged PR.
        let _gh = crate::test_lock::stub_gh(
            "#!/bin/sh\nexit 0\n",
        );

        let mut task = bare_task("t");
        task.branch = Some("never-pushed".into());
        write_task_file("fixture", &task);

        let project = project_with_no_workspaces(&local);
        let result = merge(&project, "fixture", &task, None);


        let err = result.expect_err("an unmerged, unpushed branch must still error");
        let msg = err.to_string();
        assert!(
            msg.contains("not on origin") && msg.contains("push_branch"),
            "error must point at push_branch; got: {msg}"
        );
    }

    #[test]
    fn restack_children_skips_dependent_held_by_a_workspace() {
        // A workspace holding the child's branch makes `restack` skip — we
        // surface that as the cascade's outcome rather than dropping it,
        // so the operator can see *why* the child wasn't moved.
        let _home = crate::test_lock::shared_home();

        let (_tmp, _remote, local) = fixture_repo_with_stacked_branches();
        advance_main_with_parent_squashed(&local);
        let project = project_with_local_workspace_holding(&local, "alice", "child");

        let mut parent = bare_task("par");
        parent.branch = Some("parent".into());
        write_task_file("fixture", &parent);

        let mut child = bare_task("ch");
        child.branch = Some("child".into());
        child.depends_on = vec!["par".into()];
        write_task_file("fixture", &child);

        let outcomes = restack_children(&project, &parent, "parent", "main");
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        match &outcomes[0] {
            RestackOutcome::Skipped { task_id, reason } => {
                assert_eq!(task_id, "ch");
                assert!(reason.starts_with("held-by-"), "{reason}");
            }
            other => panic!("expected Skipped(held), got {other:?}"),
        }
    }
}
